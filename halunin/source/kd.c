// KeyLargo ESCC (Z85C30) Channel A serial port driver for NT Kernel Debugger (KD).
#include "halp.h"

#ifndef CP_GET_SUCCESS
#define CP_GET_SUCCESS  0
#define CP_GET_NODATA   1
#define CP_GET_ERROR    2
#endif

PUCHAR KdComPortInUse = NULL;

static PUCHAR s_EsccBase = NULL;
static PUCHAR s_EsccChanA = NULL;
static BOOLEAN s_EsccPhase1Mapped = FALSE;

// ESCC Channel A register offsets (byte-wide MMIO).
#define ESCC_CTRL_OFF   0x00u
#define ESCC_DATA_OFF   0x10u

#define ESCC_RR0_RX_AVAIL   0x01u
#define ESCC_RR0_TX_EMPTY   0x04u

static VOID EsccWriteReg(UCHAR Reg, UCHAR Val) {
    if (Reg != 0u) {
        MmioWrite8(s_EsccChanA + ESCC_CTRL_OFF, Reg);
    }
    MmioWrite8(s_EsccChanA + ESCC_CTRL_OFF, Val);
}

static UCHAR EsccReadReg0(VOID) {
    return MmioRead8(s_EsccChanA + ESCC_CTRL_OFF);
}

BOOLEAN HalpMapEsccRegsByBAT(VOID) {
    if (s_EsccBase == NULL) {
        ULONG phys = (HalpMacIoPhys != 0u) ? HalpMacIoPhys : MACIO_DEFAULT_PHYS;
        s_EsccBase = (PUCHAR)KePhase0MapIo(phys + MACIO_ESCC_OFFSET, PAGE_SIZE);
        if (s_EsccBase != NULL) {
            s_EsccChanA = s_EsccBase + 0x20u;
        }
    }
    return s_EsccChanA != NULL;
}

BOOLEAN HalpMapEsccRegs(VOID) {
    PHYSICAL_ADDRESS phys;
    PUCHAR newBase;

    if (s_EsccPhase1Mapped) {
        return TRUE;
    }

    phys.QuadPart = (ULONGLONG)(HalpMacIoPhys + MACIO_ESCC_OFFSET);
    newBase = (PUCHAR)MmMapIoSpace(phys, PAGE_SIZE, MmNonCached);
    if (newBase == NULL) {
        return FALSE;
    }

    if (s_EsccBase != NULL) {
        KePhase0DeleteIoMap(HalpMacIoPhys + MACIO_ESCC_OFFSET, PAGE_SIZE);
    }
    s_EsccBase = newBase;
    s_EsccChanA = newBase + 0x20u;
    s_EsccPhase1Mapped = TRUE;
    return TRUE;
}

NTHALAPI BOOLEAN KdPortInitialize(
    PDEBUG_PARAMETERS DebugParameters,
    PLOADER_PARAMETER_BLOCK LoaderBlock,
    BOOLEAN Initialize
    )
{
    ULONG baud;
    ULONG brg;

    if (HalpMacIoPhys == 0u && !HalpGetMacIoPhysicalAddress(LoaderBlock, NULL)) {
        return FALSE;
    }
    if (!HalpMapEsccRegsByBAT()) {
        return FALSE;
    }
    if (!Initialize) {
        return TRUE;
    }

    baud = 19200u;
    if (DebugParameters != NULL && DebugParameters->BaudRate != 0u) {
        baud = DebugParameters->BaudRate;
    }

    // Z85C30 PCLK = 3.6864 MHz / 16 = 230400 Hz -> BRG = (230400 / (2 * baud)) - 2.
    brg = (baud + 230400u) / (2u * baud);
    if (brg >= 2u) {
        brg -= 2u;
    } else {
        brg = 0u;
    }

    EsccWriteReg(9u, 0x80u);                  // Reset Channel A
    EsccWriteReg(4u, 0x44u);                  // x16 clock, 1 stop bit, no parity
    EsccWriteReg(12u, (UCHAR)(brg & 0xFFu));  // BRG low
    EsccWriteReg(13u, (UCHAR)((brg >> 8) & 0xFFu)); // BRG high
    EsccWriteReg(14u, 0x03u);                 // Enable BRG from PCLK
    EsccWriteReg(3u, 0xC1u);                  // Rx 8 bits, enable Rx
    EsccWriteReg(5u, 0xEAu);                  // DTR, Tx 8 bits, enable Tx, RTS

    KdComPortInUse = (PUCHAR)0x3F8;
    return TRUE;
}

NTHALAPI ULONG KdPortGetByte(OUT PUCHAR Input) {
    ULONG timeout;

    if (s_EsccChanA == NULL) {
        return CP_GET_NODATA;
    }

    for (timeout = 0; timeout < 1000000u; timeout++) {
        if ((EsccReadReg0() & ESCC_RR0_RX_AVAIL) != 0) {
            *Input = MmioRead8(s_EsccChanA + ESCC_DATA_OFF);
            return CP_GET_SUCCESS;
        }
    }
    return CP_GET_NODATA;
}

NTHALAPI ULONG KdPortPollByte(OUT PUCHAR Input) {
    if (s_EsccChanA == NULL) {
        return CP_GET_NODATA;
    }
    if ((EsccReadReg0() & ESCC_RR0_RX_AVAIL) != 0) {
        *Input = MmioRead8(s_EsccChanA + ESCC_DATA_OFF);
        return CP_GET_SUCCESS;
    }
    return CP_GET_NODATA;
}

NTHALAPI VOID KdPortPutByte(IN UCHAR Output) {
    if (s_EsccChanA == NULL) {
        return;
    }
    while ((EsccReadReg0() & ESCC_RR0_TX_EMPTY) == 0) {
        __asm__ __volatile__("" ::: "memory");
    }
    MmioWrite8(s_EsccChanA + ESCC_DATA_OFF, Output);
}

NTHALAPI VOID KdPortSave(VOID) {
}

NTHALAPI VOID KdPortRestore(VOID) {
}
