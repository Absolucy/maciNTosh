// USB Bulk-Only Mass Storage (BOT) block device driver for Mac99 NT4.
// Exposes 512-byte USB flash drives/disks (\Device\HarddiskN\PartitionM) and
// 2048-byte USB optical drives (\Device\CdRomN + \ArcName\scsi(0)cdrom(...)fdisk(0)).
#define DEVL 1
#include <ntddk.h>
#include <ntdddisk.h>
#include <ntddcdrm.h>
#include <stdio.h>
#include "usbms.h"
#include "ramdisk.h"

#define SIGNATURE_USBMS_DISK    0x4B534455u // 'UDSK'
#define SIGNATURE_USBMS_PART    0x54525055u // 'UPRT'

#define CBW_SIGNATURE           0x43425355u // "USBC"
#define CSW_SIGNATURE           0x53425355u // "USBS"
#define CBW_FLAG_IN             0x80u
#define CBW_FLAG_OUT            0x00u

#define USBMS_REQ_GET_MAX_LUN   0xFEu
#define USBMS_REQ_RESET         0xFFu

#define SCSI_TEST_UNIT_READY    0x00u
#define SCSI_REQUEST_SENSE      0x03u
#define SCSI_INQUIRY            0x12u
#define SCSI_READ_CAPACITY      0x25u
#define SCSI_READ_10            0x28u
#define SCSI_WRITE_10           0x2Au

#define SCSI_SENSE_NOT_READY    0x02u
#define SCSI_SENSE_UNIT_ATTN    0x06u

#define USBMS_MAX_DEVICES       8
#define USBMS_MAX_DISKS         16
#define USBMS_MAX_PARTITIONS    16
#define USBMS_MAX_SCSI_BYTES    32768u

#define CBW_SIZE                31u
#define CSW_SIZE                13u

// Natural alignment keeps both structs 4-byte aligned on PPC (avoiding unaligned
// lwz under MSR_LE=1) while matching the exact 31-byte CBW / 13-byte CSW wire layout.
typedef struct _USBMS_CBW {
    ULONG Signature;
    ULONG Tag;
    ULONG DataTransferLength;
    UCHAR Flags;
    UCHAR Lun;
    UCHAR CbLength;
    UCHAR Cb[16];
} USBMS_CBW;

typedef struct _USBMS_CSW {
    ULONG Signature;
    ULONG Tag;
    ULONG DataResidue;
    UCHAR Status;
} USBMS_CSW;

typedef char UsbMsCheckCbwLayout[(__builtin_offsetof(USBMS_CBW, Cb) == 15) ? 1 : -1];
typedef char UsbMsCheckCswLayout[(__builtin_offsetof(USBMS_CSW, Status) == 12) ? 1 : -1];

typedef struct _USBMS_TARGET {
    BOOLEAN InUse;
    volatile BOOLEAN Detached;
    ULONG Generation;
    PUSB_DEVICE UsbDev;
    UCHAR InterfaceNumber;
    UCHAR BulkInEp;
    USHORT BulkInMps;
    UCHAR BulkOutEp;
    USHORT BulkOutMps;
    UCHAR ToggleIn;
    UCHAR ToggleOut;
    ULONG NextTag;
    ULONG DeferredLunMask;
    KMUTEX TargetMutex;
} USBMS_TARGET, *PUSBMS_TARGET;

typedef struct _USBMS_DISK_EXT USBMS_DISK_EXT, *PUSBMS_DISK_EXT;

typedef struct _USBMS_PART_EXT {
    ULONG Signature;
    PDEVICE_OBJECT DeviceObject;
    PUSBMS_DISK_EXT Disk;
    LARGE_INTEGER StartingOffset;
    LARGE_INTEGER PartitionLength;
    ULONG HiddenSectors;
    ULONG PartitionNumber;
    UCHAR PartitionType;
    BOOLEAN RecognizedPartition;
    volatile BOOLEAN Active;
    BOOLEAN AssignedAtBoot;
    CHAR DriveLetter;
    CHAR NtDeviceName[96];
} USBMS_PART_EXT, *PUSBMS_PART_EXT;

struct _USBMS_DISK_EXT {
    ULONG Signature;
    // Offset +4 holds a valid PDEVICE_OBJECT for NT4 changer.sys compatibility.
    PDEVICE_OBJECT DeviceObject;
    PUSBMS_TARGET Target;
    ULONG TargetGeneration;
    UCHAR Lun;
    BOOLEAN IsCdRom;
    BOOLEAN WriteProtected;
    volatile BOOLEAN MediaPresent;
    volatile ULONG MediaChangeCount;
    BOOLEAN AssignedAtBoot;
    CHAR DriveLetter;
    CHAR NtDeviceName[96];
    ULONG DiskNumber;
    ULONG SectorSize;
    ULONG SectorShift;
    ULONG SectorCount;
    ULONG DiskSignature;
    ULONG PartitionCount;
    PUSBMS_PART_EXT Partitions[USBMS_MAX_PARTITIONS];
};

static PDRIVER_OBJECT s_DriverObject = NULL;
static USBMS_TARGET s_Targets[USBMS_MAX_DEVICES];
static PUSBMS_DISK_EXT s_Disks[USBMS_MAX_DISKS];
static ULONG s_DiskCount = 0;
static volatile BOOLEAN s_BootScanComplete = FALSE;
static PUSBMS_PART_EXT s_SetupAliasPart = NULL;

#define USBMS_SETUP_ALIAS_NAME "\\Device\\MacUsb0Partition1"

static KSPIN_LOCK s_QueueLock;
static LIST_ENTRY s_IrpQueue;
static KEVENT s_QueueEvent;
static volatile BOOLEAN s_StopWorker = FALSE;
static PVOID s_WorkerThread = NULL;

static VOID UsbMsWriteBe32(UCHAR *p, ULONG v) {
    p[0] = (UCHAR)((v >> 24) & 0xFFu);
    p[1] = (UCHAR)((v >> 16) & 0xFFu);
    p[2] = (UCHAR)((v >> 8) & 0xFFu);
    p[3] = (UCHAR)(v & 0xFFu);
}

static VOID UsbMsWriteBe16(UCHAR *p, USHORT v) {
    p[0] = (UCHAR)((v >> 8) & 0xFFu);
    p[1] = (UCHAR)(v & 0xFFu);
}

static ULONG UsbMsReadBe32(const UCHAR *p) {
    return ((ULONG)p[0] << 24) | ((ULONG)p[1] << 16) | ((ULONG)p[2] << 8) | (ULONG)p[3];
}

static NTSTATUS UsbMsClearHalt(PUSBMS_TARGET Target, UCHAR EndpointAddress) {
    UCHAR setup[8];
    if (Target->Detached || Target->UsbDev == NULL) {
        return STATUS_DEVICE_NOT_CONNECTED;
    }
    setup[0] = USB_DIR_OUT | USB_TYPE_STANDARD | USB_RECIP_ENDPOINT;
    setup[1] = USB_REQ_CLEAR_FEATURE;
    setup[2] = USB_FEAT_ENDPOINT_HALT;
    setup[3] = 0;
    setup[4] = EndpointAddress;
    setup[5] = 0;
    setup[6] = 0;
    setup[7] = 0;
    return OhciControlTransfer(
        Target->UsbDev->Controller,
        Target->UsbDev->Address,
        Target->UsbDev->LowSpeed,
        Target->UsbDev->MaxPacketSize0,
        setup, NULL, 0, FALSE, NULL
        );
}

static VOID UsbMsResetRecovery(PUSBMS_TARGET Target) {
    UCHAR setup[8];
    if (Target->Detached || Target->UsbDev == NULL) {
        return;
    }
    setup[0] = USB_DIR_OUT | USB_TYPE_CLASS | USB_RECIP_INTERFACE;
    setup[1] = USBMS_REQ_RESET;
    setup[2] = 0;
    setup[3] = 0;
    setup[4] = Target->InterfaceNumber;
    setup[5] = 0;
    setup[6] = 0;
    setup[7] = 0;
    OhciControlTransfer(
        Target->UsbDev->Controller,
        Target->UsbDev->Address,
        Target->UsbDev->LowSpeed,
        Target->UsbDev->MaxPacketSize0,
        setup, NULL, 0, FALSE, NULL
        );
    OhciSleepMs(10);
    UsbMsClearHalt(Target, Target->BulkInEp);
    UsbMsClearHalt(Target, Target->BulkOutEp);
    Target->ToggleIn = 0;
    Target->ToggleOut = 0;
}

static NTSTATUS UsbMsBotTransactionLocked(
    PUSBMS_TARGET Target,
    UCHAR Lun,
    const UCHAR *Cdb,
    UCHAR CdbLen,
    PVOID DataBuffer,
    ULONG DataLength,
    BOOLEAN DataIn,
    PULONG ActualTransferOut,
    PUCHAR CswStatusOut
    )
{
    USBMS_CBW cbw;
    USBMS_CSW csw;
    ULONG xfer = 0;
    BOOLEAN stalled = FALSE;
    NTSTATUS status;

    if (ActualTransferOut != NULL) {
        *ActualTransferOut = 0;
    }
    if (CswStatusOut != NULL) {
        *CswStatusOut = 0xFF;
    }
    if (Target->Detached || Target->UsbDev == NULL) {
        return STATUS_DEVICE_NOT_CONNECTED;
    }

    RtlZeroMemory(&cbw, sizeof(cbw));
    cbw.Signature = CBW_SIGNATURE;
    cbw.Tag = ++Target->NextTag;
    cbw.DataTransferLength = DataLength;
    cbw.Flags = DataIn ? CBW_FLAG_IN : CBW_FLAG_OUT;
    cbw.Lun = Lun & 0x0Fu;
    cbw.CbLength = (CdbLen <= 16) ? CdbLen : 16;
    RtlCopyMemory(cbw.Cb, Cdb, cbw.CbLength);

    // Phase 1: Command Block Wrapper (OUT, 31 bytes).
    status = OhciBulkTransfer(
        Target->UsbDev->Controller,
        Target->UsbDev->Address,
        Target->BulkOutEp,
        FALSE,
        Target->BulkOutMps,
        &Target->ToggleOut,
        &cbw,
        CBW_SIZE,
        &xfer,
        &stalled
        );
    if (!NT_SUCCESS(status) || xfer != CBW_SIZE) {
        DbgPrint("[macusb] USBMS CBW fail st=%08x xfer=%u stalled=%u\n", status, xfer, stalled ? 1u : 0u);
        UsbMsResetRecovery(Target);
        return STATUS_IO_DEVICE_ERROR;
    }

    // Phase 2: Optional Data stage.
    if (DataLength > 0 && DataBuffer != NULL) {
        xfer = 0;
        stalled = FALSE;
        status = OhciBulkTransfer(
            Target->UsbDev->Controller,
            Target->UsbDev->Address,
            DataIn ? Target->BulkInEp : Target->BulkOutEp,
            DataIn,
            DataIn ? Target->BulkInMps : Target->BulkOutMps,
            DataIn ? &Target->ToggleIn : &Target->ToggleOut,
            DataBuffer,
            DataLength,
            &xfer,
            &stalled
            );
        if (ActualTransferOut != NULL) {
            *ActualTransferOut = xfer;
        }
        if (stalled) {
            UsbMsClearHalt(Target, DataIn ? Target->BulkInEp : Target->BulkOutEp);
            if (DataIn) {
                Target->ToggleIn = 0;
            } else {
                Target->ToggleOut = 0;
            }
        } else if (!NT_SUCCESS(status)) {
            UsbMsResetRecovery(Target);
            return status;
        }
    }

    // Phase 3: Command Status Wrapper (IN, 13 bytes).
    RtlZeroMemory(&csw, sizeof(csw));
    xfer = 0;
    stalled = FALSE;
    status = OhciBulkTransfer(
        Target->UsbDev->Controller,
        Target->UsbDev->Address,
        Target->BulkInEp,
        TRUE,
        Target->BulkInMps,
        &Target->ToggleIn,
        &csw,
        CSW_SIZE,
        &xfer,
        &stalled
        );
    if (stalled) {
        UsbMsClearHalt(Target, Target->BulkInEp);
        Target->ToggleIn = 0;
        RtlZeroMemory(&csw, sizeof(csw));
        xfer = 0;
        stalled = FALSE;
        status = OhciBulkTransfer(
            Target->UsbDev->Controller,
            Target->UsbDev->Address,
            Target->BulkInEp,
            TRUE,
            Target->BulkInMps,
            &Target->ToggleIn,
            &csw,
            CSW_SIZE,
            &xfer,
            &stalled
            );
    }

    if (!NT_SUCCESS(status) || xfer != CSW_SIZE ||
        csw.Signature != CSW_SIGNATURE || csw.Tag != cbw.Tag) {
        DbgPrint("[macusb] USBMS CSW fail st=%08x xfer=%u sig=%08x tag=%u/%u cswSt=%u\n",
            status, xfer, csw.Signature, csw.Tag, cbw.Tag, csw.Status);
        UsbMsResetRecovery(Target);
        return STATUS_IO_DEVICE_ERROR;
    }

    if (csw.Status == 2u) {
        // Phase error requires Bulk-Only Reset Recovery.
        UsbMsResetRecovery(Target);
        return STATUS_IO_DEVICE_ERROR;
    }

    if (CswStatusOut != NULL) {
        *CswStatusOut = csw.Status;
    }
    if (ActualTransferOut != NULL && DataLength > 0 && csw.DataResidue <= DataLength) {
        ULONG computed = DataLength - csw.DataResidue;
        if (computed < *ActualTransferOut) {
            *ActualTransferOut = computed;
        }
    }
    return STATUS_SUCCESS;
}

static NTSTATUS UsbMsScsiExec(
    PUSBMS_TARGET Target,
    ULONG ExpectedGeneration,
    UCHAR Lun,
    const UCHAR *Cdb,
    UCHAR CdbLen,
    PVOID DataBuffer,
    ULONG DataLength,
    BOOLEAN DataIn,
    PULONG ActualTransferOut
    )
{
    ULONG attempt;
    NTSTATUS status = STATUS_IO_DEVICE_ERROR;

    if (Target == NULL || Target->Detached) {
        return STATUS_NO_MEDIA_IN_DEVICE;
    }

    KeWaitForSingleObject(&Target->TargetMutex, Executive, KernelMode, FALSE, NULL);

    if (Target->Detached || Target->UsbDev == NULL || Target->Generation != ExpectedGeneration) {
        KeReleaseMutex(&Target->TargetMutex, FALSE);
        return STATUS_NO_MEDIA_IN_DEVICE;
    }

    for (attempt = 0; attempt < 5; attempt++) {
        UCHAR cswStatus = 0xFF;
        status = UsbMsBotTransactionLocked(
            Target, Lun, Cdb, CdbLen, DataBuffer, DataLength, DataIn,
            ActualTransferOut, &cswStatus
            );
        if (!NT_SUCCESS(status)) {
            if (Target->Detached) {
                status = STATUS_NO_MEDIA_IN_DEVICE;
                break;
            }
            OhciSleepMs(20);
            continue;
        }
        if (cswStatus == 0u) {
            status = STATUS_SUCCESS;
            break;
        }

        // Command failed (CSW status == 1): request sense to inspect & clear UNIT_ATTENTION.
        {
            UCHAR senseCdb[6];
            UCHAR senseBuf[18];
            UCHAR senseCsw = 0xFF;
            ULONG senseGot = 0;
            UCHAR senseKey = 0, asc = 0;

            RtlZeroMemory(senseCdb, sizeof(senseCdb));
            RtlZeroMemory(senseBuf, sizeof(senseBuf));
            senseCdb[0] = SCSI_REQUEST_SENSE;
            senseCdb[4] = sizeof(senseBuf);

            if (NT_SUCCESS(UsbMsBotTransactionLocked(
                    Target, Lun, senseCdb, 6, senseBuf, sizeof(senseBuf), TRUE,
                    &senseGot, &senseCsw)) && senseCsw == 0 && senseGot >= 13) {
                senseKey = senseBuf[2] & 0x0Fu;
                asc = senseBuf[12];
            }

            if (senseKey == SCSI_SENSE_UNIT_ATTN) {
                continue;
            }
            if (senseKey == SCSI_SENSE_NOT_READY) {
                if (asc == 0x3Au) {
                    status = STATUS_NO_MEDIA_IN_DEVICE;
                    break;
                }
                OhciSleepMs(100);
                continue;
            }

            status = STATUS_IO_DEVICE_ERROR;
            break;
        }
    }

    KeReleaseMutex(&Target->TargetMutex, FALSE);
    return status;
}

static NTSTATUS UsbMsTestUnitReady(PUSBMS_TARGET Target, ULONG ExpectedGeneration, UCHAR Lun) {
    UCHAR cdb[6];
    RtlZeroMemory(cdb, sizeof(cdb));
    cdb[0] = SCSI_TEST_UNIT_READY;
    return UsbMsScsiExec(Target, ExpectedGeneration, Lun, cdb, 6, NULL, 0, TRUE, NULL);
}

static NTSTATUS UsbMsInquiry(PUSBMS_TARGET Target, ULONG ExpectedGeneration, UCHAR Lun, UCHAR OutBuf[36]) {
    UCHAR cdb[6];
    ULONG got = 0;
    NTSTATUS st;
    RtlZeroMemory(cdb, sizeof(cdb));
    RtlZeroMemory(OutBuf, 36);
    cdb[0] = SCSI_INQUIRY;
    cdb[4] = 36;
    st = UsbMsScsiExec(Target, ExpectedGeneration, Lun, cdb, 6, OutBuf, 36, TRUE, &got);
    if (NT_SUCCESS(st) && got < 8) {
        return STATUS_IO_DEVICE_ERROR;
    }
    return st;
}

static NTSTATUS UsbMsReadCapacity(
    PUSBMS_TARGET Target,
    ULONG ExpectedGeneration,
    UCHAR Lun,
    PULONG SectorCountOut,
    PULONG SectorSizeOut
    )
{
    UCHAR cdb[10];
    UCHAR cap[8];
    ULONG got = 0;
    NTSTATUS st;

    RtlZeroMemory(cdb, sizeof(cdb));
    RtlZeroMemory(cap, sizeof(cap));
    cdb[0] = SCSI_READ_CAPACITY;
    st = UsbMsScsiExec(Target, ExpectedGeneration, Lun, cdb, 10, cap, sizeof(cap), TRUE, &got);
    if (!NT_SUCCESS(st) || got < 8) {
        return NT_SUCCESS(st) ? STATUS_IO_DEVICE_ERROR : st;
    }
    *SectorCountOut = UsbMsReadBe32(&cap[0]) + 1u;
    *SectorSizeOut = UsbMsReadBe32(&cap[4]);
    return STATUS_SUCCESS;
}

static NTSTATUS UsbMsReadWriteBlocks(
    PUSBMS_DISK_EXT Disk,
    PUSBMS_TARGET Target,
    ULONG ExpectedGeneration,
    ULONG StartLba,
    ULONG NumBlocks,
    PVOID Buffer,
    BOOLEAN IsWrite
    )
{
    PUCHAR ptr = (PUCHAR)Buffer;
    ULONG maxBlocks = USBMS_MAX_SCSI_BYTES >> Disk->SectorShift;
    if (maxBlocks == 0) {
        maxBlocks = 1;
    }

    while (NumBlocks > 0) {
        ULONG chunkBlocks = (NumBlocks > maxBlocks) ? maxBlocks : NumBlocks;
        ULONG chunkBytes = chunkBlocks << Disk->SectorShift;
        UCHAR cdb[10];
        ULONG xfer = 0;
        NTSTATUS st;

        RtlZeroMemory(cdb, sizeof(cdb));
        cdb[0] = IsWrite ? SCSI_WRITE_10 : SCSI_READ_10;
        UsbMsWriteBe32(&cdb[2], StartLba);
        UsbMsWriteBe16(&cdb[7], (USHORT)chunkBlocks);

        st = UsbMsScsiExec(
            Target,
            ExpectedGeneration,
            Disk->Lun,
            cdb,
            10,
            ptr,
            chunkBytes,
            (BOOLEAN)(!IsWrite),
            &xfer
            );
        if (!NT_SUCCESS(st)) {
            return st;
        }
        if (xfer < chunkBytes) {
            return STATUS_IO_DEVICE_ERROR;
        }

        StartLba += chunkBlocks;
        NumBlocks -= chunkBlocks;
        ptr += chunkBytes;
    }
    return STATUS_SUCCESS;
}

static VOID UsbMsResolveExt(
    PDEVICE_OBJECT DeviceObject,
    PUSBMS_DISK_EXT *DiskOut,
    PUSBMS_PART_EXT *PartOut
    )
{
    ULONG sig = *(PULONG)DeviceObject->DeviceExtension;
    if (sig == SIGNATURE_USBMS_PART) {
        PUSBMS_PART_EXT part = (PUSBMS_PART_EXT)DeviceObject->DeviceExtension;
        *PartOut = part;
        *DiskOut = part->Disk;
    } else {
        *PartOut = NULL;
        *DiskOut = (PUSBMS_DISK_EXT)DeviceObject->DeviceExtension;
    }
}

static VOID UsbMsProcessIrp(PIRP Irp) {
    PIO_STACK_LOCATION stack = IoGetCurrentIrpStackLocation(Irp);
    PDEVICE_OBJECT devObj = stack->DeviceObject;
    PUSBMS_DISK_EXT disk = NULL;
    PUSBMS_PART_EXT part = NULL;
    PUSBMS_TARGET target = NULL;
    ULONG targetGen = 0;
    NTSTATUS status = STATUS_INVALID_DEVICE_REQUEST;
    ULONG info = 0;

    UsbMsResolveExt(devObj, &disk, &part);

    if (disk != NULL) {
        target = disk->Target;
        targetGen = disk->TargetGeneration;
    }

    if (disk == NULL || !disk->MediaPresent || target == NULL || target->Detached ||
        (part != NULL && !part->Active)) {
        if (Irp->Tail.Overlay.Thread != NULL) {
            IoSetHardErrorOrVerifyDevice(Irp, devObj);
        }
        Irp->IoStatus.Status = STATUS_NO_MEDIA_IN_DEVICE;
        Irp->IoStatus.Information = 0;
        IoCompleteRequest(Irp, IO_NO_INCREMENT);
        return;
    }

    if (stack->MajorFunction == IRP_MJ_READ || stack->MajorFunction == IRP_MJ_WRITE) {
        BOOLEAN isWrite = (BOOLEAN)(stack->MajorFunction == IRP_MJ_WRITE);
        ULONG length = isWrite ? stack->Parameters.Write.Length : stack->Parameters.Read.Length;
        LARGE_INTEGER byteOff = isWrite ? stack->Parameters.Write.ByteOffset : stack->Parameters.Read.ByteOffset;
        ULONGLONG devLimit = (part != NULL)
            ? (ULONGLONG)part->PartitionLength.QuadPart
            : ((ULONGLONG)disk->SectorCount << disk->SectorShift);
        ULONGLONG startOff = (part != NULL) ? (ULONGLONG)part->StartingOffset.QuadPart : 0ULL;

        if ((devObj->Flags & DO_VERIFY_VOLUME) &&
            !(stack->Flags & SL_OVERRIDE_VERIFY_VOLUME)) {
            if (Irp->Tail.Overlay.Thread != NULL) {
                IoSetHardErrorOrVerifyDevice(Irp, devObj);
            }
            Irp->IoStatus.Status = STATUS_VERIFY_REQUIRED;
            Irp->IoStatus.Information = 0;
            IoCompleteRequest(Irp, IO_NO_INCREMENT);
            return;
        }

        if (isWrite && (disk->WriteProtected || disk->IsCdRom)) {
            status = STATUS_MEDIA_WRITE_PROTECTED;
        } else if (length == 0) {
            status = STATUS_SUCCESS;
        } else if (byteOff.QuadPart < 0 ||
            (byteOff.LowPart & (disk->SectorSize - 1u)) != 0 ||
            (length & (disk->SectorSize - 1u)) != 0 ||
            (ULONGLONG)byteOff.QuadPart >= devLimit) {
            status = STATUS_INVALID_PARAMETER;
        } else if (Irp->MdlAddress == NULL) {
            status = STATUS_INVALID_PARAMETER;
        } else {
            PVOID sysBuf = MmGetSystemAddressForMdl(Irp->MdlAddress);
            if (sysBuf == NULL) {
                status = STATUS_INSUFFICIENT_RESOURCES;
            } else {
                ULONGLONG absOff;
                ULONG startLba, numBlocks;
                if ((ULONGLONG)byteOff.QuadPart + (ULONGLONG)length > devLimit) {
                    length = (ULONG)(devLimit - (ULONGLONG)byteOff.QuadPart);
                    length &= ~(disk->SectorSize - 1u);
                }
                absOff = startOff + (ULONGLONG)byteOff.QuadPart;
                startLba = (ULONG)(absOff >> disk->SectorShift);
                numBlocks = length >> disk->SectorShift;
                status = UsbMsReadWriteBlocks(disk, target, targetGen, startLba, numBlocks, sysBuf, isWrite);
                if (NT_SUCCESS(status)) {
                    info = length;
                    // The CPU copied this in, so it may still sit in the D-cache, and
                    // PPC I-caches don't snoop it: without this, code paged in from
                    // the stick runs as garbage on real hardware (QEMU has no caches).
                    if (!isWrite) {
                        KeFlushIoBuffers(Irp->MdlAddress, TRUE, FALSE);
                    }
                } else {
                    if (status == STATUS_NO_MEDIA_IN_DEVICE && Irp->Tail.Overlay.Thread != NULL) {
                        IoSetHardErrorOrVerifyDevice(Irp, devObj);
                    }
                    DbgPrint("[macusb] USBMS %s fail lba=%u cnt=%u st=%08x\n",
                        isWrite ? "WR" : "RD", startLba, numBlocks, status);
                }
            }
        }
        if (!NT_SUCCESS(status)) {
            DbgPrint("[macusb] USBMS IRP %s err off=%08x len=%u lim=%08x st=%08x\n",
                isWrite ? "WR" : "RD", byteOff.LowPart, length, (ULONG)devLimit, status);
        }
    } else if (stack->MajorFunction == IRP_MJ_DEVICE_CONTROL) {
        ULONG code = stack->Parameters.DeviceIoControl.IoControlCode;
        ULONG outLen = stack->Parameters.DeviceIoControl.OutputBufferLength;

        switch (code) {
        case IOCTL_DISK_CHECK_VERIFY:
        case IOCTL_CDROM_CHECK_VERIFY:
            if ((devObj->Flags & DO_VERIFY_VOLUME) &&
                !(stack->Flags & SL_OVERRIDE_VERIFY_VOLUME)) {
                if (Irp->Tail.Overlay.Thread != NULL) {
                    IoSetHardErrorOrVerifyDevice(Irp, devObj);
                }
                status = STATUS_VERIFY_REQUIRED;
                break;
            }
            status = UsbMsTestUnitReady(target, targetGen, disk->Lun);
            if (NT_SUCCESS(status) && outLen >= sizeof(ULONG) &&
                Irp->AssociatedIrp.SystemBuffer != NULL) {
                *(PULONG)Irp->AssociatedIrp.SystemBuffer = disk->MediaChangeCount;
                info = sizeof(ULONG);
            } else if (status == STATUS_NO_MEDIA_IN_DEVICE && Irp->Tail.Overlay.Thread != NULL) {
                IoSetHardErrorOrVerifyDevice(Irp, devObj);
            }
            break;

        case IOCTL_DISK_MEDIA_REMOVAL:
        case IOCTL_CDROM_MEDIA_REMOVAL:
            status = STATUS_SUCCESS;
            break;

        case IOCTL_DISK_IS_WRITABLE:
            status = (disk->WriteProtected || disk->IsCdRom)
                ? STATUS_MEDIA_WRITE_PROTECTED
                : STATUS_SUCCESS;
            break;

        case IOCTL_DISK_GET_DRIVE_GEOMETRY:
        case IOCTL_DISK_GET_MEDIA_TYPES:
        case IOCTL_CDROM_GET_DRIVE_GEOMETRY:
            if (outLen < sizeof(DISK_GEOMETRY)) {
                status = STATUS_BUFFER_TOO_SMALL;
            } else {
                PDISK_GEOMETRY geo = (PDISK_GEOMETRY)Irp->AssociatedIrp.SystemBuffer;
                ULONG spt = disk->IsCdRom ? 32u : 63u;
                ULONG heads = disk->IsCdRom ? 64u : 16u;
                ULONG cyls = disk->SectorCount / (spt * heads);
                if (cyls == 0) {
                    cyls = 1;
                }
                RtlZeroMemory(geo, sizeof(*geo));
                geo->MediaType = RemovableMedia;
                geo->BytesPerSector = disk->SectorSize;
                geo->SectorsPerTrack = spt;
                geo->TracksPerCylinder = heads;
                geo->Cylinders.QuadPart = cyls;
                info = sizeof(DISK_GEOMETRY);
                status = STATUS_SUCCESS;
            }
            break;

        case IOCTL_DISK_VERIFY:
            status = STATUS_SUCCESS;
            break;

        case IOCTL_DISK_GET_PARTITION_INFO:
            if (disk->IsCdRom) {
                status = STATUS_INVALID_DEVICE_REQUEST;
            } else if (outLen < sizeof(PARTITION_INFORMATION)) {
                status = STATUS_BUFFER_TOO_SMALL;
            } else {
                PPARTITION_INFORMATION pi = (PPARTITION_INFORMATION)Irp->AssociatedIrp.SystemBuffer;
                RtlZeroMemory(pi, sizeof(*pi));
                if (part != NULL) {
                    pi->StartingOffset = part->StartingOffset;
                    pi->PartitionLength = part->PartitionLength;
                    pi->HiddenSectors = part->HiddenSectors;
                    pi->PartitionNumber = part->PartitionNumber;
                    pi->PartitionType = part->PartitionType;
                    pi->RecognizedPartition = part->RecognizedPartition;
                } else {
                    pi->StartingOffset.QuadPart = 0;
                    pi->PartitionLength.QuadPart = (LONGLONG)((ULONGLONG)disk->SectorCount << disk->SectorShift);
                    pi->PartitionNumber = 0;
                }
                info = sizeof(PARTITION_INFORMATION);
                status = STATUS_SUCCESS;
            }
            break;

        case IOCTL_DISK_GET_DRIVE_LAYOUT:
            if (disk->IsCdRom) {
                status = STATUS_INVALID_DEVICE_REQUEST;
            } else {
                ULONG count = disk->PartitionCount;
                ULONG needed = (ULONG)__builtin_offsetof(DRIVE_LAYOUT_INFORMATION, PartitionEntry) +
                    ((count > 0 ? count : 1u) * sizeof(PARTITION_INFORMATION));
                if (outLen < needed) {
                    status = STATUS_BUFFER_TOO_SMALL;
                } else {
                    PDRIVE_LAYOUT_INFORMATION dl = (PDRIVE_LAYOUT_INFORMATION)Irp->AssociatedIrp.SystemBuffer;
                    ULONG i;
                    RtlZeroMemory(dl, needed);
                    dl->PartitionCount = count;
                    dl->Signature = disk->DiskSignature;
                    for (i = 0; i < count; i++) {
                        PUSBMS_PART_EXT pe = disk->Partitions[i];
                        if (pe != NULL) {
                            dl->PartitionEntry[i].StartingOffset = pe->StartingOffset;
                            dl->PartitionEntry[i].PartitionLength = pe->PartitionLength;
                            dl->PartitionEntry[i].HiddenSectors = pe->HiddenSectors;
                            dl->PartitionEntry[i].PartitionNumber = pe->PartitionNumber;
                            dl->PartitionEntry[i].PartitionType = pe->PartitionType;
                            dl->PartitionEntry[i].RecognizedPartition = pe->RecognizedPartition;
                        }
                    }
                    info = needed;
                    status = STATUS_SUCCESS;
                }
            }
            break;

        default:
            status = STATUS_INVALID_DEVICE_REQUEST;
            break;
        }
    }

    Irp->IoStatus.Status = status;
    Irp->IoStatus.Information = info;
    IoCompleteRequest(Irp, NT_SUCCESS(status) ? IO_DISK_INCREMENT : IO_NO_INCREMENT);
}

static VOID UsbMsWorkerThread(PVOID Context) {
    (VOID)Context;

    // Match realtime I/O priority to avoid Hc->IoMutex inversion with MacUsbPollThread.
    KeSetPriorityThread(KeGetCurrentThread(), LOW_REALTIME_PRIORITY);

    while (!s_StopWorker) {
        KeWaitForSingleObject(&s_QueueEvent, Executive, KernelMode, FALSE, NULL);
        if (s_StopWorker) {
            break;
        }

        for (;;) {
            KIRQL oldIrql;
            PLIST_ENTRY entry = NULL;

            KeAcquireSpinLock(&s_QueueLock, &oldIrql);
            if (!IsListEmpty(&s_IrpQueue)) {
                entry = RemoveHeadList(&s_IrpQueue);
            }
            KeReleaseSpinLock(&s_QueueLock, oldIrql);

            if (entry == NULL) {
                break;
            }
            UsbMsProcessIrp(CONTAINING_RECORD(entry, IRP, Tail.Overlay.ListEntry));
        }
    }

    PsTerminateSystemThread(STATUS_SUCCESS);
}

static NTSTATUS UsbMsEnqueueIrp(PIRP Irp) {
    KIRQL oldIrql;
    IoMarkIrpPending(Irp);
    KeAcquireSpinLock(&s_QueueLock, &oldIrql);
    InsertTailList(&s_IrpQueue, &Irp->Tail.Overlay.ListEntry);
    KeReleaseSpinLock(&s_QueueLock, oldIrql);
    KeSetEvent(&s_QueueEvent, IO_NO_INCREMENT, FALSE);
    return STATUS_PENDING;
}

BOOLEAN UsbMsIsDevice(PDEVICE_OBJECT DeviceObject) {
    ULONG sig;
    if (DeviceObject == NULL || DeviceObject->DeviceExtension == NULL) {
        return FALSE;
    }
    sig = *(PULONG)DeviceObject->DeviceExtension;
    return (BOOLEAN)(sig == SIGNATURE_USBMS_DISK || sig == SIGNATURE_USBMS_PART);
}

NTSTATUS UsbMsReadWrite(PDEVICE_OBJECT DeviceObject, PIRP Irp) {
    (VOID)DeviceObject;
    return UsbMsEnqueueIrp(Irp);
}

NTSTATUS UsbMsDeviceControl(PDEVICE_OBJECT DeviceObject, PIRP Irp) {
    (VOID)DeviceObject;
    return UsbMsEnqueueIrp(Irp);
}

static ULONG UsbMsLog2(ULONG Val) {
    ULONG s = 0;
    while (Val > 1u) {
        Val >>= 1;
        s++;
    }
    return s;
}

static VOID UsbMsMarkVerifyIfMounted(PDEVICE_OBJECT DevObj) {
    if (DevObj != NULL && DevObj->Vpb != NULL && (DevObj->Vpb->Flags & VPB_MOUNTED)) {
        DevObj->Flags |= DO_VERIFY_VOLUME;
    }
}

static VOID UsbMsAssignDriveLetter(const CHAR *TargetNtName, CHAR *LetterOut) {
    CHAR ch;
    STRING targetStr;
    UNICODE_STRING targetUs;

    if (LetterOut == NULL || *LetterOut != 0 || TargetNtName == NULL || TargetNtName[0] == '\0') {
        return;
    }

    RtlInitString(&targetStr, (PCSZ)TargetNtName);
    if (!NT_SUCCESS(RtlAnsiStringToUnicodeString(&targetUs, &targetStr, TRUE))) {
        return;
    }

    for (ch = 'D'; ch <= 'Z'; ch++) {
        CHAR linkName[32];
        STRING linkStr;
        UNICODE_STRING linkUs;
        NTSTATUS st;

        _snprintf(linkName, sizeof(linkName), "\\DosDevices\\%c:", ch);
        RtlInitString(&linkStr, linkName);
        if (!NT_SUCCESS(RtlAnsiStringToUnicodeString(&linkUs, &linkStr, TRUE))) {
            continue;
        }

        st = IoCreateSymbolicLink(&linkUs, &targetUs);
        RtlFreeUnicodeString(&linkUs);
        if (NT_SUCCESS(st)) {
            *LetterOut = ch;
            DbgPrint("[macusb] USBMS assigned %c: -> %s\n", ch, TargetNtName);
            break;
        }
        if (st != STATUS_OBJECT_NAME_COLLISION) {
            DbgPrint("[macusb] USBMS IoCreateSymbolicLink(%c: -> %s) fail %08x\n",
                ch, TargetNtName, st);
            break;
        }
    }

    RtlFreeUnicodeString(&targetUs);
}

static VOID UsbMsRemoveDriveLetter(CHAR *Letter) {
    CHAR linkName[32];
    STRING linkStr;
    UNICODE_STRING linkUs;

    if (Letter == NULL || *Letter == 0) {
        return;
    }

    _snprintf(linkName, sizeof(linkName), "\\DosDevices\\%c:", *Letter);
    RtlInitString(&linkStr, linkName);
    if (NT_SUCCESS(RtlAnsiStringToUnicodeString(&linkUs, &linkStr, TRUE))) {
        IoDeleteSymbolicLink(&linkUs);
        RtlFreeUnicodeString(&linkUs);
    }
    DbgPrint("[macusb] USBMS removed %c:\n", *Letter);
    *Letter = 0;
}

static VOID UsbMsClaimSetupAlias(PUSBMS_PART_EXT PartExt) {
    STRING linkStr, targetStr;
    UNICODE_STRING linkUs, targetUs;

    if (s_SetupAliasPart != NULL || PartExt == NULL || PartExt->PartitionNumber != 1) {
        return;
    }

    RtlInitString(&linkStr, USBMS_SETUP_ALIAS_NAME);
    RtlInitString(&targetStr, PartExt->NtDeviceName);
    if (!NT_SUCCESS(RtlAnsiStringToUnicodeString(&linkUs, &linkStr, TRUE))) {
        return;
    }
    if (!NT_SUCCESS(RtlAnsiStringToUnicodeString(&targetUs, &targetStr, TRUE))) {
        RtlFreeUnicodeString(&linkUs);
        return;
    }

    if (NT_SUCCESS(IoCreateSymbolicLink(&linkUs, &targetUs))) {
        s_SetupAliasPart = PartExt;
        DbgPrint("[macusb] USBMS alias %s -> %s\n", USBMS_SETUP_ALIAS_NAME, PartExt->NtDeviceName);
    }
    RtlFreeUnicodeString(&targetUs);
    RtlFreeUnicodeString(&linkUs);
}

static VOID UsbMsReleaseSetupAlias(PUSBMS_PART_EXT PartExt) {
    STRING linkStr;
    UNICODE_STRING linkUs;

    if (s_SetupAliasPart == NULL || (PartExt != NULL && s_SetupAliasPart != PartExt)) {
        return;
    }

    RtlInitString(&linkStr, USBMS_SETUP_ALIAS_NAME);
    if (NT_SUCCESS(RtlAnsiStringToUnicodeString(&linkUs, &linkStr, TRUE))) {
        IoDeleteSymbolicLink(&linkUs);
        RtlFreeUnicodeString(&linkUs);
    }
    s_SetupAliasPart = NULL;
}

static PUSBMS_PART_EXT UsbMsEnsurePartitionDevice(PUSBMS_DISK_EXT Ext, ULONG Index) {
    CHAR ntName[96];
    STRING ntNameStr;
    UNICODE_STRING ntNameUs;
    PDEVICE_OBJECT partDev = NULL;
    PUSBMS_PART_EXT partExt;
    NTSTATUS status;

    if (Index >= USBMS_MAX_PARTITIONS) {
        return NULL;
    }
    if (Ext->Partitions[Index] != NULL) {
        return Ext->Partitions[Index];
    }

    _snprintf(ntName, sizeof(ntName), "\\Device\\Harddisk%u\\Partition%u", Ext->DiskNumber, Index + 1);
    RtlInitString(&ntNameStr, ntName);
    if (!NT_SUCCESS(RtlAnsiStringToUnicodeString(&ntNameUs, &ntNameStr, TRUE))) {
        return NULL;
    }

    status = IoCreateDevice(
        s_DriverObject,
        sizeof(USBMS_PART_EXT),
        &ntNameUs,
        FILE_DEVICE_DISK,
        FILE_REMOVABLE_MEDIA,
        FALSE,
        &partDev
        );
    RtlFreeUnicodeString(&ntNameUs);
    if (!NT_SUCCESS(status)) {
        return NULL;
    }

    partDev->Flags |= DO_DIRECT_IO;
    partDev->AlignmentRequirement = FILE_BYTE_ALIGNMENT;
    partDev->StackSize = 1;

    partExt = (PUSBMS_PART_EXT)partDev->DeviceExtension;
    RtlZeroMemory(partExt, sizeof(*partExt));
    partExt->Signature = SIGNATURE_USBMS_PART;
    partExt->DeviceObject = partDev;
    partExt->Disk = Ext;
    partExt->AssignedAtBoot = (BOOLEAN)(!s_BootScanComplete);
    _snprintf(partExt->NtDeviceName, sizeof(partExt->NtDeviceName), "%s", ntName);
    partDev->Flags &= ~DO_DEVICE_INITIALIZING;

    Ext->Partitions[Index] = partExt;
    return partExt;
}

static VOID UsbMsRefreshPartitions(PUSBMS_DISK_EXT Ext) {
    PDRIVE_LAYOUT_INFORMATION layout = NULL;
    NTSTATUS status;
    ULONG newCount = 0;
    ULONG p;

    // Partition0 must stay readable while IoReadPartitionTable parses the MBR.
    Ext->DeviceObject->Flags &= ~DO_VERIFY_VOLUME;

    status = IoReadPartitionTable(Ext->DeviceObject, Ext->SectorSize, TRUE, &layout);
    if (NT_SUCCESS(status) && layout != NULL) {
        ULONG partCount = layout->PartitionCount;
        if (partCount > USBMS_MAX_PARTITIONS) {
            partCount = USBMS_MAX_PARTITIONS;
        }
        Ext->DiskSignature = layout->Signature;

        for (p = 0; p < partCount; p++) {
            PPARTITION_INFORMATION pi = &layout->PartitionEntry[p];
            PUSBMS_PART_EXT partExt = UsbMsEnsurePartitionDevice(Ext, p);
            if (partExt == NULL) {
                continue;
            }
            partExt->StartingOffset = pi->StartingOffset;
            partExt->PartitionLength = pi->PartitionLength;
            partExt->HiddenSectors = pi->HiddenSectors;
            partExt->PartitionNumber = p + 1;
            partExt->PartitionType = pi->PartitionType;
            partExt->RecognizedPartition = pi->RecognizedPartition;
            partExt->Active = TRUE;
            UsbMsMarkVerifyIfMounted(partExt->DeviceObject);

            if (partExt->PartitionNumber == 1 && partExt->RecognizedPartition &&
                partExt->PartitionLength.QuadPart > 0) {
                UsbMsClaimSetupAlias(partExt);
            }

            if (s_BootScanComplete && !partExt->AssignedAtBoot &&
                partExt->DriveLetter == 0 &&
                partExt->RecognizedPartition &&
                partExt->PartitionLength.QuadPart > 0) {
                const CHAR *target = (partExt == s_SetupAliasPart)
                    ? USBMS_SETUP_ALIAS_NAME
                    : partExt->NtDeviceName;
                UsbMsAssignDriveLetter(target, &partExt->DriveLetter);
            }

            DbgPrint("[macusb]   Partition%u: type=%02x start=%u len=%u KB\n",
                p + 1, pi->PartitionType,
                (ULONG)(pi->StartingOffset.QuadPart >> 9),
                (ULONG)(pi->PartitionLength.QuadPart >> 10));
            newCount = p + 1;
        }
        ExFreePool(layout);
    } else {
        Ext->DiskSignature = 0;
    }

    // Superfloppy fallback (no MBR): expose whole removable disk as Partition1.
    if (newCount == 0) {
        PUSBMS_PART_EXT partExt = UsbMsEnsurePartitionDevice(Ext, 0);
        if (partExt != NULL) {
            partExt->StartingOffset.QuadPart = 0;
            partExt->PartitionLength.QuadPart =
                (LONGLONG)((ULONGLONG)Ext->SectorCount << Ext->SectorShift);
            partExt->HiddenSectors = 0;
            partExt->PartitionNumber = 1;
            partExt->PartitionType = PARTITION_FAT_16;
            partExt->RecognizedPartition = TRUE;
            partExt->Active = TRUE;
            UsbMsMarkVerifyIfMounted(partExt->DeviceObject);

            UsbMsClaimSetupAlias(partExt);

            if (s_BootScanComplete && !partExt->AssignedAtBoot && partExt->DriveLetter == 0) {
                const CHAR *target = (partExt == s_SetupAliasPart)
                    ? USBMS_SETUP_ALIAS_NAME
                    : partExt->NtDeviceName;
                UsbMsAssignDriveLetter(target, &partExt->DriveLetter);
            }
            newCount = 1;
        }
    }

    // Deactivate any extra partition devices left over from a previous larger stick.
    for (p = newCount; p < USBMS_MAX_PARTITIONS; p++) {
        PUSBMS_PART_EXT oldPart = Ext->Partitions[p];
        if (oldPart != NULL) {
            oldPart->Active = FALSE;
            oldPart->PartitionLength.QuadPart = 0;
            UsbMsMarkVerifyIfMounted(oldPart->DeviceObject);
            if (oldPart->DriveLetter != 0) {
                UsbMsRemoveDriveLetter(&oldPart->DriveLetter);
            }
        }
    }

    Ext->PartitionCount = newCount;
}

static PUSBMS_DISK_EXT UsbMsFindReusableDisk(BOOLEAN IsCdRom) {
    ULONG i;
    for (i = 0; i < s_DiskCount; i++) {
        PUSBMS_DISK_EXT disk = s_Disks[i];
        if (disk != NULL && !disk->MediaPresent && disk->IsCdRom == IsCdRom) {
            return disk;
        }
    }
    return NULL;
}

static NTSTATUS UsbMsCreateLunDevice(PUSBMS_TARGET Target, UCHAR Lun) {
    UCHAR inq[36];
    ULONG sectorCount = 0, sectorSize = 0;
    UCHAR pdt;
    BOOLEAN isCdRom;
    PCONFIGURATION_INFORMATION cfgInfo;
    CHAR ntName[96];
    STRING ntNameStr;
    UNICODE_STRING ntNameUs;
    PDEVICE_OBJECT devObj = NULL;
    PUSBMS_DISK_EXT ext;
    HANDLE hDir = NULL;
    NTSTATUS status;
    ULONG turAttempt;
    ULONG gen = Target->Generation;

    status = UsbMsInquiry(Target, gen, Lun, inq);
    if (!NT_SUCCESS(status)) {
        OhciBootLog("[macusb] USBMS dev %u lun %u: INQUIRY fail %08x\r\n",
            Target->UsbDev->Address, Lun, status);
        return status;
    }
    pdt = inq[0] & 0x1Fu;

    // Hot-plugged flash drives can need a brief spin-up window right after USB reset.
    for (turAttempt = 0; turAttempt < 10; turAttempt++) {
        status = UsbMsTestUnitReady(Target, gen, Lun);
        if (NT_SUCCESS(status) || Target->Detached) {
            break;
        }
        OhciSleepMs(150);
    }
    if (!NT_SUCCESS(status)) {
        OhciBootLog("[macusb] USBMS dev %u lun %u: TUR fail %08x\r\n",
            Target->UsbDev->Address, Lun, status);
        return status;
    }

    status = UsbMsReadCapacity(Target, gen, Lun, &sectorCount, &sectorSize);
    if (!NT_SUCCESS(status) || sectorCount == 0 || (sectorSize != 512u && sectorSize != 2048u)) {
        OhciBootLog("[macusb] USBMS dev %u lun %u: cap fail %08x cnt=%u sz=%u\r\n",
            Target->UsbDev->Address, Lun, status, sectorCount, sectorSize);
        return STATUS_IO_DEVICE_ERROR;
    }

    isCdRom = (BOOLEAN)(pdt == 0x05u || sectorSize == 2048u);

    // Reuse a previously detached disk/CD-ROM device object so NT4 never orphans
    // mounted VPBs and replugging a boot-time stick keeps its original drive letter.
    ext = UsbMsFindReusableDisk(isCdRom);
    if (ext != NULL) {
        ext->Target = Target;
        ext->TargetGeneration = gen;
        ext->Lun = Lun;
        ext->WriteProtected = isCdRom;
        ext->SectorSize = sectorSize;
        ext->SectorShift = UsbMsLog2(sectorSize);
        ext->SectorCount = sectorCount;
        ext->MediaChangeCount++;
        ext->MediaPresent = TRUE;

        if (isCdRom) {
            UsbMsMarkVerifyIfMounted(ext->DeviceObject);
            if (s_BootScanComplete && !ext->AssignedAtBoot && ext->DriveLetter == 0) {
                UsbMsAssignDriveLetter(ext->NtDeviceName, &ext->DriveLetter);
            }
            DbgPrint("[macusb] USBMS reused %s (%u x %u B, gen=%u)\n",
                ext->NtDeviceName, sectorCount, sectorSize, ext->MediaChangeCount);
        } else {
            DbgPrint("[macusb] USBMS reused %s (%u MB, gen=%u)\n",
                ext->NtDeviceName, sectorCount / 2048u, ext->MediaChangeCount);
            UsbMsRefreshPartitions(ext);
        }
        return STATUS_SUCCESS;
    }

    cfgInfo = IoGetConfigurationInformation();

    if (isCdRom) {
        ULONG cdNum = cfgInfo->CdRomCount;
        _snprintf(ntName, sizeof(ntName), "\\Device\\CdRom%u", cdNum);
        RtlInitString(&ntNameStr, ntName);
        status = RtlAnsiStringToUnicodeString(&ntNameUs, &ntNameStr, TRUE);
        if (!NT_SUCCESS(status)) {
            return status;
        }

        status = IoCreateDevice(
            s_DriverObject,
            sizeof(USBMS_DISK_EXT),
            &ntNameUs,
            FILE_DEVICE_CD_ROM,
            FILE_REMOVABLE_MEDIA | FILE_READ_ONLY_DEVICE,
            FALSE,
            &devObj
            );
        if (!NT_SUCCESS(status)) {
            RtlFreeUnicodeString(&ntNameUs);
            return status;
        }

        devObj->Flags |= DO_DIRECT_IO;
        devObj->AlignmentRequirement = FILE_BYTE_ALIGNMENT;
        devObj->StackSize = 2;

        ext = (PUSBMS_DISK_EXT)devObj->DeviceExtension;
        RtlZeroMemory(ext, sizeof(*ext));
        ext->Signature = SIGNATURE_USBMS_DISK;
        ext->DeviceObject = devObj;
        ext->Target = Target;
        ext->TargetGeneration = gen;
        ext->Lun = Lun;
        ext->IsCdRom = TRUE;
        ext->WriteProtected = TRUE;
        ext->MediaPresent = TRUE;
        ext->MediaChangeCount = 1;
        ext->AssignedAtBoot = (BOOLEAN)(!s_BootScanComplete);
        _snprintf(ext->NtDeviceName, sizeof(ext->NtDeviceName), "%s", ntName);
        ext->DiskNumber = cdNum;
        ext->SectorSize = sectorSize;
        ext->SectorShift = UsbMsLog2(sectorSize);
        ext->SectorCount = sectorCount;

        devObj->Flags &= ~DO_DEVICE_INITIALIZING;
        cfgInfo->CdRomCount++;
        if (s_DiskCount < USBMS_MAX_DISKS) {
            s_Disks[s_DiskCount++] = ext;
        }

        if (!s_BootScanComplete) {
            CHAR arcName[96];
            STRING arcNameStr;
            UNICODE_STRING arcNameUs;
            _snprintf(arcName, sizeof(arcName), "\\ArcName\\multi(0)scsi(0)cdrom(%u)fdisk(0)",
                Target->UsbDev->Address);
            RtlInitString(&arcNameStr, arcName);
            if (NT_SUCCESS(RtlAnsiStringToUnicodeString(&arcNameUs, &arcNameStr, TRUE))) {
                IoAssignArcName(&arcNameUs, &ntNameUs);
                RtlFreeUnicodeString(&arcNameUs);
            }
            DbgPrint("[macusb] USBMS created %s -> %s (%u x %u B)\n",
                ntName, arcName, sectorCount, sectorSize);
        } else {
            UsbMsAssignDriveLetter(ext->NtDeviceName, &ext->DriveLetter);
            DbgPrint("[macusb] USBMS hot-plugged %s (%u x %u B)\n",
                ntName, sectorCount, sectorSize);
        }

        RtlFreeUnicodeString(&ntNameUs);
        return STATUS_SUCCESS;
    }

    // 512-byte disk / USB flash drive: \Device\HarddiskN\Partition0..M.
    if (!s_BootScanComplete && RamdiskDeviceObject == NULL) {
        // Defer boot-time 512-byte USB disks until after IoAssignDriveLetters
        // runs so the internal SSD always claims Harddisk0 / C:. Skip deferral
        // when the Setup ramdisk is loaded (text-mode Setup needs the USB stick
        // immediately to mount SetupSourceDevice and avoid STOP 0x7B).
        Target->DeferredLunMask |= (1u << Lun);
        OhciBootLog("[macusb] USBMS deferring hd lun%u\r\n", Lun);
        return STATUS_SUCCESS;
    }
    {
        ULONG diskNum = cfgInfo->DiskCount;
        OBJECT_ATTRIBUTES oa;

        _snprintf(ntName, sizeof(ntName), "\\Device\\Harddisk%u", diskNum);
        RtlInitString(&ntNameStr, ntName);
        status = RtlAnsiStringToUnicodeString(&ntNameUs, &ntNameStr, TRUE);
        if (!NT_SUCCESS(status)) {
            return status;
        }

        InitializeObjectAttributes(&oa, &ntNameUs, OBJ_CASE_INSENSITIVE | OBJ_PERMANENT, NULL, NULL);
        status = ZwCreateDirectoryObject(&hDir, DIRECTORY_ALL_ACCESS, &oa);
        RtlFreeUnicodeString(&ntNameUs);
        if (!NT_SUCCESS(status)) {
            return status;
        }

        _snprintf(ntName, sizeof(ntName), "\\Device\\Harddisk%u\\Partition0", diskNum);
        RtlInitString(&ntNameStr, ntName);
        status = RtlAnsiStringToUnicodeString(&ntNameUs, &ntNameStr, TRUE);
        if (!NT_SUCCESS(status)) {
            ZwMakeTemporaryObject(hDir);
            ZwClose(hDir);
            return status;
        }

        status = IoCreateDevice(
            s_DriverObject,
            sizeof(USBMS_DISK_EXT),
            &ntNameUs,
            FILE_DEVICE_DISK,
            FILE_REMOVABLE_MEDIA,
            FALSE,
            &devObj
            );
        RtlFreeUnicodeString(&ntNameUs);
        if (!NT_SUCCESS(status)) {
            ZwMakeTemporaryObject(hDir);
            ZwClose(hDir);
            return status;
        }

        ZwClose(hDir);
        devObj->Flags |= DO_DIRECT_IO;
        devObj->AlignmentRequirement = FILE_BYTE_ALIGNMENT;
        devObj->StackSize = 1;

        ext = (PUSBMS_DISK_EXT)devObj->DeviceExtension;
        RtlZeroMemory(ext, sizeof(*ext));
        ext->Signature = SIGNATURE_USBMS_DISK;
        ext->DeviceObject = devObj;
        ext->Target = Target;
        ext->TargetGeneration = gen;
        ext->Lun = Lun;
        ext->IsCdRom = FALSE;
        ext->WriteProtected = FALSE;
        ext->MediaPresent = TRUE;
        ext->MediaChangeCount = 1;
        ext->AssignedAtBoot = (BOOLEAN)(!s_BootScanComplete);
        _snprintf(ext->NtDeviceName, sizeof(ext->NtDeviceName), "%s", ntName);
        ext->DiskNumber = diskNum;
        ext->SectorSize = sectorSize;
        ext->SectorShift = UsbMsLog2(sectorSize);
        ext->SectorCount = sectorCount;

        devObj->Flags &= ~DO_DEVICE_INITIALIZING;
        cfgInfo->DiskCount++;
        if (s_DiskCount < USBMS_MAX_DISKS) {
            s_Disks[s_DiskCount++] = ext;
        }

        OhciBootLog("[macusb] USBMS hd%u (%u MB)\r\n",
            diskNum, sectorCount / 2048u);

        UsbMsRefreshPartitions(ext);
    }

    return STATUS_SUCCESS;
}

NTSTATUS UsbMsAttachDevice(
    PUSB_DEVICE Dev,
    UCHAR InterfaceNumber,
    UCHAR BulkInEp,
    USHORT BulkInMps,
    UCHAR BulkOutEp,
    USHORT BulkOutMps
    )
{
    PUSBMS_TARGET target = NULL;
    UCHAR setup[8];
    UCHAR maxLun = 0;
    ULONG got = 0;
    ULONG i, lun;

    if (s_DriverObject == NULL || Dev == NULL) {
        return STATUS_INVALID_PARAMETER;
    }

    for (i = 0; i < USBMS_MAX_DEVICES; i++) {
        if (!s_Targets[i].InUse) {
            target = &s_Targets[i];
            break;
        }
    }
    if (target == NULL) {
        DbgPrint("[macusb] USBMS limit reached\n");
        return STATUS_INSUFFICIENT_RESOURCES;
    }

    KeWaitForSingleObject(&target->TargetMutex, Executive, KernelMode, FALSE, NULL);
    target->InUse = TRUE;
    target->Detached = FALSE;
    target->Generation++;
    target->UsbDev = Dev;
    target->InterfaceNumber = InterfaceNumber;
    target->BulkInEp = BulkInEp;
    target->BulkInMps = (BulkInMps != 0) ? BulkInMps : 64u;
    target->BulkOutEp = BulkOutEp;
    target->BulkOutMps = (BulkOutMps != 0) ? BulkOutMps : 64u;
    target->ToggleIn = 0;
    target->ToggleOut = 0;
    target->NextTag = 0;
    target->DeferredLunMask = 0;
    KeReleaseMutex(&target->TargetMutex, FALSE);

    // Query GET_MAX_LUN (STALL is valid per BOT spec and means single LUN 0).
    setup[0] = USB_DIR_IN | USB_TYPE_CLASS | USB_RECIP_INTERFACE;
    setup[1] = USBMS_REQ_GET_MAX_LUN;
    setup[2] = 0;
    setup[3] = 0;
    setup[4] = InterfaceNumber;
    setup[5] = 0;
    setup[6] = 1;
    setup[7] = 0;
    if (!NT_SUCCESS(OhciControlTransfer(
            Dev->Controller, Dev->Address, Dev->LowSpeed, Dev->MaxPacketSize0,
            setup, &maxLun, 1, TRUE, &got)) || got < 1 || maxLun > 3u) {
        maxLun = 0;
    }

    DbgPrint("[macusb] OHCI#%u dev %u: USB Mass Storage (\"%s\", iface=%u, in=0x%02x/%u, out=0x%02x/%u, maxLun=%u)\n",
        Dev->Controller->Index, Dev->Address, Dev->Product,
        InterfaceNumber, BulkInEp, target->BulkInMps, BulkOutEp, target->BulkOutMps, maxLun);

    for (lun = 0; lun <= maxLun; lun++) {
        UsbMsCreateLunDevice(target, (UCHAR)lun);
    }

    return STATUS_SUCCESS;
}

VOID UsbMsFlushDeferredDisks(VOID) {
    ULONG i, lun;
    for (i = 0; i < USBMS_MAX_DEVICES; i++) {
        PUSBMS_TARGET target = &s_Targets[i];
        ULONG mask;
        if (!target->InUse || target->Detached || target->DeferredLunMask == 0) {
            continue;
        }
        mask = target->DeferredLunMask;
        target->DeferredLunMask = 0;
        for (lun = 0; lun < 32; lun++) {
            if ((mask & (1u << lun)) != 0) {
                UsbMsCreateLunDevice(target, (UCHAR)lun);
            }
        }
    }
}

VOID UsbMsDetachDevice(PUSB_DEVICE Dev) {
    ULONG i, d, p;
    for (i = 0; i < USBMS_MAX_DEVICES; i++) {
        if (s_Targets[i].InUse && s_Targets[i].UsbDev == Dev) {
            PUSBMS_TARGET target = &s_Targets[i];
            target->Detached = TRUE;
            KeWaitForSingleObject(&target->TargetMutex, Executive, KernelMode, FALSE, NULL);
            target->UsbDev = NULL;
            target->Generation++;
            target->DeferredLunMask = 0;

            for (d = 0; d < s_DiskCount; d++) {
                PUSBMS_DISK_EXT disk = s_Disks[d];
                if (disk == NULL || disk->Target != target) {
                    continue;
                }
                disk->MediaPresent = FALSE;
                disk->MediaChangeCount++;
                disk->Target = NULL;
                UsbMsMarkVerifyIfMounted(disk->DeviceObject);
                if (disk->IsCdRom && disk->DriveLetter != 0) {
                    UsbMsRemoveDriveLetter(&disk->DriveLetter);
                }
                for (p = 0; p < USBMS_MAX_PARTITIONS; p++) {
                    PUSBMS_PART_EXT part = disk->Partitions[p];
                    if (part != NULL) {
                        part->Active = FALSE;
                        UsbMsMarkVerifyIfMounted(part->DeviceObject);
                        if (part->DriveLetter != 0) {
                            UsbMsRemoveDriveLetter(&part->DriveLetter);
                        }
                        UsbMsReleaseSetupAlias(part);
                    }
                }
            }

            target->InUse = FALSE;
            KeReleaseMutex(&target->TargetMutex, FALSE);
            DbgPrint("[macusb] USBMS target %u detached\n", i);
        }
    }
}

VOID UsbMsSetBootScanComplete(VOID) {
    s_BootScanComplete = TRUE;
}

NTSTATUS UsbMsInit(PDRIVER_OBJECT Driver) {
    HANDLE threadHandle = NULL;
    NTSTATUS status;
    ULONG i;

    s_DriverObject = Driver;
    RtlZeroMemory(s_Targets, sizeof(s_Targets));
    RtlZeroMemory(s_Disks, sizeof(s_Disks));
    s_DiskCount = 0;
    s_BootScanComplete = FALSE;
    s_SetupAliasPart = NULL;
    for (i = 0; i < USBMS_MAX_DEVICES; i++) {
        KeInitializeMutex(&s_Targets[i].TargetMutex, 0);
    }
    KeInitializeSpinLock(&s_QueueLock);
    InitializeListHead(&s_IrpQueue);
    KeInitializeEvent(&s_QueueEvent, SynchronizationEvent, FALSE);
    s_StopWorker = FALSE;

    status = PsCreateSystemThread(
        &threadHandle,
        THREAD_ALL_ACCESS,
        NULL,
        NULL,
        NULL,
        UsbMsWorkerThread,
        NULL
        );
    if (NT_SUCCESS(status)) {
        ObReferenceObjectByHandle(
            threadHandle,
            THREAD_ALL_ACCESS,
            NULL,
            KernelMode,
            &s_WorkerThread,
            NULL
            );
        ZwClose(threadHandle);
    }
    return status;
}

VOID UsbMsShutdown(VOID) {
    ULONG i, d, p;
    for (i = 0; i < USBMS_MAX_DEVICES; i++) {
        s_Targets[i].Detached = TRUE;
    }
    for (d = 0; d < s_DiskCount; d++) {
        PUSBMS_DISK_EXT disk = s_Disks[d];
        if (disk == NULL) {
            continue;
        }
        disk->MediaPresent = FALSE;
        if (disk->DriveLetter != 0) {
            UsbMsRemoveDriveLetter(&disk->DriveLetter);
        }
        for (p = 0; p < USBMS_MAX_PARTITIONS; p++) {
            if (disk->Partitions[p] != NULL && disk->Partitions[p]->DriveLetter != 0) {
                UsbMsRemoveDriveLetter(&disk->Partitions[p]->DriveLetter);
            }
        }
    }
    UsbMsReleaseSetupAlias(NULL);
    s_StopWorker = TRUE;
    KeSetEvent(&s_QueueEvent, IO_NO_INCREMENT, FALSE);
    if (s_WorkerThread != NULL) {
        KeWaitForSingleObject(s_WorkerThread, Executive, KernelMode, FALSE, NULL);
        ObDereferenceObject(s_WorkerThread);
        s_WorkerThread = NULL;
    }
    for (;;) {
        KIRQL oldIrql;
        PLIST_ENTRY entry = NULL;
        KeAcquireSpinLock(&s_QueueLock, &oldIrql);
        if (!IsListEmpty(&s_IrpQueue)) {
            entry = RemoveHeadList(&s_IrpQueue);
        }
        KeReleaseSpinLock(&s_QueueLock, oldIrql);
        if (entry == NULL) {
            break;
        }
        {
            PIRP irp = CONTAINING_RECORD(entry, IRP, Tail.Overlay.ListEntry);
            irp->IoStatus.Status = STATUS_DEVICE_NOT_CONNECTED;
            irp->IoStatus.Information = 0;
            IoCompleteRequest(irp, IO_NO_INCREMENT);
        }
    }
}
