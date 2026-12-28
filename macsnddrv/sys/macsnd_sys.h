// Internal structures and prototypes for macsnd.sys (NT 4.0 PPC AWACS/Screamer driver).
#pragma once

#include <ntddk.h>
#include "../inc/macsnd_ioctl.h"
#include "awacs_regs.h"

#define MACSND_NUM_PERIODS      8u
#define MACSND_MAX_PERIOD_BYTES PAGE_SIZE

// Machine-specific Screamer output/mute wiring variants.
#define MACSND_HW_OTHER         0u
#define MACSND_HW_IMAC1         1u // PowerMac2,1 (Late 1999 slot-loading iMac G3)
#define MACSND_HW_IMAC2         2u // PowerMac2,2 / PowerMac4,1 (2000/2001 slot-loading iMac G3)

// Per-IRP tracking fields stored inside Irp->Tail.Overlay.DriverContext:
//   [0] = PVOID (ULONG) current byte offset consumed from IRP buffer
//   [1] = PVOID (ULONG) EndSeq: period sequence number containing last byte of IRP
#define IRP_CTX_OFFSET(Irp)  (*(PULONG)&(Irp)->Tail.Overlay.DriverContext[0])
#define IRP_CTX_ENDSEQ(Irp)  (*(PULONG)&(Irp)->Tail.Overlay.DriverContext[1])

typedef struct _MACSND_DEVEXT {
    PDEVICE_OBJECT      DeviceObject;
    BOOLEAN             SymbolicLinkCreated;

    // PCI / Mac-IO hardware mapping.
    ULONG               PciBus;
    ULONG               PciDevice;
    USHORT              MacIoDeviceId;
    BOOLEAN             IsKeyLargo;
    BOOLEAN             BusLittleEndian;

    PHYSICAL_ADDRESS    MacIoPhys;
    PUCHAR              FcrBase;        // MacIo + 0x0000 (1 page)
    PUCHAR              DbdmaBase;      // MacIo + 0x8000 (1 page)
    PUCHAR              TxDmaBase;      // DbdmaBase + 0x800
    PUCHAR              AwacsBase;      // MacIo + 0x14000 (1 page)

    // Codec state.
    BOOLEAN             IsScreamer;
    ULONG               HwModel;        // MACSND_HW_*
    ULONG               CodecRev;
    ULONG               CodecMfg;
    ULONG               ControlReg;     // Cached AWACS_REG_CONTROL base bits
    ULONG               CodecReg[8];    // Cached codec regs 0..7
    BOOLEAN             HeadphonePlugged;
    ULONG               ImacJackSense;  // Latched AWACS_SENSE_IMAC_* bits
    ULONG               OutputRoute;

    // Mixer state.
    ULONG               MasterVolLeft;  // 0..65535
    ULONG               MasterVolRight; // 0..65535
    BOOLEAN             MasterMute;
    ULONG               WaveVolLeft;    // 0..65535
    ULONG               WaveVolRight;   // 0..65535
    BOOLEAN             WaveMute;

    // Interrupts & DPCs.
    PKINTERRUPT         TxInterrupt;
    PKINTERRUPT         CtrlInterrupt;
    KDPC                TxDpc;
    KDPC                CtrlDpc;
    KTIMER              PollTimer;
    KDPC                PollDpc;
    BOOLEAN             PollTimerActive;

    // DMA memory (all non-cached, 4KB-aligned single pages).
    PUCHAR              DescPageVirt;   // Descriptors [0..NUM_PERIODS] + STOP desc
    ULONG               DescPagePhys;
    PUCHAR              StopDescVirt;   // DescPageVirt + 12*16
    ULONG               StopDescPhys;
    PUCHAR              PeriodVirt[MACSND_NUM_PERIODS];
    ULONG               PeriodPhys[MACSND_NUM_PERIODS];

    // Playback stream state (protected by StreamLock).
    KSPIN_LOCK          StreamLock;
    PFILE_OBJECT        WaveOwner;      // Exclusive waveOut owner FileObject
    ULONG               SrcRate;        // Client PCM sample rate
    ULONG               SrcChannels;    // 1 or 2
    ULONG               SrcBits;        // 8 or 16
    ULONG               SrcBlockAlign;  // SrcChannels * (SrcBits / 8)
    ULONG               HwRateIndex;    // 0..7 into AWACS rate table
    ULONG               HwRate;         // Actual hardware rate (Hz)
    ULONG               PeriodBytes;    // Bytes per DBDMA period (<= PAGE_SIZE)

    // Resampler state (16.16 fixed point phase + previous sample).
    ULONG               ResampStep;     // (SrcRate << 16) / HwRate
    ULONG               ResampFrac;     // 0..65535
    LONG                PrevLeft;
    LONG                PrevRight;
    LONG                CurLeft;
    LONG                CurRight;
    BOOLEAN             HasCurSample;

    // Ring buffer & IRP queues.
    BOOLEAN             DmaRunning;
    BOOLEAN             Paused;
    ULONG               HwPlayIdx;      // Oldest active DBDMA descriptor index
    ULONG               NextFillIdx;    // Next descriptor index CPU should fill
    ULONG               QueuedPeriods;  // Count of audio periods in flight (0..NUM_PERIODS)
    ULONG               PeriodFillFrames;   // Frames staged in PeriodVirt[NextFillIdx]
    ULONG               PeriodFillSrcBytes; // Source bytes staged in PeriodVirt[NextFillIdx]
    ULONG               IdlePeriods;        // Consecutive empty periods before DMA stop
    ULONG               NextSeq;        // Monotonic period sequence counter
    ULONG               CompletedSeq;   // Last completed period sequence number
    ULONG               PeriodSrcBytes[MACSND_NUM_PERIODS];
    BOOLEAN             PeriodHasAudio[MACSND_NUM_PERIODS];
    ULONG               BytesPlayed;    // Total source PCM bytes played since open/reset

    LIST_ENTRY          PendingIrps;    // IRPs waiting to be copied into DMA periods
    LIST_ENTRY          DrainingIrps;   // IRPs copied into DMA, waiting for EndSeq
} MACSND_DEVEXT, *PMACSND_DEVEXT;

// Endian-safe MMIO & DMA helpers (hw.c).
BOOLEAN MacSndBusIsLittleEndian(VOID);
ULONG   MacSndRead32L(PMACSND_DEVEXT Dev, PVOID Addr);
VOID    MacSndWrite32L(PMACSND_DEVEXT Dev, PVOID Addr, ULONG Val);
USHORT  MacSndDmaRead16L(PMACSND_DEVEXT Dev, PVOID Addr);
VOID    MacSndDmaWrite16L(PMACSND_DEVEXT Dev, PVOID Addr, USHORT Val);
VOID    MacSndDmaWrite32L(PMACSND_DEVEXT Dev, PVOID Addr, ULONG Val);
VOID    MacSndDmaWrite32BE(PMACSND_DEVEXT Dev, PVOID Addr, ULONG Val);

// Hardware routines (hw.c).
NTSTATUS MacSndHwInit(PMACSND_DEVEXT Dev);
VOID     MacSndHwCleanup(PMACSND_DEVEXT Dev);
VOID     MacSndHwSetRate(PMACSND_DEVEXT Dev, ULONG RateIndex);
VOID     MacSndHwApplyMixer(PMACSND_DEVEXT Dev);
VOID     MacSndHwUpdateAutomute(PMACSND_DEVEXT Dev);
VOID     MacSndDmaStop(PMACSND_DEVEXT Dev);
VOID     MacSndDmaStart(PMACSND_DEVEXT Dev);
VOID     MacSndDmaFlushFifoWithStop(PMACSND_DEVEXT Dev);
VOID     MacSndDmaSetupDescriptors(PMACSND_DEVEXT Dev);
VOID     MacSndZeroPeriod(PMACSND_DEVEXT Dev, ULONG PeriodIdx);

// Streaming / DMA / IRP routines (stream.c).
ULONG    MacSndChooseHwRate(ULONG SrcRate, PULONG OutRateIndex);
VOID     MacSndStreamResetLocked(PMACSND_DEVEXT Dev, PLIST_ENTRY ToComplete);
VOID     MacSndStreamKickLocked(PMACSND_DEVEXT Dev, PLIST_ENTRY ToComplete);
VOID     MacSndStreamProcessDmaLocked(PMACSND_DEVEXT Dev, PLIST_ENTRY ToComplete);
VOID     MacSndCompleteIrpList(PLIST_ENTRY List, NTSTATUS Status, BOOLEAN OverrideStatus);

BOOLEAN  MacSndTxIsr(PKINTERRUPT Interrupt, PVOID ServiceContext);
BOOLEAN  MacSndCtrlIsr(PKINTERRUPT Interrupt, PVOID ServiceContext);
VOID     MacSndTxDpc(PKDPC Dpc, PVOID DeferredContext, PVOID Arg1, PVOID Arg2);
VOID     MacSndCtrlDpc(PKDPC Dpc, PVOID DeferredContext, PVOID Arg1, PVOID Arg2);
VOID     MacSndPollDpc(PKDPC Dpc, PVOID DeferredContext, PVOID Arg1, PVOID Arg2);
