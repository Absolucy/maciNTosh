// KeyLargo VIA-PMU (PXI) driver: synchronous commands, ADB autopoll, RTC, reboot/poweroff.
#include "halp.h"

// VIA-PMU register offsets from MacIO + 0x16000 (stride 0x200).
#define PXI_REG_BUFB        0x0000u
#define PXI_REG_DIRB        0x0400u
#define PXI_REG_SR          0x1400u
#define PXI_REG_ACR         0x1600u
#define PXI_REG_IFR         0x1A00u
#define PXI_REG_IER         0x1C00u

#define PXI_PORT_ACK        0x08u
#define PXI_PORT_REQ        0x10u

#define PXI_ACR_SRM_MASK    0x1Cu
#define PXI_ACR_SRM_IN      0x0Cu // Shift in under external clock
#define PXI_ACR_SRM_OUT     0x1Cu // Shift out under external clock

#define PXI_IE_CB1          0x10u
#define PXI_IE_SET          0x80u

// PMU command opcodes.
#define PMU_SET_ADB_CMD     0x20u
#define PMU_ADB_AUTO_ABORT  0x21u
#define PMU_RTC_WRITE       0x30u
#define PMU_RTC_READ        0x38u
#define PMU_SET_INT_MASK    0x70u
#define PMU_READ_INT_FLAG   0x78u
#define PMU_POWEROFF_PPC    0x7Eu
#define PMU_RESET_PPC       0xD0u
#define PMU_SYSTEM_READY    0xDFu

#define PMU_INT_ADB         0x10u

// MPIC IRQs for KeyLargo VIA-PMU.
#define KL_IRQ_PMU_VIA      25u
#define KL_IRQ_PMU_GPIO     47u

#define PXI_RING_SLOTS      16u
#define PXI_MAX_PKT_LEN     16u

static PUCHAR           s_PxiBase = NULL;
static KSPIN_LOCK       s_PxiLock;
static KINTERRUPT       s_PmuViaInt;
static KINTERRUPT       s_PmuGpioInt;
static KDPC             s_PmuDpcs[PXI_RING_SLOTS];
static UCHAR            s_PmuPktBuf[PXI_RING_SLOTS][PXI_MAX_PKT_LEN];
static ULONG            s_PmuRingIdx = 0;
static PADB_DATA_CALLBACK s_AdbCallback = NULL;
static USHORT           s_AdbAutopollMask = 0;

static inline BOOLEAN PxiIsAckLow(VOID) {
    return (BOOLEAN)((MmioRead8(s_PxiBase + PXI_REG_BUFB) & PXI_PORT_ACK) == 0u);
}

static inline VOID PxiSetReq(BOOLEAN AssertLow) {
    UCHAR b = MmioRead8(s_PxiBase + PXI_REG_BUFB);
    if (AssertLow) {
        b &= (UCHAR)~PXI_PORT_REQ;
    } else {
        b |= PXI_PORT_REQ;
    }
    MmioWrite8(s_PxiBase + PXI_REG_BUFB, b);
}

static VOID PxiWaitAck(BOOLEAN WantLow) {
    ULONG timeout;
    for (timeout = 0; timeout < 500000u; timeout++) {
        if (PxiIsAckLow() == WantLow) {
            return;
        }
    }
}

static VOID PxiSetShiftMode(UCHAR Mode) {
    UCHAR acr = MmioRead8(s_PxiBase + PXI_REG_ACR);
    acr = (UCHAR)((acr & ~PXI_ACR_SRM_MASK) | Mode);
    MmioWrite8(s_PxiBase + PXI_REG_ACR, acr);
}

static VOID PxiWriteByte(UCHAR Data) {
    PxiSetShiftMode(PXI_ACR_SRM_OUT);
    MmioWrite8(s_PxiBase + PXI_REG_SR, Data);
    PxiSetReq(TRUE);
    PxiWaitAck(TRUE);
    PxiSetReq(FALSE);
    PxiWaitAck(FALSE);
}

static UCHAR PxiReadByte(VOID) {
    PxiSetShiftMode(PXI_ACR_SRM_IN);
    (VOID)MmioRead8(s_PxiBase + PXI_REG_SR);
    PxiSetReq(TRUE);
    PxiWaitAck(TRUE);
    PxiSetReq(FALSE);
    PxiWaitAck(FALSE);
    return MmioRead8(s_PxiBase + PXI_REG_SR);
}

NTHALAPI UCHAR HalPxiCommand(
    UCHAR Command,
    PUCHAR Arguments,
    UCHAR ArgLength,
    BOOLEAN VariadicIn,
    PUCHAR Response,
    UCHAR ResponseLength,
    BOOLEAN VariadicOut
    )
{
    KIRQL oldIrql;
    UCHAR i, recvLen = 0;

    if (s_PxiBase == NULL) {
        return 0u;
    }

    oldIrql = HalpRaiseDeviceIrql(KL_IRQ_PMU_VIA);
    KiAcquireSpinLock(&s_PxiLock);

    // Mask all VIA interrupts during synchronous byte handshake.
    MmioWrite8(s_PxiBase + PXI_REG_IER, 0x7Fu);

    PxiSetReq(FALSE);
    PxiWaitAck(FALSE);
    PxiWriteByte(Command);
    if (VariadicIn) {
        PxiWriteByte(ArgLength);
    }
    for (i = 0; i < ArgLength; i++) {
        PxiWriteByte(Arguments[i]);
    }

    if (VariadicOut) {
        recvLen = PxiReadByte();
        for (i = 0; i < recvLen; i++) {
            UCHAR b = PxiReadByte();
            if (Response != NULL && i < ResponseLength) {
                Response[i] = b;
            }
        }
    } else if (ResponseLength > 0u) {
        recvLen = ResponseLength;
        for (i = 0; i < ResponseLength; i++) {
            UCHAR b = PxiReadByte();
            if (Response != NULL) {
                Response[i] = b;
            }
        }
    }

    // Clear VIA shift-register / timer / CB1 flags generated during synchronous I/O,
    // then re-enable ONLY CB1 interrupt.
    MmioWrite8(s_PxiBase + PXI_REG_IFR, 0x7Fu);
    MmioWrite8(s_PxiBase + PXI_REG_IER, PXI_IE_SET | PXI_IE_CB1);

    KiReleaseSpinLock(&s_PxiLock);
    KeLowerIrql(oldIrql);
    return recvLen;
}

NTHALAPI VOID HalPxiCommandVoid(
    UCHAR Command,
    PUCHAR Arguments,
    UCHAR ArgLength,
    BOOLEAN VariadicIn
    )
{
    HalPxiCommand(Command, Arguments, ArgLength, VariadicIn, NULL, 0u, FALSE);
}

NTHALAPI VOID HalPxiCommandSimple(UCHAR Command) {
    HalPxiCommand(Command, NULL, 0u, FALSE, NULL, 0u, FALSE);
}

static VOID PxiEnableAutopollInternal(VOID) {
    UCHAR args[4];
    if (s_AdbAutopollMask == 0u) {
        HalPxiCommandSimple(PMU_ADB_AUTO_ABORT);
        return;
    }
    args[0] = 0x00u;
    args[1] = 0x86u;
    args[2] = (UCHAR)(s_AdbAutopollMask >> 8);
    args[3] = (UCHAR)(s_AdbAutopollMask & 0xFFu);
    HalPxiCommandVoid(PMU_SET_ADB_CMD, args, 4u, TRUE);
}

static VOID PxiAdbDpc(PKDPC Dpc, PVOID DeferredContext, PVOID Arg1, PVOID Arg2);

NTHALAPI BOOLEAN HalPxiCommandAdb(UCHAR Command, PUCHAR Data, UCHAR Length, BOOLEAN Poll) {
    UCHAR buf[16];
    UCHAR i;

    if (Length > 12u) {
        return FALSE;
    }

    buf[0] = Command;
    buf[1] = 0x00u;
    buf[2] = Length;
    for (i = 0; i < Length; i++) {
        buf[3u + i] = Data[i];
    }

    if (!Poll) {
        HalPxiCommandVoid(PMU_SET_ADB_CMD, buf, (UCHAR)(3u + Length), TRUE);
        return TRUE;
    }

    {
        KIRQL oldIrql = HalpRaiseDeviceIrql(KL_IRQ_PMU_VIA);
        UCHAR resp[PXI_MAX_PKT_LEN];
        UCHAR respLen;

        HalPxiCommandVoid(PMU_SET_ADB_CMD, buf, (UCHAR)(3u + Length), TRUE);
        if (s_PxiBase != NULL) {
            MmioWrite8(s_PxiBase + PXI_REG_IFR, 0x7Fu);
        }

        respLen = HalPxiCommand(PMU_READ_INT_FLAG, NULL, 0u, FALSE, resp, PXI_MAX_PKT_LEN, TRUE);
        KeLowerIrql(DISPATCH_LEVEL);
        if (respLen != 0u) {
            PxiAdbDpc(NULL, NULL, resp, (PVOID)(ULONG)respLen);
        }
        KeLowerIrql(oldIrql);
    }
    return TRUE;
}

NTHALAPI VOID HalPxiAdbSetCallback(PADB_DATA_CALLBACK Callback) {
    s_AdbCallback = Callback;
}

NTHALAPI VOID HalPxiAdbAutopoll(USHORT Mask) {
    s_AdbAutopollMask = Mask;
    PxiEnableAutopollInternal();
}

static VOID PxiAdbDpc(PKDPC Dpc, PVOID DeferredContext, PVOID Arg1, PVOID Arg2) {
    PUCHAR pkt = (PUCHAR)Arg1;
    ULONG len = (ULONG)Arg2;

    UNREFERENCED_PARAMETER(Dpc);
    UNREFERENCED_PARAMETER(DeferredContext);

    if (pkt == NULL || len == 0u) {
        return;
    }

    if ((pkt[0] & PMU_INT_ADB) != 0u) {
        if (s_AdbAutopollMask != 0u && (len <= 1u || (pkt[1] & 0x0Fu) != 0x0Cu)) {
            PxiEnableAutopollInternal();
        }
        if (len > 1u && s_AdbCallback != NULL) {
            s_AdbCallback(pkt[0], pkt[1], pkt + 2, len - 2u);
        }
    }
}

static BOOLEAN PxiIsr(PKINTERRUPT Interrupt, PVOID ServiceContext) {
    ULONG slot;
    PUCHAR pkt;
    UCHAR len;
    ULONG i;

    UNREFERENCED_PARAMETER(Interrupt);
    UNREFERENCED_PARAMETER(ServiceContext);

    if (s_PxiBase == NULL) {
        return FALSE;
    }

    // Acknowledge all pending VIA interrupt flags.
    MmioWrite8(s_PxiBase + PXI_REG_IFR, 0x7Fu);

    slot = s_PmuRingIdx;
    s_PmuRingIdx = (s_PmuRingIdx + 1u) & (PXI_RING_SLOTS - 1u);
    pkt = s_PmuPktBuf[slot];

    len = HalPxiCommand(PMU_READ_INT_FLAG, NULL, 0u, FALSE, pkt, PXI_MAX_PKT_LEN, TRUE);
    if (len == 0u) {
        return TRUE;
    }

    if ((pkt[0] & PMU_INT_ADB) != 0u) {
        for (i = 0; i < PXI_RING_SLOTS; i++) {
            if (KeInsertQueueDpc(&s_PmuDpcs[i], pkt, (PVOID)(ULONG)len)) {
                break;
            }
        }
    }

    return TRUE;
}

VOID HalpPxiPowerOffSystem(BOOLEAN Reboot) {
    KIRQL oldIrql;

    KeRaiseIrql(HIGH_LEVEL, &oldIrql);
    if (s_PxiBase != NULL) {
        if (Reboot) {
            HalPxiCommandSimple(PMU_RESET_PPC);
        } else {
            UCHAR matt[4] = { 'M', 'A', 'T', 'T' };
            HalPxiCommand(PMU_POWEROFF_PPC, matt, 4u, FALSE, NULL, 1u, FALSE);
        }
    }
    while (1) { }
}

ULONG HalpPxiRtcRead(VOID) {
    UCHAR buf[4] = { 0, 0, 0, 0 };
    if (HalPxiCommand(PMU_RTC_READ, NULL, 0u, FALSE, buf, 4u, FALSE) < 4u) {
        return 0u;
    }
    return ((ULONG)buf[0] << 24) | ((ULONG)buf[1] << 16) | ((ULONG)buf[2] << 8) | (ULONG)buf[3];
}

VOID HalpPxiRtcWrite(ULONG MacSeconds) {
    UCHAR buf[4];
    buf[0] = (UCHAR)(MacSeconds >> 24);
    buf[1] = (UCHAR)(MacSeconds >> 16);
    buf[2] = (UCHAR)(MacSeconds >> 8);
    buf[3] = (UCHAR)(MacSeconds & 0xFFu);
    HalPxiCommandVoid(PMU_RTC_WRITE, buf, 4u, FALSE);
}

BOOLEAN HalpPxiInit(VOID) {
    PHYSICAL_ADDRESS phys;
    ULONG i;
    UCHAR arg;

    if (s_PxiBase != NULL) {
        return TRUE;
    }

    for (i = 0; i < PXI_RING_SLOTS; i++) {
        KeInitializeDpc(&s_PmuDpcs[i], PxiAdbDpc, NULL);
    }
    KeInitializeSpinLock(&s_PxiLock);

    phys.QuadPart = (ULONGLONG)(HalpMacIoPhys + MACIO_PXI_OFFSET);
    s_PxiBase = (PUCHAR)MmMapIoSpace(phys, 0x2000u, MmNonCached);
    if (s_PxiBase == NULL) {
        HalDisplayString((PUCHAR)"HAL: failed to map VIA-PMU registers\n");
        return FALSE;
    }

    // Disable all VIA interrupts and clear stale flags BEFORE connecting MPIC lines.
    MmioWrite8(s_PxiBase + PXI_REG_IER, 0x7Fu);
    MmioWrite8(s_PxiBase + PXI_REG_IFR, 0x7Fu);

    // Configure REQ as output (high/idle) and ACK as input BEFORE any PMU command.
    MmioWrite8(
        s_PxiBase + PXI_REG_DIRB,
        (UCHAR)((MmioRead8(s_PxiBase + PXI_REG_DIRB) & ~(PXI_PORT_REQ | PXI_PORT_ACK)) | PXI_PORT_REQ)
        );
    MmioWrite8(s_PxiBase + PXI_REG_BUFB, MmioRead8(s_PxiBase + PXI_REG_BUFB) | PXI_PORT_REQ);

    // Initialize PMU interrupt mask (ADB only), notify PMU system ready, and drain
    // any pending PMU interrupt (such as 1s timer tick left over from firmware).
    arg = PMU_INT_ADB;
    HalPxiCommandVoid(PMU_SET_INT_MASK, &arg, 1u, FALSE);

    arg = 0x02u;
    HalPxiCommand(PMU_SYSTEM_READY, &arg, 1u, TRUE, NULL, 0u, TRUE);

    arg = PMU_INT_ADB;
    HalPxiCommandVoid(PMU_SET_INT_MASK, &arg, 1u, FALSE);

    HalPxiCommand(PMU_READ_INT_FLAG, NULL, 0u, FALSE, NULL, 0u, TRUE);

    // Clear VIA flags and leave ONLY CB1 enabled, then connect MPIC IRQs.
    MmioWrite8(s_PxiBase + PXI_REG_IER, 0x7Fu);
    MmioWrite8(s_PxiBase + PXI_REG_IFR, 0x7Fu);
    MmioWrite8(s_PxiBase + PXI_REG_IER, PXI_IE_SET | PXI_IE_CB1);

    if (!HalpEnableDeviceInterruptHandler(&s_PmuViaInt, PxiIsr, NULL, NULL, KL_IRQ_PMU_VIA)) {
        HalDisplayString((PUCHAR)"HAL: failed to connect PMU VIA IRQ 25\n");
        MmUnmapIoSpace(s_PxiBase, 0x2000u);
        s_PxiBase = NULL;
        return FALSE;
    }
    if (!HalpEnableDeviceInterruptHandler(&s_PmuGpioInt, PxiIsr, NULL, NULL, KL_IRQ_PMU_GPIO)) {
        HalDisplayString((PUCHAR)"HAL: failed to connect PMU GPIO IRQ 47\n");
        MmUnmapIoSpace(s_PxiBase, 0x2000u);
        s_PxiBase = NULL;
        return FALSE;
    }

    return TRUE;
}
