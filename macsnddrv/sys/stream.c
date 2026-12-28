// Playback streaming, PCM conversion/resampling, DBDMA ring management, and ISR/DPCs.
#include "macsnd_sys.h"

static const ULONG s_NativeRates[8] = {
    44100u, 29400u, 22050u, 17640u, 14700u, 11025u, 8820u, 7350u
};

ULONG MacSndChooseHwRate(ULONG SrcRate, PULONG OutRateIndex) {
    ULONG i;

    // Exact match on a native AWACS/Screamer rate avoids resampling completely.
    for (i = 0; i < 8u; i++) {
        if (s_NativeRates[i] == SrcRate) {
            *OutRateIndex = i;
            return s_NativeRates[i];
        }
    }

    // Non-native rate (e.g., 8000, 16000, 32000, 48000): run hardware at 22050 or 44100 Hz.
    if (SrcRate <= 22050u) {
        *OutRateIndex = 2u; // 22050 Hz
        return 22050u;
    }
    *OutRateIndex = 0u; // 44100 Hz
    return 44100u;
}

static VOID MacSndArmPollTimerLocked(PMACSND_DEVEXT Dev) {
    LARGE_INTEGER due;
    if (!Dev->PollTimerActive) {
        // 15 ms periodic backstop against any missed edge-triggered DBDMA interrupt.
        due.QuadPart = -150000LL;
        KeSetTimerEx(&Dev->PollTimer, due, 15, &Dev->PollDpc);
        Dev->PollTimerActive = TRUE;
    }
}

static VOID MacSndStopPollTimerLocked(PMACSND_DEVEXT Dev) {
    if (Dev->PollTimerActive) {
        KeCancelTimer(&Dev->PollTimer);
        Dev->PollTimerActive = FALSE;
    }
}

// Pull one stereo 16-bit signed frame from the head PendingIrp.
// Returns FALSE if no more input data is queued.
static BOOLEAN MacSndReadNextSrcFrameLocked(
    PMACSND_DEVEXT Dev,
    ULONG PeriodSeq,
    PLONG OutLeft,
    PLONG OutRight,
    PULONG SrcBytesAdded
    )
{
    while (!IsListEmpty(&Dev->PendingIrps)) {
        PLIST_ENTRY entry = Dev->PendingIrps.Flink;
        PIRP irp = CONTAINING_RECORD(entry, IRP, Tail.Overlay.ListEntry);
        PIO_STACK_LOCATION sp = IoGetCurrentIrpStackLocation(irp);
        ULONG totalLen = sp->Parameters.Write.Length;
        ULONG offset = IRP_CTX_OFFSET(irp);
        ULONG blockAlign = Dev->SrcBlockAlign;

        if (offset + blockAlign > totalLen) {
            // Finished consuming this IRP; move to DrainingIrps until PeriodSeq finishes playing.
            RemoveEntryList(entry);
            IRP_CTX_ENDSEQ(irp) = PeriodSeq;
            InsertTailList(&Dev->DrainingIrps, entry);
            continue;
        }

        {
            PUCHAR buf = (PUCHAR)MmGetSystemAddressForMdl(irp->MdlAddress);
            PUCHAR p = buf + offset;
            LONG l, r;

            if (Dev->SrcBits == 16u) {
                if (Dev->SrcChannels == 2u) {
                    l = (SHORT)((USHORT)p[0] | ((USHORT)p[1] << 8));
                    r = (SHORT)((USHORT)p[2] | ((USHORT)p[3] << 8));
                } else {
                    l = (SHORT)((USHORT)p[0] | ((USHORT)p[1] << 8));
                    r = l;
                }
            } else {
                // 8-bit unsigned PCM -> 16-bit signed PCM.
                if (Dev->SrcChannels == 2u) {
                    l = ((LONG)p[0] - 128) << 8;
                    r = ((LONG)p[1] - 128) << 8;
                } else {
                    l = ((LONG)p[0] - 128) << 8;
                    r = l;
                }
            }

            offset += blockAlign;
            IRP_CTX_OFFSET(irp) = offset;
            *SrcBytesAdded += blockAlign;

            // If that was the last frame of this IRP, move it to DrainingIrps right now.
            if (offset + blockAlign > totalLen) {
                RemoveEntryList(entry);
                IRP_CTX_ENDSEQ(irp) = PeriodSeq;
                InsertTailList(&Dev->DrainingIrps, entry);
            }

            *OutLeft = l;
            *OutRight = r;
            return TRUE;
        }
    }

    return FALSE;
}

static __inline ULONG MacSndPackScaledSample(PMACSND_DEVEXT Dev, LONG L, LONG R) {
    if (Dev->WaveMute) {
        return 0u;
    }
    if (Dev->WaveVolLeft < 65535u) {
        L = (L * (LONG)Dev->WaveVolLeft) >> 16;
    }
    if (Dev->WaveVolRight < 65535u) {
        R = (R * (LONG)Dev->WaveVolRight) >> 16;
    }
    if (L > 32767) L = 32767;
    if (L < -32768) L = -32768;
    if (R > 32767) R = 32767;
    if (R < -32768) R = -32768;
    return (((ULONG)(USHORT)(SHORT)L) << 16) | ((ULONG)(USHORT)(SHORT)R);
}

// Commit the staged partial period at NextFillIdx (remaining frames are already zeroed).
static VOID MacSndCommitPartialPeriodLocked(PMACSND_DEVEXT Dev) {
    ULONG idx = Dev->NextFillIdx;
    ULONG periodFrames = Dev->PeriodBytes >> 2;
    PUCHAR dst = Dev->PeriodVirt[idx];
    ULONG i;

    if (Dev->PeriodFillFrames == 0u) {
        return;
    }

    for (i = Dev->PeriodFillFrames; i < periodFrames; i++) {
        MacSndDmaWrite32BE(Dev, dst + (i << 2), 0u);
    }
    __asm__ __volatile__("eieio" ::: "memory");

    Dev->PeriodSrcBytes[idx] = Dev->PeriodFillSrcBytes;
    Dev->PeriodHasAudio[idx] = TRUE;
    Dev->NextSeq++;
    Dev->NextFillIdx = (idx + 1u) % MACSND_NUM_PERIODS;
    Dev->QueuedPeriods++;
    Dev->PeriodFillFrames = 0u;
    Dev->PeriodFillSrcBytes = 0u;
    Dev->IdlePeriods = 0u;
}

// Fill DMA periods from PendingIrps into NextFillIdx.
// Leaves a trailing partial period open in PeriodFillFrames so consecutive writes
// append without silence gaps; callers commit the partial tail when QueuedPeriods < 2.
static VOID MacSndStageFromPendingLocked(PMACSND_DEVEXT Dev) {
    ULONG periodFrames = Dev->PeriodBytes >> 2;

    while (!IsListEmpty(&Dev->PendingIrps) &&
           ((Dev->NextFillIdx + 1u) % MACSND_NUM_PERIODS) != Dev->HwPlayIdx) {
        ULONG idx = Dev->NextFillIdx;
        ULONG seq = Dev->NextSeq + 1u;
        PUCHAR dst = Dev->PeriodVirt[idx];
        ULONG i = Dev->PeriodFillFrames;
        ULONG srcBytes = 0u;

        if (Dev->SrcRate == Dev->HwRate) {
            // 1:1 native sample rate fast path.
            while (i < periodFrames) {
                LONG l = 0, r = 0;
                if (!MacSndReadNextSrcFrameLocked(Dev, seq, &l, &r, &srcBytes)) {
                    break;
                }
                MacSndDmaWrite32BE(Dev, dst + (i << 2), MacSndPackScaledSample(Dev, l, r));
                i++;
            }
        } else {
            // 16.16 fixed-point linear interpolation resampler (overflow-safe 15-bit fraction).
            ULONG step = Dev->ResampStep;
            ULONG frac = Dev->ResampFrac;

            if (!Dev->HasCurSample) {
                if (MacSndReadNextSrcFrameLocked(Dev, seq, &Dev->CurLeft, &Dev->CurRight, &srcBytes)) {
                    Dev->PrevLeft = Dev->CurLeft;
                    Dev->PrevRight = Dev->CurRight;
                    Dev->HasCurSample = TRUE;
                }
            }

            while (i < periodFrames && Dev->HasCurSample) {
                LONG halfFrac = (LONG)(frac >> 1);
                LONG l = Dev->PrevLeft + (((Dev->CurLeft - Dev->PrevLeft) * halfFrac) >> 15);
                LONG r = Dev->PrevRight + (((Dev->CurRight - Dev->PrevRight) * halfFrac) >> 15);
                MacSndDmaWrite32BE(Dev, dst + (i << 2), MacSndPackScaledSample(Dev, l, r));
                i++;

                frac += step;
                while (frac >= 0x10000u) {
                    frac -= 0x10000u;
                    Dev->PrevLeft = Dev->CurLeft;
                    Dev->PrevRight = Dev->CurRight;
                    if (!MacSndReadNextSrcFrameLocked(Dev, seq, &Dev->CurLeft, &Dev->CurRight, &srcBytes)) {
                        Dev->HasCurSample = FALSE;
                        frac = 0u;
                        break;
                    }
                }
            }
            Dev->ResampFrac = frac;
        }

        Dev->PeriodFillFrames = i;
        Dev->PeriodFillSrcBytes += srcBytes;

        if (i == periodFrames) {
            __asm__ __volatile__("eieio" ::: "memory");
            Dev->PeriodSrcBytes[idx] = Dev->PeriodFillSrcBytes;
            Dev->PeriodHasAudio[idx] = TRUE;
            Dev->NextSeq = seq;
            Dev->NextFillIdx = (idx + 1u) % MACSND_NUM_PERIODS;
            Dev->QueuedPeriods++;
            Dev->PeriodFillFrames = 0u;
            Dev->PeriodFillSrcBytes = 0u;
            Dev->IdlePeriods = 0u;
        } else {
            // PendingIrps emptied mid-period; flush partial writes to memory and keep open.
            __asm__ __volatile__("eieio" ::: "memory");
            break;
        }
    }
}

static VOID MacSndDetachForCompletionLocked(PIRP Irp, PLIST_ENTRY ToComplete) {
    PDRIVER_CANCEL oldCancel;

    RemoveEntryList(&Irp->Tail.Overlay.ListEntry);
    InitializeListHead(&Irp->Tail.Overlay.ListEntry);

    oldCancel = IoSetCancelRoutine(Irp, NULL);
    if (oldCancel != NULL) {
        InsertTailList(ToComplete, &Irp->Tail.Overlay.ListEntry);
    }
    // If oldCancel == NULL, cancel routine is already running and will complete it.
}

VOID MacSndCompleteIrpList(PLIST_ENTRY List, NTSTATUS Status, BOOLEAN OverrideStatus) {
    while (!IsListEmpty(List)) {
        PLIST_ENTRY entry = RemoveHeadList(List);
        PIRP irp = CONTAINING_RECORD(entry, IRP, Tail.Overlay.ListEntry);
        PIO_STACK_LOCATION sp = IoGetCurrentIrpStackLocation(irp);

        if (OverrideStatus) {
            irp->IoStatus.Status = Status;
            irp->IoStatus.Information = (Status == STATUS_SUCCESS) ? sp->Parameters.Write.Length : 0u;
        }
        IoCompleteRequest(irp, IO_SOUND_INCREMENT);
    }
}

VOID MacSndStreamResetLocked(PMACSND_DEVEXT Dev, PLIST_ENTRY ToComplete) {
    ULONG i;

    if (Dev->DmaRunning) {
        MacSndDmaStop(Dev);
        Dev->DmaRunning = FALSE;
    }
    MacSndStopPollTimerLocked(Dev);

    while (!IsListEmpty(&Dev->PendingIrps)) {
        PIRP irp = CONTAINING_RECORD(Dev->PendingIrps.Flink, IRP, Tail.Overlay.ListEntry);
        MacSndDetachForCompletionLocked(irp, ToComplete);
    }
    while (!IsListEmpty(&Dev->DrainingIrps)) {
        PIRP irp = CONTAINING_RECORD(Dev->DrainingIrps.Flink, IRP, Tail.Overlay.ListEntry);
        MacSndDetachForCompletionLocked(irp, ToComplete);
    }

    for (i = 0; i < MACSND_NUM_PERIODS; i++) {
        MacSndZeroPeriod(Dev, i);
        Dev->PeriodSrcBytes[i] = 0u;
        Dev->PeriodHasAudio[i] = FALSE;
    }

    Dev->HwPlayIdx = 0u;
    Dev->NextFillIdx = 0u;
    Dev->QueuedPeriods = 0u;
    Dev->PeriodFillFrames = 0u;
    Dev->PeriodFillSrcBytes = 0u;
    Dev->IdlePeriods = 0u;
    Dev->NextSeq = 0u;
    Dev->CompletedSeq = 0u;
    Dev->BytesPlayed = 0u;
    Dev->Paused = FALSE;
    Dev->ResampFrac = 0u;
    Dev->PrevLeft = 0;
    Dev->PrevRight = 0;
    Dev->CurLeft = 0;
    Dev->CurRight = 0;
    Dev->HasCurSample = FALSE;

    MacSndDmaSetupDescriptors(Dev);
}

VOID MacSndStreamKickLocked(PMACSND_DEVEXT Dev, PLIST_ENTRY ToComplete) {
    UNREFERENCED_PARAMETER(ToComplete);

    if (Dev->Paused || (IsListEmpty(&Dev->PendingIrps) && Dev->PeriodFillFrames == 0u)) {
        return;
    }

    if (!Dev->DmaRunning) {
        ULONG i;
        Dev->HwPlayIdx = 0u;
        Dev->NextFillIdx = 0u;
        Dev->QueuedPeriods = 0u;
        Dev->PeriodFillFrames = 0u;
        Dev->PeriodFillSrcBytes = 0u;
        Dev->IdlePeriods = 0u;

        // Pre-zero all periods so unused tail periods always play silence.
        for (i = 0; i < MACSND_NUM_PERIODS; i++) {
            MacSndZeroPeriod(Dev, i);
            Dev->PeriodSrcBytes[i] = 0u;
            Dev->PeriodHasAudio[i] = FALSE;
        }
        MacSndDmaSetupDescriptors(Dev);

        MacSndStageFromPendingLocked(Dev);
        if (Dev->QueuedPeriods < 2u && Dev->PeriodFillFrames > 0u) {
            MacSndCommitPartialPeriodLocked(Dev);
        }

        if (Dev->QueuedPeriods > 0u) {
            MacSndDmaStart(Dev);
            Dev->DmaRunning = TRUE;
            MacSndArmPollTimerLocked(Dev);
        }
        return;
    }

    // DMA already running: top up ring buffer ahead of HwPlayIdx.
    MacSndStageFromPendingLocked(Dev);
    if (Dev->QueuedPeriods < 2u && Dev->PeriodFillFrames > 0u && IsListEmpty(&Dev->PendingIrps)) {
        MacSndCommitPartialPeriodLocked(Dev);
    }
}

VOID MacSndStreamProcessDmaLocked(PMACSND_DEVEXT Dev, PLIST_ENTRY ToComplete) {
    ULONG count;

    if (!Dev->DmaRunning) {
        return;
    }

    for (count = 0; count < MACSND_NUM_PERIODS; count++) {
        PUCHAR desc = Dev->DescPageVirt + (Dev->HwPlayIdx * DBDMA_DESC_SIZE);
        USHORT status = MacSndDmaRead16L(Dev, desc + DBDMA_OFF_XFER_STATUS);

        if ((status & DBDMA_DEAD) != 0) {
            // Recover from unexpected DBDMA DEAD state.
            DbgPrint("[macsnd] DBDMA DEAD on period %u (status=%04x), restarting\n",
                Dev->HwPlayIdx, status);
            MacSndDmaStop(Dev);
            MacSndDmaSetupDescriptors(Dev);
            Dev->HwPlayIdx = 0u;
            Dev->NextFillIdx = 0u;
            Dev->QueuedPeriods = 0u;
            Dev->PeriodFillFrames = 0u;
            Dev->PeriodFillSrcBytes = 0u;
            Dev->IdlePeriods = 0u;
            Dev->DmaRunning = FALSE;
            MacSndStreamKickLocked(Dev, ToComplete);
            return;
        }

        if ((status & DBDMA_ACTIVE) == 0) {
            break;
        }

        // Clear completion status and reset req_count for next loop pass.
        MacSndDmaWrite16L(Dev, desc + DBDMA_OFF_XFER_STATUS, 0u);
        MacSndDmaWrite16L(Dev, desc + DBDMA_OFF_RES_COUNT, 0u);
        MacSndDmaWrite16L(Dev, desc + DBDMA_OFF_REQ_COUNT, (USHORT)Dev->PeriodBytes);
        __asm__ __volatile__("eieio" ::: "memory");

        // If DMA caught up to a staged partial period (whose tail was already zeroed),
        // finalize its bookkeeping before accounting completion.
        if (Dev->PeriodFillFrames > 0u && Dev->HwPlayIdx == Dev->NextFillIdx) {
            Dev->PeriodSrcBytes[Dev->HwPlayIdx] = Dev->PeriodFillSrcBytes;
            Dev->PeriodHasAudio[Dev->HwPlayIdx] = TRUE;
            Dev->NextSeq++;
            Dev->NextFillIdx = (Dev->NextFillIdx + 1u) % MACSND_NUM_PERIODS;
            Dev->QueuedPeriods++;
            Dev->PeriodFillFrames = 0u;
            Dev->PeriodFillSrcBytes = 0u;
        }

        if (Dev->PeriodHasAudio[Dev->HwPlayIdx]) {
            Dev->BytesPlayed += Dev->PeriodSrcBytes[Dev->HwPlayIdx];
            Dev->PeriodSrcBytes[Dev->HwPlayIdx] = 0u;
            Dev->PeriodHasAudio[Dev->HwPlayIdx] = FALSE;
            Dev->CompletedSeq++;
            if (Dev->QueuedPeriods > 0u) {
                Dev->QueuedPeriods--;
            }
            Dev->IdlePeriods = 0u;
        } else {
            Dev->IdlePeriods++;
        }

        // Immediately silence the completed period so underruns never replay stale audio.
        MacSndZeroPeriod(Dev, Dev->HwPlayIdx);
        Dev->HwPlayIdx = (Dev->HwPlayIdx + 1u) % MACSND_NUM_PERIODS;

        // While idle, keep NextFillIdx one slot ahead of the descriptor DBDMA is currently playing.
        if (Dev->QueuedPeriods == 0u && Dev->PeriodFillFrames == 0u) {
            Dev->NextFillIdx = (Dev->HwPlayIdx + 1u) % MACSND_NUM_PERIODS;
        }
    }

    // Complete all draining IRPs whose last audio period has now finished playing.
    while (!IsListEmpty(&Dev->DrainingIrps)) {
        PIRP irp = CONTAINING_RECORD(Dev->DrainingIrps.Flink, IRP, Tail.Overlay.ListEntry);
        if ((LONG)(Dev->CompletedSeq - IRP_CTX_ENDSEQ(irp)) < 0) {
            break;
        }
        irp->IoStatus.Status = STATUS_SUCCESS;
        irp->IoStatus.Information = IoGetCurrentIrpStackLocation(irp)->Parameters.Write.Length;
        MacSndDetachForCompletionLocked(irp, ToComplete);
    }

    // Refill DMA ring if more pending IRPs exist, or flush staged partial tail before DMA reaches it.
    if (!Dev->Paused && (!IsListEmpty(&Dev->PendingIrps) || Dev->PeriodFillFrames > 0u)) {
        MacSndStreamKickLocked(Dev, ToComplete);
    } else if (Dev->QueuedPeriods == 0u &&
               Dev->PeriodFillFrames == 0u &&
               IsListEmpty(&Dev->PendingIrps) &&
               IsListEmpty(&Dev->DrainingIrps) &&
               Dev->IdlePeriods >= 4u) {
        // Coast through ~93 ms of silence before stopping DBDMA so WOM_DONE-driven apps
        // do not trigger stop/start pops between buffers.
        MacSndDmaStop(Dev);
        Dev->DmaRunning = FALSE;
        Dev->IdlePeriods = 0u;
        MacSndStopPollTimerLocked(Dev);
    }
}

BOOLEAN MacSndTxIsr(PKINTERRUPT Interrupt, PVOID ServiceContext) {
    PMACSND_DEVEXT dev = (PMACSND_DEVEXT)ServiceContext;
    UNREFERENCED_PARAMETER(Interrupt);

    KeInsertQueueDpc(&dev->TxDpc, NULL, NULL);
    return TRUE;
}

BOOLEAN MacSndCtrlIsr(PKINTERRUPT Interrupt, PVOID ServiceContext) {
    PMACSND_DEVEXT dev = (PMACSND_DEVEXT)ServiceContext;
    ULONG ctrl;
    UNREFERENCED_PARAMETER(Interrupt);

    ctrl = MacSndRead32L(dev, dev->AwacsBase + AWACS_REG_CONTROL);
    if ((ctrl & (AWACS_CTRL_PORTCHG | AWACS_CTRL_CNTLERR)) == 0) {
        return FALSE;
    }

    // Writing 1s to PORTCHG and CNTLERR clears them.
    MacSndWrite32L(dev, dev->AwacsBase + AWACS_REG_CONTROL, ctrl);

    if ((ctrl & AWACS_CTRL_PORTCHG) != 0) {
        KeInsertQueueDpc(&dev->CtrlDpc, NULL, NULL);
    }
    return TRUE;
}

VOID MacSndTxDpc(PKDPC Dpc, PVOID DeferredContext, PVOID Arg1, PVOID Arg2) {
    PMACSND_DEVEXT dev = (PMACSND_DEVEXT)DeferredContext;
    LIST_ENTRY toComplete;
    KIRQL oldIrql;

    UNREFERENCED_PARAMETER(Dpc);
    UNREFERENCED_PARAMETER(Arg1);
    UNREFERENCED_PARAMETER(Arg2);

    InitializeListHead(&toComplete);
    KeAcquireSpinLock(&dev->StreamLock, &oldIrql);
    MacSndStreamProcessDmaLocked(dev, &toComplete);
    KeReleaseSpinLock(&dev->StreamLock, oldIrql);

    MacSndCompleteIrpList(&toComplete, STATUS_SUCCESS, FALSE);
}

VOID MacSndCtrlDpc(PKDPC Dpc, PVOID DeferredContext, PVOID Arg1, PVOID Arg2) {
    PMACSND_DEVEXT dev = (PMACSND_DEVEXT)DeferredContext;
    KIRQL oldIrql;

    UNREFERENCED_PARAMETER(Dpc);
    UNREFERENCED_PARAMETER(Arg1);
    UNREFERENCED_PARAMETER(Arg2);

    KeAcquireSpinLock(&dev->StreamLock, &oldIrql);
    MacSndHwUpdateAutomute(dev);
    KeReleaseSpinLock(&dev->StreamLock, oldIrql);
}

VOID MacSndPollDpc(PKDPC Dpc, PVOID DeferredContext, PVOID Arg1, PVOID Arg2) {
    MacSndTxDpc(Dpc, DeferredContext, Arg1, Arg2);
}
