// PowerPC CPU cache, barrier, idle, timebase, and stall routines for halunin.
#include "halp.h"

#define SPR_HID0        1008
#define SPR_TBL_W       284
#define SPR_TBU_W       285
#define SPR_IBAT3U      534
#define SPR_IBAT3L      535

#define HID0_ICFI       0x00000800u
#define HID0_DOZE       0x00800000u
#define MSR_POW         0x00040000u
#define MSR_EE          0x00008000u

#define CACHE_LINE_SIZE 32u

VOID HalpSetIbat3lBigEndianBus(void) {
    ULONG zero = 0u;
    ULONG one = 1u;
    // IBAT3U = 0 ensures IBAT3 never translates; IBAT3L bit 0 = 1 signals
    // big-endian host bridge (Uni-North) to drivers using inc/runtime.h.
    __asm__ __volatile__(
        "mtspr 534, %0\n\t"
        "mtspr 535, %1\n\t"
        "isync"
        : : "r"(zero), "r"(one) : "memory"
    );
}

NTHALAPI VOID KeFlushWriteBuffer(VOID) {
    __asm__ __volatile__("eieio ; sync" ::: "memory");
}

NTHALAPI VOID HalProcessorIdle(VOID) {
    ULONG hid0, msr;

    // Enable DOZE mode in HID0, then enter power-save with interrupts enabled.
    __asm__ __volatile__("mfspr %0, 1008" : "=r"(hid0));
    hid0 |= HID0_DOZE;
    __asm__ __volatile__("mtspr 1008, %0 ; isync" : : "r"(hid0) : "memory");

    __asm__ __volatile__("mfmsr %0" : "=r"(msr));
    msr |= (MSR_EE | MSR_POW);
    __asm__ __volatile__("sync ; mtmsr %0 ; isync" : : "r"(msr) : "memory");
}

ULONGLONG HalpReadTimeBase(void) {
    ULONG hi1, lo, hi2;
    do {
        __asm__ __volatile__(
            "mftbu %0\n\t"
            "mftb  %1\n\t"
            "mftbu %2"
            : "=r"(hi1), "=r"(lo), "=r"(hi2)
        );
    } while (hi1 != hi2);
    return ((ULONGLONG)hi1 << 32) | (ULONGLONG)lo;
}

VOID HalpZeroPerformanceCounter(void) {
    ULONG zero = 0u;
    __asm__ __volatile__(
        "mtspr 284, %0\n\t"
        "mtspr 285, %0\n\t"
        "isync"
        : : "r"(zero)
    );
}

NTHALAPI LARGE_INTEGER KeQueryPerformanceCounter(OUT PLARGE_INTEGER PerformanceFrequency OPTIONAL) {
    LARGE_INTEGER ret;
    if (PerformanceFrequency != NULL) {
        PerformanceFrequency->LowPart = HalpPerformanceFrequency;
        PerformanceFrequency->HighPart = 0;
    }
    ret.QuadPart = (LONGLONG)HalpReadTimeBase();
    return ret;
}

NTHALAPI VOID KeStallExecutionProcessor(IN ULONG MicroSeconds) {
    ULONGLONG start, ticks, target;
    ULONG freq;

    if (MicroSeconds == 0u) {
        return;
    }

    start = HalpReadTimeBase();
    freq = HalpPerformanceFrequency;
    if (freq == 0u) {
        freq = 25000000u; // Safe fallback before HalpCalibrateStall
    }

    // Compute (MicroSeconds * freq) / 1000000 without 64-bit division.
    {
        ULONGLONG prod = (ULONGLONG)MicroSeconds * (ULONGLONG)freq;
        if ((prod >> 32) == 0ULL) {
            ticks = (ULONGLONG)((ULONG)prod / 1000000u);
        } else {
            // Shift by 20 (~1/1048576) + 1/16 correction (~1% over, guaranteed >= requested).
            ULONGLONG q = prod >> 20;
            ticks = q + (q >> 4);
        }
    }

    target = start + ticks;
    while (HalpReadTimeBase() < target) {
        __asm__ __volatile__("" ::: "memory");
    }
}

NTHALAPI VOID HalSweepDcache(VOID) {
    // Sweep 64 KB of valid KSEG0 memory to evict all 32 KB L1 D-cache lines on 750/7400.
    ULONG addr = 0x80000000u;
    ULONG i;
    ULONG oldEe = _disable();

    __asm__ __volatile__("sync" ::: "memory");
    for (i = 0; i < (64u * 1024u) / CACHE_LINE_SIZE; i++) {
        volatile UCHAR dummy = *(volatile UCHAR *)(addr + i * CACHE_LINE_SIZE);
        (void)dummy;
    }
    if (oldEe) {
        _enable();
    }
    for (i = 0; i < (64u * 1024u) / CACHE_LINE_SIZE; i++) {
        ULONG p = addr + i * CACHE_LINE_SIZE;
        __asm__ __volatile__("dcbf 0, %0" : : "b"(p) : "memory");
    }
    __asm__ __volatile__("sync ; eieio" ::: "memory");
}

NTHALAPI VOID HalSweepDcacheRange(IN PVOID BaseAddress, IN ULONG Length) {
    ULONG start, end;
    if (Length == 0u) {
        return;
    }
    start = (ULONG)BaseAddress & ~(CACHE_LINE_SIZE - 1u);
    end = ((ULONG)BaseAddress + Length + (CACHE_LINE_SIZE - 1u)) & ~(CACHE_LINE_SIZE - 1u);
    __asm__ __volatile__("sync" ::: "memory");
    for (; start < end; start += CACHE_LINE_SIZE) {
        __asm__ __volatile__("dcbf 0, %0" : : "b"(start) : "memory");
    }
    __asm__ __volatile__("sync ; eieio" ::: "memory");
}

VOID HalpInvalidateDcacheRange(PVOID Start, ULONG Length) {
    ULONG start, end;
    if (Length == 0u) {
        return;
    }
    start = (ULONG)Start & ~(CACHE_LINE_SIZE - 1u);
    end = ((ULONG)Start + Length + (CACHE_LINE_SIZE - 1u)) & ~(CACHE_LINE_SIZE - 1u);
    __asm__ __volatile__("sync" ::: "memory");
    for (; start < end; start += CACHE_LINE_SIZE) {
        __asm__ __volatile__("dcbi 0, %0" : : "b"(start) : "memory");
    }
    __asm__ __volatile__("sync" ::: "memory");
}

NTHALAPI VOID HalSweepIcache(VOID) {
    ULONG hid0;
    __asm__ __volatile__("mfspr %0, 1008" : "=r"(hid0));
    __asm__ __volatile__(
        "isync\n\t"
        "mtspr 1008, %0\n\t"
        "isync\n\t"
        "mtspr 1008, %1\n\t"
        "isync"
        : : "r"(hid0 | HID0_ICFI), "r"(hid0 & ~HID0_ICFI) : "memory"
    );
}

NTHALAPI VOID HalSweepIcacheRange(IN PVOID BaseAddress, IN ULONG Length) {
    ULONG start, end;
    ULONG oldEe;

    if (Length == 0u) {
        return;
    }
    start = (ULONG)BaseAddress & ~(CACHE_LINE_SIZE - 1u);
    end = ((ULONG)BaseAddress + Length + (CACHE_LINE_SIZE - 1u)) & ~(CACHE_LINE_SIZE - 1u);

    oldEe = _disable();
    for (; start < end; start += CACHE_LINE_SIZE) {
        __asm__ __volatile__("icbi 0, %0 ; sync" : : "b"(start) : "memory");
    }
    __asm__ __volatile__("sync ; isync" ::: "memory");
    if (oldEe) {
        _enable();
    }
}

VOID HalpSweepPhysicalRange(ULONG Page, ULONG Offset, ULONG Length, BOOLEAN AlsoFlushDcache) {
    ULONG phys, count, omsr, nmsr, pc, ret;
    ULONG dflush = AlsoFlushDcache ? 1u : 0u;

    if (Length == 0u) {
        return;
    }

    phys = (Page << 12) | (Offset & 0xFFFu);
    count = ((Offset & (CACHE_LINE_SIZE - 1u)) + Length + (CACHE_LINE_SIZE - 1u)) >> 5;
    phys &= ~(CACHE_LINE_SIZE - 1u);
    if (count == 0u) {
        return;
    }

    __asm__ __volatile__(
        "mtctr %[cnt]\n\t"
        "mfmsr %[omsr]\n\t"
        "rlwinm %[nmsr], %[omsr], 0, 17, 15\n\t" // clear MSR[EE]
        "mtmsr %[nmsr]\n\t"
        "isync\n\t"
        "bl 1f\n"
    "1:\n\t"
        "mflr %[pc]\n\t"
        "addi %[ret], %[pc], 3f - 1b\n\t"        // virtual return address
        "rlwinm %[pc], %[pc], 0, 1, 31\n\t"      // KSEG0 VA -> physical address
        "addi %[pc], %[pc], 2f - 1b\n\t"         // physical loop entry
        "sync\n\t"
        "mtsrr0 %[pc]\n\t"
        "rlwinm %[nmsr], %[nmsr], 0, 28, 25\n\t" // clear MSR[IR] & MSR[DR]
        "mtsrr1 %[nmsr]\n\t"
        "rfi\n"
    "2:\n\t"
        "mtsrr0 %[ret]\n\t"
        "mtsrr1 %[omsr]\n\t"
        "cmplwi %[dflush], 0\n"
    "4:\n\t"
        "beq 5f\n\t"
        "dcbst 0, %[addr]\n"
    "5:\n\t"
        "icbi 0, %[addr]\n\t"
        "addi %[addr], %[addr], 32\n\t"
        "bdnz 4b\n\t"
        "sync\n\t"
        "isync\n\t"
        "rfi\n"
    "3:\n\t"
        : [addr] "+b"(phys), [omsr] "=&r"(omsr), [nmsr] "=&r"(nmsr),
          [pc] "=&b"(pc), [ret] "=&r"(ret)
        : [cnt] "r"(count), [dflush] "r"(dflush)
        : "lr", "ctr", "cr0", "memory"
    );
}
