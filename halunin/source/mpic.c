// KeyLargo / Pangea / Intrepid OpenPIC (MPIC) interrupt controller and IRQL management.
// Unlike the original closed-source halunin.dll, this driver never spins on the MPIC
// Vector/Priority Activity bit (0x40000000), preventing real-hardware hangs when a
// device asserts its interrupt line while connecting or disconnecting an ISR.
#include "halp.h"

// OpenPIC register offsets from MPIC base (MacIO + 0x40000).
#define MPIC_GREG_FEATURE_0         0x01000u
#define MPIC_GREG_GLOBAL_CONF_0     0x01020u
#define MPIC_GREG_VENDOR_ID         0x01080u
#define MPIC_GREG_IPI_VP0           0x010A0u
#define MPIC_GREG_IPI_VP1           0x010B0u
#define MPIC_GREG_IPI_VP2           0x010C0u
#define MPIC_GREG_IPI_VP3           0x010D0u
#define MPIC_GREG_SPURIOUS          0x010E0u

#define MPIC_IRQ_BASE               0x10000u
#define MPIC_IRQ_STRIDE             0x00020u
#define MPIC_IRQ_VP_OFF             0x00000u
#define MPIC_IRQ_DEST_OFF           0x00010u

#define MPIC_CPU_BASE               0x20000u
#define MPIC_CPU_STRIDE             0x01000u
#define MPIC_CPU_CTP_OFF            0x00080u
#define MPIC_CPU_IACK_OFF           0x000A0u
#define MPIC_CPU_EOI_OFF            0x000B0u

#define MPIC_GCONF_8259_DISABLE     0x20000000u
#define MPIC_GCONF_RESET            0x80000000u

#define MPIC_VP_MASK                0x80000000u
#define MPIC_VP_ACTIVITY            0x40000000u
#define MPIC_VP_POLARITY_POS        0x00800000u
#define MPIC_VP_SENSE_LEVEL         0x00400000u
#define MPIC_VP_PRIORITY_SHIFT      16u
#define MPIC_VP_PRIORITY_MASK       0x000F0000u
#define MPIC_VP_VECTOR_MASK         0x000000FFu

KSPIN_LOCK HalpSystemInterruptLock;
IDTUsage   HalpIDTUsage[MAXIMUM_IDTVECTOR];
BOOLEAN    HalpInEmulator = FALSE;

static PUCHAR     s_MpicBase = NULL;
static BOOLEAN    s_MpicPhase1Mapped = FALSE;

// NT IRQL assigned to each KeyLargo MPIC IRQ (0..63).
// IRQLs 3..26 are device IRQLs; 27=PROFILE, 28=CLOCK2, 29=IPI, 30=POWER, 31=HIGH.
static ULONG s_IrqToIrql[MPIC_MAX_IRQS] = {
    // 0..7: DBDMA channels (0=misc, 1=audio tx, 2=audio rx, 3..7=scc/i2s/misc)
    3,  3,  3,  4,  4,  5,  5,  6,
    // 8..15: DBDMA channels (10..12=ATA DMA, 13..14=QEMU IDE)
    6,  7,  7,  8,  9, 10,  3,  3,
    // 16..23: MacIO devices (19=UATA, 20=ATA0, 21=ATA1, 22..23=SCC)
    11, 3,  3,  8,  9, 10,  5,  6,
    // 24..31: MacIO devices (24=DAVBus, 25=VIA-PMU, 26=I2C, 27..29=USB OHCI, 30=I2S)
    7, 12, 13, 15, 16, 15,  7,  4,
    // 32..39: GPIOs / PCI slots
    14, 3,  3,  3,  3,  3, 17, 17,
    // 40..47: Uni-North Bus 2 (40=FireWire, 41=GMAC), GPIOs (47=PMU extint)
    18, 19, 13, 17, 21, 20, 12, 12,
    // 48..55: AGP (48), external PCI slots
    20, 3,  6, 19, 21, 22, 23, 25,
    // 56..63: external PCI / GPIOs
    3, 24, 25,  3,  3,  3,  3, 26
};

// Monotonic NT IRQL (0..31) -> OpenPIC priority (0..15).
// OpenPIC delivers an IRQ only when (IRQ_priority > CPU_CTP).
// At PASSIVE/APC/DISPATCH (0..2), CTP=0 so all device IRQs (priority 1..13) are delivered.
// At HIGH_LEVEL/POWER_LEVEL (30..31), CTP=15 masks all OpenPIC IRQs (and MSR[EE]=0).
static const ULONG s_IrqlToMpicPriority[32] = {
    0,  0,  0,  1,  1,  2,  2,  3,  //  0..7
    4,  4,  5,  5,  6,  6,  7,  7,  //  8..15
    8,  8,  9,  9, 10, 10, 11, 11,  // 16..23
    12, 12, 13, 14, 14, 15, 15, 15  // 24..31
};

static inline PUCHAR MpicCpuBase(VOID) {
    return s_MpicBase + HALPCR->CpuRegsOffset;
}

static inline ULONG MpicRead(ULONG Offset) {
    return MmioRead32L(s_MpicBase + Offset);
}

static inline VOID MpicWrite(ULONG Offset, ULONG Val) {
    MmioWrite32L(s_MpicBase + Offset, Val);
}

#ifdef HAL_DIAG
#include "diag.inc"
#endif

VOID HalpMpicIrqlSet(KIRQL Irql) {
    ULONG pri;
    if (s_MpicBase == NULL) {
        return;
    }
    pri = s_IrqlToMpicPriority[Irql & 31u];
    MmioWrite32L(MpicCpuBase() + MPIC_CPU_CTP_OFF, pri);
    HALPCR->CurrentPriority = pri;
}

BOOLEAN HalpMapMpicSpace(VOID) {
    ULONG gcr, i;
    PUCHAR cpuBase;

    if (HalpMacIoBase == NULL) {
        return FALSE;
    }
    s_MpicBase = (PUCHAR)HalpMacIoBase + MACIO_MPIC_OFFSET;

    // Reset OpenPIC so any stale edge-latched IRQs from Open Firmware/OpenBIOS are cleared.
#ifdef HAL_DIAG
    gcrBefore = MpicRead(MPIC_GREG_GLOBAL_CONF_0);
#endif
    MpicWrite(MPIC_GREG_GLOBAL_CONF_0, MPIC_GCONF_RESET);
    for (i = 0; i < 100000u; i++) {
        if ((MpicRead(MPIC_GREG_GLOBAL_CONF_0) & MPIC_GCONF_RESET) == 0u) {
            break;
        }
    }
#ifdef HAL_DIAG
    resetLoops = i;
    gcrAfter = MpicRead(MPIC_GREG_GLOBAL_CONF_0);
#endif

    // Configure IPI vectors and spurious vector = 255.
    MpicWrite(MPIC_GREG_IPI_VP0, MPIC_VP_MASK | (MPIC_IPI_VECTOR_BASE + 0u));
    MpicWrite(MPIC_GREG_IPI_VP1, MPIC_VP_MASK | (MPIC_IPI_VECTOR_BASE + 1u));
    MpicWrite(MPIC_GREG_IPI_VP2, MPIC_VP_MASK | (MPIC_IPI_VECTOR_BASE + 2u));
    MpicWrite(MPIC_GREG_IPI_VP3, MPIC_VP_MASK | (MPIC_IPI_VECTOR_BASE + 3u));
    MpicWrite(MPIC_GREG_SPURIOUS, MPIC_SPURIOUS_VECTOR);

    // Initialize CPU0 OpenPIC registers. MSR[EE] is 0 here, so we can safely
    // drain any stale edge-latched pending interrupts left over from Open Firmware
    // / OpenBIOS before masking all 64 IRQ sources.
    HALPCR->CpuRegsOffset = MPIC_CPU_BASE + (HALPCR->PhysicalProcessor * MPIC_CPU_STRIDE);
    cpuBase = MpicCpuBase();
    MmioWrite32L(cpuBase + MPIC_CPU_CTP_OFF, 0u);
    __asm__ __volatile__("sync" ::: "memory");

    for (i = 0; i < MPIC_MAX_IRQS; i++) {
        ULONG base = MPIC_IRQ_BASE + (i * MPIC_IRQ_STRIDE);
        ULONG ack;
        // Briefly unmask as edge-triggered so IACK clears any stale pending latch.
        MpicWrite(base + MPIC_IRQ_DEST_OFF, 1u << HALPCR->PhysicalProcessor);
        MpicWrite(base + MPIC_IRQ_VP_OFF, (1u << MPIC_VP_PRIORITY_SHIFT) | i);
        ack = MmioRead32L(cpuBase + MPIC_CPU_IACK_OFF) & 0xFFu;
        if (ack != MPIC_SPURIOUS_VECTOR) {
#ifdef HAL_DIAG
            drainHits++;
            drainLast = ack;
#endif
            MmioWrite32L(cpuBase + MPIC_CPU_EOI_OFF, 0u);
        }
        // Now leave masked, level-sensitive, unrouted.
        MpicWrite(base + MPIC_IRQ_VP_OFF, MPIC_VP_MASK | MPIC_VP_SENSE_LEVEL | i);
        MpicWrite(base + MPIC_IRQ_DEST_OFF, 0u);
    }

    // Leave 8259 passthrough, or the CPU pin never sees the MPIC (IACK still
    // answers, which makes it look like the CPU is the broken bit). On the
    // Sawtooth this write gets dropped if it lands right after the reset poll,
    // so like Apple and Linux it goes after the whole source table.
    gcr = MpicRead(MPIC_GREG_GLOBAL_CONF_0);
    MpicWrite(MPIC_GREG_GLOBAL_CONF_0, (gcr & ~0x60000000u) | MPIC_GCONF_8259_DISABLE);
    __asm__ __volatile__("sync" ::: "memory");
#ifdef HAL_DIAG
    gcrSet = MpicRead(MPIC_GREG_GLOBAL_CONF_0);
#endif

    MmioWrite32L(cpuBase + MPIC_CPU_CTP_OFF, 15u);
    HALPCR->CurrentPriority = 15u;
    HALPCR->Reserved = 0u;
    __asm__ __volatile__("sync" ::: "memory");

    for (i = 0; i < MPIC_MAX_IRQS; i++) {
        if ((MmioRead32L(cpuBase + MPIC_CPU_IACK_OFF) & 0xFFu) == MPIC_SPURIOUS_VECTOR) {
            break;
        }
        MmioWrite32L(cpuBase + MPIC_CPU_EOI_OFF, 0u);
    }

    return TRUE;
}

BOOLEAN HalpMapMpicSpace1(VOID) {
    PHYSICAL_ADDRESS phys;
    PUCHAR newBase;

    if (s_MpicPhase1Mapped) {
        return TRUE;
    }

    phys.QuadPart = (ULONGLONG)(HalpMacIoPhys + MACIO_MPIC_OFFSET);
    newBase = (PUCHAR)MmMapIoSpace(phys, MACIO_MPIC_SIZE, MmNonCached);
    if (newBase == NULL) {
        return FALSE;
    }

    // Atomically swap pointer before Phase 0 MacIO BAT unmapping.
    s_MpicBase = newBase;
    s_MpicPhase1Mapped = TRUE;
#ifdef HAL_DIAG
    RouteStart();
#endif
    return TRUE;
}

BOOLEAN HalpInitialiseInterrupts(VOID) {
    _disable();

    HalpInEmulator = (BOOLEAN)(RUNTIME_BLOCK[RUNTIME_IN_EMULATOR] != NULL);
    if (HalpInEmulator) {
        // QEMU mac99 maps IDE on MPIC IRQs 13/14 instead of KeyLargo 20/21.
        s_IrqToIrql[13] = s_IrqToIrql[20];
        s_IrqToIrql[14] = s_IrqToIrql[21];
    }

    if (!HalpMapMpicSpace()) {
        return FALSE;
    }

    PCR->ReservedVectors |= (1u << EXTERNAL_INTERRUPT_VECTOR);
    return TRUE;
}

VOID HalpRegisterVector(
    IN UCHAR ReportFlags,
    IN ULONG BusInterruptVector,
    IN ULONG SystemInterruptVector,
    IN KIRQL SystemIrql
    )
{
    if (SystemInterruptVector < MAXIMUM_IDTVECTOR) {
        HalpIDTUsage[SystemInterruptVector].Flags = ReportFlags;
        HalpIDTUsage[SystemInterruptVector].Irql = SystemIrql;
        HalpIDTUsage[SystemInterruptVector].BusReleativeVector = (UCHAR)BusInterruptVector;
    }
}

BOOLEAN HalpEnableInterruptHandler(
    IN PKINTERRUPT Interrupt,
    IN PKSERVICE_ROUTINE ServiceRoutine,
    IN PVOID ServiceContext,
    IN PKSPIN_LOCK SpinLock,
    IN ULONG Vector,
    IN KIRQL Irql,
    IN KIRQL SynchronizeIrql,
    IN KINTERRUPT_MODE InterruptMode,
    IN BOOLEAN ShareVector,
    IN CCHAR ProcessorNumber,
    IN BOOLEAN FloatingSave,
    IN UCHAR ReportFlags,
    IN KIRQL BusVector
    )
{
    KeInitializeInterrupt(
        Interrupt,
        ServiceRoutine,
        ServiceContext,
        SpinLock,
        Vector,
        Irql,
        SynchronizeIrql,
        InterruptMode,
        ShareVector,
        ProcessorNumber,
        FloatingSave
        );
    if (!KeConnectInterrupt(Interrupt)) {
        return FALSE;
    }
    HalpRegisterVector(ReportFlags, BusVector, Vector, Irql);
    return TRUE;
}

BOOLEAN HalpEnableDeviceInterruptHandler(
    IN PKINTERRUPT Interrupt,
    IN PKSERVICE_ROUTINE ServiceRoutine,
    IN PVOID ServiceContext,
    IN PKSPIN_LOCK SpinLock,
    IN ULONG MpicIrq
    )
{
    ULONG ntVec = DEVICE_VECTORS + MpicIrq;
    KIRQL irql = (KIRQL)s_IrqToIrql[MpicIrq & 63u];
    KINTERRUPT_MODE mode = (MpicIrq >= 1u && MpicIrq <= 15u) ? Latched : LevelSensitive;

    return HalpEnableInterruptHandler(
        Interrupt,
        ServiceRoutine,
        ServiceContext,
        SpinLock,
        ntVec,
        irql,
        irql,
        mode,
        TRUE,
        0,
        FALSE,
        InternalUsage,
        (KIRQL)MpicIrq
        );
}

VOID HalpDisableDeviceInterruptHandler(IN ULONG MpicIrq) {
    ULONG ntVec = DEVICE_VECTORS + MpicIrq;
    KIRQL irql = (KIRQL)s_IrqToIrql[MpicIrq & 63u];
    HalDisableSystemInterrupt(ntVec, irql);
}

KIRQL HalpRaiseDeviceIrql(IN ULONG MpicIrq) {
    KIRQL oldIrql;
    KIRQL target = (KIRQL)s_IrqToIrql[MpicIrq & 63u];
    if (PCR->CurrentIrql >= target) {
        return PCR->CurrentIrql;
    }
    KeRaiseIrql(target, &oldIrql);
    return oldIrql;
}

BOOLEAN HalpCreateSioStructures(VOID) {
    _disable();

    PCR->InterruptRoutine[MACHINE_CHECK_VECTOR] =
        (PKINTERRUPT_ROUTINE)HalpHandleMachineCheck;
    HalpRegisterVector(InternalUsage, MACHINE_CHECK_VECTOR, MACHINE_CHECK_VECTOR, MACHINE_CHECK_LEVEL);

    PCR->InterruptRoutine[EXTERNAL_INTERRUPT_VECTOR] =
        (PKINTERRUPT_ROUTINE)HalpHandleExternalInterrupt;
    HalpRegisterVector(InternalUsage, EXTERNAL_INTERRUPT_VECTOR, EXTERNAL_INTERRUPT_VECTOR, HIGH_LEVEL);

    PCR->InterruptRoutine[DECREMENT_VECTOR] =
        (PKINTERRUPT_ROUTINE)HalpHandleDecrementerInterrupt;

    HalpUpdateDecrementer(1000u);
    return TRUE;
}

ULONG HalpGetSystemInterruptVector(
    IN ULONG BusInterruptLevel,
    IN ULONG BusInterruptVector,
    OUT PKIRQL Irql,
    OUT PKAFFINITY Affinity
    )
{
    ULONG irq = BusInterruptLevel;
    UNREFERENCED_PARAMETER(BusInterruptVector);

    if (irq >= MPIC_MAX_IRQS) {
        *Affinity = 0;
        return DEVICE_VECTORS;
    }

    *Affinity = 1;
    *Irql = (KIRQL)s_IrqToIrql[irq];
    return DEVICE_VECTORS + irq;
}

NTHALAPI BOOLEAN HalEnableSystemInterrupt(
    IN ULONG Vector,
    IN KIRQL Irql,
    IN KINTERRUPT_MODE InterruptMode
    )
{
    ULONG irq, base, pri, vp;
    KIRQL oldIrql;

    UNREFERENCED_PARAMETER(Irql);

    if (Vector < DEVICE_VECTORS) {
        return FALSE;
    }
    irq = Vector - DEVICE_VECTORS;
    if (irq >= MPIC_MAX_IRQS || s_MpicBase == NULL) {
        return FALSE;
    }

    KeRaiseIrql(HIGH_LEVEL, &oldIrql);

    // KeyLargo DBDMA channels (IRQs 1..15) are edge-triggered, except QEMU mac99 IDE on 13/14.
    if (irq >= 1u && irq <= 15u && !(HalpInEmulator && (irq == 13u || irq == 14u))) {
        InterruptMode = Latched;
    }

    pri = s_IrqlToMpicPriority[s_IrqToIrql[irq] & 31u];
    if (pri == 0u) {
        pri = 1u;
    }

    base = MPIC_IRQ_BASE + (irq * MPIC_IRQ_STRIDE);

    // Program Vector/Priority (unmasked; level=active-low, edge/DBDMA=rising) & route to CPU0.
    // Do NOT spin on MPIC_VP_ACTIVITY (bit 30); that hangs real KeyLargo hardware.
    vp = (pri << MPIC_VP_PRIORITY_SHIFT) | irq;
    if (InterruptMode == LevelSensitive) {
        vp |= MPIC_VP_SENSE_LEVEL;
    } else {
        vp |= MPIC_VP_POLARITY_POS;
    }

    MpicWrite(base + MPIC_IRQ_DEST_OFF, 1u << HALPCR->PhysicalProcessor);
    MpicWrite(base + MPIC_IRQ_VP_OFF, vp);
    (VOID)MpicRead(base + MPIC_IRQ_VP_OFF);
#ifdef HAL_DIAG
    RouteEnabled(irq, base);
#endif

    KeLowerIrql(oldIrql);
    return TRUE;
}

NTHALAPI VOID HalDisableSystemInterrupt(
    IN ULONG Vector,
    IN KIRQL Irql
    )
{
    ULONG irq, base, vp;
    KIRQL oldIrql;

    UNREFERENCED_PARAMETER(Irql);

    if (Vector < DEVICE_VECTORS) {
        return;
    }
    irq = Vector - DEVICE_VECTORS;
    if (irq >= MPIC_MAX_IRQS || s_MpicBase == NULL) {
        return;
    }

#ifdef HAL_DIAG
    RouteDisabled(irq);
#endif
    KeRaiseIrql(HIGH_LEVEL, &oldIrql);

    base = MPIC_IRQ_BASE + (irq * MPIC_IRQ_STRIDE);
    vp = MpicRead(base + MPIC_IRQ_VP_OFF);
    vp = (vp & ~MPIC_VP_PRIORITY_MASK) | MPIC_VP_MASK;
    MpicWrite(base + MPIC_IRQ_VP_OFF, vp);
    MpicWrite(base + MPIC_IRQ_DEST_OFF, 0u);
    (VOID)MpicRead(base + MPIC_IRQ_VP_OFF);

    KeLowerIrql(oldIrql);
}

BOOLEAN HalpHandleExternalInterrupt(
    IN PKINTERRUPT Interrupt,
    IN PVOID ServiceContext,
    IN PVOID TrapFrame
    )
{
    PUCHAR cpuBase;
    ULONG vec;
    KIRQL oldIrql, newIrql;
    PSECONDARY_DISPATCH handler;
    BOOLEAN ret = FALSE;

    UNREFERENCED_PARAMETER(Interrupt);
    UNREFERENCED_PARAMETER(ServiceContext);

    if (s_MpicBase == NULL) {
        return FALSE;
    }

    cpuBase = MpicCpuBase();
    vec = MmioRead32L(cpuBase + MPIC_CPU_IACK_OFF) & 0xFFu;
#ifdef HAL_DIAG
    RouteExternal(vec);
#endif
    if (vec == MPIC_SPURIOUS_VECTOR || vec >= MPIC_MAX_IRQS) {
        return FALSE;
    }

    oldIrql = PCR->CurrentIrql;
    newIrql = (KIRQL)s_IrqToIrql[vec];
    PCR->CurrentIrql = newIrql;
    HalpMpicIrqlSet(newIrql);

    // Allow higher-priority interrupts (such as CLOCK2_LEVEL) while ISR runs.
    if (newIrql < CLOCK2_LEVEL) {
        _enable();
    }

    handler = (PSECONDARY_DISPATCH)PCR->InterruptRoutine[DEVICE_VECTORS + vec];
    if ((ULONG)handler != (ULONG)PCR->InterruptRoutine[255]) {
#ifdef HAL_DIAG
        RouteCalled(vec);
#endif
        PKINTERRUPT kint = CONTAINING_RECORD(handler, KINTERRUPT, DispatchCode[0]);
        if (kint->Size == sizeof(KINTERRUPT)) {
            ret = handler(kint, kint->ServiceContext, TrapFrame);
        } else {
            PKINTERRUPT_OLD kintOld = CONTAINING_RECORD(handler, KINTERRUPT_OLD, DispatchCode[0]);
            if (kintOld->Size != sizeof(KINTERRUPT_OLD)) {
                HalDisplayString((PUCHAR)"HAL: unknown KINTERRUPT size\n");
                KeBugCheck(MISMATCHED_HAL);
            }
            ret = handler((PKINTERRUPT)kintOld, kintOld->ServiceContext, TrapFrame);
        }
    }

    _disable();

#ifdef HAL_DIAG
    RouteHandled(vec, ret);
#endif
    // Signal End-Of-Interrupt to OpenPIC and restore IRQL/CTP.
    MmioWrite32L(cpuBase + MPIC_CPU_EOI_OFF, 0u);
    PCR->CurrentIrql = oldIrql;
    HalpMpicIrqlSet(oldIrql);

    return ret;
}

NTHALAPI VOID KeRaiseIrql(IN KIRQL NewIrql, OUT PKIRQL OldIrql) {
    KIRQL cur;

    if (s_MpicBase == NULL) {
        *OldIrql = PCR->CurrentIrql;
        PCR->CurrentIrql = NewIrql;
        return;
    }

    cur = PCR->CurrentIrql;
    if (NewIrql == cur) {
        *OldIrql = cur;
        return;
    }
    if (NewIrql < cur) {
        KeBugCheckEx(
            IRQL_NOT_GREATER_OR_EQUAL,
            NewIrql,
            cur,
            0,
            (ULONG)__builtin_return_address(0)
            );
    }

    if (NewIrql <= DISPATCH_LEVEL && cur <= DISPATCH_LEVEL && HALPCR->CurrentPriority == 0u) {
        *OldIrql = cur;
        PCR->CurrentIrql = NewIrql;
        return;
    }

    _disable();
    HalpMpicIrqlSet(NewIrql);
    *OldIrql = cur;
    PCR->CurrentIrql = NewIrql;

    // At or above CLOCK2_LEVEL, keep MSR[EE] cleared so the Decrementer cannot fire.
    if (NewIrql < CLOCK2_LEVEL) {
        _enable();
    }
}

NTHALAPI VOID KeLowerIrql(IN KIRQL NewIrql) {
    KIRQL cur;

    if (s_MpicBase == NULL) {
        PCR->CurrentIrql = NewIrql;
        return;
    }

    cur = PCR->CurrentIrql;
    if (NewIrql != cur) {
        if (NewIrql > cur) {
            KeBugCheckEx(
                IRQL_NOT_LESS_OR_EQUAL,
                NewIrql,
                cur,
                0,
                (ULONG)__builtin_return_address(0)
                );
        }

        if (cur <= DISPATCH_LEVEL && HALPCR->CurrentPriority == 0u) {
            PCR->CurrentIrql = NewIrql;
        } else {
            _disable();
            HalpMpicIrqlSet(NewIrql);
            PCR->CurrentIrql = NewIrql;

            // At or above CLOCK2_LEVEL, keep MSR[EE] cleared so the Decrementer cannot fire.
            if (NewIrql >= CLOCK2_LEVEL) {
                return;
            }
            _enable();
        }
    }

    if (NewIrql < DISPATCH_LEVEL && PCR->SoftwareInterrupt != 0) {
        KiDispatchSoftwareInterrupt();
    }
}
