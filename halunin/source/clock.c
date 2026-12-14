// OS system clock via PowerPC Decrementer interrupt.
#include "halp.h"

ULONG HalpPerformanceFrequency = 0;
ULONG HalpClockCount = 0;
ULONG HalpFullTickClockCount = 0;
ULONG HalpCurrentTimeIncrement = MAXIMUM_INCREMENT;
ULONG HalpNewTimeIncrement = MAXIMUM_INCREMENT;

static inline ULONG HalpReadDec(void) {
    ULONG v;
    __asm__ __volatile__("mfdec %0" : "=r"(v));
    return v;
}

static inline VOID HalpWriteDec(ULONG Val) {
    __asm__ __volatile__("mtdec %0" : : "r"(Val));
}

ULONG HalpUpdateDecrementer(ULONG Value) {
    ULONG dec = HalpReadDec();
    ULONG newDec = dec + Value;
    if (newDec < Value || dec > Value) {
        newDec = Value;
    }
    HalpWriteDec(newDec);
    return ~dec;
}

BOOLEAN HalpHandleDecrementerInterrupt(
    IN PKINTERRUPT Interrupt,
    IN PVOID ServiceContext,
    IN PVOID TrapFrame
    )
{
    static BOOLEAN s_InKdBreakCheck = FALSE;
    KIRQL oldIrql = PCR->CurrentIrql;

    UNREFERENCED_PARAMETER(Interrupt);
    UNREFERENCED_PARAMETER(ServiceContext);

#ifdef HAL_DIAG
    RouteTick(oldIrql);
#endif
    PCR->CurrentIrql = CLOCK2_LEVEL;
    HalpMpicIrqlSet(CLOCK2_LEVEL);

    HalpUpdateDecrementer(HalpClockCount);

    KeUpdateSystemTime(TrapFrame, HalpCurrentTimeIncrement);
    HalpCurrentTimeIncrement = HalpNewTimeIncrement;

    if (!s_InKdBreakCheck) {
        s_InKdBreakCheck = TRUE;
        if (KdDebuggerEnabled && KdPollBreakIn()) {
            _enable();
            DbgBreakPoint();
            _disable();
        }
        s_InKdBreakCheck = FALSE;
    }

    PCR->CurrentIrql = oldIrql;
    HalpMpicIrqlSet(oldIrql);
    return TRUE;
}

NTHALAPI ULONG HalSetTimeIncrement(IN ULONG DesiredIncrement) {
    KIRQL oldIrql;
    ULONG ms, nextCount, newInc, curDec;

    KeRaiseIrql(HIGH_LEVEL, &oldIrql);

    ms = DesiredIncrement / MINIMUM_INCREMENT;
    if (ms == 0u) {
        ms = 1u;
    }
    nextCount = (HalpPerformanceFrequency * ms) / 1000u;
    newInc = ms * MINIMUM_INCREMENT;

    HalpClockCount = nextCount;
    HalpNewTimeIncrement = newInc;

    curDec = HalpReadDec();
    if ((curDec & 0x80000000u) != 0) {
        HalpWriteDec(nextCount);
    }

    KeLowerIrql(oldIrql);
    return newInc;
}

BOOLEAN HalpCalibrateStall(void) {
    PCR->StallScaleFactor = 1u;
    HalpPerformanceFrequency = (ULONG)RUNTIME_BLOCK[RUNTIME_DECREMENTER_FREQUENCY];
    if (HalpPerformanceFrequency == 0u) {
        HalpPerformanceFrequency = 25000000u;
    }
    HalpClockCount = (HalpPerformanceFrequency * (MAXIMUM_INCREMENT / 10000u)) / 1000u;
    HalpFullTickClockCount = HalpClockCount;
    return TRUE;
}
