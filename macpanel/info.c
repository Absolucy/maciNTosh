// Read-only Mac99 hardware summary. Never return raw firmware pointers.
#include <ntddk.h>
#include "macinfo.h"

static UNICODE_STRING link;
VOID ReadFan(MAC_INFO *info);

#define READ_SPR(n, v) __asm__ volatile("mfspr %0," #n : "=r"(v))
#define WRITE_SPR(n, v) __asm__ volatile("mtspr " #n ",%0; isync" ::"r"(v) : "memory")

// Compare against seven successive thresholds on an idle thermal assist unit.
// Hold this processor for the whole conversion. No interrupts are requested.
static ULONG Temperature(void) {
    ULONG low = 0, high = 127, t1, t2, t3, result = 0;
    KIRQL old;
    KeRaiseIrql(DISPATCH_LEVEL, &old);
    READ_SPR(1020, t1);
    READ_SPR(1021, t2);
    READ_SPR(1022, t3);
    if (((t1 | t2 | t3) & 1) == 0) {
        while (low < high) {
            ULONG mid = (low + high) / 2, sample;
            WRITE_SPR(1020, (mid << 23) | 1u);
            WRITE_SPR(1022, 0x3fffu);
            KeStallExecutionProcessor(32);
            READ_SPR(1020, sample);
            WRITE_SPR(1022, 0u);
            WRITE_SPR(1020, 0u);
            if (!(sample & 0x40000000u)) break;
            if (sample & 0x80000000u)
                low = mid + 1;
            else
                high = mid;
        }
        WRITE_SPR(1020, t1);
        WRITE_SPR(1022, t3);
        if (low == high && low < 127) result = low;
    }
    KeLowerIrql(old);
    return result;
}

static VOID Query(MAC_INFO *out) {
    ULONG *table = *(ULONG **)0x8000403c;
    ULONG cpu;
    RtlZeroMemory(out, sizeof(*out));
    READ_SPR(287, out->Pvr);
    cpu = out->Pvr >> 16;
    if (table != (ULONG *)0x80005000) return;
    if (table[MAC_SLOT] == MAC_RUNTIME_ADDRESS) {
        MAC_FIRMWARE *fw = (MAC_FIRMWARE *)table[MAC_SLOT];
        if (fw->Boot.Magic == MAC_BOOT_MAGIC && fw->Count <= MAC_ENTRIES)
            RtlCopyMemory(&out->Firmware, fw, sizeof(*fw));
    }
    if (!table[1] && out->Firmware.Boot.Sensor) ReadFan(out);
    // Keep the physical I2C address private to the kernel.
    out->Firmware.Boot.Sensor = !!out->Firmware.Boot.Sensor;
    if (cpu == 8 || cpu == 12 || cpu == 0x800c) {
        READ_SPR(1017, out->L2Control);
        if (!table[1] && out->Firmware.Boot.Magic == MAC_BOOT_MAGIC) out->Temperature = Temperature();
    }
}

static NTSTATUS Dispatch(PDEVICE_OBJECT device, PIRP irp) {
    PIO_STACK_LOCATION sp = IoGetCurrentIrpStackLocation(irp);
    NTSTATUS status = STATUS_SUCCESS;
    irp->IoStatus.Information = 0;
    if (sp->MajorFunction == IRP_MJ_DEVICE_CONTROL) {
        if (sp->Parameters.DeviceIoControl.IoControlCode != MAC_QUERY)
            status = STATUS_INVALID_DEVICE_REQUEST;
        else if (sp->Parameters.DeviceIoControl.OutputBufferLength < sizeof(MAC_INFO))
            status = STATUS_BUFFER_TOO_SMALL;
        else {
            Query(irp->AssociatedIrp.SystemBuffer);
            irp->IoStatus.Information = sizeof(MAC_INFO);
        }
    }
    irp->IoStatus.Status = status;
    IoCompleteRequest(irp, IO_NO_INCREMENT);
    return status;
}

static VOID Unload(PDRIVER_OBJECT driver) {
    IoDeleteSymbolicLink(&link);
    IoDeleteDevice(driver->DeviceObject);
}

NTSTATUS DriverEntry(PDRIVER_OBJECT driver, PUNICODE_STRING path) {
    UNICODE_STRING name;
    PDEVICE_OBJECT device;
    NTSTATUS status;
    RtlInitUnicodeString(&name, L"\\Device\\MacInfo");
    RtlInitUnicodeString(&link, L"\\DosDevices\\MacInfo");
    driver->DriverUnload = Unload;
    driver->MajorFunction[IRP_MJ_CREATE] = Dispatch;
    driver->MajorFunction[IRP_MJ_CLOSE] = Dispatch;
    driver->MajorFunction[IRP_MJ_DEVICE_CONTROL] = Dispatch;
    status = IoCreateDevice(driver, 0, &name, FILE_DEVICE_UNKNOWN, 0, FALSE, &device);
    if (!NT_SUCCESS(status)) return status;
    status = IoCreateSymbolicLink(&link, &name);
    if (!NT_SUCCESS(status)) IoDeleteDevice(device);
    return status;
}
