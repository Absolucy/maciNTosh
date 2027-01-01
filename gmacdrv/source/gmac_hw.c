// Apple GMAC (SunGEM) PCI discovery, Uni-North/KeyLargo bring-up, DMA, MAC, and MII PHY support.
#include "gmac.h"

// Check IBAT3L bit 0 (set by halunin.dll on Uni-North big-endian bus systems;
// clear on little-endian host bridges like Grackle/Bandit).
BOOLEAN GmacDetectBusLittleEndian(VOID) {
    ULONG ibat3l;
    __asm__ __volatile__("mfspr %0, 535" : "=r"(ibat3l));
    return (BOOLEAN)((ibat3l & 1u) == 0);
}

// Runtime block pointer at 0x8000403C (populated by arcunin; see inc/runtime.h).
#define ARC_RUNTIME_BLOCK_PTR       (*(volatile ULONG *)0x8000403Cu)
#define ARC_RUNTIME_IN_EMULATOR     1u
#define ARC_RUNTIME_ETHERNET_MAC    7u
#define ARC_RUNTIME_ETH_MAC_MAGIC   0x4D414330u

typedef struct _ARC_RUNTIME_ETH_MAC {
    ULONG Magic;
    UCHAR Bytes[6];
    UCHAR Valid;
    UCHAR Reserved;
} ARC_RUNTIME_ETH_MAC, *PARC_RUNTIME_ETH_MAC;

BOOLEAN GmacDetectInEmulator(VOID) {
    ULONG rtBase = ARC_RUNTIME_BLOCK_PTR;
    if (rtBase >= 0x80000000u && rtBase < 0x81000000u && (rtBase & 3u) == 0) {
        return (BOOLEAN)(((volatile ULONG *)rtBase)[ARC_RUNTIME_IN_EMULATOR] != 0);
    }
    return FALSE;
}

static BOOLEAN GmacReadFirmwareMac(UCHAR MacOut[6]) {
    ULONG rtBase = ARC_RUNTIME_BLOCK_PTR;
    ULONG macPtr;
    const volatile ARC_RUNTIME_ETH_MAC *macDesc;
    ULONG i;

    if (rtBase < 0x80000000u || rtBase >= 0x81000000u || (rtBase & 3u) != 0) {
        return FALSE;
    }
    macPtr = ((volatile ULONG *)rtBase)[ARC_RUNTIME_ETHERNET_MAC];
    if (macPtr < 0x80000000u || macPtr >= 0x81000000u || (macPtr & 3u) != 0) {
        return FALSE;
    }
    macDesc = (const volatile ARC_RUNTIME_ETH_MAC *)macPtr;
    if (macDesc->Magic != ARC_RUNTIME_ETH_MAC_MAGIC || macDesc->Valid != 1u || macDesc->Reserved != 0u) {
        return FALSE;
    }
    for (i = 0; i < 6u; i++) {
        MacOut[i] = macDesc->Bytes[i];
    }
    return TRUE;
}

ULONG GmacRead32(PGMAC_ADAPTER Adapter, ULONG Offset) {
    ULONG addr = (ULONG)Adapter->MmioBase + Offset;
    ULONG val;
    if (Adapter->BusIsLittleEndian) {
        __asm__ __volatile__("lwz %0, 0(%1) ; sync" : "=r"(val) : "b"(addr) : "memory");
        return val;
    }
    addr ^= 4u;
    __asm__ __volatile__("lwbrx %0, 0, %1 ; sync" : "=r"(val) : "r"(addr) : "memory");
    return val;
}

VOID GmacWrite32(PGMAC_ADAPTER Adapter, ULONG Offset, ULONG Value) {
    ULONG addr = (ULONG)Adapter->MmioBase + Offset;
    if (Adapter->BusIsLittleEndian) {
        __asm__ __volatile__("stw %0, 0(%1) ; eieio" : : "r"(Value), "b"(addr) : "memory");
        return;
    }
    addr ^= 4u;
    __asm__ __volatile__("stwbrx %0, 0, %1 ; eieio" : : "r"(Value), "r"(addr) : "memory");
}

// Big-endian 32-bit MMIO helpers for Uni-North host bridge registers (0xF8000000).
static ULONG GmacReadBe32(PGMAC_ADAPTER Adapter, PVOID Base, ULONG Offset) {
    ULONG addr = (ULONG)Base + Offset;
    ULONG val;
    if (Adapter->BusIsLittleEndian) {
        __asm__ __volatile__("lwbrx %0, 0, %1 ; sync" : "=r"(val) : "r"(addr) : "memory");
        return val;
    }
    addr ^= 4u;
    __asm__ __volatile__("lwz %0, 0(%1) ; sync" : "=r"(val) : "b"(addr) : "memory");
    return val;
}

static VOID GmacWriteBe32(PGMAC_ADAPTER Adapter, PVOID Base, ULONG Offset, ULONG Value) {
    ULONG addr = (ULONG)Base + Offset;
    if (Adapter->BusIsLittleEndian) {
        __asm__ __volatile__("stwbrx %0, 0, %1 ; eieio" : : "r"(Value), "r"(addr) : "memory");
        return;
    }
    addr ^= 4u;
    __asm__ __volatile__("stw %0, 0(%1) ; eieio" : : "r"(Value), "b"(addr) : "memory");
}

static UCHAR GmacReadByteMmio(PGMAC_ADAPTER Adapter, PVOID Base, ULONG Offset) {
    ULONG addr = (ULONG)Base + Offset;
    UCHAR val;
    if (!Adapter->BusIsLittleEndian) {
        addr ^= 7u;
    }
    __asm__ __volatile__("lbz %0, 0(%1) ; sync" : "=r"(val) : "b"(addr) : "memory");
    return val;
}

static VOID GmacWriteByteMmio(PGMAC_ADAPTER Adapter, PVOID Base, ULONG Offset, UCHAR Value) {
    ULONG addr = (ULONG)Base + Offset;
    if (!Adapter->BusIsLittleEndian) {
        addr ^= 7u;
    }
    __asm__ __volatile__("stb %0, 0(%1) ; eieio" : : "r"(Value), "b"(addr) : "memory");
}

// 32-bit little-endian DMA word access (PCI DMA sees linear physical bytes without CPU swizzle).
static ULONG GmacDmaRead32(PGMAC_ADAPTER Adapter, PVOID Base, ULONG Offset) {
    ULONG addr = (ULONG)Base + Offset;
    ULONG val;
    if (Adapter->BusIsLittleEndian) {
        __asm__ __volatile__("lwz %0, 0(%1) ; sync" : "=r"(val) : "b"(addr) : "memory");
        return val;
    }
    addr ^= 4u;
    __asm__ __volatile__("lwbrx %0, 0, %1 ; sync" : "=r"(val) : "r"(addr) : "memory");
    return val;
}

static VOID GmacDmaWrite32(PGMAC_ADAPTER Adapter, PVOID Base, ULONG Offset, ULONG Value) {
    ULONG addr = (ULONG)Base + Offset;
    if (Adapter->BusIsLittleEndian) {
        __asm__ __volatile__("stw %0, 0(%1) ; eieio" : : "r"(Value), "b"(addr) : "memory");
        return;
    }
    addr ^= 4u;
    __asm__ __volatile__("stwbrx %0, 0, %1 ; eieio" : : "r"(Value), "r"(addr) : "memory");
}

VOID GmacDmaWrite64(PGMAC_ADAPTER Adapter, PVOID Base, ULONG Offset, ULONG Lo, ULONG Hi) {
    // Publish Hi before Lo so OWN/SOF/EOF in Lo never appear before upper flags/status.
    GmacDmaWrite32(Adapter, Base, Offset + 4u, Hi);
    GmacDmaWrite32(Adapter, Base, Offset + 0u, Lo);
}

VOID GmacDmaRead64(PGMAC_ADAPTER Adapter, PVOID Base, ULONG Offset, PULONG Lo, PULONG Hi) {
    *Lo = GmacDmaRead32(Adapter, Base, Offset + 0u);
    *Hi = GmacDmaRead32(Adapter, Base, Offset + 4u);
}

VOID GmacDmaWriteBytes(PGMAC_ADAPTER Adapter, PVOID DmaBase, ULONG Offset, const VOID *Src, ULONG Length) {
    const UCHAR *s = (const UCHAR *)Src;
    ULONG base = (ULONG)DmaBase + Offset;
    ULONG i = 0;

    if (Adapter->BusIsLittleEndian) {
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

VOID GmacDmaReadBytes(PGMAC_ADAPTER Adapter, VOID *Dst, PVOID DmaBase, ULONG Offset, ULONG Length) {
    UCHAR *d = (UCHAR *)Dst;
    ULONG base = (ULONG)DmaBase + Offset;
    ULONG i = 0;

    __asm__ __volatile__("sync" ::: "memory");
    if (Adapter->BusIsLittleEndian) {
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

static VOID GmacStallMs(ULONG Milliseconds) {
    while (Milliseconds-- > 0) {
        KeStallExecutionProcessor(1000u);
    }
}

// Ensure Uni-North GMAC cell clock is enabled (Open Firmware may gate it when not netbooting).
static VOID GmacEnableUniNorthClock(PGMAC_ADAPTER Adapter) {
    PHYSICAL_ADDRESS phys;
    PVOID uniBase;
    ULONG ver, clk;

    if (Adapter->BusIsLittleEndian) {
        return;
    }

    phys.QuadPart = (ULONGLONG)UNINORTH_PHYS_BASE;
    uniBase = MmMapIoSpace(phys, PAGE_SIZE, MmNonCached);
    if (uniBase == NULL) {
        return;
    }

    ver = GmacReadBe32(Adapter, uniBase, UNINORTH_REG_VERSION);
    if (ver != 0 && ver != 0xFFFFFFFFu) {
        clk = GmacReadBe32(Adapter, uniBase, UNINORTH_REG_CLOCK_CNTL);
        if ((clk & UNINORTH_CLK_GMAC) == 0) {
            GmacWriteBe32(Adapter, uniBase, UNINORTH_REG_CLOCK_CNTL, clk | UNINORTH_CLK_GMAC);
            (VOID)GmacReadBe32(Adapter, uniBase, UNINORTH_REG_CLOCK_CNTL);
            KeStallExecutionProcessor(50u);
            DbgPrint("[gmac] enabled Uni-North GMAC clock (ver=%08x clk=%08x)\n", ver, clk | UNINORTH_CLK_GMAC);
        }
    }

    MmUnmapIoSpace(uniBase, PAGE_SIZE);
}

// Toggle KeyLargo/Pangea/Intrepid Ethernet PHY reset GPIO (matches Linux core99_gmac_phy_reset).
static VOID GmacResetPhyGpio(PGMAC_ADAPTER Adapter) {
    if (Adapter->InEmulator || Adapter->MacIoBase == NULL) {
        return;
    }

    GmacWriteByteMmio(Adapter, Adapter->MacIoBase, KL_GPIO_ETH_PHY_RESET, KEYLARGO_GPIO_OUTPUT_ENABLE);
    (VOID)GmacReadByteMmio(Adapter, Adapter->MacIoBase, KL_GPIO_ETH_PHY_RESET);
    GmacStallMs(10u);

    GmacWriteByteMmio(Adapter, Adapter->MacIoBase, KL_GPIO_ETH_PHY_RESET, KEYLARGO_GPIO_OUT_DATA);
    (VOID)GmacReadByteMmio(Adapter, Adapter->MacIoBase, KL_GPIO_ETH_PHY_RESET);
    GmacStallMs(20u);
}

static BOOLEAN GmacIsSupportedDevice(USHORT VendorId, USHORT DeviceId) {
    if (VendorId == GMAC_PCI_VENDOR_APPLE) {
        switch (DeviceId) {
        case GMAC_PCI_DEV_UNI_N_GMAC:
        case GMAC_PCI_DEV_PANGEA_GMAC:
        case GMAC_PCI_DEV_UNI_N_GMAC2:
        case GMAC_PCI_DEV_K2_GMAC:
        case GMAC_PCI_DEV_SHASTA_GMAC:
        case GMAC_PCI_DEV_INTREPID2_GMAC:
            return TRUE;
        default:
            return FALSE;
        }
    }
    if (VendorId == GMAC_PCI_VENDOR_SUN) {
        return (BOOLEAN)(DeviceId == GMAC_PCI_DEV_SUN_GEM || DeviceId == GMAC_PCI_DEV_SUN_RIO_GEM);
    }
    return FALSE;
}

BOOLEAN GmacFindPciAdapter(PGMAC_ADAPTER Adapter) {
    ULONG bus;
    BOOLEAN found = FALSE;

    // Enable GMAC clock on Uni-North before scanning PCI bus 2 so config space responds.
    GmacEnableUniNorthClock(Adapter);

    for (bus = 0; bus < 16u; bus++) {
        ULONG dev;
        for (dev = 0; dev < PCI_MAX_DEVICES; dev++) {
            ULONG maxFunc = 1u;
            ULONG func;
            for (func = 0; func < maxFunc; func++) {
                PCI_SLOT_NUMBER slot;
                PCI_COMMON_CONFIG cfg;
                ULONG ret;

                slot.u.AsULONG = 0;
                slot.u.bits.DeviceNumber = dev;
                slot.u.bits.FunctionNumber = func;

                NdisZeroMemory(&cfg, sizeof(cfg));
                ret = HalGetBusDataByOffset(
                    PCIConfiguration,
                    bus,
                    slot.u.AsULONG,
                    &cfg,
                    0,
                    PCI_COMMON_HDR_LENGTH
                    );
                if (ret == 0) {
                    dev = PCI_MAX_DEVICES;
                    break;
                }
                if (ret < PCI_COMMON_HDR_LENGTH || cfg.VendorID == PCI_INVALID_VENDORID) {
                    if (func == 0) {
                        break;
                    }
                    continue;
                }
                if (func == 0 && (cfg.HeaderType & 0x80u) != 0) {
                    maxFunc = PCI_MAX_FUNCTION;
                }

                // Record KeyLargo/Pangea/Intrepid MacIO BAR0 for PHY reset GPIO.
                if (cfg.VendorID == GMAC_PCI_VENDOR_APPLE &&
                    (cfg.DeviceID == MACIO_PCI_DEV_KEYLARGO ||
                     cfg.DeviceID == MACIO_PCI_DEV_PANGEA ||
                     cfg.DeviceID == MACIO_PCI_DEV_INTREPID)) {
                    ULONG macioBar = cfg.u.type0.BaseAddresses[0] & ~0xFu;
                    if (macioBar != 0) {
                        Adapter->MacIoPhys = macioBar;
                    }
                }

                if (!found && (cfg.HeaderType & 0x7Fu) == 0 &&
                    GmacIsSupportedDevice(cfg.VendorID, cfg.DeviceID)) {
                    ULONG bar0 = cfg.u.type0.BaseAddresses[0];
                    USHORT cmd = cfg.Command;
                    PHYSICAL_ADDRESS busAddr, translated;
                    ULONG addrSpace = 0;

                    if ((bar0 & 1u) != 0 || (bar0 & ~0xFu) == 0) {
                        continue;
                    }

                    if ((cmd & (PCI_ENABLE_MEMORY_SPACE | PCI_ENABLE_BUS_MASTER)) !=
                        (PCI_ENABLE_MEMORY_SPACE | PCI_ENABLE_BUS_MASTER)) {
                        cmd |= (PCI_ENABLE_MEMORY_SPACE | PCI_ENABLE_BUS_MASTER);
                        HalSetBusDataByOffset(
                            PCIConfiguration,
                            bus,
                            slot.u.AsULONG,
                            &cmd,
                            FIELD_OFFSET(PCI_COMMON_CONFIG, Command),
                            sizeof(cmd)
                            );
                    }

                    busAddr.QuadPart = (ULONGLONG)(bar0 & ~0xFu);
                    if (!HalTranslateBusAddress(PCIBus, bus, busAddr, &addrSpace, &translated)) {
                        translated = busAddr;
                    }

                    Adapter->PciBus = bus;
                    Adapter->PciDevice = dev;
                    Adapter->PciFunction = func;
                    Adapter->VendorId = cfg.VendorID;
                    Adapter->DeviceId = cfg.DeviceID;
                    Adapter->RevisionId = cfg.RevisionID;
                    Adapter->InterruptLine = cfg.u.type0.InterruptLine;
                    if ((Adapter->InterruptLine == 0 || Adapter->InterruptLine == 0xFFu) &&
                        Adapter->VendorId == GMAC_PCI_VENDOR_APPLE && dev == 15u) {
                        // Fallback for Uni-North Bus 2 GMAC slot (MPIC IRQ 41).
                        Adapter->InterruptLine = 41u;
                    }
                    Adapter->MmioPhys = translated;
                    Adapter->MmioBase = (PUCHAR)MmMapIoSpace(translated, GMAC_MMIO_MAP_SIZE, MmNonCached);
                    if (Adapter->MmioBase == NULL) {
                        DbgPrint("[gmac] MmMapIoSpace failed for phys=%08x\n", translated.LowPart);
                        return FALSE;
                    }

                    DbgPrint("[gmac] found %04x:%04x r%02x at PCI %u:%02u.%u bar0=%08x irq=%u\n",
                        Adapter->VendorId, Adapter->DeviceId, Adapter->RevisionId,
                        bus, dev, func, translated.LowPart, Adapter->InterruptLine);
                    found = TRUE;
                }
            }
        }
    }

    if (found && !Adapter->InEmulator && Adapter->MacIoPhys != 0) {
        PHYSICAL_ADDRESS macioPhys;
        macioPhys.QuadPart = (ULONGLONG)Adapter->MacIoPhys;
        Adapter->MacIoBase = (PUCHAR)MmMapIoSpace(macioPhys, PAGE_SIZE, MmNonCached);
    }

    return found;
}

BOOLEAN GmacAllocateDma(PGMAC_ADAPTER Adapter) {
    ULONG i;
    PHYSICAL_ADDRESS phys;

    Adapter->RingVirt = (PUCHAR)MmAllocateNonCachedMemory(PAGE_SIZE);
    if (Adapter->RingVirt == NULL) {
        return FALSE;
    }
    phys = MmGetPhysicalAddress(Adapter->RingVirt);
    if (phys.HighPart != 0 || (phys.LowPart & 0x7FFu) != 0) {
        GmacFreeDma(Adapter);
        return FALSE;
    }
    Adapter->RingPhys = phys.LowPart;

    for (i = 0; i < GMAC_TX_PAGES; i++) {
        Adapter->TxPages[i] = (PUCHAR)MmAllocateNonCachedMemory(PAGE_SIZE);
        if (Adapter->TxPages[i] == NULL) {
            GmacFreeDma(Adapter);
            return FALSE;
        }
        phys = MmGetPhysicalAddress(Adapter->TxPages[i]);
        if (phys.HighPart != 0) {
            GmacFreeDma(Adapter);
            return FALSE;
        }
        Adapter->TxPagePhys[i] = phys.LowPart;
    }

    for (i = 0; i < GMAC_RX_PAGES; i++) {
        Adapter->RxPages[i] = (PUCHAR)MmAllocateNonCachedMemory(PAGE_SIZE);
        if (Adapter->RxPages[i] == NULL) {
            GmacFreeDma(Adapter);
            return FALSE;
        }
        phys = MmGetPhysicalAddress(Adapter->RxPages[i]);
        if (phys.HighPart != 0) {
            GmacFreeDma(Adapter);
            return FALSE;
        }
        Adapter->RxPagePhys[i] = phys.LowPart;
    }

    return TRUE;
}

VOID GmacFreeDma(PGMAC_ADAPTER Adapter) {
    ULONG i;

    for (i = 0; i < GMAC_RX_PAGES; i++) {
        if (Adapter->RxPages[i] != NULL) {
            MmFreeNonCachedMemory(Adapter->RxPages[i], PAGE_SIZE);
            Adapter->RxPages[i] = NULL;
            Adapter->RxPagePhys[i] = 0;
        }
    }
    for (i = 0; i < GMAC_TX_PAGES; i++) {
        if (Adapter->TxPages[i] != NULL) {
            MmFreeNonCachedMemory(Adapter->TxPages[i], PAGE_SIZE);
            Adapter->TxPages[i] = NULL;
            Adapter->TxPagePhys[i] = 0;
        }
    }
    if (Adapter->RingVirt != NULL) {
        MmFreeNonCachedMemory(Adapter->RingVirt, PAGE_SIZE);
        Adapter->RingVirt = NULL;
        Adapter->RingPhys = 0;
    }
}

static BOOLEAN GmacIsValidUnicastMac(const UCHAR *Mac) {
    ULONG i;
    BOOLEAN allZero = TRUE;
    BOOLEAN allFF = TRUE;

    if ((Mac[0] & 0x01u) != 0) {
        return FALSE;
    }
    for (i = 0; i < 6u; i++) {
        if (Mac[i] != 0x00u) allZero = FALSE;
        if (Mac[i] != 0xFFu) allFF = FALSE;
    }
    return (BOOLEAN)(!allZero && !allFF);
}

// Read burned-in Ethernet MAC address:
// 1) Open Firmware local-mac-address passed via arcunin runtime block,
// 2) MAC_ADDR0..2 pre-populated by QEMU or Open Firmware netboot,
// 3) deterministic locally-administered unicast fallback.
VOID GmacReadInitialMacAddress(PGMAC_ADAPTER Adapter) {
    UCHAR mac[6];
    BOOLEAN haveMac = FALSE;

    if (GmacReadFirmwareMac(mac) && GmacIsValidUnicastMac(mac)) {
        haveMac = TRUE;
        DbgPrint("[gmac] Open Firmware MAC %02x:%02x:%02x:%02x:%02x:%02x\n",
            mac[0], mac[1], mac[2], mac[3], mac[4], mac[5]);
    } else {
        ULONG a0 = GmacRead32(Adapter, MAC_ADDR0);
        ULONG a1 = GmacRead32(Adapter, MAC_ADDR1);
        ULONG a2 = GmacRead32(Adapter, MAC_ADDR2);

        mac[0] = (UCHAR)((a2 >> 8) & 0xFFu);
        mac[1] = (UCHAR)(a2 & 0xFFu);
        mac[2] = (UCHAR)((a1 >> 8) & 0xFFu);
        mac[3] = (UCHAR)(a1 & 0xFFu);
        mac[4] = (UCHAR)((a0 >> 8) & 0xFFu);
        mac[5] = (UCHAR)(a0 & 0xFFu);

        if (GmacIsValidUnicastMac(mac)) {
            haveMac = TRUE;
            DbgPrint("[gmac] hardware MAC %02x:%02x:%02x:%02x:%02x:%02x\n",
                mac[0], mac[1], mac[2], mac[3], mac[4], mac[5]);
        }
    }

    if (!haveMac) {
        mac[0] = 0x02u;
        mac[1] = 0x00u;
        mac[2] = 0x47u; // 'G'
        mac[3] = 0x4Du; // 'M'
        mac[4] = (UCHAR)(Adapter->DeviceId & 0xFFu);
        mac[5] = (UCHAR)(Adapter->RevisionId ? Adapter->RevisionId : 0x01u);
        DbgPrint("[gmac] MAC_ADDR regs empty, using fallback %02x:%02x:%02x:%02x:%02x:%02x\n",
            mac[0], mac[1], mac[2], mac[3], mac[4], mac[5]);
    }

    NdisMoveMemory(Adapter->PermanentAddress, mac, 6u);
    NdisMoveMemory(Adapter->CurrentAddress, mac, 6u);
}

// ---- MII / PHY helpers ----

static USHORT GmacPhyReadAt(PGMAC_ADAPTER Adapter, ULONG PhyAddr, ULONG Reg) {
    ULONG cmd, limit = 10000u;

    cmd = MIF_FRAME_ST_VAL |
          MIF_FRAME_OP_READ |
          ((PhyAddr << MIF_FRAME_PHYAD_SHIFT) & MIF_FRAME_PHYAD_MASK) |
          ((Reg << MIF_FRAME_REGAD_SHIFT) & MIF_FRAME_REGAD_MASK) |
          MIF_FRAME_TAMSB;
    GmacWrite32(Adapter, MIF_FRAME, cmd);

    while (--limit > 0) {
        cmd = GmacRead32(Adapter, MIF_FRAME);
        if ((cmd & MIF_FRAME_TALSB) != 0) {
            return (USHORT)(cmd & MIF_FRAME_DATA_MASK);
        }
        KeStallExecutionProcessor(10u);
    }
    return 0xFFFFu;
}

static VOID GmacPhyWriteAt(PGMAC_ADAPTER Adapter, ULONG PhyAddr, ULONG Reg, USHORT Value) {
    ULONG cmd, limit = 10000u;

    cmd = MIF_FRAME_ST_VAL |
          MIF_FRAME_OP_WRITE |
          ((PhyAddr << MIF_FRAME_PHYAD_SHIFT) & MIF_FRAME_PHYAD_MASK) |
          ((Reg << MIF_FRAME_REGAD_SHIFT) & MIF_FRAME_REGAD_MASK) |
          MIF_FRAME_TAMSB |
          ((ULONG)Value & MIF_FRAME_DATA_MASK);
    GmacWrite32(Adapter, MIF_FRAME, cmd);

    while (--limit > 0) {
        cmd = GmacRead32(Adapter, MIF_FRAME);
        if ((cmd & MIF_FRAME_TALSB) != 0) {
            return;
        }
        KeStallExecutionProcessor(10u);
    }
}

static USHORT GmacPhyRead(PGMAC_ADAPTER Adapter, ULONG Reg) {
    return GmacPhyReadAt(Adapter, Adapter->PhyAddr, Reg);
}

static VOID GmacPhyWrite(PGMAC_ADAPTER Adapter, ULONG Reg, USHORT Value) {
    GmacPhyWriteAt(Adapter, Adapter->PhyAddr, Reg, Value);
}

static BOOLEAN GmacResetOneMiiPhy(PGMAC_ADAPTER Adapter, ULONG PhyAddr) {
    USHORT val;
    ULONG limit = 5000u;

    val = GmacPhyReadAt(Adapter, PhyAddr, MII_BMCR);
    if (val == 0xFFFFu) {
        return FALSE;
    }
    val = (USHORT)((val & ~(BMCR_ISOLATE | BMCR_PDOWN)) | BMCR_RESET);
    GmacPhyWriteAt(Adapter, PhyAddr, MII_BMCR, val);
    KeStallExecutionProcessor(100u);

    while (--limit > 0) {
        val = GmacPhyReadAt(Adapter, PhyAddr, MII_BMCR);
        if ((val & BMCR_RESET) == 0) {
            break;
        }
        KeStallExecutionProcessor(10u);
    }
    if (limit > 0 && (val & BMCR_ISOLATE) != 0) {
        GmacPhyWriteAt(Adapter, PhyAddr, MII_BMCR, (USHORT)(val & ~BMCR_ISOLATE));
    }
    return (BOOLEAN)(limit > 0);
}

static VOID GmacInitPhyChip(PGMAC_ADAPTER Adapter) {
    ULONG idMask = Adapter->PhyId & 0xFFFFFFF0u;
    USHORT data;

    Adapter->PhyKind = GmacPhyGeneric;
    Adapter->PhyIsGigabit = FALSE;

    if (idMask == 0x00406210u) {
        // Broadcom BCM5201 (Sawtooth G4, slot-loading iMac G3, QEMU sungem).
        Adapter->PhyKind = GmacPhyBcm5201;
        data = GmacPhyRead(Adapter, MII_BCM5201_MULTIPHY);
        data &= (USHORT)~MII_BCM5201_MULTIPHY_SUPERISO;
        GmacPhyWrite(Adapter, MII_BCM5201_MULTIPHY, data);
        GmacPhyWrite(Adapter, MII_BCM5201_INTERRUPT, 0);
    } else if (idMask == 0x004061E0u) {
        // Broadcom BCM5221 (Pangea iMac / iBook / TiBook).
        Adapter->PhyKind = GmacPhyBcm5221;
        data = GmacPhyRead(Adapter, MII_BCM5221_TEST);
        GmacPhyWrite(Adapter, MII_BCM5221_TEST, (USHORT)(data | MII_BCM5221_TEST_SHADOW_EN));
        data = GmacPhyRead(Adapter, MII_BCM5221_SHDOW_AUX_STAT2);
        GmacPhyWrite(Adapter, MII_BCM5221_SHDOW_AUX_STAT2, (USHORT)(data | MII_BCM5221_SHDOW_AUX_STAT2_APD));
        data = GmacPhyRead(Adapter, MII_BCM5221_SHDOW_AUX_MODE4);
        GmacPhyWrite(Adapter, MII_BCM5221_SHDOW_AUX_MODE4, (USHORT)(data | MII_BCM5221_SHDOW_AUX_MODE4_LP));
        data = GmacPhyRead(Adapter, MII_BCM5221_TEST);
        GmacPhyWrite(Adapter, MII_BCM5221_TEST, (USHORT)(data & ~MII_BCM5221_TEST_SHADOW_EN));
    } else if (idMask == 0x0143BC30u) {
        // Broadcom BCM5241.
        Adapter->PhyKind = GmacPhyBcm5241;
        data = GmacPhyRead(Adapter, MII_BCM5221_TEST);
        GmacPhyWrite(Adapter, MII_BCM5221_TEST, (USHORT)(data | MII_BCM5221_TEST_SHADOW_EN));
        data = GmacPhyRead(Adapter, MII_BCM5221_SHDOW_AUX_STAT2);
        GmacPhyWrite(Adapter, MII_BCM5221_SHDOW_AUX_STAT2, (USHORT)(data | MII_BCM5221_SHDOW_AUX_STAT2_APD));
        data = GmacPhyRead(Adapter, MII_BCM5221_SHDOW_AUX_MODE4);
        GmacPhyWrite(Adapter, MII_BCM5221_SHDOW_AUX_MODE4, (USHORT)(data & ~MII_BCM5241_SHDOW_AUX_MODE4_SB));
        data = GmacPhyRead(Adapter, MII_BCM5221_TEST);
        GmacPhyWrite(Adapter, MII_BCM5221_TEST, (USHORT)(data & ~MII_BCM5221_TEST_SHADOW_EN));
    } else if (idMask == 0x00206040u) {
        // Broadcom BCM5400 Gigabit (PowerMac G4 Gigabit Ethernet).
        Adapter->PhyKind = GmacPhyBcm5400;
        Adapter->PhyIsGigabit = TRUE;
        data = GmacPhyRead(Adapter, MII_BCM5400_AUXCONTROL);
        GmacPhyWrite(Adapter, MII_BCM5400_AUXCONTROL, (USHORT)(data | MII_BCM5400_AUXCONTROL_PWR10BT));
        data = GmacPhyRead(Adapter, MII_CTRL1000);
        GmacPhyWrite(Adapter, MII_CTRL1000, (USHORT)(data | CTRL1000_FULL));
        KeStallExecutionProcessor(100u);
        (VOID)GmacResetOneMiiPhy(Adapter, 0x1Fu);
        data = GmacPhyReadAt(Adapter, 0x1Fu, MII_BCM5201_MULTIPHY);
        GmacPhyWriteAt(Adapter, 0x1Fu, MII_BCM5201_MULTIPHY, (USHORT)(data | MII_BCM5201_MULTIPHY_SERIALMODE));
        data = GmacPhyRead(Adapter, MII_BCM5400_AUXCONTROL);
        GmacPhyWrite(Adapter, MII_BCM5400_AUXCONTROL, (USHORT)(data & ~MII_BCM5400_AUXCONTROL_PWR10BT));
    } else if (idMask == 0x00206050u) {
        // Broadcom BCM5401 Gigabit.
        ULONG rev = Adapter->PhyId & 0xFu;
        Adapter->PhyKind = GmacPhyBcm5401;
        Adapter->PhyIsGigabit = TRUE;
        if (rev == 0 || rev == 3u) {
            GmacPhyWrite(Adapter, 0x18u, 0x0C20u);
            GmacPhyWrite(Adapter, 0x17u, 0x0012u);
            GmacPhyWrite(Adapter, 0x15u, 0x1804u);
            GmacPhyWrite(Adapter, 0x17u, 0x0013u);
            GmacPhyWrite(Adapter, 0x15u, 0x1204u);
            GmacPhyWrite(Adapter, 0x17u, 0x8006u);
            GmacPhyWrite(Adapter, 0x15u, 0x0132u);
            GmacPhyWrite(Adapter, 0x17u, 0x8006u);
            GmacPhyWrite(Adapter, 0x15u, 0x0232u);
            GmacPhyWrite(Adapter, 0x17u, 0x201Fu);
            GmacPhyWrite(Adapter, 0x15u, 0x0A20u);
        }
        data = GmacPhyRead(Adapter, MII_CTRL1000);
        GmacPhyWrite(Adapter, MII_CTRL1000, (USHORT)(data | CTRL1000_FULL));
        KeStallExecutionProcessor(10u);
        (VOID)GmacResetOneMiiPhy(Adapter, 0x1Fu);
        data = GmacPhyReadAt(Adapter, 0x1Fu, MII_BCM5201_MULTIPHY);
        GmacPhyWriteAt(Adapter, 0x1Fu, MII_BCM5201_MULTIPHY, (USHORT)(data | MII_BCM5201_MULTIPHY_SERIALMODE));
    } else if (idMask == 0x00206070u) {
        // Broadcom BCM5411 Gigabit.
        Adapter->PhyKind = GmacPhyBcm5411;
        Adapter->PhyIsGigabit = TRUE;
        GmacPhyWrite(Adapter, 0x1Cu, 0x8C23u);
        GmacPhyWrite(Adapter, 0x1Cu, 0x8CA3u);
        GmacPhyWrite(Adapter, 0x1Cu, 0x8C23u);
        GmacPhyWrite(Adapter, MII_BMCR, BMCR_RESET);
        GmacPhyWrite(Adapter, MII_BMCR, 0x1340u);
        data = GmacPhyRead(Adapter, MII_CTRL1000);
        GmacPhyWrite(Adapter, MII_CTRL1000, (USHORT)(data | CTRL1000_FULL));
        KeStallExecutionProcessor(10u);
        (VOID)GmacResetOneMiiPhy(Adapter, 0x1Fu);
    } else if (idMask == 0x002060E0u || idMask == 0x002062E0u ||
               idMask == 0x002060C0u || idMask == 0x002060D0u) {
        // Broadcom BCM5421 / BCM5461 / BCM5462 Gigabit.
        Adapter->PhyKind = GmacPhyBcm5421;
        Adapter->PhyIsGigabit = TRUE;
        if (Adapter->PhyId == 0x002060E0u) {
            GmacPhyWrite(Adapter, 0x18u, 0x1007u);
            data = GmacPhyRead(Adapter, 0x18u);
            GmacPhyWrite(Adapter, 0x18u, (USHORT)(data | 0x0400u));
            GmacPhyWrite(Adapter, 0x18u, 0x0007u);
            data = GmacPhyRead(Adapter, 0x18u);
            GmacPhyWrite(Adapter, 0x18u, (USHORT)(data | 0x0800u));
            GmacPhyWrite(Adapter, 0x17u, 0x000Au);
            data = GmacPhyRead(Adapter, 0x15u);
            GmacPhyWrite(Adapter, 0x15u, (USHORT)(data | 0x0200u));
        }
    } else if (idMask == 0x01410C20u || idMask == 0x01410C60u || idMask == 0x01410CC0u) {
        // Marvell 88E1101 / 88E1111 Gigabit.
        Adapter->PhyKind = GmacPhyMarvell;
        Adapter->PhyIsGigabit = TRUE;
        if (idMask == 0x01410CC0u && (Adapter->PhyId & 0xFu) == 0) {
            GmacPhyWrite(Adapter, 0x1Du, 0x000Au);
            GmacPhyWrite(Adapter, 0x1Eu, 0x0821u);
            GmacPhyWrite(Adapter, 0x1Du, 0x0006u);
            GmacPhyWrite(Adapter, 0x1Eu, 0x8600u);
            GmacPhyWrite(Adapter, 0x1Du, 0x000Bu);
            GmacPhyWrite(Adapter, 0x1Eu, 0x0100u);
            GmacPhyWrite(Adapter, 0x1Du, 0x0004u);
            GmacPhyWrite(Adapter, 0x1Eu, 0x4850u);
        }
    }
}

static VOID GmacStartAutoneg(PGMAC_ADAPTER Adapter) {
    USHORT adv, ctl;

    adv = GmacPhyRead(Adapter, MII_ADVERTISE);
    if (adv == 0xFFFFu) {
        return;
    }
    adv = (USHORT)((adv & ~0x03E0u) | ADVERTISE_ALL | ADVERTISE_PAUSE_CAP);
    GmacPhyWrite(Adapter, MII_ADVERTISE, adv);

    if (Adapter->PhyIsGigabit) {
        if (Adapter->PhyKind == GmacPhyMarvell) {
            USHORT sp = GmacPhyRead(Adapter, MII_MARVELL_SPEC_CTRL);
            GmacPhyWrite(Adapter, MII_MARVELL_SPEC_CTRL, (USHORT)(sp | MII_MARVELL_SPEC_CTRL_MDIX));
        }
        adv = GmacPhyRead(Adapter, MII_CTRL1000);
        adv = (USHORT)(adv | CTRL1000_HALF | CTRL1000_FULL);
        GmacPhyWrite(Adapter, MII_CTRL1000, adv);
    }

    ctl = GmacPhyRead(Adapter, MII_BMCR);
    ctl = (USHORT)((ctl & ~(BMCR_ISOLATE | BMCR_PDOWN)) | BMCR_ANENABLE | BMCR_ANRESTART);
    GmacPhyWrite(Adapter, MII_BMCR, ctl);
}

static BOOLEAN GmacProbePhy(PGMAC_ADAPTER Adapter) {
    ULONG i, addr;
    USHORT bmcr, id1, id2;

    Adapter->PhyAddr = (Adapter->DeviceId == GMAC_PCI_DEV_K2_GMAC) ? 1u : 0u;

    for (i = 0; i < 3u; i++) {
        if (Adapter->VendorId == GMAC_PCI_VENDOR_APPLE) {
            GmacResetPhyGpio(Adapter);
        }
        GmacPhyWrite(Adapter, MII_BMCR, BMCR_RESET);
        GmacStallMs(20u);
        bmcr = GmacPhyRead(Adapter, MII_BMCR);
        if (bmcr != 0xFFFFu) {
            break;
        }
    }

    // If default PHY address didn't respond, scan 0..31.
    if (GmacPhyRead(Adapter, MII_BMCR) == 0xFFFFu) {
        for (addr = 0; addr < 32u; addr++) {
            bmcr = GmacPhyReadAt(Adapter, addr, MII_BMCR);
            if (bmcr != 0xFFFFu && bmcr != 0x0000u) {
                Adapter->PhyAddr = addr;
                break;
            }
        }
    }

    if (!GmacResetOneMiiPhy(Adapter, Adapter->PhyAddr)) {
        DbgPrint("[gmac] PHY at addr %u not responding\n", Adapter->PhyAddr);
        return FALSE;
    }

    id1 = GmacPhyRead(Adapter, MII_PHYSID1);
    id2 = GmacPhyRead(Adapter, MII_PHYSID2);
    Adapter->PhyId = ((ULONG)id1 << 16) | (ULONG)id2;
    GmacInitPhyChip(Adapter);
    GmacStartAutoneg(Adapter);

    DbgPrint("[gmac] PHY addr=%u id=%08x kind=%u gbit=%u\n",
        Adapter->PhyAddr, Adapter->PhyId, (ULONG)Adapter->PhyKind, (ULONG)Adapter->PhyIsGigabit);
    return TRUE;
}

static BOOLEAN GmacReadPhyLink(
    PGMAC_ADAPTER Adapter,
    PULONG SpeedOut,
    PBOOLEAN FullDuplexOut,
    PBOOLEAN PauseOut
    )
{
    USHORT bmsr, lpa;
    ULONG speed = 100u;
    BOOLEAN fd = TRUE;
    BOOLEAN pause = FALSE;

    // BMSR link status is latched-low; read twice to get live state.
    (VOID)GmacPhyRead(Adapter, MII_BMSR);
    bmsr = GmacPhyRead(Adapter, MII_BMSR);
    if (bmsr == 0xFFFFu || (bmsr & BMSR_LSTATUS) == 0) {
        return FALSE;
    }

    if (Adapter->PhyKind == GmacPhyBcm5400 ||
        Adapter->PhyKind == GmacPhyBcm5401 ||
        Adapter->PhyKind == GmacPhyBcm5411 ||
        Adapter->PhyKind == GmacPhyBcm5421) {
        static const struct { UCHAR fd; UCHAR sp100; UCHAR sp1000; } kBcm5400Tab[8] = {
            { 0, 0, 0 }, { 0, 0, 0 }, { 1, 0, 0 }, { 0, 1, 0 },
            { 0, 1, 0 }, { 1, 1, 0 }, { 1, 0, 1 }, { 1, 0, 1 }
        };
        USHORT aux = GmacPhyRead(Adapter, MII_BCM5400_AUXSTATUS);
        ULONG lm = (aux & MII_BCM5400_AUXSTATUS_LM_MASK) >> MII_BCM5400_AUXSTATUS_LM_SHIFT;
        fd = (BOOLEAN)(kBcm5400Tab[lm].fd != 0);
        speed = kBcm5400Tab[lm].sp1000 ? 1000u : (kBcm5400Tab[lm].sp100 ? 100u : 10u);
        lpa = GmacPhyRead(Adapter, MII_LPA);
        pause = (BOOLEAN)(fd && ((lpa & LPA_PAUSE_CAP) != 0));
    } else if (Adapter->PhyKind == GmacPhyMarvell) {
        USHORT st = GmacPhyRead(Adapter, MII_MARVELL_SPEC_STATUS);
        if ((st & MII_MARVELL_SPEC_STATUS_RES) == 0) {
            return FALSE;
        }
        speed = (st & MII_MARVELL_SPEC_STATUS_1000) ? 1000u
              : ((st & MII_MARVELL_SPEC_STATUS_100) ? 100u : 10u);
        fd = (BOOLEAN)((st & MII_MARVELL_SPEC_STATUS_FD) != 0);
        lpa = GmacPhyRead(Adapter, MII_LPA);
        pause = (BOOLEAN)(fd && ((lpa & LPA_PAUSE_CAP) != 0));
    } else {
        lpa = GmacPhyRead(Adapter, MII_LPA);
        if ((lpa & (LPA_100FULL | LPA_10FULL)) != 0) {
            fd = TRUE;
        } else {
            fd = FALSE;
        }
        if ((lpa & (LPA_100FULL | LPA_100HALF)) != 0) {
            speed = 100u;
        } else {
            speed = 10u;
        }
        pause = (BOOLEAN)(fd && ((lpa & LPA_PAUSE_CAP) != 0));
    }

    *SpeedOut = speed;
    *FullDuplexOut = fd;
    *PauseOut = pause;
    return TRUE;
}

// ---- Multicast hash & packet filter ----

static ULONG GmacEtherCrcLe(const UCHAR *Data, ULONG Len) {
    ULONG crc = 0xFFFFFFFFu;
    ULONG i, j;

    for (i = 0; i < Len; i++) {
        UCHAR b = Data[i];
        for (j = 0; j < 8u; j++) {
            ULONG carry = (crc & 1u) ^ (b & 1u);
            crc >>= 1;
            b >>= 1;
            if (carry) {
                crc ^= 0xEDB88320u;
            }
        }
    }
    return crc;
}

static ULONG GmacProgramMulticastHash(PGMAC_ADAPTER Adapter) {
    ULONG rxcfg = MAC_RXCFG_SFCS;
    ULONG i;

    if ((Adapter->PacketFilter & NDIS_PACKET_TYPE_PROMISCUOUS) != 0) {
        rxcfg |= MAC_RXCFG_PROM;
    } else if ((Adapter->PacketFilter & NDIS_PACKET_TYPE_ALL_MULTICAST) != 0 ||
               Adapter->McastCount > GMAC_MAX_MCAST_LIST) {
        for (i = 0; i < 16u; i++) {
            GmacWrite32(Adapter, MAC_HASH0 + i * 4u, 0xFFFFu);
        }
        rxcfg |= MAC_RXCFG_HFE;
    } else {
        USHORT hash[16];
        NdisZeroMemory(hash, sizeof(hash));
        if ((Adapter->PacketFilter & NDIS_PACKET_TYPE_MULTICAST) != 0) {
            for (i = 0; i < Adapter->McastCount; i++) {
                ULONG h = GmacEtherCrcLe(Adapter->McastList[i], 6u) >> 24;
                hash[h >> 4] |= (USHORT)(1u << (15u - (h & 0xFu)));
            }
        }
        for (i = 0; i < 16u; i++) {
            GmacWrite32(Adapter, MAC_HASH0 + i * 4u, (ULONG)hash[i]);
        }
        rxcfg |= MAC_RXCFG_HFE;
    }

    return rxcfg;
}

VOID GmacUpdateFilter(PGMAC_ADAPTER Adapter) {
    ULONG rxcfg, limit;
    BOOLEAN wasEnabled;

    rxcfg = GmacRead32(Adapter, MAC_RXCFG);
    wasEnabled = (BOOLEAN)((rxcfg & MAC_RXCFG_ENAB) != 0);

    // GEM requires RX_ENAB and HFE cleared and polled to 0 before modifying filter/hash regs.
    GmacWrite32(Adapter, MAC_RXCFG, rxcfg & ~(MAC_RXCFG_ENAB | MAC_RXCFG_HFE));
    for (limit = 0; limit < 500u; limit++) {
        if ((GmacRead32(Adapter, MAC_RXCFG) & (MAC_RXCFG_ENAB | MAC_RXCFG_HFE)) == 0) {
            break;
        }
        KeStallExecutionProcessor(10u);
    }

    rxcfg = GmacProgramMulticastHash(Adapter);
    if (Adapter->LinkSpeedMbps == 1000u && !Adapter->FullDuplex) {
        rxcfg |= MAC_RXCFG_RCE;
    }
    if (wasEnabled && Adapter->MacRunning) {
        rxcfg |= MAC_RXCFG_ENAB;
    }
    GmacWrite32(Adapter, MAC_RXCFG, rxcfg);
}

// ---- Ring, DMA, MAC, and link mode configuration ----

static VOID GmacApplyLinkModes(PGMAC_ADAPTER Adapter) {
    ULONG txcfg, rxcfg, xifcfg, mccfg, limit;

    // Disable TX/RX MAC cleanly before changing duplex/speed settings.
    txcfg = GmacRead32(Adapter, MAC_TXCFG);
    if ((txcfg & MAC_TXCFG_ENAB) != 0) {
        GmacWrite32(Adapter, MAC_TXCFG, txcfg & ~MAC_TXCFG_ENAB);
        for (limit = 0; limit < 500u; limit++) {
            if ((GmacRead32(Adapter, MAC_TXCFG) & MAC_TXCFG_ENAB) == 0) break;
            KeStallExecutionProcessor(10u);
        }
    }
    rxcfg = GmacRead32(Adapter, MAC_RXCFG);
    if ((rxcfg & MAC_RXCFG_ENAB) != 0) {
        GmacWrite32(Adapter, MAC_RXCFG, rxcfg & ~MAC_RXCFG_ENAB);
        for (limit = 0; limit < 500u; limit++) {
            if ((GmacRead32(Adapter, MAC_RXCFG) & MAC_RXCFG_ENAB) == 0) break;
            KeStallExecutionProcessor(10u);
        }
    }

    txcfg = MAC_TXCFG_EIPG0 | MAC_TXCFG_NGU;
    if (Adapter->FullDuplex) {
        txcfg |= MAC_TXCFG_ICS | MAC_TXCFG_ICOLL;
    }
    if (Adapter->LinkSpeedMbps == 1000u && !Adapter->FullDuplex) {
        txcfg |= MAC_TXCFG_TCE;
    }
    GmacWrite32(Adapter, MAC_TXCFG, txcfg);

    xifcfg = MAC_XIFCFG_OE | MAC_XIFCFG_LLED;
    if (Adapter->FullDuplex) {
        xifcfg |= MAC_XIFCFG_FLED;
    } else {
        xifcfg |= MAC_XIFCFG_DISE;
    }
    if (Adapter->LinkSpeedMbps == 1000u) {
        xifcfg |= MAC_XIFCFG_GMII;
    }
    GmacWrite32(Adapter, MAC_XIFCFG, xifcfg);

    rxcfg = GmacProgramMulticastHash(Adapter);
    if (Adapter->LinkSpeedMbps == 1000u && !Adapter->FullDuplex) {
        rxcfg |= MAC_RXCFG_RCE;
    }
    GmacWrite32(Adapter, MAC_RXCFG, rxcfg);

    GmacWrite32(Adapter, MAC_STIME, Adapter->FullDuplex ? 64u : 512u);

    mccfg = GmacRead32(Adapter, MAC_MCCFG);
    if (Adapter->PauseEnabled) {
        mccfg |= (MAC_MCCFG_SPE | MAC_MCCFG_RPE);
    } else {
        mccfg &= ~(MAC_MCCFG_SPE | MAC_MCCFG_RPE);
    }
    GmacWrite32(Adapter, MAC_MCCFG, mccfg);

    // Enable DMA and MAC engines.
    GmacWrite32(Adapter, TXDMA_CFG, GmacRead32(Adapter, TXDMA_CFG) | TXDMA_CFG_ENABLE);
    GmacWrite32(Adapter, RXDMA_CFG, GmacRead32(Adapter, RXDMA_CFG) | RXDMA_CFG_ENABLE);
    GmacWrite32(Adapter, MAC_TXCFG, txcfg | MAC_TXCFG_ENAB);
    GmacWrite32(Adapter, MAC_RXCFG, rxcfg | MAC_RXCFG_ENAB);
    (VOID)GmacRead32(Adapter, MAC_RXCFG);
    KeStallExecutionProcessor(100u);

    Adapter->MacRunning = TRUE;
    GmacWrite32(Adapter, RXDMA_KICK, Adapter->RxKick);
}

static VOID GmacInitRings(PGMAC_ADAPTER Adapter) {
    ULONG i;

    Adapter->TxHead = 0;
    Adapter->TxTail = 0;
    Adapter->RxNext = 0;
    Adapter->RxKick = GMAC_RX_RING_SIZE - 4u;

    for (i = 0; i < GMAC_TX_RING_SIZE; i++) {
        ULONG descOff = GMAC_TX_DESC_OFFSET + i * GMAC_DESC_SIZE;
        GmacDmaWrite64(Adapter, Adapter->RingVirt, descOff + 0u, 0, 0);
        GmacDmaWrite64(Adapter, Adapter->RingVirt, descOff + 8u, 0, 0);
    }

    for (i = 0; i < GMAC_RX_RING_SIZE; i++) {
        ULONG descOff = GMAC_RX_DESC_OFFSET + i * GMAC_DESC_SIZE;
        ULONG bufPhys = Adapter->RxPagePhys[i >> 1] + ((i & 1u) * GMAC_BUF_STRIDE);
        ULONG stLo = RXD_LO_OWN | ((GMAC_RX_MAX_BUF_SIZE << RXD_LO_BUFSZ_SHIFT) & RXD_LO_BUFSZ_MASK);
        GmacDmaWrite64(Adapter, Adapter->RingVirt, descOff + 8u, bufPhys, 0);
        GmacDmaWrite64(Adapter, Adapter->RingVirt, descOff + 0u, stLo, 0);
    }
    __asm__ __volatile__("eieio" ::: "memory");
}

static BOOLEAN GmacSoftReset(PGMAC_ADAPTER Adapter) {
    ULONG limit;

    GmacWrite32(Adapter, GREG_IMASK, 0xFFFFFFFFu);
    GmacWrite32(Adapter, GREG_SWRST, GREG_SWRST_TXRST | GREG_SWRST_RXRST);

    for (limit = 0; limit < 2000u; limit++) {
        KeStallExecutionProcessor(20u);
        if ((GmacRead32(Adapter, GREG_SWRST) & (GREG_SWRST_TXRST | GREG_SWRST_RXRST)) == 0) {
            return TRUE;
        }
    }
    DbgPrint("[gmac] software reset timeout (SWRST=%08x)\n", GmacRead32(Adapter, GREG_SWRST));
    return FALSE;
}

static VOID GmacProgramRxDma(PGMAC_ADAPTER Adapter) {
    ULONG val;

    GmacWrite32(Adapter, RXDMA_CFG,
        RXDMA_CFG_RINGSZ_128 | (GMAC_ETH_HEADER_SIZE << RXDMA_CFG_CSUMOFF_SHIFT) | RXDMA_CFG_FTHRESH_128);
    GmacWrite32(Adapter, RXDMA_DBHI, 0);
    GmacWrite32(Adapter, RXDMA_DBLOW, Adapter->RingPhys + GMAC_RX_DESC_OFFSET);
    GmacWrite32(Adapter, RXDMA_KICK, Adapter->RxKick);

    val = (((Adapter->RxPauseOff / 64u) << 0) & RXDMA_PTHRESH_OFF_MASK) |
          (((Adapter->RxPauseOn / 64u) << RXDMA_PTHRESH_ON_SHIFT) & RXDMA_PTHRESH_ON_MASK);
    GmacWrite32(Adapter, RXDMA_PTHRESH, val);

    // Minimal RX interrupt blanking for low latency on interactive/LAN traffic.
    if ((GmacRead32(Adapter, GREG_BIFCFG) & GREG_BIFCFG_M66EN) != 0) {
        GmacWrite32(Adapter, RXDMA_BLANK, (2u & RXDMA_BLANK_IPKTS_MASK) | ((4u << RXDMA_BLANK_ITIME_SHIFT) & RXDMA_BLANK_ITIME_MASK));
    } else {
        GmacWrite32(Adapter, RXDMA_BLANK, (2u & RXDMA_BLANK_IPKTS_MASK) | ((2u << RXDMA_BLANK_ITIME_SHIFT) & RXDMA_BLANK_ITIME_MASK));
    }
}

// Recover from an RX FIFO overflow (SunGEM/Apple GMAC RX unit hangs until reset).
static BOOLEAN GmacResetRxMac(PGMAC_ADAPTER Adapter) {
    ULONG limit, i, rxcfg;
    ULONG freshLo = RXD_LO_OWN | ((GMAC_RX_MAX_BUF_SIZE << RXD_LO_BUFSZ_SHIFT) & RXD_LO_BUFSZ_MASK);

    GmacWrite32(Adapter, MAC_RXRST, MAC_RXRST_CMD);
    for (limit = 0; limit < 5000u; limit++) {
        if ((GmacRead32(Adapter, MAC_RXRST) & MAC_RXRST_CMD) == 0) break;
        KeStallExecutionProcessor(10u);
    }
    if (limit == 5000u) {
        return FALSE;
    }

    rxcfg = GmacRead32(Adapter, MAC_RXCFG);
    GmacWrite32(Adapter, MAC_RXCFG, rxcfg & ~MAC_RXCFG_ENAB);
    for (limit = 0; limit < 5000u; limit++) {
        if ((GmacRead32(Adapter, MAC_RXCFG) & MAC_RXCFG_ENAB) == 0) break;
        KeStallExecutionProcessor(10u);
    }
    if (limit == 5000u) {
        return FALSE;
    }

    GmacWrite32(Adapter, RXDMA_CFG, 0);
    for (limit = 0; limit < 5000u; limit++) {
        if ((GmacRead32(Adapter, RXDMA_CFG) & RXDMA_CFG_ENABLE) == 0) break;
        KeStallExecutionProcessor(10u);
    }
    if (limit == 5000u) {
        return FALSE;
    }

    GmacStallMs(5u);

    GmacWrite32(Adapter, GREG_SWRST, GREG_SWRST_RXRST);
    for (limit = 0; limit < 5000u; limit++) {
        if ((GmacRead32(Adapter, GREG_SWRST) & GREG_SWRST_RXRST) == 0) break;
        KeStallExecutionProcessor(10u);
    }
    if (limit == 5000u) {
        return FALSE;
    }

    Adapter->RxNext = 0;
    Adapter->RxKick = GMAC_RX_RING_SIZE - 4u;
    for (i = 0; i < GMAC_RX_RING_SIZE; i++) {
        ULONG descOff = GMAC_RX_DESC_OFFSET + i * GMAC_DESC_SIZE;
        ULONG bufPhys = Adapter->RxPagePhys[i >> 1] + ((i & 1u) * GMAC_BUF_STRIDE);
        GmacDmaWrite64(Adapter, Adapter->RingVirt, descOff + 8u, bufPhys, 0);
        GmacDmaWrite64(Adapter, Adapter->RingVirt, descOff + 0u, freshLo, 0);
    }
    __asm__ __volatile__("sync" ::: "memory");

    GmacProgramRxDma(Adapter);
    GmacWrite32(Adapter, RXDMA_CFG, GmacRead32(Adapter, RXDMA_CFG) | RXDMA_CFG_ENABLE);
    GmacWrite32(Adapter, MAC_RXMASK, MAC_RXSTAT_RCV);

    rxcfg = GmacProgramMulticastHash(Adapter);
    if (Adapter->LinkSpeedMbps == 1000u && !Adapter->FullDuplex) {
        rxcfg |= MAC_RXCFG_RCE;
    }
    GmacWrite32(Adapter, MAC_RXCFG, rxcfg | MAC_RXCFG_ENAB);
    (VOID)GmacRead32(Adapter, MAC_RXCFG);
    GmacWrite32(Adapter, RXDMA_KICK, Adapter->RxKick);
    return TRUE;
}

BOOLEAN GmacResetChip(PGMAC_ADAPTER Adapter, BOOLEAN ReprobePhy) {
    ULONG mifCfg, cfg, i;
    const UCHAR *mac = Adapter->CurrentAddress;
    BOOLEAN wasStalled = Adapter->TxResourceStalled;

    if (!GmacSoftReset(Adapter)) {
        return FALSE;
    }

    Adapter->TxFifoSize = GmacRead32(Adapter, TXDMA_FSZ) * 64u;
    Adapter->RxFifoSize = GmacRead32(Adapter, RXDMA_FSZ) * 64u;
    if (Adapter->RxFifoSize == 0) {
        Adapter->RxFifoSize = 20480u;
    }

    // Configure MIF/PCS/XIF for Apple MDIO0 external MII/GMII PHY.
    mifCfg = GmacRead32(Adapter, MIF_CFG);
    mifCfg &= ~(MIF_CFG_PSELECT | MIF_CFG_POLL | MIF_CFG_BBMODE | MIF_CFG_MDI1);
    mifCfg |= MIF_CFG_MDI0;
    GmacWrite32(Adapter, MIF_CFG, mifCfg);
    GmacWrite32(Adapter, PCS_DMODE, PCS_DMODE_MGM);
    GmacWrite32(Adapter, MAC_XIFCFG, MAC_XIFCFG_OE);

    // Initialize TX/RX descriptor rings.
    GmacInitRings(Adapter);

    // Configure global DMA burst limits & Apple silicon errata fixes.
    cfg = GREG_CFG_IBURST |
          ((31u << GREG_CFG_TXDMALIM_SHIFT) & GREG_CFG_TXDMALIM_MASK) |
          ((31u << GREG_CFG_RXDMALIM_SHIFT) & GREG_CFG_RXDMALIM_MASK);
    if (Adapter->VendorId == GMAC_PCI_VENDOR_APPLE) {
        cfg |= GREG_CFG_RONPAULBIT | GREG_CFG_ENBUG2FIX;
    }
    GmacWrite32(Adapter, GREG_CFG, cfg);
    if ((GmacRead32(Adapter, GREG_CFG) & GREG_CFG_IBURST) == 0) {
        cfg = ((2u << GREG_CFG_TXDMALIM_SHIFT) & GREG_CFG_TXDMALIM_MASK) |
              ((8u << GREG_CFG_RXDMALIM_SHIFT) & GREG_CFG_RXDMALIM_MASK);
        GmacWrite32(Adapter, GREG_CFG, cfg);
    }

    // Program TX DMA ring (128 entries at RingPhys + 0x000).
    GmacWrite32(Adapter, TXDMA_CFG, TXDMA_CFG_RINGSZ_128 | TXDMA_CFG_FTHRESH_MAX | TXDMA_CFG_PMODE);
    GmacWrite32(Adapter, TXDMA_DBHI, 0);
    GmacWrite32(Adapter, TXDMA_DBLOW, Adapter->RingPhys + GMAC_TX_DESC_OFFSET);
    GmacWrite32(Adapter, TXDMA_KICK, 0);

    // Pause watermarks (disable PAUSE generation on tiny 2 KB FIFOs).
    if (Adapter->RxFifoSize <= 2048u) {
        Adapter->RxPauseOff = Adapter->RxFifoSize;
        Adapter->RxPauseOn = Adapter->RxFifoSize;
    } else {
        ULONG maxFrame = (GMAC_RX_MAX_BUF_SIZE + 4u + 64u) & ~63u;
        Adapter->RxPauseOff = (Adapter->RxFifoSize > maxFrame * 2u) ? (Adapter->RxFifoSize - maxFrame * 2u) : 0u;
        Adapter->RxPauseOn = (Adapter->RxPauseOff > maxFrame) ? (Adapter->RxPauseOff - maxFrame) : 0u;
    }

    // Program RX DMA ring (128 entries at RingPhys + 0x800, FBOFF=0).
    GmacProgramRxDma(Adapter);

    // Program MAC timing, frame limits, station MAC address, and clear counters.
    GmacWrite32(Adapter, MAC_SNDPAUSE, 0x1BF0u);
    GmacWrite32(Adapter, MAC_IPG0, 0x00u);
    GmacWrite32(Adapter, MAC_IPG1, 0x08u);
    GmacWrite32(Adapter, MAC_IPG2, 0x04u);
    GmacWrite32(Adapter, MAC_STIME, 0x40u);
    GmacWrite32(Adapter, MAC_MINFSZ, 0x40u);
    GmacWrite32(Adapter, MAC_MAXFSZ, 0x20000000u | (GMAC_ETH_MAX_FRAME + 4u + 4u));
    GmacWrite32(Adapter, MAC_PASIZE, 0x07u);
    GmacWrite32(Adapter, MAC_JAMSIZE, 0x04u);
    GmacWrite32(Adapter, MAC_ATTLIM, 0x10u);
    GmacWrite32(Adapter, MAC_MCTYPE, 0x8808u);
    GmacWrite32(Adapter, MAC_RANDSEED, (((ULONG)mac[4] << 8) | mac[5]) & 0x3FFu);

    GmacWrite32(Adapter, MAC_ADDR0, ((ULONG)mac[4] << 8) | mac[5]);
    GmacWrite32(Adapter, MAC_ADDR1, ((ULONG)mac[2] << 8) | mac[3]);
    GmacWrite32(Adapter, MAC_ADDR2, ((ULONG)mac[0] << 8) | mac[1]);
    GmacWrite32(Adapter, MAC_ADDR3, 0);
    GmacWrite32(Adapter, MAC_ADDR4, 0);
    GmacWrite32(Adapter, MAC_ADDR5, 0);
    GmacWrite32(Adapter, MAC_ADDR6, 0x0001u);
    GmacWrite32(Adapter, MAC_ADDR7, 0xC200u);
    GmacWrite32(Adapter, MAC_ADDR8, 0x0180u);

    GmacWrite32(Adapter, MAC_AFILT0, 0);
    GmacWrite32(Adapter, MAC_AFILT1, 0);
    GmacWrite32(Adapter, MAC_AFILT2, 0);
    GmacWrite32(Adapter, MAC_AF21MSK, 0);
    GmacWrite32(Adapter, MAC_AF0MSK, 0);

    GmacWrite32(Adapter, MAC_NCOLL, 0);
    GmacWrite32(Adapter, MAC_FASUCC, 0);
    GmacWrite32(Adapter, MAC_ECOLL, 0);
    GmacWrite32(Adapter, MAC_LCOLL, 0);
    GmacWrite32(Adapter, MAC_DTIMER, 0);
    GmacWrite32(Adapter, MAC_PATMPS, 0);
    GmacWrite32(Adapter, MAC_RFCTR, 0);
    GmacWrite32(Adapter, MAC_LERR, 0);
    GmacWrite32(Adapter, MAC_AERR, 0);
    GmacWrite32(Adapter, MAC_FCSERR, 0);
    GmacWrite32(Adapter, MAC_RXCVERR, 0);

    // Mask routine MAC frame-sent/frame-received events; rely on DMA interrupts.
    GmacWrite32(Adapter, MAC_TXMASK, MAC_TXSTAT_XMIT);
    GmacWrite32(Adapter, MAC_RXMASK, MAC_RXSTAT_RCV);
    GmacWrite32(Adapter, MAC_MCMASK, 0xFFFFFFFFu);

    if (Adapter->VendorId == GMAC_PCI_VENDOR_APPLE) {
        GmacWrite32(Adapter, WOL_WAKECSR, 0);
    }

    if (ReprobePhy) {
        // Probe PHY & wait briefly for immediate link (QEMU or already-negotiated switch port).
        Adapter->LinkSpeedMbps = 100u;
        Adapter->FullDuplex = TRUE;
        Adapter->PauseEnabled = FALSE;
        Adapter->LinkUp = FALSE;
        Adapter->LinkDownTicks = 0;

        if (GmacProbePhy(Adapter)) {
            for (i = 0; i < 10u; i++) {
                ULONG sp;
                BOOLEAN fd, pa;
                if (GmacReadPhyLink(Adapter, &sp, &fd, &pa)) {
                    Adapter->LinkUp = TRUE;
                    Adapter->LinkSpeedMbps = sp;
                    Adapter->FullDuplex = fd;
                    Adapter->PauseEnabled = pa;
                    break;
                }
                GmacStallMs(10u);
            }
        }
    }

    // Enable MAC & DMA right away (link timer updates duplex/speed dynamically when link arrives).
    GmacApplyLinkModes(Adapter);

    // Clear any stale latched status bits and prepare interrupt mask.
    (VOID)GmacRead32(Adapter, GREG_STAT);
    Adapter->PendingStatus = 0;
    Adapter->NeedsReset = FALSE;
    Adapter->TxResourceStalled = FALSE;
    Adapter->WatchdogTxTail = 0;
    Adapter->WatchdogTxStallTicks = 0;
    Adapter->IntMask = ~(GREG_STAT_TXALL | GREG_STAT_TXINTME | GREG_STAT_RXDONE |
                         GREG_STAT_RXNOBUF | GREG_STAT_RXTAGERR |
                         GREG_STAT_TXMAC | GREG_STAT_RXMAC | GREG_STAT_PCIERR);

    if (wasStalled && Adapter->MiniportHandle != NULL) {
        NdisMSendResourcesAvailable(Adapter->MiniportHandle);
    }

    DbgPrint("[gmac] hardware ready: link=%u speed=%uMbps %s-duplex rxFifo=%u txFifo=%u\n",
        (ULONG)Adapter->LinkUp, Adapter->LinkSpeedMbps,
        Adapter->FullDuplex ? "full" : "half",
        Adapter->RxFifoSize, Adapter->TxFifoSize);
    return TRUE;
}

BOOLEAN GmacInitHardware(PGMAC_ADAPTER Adapter) {
    return GmacResetChip(Adapter, TRUE);
}

VOID GmacStopHardware(PGMAC_ADAPTER Adapter) {
    if (Adapter->MmioBase == NULL) {
        return;
    }

    Adapter->MacRunning = FALSE;
    GmacWrite32(Adapter, GREG_IMASK, 0xFFFFFFFFu);
    GmacWrite32(Adapter, TXDMA_CFG, GmacRead32(Adapter, TXDMA_CFG) & ~TXDMA_CFG_ENABLE);
    GmacWrite32(Adapter, RXDMA_CFG, GmacRead32(Adapter, RXDMA_CFG) & ~RXDMA_CFG_ENABLE);
    GmacWrite32(Adapter, MAC_TXCFG, GmacRead32(Adapter, MAC_TXCFG) & ~MAC_TXCFG_ENAB);
    GmacWrite32(Adapter, MAC_RXCFG, GmacRead32(Adapter, MAC_RXCFG) & ~MAC_RXCFG_ENAB);
    (VOID)GmacRead32(Adapter, MAC_RXCFG);
    GmacStallMs(4u);
    (VOID)GmacSoftReset(Adapter);
}

// Returns TRUE if link state changed (caller should indicate NDIS media status).
BOOLEAN GmacPollLink(PGMAC_ADAPTER Adapter) {
    ULONG sp;
    BOOLEAN fd, pa, up;

    up = GmacReadPhyLink(Adapter, &sp, &fd, &pa);
    if (up) {
        BOOLEAN changed = (BOOLEAN)(!Adapter->LinkUp);
        Adapter->LinkDownTicks = 0;
        if (!Adapter->LinkUp || sp != Adapter->LinkSpeedMbps ||
            fd != Adapter->FullDuplex || pa != Adapter->PauseEnabled) {
            Adapter->LinkUp = TRUE;
            Adapter->LinkSpeedMbps = sp;
            Adapter->FullDuplex = fd;
            Adapter->PauseEnabled = pa;
            GmacApplyLinkModes(Adapter);
            DbgPrint("[gmac] link up: %uMbps %s-duplex\n", sp, fd ? "full" : "half");
        }
        return changed;
    } else {
        Adapter->LinkDownTicks++;
        if (Adapter->LinkUp) {
            Adapter->LinkUp = FALSE;
            DbgPrint("[gmac] link down\n");
            return TRUE;
        }
        // Periodically restart autoneg if unplugged/replugged.
        if (Adapter->LinkDownTicks >= 10u) {
            Adapter->LinkDownTicks = 0;
            GmacStartAutoneg(Adapter);
        }
        return FALSE;
    }
}

// ---- TX & RX ring processing ----

VOID GmacReclaimTx(PGMAC_ADAPTER Adapter) {
    ULONG done = GmacRead32(Adapter, TXDMA_TXDONE) & GMAC_TX_RING_MASK;
    ULONG reclaimed = 0;

    while (Adapter->TxTail != done) {
        Adapter->TxOk++;
        Adapter->TxTail = (Adapter->TxTail + 1u) & GMAC_TX_RING_MASK;
        reclaimed++;
    }
    if (reclaimed > 0) {
        Adapter->WatchdogTxStallTicks = 0;
        if (Adapter->TxResourceStalled) {
            ULONG avail = (Adapter->TxTail - Adapter->TxHead - 1u) & GMAC_TX_RING_MASK;
            if (avail > 0) {
                Adapter->TxResourceStalled = FALSE;
                NdisMSendResourcesAvailable(Adapter->MiniportHandle);
            }
        }
    }
}

NDIS_STATUS GmacTransmitPacket(PGMAC_ADAPTER Adapter, PNDIS_PACKET Packet) {
    UINT bufCount = 0, totalLen = 0, copied = 0;
    PNDIS_BUFFER curBuf = NULL;
    ULONG avail, entry, sendLen, descOff, bufPhys, ctrlLo, ctrlHi;
    PUCHAR dstPage;
    ULONG dstOff;

    GmacReclaimTx(Adapter);
    avail = (Adapter->TxTail - Adapter->TxHead - 1u) & GMAC_TX_RING_MASK;
    if (avail == 0) {
        Adapter->TxResourceStalled = TRUE;
        return NDIS_STATUS_RESOURCES;
    }

    NdisQueryPacket(Packet, NULL, &bufCount, &curBuf, &totalLen);
    if (totalLen == 0 || totalLen > GMAC_ETH_MAX_FRAME) {
        Adapter->TxErrors++;
        return NDIS_STATUS_FAILURE;
    }

    while (curBuf != NULL && copied < totalLen) {
        PVOID va = NULL;
        UINT len = 0;
        NdisQueryBuffer(curBuf, &va, &len);
        if (va != NULL && len > 0) {
            if (copied + len > GMAC_ETH_MAX_FRAME) {
                len = GMAC_ETH_MAX_FRAME - copied;
            }
            NdisMoveMemory(Adapter->TxStaging + copied, va, len);
            copied += len;
        }
        NdisGetNextBuffer(curBuf, &curBuf);
    }

    sendLen = copied;
    if (sendLen < GMAC_ETH_MIN_FRAME) {
        NdisZeroMemory(Adapter->TxStaging + sendLen, GMAC_ETH_MIN_FRAME - sendLen);
        sendLen = GMAC_ETH_MIN_FRAME;
    }

    entry = Adapter->TxHead;
    dstPage = Adapter->TxPages[entry >> 1];
    dstOff = (entry & 1u) * GMAC_BUF_STRIDE;
    bufPhys = Adapter->TxPagePhys[entry >> 1] + dstOff;

    GmacDmaWriteBytes(Adapter, dstPage, dstOff, Adapter->TxStaging, sendLen);

    descOff = GMAC_TX_DESC_OFFSET + entry * GMAC_DESC_SIZE;
    ctrlLo = TXD_LO_SOF | TXD_LO_EOF | (sendLen & TXD_LO_BUFSZ_MASK);
    ctrlHi = ((entry & 15u) == 0) ? TXD_HI_INTME : 0u;

    GmacDmaWrite64(Adapter, Adapter->RingVirt, descOff + 8u, bufPhys, 0);
    __asm__ __volatile__("eieio" ::: "memory");
    GmacDmaWrite64(Adapter, Adapter->RingVirt, descOff + 0u, ctrlLo, ctrlHi);
    __asm__ __volatile__("sync" ::: "memory");

    Adapter->TxHead = (entry + 1u) & GMAC_TX_RING_MASK;
    GmacWrite32(Adapter, TXDMA_KICK, Adapter->TxHead);
    return NDIS_STATUS_SUCCESS;
}

static VOID GmacPostRxDescriptors(PGMAC_ADAPTER Adapter, ULONG Limit) {
    ULONG clusterStart = Adapter->RxNext & ~3u;
    ULONG curr = clusterStart;
    ULONG count = 0;
    LONG kick = -1;
    ULONG freshLo = RXD_LO_OWN | ((GMAC_RX_MAX_BUF_SIZE << RXD_LO_BUFSZ_SHIFT) & RXD_LO_BUFSZ_MASK);

    __asm__ __volatile__("eieio" ::: "memory");
    while (curr != Limit) {
        curr = (curr + 1u) & GMAC_RX_RING_MASK;
        if (++count == 4u) {
            for (;;) {
                ULONG descOff = GMAC_RX_DESC_OFFSET + clusterStart * GMAC_DESC_SIZE;
                GmacDmaWrite64(Adapter, Adapter->RingVirt, descOff + 0u, freshLo, 0);
                clusterStart = (clusterStart + 1u) & GMAC_RX_RING_MASK;
                if (clusterStart == curr) {
                    break;
                }
            }
            kick = (LONG)curr;
            count = 0;
        }
    }

    if (kick >= 0) {
        __asm__ __volatile__("sync" ::: "memory");
        Adapter->RxKick = (ULONG)kick;
        GmacWrite32(Adapter, RXDMA_KICK, Adapter->RxKick);
    }
}

VOID GmacProcessRx(PGMAC_ADAPTER Adapter) {
    // Keep each batch below GMAC_RX_RING_SIZE - 4 so Limit can never wrap onto
    // clusterStart inside GmacPostRxDescriptors and strand the entire ring.
    const ULONG maxBatch = GMAC_RX_RING_SIZE - 8u;
    ULONG pass;
    BOOLEAN indicated = FALSE;

    for (pass = 0; pass < 2u; pass++) {
        ULONG entry = Adapter->RxNext;
        ULONG done = GmacRead32(Adapter, RXDMA_DONE) & GMAC_RX_RING_MASK;
        ULONG processed = 0;

        while (processed < maxBatch) {
            ULONG descOff = GMAC_RX_DESC_OFFSET + entry * GMAC_DESC_SIZE;
            ULONG stLo = 0, stHi = 0, len;

            GmacDmaRead64(Adapter, Adapter->RingVirt, descOff + 0u, &stLo, &stHi);
            if ((stLo & RXD_LO_OWN) != 0) {
                break;
            }

            if (entry == done) {
                done = GmacRead32(Adapter, RXDMA_DONE) & GMAC_RX_RING_MASK;
                if (entry == done) {
                    break;
                }
            }

            processed++;
            len = (stLo & RXD_LO_BUFSZ_MASK) >> RXD_LO_BUFSZ_SHIFT;
            if ((stHi & RXD_HI_BAD_CRC) != 0 || len < GMAC_ETH_HEADER_SIZE || len > GMAC_RX_MAX_BUF_SIZE) {
                Adapter->RxErrors++;
                if ((stHi & RXD_HI_BAD_CRC) != 0) {
                    Adapter->RxCrcErrors++;
                }
            } else if (Adapter->PacketFilter != 0) {
                PUCHAR srcPage = Adapter->RxPages[entry >> 1];
                ULONG srcOff = (entry & 1u) * GMAC_BUF_STRIDE;
                ULONG dataLen = len - GMAC_ETH_HEADER_SIZE;

                GmacDmaReadBytes(Adapter, Adapter->RxStaging, srcPage, srcOff, len);
                Adapter->RxOk++;

                NdisMEthIndicateReceive(
                    Adapter->MiniportHandle,
                    (NDIS_HANDLE)Adapter,
                    (PCHAR)Adapter->RxStaging,
                    GMAC_ETH_HEADER_SIZE,
                    Adapter->RxStaging + GMAC_ETH_HEADER_SIZE,
                    dataLen,
                    dataLen
                    );
                indicated = TRUE;
            }

            entry = (entry + 1u) & GMAC_RX_RING_MASK;
        }

        if (processed > 0) {
            GmacPostRxDescriptors(Adapter, entry);
            Adapter->RxNext = entry;
        }
        if (processed < maxBatch) {
            break;
        }
    }

    if (indicated) {
        NdisMEthIndicateReceiveComplete(Adapter->MiniportHandle);
    }
}

static VOID GmacClearPciErrors(PGMAC_ADAPTER Adapter) {
    PCI_SLOT_NUMBER slot;
    USHORT pciStatus = 0;

    slot.u.AsULONG = 0;
    slot.u.bits.DeviceNumber = Adapter->PciDevice;
    slot.u.bits.FunctionNumber = Adapter->PciFunction;
    if (HalGetBusDataByOffset(
            PCIConfiguration,
            Adapter->PciBus,
            slot.u.AsULONG,
            &pciStatus,
            FIELD_OFFSET(PCI_COMMON_CONFIG, Status),
            sizeof(pciStatus)) == sizeof(pciStatus)) {
        USHORT errs = (USHORT)(pciStatus & 0xF900u);
        if (errs != 0) {
            HalSetBusDataByOffset(
                PCIConfiguration,
                Adapter->PciBus,
                slot.u.AsULONG,
                &errs,
                FIELD_OFFSET(PCI_COMMON_CONFIG, Status),
                sizeof(errs));
            DbgPrint("[gmac] cleared PCI status errors=%04x\n", errs);
        }
    }
}

BOOLEAN GmacHandleAbnormal(PGMAC_ADAPTER Adapter, ULONG Status) {
    BOOLEAN needFullReset = FALSE;

    if ((Status & GREG_STAT_RXNOBUF) != 0) {
        Adapter->RxNoBuffer++;
    }
    if ((Status & GREG_STAT_TXMAC) != 0) {
        ULONG txStat = GmacRead32(Adapter, MAC_TXSTAT);
        if ((txStat & (MAC_TXSTAT_URUN | MAC_TXSTAT_MPE)) != 0) {
            Adapter->TxErrors++;
            DbgPrint("[gmac] TX MAC error status=%08x\n", txStat);
            if ((GmacRead32(Adapter, MAC_TXCFG) & MAC_TXCFG_ENAB) == 0) {
                needFullReset = TRUE;
            }
        }
    }
    if ((Status & GREG_STAT_RXMAC) != 0) {
        ULONG rxStat = GmacRead32(Adapter, MAC_RXSTAT);
        if ((rxStat & MAC_RXSTAT_OFLW) != 0) {
            Adapter->RxErrors++;
            DbgPrint("[gmac] RX MAC FIFO overflow (rxStat=%08x), resetting RX MAC\n", rxStat);
            if (!GmacResetRxMac(Adapter)) {
                DbgPrint("[gmac] RX MAC reset timed out, resetting chip\n");
                needFullReset = TRUE;
            }
        }
    }
    if ((Status & GREG_STAT_MAC) != 0) {
        (VOID)GmacRead32(Adapter, MAC_CSTAT);
    }
    if ((Status & GREG_STAT_PCIERR) != 0) {
        ULONG pciErr = GmacRead32(Adapter, GREG_PCIESTAT);
        DbgPrint("[gmac] PCI error status=%08x, resetting chip\n", pciErr);
        GmacClearPciErrors(Adapter);
        needFullReset = TRUE;
    }
    if ((Status & GREG_STAT_RXTAGERR) != 0) {
        DbgPrint("[gmac] RX tag error, resetting chip\n");
        needFullReset = TRUE;
    }

    if (needFullReset) {
        GmacStopHardware(Adapter);
        if (!GmacResetChip(Adapter, FALSE)) {
            Adapter->NeedsReset = TRUE;
        }
        return TRUE;
    }
    return FALSE;
}

BOOLEAN GmacCheckHardwareHealth(PGMAC_ADAPTER Adapter) {
    if (Adapter->MmioBase == NULL) {
        return FALSE;
    }
    if (Adapter->NeedsReset) {
        return TRUE;
    }
    if (!Adapter->MacRunning) {
        return FALSE;
    }

    GmacReclaimTx(Adapter);
    if (Adapter->LinkUp) {
        ULONG txCfg = GmacRead32(Adapter, TXDMA_CFG);
        ULONG rxCfg = GmacRead32(Adapter, RXDMA_CFG);
        ULONG macTx = GmacRead32(Adapter, MAC_TXCFG);
        ULONG macRx = GmacRead32(Adapter, MAC_RXCFG);

        if ((txCfg & TXDMA_CFG_ENABLE) == 0 ||
            (rxCfg & RXDMA_CFG_ENABLE) == 0 ||
            (macTx & MAC_TXCFG_ENAB) == 0 ||
            (macRx & MAC_RXCFG_ENAB) == 0) {
            DbgPrint("[gmac] engine disabled (txdma=%08x rxdma=%08x mactx=%08x macrx=%08x)\n",
                txCfg, rxCfg, macTx, macRx);
            return TRUE;
        }

        if (Adapter->TxHead != Adapter->TxTail) {
            if (Adapter->TxTail == Adapter->WatchdogTxTail) {
                if (++Adapter->WatchdogTxStallTicks >= 2u) {
                    DbgPrint("[gmac] TX hang (head=%u tail=%u done=%u txdma=%08x mactx=%08x)\n",
                        Adapter->TxHead, Adapter->TxTail,
                        GmacRead32(Adapter, TXDMA_TXDONE) & GMAC_TX_RING_MASK,
                        txCfg, macTx);
                    return TRUE;
                }
            } else {
                Adapter->WatchdogTxTail = Adapter->TxTail;
                Adapter->WatchdogTxStallTicks = 0;
            }
        } else {
            Adapter->WatchdogTxStallTicks = 0;
        }
    }

    return FALSE;
}
