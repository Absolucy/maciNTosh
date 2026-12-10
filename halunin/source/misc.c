// Miscellaneous HAL exports: UP processor stubs, profile, beep, x86bios, resource reporting.
#include "halp.h"

NTHALAPI BOOLEAN HalMakeBeep(IN ULONG Frequency) {
    UNREFERENCED_PARAMETER(Frequency);
    return TRUE;
}

NTHALAPI BOOLEAN HalCallBios(
    IN ULONG BiosCommand,
    IN OUT PULONG Eax,
    IN OUT PULONG Ebx,
    IN OUT PULONG Ecx,
    IN OUT PULONG Edx,
    IN OUT PULONG Esi,
    IN OUT PULONG Edi,
    IN OUT PULONG Ebp
    )
{
    UNREFERENCED_PARAMETER(BiosCommand);
    UNREFERENCED_PARAMETER(Eax);
    UNREFERENCED_PARAMETER(Ebx);
    UNREFERENCED_PARAMETER(Ecx);
    UNREFERENCED_PARAMETER(Edx);
    UNREFERENCED_PARAMETER(Esi);
    UNREFERENCED_PARAMETER(Edi);
    UNREFERENCED_PARAMETER(Ebp);
    return FALSE;
}

NTHALAPI BOOLEAN HalAllProcessorsStarted(VOID) {
    return TRUE;
}

NTHALAPI BOOLEAN HalStartNextProcessor(
    IN PLOADER_PARAMETER_BLOCK LoaderBlock,
    IN PKPROCESSOR_STATE ProcessorState
    )
{
    UNREFERENCED_PARAMETER(LoaderBlock);
    UNREFERENCED_PARAMETER(ProcessorState);
    return FALSE;
}

NTHALAPI VOID HalRequestIpi(IN ULONG Mask) {
    UNREFERENCED_PARAMETER(Mask);
}

NTHALAPI VOID HalStartProfileInterrupt(IN KPROFILE_SOURCE ProfileSource) {
    UNREFERENCED_PARAMETER(ProfileSource);
}

NTHALAPI VOID HalStopProfileInterrupt(IN KPROFILE_SOURCE ProfileSource) {
    UNREFERENCED_PARAMETER(ProfileSource);
}

NTHALAPI ULONG HalSetProfileInterval(IN ULONG Interval) {
    return Interval;
}

NTHALAPI VOID HalCalibratePerformanceCounter(IN volatile PLONG Number) {
    if (Number != NULL) {
        ExInterlockedDecrementLong(Number, &HalpSystemInterruptLock);
        while (*Number != 0) { }
    }
    HalpZeroPerformanceCounter();
}

NTHALAPI VOID HalReportResourceUsage(VOID) {
    // Report HAL-claimed IDT vectors and Mac-IO / MPIC address space cleanly.
    UNICODE_STRING halName;
    PCM_RESOURCE_LIST rawList;
    ULONG count = 0;
    ULONG i, size;
    PCM_PARTIAL_RESOURCE_DESCRIPTOR desc;

    for (i = 0; i < MAXIMUM_IDTVECTOR; i++) {
        if ((HalpIDTUsage[i].Flags & IDTOwned) != 0) {
            count++;
        }
    }
    // Add 2 memory ranges exclusively owned by HAL: VIA-PMU (0x16000, 8 KB) and MPIC (0x40000, 256 KB).
    // Do NOT claim the whole 512 KB Mac-IO window, or IDE (0x1F000..0x21FFF) and audio (0x14000) conflict!
    count += 2u;

    size = sizeof(CM_RESOURCE_LIST) + (count * sizeof(CM_PARTIAL_RESOURCE_DESCRIPTOR));
    rawList = (PCM_RESOURCE_LIST)ExAllocatePool(PagedPool, size);
    if (rawList == NULL) {
        return;
    }

    RtlZeroMemory(rawList, size);
    rawList->Count = 1;
    rawList->List[0].InterfaceType = Internal;
    rawList->List[0].BusNumber = 0;
    rawList->List[0].PartialResourceList.Count = count;

    desc = rawList->List[0].PartialResourceList.PartialDescriptors;

    // VIA-PMU MMIO region.
    desc->Type = CmResourceTypeMemory;
    desc->ShareDisposition = CmResourceShareDeviceExclusive;
    desc->Flags = CM_RESOURCE_MEMORY_READ_WRITE;
    desc->u.Memory.Start.QuadPart = (LONGLONG)(HalpMacIoPhys + MACIO_PXI_OFFSET);
    desc->u.Memory.Length = 0x2000u;
    desc++;

    // OpenPIC / MPIC MMIO region.
    desc->Type = CmResourceTypeMemory;
    desc->ShareDisposition = CmResourceShareDeviceExclusive;
    desc->Flags = CM_RESOURCE_MEMORY_READ_WRITE;
    desc->u.Memory.Start.QuadPart = (LONGLONG)(HalpMacIoPhys + MACIO_MPIC_OFFSET);
    desc->u.Memory.Length = MACIO_MPIC_SIZE;
    desc++;

    for (i = 0; i < MAXIMUM_IDTVECTOR; i++) {
        if ((HalpIDTUsage[i].Flags & IDTOwned) != 0) {
            desc->Type = CmResourceTypeInterrupt;
            desc->ShareDisposition = CmResourceShareDriverExclusive;
            desc->Flags = (HalpIDTUsage[i].Flags & InterruptLatched)
                ? CM_RESOURCE_INTERRUPT_LATCHED
                : CM_RESOURCE_INTERRUPT_LEVEL_SENSITIVE;
            desc->u.Interrupt.Level = HalpIDTUsage[i].Irql;
            desc->u.Interrupt.Vector = HalpIDTUsage[i].BusReleativeVector;
            desc->u.Interrupt.Affinity = 1;
            desc++;
        }
    }

    RtlInitUnicodeString(&halName, L"Apple PowerMac Uni-North HAL");
    IoReportHalResourceUsage(&halName, rawList, rawList, size);
    ExFreePool(rawList);
}
