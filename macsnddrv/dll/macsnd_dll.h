// Shared definitions for macsnd.dll (Windows NT 4.0 PPC WinMM wave & mixer driver).
#pragma once

#ifndef UNICODE
#define UNICODE
#endif
#ifndef _UNICODE
#define _UNICODE
#endif
#define WIN32_LEAN_AND_MEAN

#include <windows.h>
#include <winioctl.h>
#include <mmsystem.h>
#include <mmreg.h>
#include <mmddk.h>
#include "../inc/macsnd_ioctl.h"

#define MACSND_MID                  MM_MICROSOFT
#define MACSND_PID_WAVEOUT          100u
#define MACSND_PID_MIXER            101u
#define MACSND_DRV_VERSION          0x0100u
#define MACSND_PRODUCT_NAME_W       L"Apple PowerMac Screamer Audio"

// Synchronous IOCTL helper against \\.\MacSnd0 (opens/closes a short-lived handle).
BOOL MacSndQueryDevice(
    ULONG Ioctl,
    const VOID *InBuf,
    ULONG InLen,
    VOID *OutBuf,
    ULONG OutLen,
    PULONG OutReturned
    );

// Synchronous IOCTL helper on an already-open OVERLAPPED handle.
BOOL MacSndIoctlOverlapped(
    HANDLE hDev,
    ULONG Ioctl,
    const VOID *InBuf,
    ULONG InLen,
    VOID *OutBuf,
    ULONG OutLen,
    PULONG OutReturned
    );

// Check if kernel driver \\.\MacSnd0 is loaded and responsive.
BOOL MacSndIsPresent(VOID);

// Notify all open mixer clients when a control value changes.
VOID MacSndMixerNotifyControlChange(DWORD ControlId);
