// HAL_DIAG_ACK, single CPU only, and it changes controller state. While no
// natural external interrupt has arrived and an IDE source stays eligible for
// two clock ticks, issue one spare EOI. If it's still eligible two ticks after
// that, read CPU0 IACK once per source and pair a real vector with an EOI.
// Device service is left to the ISR or the IDE driver's timer.
static volatile ULONG ticks[2], releaseSource, releaseTick, released, paired;
static volatile ULONG manual[2] = {0xffffffff, 0xffffffff};

static VOID AckTick(ULONG i, PUCHAR regs, KIRQL oldIrql) {
    ULONG j, irq = 19u + i, src = MPIC_IRQ_BASE + irq * MPIC_IRQ_STRIDE, vp;
    PUCHAR cpu = MpicCpuBase();
    if (oldIrql > DISPATCH_LEVEL || external || manual[i] != 0xffffffff || !vectorOk) {
        return;
    }
    vp = MpicRead(src);
    if (vp != (MPIC_VP_ACTIVITY | MPIC_VP_SENSE_LEVEL | (4u << 16) | irq) ||
        MpicRead(src + MPIC_IRQ_DEST_OFF) != 1 ||
        MmioRead32L(cpu + MPIC_CPU_CTP_OFF) != 0 ||
        !(MmioRead32L(regs + 0x300) & 0x40000000u)) {
        ticks[i] = 0;
        return;
    }
    if (++ticks[i] < 2) {
        return;
    }
    // only a single, known level-triggered source may be active
    for (j = 0; j < 64; j++) {
        if (j != irq && (MpicRead(MPIC_IRQ_BASE + j * MPIC_IRQ_STRIDE) & MPIC_VP_ACTIVITY)) {
            return;
        }
    }
    if (!released) {
        releaseSource = irq;
        releaseTick = ticks[i];
        released = 1;
        MmioWrite32L(cpu + MPIC_CPU_EOI_OFF, 0);
        __asm__ __volatile__("sync" ::: "memory");
        return;
    }
    // give natural external interrupts two more clock periods to arrive
    if (ticks[i] < 4) {
        return;
    }
    manual[i] = MmioRead32L(cpu + MPIC_CPU_IACK_OFF) & 255;
    if (manual[i] != MPIC_SPURIOUS_VECTOR) {
        // the IDE line stays up until ATA status is read, never fake completion
        MmioWrite32L(cpu + MPIC_CPU_EOI_OFF, 0);
        __asm__ __volatile__("sync" ::: "memory");
        paired++;
    }
}
