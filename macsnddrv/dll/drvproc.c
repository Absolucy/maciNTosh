// DllMain, DriverProc, SCM service install/remove, and shared IOCTL helpers for macsnd.dll.
#include "macsnd_dll.h"
#ifndef MACSND_NO_SCM_INSTALL
#include <winsvc.h>
#endif

#define MACSND_SERVICE_NAME_W   L"macsnd"
#define MACSND_SERVICE_DISP_W   L"Apple PowerMac AWACS/Screamer Audio Driver"
#define MACSND_SERVICE_BIN_W    L"\\SystemRoot\\System32\\drivers\\macsnd.sys"

BOOL WINAPI DllMain(HINSTANCE hInst, DWORD Reason, LPVOID Reserved) {
    UNREFERENCED_PARAMETER(Reserved);
    if (Reason == DLL_PROCESS_ATTACH) {
        DisableThreadLibraryCalls(hInst);
    }
    return TRUE;
}

BOOL MacSndIoctlOverlapped(
    HANDLE hDev,
    ULONG Ioctl,
    const VOID *InBuf,
    ULONG InLen,
    VOID *OutBuf,
    ULONG OutLen,
    PULONG OutReturned
    )
{
    OVERLAPPED ovl;
    DWORD returned = 0;
    BOOL ok;

    ZeroMemory(&ovl, sizeof(ovl));
    ovl.hEvent = CreateEventW(NULL, TRUE, FALSE, NULL);
    if (ovl.hEvent == NULL) {
        return FALSE;
    }

    ok = DeviceIoControl(
        hDev,
        Ioctl,
        (LPVOID)InBuf,
        InLen,
        OutBuf,
        OutLen,
        &returned,
        &ovl
        );
    if (!ok) {
        if (GetLastError() == ERROR_IO_PENDING) {
            ok = GetOverlappedResult(hDev, &ovl, &returned, TRUE);
        }
    }

    CloseHandle(ovl.hEvent);
    if (OutReturned != NULL) {
        *OutReturned = returned;
    }
    return ok;
}

BOOL MacSndQueryDevice(
    ULONG Ioctl,
    const VOID *InBuf,
    ULONG InLen,
    VOID *OutBuf,
    ULONG OutLen,
    PULONG OutReturned
    )
{
    HANDLE hDev;
    DWORD returned = 0;
    BOOL ok;

    hDev = CreateFileW(
        MACSND_USER_PATH_W,
        GENERIC_READ | GENERIC_WRITE,
        FILE_SHARE_READ | FILE_SHARE_WRITE,
        NULL,
        OPEN_EXISTING,
        0,
        NULL
        );
    if (hDev == INVALID_HANDLE_VALUE) {
        return FALSE;
    }

    ok = DeviceIoControl(
        hDev,
        Ioctl,
        (LPVOID)InBuf,
        InLen,
        OutBuf,
        OutLen,
        &returned,
        NULL
        );
    CloseHandle(hDev);
    if (OutReturned != NULL) {
        *OutReturned = returned;
    }
    return ok;
}

BOOL MacSndIsPresent(VOID) {
    MACSND_CAPS caps;
    ULONG ret = 0;
    return MacSndQueryDevice(IOCTL_MACSND_GET_CAPS, NULL, 0, &caps, sizeof(caps), &ret)
        && ret >= sizeof(MACSND_CAPS);
}

#ifndef MACSND_NO_SCM_INSTALL
static LRESULT MacSndInstallService(VOID) {
    SC_HANDLE hScm;
    SC_HANDLE hSvc;
    BOOL started = FALSE;

    hScm = OpenSCManagerW(NULL, NULL, SC_MANAGER_ALL_ACCESS);
    if (hScm == NULL) {
        return DRVCNF_CANCEL;
    }

    hSvc = CreateServiceW(
        hScm,
        MACSND_SERVICE_NAME_W,
        MACSND_SERVICE_DISP_W,
        SERVICE_ALL_ACCESS,
        SERVICE_KERNEL_DRIVER,
        SERVICE_SYSTEM_START,
        SERVICE_ERROR_NORMAL,
        MACSND_SERVICE_BIN_W,
        L"Base",
        NULL,
        NULL,
        NULL,
        NULL
        );
    if (hSvc == NULL && GetLastError() == ERROR_SERVICE_EXISTS) {
        hSvc = OpenServiceW(hScm, MACSND_SERVICE_NAME_W, SERVICE_ALL_ACCESS);
        if (hSvc != NULL) {
            ChangeServiceConfigW(
                hSvc,
                SERVICE_KERNEL_DRIVER,
                SERVICE_SYSTEM_START,
                SERVICE_ERROR_NORMAL,
                MACSND_SERVICE_BIN_W,
                L"Base",
                NULL,
                NULL,
                NULL,
                NULL,
                MACSND_SERVICE_DISP_W
                );
        }
    }

    if (hSvc != NULL) {
        if (StartServiceW(hSvc, 0, NULL) || GetLastError() == ERROR_SERVICE_ALREADY_RUNNING) {
            started = TRUE;
        }
        CloseServiceHandle(hSvc);
    }

    CloseServiceHandle(hScm);
    return started ? DRVCNF_OK : DRVCNF_RESTART;
}

static LRESULT MacSndRemoveService(VOID) {
    SC_HANDLE hScm;
    SC_HANDLE hSvc;
    SERVICE_STATUS svcStatus;

    hScm = OpenSCManagerW(NULL, NULL, SC_MANAGER_ALL_ACCESS);
    if (hScm == NULL) {
        return DRVCNF_OK;
    }

    hSvc = OpenServiceW(hScm, MACSND_SERVICE_NAME_W, SERVICE_ALL_ACCESS);
    if (hSvc != NULL) {
        ControlService(hSvc, SERVICE_CONTROL_STOP, &svcStatus);
        DeleteService(hSvc);
        CloseServiceHandle(hSvc);
    }

    CloseServiceHandle(hScm);
    return DRVCNF_RESTART;
}
#endif

LRESULT APIENTRY DriverProc(
    DWORD dwDriverId,
    HDRVR hDriver,
    UINT uMsg,
    LPARAM lParam1,
    LPARAM lParam2
    )
{
    switch (uMsg) {
    case DRV_LOAD:
    case DRV_FREE:
    case DRV_ENABLE:
    case DRV_DISABLE:
    case DRV_OPEN:
    case DRV_CLOSE:
        return 1L;

    case DRV_QUERYCONFIGURE:
        return 0L;

    case DRV_CONFIGURE:
        return DRVCNF_OK;

    case DRV_INSTALL:
#ifndef MACSND_NO_SCM_INSTALL
        return MacSndInstallService();
#else
        return DRVCNF_OK;
#endif

    case DRV_REMOVE:
#ifndef MACSND_NO_SCM_INSTALL
        return MacSndRemoveService();
#else
        return DRVCNF_OK;
#endif

    default:
        return DefDriverProc(dwDriverId, hDriver, uMsg, lParam1, lParam2);
    }
}
