// DriverEntry, IRP dispatch, and IOCTL handlers for macsnd.sys (Windows NT 4.0 PPC).
#include "macsnd_sys.h"

// Supported WinMM WAVE_FORMAT_* bitmask (matches mmsystem.h).
#define MACSND_WAVE_FORMATS ( \
    0x00000001u | /* 1M08 */ 0x00000002u | /* 1S08 */ \
    0x00000004u | /* 1M16 */ 0x00000008u | /* 1S16 */ \
    0x00000010u | /* 2M08 */ 0x00000020u | /* 2S08 */ \
    0x00000040u | /* 2M16 */ 0x00000080u | /* 2S16 */ \
    0x00000100u | /* 4M08 */ 0x00000200u | /* 4S08 */ \
    0x00000400u | /* 4M16 */ 0x00000800u   /* 4S16 */ \
)

static VOID MacSndCancelWriteIrp(PDEVICE_OBJECT DeviceObject, PIRP Irp) {
    PMACSND_DEVEXT dev = (PMACSND_DEVEXT)DeviceObject->DeviceExtension;

    IoSetCancelRoutine(Irp, NULL);

    KeAcquireSpinLockAtDpcLevel(&dev->StreamLock);
    if (!IsListEmpty(&Irp->Tail.Overlay.ListEntry)) {
        RemoveEntryList(&Irp->Tail.Overlay.ListEntry);
        InitializeListHead(&Irp->Tail.Overlay.ListEntry);
    }
    KeReleaseSpinLockFromDpcLevel(&dev->StreamLock);

    IoReleaseCancelSpinLock(Irp->CancelIrql);

    Irp->IoStatus.Status = STATUS_CANCELLED;
    Irp->IoStatus.Information = 0;
    IoCompleteRequest(Irp, IO_NO_INCREMENT);
}

static NTSTATUS MacSndDispatchCreate(PDEVICE_OBJECT DeviceObject, PIRP Irp) {
    UNREFERENCED_PARAMETER(DeviceObject);
    Irp->IoStatus.Status = STATUS_SUCCESS;
    Irp->IoStatus.Information = 0;
    IoCompleteRequest(Irp, IO_NO_INCREMENT);
    return STATUS_SUCCESS;
}

static NTSTATUS MacSndDispatchCleanup(PDEVICE_OBJECT DeviceObject, PIRP Irp) {
    PMACSND_DEVEXT dev = (PMACSND_DEVEXT)DeviceObject->DeviceExtension;
    PIO_STACK_LOCATION sp = IoGetCurrentIrpStackLocation(Irp);
    LIST_ENTRY toComplete;
    KIRQL oldIrql;

    InitializeListHead(&toComplete);

    KeAcquireSpinLock(&dev->StreamLock, &oldIrql);
    if (dev->WaveOwner == sp->FileObject) {
        MacSndStreamResetLocked(dev, &toComplete);
        dev->WaveOwner = NULL;
    }
    KeReleaseSpinLock(&dev->StreamLock, oldIrql);

    MacSndCompleteIrpList(&toComplete, STATUS_CANCELLED, TRUE);

    Irp->IoStatus.Status = STATUS_SUCCESS;
    Irp->IoStatus.Information = 0;
    IoCompleteRequest(Irp, IO_NO_INCREMENT);
    return STATUS_SUCCESS;
}

static NTSTATUS MacSndDispatchClose(PDEVICE_OBJECT DeviceObject, PIRP Irp) {
    UNREFERENCED_PARAMETER(DeviceObject);
    Irp->IoStatus.Status = STATUS_SUCCESS;
    Irp->IoStatus.Information = 0;
    IoCompleteRequest(Irp, IO_NO_INCREMENT);
    return STATUS_SUCCESS;
}

static NTSTATUS MacSndDispatchWrite(PDEVICE_OBJECT DeviceObject, PIRP Irp) {
    PMACSND_DEVEXT dev = (PMACSND_DEVEXT)DeviceObject->DeviceExtension;
    PIO_STACK_LOCATION sp = IoGetCurrentIrpStackLocation(Irp);
    ULONG length = sp->Parameters.Write.Length;
    LIST_ENTRY toComplete;
    KIRQL cancelIrql, oldIrql;

    if (length == 0u) {
        Irp->IoStatus.Status = STATUS_SUCCESS;
        Irp->IoStatus.Information = 0;
        IoCompleteRequest(Irp, IO_NO_INCREMENT);
        return STATUS_SUCCESS;
    }

    if (Irp->MdlAddress == NULL || MmGetSystemAddressForMdl(Irp->MdlAddress) == NULL) {
        Irp->IoStatus.Status = STATUS_INSUFFICIENT_RESOURCES;
        Irp->IoStatus.Information = 0;
        IoCompleteRequest(Irp, IO_NO_INCREMENT);
        return STATUS_INSUFFICIENT_RESOURCES;
    }

    // Lock order: CancelSpinLock -> StreamLock (matches MacSndCancelWriteIrp).
    IoAcquireCancelSpinLock(&cancelIrql);
    KeAcquireSpinLockAtDpcLevel(&dev->StreamLock);

    if (dev->WaveOwner != sp->FileObject) {
        KeReleaseSpinLockFromDpcLevel(&dev->StreamLock);
        IoReleaseCancelSpinLock(cancelIrql);
        Irp->IoStatus.Status = STATUS_INVALID_DEVICE_STATE;
        Irp->IoStatus.Information = 0;
        IoCompleteRequest(Irp, IO_NO_INCREMENT);
        return STATUS_INVALID_DEVICE_STATE;
    }

    if (Irp->Cancel) {
        KeReleaseSpinLockFromDpcLevel(&dev->StreamLock);
        IoReleaseCancelSpinLock(cancelIrql);
        Irp->IoStatus.Status = STATUS_CANCELLED;
        Irp->IoStatus.Information = 0;
        IoCompleteRequest(Irp, IO_NO_INCREMENT);
        return STATUS_CANCELLED;
    }

    IRP_CTX_OFFSET(Irp) = 0u;
    IRP_CTX_ENDSEQ(Irp) = 0u;
    IoMarkIrpPending(Irp);
    IoSetCancelRoutine(Irp, MacSndCancelWriteIrp);
    InsertTailList(&dev->PendingIrps, &Irp->Tail.Overlay.ListEntry);

    KeReleaseSpinLockFromDpcLevel(&dev->StreamLock);
    IoReleaseCancelSpinLock(cancelIrql);

    // Kick DMA fill/start outside CancelSpinLock.
    InitializeListHead(&toComplete);
    KeAcquireSpinLock(&dev->StreamLock, &oldIrql);
    MacSndStreamKickLocked(dev, &toComplete);
    KeReleaseSpinLock(&dev->StreamLock, oldIrql);

    MacSndCompleteIrpList(&toComplete, STATUS_SUCCESS, FALSE);
    return STATUS_PENDING;
}

static NTSTATUS MacSndDispatchIoctl(PDEVICE_OBJECT DeviceObject, PIRP Irp) {
    PMACSND_DEVEXT dev = (PMACSND_DEVEXT)DeviceObject->DeviceExtension;
    PIO_STACK_LOCATION sp = IoGetCurrentIrpStackLocation(Irp);
    ULONG code = sp->Parameters.DeviceIoControl.IoControlCode;
    ULONG inLen = sp->Parameters.DeviceIoControl.InputBufferLength;
    ULONG outLen = sp->Parameters.DeviceIoControl.OutputBufferLength;
    PVOID buf = Irp->AssociatedIrp.SystemBuffer;
    NTSTATUS status = STATUS_SUCCESS;
    ULONG info = 0;
    LIST_ENTRY toComplete;
    KIRQL oldIrql;

    InitializeListHead(&toComplete);

    switch (code) {
    case IOCTL_MACSND_GET_CAPS:
        if (outLen < sizeof(MACSND_CAPS)) {
            status = STATUS_BUFFER_TOO_SMALL;
        } else {
            PMACSND_CAPS caps = (PMACSND_CAPS)buf;
            KeAcquireSpinLock(&dev->StreamLock, &oldIrql);
            caps->Version = 0x0100u;
            caps->CodecRevision = dev->CodecRev;
            caps->CodecMfg = dev->CodecMfg;
            caps->IsScreamer = dev->IsScreamer ? 1u : 0u;
            caps->HeadphonePlugged = dev->HeadphonePlugged ? 1u : 0u;
            caps->Formats = MACSND_WAVE_FORMATS;
            KeReleaseSpinLock(&dev->StreamLock, oldIrql);
            info = sizeof(MACSND_CAPS);
        }
        break;

    case IOCTL_MACSND_OPEN_WAVE:
        if (inLen < sizeof(MACSND_WAVE_FORMAT)) {
            status = STATUS_BUFFER_TOO_SMALL;
        } else {
            PMACSND_WAVE_FORMAT fmt = (PMACSND_WAVE_FORMAT)buf;
            if ((fmt->Channels != 1u && fmt->Channels != 2u) ||
                (fmt->BitsPerSample != 8u && fmt->BitsPerSample != 16u) ||
                fmt->SampleRate < 4000u || fmt->SampleRate > 48000u) {
                status = STATUS_INVALID_PARAMETER;
            } else {
                KeAcquireSpinLock(&dev->StreamLock, &oldIrql);
                if (dev->WaveOwner != NULL && dev->WaveOwner != sp->FileObject) {
                    status = STATUS_DEVICE_BUSY;
                } else {
                    ULONG hwIdx = 0u;
                    ULONG hwRate = MacSndChooseHwRate(fmt->SampleRate, &hwIdx);
                    ULONG periodBytes;

                    MacSndStreamResetLocked(dev, &toComplete);
                    dev->WaveOwner = sp->FileObject;
                    dev->SrcRate = fmt->SampleRate;
                    dev->SrcChannels = fmt->Channels;
                    dev->SrcBits = fmt->BitsPerSample;
                    dev->SrcBlockAlign = fmt->Channels * (fmt->BitsPerSample / 8u);
                    dev->ResampStep = (fmt->SampleRate << 16) / hwRate;
                    dev->ResampFrac = 0u;
                    dev->HasCurSample = FALSE;

                    // Target ~23 ms per DBDMA period (<= 4096 bytes, multiple of 4).
                    if (hwRate >= 29400u) {
                        periodBytes = 4096u;
                    } else if (hwRate >= 14700u) {
                        periodBytes = 2048u;
                    } else {
                        periodBytes = 1024u;
                    }
                    dev->PeriodBytes = periodBytes;

                    // Flush AWACS/DBDMA TX FIFO at passive IRQL before changing rate (matches Linux prepare).
                    KeReleaseSpinLock(&dev->StreamLock, oldIrql);
                    MacSndDmaFlushFifoWithStop(dev);
                    KeAcquireSpinLock(&dev->StreamLock, &oldIrql);
                    if (dev->WaveOwner == sp->FileObject) {
                        MacSndHwSetRate(dev, hwIdx);
                        MacSndDmaSetupDescriptors(dev);
                    }
                }
                KeReleaseSpinLock(&dev->StreamLock, oldIrql);
            }
        }
        break;

    case IOCTL_MACSND_CLOSE_WAVE:
        KeAcquireSpinLock(&dev->StreamLock, &oldIrql);
        if (dev->WaveOwner == sp->FileObject) {
            MacSndStreamResetLocked(dev, &toComplete);
            dev->WaveOwner = NULL;
        }
        KeReleaseSpinLock(&dev->StreamLock, oldIrql);
        break;

    case IOCTL_MACSND_SET_STATE:
        if (inLen < sizeof(ULONG)) {
            status = STATUS_BUFFER_TOO_SMALL;
        } else {
            ULONG state = *(PULONG)buf;
            KeAcquireSpinLock(&dev->StreamLock, &oldIrql);
            if (dev->WaveOwner != sp->FileObject) {
                status = STATUS_INVALID_DEVICE_STATE;
            } else if (state == MACSND_STATE_PAUSE) {
                dev->Paused = TRUE;
                if (dev->DmaRunning) {
                    // Pause DBDMA in place (keep ring state intact for resume).
                    MacSndWrite32L(
                        dev,
                        dev->TxDmaBase + DBDMA_REG_CONTROL,
                        (DBDMA_PAUSE << 16) | DBDMA_PAUSE
                        );
                }
            } else if (state == MACSND_STATE_PLAY) {
                BOOLEAN wasPaused = dev->Paused;
                dev->Paused = FALSE;
                if (wasPaused && dev->DmaRunning) {
                    MacSndWrite32L(
                        dev,
                        dev->TxDmaBase + DBDMA_REG_CONTROL,
                        (DBDMA_PAUSE << 16) | 0u
                        );
                } else {
                    MacSndStreamKickLocked(dev, &toComplete);
                }
            } else if (state == MACSND_STATE_RESET) {
                MacSndStreamResetLocked(dev, &toComplete);
            } else {
                status = STATUS_INVALID_PARAMETER;
            }
            KeReleaseSpinLock(&dev->StreamLock, oldIrql);
        }
        break;

    case IOCTL_MACSND_GET_POS:
        if (outLen < sizeof(MACSND_POSITION)) {
            status = STATUS_BUFFER_TOO_SMALL;
        } else {
            PMACSND_POSITION pos = (PMACSND_POSITION)buf;
            KeAcquireSpinLock(&dev->StreamLock, &oldIrql);
            pos->BytesPlayed = dev->BytesPlayed;
            pos->SamplesPlayed = (dev->SrcBlockAlign != 0u)
                ? (dev->BytesPlayed / dev->SrcBlockAlign)
                : 0u;
            pos->IsPlaying = dev->DmaRunning ? 1u : 0u;
            pos->IsPaused = dev->Paused ? 1u : 0u;
            KeReleaseSpinLock(&dev->StreamLock, oldIrql);
            info = sizeof(MACSND_POSITION);
        }
        break;

    case IOCTL_MACSND_GET_ROUTE:
        if (outLen < sizeof(ULONG)) {
            status = STATUS_BUFFER_TOO_SMALL;
        } else {
            *(PULONG)buf = dev->OutputRoute;
            info = sizeof(ULONG);
        }
        break;

    case IOCTL_MACSND_SET_ROUTE:
        if (inLen != sizeof(ULONG) || *(PULONG)buf > MACSND_HEADPHONE) {
            status = STATUS_INVALID_PARAMETER;
        } else {
            KeAcquireSpinLock(&dev->StreamLock, &oldIrql);
            dev->OutputRoute = *(PULONG)buf;
            MacSndHwApplyMixer(dev);
            KeReleaseSpinLock(&dev->StreamLock, oldIrql);
        }
        break;

    case IOCTL_MACSND_GET_MIXER:
        if (outLen < sizeof(MACSND_MIXER_STATE)) {
            status = STATUS_BUFFER_TOO_SMALL;
        } else {
            PMACSND_MIXER_STATE mx = (PMACSND_MIXER_STATE)buf;
            KeAcquireSpinLock(&dev->StreamLock, &oldIrql);
            mx->Mask = 0u;
            mx->MasterVolLeft = dev->MasterVolLeft;
            mx->MasterVolRight = dev->MasterVolRight;
            mx->MasterMute = dev->MasterMute ? 1u : 0u;
            mx->WaveVolLeft = dev->WaveVolLeft;
            mx->WaveVolRight = dev->WaveVolRight;
            mx->WaveMute = dev->WaveMute ? 1u : 0u;
            mx->HeadphonePlugged = dev->HeadphonePlugged ? 1u : 0u;
            KeReleaseSpinLock(&dev->StreamLock, oldIrql);
            info = sizeof(MACSND_MIXER_STATE);
        }
        break;

    case IOCTL_MACSND_SET_MIXER:
        if (inLen < sizeof(MACSND_MIXER_STATE)) {
            status = STATUS_BUFFER_TOO_SMALL;
        } else {
            PMACSND_MIXER_STATE mx = (PMACSND_MIXER_STATE)buf;
            BOOLEAN hwDirty = FALSE;

            KeAcquireSpinLock(&dev->StreamLock, &oldIrql);
            if ((mx->Mask & MACSND_MIX_MASTER_VOL) != 0) {
                dev->MasterVolLeft = (mx->MasterVolLeft > 65535u) ? 65535u : mx->MasterVolLeft;
                dev->MasterVolRight = (mx->MasterVolRight > 65535u) ? 65535u : mx->MasterVolRight;
                hwDirty = TRUE;
            }
            if ((mx->Mask & MACSND_MIX_MASTER_MUTE) != 0) {
                dev->MasterMute = (BOOLEAN)(mx->MasterMute != 0u);
                hwDirty = TRUE;
            }
            if ((mx->Mask & MACSND_MIX_WAVE_VOL) != 0) {
                dev->WaveVolLeft = (mx->WaveVolLeft > 65535u) ? 65535u : mx->WaveVolLeft;
                dev->WaveVolRight = (mx->WaveVolRight > 65535u) ? 65535u : mx->WaveVolRight;
            }
            if ((mx->Mask & MACSND_MIX_WAVE_MUTE) != 0) {
                dev->WaveMute = (BOOLEAN)(mx->WaveMute != 0u);
            }
            if (hwDirty) {
                MacSndHwApplyMixer(dev);
            }
            KeReleaseSpinLock(&dev->StreamLock, oldIrql);
        }
        break;

    default:
        status = STATUS_INVALID_DEVICE_REQUEST;
        break;
    }

    // Complete any cancelled IRPs (from RESET/CLOSE/OPEN) outside StreamLock.
    MacSndCompleteIrpList(&toComplete, STATUS_CANCELLED, TRUE);

    Irp->IoStatus.Status = status;
    Irp->IoStatus.Information = info;
    IoCompleteRequest(Irp, IO_NO_INCREMENT);
    return status;
}

static VOID MacSndUnload(PDRIVER_OBJECT DriverObject) {
    PDEVICE_OBJECT devObj = DriverObject->DeviceObject;
    UNICODE_STRING dosLink;

    if (devObj != NULL) {
        PMACSND_DEVEXT dev = (PMACSND_DEVEXT)devObj->DeviceExtension;
        LIST_ENTRY toComplete;
        KIRQL oldIrql;

        InitializeListHead(&toComplete);
        KeAcquireSpinLock(&dev->StreamLock, &oldIrql);
        MacSndStreamResetLocked(dev, &toComplete);
        dev->WaveOwner = NULL;
        KeReleaseSpinLock(&dev->StreamLock, oldIrql);
        MacSndCompleteIrpList(&toComplete, STATUS_CANCELLED, TRUE);

        MacSndHwCleanup(dev);

        if (dev->SymbolicLinkCreated) {
            RtlInitUnicodeString(&dosLink, MACSND_DOS_LINK_NT);
            IoDeleteSymbolicLink(&dosLink);
            dev->SymbolicLinkCreated = FALSE;
        }
        IoDeleteDevice(devObj);
    }

    DbgPrint("[macsnd] unloaded\n");
}

NTSTATUS DriverEntry(PDRIVER_OBJECT DriverObject, PUNICODE_STRING RegistryPath) {
    UNICODE_STRING devName, dosLink;
    PDEVICE_OBJECT devObj = NULL;
    PMACSND_DEVEXT dev;
    NTSTATUS status;

    UNREFERENCED_PARAMETER(RegistryPath);

    RtlInitUnicodeString(&devName, MACSND_DEVICE_NAME_NT);
    status = IoCreateDevice(
        DriverObject,
        sizeof(MACSND_DEVEXT),
        &devName,
        FILE_DEVICE_SOUND,
        0,
        FALSE,
        &devObj
        );
    if (!NT_SUCCESS(status)) {
        DbgPrint("[macsnd] IoCreateDevice failed: %08x\n", status);
        return status;
    }

    devObj->Flags |= DO_DIRECT_IO;
    dev = (PMACSND_DEVEXT)devObj->DeviceExtension;
    RtlZeroMemory(dev, sizeof(MACSND_DEVEXT));
    dev->DeviceObject = devObj;

    KeInitializeSpinLock(&dev->StreamLock);
    InitializeListHead(&dev->PendingIrps);
    InitializeListHead(&dev->DrainingIrps);
    KeInitializeDpc(&dev->TxDpc, MacSndTxDpc, dev);
    KeInitializeDpc(&dev->CtrlDpc, MacSndCtrlDpc, dev);
    KeInitializeDpc(&dev->PollDpc, MacSndPollDpc, dev);
    KeInitializeTimer(&dev->PollTimer);

    status = MacSndHwInit(dev);
    if (!NT_SUCCESS(status)) {
        MacSndHwCleanup(dev);
        IoDeleteDevice(devObj);
        return status;
    }

    RtlInitUnicodeString(&dosLink, MACSND_DOS_LINK_NT);
    status = IoCreateSymbolicLink(&dosLink, &devName);
    if (!NT_SUCCESS(status)) {
        DbgPrint("[macsnd] IoCreateSymbolicLink failed: %08x\n", status);
        MacSndHwCleanup(dev);
        IoDeleteDevice(devObj);
        return status;
    }
    dev->SymbolicLinkCreated = TRUE;

    DriverObject->MajorFunction[IRP_MJ_CREATE] = MacSndDispatchCreate;
    DriverObject->MajorFunction[IRP_MJ_CLEANUP] = MacSndDispatchCleanup;
    DriverObject->MajorFunction[IRP_MJ_CLOSE] = MacSndDispatchClose;
    DriverObject->MajorFunction[IRP_MJ_WRITE] = MacSndDispatchWrite;
    DriverObject->MajorFunction[IRP_MJ_DEVICE_CONTROL] = MacSndDispatchIoctl;
    DriverObject->DriverUnload = MacSndUnload;

    DbgPrint("[macsnd] driver loaded successfully\n");
    return STATUS_SUCCESS;
}
