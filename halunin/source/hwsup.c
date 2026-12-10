// DMA adapter & common buffer support plus machine-check handler.
#include "halp.h"

NTHALAPI NTSTATUS HalAllocateAdapterChannel(
    IN PADAPTER_OBJECT AdapterObject,
    IN PWAIT_CONTEXT_BLOCK Wcb,
    IN ULONG NumberOfMapRegisters,
    IN PDRIVER_CONTROL ExecutionRoutine
    )
{
    UNREFERENCED_PARAMETER(AdapterObject);
    UNREFERENCED_PARAMETER(Wcb);
    UNREFERENCED_PARAMETER(NumberOfMapRegisters);
    UNREFERENCED_PARAMETER(ExecutionRoutine);
    return STATUS_INSUFFICIENT_RESOURCES;
}

NTHALAPI PVOID HalAllocateCommonBuffer(
    IN PADAPTER_OBJECT AdapterObject,
    IN ULONG Length,
    OUT PPHYSICAL_ADDRESS LogicalAddress,
    IN BOOLEAN CacheEnabled
    )
{
    PVOID virt;
    PHYSICAL_ADDRESS maxPhys;

    UNREFERENCED_PARAMETER(AdapterObject);
    UNREFERENCED_PARAMETER(CacheEnabled);

    maxPhys.HighPart = 0;
    maxPhys.LowPart = 0xFFFFFFFFu;

    virt = MmAllocateContiguousMemory(Length, maxPhys);
    if (virt == NULL) {
        return NULL;
    }
    *LogicalAddress = MmGetPhysicalAddress(virt);
    return virt;
}

NTHALAPI PVOID HalAllocateCrashDumpRegisters(
    IN PADAPTER_OBJECT AdapterObject,
    IN PULONG NumberOfMapRegisters
    )
{
    UNREFERENCED_PARAMETER(AdapterObject);
    UNREFERENCED_PARAMETER(NumberOfMapRegisters);
    return NULL;
}

NTHALAPI BOOLEAN HalFlushCommonBuffer(
    IN PADAPTER_OBJECT AdapterObject,
    IN ULONG Length,
    IN PHYSICAL_ADDRESS LogicalAddress,
    IN PVOID VirtualAddress
    )
{
    UNREFERENCED_PARAMETER(AdapterObject);
    UNREFERENCED_PARAMETER(Length);
    UNREFERENCED_PARAMETER(LogicalAddress);
    UNREFERENCED_PARAMETER(VirtualAddress);
    return TRUE;
}

NTHALAPI VOID HalFreeCommonBuffer(
    IN PADAPTER_OBJECT AdapterObject,
    IN ULONG Length,
    IN PHYSICAL_ADDRESS LogicalAddress,
    IN PVOID VirtualAddress,
    IN BOOLEAN CacheEnabled
    )
{
    UNREFERENCED_PARAMETER(AdapterObject);
    UNREFERENCED_PARAMETER(Length);
    UNREFERENCED_PARAMETER(LogicalAddress);
    UNREFERENCED_PARAMETER(CacheEnabled);
    MmFreeContiguousMemory(VirtualAddress);
}

NTHALAPI PADAPTER_OBJECT HalGetAdapter(
    IN PDEVICE_DESCRIPTION DeviceDescription,
    IN OUT PULONG NumberOfMapRegisters
    )
{
    UNREFERENCED_PARAMETER(NumberOfMapRegisters);
    if (DeviceDescription == NULL || DeviceDescription->Version > DEVICE_DESCRIPTION_VERSION1) {
        return NULL;
    }
    return NULL;
}

NTHALAPI VOID IoFreeMapRegisters(
    IN PADAPTER_OBJECT AdapterObject,
    IN PVOID MapRegisterBase,
    IN ULONG NumberOfMapRegisters
    )
{
    UNREFERENCED_PARAMETER(AdapterObject);
    UNREFERENCED_PARAMETER(MapRegisterBase);
    UNREFERENCED_PARAMETER(NumberOfMapRegisters);
}

NTHALAPI VOID IoFreeAdapterChannel(IN PADAPTER_OBJECT AdapterObject) {
    UNREFERENCED_PARAMETER(AdapterObject);
}

NTHALAPI PHYSICAL_ADDRESS IoMapTransfer(
    IN PADAPTER_OBJECT AdapterObject,
    IN PMDL Mdl,
    IN PVOID MapRegisterBase,
    IN PVOID CurrentVa,
    IN OUT PULONG Length,
    IN BOOLEAN WriteToDevice
    )
{
    UNREFERENCED_PARAMETER(AdapterObject);
    UNREFERENCED_PARAMETER(Mdl);
    UNREFERENCED_PARAMETER(MapRegisterBase);
    UNREFERENCED_PARAMETER(Length);
    UNREFERENCED_PARAMETER(WriteToDevice);
    return MmGetPhysicalAddress(CurrentVa);
}

NTHALAPI BOOLEAN IoFlushAdapterBuffers(
    IN PADAPTER_OBJECT AdapterObject,
    IN PMDL Mdl,
    IN PVOID MapRegisterBase,
    IN PVOID CurrentVa,
    IN ULONG Length,
    IN BOOLEAN WriteToDevice
    )
{
    UNREFERENCED_PARAMETER(AdapterObject);
    UNREFERENCED_PARAMETER(Mdl);
    UNREFERENCED_PARAMETER(MapRegisterBase);
    UNREFERENCED_PARAMETER(CurrentVa);
    UNREFERENCED_PARAMETER(Length);
    UNREFERENCED_PARAMETER(WriteToDevice);
    return TRUE;
}

NTHALAPI ULONG HalReadDmaCounter(IN PADAPTER_OBJECT AdapterObject) {
    UNREFERENCED_PARAMETER(AdapterObject);
    return 0u;
}

BOOLEAN HalpHandleMachineCheck(
    IN PKINTERRUPT Interrupt,
    IN PVOID ServiceContext,
    IN PVOID TrapFrame
    )
{
    KIRQL oldIrql;
    ULONG iar = 0, msr = 0, lr = 0, dar = 0;

    UNREFERENCED_PARAMETER(Interrupt);
    UNREFERENCED_PARAMETER(ServiceContext);

    if (TrapFrame != NULL) {
        // NT 4.0 PPC KTRAP_FRAME offsets: Msr=0x110, Iar=0x114, Lr=0x118.
        PUCHAR tf = (PUCHAR)TrapFrame;
        msr = *(PULONG)(tf + 0x110u);
        iar = *(PULONG)(tf + 0x114u);
        lr  = *(PULONG)(tf + 0x118u);
    }
    __asm__ __volatile__("mfdar %0" : "=r"(dar));

    KeRaiseIrql(MACHINE_CHECK_LEVEL, &oldIrql);
    KeBugCheckEx(NMI_HARDWARE_FAILURE, iar, msr, lr, dar);
    KeLowerIrql(oldIrql);
    return TRUE;
}
