// Read-only floppy ramdisk exposing ARC firmware's drivers.img to NT4 text setup.
// Allows macusb.sys to replace usbadb.sys cleanly on no-ADB Mac99 systems.
#define DEVL 1
#include <ntddk.h>
#include <ntdddisk.h>
#include <stdio.h>
#include "ramdisk.h"

#define ARC_RUNTIME_BLOCK   (*(PVOID **)(0x8000403C))
#define ARC_RUNTIME_RAMDISK 3

typedef struct _ARC_RAMDISK_DESC {
    ULONG ControllerKey;
    ULONG PointerArc;
    ULONG Length;
} ARC_RAMDISK_DESC, *PARC_RAMDISK_DESC;

PDEVICE_OBJECT RamdiskDeviceObject = NULL;
static PUCHAR s_RamdiskBase = NULL;
static ULONG s_RamdiskLength = 0;

NTSTATUS RamdiskRead(PDEVICE_OBJECT Device, PIRP Irp) {
    PIO_STACK_LOCATION stack = IoGetCurrentIrpStackLocation(Irp);
    ULONG length = stack->Parameters.Read.Length;
    LARGE_INTEGER offset = stack->Parameters.Read.ByteOffset;
    PVOID dst;

    (VOID)Device;
    Irp->IoStatus.Information = 0;

    if (s_RamdiskBase == NULL || s_RamdiskLength == 0) {
        Irp->IoStatus.Status = STATUS_NO_MEDIA_IN_DEVICE;
        IoCompleteRequest(Irp, IO_NO_INCREMENT);
        return STATUS_NO_MEDIA_IN_DEVICE;
    }

    if (offset.QuadPart < 0 || (ULONGLONG)offset.QuadPart > (ULONGLONG)s_RamdiskLength) {
        Irp->IoStatus.Status = STATUS_INVALID_PARAMETER;
        IoCompleteRequest(Irp, IO_NO_INCREMENT);
        return STATUS_INVALID_PARAMETER;
    }

    if ((ULONGLONG)offset.QuadPart + (ULONGLONG)length > (ULONGLONG)s_RamdiskLength) {
        length = s_RamdiskLength - offset.LowPart;
    }

    if (length > 0) {
        if (Irp->MdlAddress == NULL) {
            Irp->IoStatus.Status = STATUS_INVALID_PARAMETER;
            IoCompleteRequest(Irp, IO_NO_INCREMENT);
            return STATUS_INVALID_PARAMETER;
        }
        dst = MmGetSystemAddressForMdl(Irp->MdlAddress);
        if (dst == NULL) {
            Irp->IoStatus.Status = STATUS_INSUFFICIENT_RESOURCES;
            IoCompleteRequest(Irp, IO_NO_INCREMENT);
            return STATUS_INSUFFICIENT_RESOURCES;
        }
        RtlCopyMemory(dst, s_RamdiskBase + offset.LowPart, length);
        // CPU copy: flush it for any code page, same as the USB disk path
        KeFlushIoBuffers(Irp->MdlAddress, TRUE, FALSE);
    }

    Irp->IoStatus.Information = length;
    Irp->IoStatus.Status = STATUS_SUCCESS;
    IoCompleteRequest(Irp, IO_DISK_INCREMENT);
    return STATUS_SUCCESS;
}

NTSTATUS RamdiskWrite(PDEVICE_OBJECT Device, PIRP Irp) {
    (VOID)Device;
    Irp->IoStatus.Information = 0;
    Irp->IoStatus.Status = STATUS_MEDIA_WRITE_PROTECTED;
    IoCompleteRequest(Irp, IO_NO_INCREMENT);
    return STATUS_MEDIA_WRITE_PROTECTED;
}

NTSTATUS RamdiskIoctl(PDEVICE_OBJECT Device, PIRP Irp) {
    PIO_STACK_LOCATION stack = IoGetCurrentIrpStackLocation(Irp);
    ULONG code = stack->Parameters.DeviceIoControl.IoControlCode;
    ULONG outLen = stack->Parameters.DeviceIoControl.OutputBufferLength;
    NTSTATUS status = STATUS_INVALID_DEVICE_REQUEST;

    (VOID)Device;
    Irp->IoStatus.Information = 0;

    switch (code) {
    case IOCTL_DISK_CHECK_VERIFY:
        status = STATUS_SUCCESS;
        break;

    case IOCTL_DISK_IS_WRITABLE:
    case IOCTL_DISK_FORMAT_TRACKS:
    case IOCTL_DISK_FORMAT_TRACKS_EX:
        status = STATUS_MEDIA_WRITE_PROTECTED;
        break;

    case IOCTL_DISK_GET_DRIVE_GEOMETRY:
    case IOCTL_DISK_GET_MEDIA_TYPES:
        if (outLen < sizeof(DISK_GEOMETRY)) {
            status = STATUS_BUFFER_TOO_SMALL;
            break;
        }
        {
            PDISK_GEOMETRY geo = (PDISK_GEOMETRY)Irp->AssociatedIrp.SystemBuffer;
            RtlZeroMemory(geo, sizeof(*geo));
            geo->BytesPerSector = 512;
            geo->SectorsPerTrack = 18;
            geo->TracksPerCylinder = 2;
            geo->Cylinders.QuadPart = s_RamdiskLength / (512u * 18u * 2u);
            if (geo->Cylinders.QuadPart == 0) {
                geo->Cylinders.QuadPart = 1;
            }
            geo->MediaType = (s_RamdiskLength == 1474560u) ? F3_1Pt44_512 : F3_20Pt8_512;
            Irp->IoStatus.Information = sizeof(DISK_GEOMETRY);
            status = STATUS_SUCCESS;
        }
        break;

    case IOCTL_DISK_VERIFY:
        status = STATUS_SUCCESS;
        break;

    default:
        status = STATUS_INVALID_DEVICE_REQUEST;
        break;
    }

    Irp->IoStatus.Status = status;
    IoCompleteRequest(Irp, IO_NO_INCREMENT);
    return status;
}

NTSTATUS RamdiskInit(PDRIVER_OBJECT Driver) {
    PVOID *rtBlock = ARC_RUNTIME_BLOCK;
    PARC_RAMDISK_DESC desc;
    PHYSICAL_ADDRESS phys;
    PCONFIGURATION_INFORMATION cfgInfo;
    ULONG floppyNum;
    CHAR ntName[64], arcName[96];
    STRING ntNameStr, arcNameStr;
    UNICODE_STRING ntNameUs, arcNameUs;
    NTSTATUS status;

    if (rtBlock == NULL) {
        return STATUS_SUCCESS;
    }
    desc = (PARC_RAMDISK_DESC)rtBlock[ARC_RUNTIME_RAMDISK];
    if (desc == NULL || desc->PointerArc == 0 || desc->Length < 512u) {
        return STATUS_SUCCESS;
    }

    cfgInfo = IoGetConfigurationInformation();
    floppyNum = cfgInfo->FloppyCount;
    if (floppyNum > 0) {
        // Another driver (e.g. usbadb.sys) already registered the ramdisk floppy.
        DbgPrint("[macusb] floppy already present (FloppyCount=%u), skipping ramdisk\n", floppyNum);
        return STATUS_SUCCESS;
    }

    phys.QuadPart = (ULONGLONG)(desc->PointerArc & ~0x80000000u);
    s_RamdiskBase = (PUCHAR)MmMapIoSpace(phys, desc->Length, MmCached);
    if (s_RamdiskBase == NULL) {
        DbgPrint("[macusb] ramdisk MmMapIoSpace failed (phys=%08x len=%u)\n",
            phys.LowPart, desc->Length);
        return STATUS_INSUFFICIENT_RESOURCES;
    }
    s_RamdiskLength = desc->Length;

    _snprintf(ntName, sizeof(ntName), "\\Device\\Floppy%u", floppyNum);
    RtlInitString(&ntNameStr, ntName);
    status = RtlAnsiStringToUnicodeString(&ntNameUs, &ntNameStr, TRUE);
    if (!NT_SUCCESS(status)) {
        MmUnmapIoSpace(s_RamdiskBase, s_RamdiskLength);
        s_RamdiskBase = NULL;
        s_RamdiskLength = 0;
        return status;
    }

    status = IoCreateDevice(
        Driver,
        0,
        &ntNameUs,
        FILE_DEVICE_DISK,
        FILE_FLOPPY_DISKETTE | FILE_REMOVABLE_MEDIA | FILE_READ_ONLY_DEVICE,
        FALSE,
        &RamdiskDeviceObject
        );
    if (!NT_SUCCESS(status)) {
        DbgPrint("[macusb] ramdisk IoCreateDevice(%s) failed (%08x)\n", ntName, status);
        RtlFreeUnicodeString(&ntNameUs);
        MmUnmapIoSpace(s_RamdiskBase, s_RamdiskLength);
        s_RamdiskBase = NULL;
        s_RamdiskLength = 0;
        return status;
    }

    RamdiskDeviceObject->Flags |= DO_DIRECT_IO;
    RamdiskDeviceObject->AlignmentRequirement = FILE_BYTE_ALIGNMENT;
    cfgInfo->FloppyCount++;

    _snprintf(arcName, sizeof(arcName), "\\ArcName\\multi(%u)disk(0)fdisk(0)", desc->ControllerKey);
    RtlInitString(&arcNameStr, arcName);
    if (NT_SUCCESS(RtlAnsiStringToUnicodeString(&arcNameUs, &arcNameStr, TRUE))) {
        IoAssignArcName(&arcNameUs, &ntNameUs);
        RtlFreeUnicodeString(&arcNameUs);
    }

    DbgPrint("[macusb] ramdisk %s -> %s (phys=%08x len=%u)\n",
        ntName, arcName, phys.LowPart, s_RamdiskLength);
    RtlFreeUnicodeString(&ntNameUs);
    return STATUS_SUCCESS;
}

VOID RamdiskShutdown(VOID) {
    if (RamdiskDeviceObject != NULL) {
        IoDeleteDevice(RamdiskDeviceObject);
        RamdiskDeviceObject = NULL;
    }
    if (s_RamdiskBase != NULL) {
        MmUnmapIoSpace(s_RamdiskBase, s_RamdiskLength);
        s_RamdiskBase = NULL;
        s_RamdiskLength = 0;
    }
}
