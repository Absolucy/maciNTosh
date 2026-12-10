// Apple Uni-North 3-bridge PCI host controller and NT 4.0 bus/resource handlers.
#include "halp.h"

#ifndef PCI_MAX_DEVICES
#define PCI_MAX_DEVICES         32u
#define PCI_MAX_FUNCTION        8u
#define PCI_INVALID_VENDORID    0xFFFFu
#define PCI_TYPE0_ADDRESSES     6u
#define PCI_ENABLE_IO_SPACE     0x0001u
#define PCI_ENABLE_MEMORY_SPACE 0x0002u

typedef struct _PCI_SLOT_NUMBER {
    union {
        struct {
            ULONG DeviceNumber : 5;
            ULONG FunctionNumber : 3;
            ULONG Reserved : 24;
        } bits;
        ULONG AsULONG;
    } u;
} PCI_SLOT_NUMBER, *PPCI_SLOT_NUMBER;

typedef struct _PCI_COMMON_CONFIG {
    USHORT VendorID;
    USHORT DeviceID;
    USHORT Command;
    USHORT Status;
    UCHAR  RevisionID;
    UCHAR  ProgIf;
    UCHAR  SubClass;
    UCHAR  BaseClass;
    UCHAR  CacheLineSize;
    UCHAR  LatencyTimer;
    UCHAR  HeaderType;
    UCHAR  BIST;
    union {
        struct {
            ULONG  BaseAddresses[PCI_TYPE0_ADDRESSES];
            ULONG  CIS;
            USHORT SubVendorID;
            USHORT SubSystemID;
            ULONG  ROMBaseAddress;
            ULONG  Reserved2[2];
            UCHAR  InterruptLine;
            UCHAR  InterruptPin;
            UCHAR  MinimumGrant;
            UCHAR  MaximumLatency;
        } type0;
    } u;
    UCHAR DeviceSpecific[192];
} PCI_COMMON_CONFIG, *PPCI_COMMON_CONFIG;

#define PCI_COMMON_HDR_LENGTH   64u
#endif

#define UNIN_NUM_BRIDGES    3u
#define MAX_PCI_BUSES       16u

// Uni-North PCI host bridge physical bases:
//   Bridge 0 (AGP):      CfgAddr=0xF0800000, CfgData=0xF0C00000, IoBase=0xF1000000
//   Bridge 1 (Internal): CfgAddr=0xF2800000, CfgData=0xF2C00000, IoBase=0xF3000000
//   Bridge 2 (GMAC/FW):  CfgAddr=0xF4800000, CfgData=0xF4C00000, IoBase=0xF5000000
#define UNIN_CFG_ADDR_PHYS(b)   (0xF0800000u + ((b) * 0x02000000u))
#define UNIN_CFG_DATA_PHYS(b)   (0xF0C00000u + ((b) * 0x02000000u))
#define UNIN_IO_BASE_PHYS(b)    (0xF1000000u + ((b) * 0x02000000u))

typedef struct _UNIN_BRIDGE {
    PUCHAR CfgAddr;
    PUCHAR CfgData;
    ULONG  IoBasePhys;
} UNIN_BRIDGE;

typedef struct _PCI_BUS_ENTRY {
    UCHAR   BridgeIdx;      // 0..2
    UCHAR   LocalBus;       // 0 = host bridge primary bus; >0 = behind PCI-to-PCI bridge
    UCHAR   ParentBus;      // Global NT bus of parent bridge (when LocalBus > 0)
    UCHAR   ParentSlot;     // Device slot on ParentBus (when LocalBus > 0)
    BOOLEAN Valid;
} PCI_BUS_ENTRY;

static UNIN_BRIDGE   s_Bridges[UNIN_NUM_BRIDGES];
static PCI_BUS_ENTRY s_PciBuses[MAX_PCI_BUSES];
static ULONG         s_NumPciBuses = 0;
static KSPIN_LOCK    s_PciLock;
static UCHAR         s_Bridge1IrqMap[32]; // Slot 0..31 -> MPIC IRQ from RUNTIME_PCI_INTERRUPTS

static VOID PciLoadInterruptMap(VOID) {
    PPCI_INTERRUPT table = (PPCI_INTERRUPT)RUNTIME_BLOCK[RUNTIME_PCI_INTERRUPTS];
    ULONG i;

    RtlZeroMemory(s_Bridge1IrqMap, sizeof(s_Bridge1IrqMap));
    if (table == NULL) {
        return;
    }

    for (i = 0; i < 32u; i++) {
        if (table[i].Slot == 0u && table[i].Vector == 0u) {
            break;
        }
        if (table[i].Slot < 32u) {
            s_Bridge1IrqMap[table[i].Slot] = table[i].Vector;
        }
    }
}

static VOID PciWriteCfgAddr(ULONG BridgeIdx, ULONG AddrVal) {
    PUCHAR reg = s_Bridges[BridgeIdx].CfgAddr;
    ULONG tries;

    for (tries = 0; tries < 64u; tries++) {
        MmioWrite32L(reg, AddrVal);
        if (MmioRead32L(reg) == AddrVal) {
            break;
        }
    }
}

static BOOLEAN PciBuildAddr(ULONG BusNumber, ULONG Dev, ULONG Func, ULONG Offset, PULONG OutAddr) {
    PCI_BUS_ENTRY *bus = &s_PciBuses[BusNumber];

    if (bus->LocalBus == 0u) {
        // Uni-North primary bus Type 0 config cycle: valid slots are 11..31.
        if (Dev < 11u || Dev > 31u) {
            return FALSE;
        }
        *OutAddr = (1u << Dev) | ((Func & 7u) << 8) | (Offset & 0xFCu);
    } else {
        // Behind PCI-to-PCI bridge: Type 1 config cycle.
        *OutAddr = ((ULONG)bus->LocalBus << 16) | ((Dev & 31u) << 11) |
                   ((Func & 7u) << 8) | (Offset & 0xFCu) | 1u;
    }
    return TRUE;
}

static ULONG PciReadConfigRaw(ULONG BusNumber, ULONG Dev, ULONG Func, ULONG Offset, PVOID Buffer, ULONG Length) {
    PCI_BUS_ENTRY *bus;
    PUCHAR dst = (PUCHAR)Buffer;
    ULONG remaining = Length;
    ULONG curOff = Offset;
    KIRQL oldIrql;

    if (BusNumber >= s_NumPciBuses || !s_PciBuses[BusNumber].Valid) {
        return 0u;
    }
    if (Offset >= 256u) {
        return 0u;
    }
    if (Offset + Length > 256u) {
        remaining = 256u - Offset;
    }
    bus = &s_PciBuses[BusNumber];
    if (s_Bridges[bus->BridgeIdx].CfgAddr == NULL || s_Bridges[bus->BridgeIdx].CfgData == NULL) {
        return 0u;
    }

    // Uni-North primary buses have no devices in slots 0..10.
    if (bus->LocalBus == 0u && Dev < 11u) {
        RtlFillMemory(Buffer, remaining, 0xFF);
        return remaining;
    }

    KeRaiseIrql(HIGH_LEVEL, &oldIrql);
    KiAcquireSpinLock(&s_PciLock);

    while (remaining > 0u) {
        ULONG addrVal;
        PUCHAR dataBase = s_Bridges[bus->BridgeIdx].CfgData;
        ULONG byteInQword = curOff & 7u;

        if (!PciBuildAddr(BusNumber, Dev, Func, curOff, &addrVal)) {
            RtlFillMemory(dst, remaining, 0xFF);
            break;
        }
        PciWriteCfgAddr(bus->BridgeIdx, addrVal);

        if (remaining >= 4u && (curOff & 3u) == 0u) {
            ULONG v = MmioRead32L(dataBase + byteInQword);
            *(PULONG)dst = v;
            dst += 4u;
            curOff += 4u;
            remaining -= 4u;
        } else if (remaining >= 2u && (curOff & 1u) == 0u) {
            USHORT v = MmioRead16L(dataBase + byteInQword);
            *(PUSHORT)dst = v;
            dst += 2u;
            curOff += 2u;
            remaining -= 2u;
        } else {
            *dst = MmioRead8(dataBase + byteInQword);
            dst += 1u;
            curOff += 1u;
            remaining -= 1u;
        }
    }

    KiReleaseSpinLock(&s_PciLock);
    KeLowerIrql(oldIrql);
    return (Offset + Length > 256u) ? (256u - Offset) : Length;
}

static ULONG PciWriteConfigRaw(ULONG BusNumber, ULONG Dev, ULONG Func, ULONG Offset, PVOID Buffer, ULONG Length) {
    PCI_BUS_ENTRY *bus;
    PUCHAR src = (PUCHAR)Buffer;
    ULONG remaining = Length;
    ULONG curOff = Offset;
    KIRQL oldIrql;

    if (BusNumber >= s_NumPciBuses || !s_PciBuses[BusNumber].Valid) {
        return 0u;
    }
    if (Offset >= 256u) {
        return 0u;
    }
    if (Offset + Length > 256u) {
        remaining = 256u - Offset;
    }
    bus = &s_PciBuses[BusNumber];
    if (s_Bridges[bus->BridgeIdx].CfgAddr == NULL || s_Bridges[bus->BridgeIdx].CfgData == NULL) {
        return 0u;
    }
    if (bus->LocalBus == 0u && Dev < 11u) {
        return 0u;
    }

    KeRaiseIrql(HIGH_LEVEL, &oldIrql);
    KiAcquireSpinLock(&s_PciLock);

    while (remaining > 0u) {
        ULONG addrVal;
        PUCHAR dataBase = s_Bridges[bus->BridgeIdx].CfgData;
        ULONG byteInQword = curOff & 7u;

        if (!PciBuildAddr(BusNumber, Dev, Func, curOff, &addrVal)) {
            break;
        }
        PciWriteCfgAddr(bus->BridgeIdx, addrVal);

        if (remaining >= 4u && (curOff & 3u) == 0u) {
            MmioWrite32L(dataBase + byteInQword, *(PULONG)src);
            src += 4u;
            curOff += 4u;
            remaining -= 4u;
        } else if (remaining >= 2u && (curOff & 1u) == 0u) {
            MmioWrite16L(dataBase + byteInQword, *(PUSHORT)src);
            src += 2u;
            curOff += 2u;
            remaining -= 2u;
        } else {
            MmioWrite8(dataBase + byteInQword, *src);
            src += 1u;
            curOff += 1u;
            remaining -= 1u;
        }
    }

    KiReleaseSpinLock(&s_PciLock);
    KeLowerIrql(oldIrql);
    return (Offset + Length > 256u) ? (256u - Offset) : Length;
}

static UCHAR PciResolveIrq(ULONG BusNumber, ULONG Dev) {
    ULONG curBus = BusNumber;
    ULONG rootSlot = Dev;
    ULONG depth = 0;

    if (BusNumber >= s_NumPciBuses) {
        return 0u;
    }

    // Walk up through PCI-to-PCI bridges to the host bridge's primary bus slot.
    while (s_PciBuses[curBus].LocalBus != 0u && depth < MAX_PCI_BUSES) {
        rootSlot = s_PciBuses[curBus].ParentSlot;
        curBus = s_PciBuses[curBus].ParentBus;
        depth++;
    }

    switch (s_PciBuses[curBus].BridgeIdx) {
    case 0u:
        // Bridge 0 (AGP): slot 16 -> MPIC IRQ 48.
        if (rootSlot == 16u) {
            return 48u;
        }
        break;

    case 1u:
        // Bridge 1 (Internal PCI): Open Firmware interrupt-map passed by arcunin.
        if (rootSlot < 32u && s_Bridge1IrqMap[rootSlot] != 0u) {
            return s_Bridge1IrqMap[rootSlot];
        }
        break;

    case 2u:
        // Bridge 2 (Uni-North 2): slots 13, 14 (FireWire), 15 (GMAC) -> IRQs 39, 40, 41.
        if (rootSlot >= 13u && rootSlot <= 15u) {
            return (UCHAR)(rootSlot + 26u);
        }
        break;
    }

    return 0u;
}

static BOOLEAN PciIsValidDevice(ULONG BusNumber, ULONG Dev, ULONG Func) {
    USHORT vid = 0xFFFFu;
    UCHAR hdrType = 0u;

    if (Dev >= PCI_MAX_DEVICES || Func >= PCI_MAX_FUNCTION) {
        return FALSE;
    }
    if (Func > 0u) {
        if (PciReadConfigRaw(BusNumber, Dev, 0u, 0x00u, &vid, sizeof(vid)) != sizeof(vid) ||
            vid == 0xFFFFu) {
            return FALSE;
        }
        PciReadConfigRaw(BusNumber, Dev, 0u, 0x0Eu, &hdrType, sizeof(hdrType));
        if ((hdrType & 0x80u) == 0u) {
            return FALSE;
        }
    }
    if (PciReadConfigRaw(BusNumber, Dev, Func, 0x00u, &vid, sizeof(vid)) != sizeof(vid) ||
        vid == 0xFFFFu) {
        return FALSE;
    }
    return TRUE;
}

VOID HalpInitializePciBus(VOID) {
    ULONG b;

    KeInitializeSpinLock(&s_PciLock);
    PciLoadInterruptMap();
    RtlZeroMemory(s_Bridges, sizeof(s_Bridges));
    RtlZeroMemory(s_PciBuses, sizeof(s_PciBuses));
    s_NumPciBuses = 0u;

    for (b = 0; b < UNIN_NUM_BRIDGES; b++) {
        PHYSICAL_ADDRESS pa;
        ULONG rootBusIdx;
        ULONG dev;

        pa.QuadPart = (ULONGLONG)UNIN_CFG_ADDR_PHYS(b);
        s_Bridges[b].CfgAddr = (PUCHAR)MmMapIoSpace(pa, PAGE_SIZE, MmNonCached);
        pa.QuadPart = (ULONGLONG)UNIN_CFG_DATA_PHYS(b);
        s_Bridges[b].CfgData = (PUCHAR)MmMapIoSpace(pa, PAGE_SIZE, MmNonCached);
        s_Bridges[b].IoBasePhys = UNIN_IO_BASE_PHYS(b);

        if (s_Bridges[b].CfgAddr == NULL || s_Bridges[b].CfgData == NULL) {
            continue;
        }
        if (s_NumPciBuses >= MAX_PCI_BUSES) {
            break;
        }

        rootBusIdx = s_NumPciBuses++;
        s_PciBuses[rootBusIdx].BridgeIdx = (UCHAR)b;
        s_PciBuses[rootBusIdx].LocalBus = 0u;
        s_PciBuses[rootBusIdx].ParentBus = (UCHAR)rootBusIdx;
        s_PciBuses[rootBusIdx].ParentSlot = 0u;
        s_PciBuses[rootBusIdx].Valid = TRUE;

        // Discover PCI-to-PCI bridges on this host bridge's primary bus.
        for (dev = 11u; dev < PCI_MAX_DEVICES; dev++) {
            USHORT vid = 0xFFFFu;
            UCHAR baseClass = 0, subClass = 0, hdrType = 0;
            UCHAR secBus = 0, subBus = 0;

            if (PciReadConfigRaw(rootBusIdx, dev, 0u, 0x00u, &vid, sizeof(vid)) != sizeof(vid) ||
                vid == 0xFFFFu) {
                continue;
            }
            PciReadConfigRaw(rootBusIdx, dev, 0u, 0x0Au, &subClass, 1u);
            PciReadConfigRaw(rootBusIdx, dev, 0u, 0x0Bu, &baseClass, 1u);
            PciReadConfigRaw(rootBusIdx, dev, 0u, 0x0Eu, &hdrType, 1u);

            if (baseClass == 0x06u && subClass == 0x04u && (hdrType & 0x7Fu) == 1u) {
                USHORT brCtl = 0u;
                USHORT cmdReg = 0u;

                // Disable Master Abort Mode (bit 5) and SERR# forwarding (bit 1) on the
                // PCI-to-PCI bridge (e.g. Sawtooth DEC 21154) so empty-slot config probes
                // return 0xFFFF instead of asserting SERR#/TEA# Machine Check.
                if (PciReadConfigRaw(rootBusIdx, dev, 0u, 0x3Eu, &brCtl, sizeof(brCtl)) == sizeof(brCtl)) {
                    USHORT newBrCtl = (USHORT)(brCtl & ~(0x0020u | 0x0002u));
                    if (newBrCtl != brCtl) {
                        PciWriteConfigRaw(rootBusIdx, dev, 0u, 0x3Eu, &newBrCtl, sizeof(newBrCtl));
                    }
                }
                if (PciReadConfigRaw(rootBusIdx, dev, 0u, 0x04u, &cmdReg, sizeof(cmdReg)) == sizeof(cmdReg)) {
                    USHORT newCmd = (USHORT)(cmdReg & ~(0x0100u | 0x0040u));
                    if (newCmd != cmdReg) {
                        PciWriteConfigRaw(rootBusIdx, dev, 0u, 0x04u, &newCmd, sizeof(newCmd));
                    }
                }

                PciReadConfigRaw(rootBusIdx, dev, 0u, 0x19u, &secBus, 1u);
                PciReadConfigRaw(rootBusIdx, dev, 0u, 0x1Au, &subBus, 1u);
                if (secBus > 0u && subBus >= secBus) {
                    ULONG lb;
                    for (lb = secBus; lb <= subBus && s_NumPciBuses < MAX_PCI_BUSES; lb++) {
                        ULONG idx = s_NumPciBuses++;
                        s_PciBuses[idx].BridgeIdx = (UCHAR)b;
                        s_PciBuses[idx].LocalBus = (UCHAR)lb;
                        s_PciBuses[idx].ParentBus = (UCHAR)rootBusIdx;
                        s_PciBuses[idx].ParentSlot = (UCHAR)dev;
                        s_PciBuses[idx].Valid = TRUE;
                    }
                }
            }
        }
    }
}

NTHALAPI ULONG HalGetBusDataByOffset(
    IN BUS_DATA_TYPE BusDataType,
    IN ULONG BusNumber,
    IN ULONG SlotNumber,
    IN PVOID Buffer,
    IN ULONG Offset,
    IN ULONG Length
    )
{
    PCI_SLOT_NUMBER slot;
    ULONG dev, func, got;

    if (BusDataType != PCIConfiguration) {
        return 0u;
    }
    if (BusNumber >= s_NumPciBuses) {
        return 0u;
    }

    slot.u.AsULONG = SlotNumber;
    dev = slot.u.bits.DeviceNumber;
    func = slot.u.bits.FunctionNumber;

    if (!PciIsValidDevice(BusNumber, dev, func)) {
        if (Length >= 2u && Offset == 0u) {
            *(PUSHORT)Buffer = PCI_INVALID_VENDORID;
            return 2u;
        }
        return 0u;
    }

    got = PciReadConfigRaw(BusNumber, dev, func, Offset, Buffer, Length);

    // Ensure InterruptLine (config offset 0x3C) reflects the real MPIC IRQ
    // (fixes Uni-North AGP IRQ 48, Bridge 1 OF map, and Bridge 2 GMAC/FW IRQs).
    if (got > 0u && Offset <= 0x3Cu && (Offset + got) > 0x3Cu) {
        UCHAR irq = PciResolveIrq(BusNumber, dev);
        if (irq != 0u) {
            UCHAR curLine = ((PUCHAR)Buffer)[0x3Cu - Offset];
            UCHAR pin = 0u;
            PciReadConfigRaw(BusNumber, dev, func, 0x3Du, &pin, 1u);
            if (pin != 0u || curLine == 0u || curLine == 0xFFu) {
                ((PUCHAR)Buffer)[0x3Cu - Offset] = irq;
            }
        }
    }

    return got;
}

NTHALAPI ULONG HalGetBusData(
    IN BUS_DATA_TYPE BusDataType,
    IN ULONG BusNumber,
    IN ULONG SlotNumber,
    IN PVOID Buffer,
    IN ULONG Length
    )
{
    return HalGetBusDataByOffset(BusDataType, BusNumber, SlotNumber, Buffer, 0u, Length);
}

NTHALAPI ULONG HalSetBusDataByOffset(
    IN BUS_DATA_TYPE BusDataType,
    IN ULONG BusNumber,
    IN ULONG SlotNumber,
    IN PVOID Buffer,
    IN ULONG Offset,
    IN ULONG Length
    )
{
    PCI_SLOT_NUMBER slot;
    ULONG dev, func;

    if (BusDataType != PCIConfiguration || BusNumber >= s_NumPciBuses) {
        return 0u;
    }

    slot.u.AsULONG = SlotNumber;
    dev = slot.u.bits.DeviceNumber;
    func = slot.u.bits.FunctionNumber;

    if (!PciIsValidDevice(BusNumber, dev, func)) {
        return 0u;
    }

    return PciWriteConfigRaw(BusNumber, dev, func, Offset, Buffer, Length);
}

NTHALAPI ULONG HalSetBusData(
    IN BUS_DATA_TYPE BusDataType,
    IN ULONG BusNumber,
    IN ULONG SlotNumber,
    IN PVOID Buffer,
    IN ULONG Length
    )
{
    return HalSetBusDataByOffset(BusDataType, BusNumber, SlotNumber, Buffer, 0u, Length);
}

NTHALAPI BOOLEAN HalTranslateBusAddress(
    IN INTERFACE_TYPE InterfaceType,
    IN ULONG BusNumber,
    IN PHYSICAL_ADDRESS BusAddress,
    IN OUT PULONG AddressSpace,
    OUT PPHYSICAL_ADDRESS TranslatedAddress
    )
{
    if (AddressSpace == NULL || TranslatedAddress == NULL) {
        return FALSE;
    }

    if (InterfaceType == Internal) {
        *TranslatedAddress = BusAddress;
        *AddressSpace = 0u;
        return TRUE;
    }

    if (InterfaceType == VMEBus) {
        // Mac-IO (VMEBus) drivers such as atapimio.sys pass offsets relative to Mac-IO base
        // (e.g. 0x1F000 / 0x20000 / 0x21000). Translate relative offsets into HalpMacIoPhys.
        TranslatedAddress->HighPart = BusAddress.HighPart;
        if (BusAddress.HighPart == 0 && BusAddress.LowPart < 0x00100000u) {
            TranslatedAddress->LowPart = HalpMacIoPhys + BusAddress.LowPart;
        } else {
            TranslatedAddress->LowPart = BusAddress.LowPart;
        }
        *AddressSpace = 0u;
        return TRUE;
    }

    if (InterfaceType == PCIBus) {
        if (BusNumber >= s_NumPciBuses) {
            return FALSE;
        }
        if (*AddressSpace == 0u) {
            // PCI memory space is 1:1 identity-mapped on Uni-North (covers AGP, KeyLargo, OHCI, GMAC).
            *TranslatedAddress = BusAddress;
            *AddressSpace = 0u;
            return TRUE;
        }
        if (*AddressSpace == 1u) {
            // PCI I/O space is memory-mapped in each Uni-North host bridge's 16 MB I/O window.
            ULONG bridge = s_PciBuses[BusNumber].BridgeIdx;
            TranslatedAddress->HighPart = 0;
            TranslatedAddress->LowPart = s_Bridges[bridge].IoBasePhys + (BusAddress.LowPart & 0x00FFFFFFu);
            *AddressSpace = 0u;
            return TRUE;
        }
    }

    return FALSE;
}

NTHALAPI ULONG HalGetInterruptVector(
    IN INTERFACE_TYPE InterfaceType,
    IN ULONG BusNumber,
    IN ULONG BusInterruptLevel,
    IN ULONG BusInterruptVector,
    OUT PKIRQL Irql,
    OUT PKAFFINITY Affinity
    )
{
    UNREFERENCED_PARAMETER(BusNumber);

    if (InterfaceType == Internal || InterfaceType == VMEBus || InterfaceType == PCIBus) {
        return HalpGetSystemInterruptVector(BusInterruptLevel, BusInterruptVector, Irql, Affinity);
    }

    *Affinity = 0;
    return DEVICE_VECTORS;
}

NTHALAPI NTSTATUS HalAdjustResourceList(IN OUT PIO_RESOURCE_REQUIREMENTS_LIST *pResourceList) {
    UNREFERENCED_PARAMETER(pResourceList);
    return STATUS_SUCCESS;
}

NTHALAPI NTSTATUS HalAssignSlotResources(
    IN PUNICODE_STRING RegistryPath,
    IN PUNICODE_STRING DriverClassName OPTIONAL,
    IN PDRIVER_OBJECT DriverObject,
    IN PDEVICE_OBJECT DeviceObject OPTIONAL,
    IN INTERFACE_TYPE BusType,
    IN ULONG BusNumber,
    IN ULONG SlotNumber,
    IN OUT PCM_RESOURCE_LIST *AllocatedResources
    )
{
    PCI_COMMON_CONFIG cfg;
    PCI_SLOT_NUMBER slot;
    ULONG dev, func, i, barCount;
    ULONG numDescs = 0;
    ULONG barStarts[PCI_TYPE0_ADDRESSES];
    ULONG barLengths[PCI_TYPE0_ADDRESSES];
    BOOLEAN barIsIo[PCI_TYPE0_ADDRESSES];
    UCHAR irqLine = 0;
    USHORT origCmd, disabledCmd;
    ULONG listSize;
    PIO_RESOURCE_REQUIREMENTS_LIST reqList;
    PIO_RESOURCE_DESCRIPTOR reqDesc;
    NTSTATUS status;

    if (AllocatedResources == NULL) {
        return STATUS_INVALID_PARAMETER;
    }
    *AllocatedResources = NULL;

    if (BusType != PCIBus || BusNumber >= s_NumPciBuses) {
        return STATUS_NO_SUCH_DEVICE;
    }

    slot.u.AsULONG = SlotNumber;
    dev = slot.u.bits.DeviceNumber;
    func = slot.u.bits.FunctionNumber;

    if (HalGetBusData(PCIConfiguration, BusNumber, SlotNumber, &cfg, PCI_COMMON_HDR_LENGTH) < PCI_COMMON_HDR_LENGTH ||
        cfg.VendorID == PCI_INVALID_VENDORID) {
        return STATUS_NO_SUCH_DEVICE;
    }

    barCount = ((cfg.HeaderType & 0x7Fu) == 0u) ? PCI_TYPE0_ADDRESSES : 2u;

    // Probe each BAR size cleanly (disable decode during probe, restore immediately).
    origCmd = cfg.Command;
    disabledCmd = (USHORT)(origCmd & ~(PCI_ENABLE_IO_SPACE | PCI_ENABLE_MEMORY_SPACE));
    PciWriteConfigRaw(BusNumber, dev, func, FIELD_OFFSET(PCI_COMMON_CONFIG, Command), &disabledCmd, sizeof(disabledCmd));

    for (i = 0; i < barCount; i++) {
        ULONG barOff = FIELD_OFFSET(PCI_COMMON_CONFIG, u.type0.BaseAddresses[0]) + (i * 4u);
        ULONG origBar = cfg.u.type0.BaseAddresses[i];
        ULONG allOnes = 0xFFFFFFFFu;
        ULONG probe = 0u;
        ULONG mask, size;

        barStarts[i] = 0u;
        barLengths[i] = 0u;
        barIsIo[i] = FALSE;

        if (origBar == 0u) {
            continue;
        }

        PciWriteConfigRaw(BusNumber, dev, func, barOff, &allOnes, 4u);
        PciReadConfigRaw(BusNumber, dev, func, barOff, &probe, 4u);
        PciWriteConfigRaw(BusNumber, dev, func, barOff, &origBar, 4u);

        if (probe == 0u || probe == 0xFFFFFFFFu) {
            continue;
        }

        if ((origBar & 1u) != 0u) {
            mask = probe & ~0x3u;
            size = (~mask) + 1u;
            if (size != 0u && size <= 0x10000u) {
                barStarts[i] = origBar & ~0x3u;
                barLengths[i] = size;
                barIsIo[i] = TRUE;
                numDescs++;
            }
        } else {
            mask = probe & ~0xFu;
            size = (~mask) + 1u;
            if (size != 0u) {
                barStarts[i] = origBar & ~0xFu;
                barLengths[i] = size;
                barIsIo[i] = FALSE;
                numDescs++;
            }
            if ((origBar & 0x6u) == 0x4u) {
                // 64-bit BAR consumes next BAR slot as upper 32 bits.
                i++;
            }
        }
    }

    PciWriteConfigRaw(BusNumber, dev, func, FIELD_OFFSET(PCI_COMMON_CONFIG, Command), &origCmd, sizeof(origCmd));

    if (cfg.u.type0.InterruptPin != 0u && cfg.u.type0.InterruptLine != 0u && cfg.u.type0.InterruptLine != 0xFFu) {
        irqLine = cfg.u.type0.InterruptLine;
        numDescs++;
    }

    // Build IO_RESOURCE_REQUIREMENTS_LIST and pass to IoAssignResources.
    listSize = sizeof(IO_RESOURCE_REQUIREMENTS_LIST) +
               ((numDescs > 0u ? (numDescs - 1u) : 0u) * sizeof(IO_RESOURCE_DESCRIPTOR));
    reqList = (PIO_RESOURCE_REQUIREMENTS_LIST)ExAllocatePool(PagedPool, listSize);
    if (reqList == NULL) {
        return STATUS_INSUFFICIENT_RESOURCES;
    }

    RtlZeroMemory(reqList, listSize);
    reqList->ListSize = listSize;
    reqList->InterfaceType = PCIBus;
    reqList->BusNumber = BusNumber;
    reqList->SlotNumber = SlotNumber;
    reqList->AlternativeLists = 1u;
    reqList->List[0].Version = 1u;
    reqList->List[0].Revision = 1u;
    reqList->List[0].Count = numDescs;

    reqDesc = reqList->List[0].Descriptors;
    for (i = 0; i < barCount; i++) {
        if (barLengths[i] == 0u) {
            continue;
        }
        reqDesc->Option = 0;
        reqDesc->ShareDisposition = CmResourceShareDeviceExclusive;
        if (barIsIo[i]) {
            reqDesc->Type = CmResourceTypePort;
            reqDesc->Flags = CM_RESOURCE_PORT_IO;
            reqDesc->u.Port.Length = barLengths[i];
            reqDesc->u.Port.Alignment = 1u;
            reqDesc->u.Port.MinimumAddress.QuadPart = (LONGLONG)barStarts[i];
            reqDesc->u.Port.MaximumAddress.QuadPart = (LONGLONG)(barStarts[i] + barLengths[i] - 1u);
        } else {
            reqDesc->Type = CmResourceTypeMemory;
            reqDesc->Flags = CM_RESOURCE_MEMORY_READ_WRITE;
            reqDesc->u.Memory.Length = barLengths[i];
            reqDesc->u.Memory.Alignment = 1u;
            reqDesc->u.Memory.MinimumAddress.QuadPart = (LONGLONG)barStarts[i];
            reqDesc->u.Memory.MaximumAddress.QuadPart = (LONGLONG)(barStarts[i] + barLengths[i] - 1u);
        }
        reqDesc++;
    }

    if (irqLine != 0u) {
        reqDesc->Option = 0;
        reqDesc->Type = CmResourceTypeInterrupt;
        reqDesc->ShareDisposition = CmResourceShareShared;
        reqDesc->Flags = CM_RESOURCE_INTERRUPT_LEVEL_SENSITIVE;
        reqDesc->u.Interrupt.MinimumVector = irqLine;
        reqDesc->u.Interrupt.MaximumVector = irqLine;
    }

    status = IoAssignResources(
        RegistryPath,
        DriverClassName,
        DriverObject,
        DeviceObject,
        reqList,
        AllocatedResources
        );

    ExFreePool(reqList);
    return status;
}
