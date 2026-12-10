// WinMM WaveOut (wodMessage) and WaveIn (widMessage) driver implementation for macsnd.dll.
#include "macsnd_dll.h"

typedef struct _MACSND_WAVE_STREAM MACSND_WAVE_STREAM;

typedef struct _MACSND_WRITE_OVL {
    OVERLAPPED          Ovl;
    MACSND_WAVE_STREAM *Stream;
    LPWAVEHDR           WaveHdr;
    DWORD               RemainingLoops;
} MACSND_WRITE_OVL;

struct _MACSND_WAVE_STREAM {
    HANDLE              hDev;
    HWAVE               hWave;
    DWORD               dwCallback;
    DWORD               dwInstance;
    DWORD               dwFlags;

    ULONG               SampleRate;
    ULONG               Channels;
    ULONG               BitsPerSample;
    ULONG               BlockAlign;

    CRITICAL_SECTION    Lock;
    HANDLE              hCmdEvent;
    HANDLE              hDoneEvent;
    HANDLE              hThread;
    DWORD               ThreadId;

    // Pending WAVEHDR queue handed from wodMessage(WODM_WRITE) to worker thread.
    LPWAVEHDR           QueueHead;
    LPWAVEHDR           QueueTail;

    // Count of WriteFileEx requests currently in flight inside kernel driver.
    LONG                InFlightCount;

    volatile BOOL       ResetRequested;
    volatile BOOL       BreakLoopRequested;
    volatile BOOL       CloseRequested;
};

static VOID WaveNotifyClient(MACSND_WAVE_STREAM *s, UINT uMsg, DWORD dwParam1) {
    if (s->dwCallback != 0) {
        DriverCallback(
            s->dwCallback,
            HIWORD(s->dwFlags),
            (HDRVR)s->hWave,
            uMsg,
            s->dwInstance,
            dwParam1,
            0
            );
    }
}

static VOID WaveCompleteHeader(MACSND_WAVE_STREAM *s, LPWAVEHDR pHdr) {
    pHdr->dwFlags &= ~WHDR_INQUEUE;
    pHdr->dwFlags |= WHDR_DONE;
    WaveNotifyClient(s, WOM_DONE, (DWORD)pHdr);
}

static VOID WINAPI WaveWriteApc(
    DWORD dwErrorCode,
    DWORD dwNumberOfBytesTransfered,
    LPOVERLAPPED lpOverlapped
    )
{
    MACSND_WRITE_OVL *wovl = (MACSND_WRITE_OVL *)lpOverlapped;
    MACSND_WAVE_STREAM *s = wovl->Stream;
    LPWAVEHDR pHdr = wovl->WaveHdr;

    UNREFERENCED_PARAMETER(dwNumberOfBytesTransfered);

    // Handle simple single-buffer looping when not resetting or breaking loop.
    if (dwErrorCode == ERROR_SUCCESS &&
        !s->ResetRequested &&
        !s->BreakLoopRequested &&
        !s->CloseRequested &&
        wovl->RemainingLoops > 1u) {
        wovl->RemainingLoops--;
        ZeroMemory(&wovl->Ovl, sizeof(wovl->Ovl));
        if (WriteFileEx(s->hDev, pHdr->lpData, pHdr->dwBufferLength, &wovl->Ovl, WaveWriteApc)) {
            return;
        }
    }

    s->InFlightCount--;
    HeapFree(GetProcessHeap(), 0, wovl);

    WaveCompleteHeader(s, pHdr);
}

static VOID WaveSubmitQueuedWrites(MACSND_WAVE_STREAM *s) {
    for (;;) {
        LPWAVEHDR pHdr;
        MACSND_WRITE_OVL *wovl;

        EnterCriticalSection(&s->Lock);
        pHdr = s->QueueHead;
        if (pHdr != NULL) {
            s->QueueHead = pHdr->lpNext;
            if (s->QueueHead == NULL) {
                s->QueueTail = NULL;
            }
            pHdr->lpNext = NULL;
        }
        LeaveCriticalSection(&s->Lock);

        if (pHdr == NULL) {
            break;
        }

        if (s->ResetRequested || s->CloseRequested || pHdr->dwBufferLength == 0) {
            WaveCompleteHeader(s, pHdr);
            continue;
        }

        wovl = (MACSND_WRITE_OVL *)HeapAlloc(GetProcessHeap(), HEAP_ZERO_MEMORY, sizeof(*wovl));
        if (wovl == NULL) {
            WaveCompleteHeader(s, pHdr);
            continue;
        }

        wovl->Stream = s;
        wovl->WaveHdr = pHdr;
        wovl->RemainingLoops = ((pHdr->dwFlags & (WHDR_BEGINLOOP | WHDR_ENDLOOP)) ==
                                (WHDR_BEGINLOOP | WHDR_ENDLOOP) && pHdr->dwLoops > 1u)
            ? pHdr->dwLoops
            : 1u;

        s->InFlightCount++;
        if (!WriteFileEx(s->hDev, pHdr->lpData, pHdr->dwBufferLength, &wovl->Ovl, WaveWriteApc)) {
            s->InFlightCount--;
            HeapFree(GetProcessHeap(), 0, wovl);
            WaveCompleteHeader(s, pHdr);
        }
    }
}

static VOID WaveDoResetOnWorker(MACSND_WAVE_STREAM *s) {
    ULONG state = MACSND_STATE_RESET;

    // Cancel all in-flight IRPs in kernel driver.
    MacSndIoctlOverlapped(s->hDev, IOCTL_MACSND_SET_STATE, &state, sizeof(state), NULL, 0, NULL);

    // Drain all pending WriteFileEx APC completions.
    while (s->InFlightCount > 0) {
        SleepEx(50, TRUE);
    }

    // Complete any headers still waiting in user-mode queue.
    for (;;) {
        LPWAVEHDR pHdr;
        EnterCriticalSection(&s->Lock);
        pHdr = s->QueueHead;
        if (pHdr != NULL) {
            s->QueueHead = pHdr->lpNext;
            if (s->QueueHead == NULL) {
                s->QueueTail = NULL;
            }
            pHdr->lpNext = NULL;
        }
        LeaveCriticalSection(&s->Lock);

        if (pHdr == NULL) {
            break;
        }
        WaveCompleteHeader(s, pHdr);
    }

    s->BreakLoopRequested = FALSE;
    s->ResetRequested = FALSE;
    SetEvent(s->hDoneEvent);
}

static DWORD WINAPI WaveWorkerThread(LPVOID Param) {
    MACSND_WAVE_STREAM *s = (MACSND_WAVE_STREAM *)Param;

    SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_TIME_CRITICAL);
    SetEvent(s->hDoneEvent);

    for (;;) {
        // Alertable wait delivers WriteFileEx APC completions immediately.
        WaitForSingleObjectEx(s->hCmdEvent, INFINITE, TRUE);

        if (s->ResetRequested) {
            WaveDoResetOnWorker(s);
            continue;
        }

        if (s->CloseRequested) {
            if (s->InFlightCount > 0) {
                WaveDoResetOnWorker(s);
            }
            break;
        }

        WaveSubmitQueuedWrites(s);
    }

    return 0;
}

static MMRESULT WaveValidateFormat(LPWAVEFORMAT lpFmt) {
    LPPCMWAVEFORMAT pcm;

    if (lpFmt == NULL) {
        return MMSYSERR_INVALPARAM;
    }
    if (lpFmt->wFormatTag != WAVE_FORMAT_PCM) {
        return WAVERR_BADFORMAT;
    }

    pcm = (LPPCMWAVEFORMAT)lpFmt;
    if ((pcm->wf.nChannels != 1 && pcm->wf.nChannels != 2) ||
        (pcm->wBitsPerSample != 8 && pcm->wBitsPerSample != 16) ||
        pcm->wf.nSamplesPerSec < 4000u || pcm->wf.nSamplesPerSec > 48000u) {
        return WAVERR_BADFORMAT;
    }
    return MMSYSERR_NOERROR;
}

static MMRESULT WaveGetDevCaps(UINT uId, LPWAVEOUTCAPSW pCaps, DWORD dwSize) {
    WAVEOUTCAPSW caps;
    MACSND_CAPS hwCaps;
    ULONG ret = 0;

    if (uId != 0) {
        return MMSYSERR_BADDEVICEID;
    }
    if (pCaps == NULL || dwSize == 0) {
        return MMSYSERR_INVALPARAM;
    }
    if (!MacSndQueryDevice(IOCTL_MACSND_GET_CAPS, NULL, 0, &hwCaps, sizeof(hwCaps), &ret) ||
        ret < sizeof(MACSND_CAPS)) {
        return MMSYSERR_NODRIVER;
    }

    ZeroMemory(&caps, sizeof(caps));
    caps.wMid = MACSND_MID;
    caps.wPid = MACSND_PID_WAVEOUT;
    caps.vDriverVersion = MACSND_DRV_VERSION;
    lstrcpynW(caps.szPname, MACSND_PRODUCT_NAME_W, MAXPNAMELEN);
    caps.dwFormats = hwCaps.Formats;
    caps.wChannels = 2;
    caps.dwSupport = WAVECAPS_VOLUME | WAVECAPS_LRVOLUME;

    CopyMemory(pCaps, &caps, (dwSize < sizeof(caps)) ? dwSize : sizeof(caps));
    return MMSYSERR_NOERROR;
}

static MMRESULT WaveOpen(UINT uId, PDWORD pUser, LPWAVEOPENDESC pDesc, DWORD dwFlags) {
    MMRESULT mmr;
    MACSND_WAVE_FORMAT fmt;
    LPPCMWAVEFORMAT pcm;
    MACSND_WAVE_STREAM *s;
    HANDLE hDev;

    if (uId != 0) {
        return MMSYSERR_BADDEVICEID;
    }
    if (pDesc == NULL || pDesc->lpFormat == NULL) {
        return MMSYSERR_INVALPARAM;
    }

    mmr = WaveValidateFormat(pDesc->lpFormat);
    if (mmr != MMSYSERR_NOERROR) {
        return mmr;
    }

    if ((dwFlags & WAVE_FORMAT_QUERY) != 0) {
        return MacSndIsPresent() ? MMSYSERR_NOERROR : MMSYSERR_NODRIVER;
    }

    if (pUser == NULL) {
        return MMSYSERR_INVALPARAM;
    }

    hDev = CreateFileW(
        MACSND_USER_PATH_W,
        GENERIC_READ | GENERIC_WRITE,
        FILE_SHARE_READ | FILE_SHARE_WRITE,
        NULL,
        OPEN_EXISTING,
        FILE_FLAG_OVERLAPPED,
        NULL
        );
    if (hDev == INVALID_HANDLE_VALUE) {
        return MMSYSERR_NODRIVER;
    }

    pcm = (LPPCMWAVEFORMAT)pDesc->lpFormat;
    fmt.SampleRate = pcm->wf.nSamplesPerSec;
    fmt.Channels = pcm->wf.nChannels;
    fmt.BitsPerSample = pcm->wBitsPerSample;

    if (!MacSndIoctlOverlapped(hDev, IOCTL_MACSND_OPEN_WAVE, &fmt, sizeof(fmt), NULL, 0, NULL)) {
        DWORD err = GetLastError();
        CloseHandle(hDev);
        return (err == ERROR_BUSY) ? MMSYSERR_ALLOCATED : MMSYSERR_ERROR;
    }

    s = (MACSND_WAVE_STREAM *)HeapAlloc(GetProcessHeap(), HEAP_ZERO_MEMORY, sizeof(*s));
    if (s == NULL) {
        MacSndIoctlOverlapped(hDev, IOCTL_MACSND_CLOSE_WAVE, NULL, 0, NULL, 0, NULL);
        CloseHandle(hDev);
        return MMSYSERR_NOMEM;
    }

    s->hDev = hDev;
    s->hWave = pDesc->hWave;
    s->dwCallback = pDesc->dwCallback;
    s->dwInstance = pDesc->dwInstance;
    s->dwFlags = dwFlags;
    s->SampleRate = fmt.SampleRate;
    s->Channels = fmt.Channels;
    s->BitsPerSample = fmt.BitsPerSample;
    s->BlockAlign = fmt.Channels * (fmt.BitsPerSample / 8u);

    InitializeCriticalSection(&s->Lock);
    s->hCmdEvent = CreateEventW(NULL, FALSE, FALSE, NULL);
    s->hDoneEvent = CreateEventW(NULL, FALSE, FALSE, NULL);
    if (s->hCmdEvent == NULL || s->hDoneEvent == NULL) {
        if (s->hCmdEvent != NULL) CloseHandle(s->hCmdEvent);
        if (s->hDoneEvent != NULL) CloseHandle(s->hDoneEvent);
        DeleteCriticalSection(&s->Lock);
        MacSndIoctlOverlapped(hDev, IOCTL_MACSND_CLOSE_WAVE, NULL, 0, NULL, 0, NULL);
        CloseHandle(hDev);
        HeapFree(GetProcessHeap(), 0, s);
        return MMSYSERR_NOMEM;
    }

    s->hThread = CreateThread(NULL, 0, WaveWorkerThread, s, 0, &s->ThreadId);
    if (s->hThread == NULL) {
        CloseHandle(s->hCmdEvent);
        CloseHandle(s->hDoneEvent);
        DeleteCriticalSection(&s->Lock);
        MacSndIoctlOverlapped(hDev, IOCTL_MACSND_CLOSE_WAVE, NULL, 0, NULL, 0, NULL);
        CloseHandle(hDev);
        HeapFree(GetProcessHeap(), 0, s);
        return MMSYSERR_NOMEM;
    }

    // Wait for worker thread to start.
    WaitForSingleObject(s->hDoneEvent, INFINITE);

    *pUser = (DWORD)s;
    WaveNotifyClient(s, WOM_OPEN, 0);
    return MMSYSERR_NOERROR;
}

static MMRESULT WaveClose(MACSND_WAVE_STREAM *s) {
    BOOL busy;

    if (s == NULL) {
        return MMSYSERR_INVALHANDLE;
    }

    EnterCriticalSection(&s->Lock);
    busy = (s->QueueHead != NULL || s->InFlightCount > 0);
    LeaveCriticalSection(&s->Lock);

    if (busy) {
        return WAVERR_STILLPLAYING;
    }

    s->CloseRequested = TRUE;
    SetEvent(s->hCmdEvent);
    if (GetCurrentThreadId() != s->ThreadId) {
        WaitForSingleObject(s->hThread, 5000);
    }

    MacSndIoctlOverlapped(s->hDev, IOCTL_MACSND_CLOSE_WAVE, NULL, 0, NULL, 0, NULL);
    CloseHandle(s->hThread);
    CloseHandle(s->hCmdEvent);
    CloseHandle(s->hDoneEvent);
    CloseHandle(s->hDev);
    DeleteCriticalSection(&s->Lock);

    WaveNotifyClient(s, WOM_CLOSE, 0);
    HeapFree(GetProcessHeap(), 0, s);
    return MMSYSERR_NOERROR;
}

static MMRESULT WaveWrite(MACSND_WAVE_STREAM *s, LPWAVEHDR pHdr) {
    if (s == NULL) {
        return MMSYSERR_INVALHANDLE;
    }
    if (pHdr == NULL) {
        return MMSYSERR_INVALPARAM;
    }
    if ((pHdr->dwFlags & WHDR_PREPARED) == 0) {
        return WAVERR_UNPREPARED;
    }
    if ((pHdr->dwFlags & WHDR_INQUEUE) != 0) {
        return WAVERR_STILLPLAYING;
    }

    pHdr->dwFlags &= ~WHDR_DONE;
    pHdr->dwFlags |= WHDR_INQUEUE;
    pHdr->lpNext = NULL;

    EnterCriticalSection(&s->Lock);
    if (s->QueueTail != NULL) {
        s->QueueTail->lpNext = pHdr;
    } else {
        s->QueueHead = pHdr;
    }
    s->QueueTail = pHdr;
    LeaveCriticalSection(&s->Lock);

    SetEvent(s->hCmdEvent);
    return MMSYSERR_NOERROR;
}

static MMRESULT WaveReset(MACSND_WAVE_STREAM *s) {
    if (s == NULL) {
        return MMSYSERR_INVALHANDLE;
    }

    s->ResetRequested = TRUE;
    if (GetCurrentThreadId() == s->ThreadId) {
        WaveDoResetOnWorker(s);
    } else {
        SetEvent(s->hCmdEvent);
        WaitForSingleObject(s->hDoneEvent, 5000);
    }
    return MMSYSERR_NOERROR;
}

static MMRESULT WaveSetState(MACSND_WAVE_STREAM *s, ULONG State) {
    if (s == NULL) {
        return MMSYSERR_INVALHANDLE;
    }
    if (!MacSndIoctlOverlapped(s->hDev, IOCTL_MACSND_SET_STATE, &State, sizeof(State), NULL, 0, NULL)) {
        return MMSYSERR_ERROR;
    }
    return MMSYSERR_NOERROR;
}

static MMRESULT WaveGetPos(MACSND_WAVE_STREAM *s, LPMMTIME pTime, DWORD dwSize) {
    MACSND_POSITION pos;
    ULONG ret = 0;

    if (s == NULL) {
        return MMSYSERR_INVALHANDLE;
    }
    if (pTime == NULL || dwSize < sizeof(MMTIME)) {
        return MMSYSERR_INVALPARAM;
    }
    if (!MacSndIoctlOverlapped(s->hDev, IOCTL_MACSND_GET_POS, NULL, 0, &pos, sizeof(pos), &ret) ||
        ret < sizeof(pos)) {
        return MMSYSERR_ERROR;
    }

    switch (pTime->wType) {
    case TIME_SAMPLES:
        pTime->u.sample = pos.SamplesPlayed;
        break;
    case TIME_MS:
        if (s->SampleRate != 0) {
            ULONG sec = pos.SamplesPlayed / s->SampleRate;
            ULONG rem = pos.SamplesPlayed % s->SampleRate;
            pTime->u.ms = sec * 1000u + (rem * 1000u) / s->SampleRate;
        } else {
            pTime->u.ms = 0u;
        }
        break;
    case TIME_BYTES:
    default:
        pTime->wType = TIME_BYTES;
        pTime->u.cb = pos.BytesPlayed;
        break;
    }

    return MMSYSERR_NOERROR;
}

static MMRESULT WaveGetVolume(LPDWORD pVolume) {
    MACSND_MIXER_STATE mx;
    ULONG ret = 0;

    if (pVolume == NULL) {
        return MMSYSERR_INVALPARAM;
    }
    if (!MacSndQueryDevice(IOCTL_MACSND_GET_MIXER, NULL, 0, &mx, sizeof(mx), &ret) ||
        ret < sizeof(mx)) {
        return MMSYSERR_NODRIVER;
    }

    *pVolume = (mx.WaveVolLeft & 0xFFFFu) | ((mx.WaveVolRight & 0xFFFFu) << 16);
    return MMSYSERR_NOERROR;
}

static MMRESULT WaveSetVolume(DWORD Volume) {
    MACSND_MIXER_STATE mx;

    ZeroMemory(&mx, sizeof(mx));
    mx.Mask = MACSND_MIX_WAVE_VOL;
    mx.WaveVolLeft = Volume & 0xFFFFu;
    mx.WaveVolRight = (Volume >> 16) & 0xFFFFu;

    if (!MacSndQueryDevice(IOCTL_MACSND_SET_MIXER, &mx, sizeof(mx), NULL, 0, NULL)) {
        return MMSYSERR_NODRIVER;
    }
    MacSndMixerNotifyControlChange(2u);
    return MMSYSERR_NOERROR;
}

DWORD APIENTRY wodMessage(
    UINT uId,
    UINT uMsg,
    DWORD dwUser,
    DWORD dwParam1,
    DWORD dwParam2
    )
{
    switch (uMsg) {
    case WODM_GETNUMDEVS:
        return MacSndIsPresent() ? 1u : 0u;

    case WODM_GETDEVCAPS:
        return WaveGetDevCaps(uId, (LPWAVEOUTCAPSW)dwParam1, dwParam2);

    case WODM_OPEN:
        return WaveOpen(uId, (PDWORD)dwUser, (LPWAVEOPENDESC)dwParam1, dwParam2);

    case WODM_CLOSE:
        return WaveClose((MACSND_WAVE_STREAM *)dwUser);

    case WODM_PREPARE:
    case WODM_UNPREPARE:
        return MMSYSERR_NOTSUPPORTED; // Let WINMM perform default prepare/unprepare

    case WODM_WRITE:
        return WaveWrite((MACSND_WAVE_STREAM *)dwUser, (LPWAVEHDR)dwParam1);

    case WODM_PAUSE:
        return WaveSetState((MACSND_WAVE_STREAM *)dwUser, MACSND_STATE_PAUSE);

    case WODM_RESTART:
        return WaveSetState((MACSND_WAVE_STREAM *)dwUser, MACSND_STATE_PLAY);

    case WODM_RESET:
        return WaveReset((MACSND_WAVE_STREAM *)dwUser);

    case WODM_BREAKLOOP:
        if (dwUser == 0) {
            return MMSYSERR_INVALHANDLE;
        }
        ((MACSND_WAVE_STREAM *)dwUser)->BreakLoopRequested = TRUE;
        return MMSYSERR_NOERROR;

    case WODM_GETPOS:
        return WaveGetPos((MACSND_WAVE_STREAM *)dwUser, (LPMMTIME)dwParam1, dwParam2);

    case WODM_GETVOLUME:
        return WaveGetVolume((LPDWORD)dwParam1);

    case WODM_SETVOLUME:
        return WaveSetVolume(dwParam1);

    default:
        return MMSYSERR_NOTSUPPORTED;
    }
}

DWORD APIENTRY widMessage(
    UINT uId,
    UINT uMsg,
    DWORD dwUser,
    DWORD dwParam1,
    DWORD dwParam2
    )
{
    UNREFERENCED_PARAMETER(uId);
    UNREFERENCED_PARAMETER(dwUser);
    UNREFERENCED_PARAMETER(dwParam1);
    UNREFERENCED_PARAMETER(dwParam2);

    if (uMsg == WIDM_GETNUMDEVS) {
        return 0u;
    }
    return MMSYSERR_NOTSUPPORTED;
}
