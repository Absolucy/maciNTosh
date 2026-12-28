// Hardware layer for Apple KeyLargo/Heathrow DAVBus (AWACS/Screamer) and DBDMA.
#include "macsnd_sys.h"
#include <runtime.h>
#include <macinfo.h>

static BOOLEAN MacSndModelEquals(const char *Model, const char *Expected) {
    while (*Expected != '\0') {
        if (*Model != *Expected) {
            return FALSE;
        }
        Model++;
        Expected++;
    }
    return (BOOLEAN)(*Model == '\0');
}

static ULONG MacSndDetectHwModel(VOID) {
    PVOID *rb = RUNTIME_BLOCK;
    const MAC_BOOT *mb;

    if (rb == NULL) {
        return MACSND_HW_OTHER;
    }
    mb = (const MAC_BOOT *)rb[MAC_SLOT];
    if (mb == NULL || mb->Magic != MAC_BOOT_MAGIC) {
        return MACSND_HW_OTHER;
    }
    if (MacSndModelEquals(mb->Model, "PowerMac2,1")) {
        return MACSND_HW_IMAC1;
    }
    if (MacSndModelEquals(mb->Model, "PowerMac2,2") ||
        MacSndModelEquals(mb->Model, "PowerMac4,1")) {
        return MACSND_HW_IMAC2;
    }
    return MACSND_HW_OTHER;
}

// Native AWACS/Screamer hardware sample rate table (indices 0..7).
static const ULONG s_AwacsRates[8] = {
    44100u, 29400u, 22050u, 17640u, 14700u, 11025u, 8820u, 7350u
};

static VOID MacSndSleepMs(ULONG Ms) {
    LARGE_INTEGER interval;
    if (Ms == 0) {
        return;
    }
    if (KeGetCurrentIrql() < DISPATCH_LEVEL) {
        interval.QuadPart = -((LONGLONG)Ms * 10000LL);
        KeDelayExecutionThread(KernelMode, FALSE, &interval);
    } else {
        while (Ms-- > 0) {
            KeStallExecutionProcessor(1000);
        }
    }
}

BOOLEAN MacSndBusIsLittleEndian(VOID) {
    ULONG ibat3l;
    // halunin sets IBAT3L bit 0 on Uni-North big-endian bus systems.
    __asm__ __volatile__("mfspr %0, 535" : "=r"(ibat3l));
    return (BOOLEAN)((ibat3l & 1u) == 0);
}

ULONG MacSndRead32L(PMACSND_DEVEXT Dev, PVOID Addr) {
    ULONG a = (ULONG)Addr;
    ULONG v;
    if (Dev->BusLittleEndian) {
        __asm__ __volatile__("lwz %0, 0(%1) ; sync" : "=r"(v) : "b"(a) : "memory");
        return v;
    }
    a ^= 4u;
    __asm__ __volatile__("lwbrx %0, 0, %1 ; sync" : "=r"(v) : "r"(a) : "memory");
    return v;
}

VOID MacSndWrite32L(PMACSND_DEVEXT Dev, PVOID Addr, ULONG Val) {
    ULONG a = (ULONG)Addr;
    if (Dev->BusLittleEndian) {
        __asm__ __volatile__("stw %0, 0(%1) ; eieio" : : "r"(Val), "b"(a) : "memory");
        return;
    }
    a ^= 4u;
    __asm__ __volatile__("stwbrx %0, 0, %1 ; eieio" : : "r"(Val), "r"(a) : "memory");
}

USHORT MacSndDmaRead16L(PMACSND_DEVEXT Dev, PVOID Addr) {
    ULONG a = (ULONG)Addr;
    USHORT v;
    if (Dev->BusLittleEndian) {
        __asm__ __volatile__("lhz %0, 0(%1) ; sync" : "=r"(v) : "b"(a) : "memory");
        return v;
    }
    a ^= 6u;
    __asm__ __volatile__("lhbrx %0, 0, %1 ; sync" : "=r"(v) : "r"(a) : "memory");
    return v;
}

VOID MacSndDmaWrite16L(PMACSND_DEVEXT Dev, PVOID Addr, USHORT Val) {
    ULONG a = (ULONG)Addr;
    if (Dev->BusLittleEndian) {
        __asm__ __volatile__("sth %0, 0(%1)" : : "r"(Val), "b"(a) : "memory");
        return;
    }
    a ^= 6u;
    __asm__ __volatile__("sthbrx %0, 0, %1" : : "r"(Val), "r"(a) : "memory");
}

VOID MacSndDmaWrite32L(PMACSND_DEVEXT Dev, PVOID Addr, ULONG Val) {
    ULONG a = (ULONG)Addr;
    if (Dev->BusLittleEndian) {
        __asm__ __volatile__("stw %0, 0(%1)" : : "r"(Val), "b"(a) : "memory");
        return;
    }
    a ^= 4u;
    __asm__ __volatile__("stwbrx %0, 0, %1" : : "r"(Val), "r"(a) : "memory");
}

VOID MacSndDmaWrite32BE(PMACSND_DEVEXT Dev, PVOID Addr, ULONG Val) {
    ULONG a = (ULONG)Addr;
    if (Dev->BusLittleEndian) {
        __asm__ __volatile__("stwbrx %0, 0, %1" : : "r"(Val), "r"(a) : "memory");
        return;
    }
    a ^= 4u;
    __asm__ __volatile__("stw %0, 0(%1)" : : "r"(Val), "b"(a) : "memory");
}

static BOOLEAN MacSndWaitCodecValid(PMACSND_DEVEXT Dev, ULONG TimeoutMs) {
    ULONG i;
    for (i = 0; i < TimeoutMs * 10u; i++) {
        ULONG st = MacSndRead32L(Dev, Dev->AwacsBase + AWACS_REG_CODEC_STAT);
        if (st != 0xFFFFFFFFu && (st & AWACS_STAT_VALID) != 0) {
            return TRUE;
        }
        KeStallExecutionProcessor(100);
    }
    return FALSE;
}

static VOID MacSndWriteCodecRaw(PMACSND_DEVEXT Dev, ULONG RegIdx, ULONG Data) {
    ULONG timeout;
    ULONG cmd = ((RegIdx & 0x7u) << AWACS_CC_ADDR_SHIFT) | (Data & AWACS_CC_DATA_MASK);

    if (Dev->IsScreamer) {
        // CS4210 recalibration can hold VALID low well past 20 ms; wait up to 2 s at passive IRQL.
        BOOLEAN canSleep = (BOOLEAN)(KeGetCurrentIrql() < DISPATCH_LEVEL);
        for (timeout = 0; timeout < 2000u; timeout++) {
            ULONG st = MacSndRead32L(Dev, Dev->AwacsBase + AWACS_REG_CODEC_STAT);
            if ((st & AWACS_STAT_VALID) != 0) {
                break;
            }
            if (canSleep) {
                MacSndSleepMs(1u);
            } else {
                KeStallExecutionProcessor(10);
            }
        }
    }

    for (timeout = 0; timeout < 2000u; timeout++) {
        if ((MacSndRead32L(Dev, Dev->AwacsBase + AWACS_REG_CODEC_CTRL) & AWACS_CC_NEWECMD) == 0) {
            break;
        }
        KeStallExecutionProcessor(10);
    }

    MacSndWrite32L(Dev, Dev->AwacsBase + AWACS_REG_CODEC_CTRL, cmd);

    for (timeout = 0; timeout < 2000u; timeout++) {
        if ((MacSndRead32L(Dev, Dev->AwacsBase + AWACS_REG_CODEC_CTRL) & AWACS_CC_NEWECMD) == 0) {
            break;
        }
        KeStallExecutionProcessor(10);
    }
}

static VOID MacSndWriteCodecReg(PMACSND_DEVEXT Dev, ULONG RegIdx, ULONG Data) {
    Dev->CodecReg[RegIdx & 0x7u] = Data & AWACS_CC_DATA_MASK;
    MacSndWriteCodecRaw(Dev, RegIdx, Data);
}

static BOOLEAN MacSndDetectMacIo(PMACSND_DEVEXT Dev) {
    ULONG bus, dev;
    PCI_SLOT_NUMBER slot;
    PCI_COMMON_CONFIG cfg;

    slot.u.AsULONG = 0;

    for (bus = 0; bus < 16u; bus++) {
        for (dev = 0; dev < PCI_MAX_DEVICES; dev++) {
            ULONG got;
            USHORT did;

            slot.u.bits.DeviceNumber = dev;
            slot.u.bits.FunctionNumber = 0;

            got = HalGetBusData(
                PCIConfiguration,
                bus,
                slot.u.AsULONG,
                &cfg,
                PCI_COMMON_HDR_LENGTH
                );
            if (got == 0) {
                break;
            }
            if (got < PCI_COMMON_HDR_LENGTH || cfg.VendorID != APPLE_PCI_VENDOR_ID) {
                continue;
            }

            did = cfg.DeviceID;
            if (did != MACIO_DEV_KEYLARGO &&
                did != MACIO_DEV_PANGEA &&
                did != MACIO_DEV_HEATHROW &&
                did != MACIO_DEV_PADDINGTON) {
                continue;
            }

            {
                ULONG bar0 = cfg.u.type0.BaseAddresses[0] & ~0xFu;
                PHYSICAL_ADDRESS busAddr, translated;
                ULONG addrSpace = 0;

                if (bar0 == 0) {
                    continue;
                }

                busAddr.QuadPart = (ULONGLONG)bar0;
                if (!HalTranslateBusAddress(PCIBus, bus, busAddr, &addrSpace, &translated)) {
                    translated = busAddr;
                }

                Dev->PciBus = bus;
                Dev->PciDevice = dev;
                Dev->MacIoDeviceId = did;
                Dev->IsKeyLargo = (BOOLEAN)(did == MACIO_DEV_KEYLARGO || did == MACIO_DEV_PANGEA);
                Dev->MacIoPhys = translated;

                DbgPrint("[macsnd] found MacIO %04x:%04x at PCI %u:%02u bar0=%08x\n",
                    cfg.VendorID, did, bus, dev, translated.LowPart);
                return TRUE;
            }
        }
    }

    return FALSE;
}

VOID MacSndZeroPeriod(PMACSND_DEVEXT Dev, ULONG PeriodIdx) {
    PUCHAR base = Dev->PeriodVirt[PeriodIdx];
    ULONG off;
    for (off = 0; off < MACSND_MAX_PERIOD_BYTES; off += 4u) {
        MacSndDmaWrite32BE(Dev, base + off, 0u);
    }
    __asm__ __volatile__("eieio" ::: "memory");
}

VOID MacSndDmaStop(PMACSND_DEVEXT Dev) {
    ULONG timeout;
    // Clear RUN, WAKE, FLUSH, PAUSE (upper 16 bits = mask, lower 16 bits = 0).
    MacSndWrite32L(
        Dev,
        Dev->TxDmaBase + DBDMA_REG_CONTROL,
        (DBDMA_RUN | DBDMA_WAKE | DBDMA_FLUSH | DBDMA_PAUSE) << 16
        );

    for (timeout = 0; timeout < 50000u; timeout++) {
        if ((MacSndRead32L(Dev, Dev->TxDmaBase + DBDMA_REG_STATUS) & (DBDMA_RUN | DBDMA_ACTIVE)) == 0) {
            break;
        }
        KeStallExecutionProcessor(1);
    }
}

VOID MacSndDmaSetupDescriptors(PMACSND_DEVEXT Dev) {
    ULONG i;
    PUCHAR desc;

    for (i = 0; i < MACSND_NUM_PERIODS; i++) {
        desc = Dev->DescPageVirt + (i * DBDMA_DESC_SIZE);
        MacSndDmaWrite16L(Dev, desc + DBDMA_OFF_REQ_COUNT, (USHORT)Dev->PeriodBytes);
        MacSndDmaWrite16L(Dev, desc + DBDMA_OFF_COMMAND, (USHORT)(DBDMA_CMD_OUTPUT_MORE | DBDMA_INTR_ALWAYS));
        MacSndDmaWrite32L(Dev, desc + DBDMA_OFF_PHY_ADDR, Dev->PeriodPhys[i]);
        MacSndDmaWrite32L(Dev, desc + DBDMA_OFF_CMD_DEP, 0u);
        MacSndDmaWrite16L(Dev, desc + DBDMA_OFF_RES_COUNT, 0u);
        MacSndDmaWrite16L(Dev, desc + DBDMA_OFF_XFER_STATUS, 0u);
    }

    // Loop descriptor branching back to descriptor 0.
    desc = Dev->DescPageVirt + (MACSND_NUM_PERIODS * DBDMA_DESC_SIZE);
    MacSndDmaWrite16L(Dev, desc + DBDMA_OFF_REQ_COUNT, 0u);
    MacSndDmaWrite16L(Dev, desc + DBDMA_OFF_COMMAND, (USHORT)(DBDMA_CMD_NOP | DBDMA_BR_ALWAYS));
    MacSndDmaWrite32L(Dev, desc + DBDMA_OFF_PHY_ADDR, 0u);
    MacSndDmaWrite32L(Dev, desc + DBDMA_OFF_CMD_DEP, Dev->DescPagePhys);
    MacSndDmaWrite16L(Dev, desc + DBDMA_OFF_RES_COUNT, 0u);
    MacSndDmaWrite16L(Dev, desc + DBDMA_OFF_XFER_STATUS, 0u);

    __asm__ __volatile__("eieio" ::: "memory");
}

VOID MacSndDmaStart(PMACSND_DEVEXT Dev) {
    MacSndDmaStop(Dev);
    MacSndWrite32L(Dev, Dev->TxDmaBase + DBDMA_REG_CMDPTR_HI, 0u);
    MacSndWrite32L(Dev, Dev->TxDmaBase + DBDMA_REG_CMDPTR, Dev->DescPagePhys);
    (VOID)MacSndRead32L(Dev, Dev->TxDmaBase + DBDMA_REG_STATUS);
    MacSndWrite32L(
        Dev,
        Dev->TxDmaBase + DBDMA_REG_CONTROL,
        ((DBDMA_RUN | DBDMA_WAKE) << 16) | (DBDMA_RUN | DBDMA_WAKE)
        );
}

VOID MacSndDmaFlushFifoWithStop(PMACSND_DEVEXT Dev) {
    PUCHAR stopDesc = Dev->StopDescVirt;

    MacSndDmaStop(Dev);
    MacSndDmaWrite16L(Dev, stopDesc + DBDMA_OFF_REQ_COUNT, 0u);
    MacSndDmaWrite16L(Dev, stopDesc + DBDMA_OFF_COMMAND, DBDMA_CMD_STOP);
    MacSndDmaWrite32L(Dev, stopDesc + DBDMA_OFF_PHY_ADDR, 0u);
    MacSndDmaWrite32L(Dev, stopDesc + DBDMA_OFF_CMD_DEP, 0u);
    MacSndDmaWrite16L(Dev, stopDesc + DBDMA_OFF_RES_COUNT, 0u);
    MacSndDmaWrite16L(Dev, stopDesc + DBDMA_OFF_XFER_STATUS, 0u);
    __asm__ __volatile__("eieio" ::: "memory");

    MacSndWrite32L(Dev, Dev->TxDmaBase + DBDMA_REG_CMDPTR_HI, 0u);
    MacSndWrite32L(Dev, Dev->TxDmaBase + DBDMA_REG_CMDPTR, Dev->StopDescPhys);
    MacSndWrite32L(Dev, Dev->TxDmaBase + DBDMA_REG_CONTROL, (DBDMA_RUN << 16) | DBDMA_RUN);
    MacSndSleepMs(5);
    MacSndDmaStop(Dev);
}

VOID MacSndHwSetRate(PMACSND_DEVEXT Dev, ULONG RateIndex) {
    ULONG ctrl, r1;

    RateIndex &= 0x7u;
    Dev->HwRateIndex = RateIndex;
    Dev->HwRate = s_AwacsRates[RateIndex];

    ctrl = (Dev->ControlReg & ~AWACS_CTRL_RATE_MASK) | (RateIndex << AWACS_CTRL_RATE_SHIFT);
    Dev->ControlReg = ctrl;
    MacSndWrite32L(Dev, Dev->AwacsBase + AWACS_REG_CONTROL, ctrl);

    // KeyLargo cannot hardware byte-swap reliably; always stream native BE S16 stereo.
    MacSndWrite32L(Dev, Dev->AwacsBase + AWACS_REG_BYTESWAP, 0u);

    r1 = (Dev->CodecReg[1] & ~AWACS_R1_RATE_MASK) | (RateIndex << AWACS_R1_RATE_SHIFT);
    MacSndWriteCodecReg(Dev, 1u, r1);
}

static ULONG MacSndVolToAtten(ULONG Vol) {
    ULONG step;
    if (Vol >= 65535u) {
        return 0u;
    }
    step = (Vol * 15u + 32767u) / 65535u;
    if (step > 15u) {
        step = 15u;
    }
    return 15u - step;
}

VOID MacSndHwApplyMixer(PMACSND_DEVEXT Dev) {
    ULONG attenL = MacSndVolToAtten(Dev->MasterVolLeft);
    ULONG attenR = MacSndVolToAtten(Dev->MasterVolRight);
    ULONG volReg = AWACS_VOL_ENCODE(attenL, attenR);
    ULONG r1 = Dev->CodecReg[1];
    BOOLEAN muted = Dev->MasterMute || (Dev->MasterVolLeft == 0u && Dev->MasterVolRight == 0u);

    MacSndWriteCodecReg(Dev, 2u, volReg);
    MacSndWriteCodecReg(Dev, 4u, volReg);

    r1 |= (AWACS_R1_MUTE_HEADPHONE | AWACS_R1_MUTE_SPEAKER);
    if (Dev->HwModel == MACSND_HW_IMAC1 || Dev->HwModel == MACSND_HW_IMAC2) {
        // Slot-loading iMac G3 uses PAROUT1 to gate the internal speaker amp:
        // active-high mute on PowerMac2,1 (IMAC1), active-low mute on PowerMac2,2/4,1 (IMAC2).
        // Front headphone jacks share Route C (SPK); side line-out uses Route A (HD).
        if (Dev->HwModel == MACSND_HW_IMAC1) {
            r1 |= AWACS_R1_PAROUT1;
        } else {
            r1 &= ~AWACS_R1_PAROUT1;
        }

        if (!muted) {
            if (Dev->OutputRoute == MACSND_SPEAKER ||
                (Dev->OutputRoute == MACSND_AUTO && !Dev->HeadphonePlugged)) {
                r1 &= ~AWACS_R1_MUTE_SPEAKER;
                if (Dev->HwModel == MACSND_HW_IMAC1) {
                    r1 &= ~AWACS_R1_PAROUT1;
                } else {
                    r1 |= AWACS_R1_PAROUT1;
                }
            } else if (Dev->OutputRoute == MACSND_HEADPHONE) {
                r1 &= ~(AWACS_R1_MUTE_HEADPHONE | AWACS_R1_MUTE_SPEAKER);
            } else {
                if ((Dev->ImacJackSense & AWACS_SENSE_IMAC_SIDE) != 0u) {
                    r1 &= ~AWACS_R1_MUTE_HEADPHONE;
                }
                if ((Dev->ImacJackSense & (AWACS_SENSE_IMAC_HP_L | AWACS_SENSE_IMAC_HP_R)) != 0u) {
                    r1 &= ~AWACS_R1_MUTE_SPEAKER;
                }
            }
        }
    } else if (!muted) {
        if (Dev->OutputRoute == MACSND_SPEAKER) {
            r1 &= ~AWACS_R1_MUTE_SPEAKER;
        } else if (Dev->OutputRoute == MACSND_HEADPHONE || Dev->HeadphonePlugged) {
            r1 &= ~AWACS_R1_MUTE_HEADPHONE;
        } else {
            // Nothing in rear jack: unmute internal speaker (and leave Route A unmuted).
            r1 &= ~(AWACS_R1_MUTE_SPEAKER | AWACS_R1_MUTE_HEADPHONE);
        }
    }
    MacSndWriteCodecReg(Dev, 1u, r1);
}

VOID MacSndHwUpdateAutomute(PMACSND_DEVEXT Dev) {
    ULONG stat = MacSndRead32L(Dev, Dev->AwacsBase + AWACS_REG_CODEC_STAT);
    ULONG senseMask;
    BOOLEAN plugged;

    if (Dev->HwModel == MACSND_HW_IMAC1 || Dev->HwModel == MACSND_HW_IMAC2) {
        senseMask = AWACS_SENSE_IMAC_ALL;
        Dev->ImacJackSense = stat & AWACS_SENSE_IMAC_ALL;
    } else {
        // PowerMac3,1 (KeyLargo Screamer) uses bit 2 (AWACS_SENSE_LINEOUT = 0x04) ONLY;
        // bit 3 (0x08) is not the headphone jack on Sawtooth and can read high when unplugged.
        senseMask = Dev->IsKeyLargo ? AWACS_SENSE_LINEOUT : AWACS_SENSE_HEADPHONE;
    }
    plugged = (BOOLEAN)((stat & senseMask) != 0);

    if (plugged != Dev->HeadphonePlugged) {
        Dev->HeadphonePlugged = plugged;
        DbgPrint("[macsnd] jack sense changed: %s (stat=%08x mask=%x)\n",
            plugged ? "headphone/line-out" : "internal speaker", stat, senseMask);
    }
    MacSndHwApplyMixer(Dev);
}

static BOOLEAN MacSndConnectIrq(
    PMACSND_DEVEXT Dev,
    ULONG BusIrq,
    KINTERRUPT_MODE Mode,
    BOOLEAN Shareable,
    PKSERVICE_ROUTINE Isr,
    PKINTERRUPT *OutInterrupt
    )
{
    ULONG vector;
    KIRQL irql;
    KAFFINITY affinity = 0;
    NTSTATUS status;

    vector = HalGetInterruptVector(Internal, 0, BusIrq, BusIrq, &irql, &affinity);
    if (vector == 0 || affinity == 0) {
        vector = HalGetInterruptVector(PCIBus, Dev->PciBus, BusIrq, BusIrq, &irql, &affinity);
    }
    if (vector == 0 || affinity == 0) {
        DbgPrint("[macsnd] HalGetInterruptVector failed for irq=%u\n", BusIrq);
        return FALSE;
    }

    status = IoConnectInterrupt(
        OutInterrupt,
        Isr,
        Dev,
        NULL,
        vector,
        irql,
        irql,
        Mode,
        Shareable,
        affinity,
        FALSE
        );
    if (!NT_SUCCESS(status)) {
        DbgPrint("[macsnd] IoConnectInterrupt(irq=%u, vec=%u) failed: %08x\n",
            BusIrq, vector, status);
        *OutInterrupt = NULL;
        return FALSE;
    }

    DbgPrint("[macsnd] connected irq=%u (vec=%u irql=%u mode=%u)\n",
        BusIrq, vector, irql, Mode);
    return TRUE;
}

static BOOLEAN MacSndAllocateDmaMemory(PMACSND_DEVEXT Dev) {
    ULONG i;
    PHYSICAL_ADDRESS phys;

    Dev->DescPageVirt = (PUCHAR)MmAllocateNonCachedMemory(PAGE_SIZE);
    if (Dev->DescPageVirt == NULL) {
        return FALSE;
    }
    phys = MmGetPhysicalAddress(Dev->DescPageVirt);
    if (phys.HighPart != 0 || (phys.LowPart & 0xFu) != 0) {
        return FALSE;
    }
    Dev->DescPagePhys = phys.LowPart;
    Dev->StopDescVirt = Dev->DescPageVirt + ((MACSND_NUM_PERIODS + 4u) * DBDMA_DESC_SIZE);
    Dev->StopDescPhys = Dev->DescPagePhys + ((MACSND_NUM_PERIODS + 4u) * DBDMA_DESC_SIZE);

    for (i = 0; i < MACSND_NUM_PERIODS; i++) {
        Dev->PeriodVirt[i] = (PUCHAR)MmAllocateNonCachedMemory(PAGE_SIZE);
        if (Dev->PeriodVirt[i] == NULL) {
            return FALSE;
        }
        phys = MmGetPhysicalAddress(Dev->PeriodVirt[i]);
        if (phys.HighPart != 0) {
            return FALSE;
        }
        Dev->PeriodPhys[i] = phys.LowPart;
        MacSndZeroPeriod(Dev, i);
    }

    return TRUE;
}

NTSTATUS MacSndHwInit(PMACSND_DEVEXT Dev) {
    PHYSICAL_ADDRESS addr;
    ULONG stat, txIrq, ctrlIrq;

    Dev->BusLittleEndian = MacSndBusIsLittleEndian();

    if (!MacSndDetectMacIo(Dev)) {
        DbgPrint("[macsnd] no supported Apple MacIO controller found\n");
        return STATUS_NO_SUCH_DEVICE;
    }

    addr.QuadPart = Dev->MacIoPhys.QuadPart + MACIO_FCR_OFFSET;
    Dev->FcrBase = (PUCHAR)MmMapIoSpace(addr, PAGE_SIZE, MmNonCached);

    addr.QuadPart = Dev->MacIoPhys.QuadPart + MACIO_DBDMA_BASE_OFFSET;
    Dev->DbdmaBase = (PUCHAR)MmMapIoSpace(addr, PAGE_SIZE, MmNonCached);

    addr.QuadPart = Dev->MacIoPhys.QuadPart + MACIO_AWACS_OFFSET;
    Dev->AwacsBase = (PUCHAR)MmMapIoSpace(addr, PAGE_SIZE, MmNonCached);

    if (Dev->FcrBase == NULL || Dev->DbdmaBase == NULL || Dev->AwacsBase == NULL) {
        DbgPrint("[macsnd] MmMapIoSpace failed\n");
        return STATUS_INSUFFICIENT_RESOURCES;
    }
    Dev->TxDmaBase = Dev->DbdmaBase + MACIO_DBDMA_TX_OFFSET;

    // Ensure KeyLargo DAVBus audio cell & 22.5792 MHz clock are enabled.
    if (Dev->IsKeyLargo) {
        ULONG fcr1 = MacSndRead32L(Dev, Dev->FcrBase + KEYLARGO_FCR1);
        ULONG need = KL1_AUDIO_SEL_22MCLK | KL1_AUDIO_CLK_ENABLE_BIT |
                     KL1_AUDIO_CLK_OUT_ENABLE | KL1_AUDIO_CELL_ENABLE;
        DbgPrint("[macsnd] KeyLargo FCR1=%08x\n", fcr1);
        if ((fcr1 & need) != need) {
            MacSndWrite32L(Dev, Dev->FcrBase + KEYLARGO_FCR1, fcr1 | need);
            MacSndSleepMs(2);
        }
    }

    // Verify DAVBus / AWACS / Screamer codec responds.
    if (!MacSndWaitCodecValid(Dev, 50u)) {
        stat = MacSndRead32L(Dev, Dev->AwacsBase + AWACS_REG_CODEC_STAT);
        DbgPrint("[macsnd] DAVBus/Screamer codec not present or not valid (stat=%08x)\n", stat);
        return STATUS_NO_SUCH_DEVICE;
    }

    stat = MacSndRead32L(Dev, Dev->AwacsBase + AWACS_REG_CODEC_STAT);
    Dev->HwModel = MacSndDetectHwModel();
    Dev->CodecRev = (stat & AWACS_STAT_REV_MASK) >> AWACS_STAT_REV_SHIFT;
    Dev->CodecMfg = (stat & AWACS_STAT_MFG_MASK) >> AWACS_STAT_MFG_SHIFT;
    Dev->IsScreamer = (BOOLEAN)(Dev->IsKeyLargo || Dev->CodecRev >= 3u);
    if (Dev->HwModel == MACSND_HW_IMAC1 || Dev->HwModel == MACSND_HW_IMAC2) {
        Dev->ImacJackSense = stat & AWACS_SENSE_IMAC_ALL;
        Dev->HeadphonePlugged = (BOOLEAN)(Dev->ImacJackSense != 0u);
    } else {
        Dev->HeadphonePlugged = (BOOLEAN)((stat & (Dev->IsKeyLargo ? AWACS_SENSE_LINEOUT : AWACS_SENSE_HEADPHONE)) != 0);
    }

    DbgPrint("[macsnd] codec stat=%08x rev=%u mfg=%u screamer=%u hwmodel=%u jack=%s\n",
        stat, Dev->CodecRev, Dev->CodecMfg, Dev->IsScreamer, Dev->HwModel,
        Dev->HeadphonePlugged ? "headphone/line-out" : "speaker");

    if (!MacSndAllocateDmaMemory(Dev)) {
        DbgPrint("[macsnd] DMA buffer allocation failed\n");
        return STATUS_INSUFFICIENT_RESOURCES;
    }

    // Default mixer volumes: ~67% (-7.5 dB) on iMac G3 to avoid overdriving the internal amp,
    // ~85% (-3 dB) on other PowerMacs; 100% wave, unmuted.
    if (Dev->HwModel == MACSND_HW_IMAC1 || Dev->HwModel == MACSND_HW_IMAC2) {
        Dev->MasterVolLeft = 43690u;
        Dev->MasterVolRight = 43690u;
    } else {
        Dev->MasterVolLeft = 56000u;
        Dev->MasterVolRight = 56000u;
    }
    Dev->MasterMute = FALSE;
    Dev->WaveVolLeft = 65535u;
    Dev->WaveVolRight = 65535u;
    Dev->WaveMute = FALSE;

    // Initialize AWACS control register (subframe 0 in/out, 44.1 kHz, IRQs off until connected).
    Dev->ControlReg = AWACS_CTRL_ISFSEL_0 | AWACS_CTRL_OSFSEL_0;
    MacSndWrite32L(Dev, Dev->AwacsBase + AWACS_REG_CONTROL, Dev->ControlReg | AWACS_CTRL_PORTCHG | AWACS_CTRL_CNTLERR);
    MacSndWrite32L(Dev, Dev->AwacsBase + AWACS_REG_BYTESWAP, 0u);

    // Program initial codec registers muted before recalibration.
    // Leaving CD mux off and input gain at 0 on slot-loading iMac G3 avoids output hiss/noise.
    if (Dev->HwModel == MACSND_HW_IMAC1) {
        MacSndWriteCodecReg(Dev, 0u, AWACS_R0_GAINLINE);
        MacSndWriteCodecReg(Dev, 1u, AWACS_R1_MUTE_SPEAKER | AWACS_R1_MUTE_HEADPHONE | AWACS_R1_PAROUT1);
    } else if (Dev->HwModel == MACSND_HW_IMAC2) {
        MacSndWriteCodecReg(Dev, 0u, AWACS_R0_GAINLINE);
        MacSndWriteCodecReg(Dev, 1u, AWACS_R1_MUTE_SPEAKER | AWACS_R1_MUTE_HEADPHONE | AWACS_R1_PAROUT0);
    } else {
        // PAROUT0|PAROUT1 enables the internal speaker amp on PowerMac3,1 (G4 AGP).
        MacSndWriteCodecReg(Dev, 0u, AWACS_R0_MUX_CD | AWACS_R0_GAINLINE | 0xFFu);
        MacSndWriteCodecReg(
            Dev,
            1u,
            AWACS_R1_MUTE_SPEAKER | AWACS_R1_MUTE_HEADPHONE | AWACS_R1_PAROUT0 | AWACS_R1_PAROUT1
            );
    }
    MacSndWriteCodecReg(Dev, 2u, AWACS_VOL_ENCODE(15u, 15u));
    MacSndWriteCodecReg(Dev, 4u, AWACS_VOL_ENCODE(15u, 15u));

    if (Dev->IsScreamer) {
        // Reg 5 is Play-through Volume on iMac G3 (mute it); on G4 AGP it is Master Volume (0 dB).
        // Reg 6 = power mode 0 (active full power).
        // Reg 7 = 0 (normal mode).
        if (Dev->HwModel == MACSND_HW_IMAC1 || Dev->HwModel == MACSND_HW_IMAC2) {
            MacSndWriteCodecReg(Dev, 5u, AWACS_VOL_ENCODE(15u, 15u));
        } else {
            MacSndWriteCodecReg(Dev, 5u, 0x0000u);
        }
        MacSndWriteCodecReg(Dev, 6u, 0x0000u);
        MacSndWriteCodecReg(Dev, 7u, 0x0000u);

        // Crystal CS4210/Screamer recalibration sequence.
        MacSndWriteCodecRaw(Dev, 1u, Dev->CodecReg[1]);
        if (Dev->CodecMfg == 1u) {
            MacSndSleepMs(750u);
        } else {
            MacSndSleepMs(10u);
        }
        MacSndWriteCodecRaw(
            Dev,
            1u,
            Dev->CodecReg[1] | AWACS_R1_RECALIBRATE | AWACS_R1_MUTE_SPEAKER | AWACS_R1_MUTE_HEADPHONE
            );
        MacSndSleepMs(2u);
        MacSndWriteCodecRaw(Dev, 1u, Dev->CodecReg[1]);
        MacSndWriteCodecRaw(Dev, 6u, Dev->CodecReg[6]);
        MacSndWriteCodecRaw(Dev, 0u, Dev->CodecReg[0]);
    }

    // Flush DBDMA TX channel with a single STOP command to prevent initial FIFO hiss.
    MacSndDmaFlushFifoWithStop(Dev);

    // Default stream format 44.1 kHz stereo 16-bit.
    Dev->SrcRate = 44100u;
    Dev->SrcChannels = 2u;
    Dev->SrcBits = 16u;
    Dev->SrcBlockAlign = 4u;
    Dev->PeriodBytes = MACSND_MAX_PERIOD_BYTES;
    MacSndHwSetRate(Dev, 0u);
    MacSndDmaSetupDescriptors(Dev);

    // Connect interrupts.
    txIrq = Dev->IsKeyLargo ? KL_IRQ_DAVBUS_TX_DMA : HEATHROW_IRQ_DAVBUS_TX_DMA;
    ctrlIrq = Dev->IsKeyLargo ? KL_IRQ_DAVBUS_CTRL : HEATHROW_IRQ_DAVBUS_CTRL;

    MacSndConnectIrq(Dev, txIrq, Latched, FALSE, MacSndTxIsr, &Dev->TxInterrupt);
    if (MacSndConnectIrq(Dev, ctrlIrq, LevelSensitive, TRUE, MacSndCtrlIsr, &Dev->CtrlInterrupt)) {
        Dev->ControlReg |= (AWACS_CTRL_IEPC | AWACS_CTRL_IEE);
        MacSndWrite32L(Dev, Dev->AwacsBase + AWACS_REG_CONTROL, Dev->ControlReg);
    }

    // Apply initial volume and unmute active output (headphone/line-out vs internal speaker).
    MacSndHwUpdateAutomute(Dev);

    return STATUS_SUCCESS;
}

VOID MacSndHwCleanup(PMACSND_DEVEXT Dev) {
    ULONG i;

    if (Dev->PollTimerActive) {
        KeCancelTimer(&Dev->PollTimer);
        Dev->PollTimerActive = FALSE;
    }

    if (Dev->TxDmaBase != NULL) {
        MacSndDmaStop(Dev);
    }

    if (Dev->AwacsBase != NULL) {
        // Mute outputs and disable DAVBus interrupts.
        ULONG r1 = Dev->CodecReg[1] | AWACS_R1_MUTE_SPEAKER | AWACS_R1_MUTE_HEADPHONE;
        if (Dev->HwModel == MACSND_HW_IMAC1) {
            r1 |= AWACS_R1_PAROUT1;
        } else if (Dev->HwModel == MACSND_HW_IMAC2) {
            r1 &= ~AWACS_R1_PAROUT1;
        }
        Dev->ControlReg &= ~(AWACS_CTRL_IEPC | AWACS_CTRL_IEE);
        MacSndWrite32L(Dev, Dev->AwacsBase + AWACS_REG_CONTROL, Dev->ControlReg);
        MacSndWriteCodecReg(Dev, 1u, r1);
    }

    if (Dev->TxInterrupt != NULL) {
        IoDisconnectInterrupt(Dev->TxInterrupt);
        Dev->TxInterrupt = NULL;
    }
    if (Dev->CtrlInterrupt != NULL) {
        IoDisconnectInterrupt(Dev->CtrlInterrupt);
        Dev->CtrlInterrupt = NULL;
    }

    for (i = 0; i < MACSND_NUM_PERIODS; i++) {
        if (Dev->PeriodVirt[i] != NULL) {
            MmFreeNonCachedMemory(Dev->PeriodVirt[i], PAGE_SIZE);
            Dev->PeriodVirt[i] = NULL;
        }
    }
    if (Dev->DescPageVirt != NULL) {
        MmFreeNonCachedMemory(Dev->DescPageVirt, PAGE_SIZE);
        Dev->DescPageVirt = NULL;
    }

    if (Dev->AwacsBase != NULL) {
        MmUnmapIoSpace(Dev->AwacsBase, PAGE_SIZE);
        Dev->AwacsBase = NULL;
    }
    if (Dev->DbdmaBase != NULL) {
        MmUnmapIoSpace(Dev->DbdmaBase, PAGE_SIZE);
        Dev->DbdmaBase = NULL;
        Dev->TxDmaBase = NULL;
    }
    if (Dev->FcrBase != NULL) {
        MmUnmapIoSpace(Dev->FcrBase, PAGE_SIZE);
        Dev->FcrBase = NULL;
    }
}
