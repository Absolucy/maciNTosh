// ARC firmware reentry (reboot/shutdown) and on-disk NVRAM environment variables.
#include "halp.h"
#include "arccodes.h"
#include <stdio.h>
#include <string.h>

#define ARC_ENV_VARS_SIZE       1024u
#define ARC_ENV_MAX_VALUE_SIZE  256u
#define REPART_SECTOR_SIZE      0x200u
// Matches arcunin/source/arcfs.h REPART_APM_PART7_START (1345 sectors = 0xA8200).
#define REPART_APM_PART7_START  1345u

static UCHAR s_EnvArea[ARC_ENV_VARS_SIZE] = { 0 };
static PDEVICE_OBJECT s_NvDevice = NULL;
static ARC_STATUS s_NvInitError = ESUCCESS;
static ULONG s_EnvOffset = 0;

typedef struct _DISK_IO_WORK {
    WORK_QUEUE_ITEM WorkItem;
    PDEVICE_OBJECT  DeviceObject;
    ULONG           MajorFunction;
    PVOID           Buffer;
    ULONG           Length;
    LARGE_INTEGER   StartingOffset;
    KEVENT          IoEvent;
    IO_STATUS_BLOCK IoStatus;
    KEVENT          DoneEvent;
    NTSTATUS        FinalStatus;
} DISK_IO_WORK, *PDISK_IO_WORK;

NTHALAPI VOID HalReturnToFirmware(IN FIRMWARE_REENTRY Routine) {
    switch (Routine) {
    case HalHaltRoutine:
    case HalPowerDownRoutine:
        HalpPxiPowerOffSystem(FALSE);
        break;
    case HalRestartRoutine:
    case HalRebootRoutine:
    case HalInteractiveModeRoutine:
    default:
        HalpPxiPowerOffSystem(TRUE);
        break;
    }
    while (1) { }
}

static VOID NvpDiskWorkRoutine(PVOID Context) {
    PDISK_IO_WORK work = (PDISK_IO_WORK)Context;
    PIRP irp;
    NTSTATUS status;

    KeInitializeEvent(&work->IoEvent, NotificationEvent, FALSE);
    irp = IoBuildSynchronousFsdRequest(
        work->MajorFunction,
        work->DeviceObject,
        work->Buffer,
        work->Length,
        &work->StartingOffset,
        &work->IoEvent,
        &work->IoStatus
        );
    if (irp == NULL) {
        work->FinalStatus = STATUS_INSUFFICIENT_RESOURCES;
    } else {
        status = IoCallDriver(work->DeviceObject, irp);
        if (status == STATUS_PENDING) {
            KeWaitForSingleObject(&work->IoEvent, Executive, KernelMode, FALSE, NULL);
            status = work->IoStatus.Status;
        }
        work->FinalStatus = status;
    }

    ObDereferenceObject(work->DeviceObject);
    KeSetEvent(&work->DoneEvent, 0, FALSE);
}

static NTSTATUS NvpDiskIo(
    PDEVICE_OBJECT DeviceObject,
    ULONG MajorFunction,
    PVOID Buffer,
    ULONG Length,
    PLARGE_INTEGER Offset,
    PULONG Transferred
    )
{
    PDISK_IO_WORK work = (PDISK_IO_WORK)ExAllocatePool(NonPagedPool, sizeof(DISK_IO_WORK));
    NTSTATUS status;

    if (work == NULL) {
        return STATUS_INSUFFICIENT_RESOURCES;
    }
    RtlZeroMemory(work, sizeof(*work));
    KeInitializeEvent(&work->DoneEvent, NotificationEvent, FALSE);
    work->DeviceObject = DeviceObject;
    work->MajorFunction = MajorFunction;
    work->Buffer = Buffer;
    work->Length = Length;
    work->StartingOffset = *Offset;

    ExInitializeWorkItem(&work->WorkItem, NvpDiskWorkRoutine, work);
    ObReferenceObject(DeviceObject);
    ExQueueWorkItem(&work->WorkItem, CriticalWorkQueue);

    KeWaitForSingleObject(&work->DoneEvent, Executive, KernelMode, FALSE, NULL);
    status = work->FinalStatus;
    if (NT_SUCCESS(status) && Transferred != NULL) {
        *Transferred = work->IoStatus.Information;
    }
    ExFreePool(work);
    return status;
}

static NTSTATUS NvpTryDisk(ULONG DiskIndex) {
    CHAR ntName[128];
    STRING ansiStr;
    UNICODE_STRING uniStr;
    PFILE_OBJECT fileObj = NULL;
    PDEVICE_OBJECT devObj = NULL;
    UCHAR sector[REPART_SECTOR_SIZE];
    LARGE_INTEGER offset;
    ULONG xfer = 0;
    NTSTATUS status;

    _snprintf(ntName, sizeof(ntName), "\\Device\\Harddisk%u\\Partition0", DiskIndex);
    RtlInitString(&ansiStr, ntName);
    status = RtlAnsiStringToUnicodeString(&uniStr, &ansiStr, TRUE);
    if (!NT_SUCCESS(status)) {
        return status;
    }

    status = IoGetDeviceObjectPointer(&uniStr, FILE_READ_DATA | FILE_WRITE_DATA, &fileObj, &devObj);
    RtlFreeUnicodeString(&uniStr);
    if (!NT_SUCCESS(status)) {
        return status;
    }

    offset.QuadPart = 0;
    status = NvpDiskIo(devObj, IRP_MJ_READ, sector, sizeof(sector), &offset, &xfer);
    if (!NT_SUCCESS(status) || xfer != sizeof(sector)) {
        ObDereferenceObject(fileObj);
        return STATUS_IO_DEVICE_ERROR;
    }

    // Match arcunin's APM+MBR hybrid partition layout.
    if (sector[0x1FE] != 0x55 || sector[0x1FF] != 0xAA ||
        sector[0x1BE + 4] != 0x41 ||
        (sector[0x1DE + 4] != 0x0E && sector[0x1DE + 4] != 0x06) ||
        sector[0x1EE + 4] != 0xEE || sector[0x1EE + 0] != 0x7F) {
        ObDereferenceObject(fileObj);
        return STATUS_UNSUCCESSFUL;
    }

    offset.QuadPart = (LONGLONG)(REPART_APM_PART7_START * REPART_SECTOR_SIZE);
    status = NvpDiskIo(devObj, IRP_MJ_READ, s_EnvArea, sizeof(s_EnvArea), &offset, &xfer);
    if (!NT_SUCCESS(status) || xfer != sizeof(s_EnvArea)) {
        RtlZeroMemory(s_EnvArea, sizeof(s_EnvArea));
        ObDereferenceObject(fileObj);
        return STATUS_IO_DEVICE_ERROR;
    }

    // Keep fileObj referenced so the raw disk device stays alive.
    s_NvDevice = devObj;
    s_EnvOffset = REPART_APM_PART7_START * REPART_SECTOR_SIZE;
    return STATUS_SUCCESS;
}

ARC_STATUS NvpInitNvram(VOID) {
    ULONG diskCount, i;

    if (s_NvDevice != NULL) {
        return ESUCCESS;
    }
    if (s_NvInitError != ESUCCESS) {
        return s_NvInitError;
    }

    diskCount = IoGetConfigurationInformation()->DiskCount;
    for (i = 0; i < diskCount; i++) {
        if (NT_SUCCESS(NvpTryDisk(i))) {
            return ESUCCESS;
        }
    }

    s_NvInitError = ENODEV;
    return s_NvInitError;
}

static ARC_STATUS NvpFindVar(PCHAR Variable, PULONG OffsetKey, PULONG OffsetValue) {
    ULONG idx = 0;

    if (Variable == NULL || *Variable == 0) {
        return ENOENT;
    }

    while (idx < ARC_ENV_VARS_SIZE && s_EnvArea[idx] != 0) {
        PCHAR s = Variable;
        ULONG start = idx;

        while (idx < ARC_ENV_VARS_SIZE && *s != 0) {
            CHAR c = *s;
            if (c >= 'a' && c <= 'z') {
                c = (CHAR)(c - ('a' - 'A'));
            }
            if ((CHAR)s_EnvArea[idx] != c) {
                break;
            }
            idx++;
            s++;
        }

        if (*s == 0 && idx < ARC_ENV_VARS_SIZE && s_EnvArea[idx] == '=') {
            *OffsetKey = start;
            *OffsetValue = idx + 1u;
            return ESUCCESS;
        }

        while (idx < ARC_ENV_VARS_SIZE && s_EnvArea[idx] != 0) {
            idx++;
        }
        idx++;
    }

    return ENOENT;
}

NTHALAPI ARC_STATUS HalGetEnvironmentVariable(
    IN PCHAR Variable,
    IN USHORT Length,
    OUT PCHAR Buffer
    )
{
    ARC_STATUS st;
    ULONG keyOff, valOff, i;

    if (Buffer == NULL || Length == 0) {
        return EINVAL;
    }
    st = NvpInitNvram();
    if (st != ESUCCESS) {
        return st;
    }

    st = NvpFindVar(Variable, &keyOff, &valOff);
    if (st != ESUCCESS) {
        return st;
    }

    for (i = 0; i < (ULONG)(Length - 1u) && (valOff + i) < ARC_ENV_VARS_SIZE; i++) {
        CHAR ch = (CHAR)s_EnvArea[valOff + i];
        Buffer[i] = ch;
        if (ch == 0) {
            return ESUCCESS;
        }
    }
    Buffer[Length - 1u] = 0;
    return E2BIG;
}

NTHALAPI ARC_STATUS HalSetEnvironmentVariable(
    IN PCHAR Variable,
    IN PCHAR Value
    )
{
    ARC_STATUS st;
    ULONG keyOff, valOff, endOff, tailOff;
    ULONG keyLen, valLen, entryLen;
    LARGE_INTEGER offset;
    ULONG xfer = 0;

    if (Variable == NULL || *Variable == 0) {
        return EINVAL;
    }
    st = NvpInitNvram();
    if (st != ESUCCESS) {
        return st;
    }

    // Find current end of packed environment strings (double-NUL terminated).
    endOff = 0;
    while (endOff < ARC_ENV_VARS_SIZE && s_EnvArea[endOff] != 0) {
        while (endOff < ARC_ENV_VARS_SIZE && s_EnvArea[endOff] != 0) {
            endOff++;
        }
        endOff++;
    }

    // Delete existing entry if present.
    if (NvpFindVar(Variable, &keyOff, &valOff) == ESUCCESS) {
        tailOff = valOff;
        while (tailOff < ARC_ENV_VARS_SIZE && s_EnvArea[tailOff] != 0) {
            tailOff++;
        }
        if (tailOff < ARC_ENV_VARS_SIZE) {
            tailOff++;
        }
        if (tailOff <= endOff) {
            ULONG moveLen = endOff - tailOff;
            if (moveLen > 0) {
                RtlMoveMemory(&s_EnvArea[keyOff], &s_EnvArea[tailOff], moveLen);
            }
            endOff -= (tailOff - keyOff);
            RtlZeroMemory(&s_EnvArea[endOff], ARC_ENV_VARS_SIZE - endOff);
        }
    }

    // Append new "KEY=Value\0" if Value is non-empty.
    if (Value != NULL && *Value != 0) {
        ULONG i;
        keyLen = strlen(Variable);
        valLen = strlen(Value);
        entryLen = keyLen + 1u + valLen + 1u;
        if (endOff + entryLen + 1u > ARC_ENV_VARS_SIZE) {
            return ENOSPC;
        }
        for (i = 0; i < keyLen; i++) {
            CHAR c = Variable[i];
            if (c >= 'a' && c <= 'z') {
                c = (CHAR)(c - ('a' - 'A'));
            }
            s_EnvArea[endOff++] = (UCHAR)c;
        }
        s_EnvArea[endOff++] = '=';
        RtlMoveMemory(&s_EnvArea[endOff], Value, valLen);
        endOff += valLen;
        s_EnvArea[endOff++] = 0;
        s_EnvArea[endOff] = 0;
    }

    offset.QuadPart = (LONGLONG)s_EnvOffset;
    if (!NT_SUCCESS(NvpDiskIo(s_NvDevice, IRP_MJ_WRITE, s_EnvArea, sizeof(s_EnvArea), &offset, &xfer)) ||
        xfer != sizeof(s_EnvArea)) {
        return EIO;
    }

    return ESUCCESS;
}
