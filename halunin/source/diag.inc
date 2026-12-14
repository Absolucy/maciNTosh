// HAL_DIAG: single-CPU interrupt counters for IDE sources 19/20, a report at
// drive letter time and the USB screen log (usblog.c). Observation only.
// HAL_DIAG_ACK adds ack.inc, which pokes the controller.
#include <stdio.h>

typedef struct {
    volatile ULONG enables, disables, ack, call, handled, vp, dst;
    volatile ULONG sample, intr, alt, ctp, dest, vp0, vp1, activeLo, activeHi;
} ROUTE;
static ROUTE route[2];
static volatile ULONG external, spurious, unexpected, lastVector, seenLo, seenHi;
static ULONG fcr2, feature, globalConfig, cpuId;
static ULONG gcrBefore, gcrAfter, gcrSet, drainHits, drainLast, resetLoops, vectorOk;
static PUCHAR volatile ataWindow;

#ifdef HAL_DIAG_ACK
#include "ack.inc"
#endif

static ROUTE *RouteFor(ULONG irq) {
    return (irq == 19u || irq == 20u) ? &route[irq - 19u] : NULL;
}

static VOID RouteEnabled(ULONG irq, ULONG base) {
    ROUTE *t = RouteFor(irq);
    if (t != NULL) {
        t->vp = MpicRead(base + MPIC_IRQ_VP_OFF);
        t->dst = MpicRead(base + MPIC_IRQ_DEST_OFF);
        t->enables++;
    }
}

static VOID RouteDisabled(ULONG irq) {
    ROUTE *t = RouteFor(irq);
    if (t != NULL) {
        t->disables++;
    }
}

static VOID RouteExternal(ULONG vec) {
    ROUTE *t = RouteFor(vec);
    external++;
    lastVector = vec;
    if (vec < 32u) {
        seenLo |= 1u << vec;
    } else if (vec < 64u) {
        seenHi |= 1u << (vec - 32u);
    }
    if (t != NULL) {
        t->ack++;
    }
    if (vec == MPIC_SPURIOUS_VECTOR) {
        spurious++;
    } else if (vec >= MPIC_MAX_IRQS) {
        unexpected++;
    }
}

static VOID RouteCalled(ULONG vec) {
    ROUTE *t = RouteFor(vec);
    if (t != NULL) {
        t->call++;
    }
}

static VOID RouteHandled(ULONG vec, BOOLEAN ret) {
    ROUTE *t = RouteFor(vec);
    if (t != NULL && ret) {
        t->handled++;
    }
}

static VOID RouteStart(VOID) {
    PHYSICAL_ADDRESS pa;
    fcr2 = MmioRead32L((PUCHAR)HalpMacIoBase + 0x40);
    feature = MpicRead(MPIC_GREG_FEATURE_0);
    globalConfig = MpicRead(MPIC_GREG_GLOBAL_CONF_0);
    cpuId = MmioRead32L(MpicCpuBase() + 0x90);
    pa.QuadPart = HalpMacIoPhys + 0x1f000;
    ataWindow = MmMapIoSpace(pa, 0x2000, MmNonCached);
}

// Clock-side sample of sources 19/20 while their Mac-IO IDE interrupt bit is
// up. Runs before the clock handler raises CTP.
VOID RouteTick(KIRQL OldIrql) {
    ULONG i, j, n;
    PUCHAR window = ataWindow;
    if (window == NULL || OldIrql > DISPATCH_LEVEL) {
        return;
    }
    vectorOk = PCR->InterruptRoutine[EXTERNAL_INTERRUPT_VECTOR] == (PKINTERRUPT_ROUTINE)HalpHandleExternalInterrupt;
    for (i = 0; i < 2; i++) {
        ROUTE *t = &route[i];
        ULONG src = MPIC_IRQ_BASE + (19u + i) * MPIC_IRQ_STRIDE;
        PUCHAR regs = window + i * 0x1000u;
        ULONG intr;
        if (!t->enables) {
            continue;
        }
        if (t->sample) {
#ifdef HAL_DIAG_ACK
            AckTick(i, regs, OldIrql);
#endif
            continue;
        }
        intr = MmioRead32L(regs + 0x300);
        if (!(intr & 0x40000000u) || intr == 0xffffffffu) {
            continue;
        }
        t->intr = intr;
        t->alt = MmioRead8(regs + 0x160);
        t->ctp = MmioRead32L(MpicCpuBase() + MPIC_CPU_CTP_OFF);
        t->vp0 = MpicRead(src);
        t->dest = MpicRead(src + MPIC_IRQ_DEST_OFF);
        n = 1u + ((feature >> 16) & 0x7ffu);
        if (n > 64u || n < 21u) {
            n = 21u;
        }
        for (j = 0; j < n; j++) {
            if (!(MpicRead(MPIC_IRQ_BASE + j * MPIC_IRQ_STRIDE) & MPIC_VP_ACTIVITY)) {
                continue;
            }
            if (j < 32u) {
                t->activeLo |= 1u << j;
            } else {
                t->activeHi |= 1u << (j - 32u);
            }
        }
        t->vp1 = MpicRead(src);
        t->sample = 1;
#ifdef HAL_DIAG_ACK
        AckTick(i, regs, OldIrql);
#endif
    }
}

#define REPORT(...) do { _snprintf(buf, sizeof(buf) - 1, __VA_ARGS__); buf[sizeof(buf) - 1] = 0; HalDisplayString((PUCHAR)buf); } while (0)

VOID RouteReport(VOID) {
    CHAR buf[140];
    LARGE_INTEGER delay;
    ULONG i;
    PUCHAR window = ataWindow;
    ataWindow = NULL;
    if (window != NULL) {
        MmUnmapIoSpace(window, 0x2000);
    }
    REPORT("[route] FCR2=%08x FRR=%08x GCR=%08x CPU=%x map=%u\r\n", fcr2, feature, globalConfig, cpuId, window != NULL);
    REPORT("[route] ext=%u spur=%u other=%u last=%u seen=%08x:%08x\r\n", external, spurious, unexpected, lastVector, seenHi, seenLo);
    for (i = 0; i < 2; i++) {
        ROUTE *t = &route[i];
        REPORT("[route] %u on=%u off=%u vp=%08x/%x ack=%u call=%u ok=%u\r\n", 19 + i, t->enables, t->disables, t->vp, t->dst, t->ack, t->call, t->handled);
        if (t->sample) {
            REPORT("[route] %u pending intr=%08x alt=%02x CTP=%x vp=%08x/%x\r\n", 19 + i, t->intr, t->alt, t->ctp, t->vp0, t->dest);
            REPORT("[route] %u active=%08x:%08x vp2=%08x\r\n", 19 + i, t->activeHi, t->activeLo, t->vp1);
        } else {
            REPORT("[route] %u no pending sample\r\n", 19 + i);
        }
    }
    REPORT("[cpu] GCR before=%08x reset=%08x set=%08x loops=%u\r\n", gcrBefore, gcrAfter, gcrSet, resetLoops);
    REPORT("[cpu] init acks=%u last=%u vectorOK=%u SPV=%x\r\n", drainHits, drainLast, vectorOk, MpicRead(MPIC_GREG_SPURIOUS));
#ifdef HAL_DIAG_ACK
    REPORT("[cpu] release=%u source=%u tick=%u ticks=%u/%u\r\n", released, releaseSource, releaseTick, ticks[0], ticks[1]);
    REPORT("[cpu] manual19=%08x manual20=%08x paired=%u\r\n", manual[0], manual[1], paired);
#endif
    if (HalpLogSave()) {
        return;
    }
    // no log on the stick, so leave time for a photo
    HalDisplayString((PUCHAR)"[cpu] Photo now. Resuming in 15 seconds.\r\n");
    delay.QuadPart = -150000000;
    KeDelayExecutionThread(KernelMode, FALSE, &delay);
}
#undef REPORT
