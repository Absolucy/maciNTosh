// Mac99 OHCI PCI discovery, MMIO bring-up, DMA management, and polled transfers.
#include <stdio.h>
#include "ohci.h"
#include "usb.h"

NTSYSAPI VOID NTAPI HalDisplayString(PUCHAR String);

static BOOLEAN g_BootLogEnabled = FALSE;
static LONG g_BusLittleEndian = -1;

VOID OhciSetBootLog(BOOLEAN Enabled) {
    g_BootLogEnabled = Enabled;
}

VOID OhciBootLogStr(const CHAR *Msg) {
    DbgPrint("%s", Msg);
    if (g_BootLogEnabled) {
        HalDisplayString((PUCHAR)Msg);
    }
}

// Check IBAT3L bit 0 (set by halunin.dll on Uni-North big-endian bus systems;
// clear on little-endian host bridges like Grackle/Bandit). Cached after first read.
BOOLEAN OhciBusIsLittleEndian(VOID) {
    if (g_BusLittleEndian < 0) {
        ULONG ibat3l;
        __asm__ __volatile__("mfspr %0, 535" : "=r"(ibat3l));
        g_BusLittleEndian = ((ibat3l & 1u) == 0) ? 1 : 0;
    }
    return (BOOLEAN)(g_BusLittleEndian != 0);
}

ULONG OhciRead32(PVOID Base, ULONG Offset) {
    ULONG addr = (ULONG)Base + Offset;
    ULONG val;
    if (OhciBusIsLittleEndian()) {
        __asm__ __volatile__("lwz %0, 0(%1) ; sync" : "=r"(val) : "b"(addr) : "memory");
        return val;
    }
    addr ^= 4u;
    __asm__ __volatile__("lwbrx %0, 0, %1 ; sync" : "=r"(val) : "r"(addr) : "memory");
    return val;
}

VOID OhciWrite32(PVOID Base, ULONG Offset, ULONG Value) {
    ULONG addr = (ULONG)Base + Offset;
    if (OhciBusIsLittleEndian()) {
        __asm__ __volatile__("stw %0, 0(%1) ; eieio" : : "r"(Value), "b"(addr) : "memory");
        return;
    }
    addr ^= 4u;
    __asm__ __volatile__("stwbrx %0, 0, %1 ; eieio" : : "r"(Value), "r"(addr) : "memory");
}

VOID OhciDmaWriteBytes(PVOID DmaBase, ULONG Offset, const VOID *Src, ULONG Length) {
    const UCHAR *s = (const UCHAR *)Src;
    ULONG base = (ULONG)DmaBase + Offset;
    ULONG i = 0;

    if (OhciBusIsLittleEndian()) {
        if ((((ULONG)s | base) & 3u) == 0) {
            for (; i + 4u <= Length; i += 4u) {
                ULONG w = *(const ULONG *)(s + i);
                ULONG addr = base + i;
                __asm__ __volatile__("stw %0, 0(%1)" : : "r"(w), "b"(addr));
            }
        }
        for (; i < Length; i++) {
            *(volatile UCHAR *)(base + i) = s[i];
        }
    } else {
        if ((((ULONG)s | base) & 3u) == 0) {
            for (; i + 4u <= Length; i += 4u) {
                ULONG w = *(const ULONG *)(s + i);
                ULONG addr = (base + i) ^ 4u;
                __asm__ __volatile__("stwbrx %0, 0, %1" : : "r"(w), "r"(addr));
            }
        }
        for (; i < Length; i++) {
            ULONG addr = (base + i) ^ 7u;
            UCHAR b = s[i];
            __asm__ __volatile__("stb %0, 0(%1)" : : "r"(b), "b"(addr));
        }
    }
    __asm__ __volatile__("eieio" ::: "memory");
}

VOID OhciDmaReadBytes(PVOID Dst, PVOID DmaBase, ULONG Offset, ULONG Length) {
    UCHAR *d = (UCHAR *)Dst;
    ULONG base = (ULONG)DmaBase + Offset;
    ULONG i = 0;

    __asm__ __volatile__("sync" ::: "memory");
    if (OhciBusIsLittleEndian()) {
        if ((((ULONG)d | base) & 3u) == 0) {
            for (; i + 4u <= Length; i += 4u) {
                ULONG w;
                ULONG addr = base + i;
                __asm__ __volatile__("lwz %0, 0(%1)" : "=r"(w) : "b"(addr));
                *(ULONG *)(d + i) = w;
            }
        }
        for (; i < Length; i++) {
            d[i] = *(volatile UCHAR *)(base + i);
        }
    } else {
        if ((((ULONG)d | base) & 3u) == 0) {
            for (; i + 4u <= Length; i += 4u) {
                ULONG w;
                ULONG addr = (base + i) ^ 4u;
                __asm__ __volatile__("lwbrx %0, 0, %1" : "=r"(w) : "r"(addr));
                *(ULONG *)(d + i) = w;
            }
        }
        for (; i < Length; i++) {
            ULONG addr = (base + i) ^ 7u;
            d[i] = *(volatile UCHAR *)addr;
        }
    }
}

VOID OhciDmaZero(PVOID DmaBase, ULONG Offset, ULONG Length) {
    ULONG base = (ULONG)DmaBase + Offset;
    ULONG i = 0;
    BOOLEAN le = OhciBusIsLittleEndian();

    if ((base & 3u) == 0) {
        ULONG zero = 0;
        if (le) {
            for (; i + 4u <= Length; i += 4u) {
                ULONG addr = base + i;
                __asm__ __volatile__("stw %0, 0(%1)" : : "r"(zero), "b"(addr));
            }
        } else {
            for (; i + 4u <= Length; i += 4u) {
                ULONG addr = (base + i) ^ 4u;
                __asm__ __volatile__("stwbrx %0, 0, %1" : : "r"(zero), "r"(addr));
            }
        }
    }
    if (i < Length) {
        UCHAR z[4] = { 0, 0, 0, 0 };
        OhciDmaWriteBytes(DmaBase, Offset + i, z, Length - i);
    } else {
        __asm__ __volatile__("eieio" ::: "memory");
    }
}

VOID OhciSleepMs(ULONG Milliseconds) {
    LARGE_INTEGER interval;
    if (Milliseconds == 0) {
        return;
    }
    if (KeGetCurrentIrql() < DISPATCH_LEVEL) {
        // Negative relative time in 100 ns units.
        interval.QuadPart = -((LONGLONG)Milliseconds * 10000LL);
        KeDelayExecutionThread(KernelMode, FALSE, &interval);
    } else {
        while (Milliseconds-- > 0) {
            KeStallExecutionProcessor(1000);
        }
    }
}

static ULONG OhciMatchErrata(USHORT VendorId, USHORT DeviceId, UCHAR RevisionId) {
    ULONG errata = 0;

    if (VendorId == 0x106Bu && DeviceId == 0x0019u) {
        // Apple KeyLargo OHCI (slot-loading iMac G3, PowerMac G4 Sawtooth/etc.)
        errata |= OHCI_ERRATA_NOCP | OHCI_ERRATA_HCCA_STALL;
        if (RevisionId == 0) {
            errata |= OHCI_ERRATA_LONG_RESUME;
        }
    } else if (VendorId == 0x106Bu && DeviceId == 0x0026u) {
        // Apple Pangea OHCI (2001 iMac G3 / iBook G3)
        errata |= OHCI_ERRATA_NOCP | OHCI_ERRATA_LONG_RESUME | OHCI_ERRATA_HCCA_STALL;
    } else if (VendorId == 0x11C1u && (DeviceId == 0x5801u || DeviceId == 0x5802u)) {
        // Lucent/Agere USS-302/312
        errata |= OHCI_ERRATA_NOCP | OHCI_ERRATA_LONG_RESUME | OHCI_ERRATA_HCCA_STALL;
    }

    return errata;
}

static ULONG OhciSlotOffset(ULONG SlotIndex) {
    return DMA_OFF_INTR_BASE + (SlotIndex * DMA_INTR_SLOT_STRIDE);
}

static ULONG OhciDmaPhysAt(POHCI_CONTROLLER Hc, ULONG Offset) {
    return Hc->DmaPhys + Offset;
}

ULONG OhciDiscoverControllers(POHCI_CONTROLLER Controllers, ULONG MaxControllers) {
    ULONG found = 0;
    ULONG bus;

    for (bus = 0; bus < 16; bus++) {
        ULONG dev;
        for (dev = 0; dev < PCI_MAX_DEVICES; dev++) {
            ULONG maxFunc = 1;
            ULONG func;
            for (func = 0; func < maxFunc; func++) {
                PCI_SLOT_NUMBER slot;
                PCI_COMMON_CONFIG cfg;
                ULONG ret;

                slot.u.AsULONG = 0;
                slot.u.bits.DeviceNumber = dev;
                slot.u.bits.FunctionNumber = func;

                RtlZeroMemory(&cfg, sizeof(cfg));
                ret = HalGetBusDataByOffset(
                    PCIConfiguration,
                    bus,
                    slot.u.AsULONG,
                    &cfg,
                    0,
                    PCI_COMMON_HDR_LENGTH
                    );

                if (ret == 0) {
                    // This PCI bus does not exist.
                    dev = PCI_MAX_DEVICES;
                    break;
                }
                if (ret < PCI_COMMON_HDR_LENGTH || cfg.VendorID == PCI_INVALID_VENDORID) {
                    if (func == 0) {
                        break;
                    }
                    continue;
                }

                if (func == 0 && (cfg.HeaderType & 0x80) != 0) {
                    maxFunc = PCI_MAX_FUNCTION;
                }

                DbgPrint(
                    "[macusb] PCI %u:%02u.%u %04x:%04x class=%02x.%02x.%02x hdr=%02x cmd=%04x bar0=%08x irq=%u\n",
                    bus, dev, func,
                    cfg.VendorID, cfg.DeviceID,
                    cfg.BaseClass, cfg.SubClass, cfg.ProgIf,
                    cfg.HeaderType, cfg.Command,
                    cfg.u.type0.BaseAddresses[0],
                    cfg.u.type0.InterruptLine
                    );

                // Match PCI OHCI USB Host Controller (Class 0x0C, SubClass 0x03, ProgIf 0x10).
                if ((cfg.HeaderType & 0x7F) == 0 &&
                    cfg.BaseClass == 0x0C &&
                    cfg.SubClass == 0x03 &&
                    cfg.ProgIf == 0x10) {
                    POHCI_CONTROLLER hc;
                    ULONG bar0;
                    PHYSICAL_ADDRESS busAddr;
                    PHYSICAL_ADDRESS translatedAddr;
                    ULONG addrSpace;
                    USHORT cmd;

                    if (found >= MaxControllers) {
                        DbgPrint("[macusb] OHCI limit (%u) reached, skipping extra controller\n", MaxControllers);
                        continue;
                    }

                    bar0 = cfg.u.type0.BaseAddresses[0];
                    if ((bar0 & 1u) != 0 || (bar0 & ~0xFu) == 0) {
                        DbgPrint("[macusb] OHCI %u:%02u.%u has invalid BAR0=%08x, skipping\n",
                            bus, dev, func, bar0);
                        continue;
                    }

                    // Ensure Memory Space + Bus Master are enabled in PCI Command register.
                    cmd = cfg.Command;
                    if ((cmd & (PCI_ENABLE_MEMORY_SPACE | PCI_ENABLE_BUS_MASTER)) !=
                        (PCI_ENABLE_MEMORY_SPACE | PCI_ENABLE_BUS_MASTER)) {
                        cmd |= (PCI_ENABLE_MEMORY_SPACE | PCI_ENABLE_BUS_MASTER);
                        HalSetBusDataByOffset(
                            PCIConfiguration,
                            bus,
                            slot.u.AsULONG,
                            &cmd,
                            FIELD_OFFSET(PCI_COMMON_CONFIG, Command),
                            sizeof(USHORT)
                            );
                        DbgPrint("[macusb] enabled MEM+BM on OHCI %u:%02u.%u (cmd=%04x)\n",
                            bus, dev, func, cmd);
                    }

                    busAddr.QuadPart = (ULONG)(bar0 & ~0xFu);
                    addrSpace = 0; // Memory space
                    if (!HalTranslateBusAddress(PCIBus, bus, busAddr, &addrSpace, &translatedAddr)) {
                        DbgPrint("[macusb] HalTranslateBusAddress failed for BAR0=%08x, using identity\n",
                            busAddr.LowPart);
                        translatedAddr = busAddr;
                    }

                    hc = &Controllers[found];
                    RtlZeroMemory(hc, sizeof(*hc));
                    hc->Index = found;
                    hc->PciBus = bus;
                    hc->PciDevice = dev;
                    hc->PciFunction = func;
                    hc->VendorId = cfg.VendorID;
                    hc->DeviceId = cfg.DeviceID;
                    hc->RevisionId = cfg.RevisionID;
                    hc->InterruptLine = cfg.u.type0.InterruptLine;
                    hc->Errata = OhciMatchErrata(hc->VendorId, hc->DeviceId, hc->RevisionId);
                    hc->MmioPhys = translatedAddr;
                    hc->MmioBase = (PUCHAR)MmMapIoSpace(translatedAddr, PAGE_SIZE, MmNonCached);

                    if (hc->MmioBase == NULL) {
                        DbgPrint("[macusb] MmMapIoSpace failed for OHCI phys=%08x\n",
                            translatedAddr.LowPart);
                        continue;
                    }

                    OhciBootLog(
                        "[macusb] OHCI#%u PCI %u:%02u.%u %04x:%04x r%02x bar0=%08x\r\n",
                        hc->Index, bus, dev, func,
                        hc->VendorId, hc->DeviceId, hc->RevisionId,
                        busAddr.LowPart
                        );
                    found++;
                }
            }
        }
    }

    return found;
}

NTSTATUS OhciInitController(POHCI_CONTROLLER Hc) {
    PHYSICAL_ADDRESS dmaPhys;
    ULONG rev, ctrl, fminterval, fi, rhDescA, potpgt;
    ULONG i, timeout;

    rev = OhciRead32(Hc->MmioBase, OHCI_REG_REVISION);
    ctrl = OhciRead32(Hc->MmioBase, OHCI_REG_CONTROL);
    fminterval = OhciRead32(Hc->MmioBase, OHCI_REG_FM_INTERVAL);
    rhDescA = OhciRead32(Hc->MmioBase, OHCI_REG_RH_DESC_A);

    DbgPrint(
        "[macusb] OHCI#%u pre-init: HcRev=%08x (v%u.%u) HcCtrl=%08x HcFmInt=%08x RhDescA=%08x\n",
        Hc->Index, rev, (rev >> 4) & 0xFu, rev & 0xFu, ctrl, fminterval, rhDescA
        );

    if ((rev & 0xFFu) != 0x10u) {
        DbgPrint("[macusb] OHCI#%u unexpected HcRevision %08x (continuing)\n", Hc->Index, rev);
    }

    // Allocate one 4 KB non-cached DMA page for HCCA, EDs, TDs, and buffers.
    Hc->DmaVirt = (PUCHAR)MmAllocateNonCachedMemory(PAGE_SIZE);
    if (Hc->DmaVirt == NULL) {
        DbgPrint("[macusb] OHCI#%u MmAllocateNonCachedMemory failed\n", Hc->Index);
        return STATUS_INSUFFICIENT_RESOURCES;
    }

    dmaPhys = MmGetPhysicalAddress(Hc->DmaVirt);
    if (dmaPhys.HighPart != 0 || (dmaPhys.LowPart & 0xFFu) != 0) {
        DbgPrint("[macusb] OHCI#%u bad DMA phys=%08x:%08x\n",
            Hc->Index, dmaPhys.HighPart, dmaPhys.LowPart);
        MmFreeNonCachedMemory(Hc->DmaVirt, PAGE_SIZE);
        Hc->DmaVirt = NULL;
        return STATUS_UNSUCCESSFUL;
    }
    Hc->DmaPhys = dmaPhys.LowPart;
    OhciDmaZero(Hc->DmaVirt, 0, PAGE_SIZE);

    // Non-cached bulk payload buffer. Each page gets its own TD, so the pages
    // needn't be physically contiguous, but each must start on a page boundary.
    Hc->BulkBufVirt = (PUCHAR)MmAllocateNonCachedMemory(DMA_BULK_BUF_SIZE);
    if (Hc->BulkBufVirt == NULL) {
        DbgPrint("[macusb] OHCI#%u bulk DMA alloc failed\n", Hc->Index);
        MmFreeNonCachedMemory(Hc->DmaVirt, PAGE_SIZE);
        Hc->DmaVirt = NULL;
        Hc->DmaPhys = 0;
        return STATUS_INSUFFICIENT_RESOURCES;
    }
    for (i = 0; i < DMA_BULK_TD_MAX; i++) {
        dmaPhys = MmGetPhysicalAddress(Hc->BulkBufVirt + i * PAGE_SIZE);
        if (dmaPhys.HighPart != 0 || (dmaPhys.LowPart & (PAGE_SIZE - 1)) != 0) {
            DbgPrint("[macusb] OHCI#%u bad bulk page %u phys=%08x:%08x\n",
                Hc->Index, i, dmaPhys.HighPart, dmaPhys.LowPart);
            MmFreeNonCachedMemory(Hc->BulkBufVirt, DMA_BULK_BUF_SIZE);
            Hc->BulkBufVirt = NULL;
            MmFreeNonCachedMemory(Hc->DmaVirt, PAGE_SIZE);
            Hc->DmaVirt = NULL;
            Hc->DmaPhys = 0;
            return STATUS_UNSUCCESSFUL;
        }
        Hc->BulkPagePhys[i] = dmaPhys.LowPart;
    }
    OhciDmaZero(Hc->BulkBufVirt, 0, DMA_BULK_BUF_SIZE);

    KeInitializeMutex(&Hc->IoMutex, 0);

    DbgPrint("[macusb] OHCI#%u DMA page virt=%p phys=%08x bulkPhys=%08x\n",
        Hc->Index, Hc->DmaVirt, Hc->DmaPhys, Hc->BulkPagePhys[0]);

    // Stop any list processing left active by firmware before resetting.
    OhciWrite32(Hc->MmioBase, OHCI_REG_INTR_DISABLE, 0xFFFFFFFFu);
    if ((ctrl & (OHCI_CTRL_PLE | OHCI_CTRL_IE | OHCI_CTRL_CLE | OHCI_CTRL_BLE)) != 0) {
        OhciWrite32(Hc->MmioBase, OHCI_REG_CONTROL,
            ctrl & ~(OHCI_CTRL_PLE | OHCI_CTRL_IE | OHCI_CTRL_CLE | OHCI_CTRL_BLE));
        OhciSleepMs(2);
    }

    // Save frame interval before reset (or use spec default if unset).
    fi = fminterval & OHCI_FI_MASK;
    if (fi < 0x2000u || fi > 0x3FFFu) {
        fi = OHCI_FI_DEFAULT;
    }

    // Issue OHCI Host Controller Reset (HCR).
    OhciWrite32(Hc->MmioBase, OHCI_REG_CMD_STATUS, OHCI_CMD_HCR);
    timeout = 100; // up to 10 ms (100 * 100 us)
    while ((OhciRead32(Hc->MmioBase, OHCI_REG_CMD_STATUS) & OHCI_CMD_HCR) != 0 && timeout-- > 0) {
        KeStallExecutionProcessor(100);
    }
    if ((OhciRead32(Hc->MmioBase, OHCI_REG_CMD_STATUS) & OHCI_CMD_HCR) != 0) {
        DbgPrint("[macusb] OHCI#%u HostControllerReset timed out!\n", Hc->Index);
        MmFreeNonCachedMemory(Hc->BulkBufVirt, DMA_BULK_BUF_SIZE);
        Hc->BulkBufVirt = NULL;
        MmFreeNonCachedMemory(Hc->DmaVirt, PAGE_SIZE);
        Hc->DmaVirt = NULL;
        Hc->DmaPhys = 0;
        return STATUS_IO_TIMEOUT;
    }

    // Initialize dummy skipped periodic ED and populate all 32 HCCA interrupt slots.
    OhciWrite32(Hc->DmaVirt, DMA_OFF_PERIODIC_DUMMY_ED + OHCI_ED_FLAGS, OHCI_ED_SKIP);
    OhciWrite32(Hc->DmaVirt, DMA_OFF_PERIODIC_DUMMY_ED + OHCI_ED_TAILP, 0);
    OhciWrite32(Hc->DmaVirt, DMA_OFF_PERIODIC_DUMMY_ED + OHCI_ED_HEADP, 0);
    OhciWrite32(Hc->DmaVirt, DMA_OFF_PERIODIC_DUMMY_ED + OHCI_ED_NEXTED, 0);

    for (i = 0; i < 32; i++) {
        OhciWrite32(
            Hc->DmaVirt,
            DMA_OFF_HCCA + OHCI_HCCA_INTR_TABLE(i),
            OhciDmaPhysAt(Hc, DMA_OFF_PERIODIC_DUMMY_ED)
            );
    }

    // Program memory pointers and frame timing.
    OhciWrite32(Hc->MmioBase, OHCI_REG_HCCA, OhciDmaPhysAt(Hc, DMA_OFF_HCCA));
    OhciWrite32(Hc->MmioBase, OHCI_REG_CONTROL_HEAD_ED, 0);
    OhciWrite32(Hc->MmioBase, OHCI_REG_CONTROL_CURRENT_ED, 0);
    OhciWrite32(Hc->MmioBase, OHCI_REG_BULK_HEAD_ED, 0);
    OhciWrite32(Hc->MmioBase, OHCI_REG_BULK_CURRENT_ED, 0);

    {
        ULONG fsmps = ((fi - 210u) * 6u) / 7u;
        ULONG newFmInt = (fsmps << OHCI_FSMPS_SHIFT) | fi;
        OhciWrite32(Hc->MmioBase, OHCI_REG_FM_INTERVAL, newFmInt);
        OhciWrite32(Hc->MmioBase, OHCI_REG_PERIODIC_START, (fi * 9u) / 10u);
    }

    // Polling mode: keep all interrupts masked, clear pending status bits.
    OhciWrite32(Hc->MmioBase, OHCI_REG_INTR_DISABLE, 0xFFFFFFFFu);
    OhciWrite32(Hc->MmioBase, OHCI_REG_INTR_STATUS, 0xFFFFFFFFu);

    // Transition to USBOperational with periodic list enabled (CBSR = 0).
    OhciWrite32(Hc->MmioBase, OHCI_REG_CONTROL, OHCI_CTRL_HCFS_OPERATIONAL | OHCI_CTRL_PLE);

    // KeyLargo/Pangea/Lucent root hubs trip false over-current without NOCP.
    rhDescA = OhciRead32(Hc->MmioBase, OHCI_REG_RH_DESC_A);
    if ((Hc->Errata & OHCI_ERRATA_NOCP) != 0 && (rhDescA & OHCI_RHA_NOCP) == 0) {
        rhDescA |= OHCI_RHA_NOCP;
        OhciWrite32(Hc->MmioBase, OHCI_REG_RH_DESC_A, rhDescA);
    }

    // Read root hub descriptor and power on all downstream ports.
    Hc->NumPorts = rhDescA & OHCI_RHA_NDP_MASK;
    if (Hc->NumPorts > OHCI_MAX_ROOT_PORTS) {
        Hc->NumPorts = OHCI_MAX_ROOT_PORTS;
    }
    potpgt = (rhDescA >> OHCI_RHA_POTPGT_SHIFT) & 0xFFu;
    Hc->PowerOnDelayMs = potpgt * 2u;
    if (Hc->PowerOnDelayMs < 20u) {
        Hc->PowerOnDelayMs = 20u;
    }

    OhciWrite32(Hc->MmioBase, OHCI_REG_RH_STATUS, OHCI_RHS_LPSC);
    for (i = 0; i < Hc->NumPorts; i++) {
        OhciWrite32(Hc->MmioBase, OHCI_REG_RH_PORT_STATUS(i), OHCI_RHPS_PPS);
    }
    OhciSleepMs(Hc->PowerOnDelayMs);

    OhciBootLog(
        "[macusb] OHCI#%u op: ctrl=%08x fm=%04x ports=%u\r\n",
        Hc->Index,
        OhciRead32(Hc->MmioBase, OHCI_REG_CONTROL),
        OhciRead32(Hc->MmioBase, OHCI_REG_FM_NUMBER) & 0xFFFFu,
        Hc->NumPorts
        );

    for (i = 0; i < Hc->NumPorts; i++) {
        ULONG ps = OhciRead32(Hc->MmioBase, OHCI_REG_RH_PORT_STATUS(i));
        DbgPrint("[macusb] OHCI#%u root port %u status=%08x (CCS=%u PES=%u PPS=%u LS=%u CSC=%u)\n",
            Hc->Index, i + 1, ps,
            (ps & OHCI_RHPS_CCS) ? 1 : 0,
            (ps & OHCI_RHPS_PES) ? 1 : 0,
            (ps & OHCI_RHPS_PPS) ? 1 : 0,
            (ps & OHCI_RHPS_LSDA) ? 1 : 0,
            (ps & OHCI_RHPS_CSC) ? 1 : 0
            );
    }

    return STATUS_SUCCESS;
}

VOID OhciShutdownController(POHCI_CONTROLLER Hc) {
    ULONG i;
    if (Hc->MmioBase != NULL) {
        OhciWrite32(Hc->MmioBase, OHCI_REG_INTR_DISABLE, 0xFFFFFFFFu);
        OhciWrite32(Hc->MmioBase, OHCI_REG_CONTROL, OHCI_CTRL_HCFS_RESET);
        MmUnmapIoSpace(Hc->MmioBase, PAGE_SIZE);
        Hc->MmioBase = NULL;
    }
    for (i = 1; i < OHCI_MAX_USB_DEVICES; i++) {
        if (Hc->Devices[i] != NULL) {
            ExFreePool(Hc->Devices[i]);
            Hc->Devices[i] = NULL;
        }
    }
    if (Hc->BulkBufVirt != NULL) {
        MmFreeNonCachedMemory(Hc->BulkBufVirt, DMA_BULK_BUF_SIZE);
        Hc->BulkBufVirt = NULL;
    }
    if (Hc->DmaVirt != NULL) {
        MmFreeNonCachedMemory(Hc->DmaVirt, PAGE_SIZE);
        Hc->DmaVirt = NULL;
        Hc->DmaPhys = 0;
    }
}

static VOID OhciDrainDoneQueueLocked(POHCI_CONTROLLER Hc);

// Wait for Start-of-Frame so the HC drops any cached ED pointer, and drain
// HcDoneHead/HccaDoneHead completely before static Control/Bulk TDs are reused.
static VOID OhciWaitSofAndDrainLocked(POHCI_CONTROLLER Hc) {
    ULONG pass;
    for (pass = 0; pass < 3u; pass++) {
        ULONG wait;
        OhciWrite32(Hc->MmioBase, OHCI_REG_INTR_STATUS, OHCI_INTR_SF);
        for (wait = 0; wait < 40u; wait++) {
            if ((OhciRead32(Hc->MmioBase, OHCI_REG_INTR_STATUS) & OHCI_INTR_SF) != 0) {
                break;
            }
            KeStallExecutionProcessor(50);
        }
        OhciDrainDoneQueueLocked(Hc);
        if (OhciRead32(Hc->MmioBase, OHCI_REG_DONE_HEAD) == 0 &&
            (OhciRead32(Hc->MmioBase, OHCI_REG_INTR_STATUS) & OHCI_INTR_WDH) == 0) {
            break;
        }
    }
}

NTSTATUS OhciControlTransfer(
    POHCI_CONTROLLER Hc,
    UCHAR DevAddr,
    BOOLEAN LowSpeed,
    USHORT MaxPacketSize0,
    const UCHAR SetupPacket[8],
    PVOID DataBuffer,
    ULONG DataLength,
    BOOLEAN DataIn,
    PULONG BytesTransferred
    )
{
    ULONG tdIdx = 0;
    ULONG setupTdOff, dataTdOff = 0, statusTdOff, dummyTdOff;
    ULONG ctrl, headP, tailP, flags, cc;
    ULONG spin;
    NTSTATUS status = STATUS_SUCCESS;
    ULONG transferred = 0;

    if (BytesTransferred != NULL) {
        *BytesTransferred = 0;
    }
    if (DataLength > DMA_CTRL_DATA_MAX) {
        return STATUS_INVALID_PARAMETER;
    }
    if (MaxPacketSize0 == 0) {
        MaxPacketSize0 = 8;
    }

    KeWaitForSingleObject(&Hc->IoMutex, Executive, KernelMode, FALSE, NULL);

    // Drain any already-completed interrupt TDs before starting a control transfer.
    OhciDrainDoneQueueLocked(Hc);

    // Copy 8-byte SETUP packet into DMA page.
    OhciDmaWriteBytes(Hc->DmaVirt, DMA_OFF_CTRL_SETUP, SetupPacket, 8);
    if (DataLength > 0 && !DataIn && DataBuffer != NULL) {
        OhciDmaWriteBytes(Hc->DmaVirt, DMA_OFF_CTRL_DATA, DataBuffer, DataLength);
    }

    // Build TD chain: SETUP -> [DATA] -> STATUS -> DUMMY.
    setupTdOff = DMA_OFF_CTRL_TD(tdIdx++);
    if (DataLength > 0) {
        dataTdOff = DMA_OFF_CTRL_TD(tdIdx++);
    }
    statusTdOff = DMA_OFF_CTRL_TD(tdIdx++);
    dummyTdOff = DMA_OFF_CTRL_TD(tdIdx++);

    // SETUP TD (DATA0, 8 bytes).
    OhciWrite32(Hc->DmaVirt, setupTdOff + OHCI_TD_FLAGS,
        OHCI_TD_DP_SETUP | OHCI_TD_DI_NONE | OHCI_TD_TOGGLE_DATA0 |
        (OHCI_TD_CC_NOT_ACCESSED << OHCI_TD_CC_SHIFT));
    OhciWrite32(Hc->DmaVirt, setupTdOff + OHCI_TD_CBP,
        OhciDmaPhysAt(Hc, DMA_OFF_CTRL_SETUP));
    OhciWrite32(Hc->DmaVirt, setupTdOff + OHCI_TD_BE,
        OhciDmaPhysAt(Hc, DMA_OFF_CTRL_SETUP + 7u));
    OhciWrite32(Hc->DmaVirt, setupTdOff + OHCI_TD_NEXTTD,
        OhciDmaPhysAt(Hc, (DataLength > 0) ? dataTdOff : statusTdOff));

    // Optional DATA TD (starts at DATA1, rounding enabled for short packets).
    if (DataLength > 0) {
        OhciWrite32(Hc->DmaVirt, dataTdOff + OHCI_TD_FLAGS,
            OHCI_TD_ROUNDING |
            (DataIn ? OHCI_TD_DP_IN : OHCI_TD_DP_OUT) |
            OHCI_TD_DI_NONE |
            OHCI_TD_TOGGLE_DATA1 |
            (OHCI_TD_CC_NOT_ACCESSED << OHCI_TD_CC_SHIFT));
        OhciWrite32(Hc->DmaVirt, dataTdOff + OHCI_TD_CBP,
            OhciDmaPhysAt(Hc, DMA_OFF_CTRL_DATA));
        OhciWrite32(Hc->DmaVirt, dataTdOff + OHCI_TD_BE,
            OhciDmaPhysAt(Hc, DMA_OFF_CTRL_DATA + DataLength - 1u));
        OhciWrite32(Hc->DmaVirt, dataTdOff + OHCI_TD_NEXTTD,
            OhciDmaPhysAt(Hc, statusTdOff));
    }

    // STATUS TD (zero-length, DATA1, opposite direction of DATA; IN when no data stage).
    OhciWrite32(Hc->DmaVirt, statusTdOff + OHCI_TD_FLAGS,
        ((DataLength > 0 && DataIn) ? OHCI_TD_DP_OUT : OHCI_TD_DP_IN) |
        OHCI_TD_DI_0 |
        OHCI_TD_TOGGLE_DATA1 |
        (OHCI_TD_CC_NOT_ACCESSED << OHCI_TD_CC_SHIFT));
    OhciWrite32(Hc->DmaVirt, statusTdOff + OHCI_TD_CBP, 0);
    OhciWrite32(Hc->DmaVirt, statusTdOff + OHCI_TD_BE, 0);
    OhciWrite32(Hc->DmaVirt, statusTdOff + OHCI_TD_NEXTTD,
        OhciDmaPhysAt(Hc, dummyTdOff));

    // DUMMY TD.
    OhciDmaZero(Hc->DmaVirt, dummyTdOff, 16);

    // Control ED.
    tailP = OhciDmaPhysAt(Hc, dummyTdOff);
    OhciWrite32(Hc->DmaVirt, DMA_OFF_CTRL_ED + OHCI_ED_FLAGS,
        ((ULONG)DevAddr << OHCI_ED_FA_SHIFT) |
        (0u << OHCI_ED_EN_SHIFT) |
        OHCI_ED_DIR_FROM_TD |
        (LowSpeed ? OHCI_ED_SPEED_LOW : 0u) |
        ((ULONG)MaxPacketSize0 << OHCI_ED_MPS_SHIFT));
    OhciWrite32(Hc->DmaVirt, DMA_OFF_CTRL_ED + OHCI_ED_TAILP, tailP);
    OhciWrite32(Hc->DmaVirt, DMA_OFF_CTRL_ED + OHCI_ED_HEADP,
        OhciDmaPhysAt(Hc, setupTdOff));
    OhciWrite32(Hc->DmaVirt, DMA_OFF_CTRL_ED + OHCI_ED_NEXTED, 0);

    // Kick control list.
    __asm__ __volatile__("sync" ::: "memory");
    OhciWrite32(Hc->MmioBase, OHCI_REG_CONTROL_HEAD_ED,
        OhciDmaPhysAt(Hc, DMA_OFF_CTRL_ED));
    OhciWrite32(Hc->MmioBase, OHCI_REG_CONTROL_CURRENT_ED, 0);
    ctrl = OhciRead32(Hc->MmioBase, OHCI_REG_CONTROL);
    OhciWrite32(Hc->MmioBase, OHCI_REG_CONTROL, ctrl | OHCI_CTRL_CLE);
    OhciWrite32(Hc->MmioBase, OHCI_REG_CMD_STATUS, OHCI_CMD_CLF);

    // Poll until HeadP reaches TailP or ED halts.
    // Spin briefly (up to 2 ms) first so fast QEMU transfers finish immediately,
    // then sleep in 10 ms steps up to ~1000 ms.
    for (spin = 0; spin < 120; spin++) {
        headP = OhciRead32(Hc->DmaVirt, DMA_OFF_CTRL_ED + OHCI_ED_HEADP);
        if ((headP & OHCI_ED_PTR_MASK) == tailP || (headP & OHCI_ED_HEADP_HALTED) != 0) {
            break;
        }
        if (spin < 20) {
            KeStallExecutionProcessor(100);
        } else {
            OhciSleepMs(10);
        }
    }

    // Stop control list and wait for SOF + full DoneHead drain before reusing static TDs.
    ctrl = OhciRead32(Hc->MmioBase, OHCI_REG_CONTROL);
    OhciWrite32(Hc->MmioBase, OHCI_REG_CONTROL, ctrl & ~OHCI_CTRL_CLE);
    OhciWaitSofAndDrainLocked(Hc);
    OhciWrite32(Hc->MmioBase, OHCI_REG_CONTROL_HEAD_ED, 0);
    OhciWrite32(Hc->MmioBase, OHCI_REG_CONTROL_CURRENT_ED, 0);

    headP = OhciRead32(Hc->DmaVirt, DMA_OFF_CTRL_ED + OHCI_ED_HEADP);
    if ((headP & OHCI_ED_HEADP_HALTED) != 0) {
        ULONG setupCc = (OhciRead32(Hc->DmaVirt, setupTdOff + OHCI_TD_FLAGS) >> OHCI_TD_CC_SHIFT) & 0xFu;
        ULONG dataCc = (DataLength > 0)
            ? ((OhciRead32(Hc->DmaVirt, dataTdOff + OHCI_TD_FLAGS) >> OHCI_TD_CC_SHIFT) & 0xFu)
            : 0;
        ULONG statusCc = (OhciRead32(Hc->DmaVirt, statusTdOff + OHCI_TD_FLAGS) >> OHCI_TD_CC_SHIFT) & 0xFu;
        DbgPrint(
            "[macusb] OHCI#%u ctrl HALTED dev=%u req=%02x.%02x setupCC=%u dataCC=%u statusCC=%u\n",
            Hc->Index, DevAddr, SetupPacket[0], SetupPacket[1], setupCc, dataCc, statusCc
            );
        KeReleaseMutex(&Hc->IoMutex, FALSE);
        return STATUS_IO_DEVICE_ERROR;
    }

    if ((headP & OHCI_ED_PTR_MASK) != tailP) {
        DbgPrint(
            "[macusb] OHCI#%u ctrl TIMEOUT dev=%u req=%02x.%02x headP=%08x tailP=%08x HcCtrl=%08x IntSt=%08x\n",
            Hc->Index, DevAddr, SetupPacket[0], SetupPacket[1],
            headP, tailP,
            OhciRead32(Hc->MmioBase, OHCI_REG_CONTROL),
            OhciRead32(Hc->MmioBase, OHCI_REG_INTR_STATUS)
            );
        KeReleaseMutex(&Hc->IoMutex, FALSE);
        return STATUS_IO_TIMEOUT;
    }

    flags = OhciRead32(Hc->DmaVirt, statusTdOff + OHCI_TD_FLAGS);
    cc = (flags >> OHCI_TD_CC_SHIFT) & 0xFu;
    if (cc != OHCI_TD_CC_NOERROR) {
        DbgPrint("[macusb] OHCI#%u ctrl status CC=%u dev=%u req=%02x.%02x\n",
            Hc->Index, cc, DevAddr, SetupPacket[0], SetupPacket[1]);
        KeReleaseMutex(&Hc->IoMutex, FALSE);
        return STATUS_IO_DEVICE_ERROR;
    }

    if (DataLength > 0) {
        ULONG cbp = OhciRead32(Hc->DmaVirt, dataTdOff + OHCI_TD_CBP);
        ULONG dataPhys = OhciDmaPhysAt(Hc, DMA_OFF_CTRL_DATA);
        if (cbp == 0) {
            transferred = DataLength;
        } else if (cbp >= dataPhys && (cbp - dataPhys) <= DataLength) {
            transferred = cbp - dataPhys;
        } else {
            transferred = DataLength;
        }

        if (DataIn && DataBuffer != NULL && transferred > 0) {
            OhciDmaReadBytes(DataBuffer, Hc->DmaVirt, DMA_OFF_CTRL_DATA, transferred);
        }
    }

    KeReleaseMutex(&Hc->IoMutex, FALSE);
    if (BytesTransferred != NULL) {
        *BytesTransferred = transferred;
    }
    return status;
}

// debt: the 3 TD cutoff assumes full speed's ~1 KB per ms, about 4 ms per TD.
// A slower stick spins (up to the cap) on its last TDs; revisit if one shows up.
#define BULK_SLEEP_MIN_TDS      3u
#define BULK_SPIN_MAX_STEPS     200u  // 100 us each, 20 ms
#define BULK_TIMEOUT_100NS      (5LL * 1000 * 1000 * 10)

NTSTATUS OhciBulkTransfer(
    POHCI_CONTROLLER Hc,
    UCHAR DevAddr,
    UCHAR Endpoint,
    BOOLEAN DataIn,
    USHORT MaxPacketSize,
    PUCHAR DataToggle,
    PVOID DataBuffer,
    ULONG DataLength,
    PULONG BytesTransferred,
    BOOLEAN *StalledOut
    )
{
    PUCHAR ptr = (PUCHAR)DataBuffer;
    ULONG remaining = DataLength;
    ULONG totalTransferred = 0;
    BOOLEAN firstIter = TRUE;

    if (BytesTransferred != NULL) {
        *BytesTransferred = 0;
    }
    if (StalledOut != NULL) {
        *StalledOut = FALSE;
    }
    if (Hc == NULL || Hc->MmioBase == NULL || Hc->BulkBufVirt == NULL) {
        return STATUS_DEVICE_NOT_CONNECTED;
    }
    if (MaxPacketSize == 0) {
        MaxPacketSize = 64;
    }

    while (remaining > 0 || firstIter) {
        // Keep Bulk OUT TDs <= 1024 B (16 x 64 B packets): QEMU's hcd-ohci.c trips
        // ED_LINK_LIMIT (32) and raises OHCI_INTR_UE if a single OUT TD exceeds 32 packets.
        ULONG maxChunk = DataIn ? DMA_BULK_BUF_SIZE : 1024u;
        ULONG chunk = (remaining > maxChunk) ? maxChunk : remaining;
        // a zero-length transfer still needs one TD
        ULONG tdCount = (chunk > 0) ? (chunk + PAGE_SIZE - 1u) / PAGE_SIZE : 1u;
        ULONG firstTdPhys = OhciDmaPhysAt(Hc, DMA_OFF_BULK_TD(0));
        ULONG dummyPhys = OhciDmaPhysAt(Hc, DMA_OFF_BULK_TD(tdCount));
        ULONG ctrl, headP, i;
        ULONG cc = OHCI_TD_CC_NOERROR;
        ULONG got = 0;
        ULONG spins = 0;
        BOOLEAN halted;
        LARGE_INTEGER now, deadline;
        UCHAR toggle = (DataToggle != NULL) ? (*DataToggle & 1u) : 0u;

        firstIter = FALSE;
        KeWaitForSingleObject(&Hc->IoMutex, Executive, KernelMode, FALSE, NULL);
        OhciDrainDoneQueueLocked(Hc);

        if (!DataIn && chunk > 0) {
            OhciDmaWriteBytes(Hc->BulkBufVirt, 0, ptr, chunk);
        }

        // One TD per page, toggles carried by the ED. Only the last TD rounds,
        // like Linux's ohci-q.c: a short packet on an earlier one halts the ED
        // with DATA_UNDERRUN instead of letting the next TD swallow the CSW.
        for (i = 0; i < tdCount; i++) {
            ULONG tdOff = DMA_OFF_BULK_TD(i);
            ULONG len = chunk - i * PAGE_SIZE;
            BOOLEAN last = (BOOLEAN)(i + 1u == tdCount);
            if (len > PAGE_SIZE) {
                len = PAGE_SIZE;
            }
            OhciWrite32(Hc->DmaVirt, tdOff + OHCI_TD_FLAGS,
                (DataIn ? OHCI_TD_DP_IN : OHCI_TD_DP_OUT) |
                (last ? (OHCI_TD_ROUNDING | OHCI_TD_DI_0) : OHCI_TD_DI_NONE) |
                OHCI_TD_TOGGLE_ED |
                (OHCI_TD_CC_NOT_ACCESSED << OHCI_TD_CC_SHIFT));
            OhciWrite32(Hc->DmaVirt, tdOff + OHCI_TD_CBP,
                (len > 0) ? Hc->BulkPagePhys[i] : 0u);
            OhciWrite32(Hc->DmaVirt, tdOff + OHCI_TD_BE,
                (len > 0) ? (Hc->BulkPagePhys[i] + len - 1u) : 0u);
            OhciWrite32(Hc->DmaVirt, tdOff + OHCI_TD_NEXTTD,
                OhciDmaPhysAt(Hc, DMA_OFF_BULK_TD(i + 1u)));
        }

        OhciDmaZero(Hc->DmaVirt, DMA_OFF_BULK_TD(tdCount), 16);

        OhciWrite32(Hc->DmaVirt, DMA_OFF_BULK_ED + OHCI_ED_FLAGS,
            ((ULONG)DevAddr << OHCI_ED_FA_SHIFT) |
            ((ULONG)(Endpoint & 0x0Fu) << OHCI_ED_EN_SHIFT) |
            OHCI_ED_DIR_FROM_TD |
            ((ULONG)MaxPacketSize << OHCI_ED_MPS_SHIFT));
        OhciWrite32(Hc->DmaVirt, DMA_OFF_BULK_ED + OHCI_ED_TAILP, dummyPhys);
        OhciWrite32(Hc->DmaVirt, DMA_OFF_BULK_ED + OHCI_ED_HEADP,
            firstTdPhys | (toggle ? OHCI_ED_HEADP_TOGGLE : 0u));
        OhciWrite32(Hc->DmaVirt, DMA_OFF_BULK_ED + OHCI_ED_NEXTED, 0);

        __asm__ __volatile__("sync" ::: "memory");
        OhciWrite32(Hc->MmioBase, OHCI_REG_BULK_HEAD_ED, OhciDmaPhysAt(Hc, DMA_OFF_BULK_ED));
        OhciWrite32(Hc->MmioBase, OHCI_REG_BULK_CURRENT_ED, 0);
        ctrl = OhciRead32(Hc->MmioBase, OHCI_REG_CONTROL);
        OhciWrite32(Hc->MmioBase, OHCI_REG_CONTROL, ctrl | OHCI_CTRL_BLE);
        OhciWrite32(Hc->MmioBase, OHCI_REG_CMD_STATUS, OHCI_CMD_BLF);

        KeQuerySystemTime(&deadline);
        deadline.QuadPart += BULK_TIMEOUT_100NS;
        for (;;) {
            ULONG tdsLeft;
            headP = OhciRead32(Hc->DmaVirt, DMA_OFF_BULK_ED + OHCI_ED_HEADP);
            if ((headP & OHCI_ED_PTR_MASK) == dummyPhys || (headP & OHCI_ED_HEADP_HALTED) != 0) {
                break;
            }
            KeQuerySystemTime(&now);
            if (now.QuadPart > deadline.QuadPart) {
                break;
            }
            // Any sleep lasts until the next 10 ms clock tick, so only sleep
            // while plenty is still queued and spin out the tail end.
            tdsLeft = (dummyPhys - (headP & OHCI_ED_PTR_MASK)) / 16u;
            if (tdsLeft >= BULK_SLEEP_MIN_TDS || spins >= BULK_SPIN_MAX_STEPS) {
                OhciDrainDoneQueueLocked(Hc);
                OhciSleepMs(1);
            } else {
                spins++;
                KeStallExecutionProcessor(100);
            }
        }

        ctrl = OhciRead32(Hc->MmioBase, OHCI_REG_CONTROL);
        OhciWrite32(Hc->MmioBase, OHCI_REG_CONTROL, ctrl & ~OHCI_CTRL_BLE);
        OhciWaitSofAndDrainLocked(Hc);
        OhciWrite32(Hc->MmioBase, OHCI_REG_BULK_HEAD_ED, 0);
        OhciWrite32(Hc->MmioBase, OHCI_REG_BULK_CURRENT_ED, 0);

        headP = OhciRead32(Hc->DmaVirt, DMA_OFF_BULK_ED + OHCI_ED_HEADP);
        if (DataToggle != NULL) {
            *DataToggle = (UCHAR)((headP & OHCI_ED_HEADP_TOGGLE) ? 1u : 0u);
        }

        // Retired TDs carry a real CC; the rest still say NOT_ACCESSED. CBP is 0
        // once a TD is full, else the next byte it would have written.
        for (i = 0; i < tdCount; i++) {
            ULONG tdOff = DMA_OFF_BULK_TD(i);
            ULONG tdCc = (OhciRead32(Hc->DmaVirt, tdOff + OHCI_TD_FLAGS) >> OHCI_TD_CC_SHIFT) & 0xFu;
            ULONG len = chunk - i * PAGE_SIZE;
            ULONG cbp;
            if (tdCc == OHCI_TD_CC_NOT_ACCESSED) {
                break;
            }
            if (len > PAGE_SIZE) {
                len = PAGE_SIZE;
            }
            cbp = OhciRead32(Hc->DmaVirt, tdOff + OHCI_TD_CBP);
            if (len > 0 && cbp == 0) {
                got += len;
            } else if (len > 0 && cbp >= Hc->BulkPagePhys[i] && (cbp - Hc->BulkPagePhys[i]) <= len) {
                got += cbp - Hc->BulkPagePhys[i];
            }
            if (tdCc != OHCI_TD_CC_NOERROR) {
                cc = tdCc;
                break;
            }
        }
        halted = (BOOLEAN)((headP & OHCI_ED_HEADP_HALTED) != 0);

        if (!halted && (headP & OHCI_ED_PTR_MASK) != dummyPhys) {
            DbgPrint("[macusb] OHCI#%u bulk TIMEOUT dev=%u ep=%u %s len=%u\n",
                Hc->Index, DevAddr, Endpoint & 0x0Fu, DataIn ? "IN" : "OUT", chunk);
            KeReleaseMutex(&Hc->IoMutex, FALSE);
            if (BytesTransferred != NULL) {
                *BytesTransferred = totalTransferred;
            }
            return STATUS_IO_TIMEOUT;
        }

        // A DATA_UNDERRUN halt is a short packet on a TD without rounding: the
        // device sent less than asked, which BOT allows, so it's a short read.
        if (cc != OHCI_TD_CC_DATA_UNDERRUN && (cc != OHCI_TD_CC_NOERROR || halted)) {
            DbgPrint("[macusb] OHCI#%u bulk ERR dev=%u ep=%u %s len=%u cc=%u headP=%08x\n",
                Hc->Index, DevAddr, Endpoint & 0x0Fu, DataIn ? "IN" : "OUT", chunk, cc, headP);
            if (cc == OHCI_TD_CC_STALL && StalledOut != NULL) {
                *StalledOut = TRUE;
            }
            KeReleaseMutex(&Hc->IoMutex, FALSE);
            if (BytesTransferred != NULL) {
                *BytesTransferred = totalTransferred;
            }
            return STATUS_IO_DEVICE_ERROR;
        }

        if (DataIn && got > 0) {
            OhciDmaReadBytes(ptr, Hc->BulkBufVirt, 0, got);
        }

        KeReleaseMutex(&Hc->IoMutex, FALSE);

        totalTransferred += got;
        ptr += got;
        remaining -= got;

        // Short packet terminates a bulk transfer early per USB 1.1 spec.
        if (got < chunk) {
            break;
        }
    }

    if (BytesTransferred != NULL) {
        *BytesTransferred = totalTransferred;
    }
    return STATUS_SUCCESS;
}

static VOID OhciFillIntrTd(POHCI_CONTROLLER Hc, ULONG SlotIdx, ULONG TdIdx, ULONG BufIdx, ULONG NextTdIdx) {
    POHCI_INTR_SLOT slot = &Hc->IntrSlots[SlotIdx];
    ULONG slotOff = OhciSlotOffset(SlotIdx);
    ULONG tdOff = slotOff + DMA_INTR_OFF_TD(TdIdx);
    ULONG bufOff = slotOff + DMA_INTR_OFF_BUF(BufIdx);
    ULONG nextOff = slotOff + DMA_INTR_OFF_TD(NextTdIdx);

    slot->TdBufIndex[TdIdx] = (UCHAR)BufIdx;

    OhciWrite32(Hc->DmaVirt, tdOff + OHCI_TD_FLAGS,
        OHCI_TD_ROUNDING |
        OHCI_TD_DP_IN |
        OHCI_TD_DI_0 |
        OHCI_TD_TOGGLE_ED |
        (OHCI_TD_CC_NOT_ACCESSED << OHCI_TD_CC_SHIFT));
    OhciWrite32(Hc->DmaVirt, tdOff + OHCI_TD_CBP, OhciDmaPhysAt(Hc, bufOff));
    OhciWrite32(Hc->DmaVirt, tdOff + OHCI_TD_BE, OhciDmaPhysAt(Hc, bufOff + slot->RequestLen - 1u));
    OhciWrite32(Hc->DmaVirt, tdOff + OHCI_TD_NEXTTD, OhciDmaPhysAt(Hc, nextOff));
}

static VOID OhciRebuildPeriodicChain(POHCI_CONTROLLER Hc) {
    ULONG headPhys = OhciDmaPhysAt(Hc, DMA_OFF_PERIODIC_DUMMY_ED);
    LONG s;
    ULONG i;

    // Chain all active interrupt EDs in front of PeriodicDummyEd.
    for (s = OHCI_MAX_INTR_SLOTS - 1; s >= 0; s--) {
        if (Hc->IntrSlots[s].InUse) {
            ULONG edOff = OhciSlotOffset((ULONG)s) + DMA_INTR_OFF_ED;
            OhciWrite32(Hc->DmaVirt, edOff + OHCI_ED_NEXTED, headPhys);
            headPhys = OhciDmaPhysAt(Hc, edOff);
        }
    }

    // Install into every 4th HCCA slot (~4 ms polling interval for smooth mouse tracking).
    for (i = 0; i < 32; i++) {
        ULONG entry = ((i & 3u) == 0) ? headPhys : OhciDmaPhysAt(Hc, DMA_OFF_PERIODIC_DUMMY_ED);
        OhciWrite32(Hc->DmaVirt, DMA_OFF_HCCA + OHCI_HCCA_INTR_TABLE(i), entry);
    }
}

LONG OhciOpenIntrEndpoint(
    POHCI_CONTROLLER Hc,
    UCHAR DevAddr,
    UCHAR Endpoint,
    BOOLEAN LowSpeed,
    USHORT MaxPacketSize,
    ULONG RequestLen,
    OHCI_INTR_CALLBACK Callback,
    PVOID CallbackContext
    )
{
    LONG slotIdx = -1;
    ULONG i;
    ULONG slotOff, edOff, dummyOff;
    POHCI_INTR_SLOT slot;

    KeWaitForSingleObject(&Hc->IoMutex, Executive, KernelMode, FALSE, NULL);

    for (i = 0; i < OHCI_MAX_INTR_SLOTS; i++) {
        if (!Hc->IntrSlots[i].InUse) {
            slotIdx = (LONG)i;
            break;
        }
    }
    if (slotIdx < 0) {
        KeReleaseMutex(&Hc->IoMutex, FALSE);
        DbgPrint("[macusb] OHCI#%u no free interrupt endpoint slots\n", Hc->Index);
        return -1;
    }

    if (RequestLen == 0) {
        RequestLen = 8;
    }
    if (RequestLen > DMA_INTR_BUF_SIZE) {
        RequestLen = DMA_INTR_BUF_SIZE;
    }
    if (MaxPacketSize == 0) {
        MaxPacketSize = (USHORT)RequestLen;
    }

    slot = &Hc->IntrSlots[slotIdx];
    RtlZeroMemory(slot, sizeof(*slot));
    slot->InUse = TRUE;
    slot->DevAddr = DevAddr;
    slot->Endpoint = Endpoint & 0x0Fu;
    slot->MaxPacketSize = (UCHAR)MaxPacketSize;
    slot->LowSpeed = LowSpeed;
    slot->RequestLen = RequestLen;
    slot->TailTdIndex = DMA_INTR_BUF_COUNT; // TD 7 is initial dummy
    slot->Callback = Callback;
    slot->CallbackContext = CallbackContext;

    slotOff = OhciSlotOffset((ULONG)slotIdx);
    OhciDmaZero(Hc->DmaVirt, slotOff, DMA_INTR_SLOT_STRIDE);

    // Fill 7 active TDs (0..6) pointing sequentially to dummy TD 7.
    for (i = 0; i < DMA_INTR_BUF_COUNT; i++) {
        OhciFillIntrTd(Hc, (ULONG)slotIdx, i, i, i + 1u);
    }
    slot->TdBufIndex[DMA_INTR_BUF_COUNT] = 0xFF;
    dummyOff = slotOff + DMA_INTR_OFF_TD(DMA_INTR_BUF_COUNT);
    OhciDmaZero(Hc->DmaVirt, dummyOff, 16);

    // Populate ED.
    edOff = slotOff + DMA_INTR_OFF_ED;
    OhciWrite32(Hc->DmaVirt, edOff + OHCI_ED_FLAGS,
        ((ULONG)DevAddr << OHCI_ED_FA_SHIFT) |
        ((ULONG)(Endpoint & 0x0Fu) << OHCI_ED_EN_SHIFT) |
        OHCI_ED_DIR_IN |
        (LowSpeed ? OHCI_ED_SPEED_LOW : 0u) |
        ((ULONG)MaxPacketSize << OHCI_ED_MPS_SHIFT));
    OhciWrite32(Hc->DmaVirt, edOff + OHCI_ED_TAILP, OhciDmaPhysAt(Hc, dummyOff));
    OhciWrite32(Hc->DmaVirt, edOff + OHCI_ED_HEADP,
        OhciDmaPhysAt(Hc, slotOff + DMA_INTR_OFF_TD(0)));

    OhciRebuildPeriodicChain(Hc);
    Hc->ActiveIntrMask |= (1u << (ULONG)slotIdx);
    KeReleaseMutex(&Hc->IoMutex, FALSE);

    DbgPrint("[macusb] OHCI#%u opened intr slot %d: dev=%u ep=%u IN mps=%u req=%u %s\n",
        Hc->Index, slotIdx, DevAddr, Endpoint & 0x0Fu, MaxPacketSize, RequestLen,
        LowSpeed ? "LS" : "FS");
    return slotIdx;
}

VOID OhciCloseIntrEndpoint(POHCI_CONTROLLER Hc, LONG SlotIndex) {
    ULONG edOff;
    if (SlotIndex < 0 || SlotIndex >= OHCI_MAX_INTR_SLOTS) {
        return;
    }

    KeWaitForSingleObject(&Hc->IoMutex, Executive, KernelMode, FALSE, NULL);
    if (!Hc->IntrSlots[SlotIndex].InUse) {
        KeReleaseMutex(&Hc->IoMutex, FALSE);
        return;
    }

    edOff = OhciSlotOffset((ULONG)SlotIndex) + DMA_INTR_OFF_ED;
    OhciWrite32(Hc->DmaVirt, edOff + OHCI_ED_FLAGS,
        OhciRead32(Hc->DmaVirt, edOff + OHCI_ED_FLAGS) | OHCI_ED_SKIP);

    Hc->IntrSlots[SlotIndex].InUse = FALSE;
    Hc->IntrSlots[SlotIndex].Callback = NULL;
    Hc->IntrSlots[SlotIndex].CallbackContext = NULL;
    Hc->ActiveIntrMask &= ~(1u << (ULONG)SlotIndex);
    OhciRebuildPeriodicChain(Hc);
    OhciWaitSofAndDrainLocked(Hc);
    KeReleaseMutex(&Hc->IoMutex, FALSE);
}

VOID OhciClearIntrHalt(POHCI_CONTROLLER Hc, LONG SlotIndex, BOOLEAN ResetToggle) {
    ULONG edOff, headP, clearMask;
    if (SlotIndex < 0 || SlotIndex >= OHCI_MAX_INTR_SLOTS) {
        return;
    }

    KeWaitForSingleObject(&Hc->IoMutex, Executive, KernelMode, FALSE, NULL);
    if (!Hc->IntrSlots[SlotIndex].InUse) {
        KeReleaseMutex(&Hc->IoMutex, FALSE);
        return;
    }

    edOff = OhciSlotOffset((ULONG)SlotIndex) + DMA_INTR_OFF_ED;
    headP = OhciRead32(Hc->DmaVirt, edOff + OHCI_ED_HEADP);
    clearMask = OHCI_ED_HEADP_HALTED | (ResetToggle ? OHCI_ED_HEADP_TOGGLE : 0u);
    OhciWrite32(Hc->DmaVirt, edOff + OHCI_ED_HEADP, headP & ~clearMask);
    KeReleaseMutex(&Hc->IoMutex, FALSE);
}

VOID OhciCheckHealth(POHCI_CONTROLLER Hc) {
    ULONG intrStatus;
    BOOLEAN ue;
    BOOLEAN hccaStalled = FALSE;
    ULONG hwFrame = 0, hccaFrame = 0;

    KeWaitForSingleObject(&Hc->IoMutex, Executive, KernelMode, FALSE, NULL);

    intrStatus = OhciRead32(Hc->MmioBase, OHCI_REG_INTR_STATUS);
    ue = (BOOLEAN)((intrStatus & OHCI_INTR_UE) != 0);

    if ((Hc->Errata & OHCI_ERRATA_HCCA_STALL) != 0) {
        USHORT diff;
        hwFrame = OhciRead32(Hc->MmioBase, OHCI_REG_FM_NUMBER) & 0xFFFFu;
        hccaFrame = OhciRead32(Hc->DmaVirt, DMA_OFF_HCCA + OHCI_HCCA_FRAME_NUMBER) & 0xFFFFu;
        diff = (USHORT)(hwFrame - hccaFrame);
        if (diff > 5u && diff < 0x8000u) {
            hccaStalled = TRUE;
        }
    }

    if (!ue && !hccaStalled) {
        KeReleaseMutex(&Hc->IoMutex, FALSE);
        return;
    }

    DbgPrint(
        "[macusb] OHCI#%u recovery triggered (UE=%u hccaStall=%u hwFm=%04x hccaFm=%04x)\n",
        Hc->Index, ue ? 1u : 0u, hccaStalled ? 1u : 0u, hwFrame, hccaFrame
        );

    {
        ULONG savedCtrl = OhciRead32(Hc->MmioBase, OHCI_REG_CONTROL);
        ULONG savedFmInterval = OhciRead32(Hc->MmioBase, OHCI_REG_FM_INTERVAL);
        ULONG savedBulkHead = OhciRead32(Hc->MmioBase, OHCI_REG_BULK_HEAD_ED);
        ULONG savedCtrlHead = OhciRead32(Hc->MmioBase, OHCI_REG_CONTROL_HEAD_ED);
        ULONG savedPerStart = OhciRead32(Hc->MmioBase, OHCI_REG_PERIODIC_START);
        ULONG savedIntrEn = OhciRead32(Hc->MmioBase, OHCI_REG_INTR_ENABLE);
        ULONG savedFmNum = OhciRead32(Hc->MmioBase, OHCI_REG_FM_NUMBER);
        ULONG savedHcca = OhciRead32(Hc->MmioBase, OHCI_REG_HCCA);
        ULONG listBits = savedCtrl & (OHCI_CTRL_PLE | OHCI_CTRL_IE | OHCI_CTRL_CLE | OHCI_CTRL_BLE);
        ULONG resumeMs = ((Hc->Errata & OHCI_ERRATA_LONG_RESUME) != 0) ? 35u : 20u;

        OhciWrite32(Hc->MmioBase, OHCI_REG_CMD_STATUS, OHCI_CMD_HCR);
        OhciSleepMs(3);

        OhciWrite32(Hc->MmioBase, OHCI_REG_FM_NUMBER, savedFmNum);
        OhciWrite32(Hc->MmioBase, OHCI_REG_INTR_ENABLE, savedIntrEn);
        OhciWrite32(Hc->MmioBase, OHCI_REG_PERIODIC_START, savedPerStart);
        OhciWrite32(Hc->MmioBase, OHCI_REG_BULK_HEAD_ED, savedBulkHead);
        OhciWrite32(Hc->MmioBase, OHCI_REG_CONTROL_HEAD_ED, savedCtrlHead);
        OhciWrite32(Hc->MmioBase, OHCI_REG_HCCA, savedHcca);
        OhciWrite32(Hc->MmioBase, OHCI_REG_FM_INTERVAL, savedFmInterval);

        OhciWrite32(Hc->MmioBase, OHCI_REG_CONTROL, OHCI_CTRL_HCFS_RESUME);
        OhciSleepMs(resumeMs);
        OhciWrite32(Hc->MmioBase, OHCI_REG_CONTROL, OHCI_CTRL_HCFS_OPERATIONAL);
        OhciSleepMs(3);
        OhciWrite32(Hc->MmioBase, OHCI_REG_CONTROL, OHCI_CTRL_HCFS_OPERATIONAL | listBits);

        if ((Hc->Errata & OHCI_ERRATA_NOCP) != 0) {
            ULONG rhDescA = OhciRead32(Hc->MmioBase, OHCI_REG_RH_DESC_A);
            OhciWrite32(Hc->MmioBase, OHCI_REG_RH_DESC_A, rhDescA | OHCI_RHA_NOCP);
        }
        OhciWrite32(Hc->MmioBase, OHCI_REG_INTR_STATUS, OHCI_INTR_UE);
    }
    KeReleaseMutex(&Hc->IoMutex, FALSE);
}

static VOID OhciDrainDoneQueueLocked(POHCI_CONTROLLER Hc) {
    ULONG intrStatus;
    ULONG donePhys;
    ULONG reversed[96];
    ULONG count = 0;
    LONG i;

    intrStatus = OhciRead32(Hc->MmioBase, OHCI_REG_INTR_STATUS);
    if ((intrStatus & OHCI_INTR_WDH) == 0) {
        return;
    }

    // Must read HccaDoneHead BEFORE clearing WDH in HcInterruptStatus!
    donePhys = OhciRead32(Hc->DmaVirt, DMA_OFF_HCCA + OHCI_HCCA_DONE_HEAD) & OHCI_ED_PTR_MASK;
    OhciWrite32(Hc->DmaVirt, DMA_OFF_HCCA + OHCI_HCCA_DONE_HEAD, 0);
    OhciWrite32(Hc->MmioBase, OHCI_REG_INTR_STATUS, OHCI_INTR_WDH);

    // Collect done TDs (OHCI prepends them, so the list is in reverse chronological order).
    while (donePhys != 0 && count < 96) {
        ULONG off;
        if (donePhys < Hc->DmaPhys || (donePhys - Hc->DmaPhys) >= PAGE_SIZE) {
            DbgPrint("[macusb] OHCI#%u bogus done TD phys=%08x\n", Hc->Index, donePhys);
            break;
        }
        off = donePhys - Hc->DmaPhys;
        reversed[count++] = off;
        donePhys = OhciRead32(Hc->DmaVirt, off + OHCI_TD_NEXTTD) & OHCI_ED_PTR_MASK;
    }

    // Process oldest to newest.
    for (i = (LONG)count - 1; i >= 0; i--) {
        ULONG off = reversed[i];
        ULONG rel, slotIdx, tdOffInSlot, tdIdx;
        POHCI_INTR_SLOT slot;
        ULONG flags, cbp, cc, bufIdx, bufOff, bufPhys, actualLen;
        ULONG oldTail, edOff;
        UCHAR report[DMA_INTR_BUF_SIZE];

        if (off < DMA_OFF_INTR_BASE) {
            // Control or bulk TD; their transfer functions read them directly.
            continue;
        }

        rel = off - DMA_OFF_INTR_BASE;
        slotIdx = rel / DMA_INTR_SLOT_STRIDE;
        tdOffInSlot = rel % DMA_INTR_SLOT_STRIDE;
        if (slotIdx >= OHCI_MAX_INTR_SLOTS ||
            tdOffInSlot < DMA_INTR_OFF_TD(0) ||
            tdOffInSlot >= DMA_INTR_OFF_TD(DMA_INTR_TD_COUNT)) {
            continue;
        }

        slot = &Hc->IntrSlots[slotIdx];
        if (!slot->InUse) {
            continue;
        }

        tdIdx = (tdOffInSlot - DMA_INTR_OFF_TD(0)) / 16u;
        bufIdx = slot->TdBufIndex[tdIdx];
        if (bufIdx >= DMA_INTR_BUF_COUNT) {
            continue;
        }

        flags = OhciRead32(Hc->DmaVirt, off + OHCI_TD_FLAGS);
        cbp = OhciRead32(Hc->DmaVirt, off + OHCI_TD_CBP);
        cc = (flags >> OHCI_TD_CC_SHIFT) & 0xFu;

        bufOff = OhciSlotOffset(slotIdx) + DMA_INTR_OFF_BUF(bufIdx);
        bufPhys = OhciDmaPhysAt(Hc, bufOff);

        if (cc == OHCI_TD_CC_NOERROR || cc == OHCI_TD_CC_DATA_UNDERRUN) {
            slot->StallRetries = 0;
            if (cbp == 0) {
                actualLen = slot->RequestLen;
            } else if (cbp >= bufPhys && (cbp - bufPhys) <= slot->RequestLen) {
                actualLen = cbp - bufPhys;
            } else {
                actualLen = 0;
            }
            if (actualLen > DMA_INTR_BUF_SIZE) {
                actualLen = DMA_INTR_BUF_SIZE;
            }
            if (actualLen > 0) {
                OhciDmaReadBytes(report, Hc->DmaVirt, bufOff, actualLen);
                if (slot->Callback != NULL) {
                    slot->Callback(slot->CallbackContext, report, actualLen);
                }
            }
        } else {
            DbgPrint("[macusb] OHCI#%u intr slot %u dev=%u TD error CC=%u\n",
                Hc->Index, slotIdx, slot->DevAddr, cc);
            slot->LastErrorCc = (UCHAR)cc;
            slot->NeedsRecovery = TRUE;
        }

        // Recycle completed TD as the new dummy tail TD, and turn old dummy TD into active TD.
        oldTail = slot->TailTdIndex;
        OhciDmaZero(Hc->DmaVirt, off, 16);
        slot->TdBufIndex[tdIdx] = 0xFF;
        slot->TailTdIndex = tdIdx;

        OhciFillIntrTd(Hc, slotIdx, oldTail, bufIdx, tdIdx);

        edOff = OhciSlotOffset(slotIdx) + DMA_INTR_OFF_ED;
        OhciWrite32(Hc->DmaVirt, edOff + OHCI_ED_TAILP, OhciDmaPhysAt(Hc, off));
        if ((OhciRead32(Hc->DmaVirt, edOff + OHCI_ED_HEADP) & OHCI_ED_HEADP_HALTED) != 0) {
            slot->NeedsRecovery = TRUE;
        }
    }
}

VOID OhciDrainDoneQueue(POHCI_CONTROLLER Hc) {
    KeWaitForSingleObject(&Hc->IoMutex, Executive, KernelMode, FALSE, NULL);
    OhciDrainDoneQueueLocked(Hc);
    KeReleaseMutex(&Hc->IoMutex, FALSE);
}

static BOOLEAN OhciResetRootPort(POHCI_CONTROLLER Hc, ULONG PortIdx) {
    ULONG ps;
    ULONG waitMs;

    ps = OhciRead32(Hc->MmioBase, OHCI_REG_RH_PORT_STATUS(PortIdx));
    if ((ps & OHCI_RHPS_CCS) == 0) {
        return FALSE;
    }

    // Clear any stale CSC/PRSC before reset.
    OhciWrite32(Hc->MmioBase, OHCI_REG_RH_PORT_STATUS(PortIdx),
        OHCI_RHPS_CSC | OHCI_RHPS_PRSC);

    // Assert port reset.
    OhciWrite32(Hc->MmioBase, OHCI_REG_RH_PORT_STATUS(PortIdx), OHCI_RHPS_PRS);

    // Wait for PortResetStatus to clear (instant on QEMU, ~10-50 ms on real hardware).
    for (waitMs = 0; waitMs < 100; waitMs++) {
        ps = OhciRead32(Hc->MmioBase, OHCI_REG_RH_PORT_STATUS(PortIdx));
        if ((ps & OHCI_RHPS_PRS) == 0) {
            break;
        }
        OhciSleepMs(5);
    }

    // Clear reset status change (and any connect change raised during reset).
    OhciWrite32(Hc->MmioBase, OHCI_REG_RH_PORT_STATUS(PortIdx), OHCI_RHPS_PRSC);
    OhciSleepMs(20);

    ps = OhciRead32(Hc->MmioBase, OHCI_REG_RH_PORT_STATUS(PortIdx));
    if ((ps & OHCI_RHPS_PES) == 0) {
        // Some controllers need an explicit SetPortEnable if not auto-enabled.
        OhciWrite32(Hc->MmioBase, OHCI_REG_RH_PORT_STATUS(PortIdx), OHCI_RHPS_PES);
        OhciSleepMs(10);
        ps = OhciRead32(Hc->MmioBase, OHCI_REG_RH_PORT_STATUS(PortIdx));
    }

    return (BOOLEAN)((ps & (OHCI_RHPS_CCS | OHCI_RHPS_PES)) == (OHCI_RHPS_CCS | OHCI_RHPS_PES));
}

VOID OhciScanRootHub(POHCI_CONTROLLER Hc, BOOLEAN ForceScan) {
    ULONG intrStatus;
    ULONG port;

    intrStatus = OhciRead32(Hc->MmioBase, OHCI_REG_INTR_STATUS);
    if ((intrStatus & OHCI_INTR_RHSC) != 0) {
        OhciWrite32(Hc->MmioBase, OHCI_REG_INTR_STATUS, OHCI_INTR_RHSC);
        ForceScan = TRUE;
    }

    if (!ForceScan) {
        // Still check quickly if any port has CSC set or disagrees with tracked state.
        BOOLEAN anyChange = FALSE;
        for (port = 0; port < Hc->NumPorts; port++) {
            ULONG ps = OhciRead32(Hc->MmioBase, OHCI_REG_RH_PORT_STATUS(port));
            BOOLEAN connected = (BOOLEAN)((ps & OHCI_RHPS_CCS) != 0);
            if ((ps & OHCI_RHPS_CSC) != 0 || connected != Hc->PortConnected[port]) {
                anyChange = TRUE;
                break;
            }
        }
        if (!anyChange) {
            return;
        }
    }

    for (port = 0; port < Hc->NumPorts; port++) {
        ULONG ps = OhciRead32(Hc->MmioBase, OHCI_REG_RH_PORT_STATUS(port));
        BOOLEAN connected = (BOOLEAN)((ps & OHCI_RHPS_CCS) != 0);
        BOOLEAN csc = (BOOLEAN)((ps & OHCI_RHPS_CSC) != 0);

        if (!csc && connected == Hc->PortConnected[port]) {
            continue;
        }

        // Clear CSC.
        if (csc) {
            OhciWrite32(Hc->MmioBase, OHCI_REG_RH_PORT_STATUS(port), OHCI_RHPS_CSC);
        }

        // Detach old device if one was tracked on this port.
        if (Hc->PortDevAddr[port] != 0) {
            DbgPrint("[macusb] OHCI#%u root port %u detached (dev %u)\n",
                Hc->Index, port + 1, Hc->PortDevAddr[port]);
            UsbDetachDevice(Hc, Hc->PortDevAddr[port]);
            Hc->PortDevAddr[port] = 0;
        }

        Hc->PortConnected[port] = connected;
        if (!connected) {
            continue;
        }

        DbgPrint("[macusb] OHCI#%u root port %u connected (status=%08x), resetting...\n",
            Hc->Index, port + 1, ps);

        if (!OhciResetRootPort(Hc, port)) {
            ps = OhciRead32(Hc->MmioBase, OHCI_REG_RH_PORT_STATUS(port));
            DbgPrint("[macusb] OHCI#%u root port %u reset/enable failed (status=%08x)\n",
                Hc->Index, port + 1, ps);
            continue;
        }

        ps = OhciRead32(Hc->MmioBase, OHCI_REG_RH_PORT_STATUS(port));
        {
            BOOLEAN lowSpeed = (BOOLEAN)((ps & OHCI_RHPS_LSDA) != 0);
            UCHAR addr = UsbEnumerateDevice(Hc, 0, (UCHAR)(port + 1), lowSpeed);
            Hc->PortDevAddr[port] = addr;
        }
    }
}
