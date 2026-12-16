// Open-source PowerPC NT 4.0 HAL for Apple Mac99 (Uni-North + KeyLargo/Pangea/Intrepid).
#pragma once

#include "nthal.h"
#include <ppcdef.h>

struct _DEVICE_CONTROL_CONTEXT;
#include <hal.h>

#include "../../inc/runtime.h"
#include "../../inc/halpxi.h"

// Mac99 KeyLargo / Pangea / Intrepid Mac-IO defaults.
#define MACIO_DEFAULT_PHYS          0x80000000u
#define MACIO_PHASE0_MAP_SIZE       0x00080000u // 512 KB (covers FCR, DBDMA, ESCC, PXI, MPIC)
#define MACIO_ESCC_OFFSET           0x00013000u
#define MACIO_ESCC_CHANA_OFFSET     0x00013020u
#define MACIO_PXI_OFFSET            0x00016000u
#define MACIO_MPIC_OFFSET           0x00040000u
#define MACIO_MPIC_SIZE             0x00040000u

// MPIC / OpenPIC constants.
#define MPIC_MAX_IRQS               64u
#define MPIC_IPI_VECTOR_BASE        64u
#define MPIC_SPURIOUS_VECTOR        255u

// NT interrupt vector numbers (PCR->InterruptRoutine[] indices).
// Vectors 0..31 are CPU/architecture vectors; device vectors start at 32 (DEVICE_VECTORS).
#ifndef DEVICE_VECTORS
#define DEVICE_VECTORS              32u
#endif
#define VECTOR_DECREMENTER          4u   // NT PPC decrementer interrupt slot

// Time increment constants (100ns units: 10 ms default, 1 ms minimum).
#ifndef MAXIMUM_INCREMENT
#define MAXIMUM_INCREMENT           100000u
#endif
#ifndef MINIMUM_INCREMENT
#define MINIMUM_INCREMENT           10000u
#endif

// Per-processor HAL data in PCR->HalReserved[16].
// Layout matches halunin/halartx PCR expectations.
typedef struct _HAL_UNIPROCESSOR_DATA {
    ULONG PhysicalProcessor; // PCR+0x560 (offset 1376): logical/physical CPU id (0 for UP)
    ULONG CpuRegsOffset;     // PCR+0x564 (offset 1380): MPIC per-CPU register offset ((cpu + 32) << 12)
    ULONG CurrentPriority;   // PCR+0x568 (offset 1384): current OpenPIC CTP
    ULONG Reserved;          // PCR+0x56C (offset 1388)
} HAL_UNIPROCESSOR_DATA, *PHAL_UNIPROCESSOR_DATA;

#define HALPCR ((PHAL_UNIPROCESSOR_DATA)&PCR->HalReserved[0])

// Interrupt enable/disable macros via MSR[EE].
#if defined(_enable)
#undef _enable
#undef _disable
#endif

static inline ULONG HalpDisableInterrupts(void) {
    ULONG msr;
    __asm__ __volatile__("mfmsr %0" : "=r"(msr));
    __asm__ __volatile__("mtmsr %0 ; isync" : : "r"(msr & ~0x8000u) : "memory");
    return msr & 0x8000u;
}

static inline void HalpEnableInterrupts(void) {
    ULONG msr;
    __asm__ __volatile__("mfmsr %0" : "=r"(msr));
    __asm__ __volatile__("mtmsr %0 ; isync" : : "r"(msr | 0x8000u) : "memory");
}

#define _disable() HalpDisableInterrupts()
#define _enable()  HalpEnableInterrupts()

// Resource usage tracking.
#define MAXIMUM_IDTVECTOR           256u
#define IDTOwned                    0x01u
#define InterruptLatched            0x02u
#define InternalUsage               0x11u
#define DeviceUsage                 0x21u

typedef struct _IDTUsage {
    UCHAR Flags;
    KIRQL Irql;
    UCHAR BusReleativeVector;
} IDTUsage;

extern IDTUsage HalpIDTUsage[MAXIMUM_IDTVECTOR];

// Globals shared across HAL modules.
extern ULONG      HalpInitPhase;
extern ULONG      HalpPerformanceFrequency;
extern ULONG      HalpClockCount;
extern ULONG      HalpFullTickClockCount;
extern ULONG      HalpCurrentTimeIncrement;
extern ULONG      HalpNewTimeIncrement;
extern ULONG      HalpMacIoPhys;
extern PVOID      HalpMacIoBase;
extern BOOLEAN    HalpInEmulator;
extern KSPIN_LOCK HalpDisplayAdapterLock;
extern KSPIN_LOCK HalpSystemInterruptLock;

typedef BOOLEAN (*PSECONDARY_DISPATCH)(
    PVOID Interrupt,
    PVOID ServiceContext,
    PVOID TrapFrame
    );

// Kernel exports not always declared in DDK headers.
NTKERNELAPI PVOID KePhase0MapIo(IN ULONG MemoryBase, IN ULONG MemorySize);
NTKERNELAPI PVOID KePhase0DeleteIoMap(IN ULONG MemoryBase, IN ULONG MemorySize);
NTKERNELAPI BOOLEAN KdPollBreakIn(VOID);
NTKERNELAPI VOID KiDispatchSoftwareInterrupt(VOID);

// cpu.c
ULONGLONG HalpReadTimeBase(void);
VOID      HalpZeroPerformanceCounter(void);
VOID      HalpInvalidateDcacheRange(PVOID Start, ULONG Length);
VOID      HalpSetIbat3lBigEndianBus(void);

// clock.c
ULONG     HalpUpdateDecrementer(ULONG Value);
BOOLEAN   HalpHandleDecrementerInterrupt(PKINTERRUPT Interrupt, PVOID ServiceContext, PVOID TrapFrame);
BOOLEAN   HalpCalibrateStall(void);

// display.c
BOOLEAN   HalpInitializeDisplay0(PLOADER_PARAMETER_BLOCK LoaderBlock);
BOOLEAN   HalpInitializeDisplay1(void);

// macio.c
BOOLEAN   HalpGetMacIoPhysicalAddress(PLOADER_PARAMETER_BLOCK LoaderBlock, PBOOLEAN FoundOther);
BOOLEAN   HalpEnsureCompatibleSystem(PLOADER_PARAMETER_BLOCK LoaderBlock);
BOOLEAN   HalpInitMacIo0(void);
BOOLEAN   HalpInitMacIo1(void);
BOOLEAN   HalpMapIoSpace(void);

// mpic.c
BOOLEAN   HalpInitialiseInterrupts(void);
BOOLEAN   HalpMapMpicSpace(void);
BOOLEAN   HalpMapMpicSpace1(void);
BOOLEAN   HalpCreateSioStructures(void);
VOID      HalpMpicIrqlSet(KIRQL Irql);
KIRQL     HalpRaiseDeviceIrql(ULONG MpicIrq);
BOOLEAN   HalpHandleExternalInterrupt(PKINTERRUPT Interrupt, PVOID ServiceContext, PVOID TrapFrame);
VOID      HalpRegisterVector(UCHAR ReportFlags, ULONG BusInterruptVector, ULONG SystemInterruptVector, KIRQL SystemIrql);
BOOLEAN   HalpEnableInterruptHandler(
    PKINTERRUPT Interrupt,
    PKSERVICE_ROUTINE ServiceRoutine,
    PVOID ServiceContext,
    PKSPIN_LOCK SpinLock,
    ULONG Vector,
    KIRQL Irql,
    KIRQL SynchronizeIrql,
    KINTERRUPT_MODE InterruptMode,
    BOOLEAN ShareVector,
    CCHAR ProcessorNumber,
    BOOLEAN FloatingSave,
    UCHAR ReportFlags,
    KIRQL BusVector
    );
BOOLEAN   HalpEnableDeviceInterruptHandler(
    PKINTERRUPT Interrupt,
    PKSERVICE_ROUTINE ServiceRoutine,
    PVOID ServiceContext,
    PKSPIN_LOCK SpinLock,
    ULONG MpicIrq
    );
VOID      HalpDisableDeviceInterruptHandler(ULONG MpicIrq);
ULONG     HalpGetSystemInterruptVector(
    ULONG BusInterruptLevel,
    ULONG BusInterruptVector,
    PKIRQL Irql,
    PKAFFINITY Affinity
    );

// crash.c
VOID      HalpRegisterCrashInfo(void);

// pci.c
VOID      HalpInitializePciBus(void);

// pxi.c
BOOLEAN   HalpPxiInit(void);
VOID      HalpPxiPowerOffSystem(BOOLEAN Reboot);
ULONG     HalpPxiRtcRead(void);
VOID      HalpPxiRtcWrite(ULONG MacSeconds);

// kd.c
BOOLEAN   HalpMapEsccRegsByBAT(void);
BOOLEAN   HalpMapEsccRegs(void);

// arccalls.c
ARC_STATUS NvpInitNvram(void);

// hwsup.c
BOOLEAN   HalpHandleMachineCheck(PKINTERRUPT Interrupt, PVOID ServiceContext, PVOID TrapFrame);

// getexport.c
PVOID     PeGetExport(PVOID ImageBase, const char *ExportName);

#ifdef HAL_DIAG
// diag.inc (via mpic.c)
VOID      RouteTick(KIRQL OldIrql);
VOID      RouteReport(VOID);

// usblog.c
VOID      HalpLogAppend(PUCHAR String);
BOOLEAN   HalpLogSave(VOID);
#endif
