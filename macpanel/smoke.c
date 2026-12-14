// Host-only property sheet test. Replace device and ARC calls with fixtures.
// Build with "make smoke" using x64 MinGW and run build/smoke.exe under Wine.
#define WIN32_LEAN_AND_MEAN
#include <windows.h>
#include <winioctl.h>
#include <commctrl.h>
#include <prsht.h>
#include <cpl.h>
#include "ids.h"
#include <assert.h>
#include <stdio.h>
#include "macinfo.h"
#include "../macsnddrv/inc/macsnd_ioctl.h"
static BOOL connected = TRUE, exercised, oversized;
static BYTE factor = 10;
static ULONG selected, route;

BOOL Fixture(DWORD code, void *input, void *out, DWORD size, DWORD *returned) {
    *returned = size;
    if (!connected) return FALSE;
    if (size) ZeroMemory(out, size);
    switch (code) {
    case MAC_QUERY: {
        MAC_INFO *info = out;
        MAC_BOOT *b = &info->Firmware.Boot;
        info->Pvr = 0x000c0209;
        info->L2Control = 0xb0000000;
        info->Temperature = 41;
        b->Magic = MAC_BOOT_MAGIC;
        b->Clock = 450000000;
        b->ICache = b->DCache = 32768;
        lstrcpy(b->Model, "PowerMac3,1");
        lstrcpy(b->BootDevice, "hd:3,\\\\:tbxi");
        info->Firmware.Count = 2;
        lstrcpy(info->Firmware.Entries[0], "Windows NT Workstation    multi(0)disk(0)rdisk(0)partition(2)");
        lstrcpy(info->Firmware.Entries[1], "Windows NT Server    multi(0)disk(0)rdisk(1)partition(2)");
        break;
    }
    case MAC_USB_QUERY: {
        MAC_TREE *tree = out;
        tree->Active = 3;
        tree->Count = oversized ? 129 : 3;
        tree->Nodes[0] = (MAC_NODE){0, 2, 1, 1, 1, 0, 1, 0, 0x05ac, 0x0201, "Apple USB"};
        tree->Nodes[1] = (MAC_NODE){0, 1, 0, 1, 0, 1, 0, 0, 0x05ac, 0x1001, "Apple"};
        tree->Nodes[2] = (MAC_NODE){1, 1, 0, 2, 1, 0, 0, 1, 0x05ac, 0x0301, "Apple USB"};
        break;
    }
    case IOCTL_MACSND_GET_MIXER: {
        MACSND_MIXER_STATE *m = out;
        m->MasterVolLeft = m->MasterVolRight = 40000;
        break;
    }
    case IOCTL_MACSND_GET_ROUTE:
        *(ULONG *)out = route;
        break;
    case IOCTL_MACSND_SET_ROUTE:
        route = *(ULONG *)input;
        break;
    case IOCTL_MACSND_SET_MIXER:
        break;
    default:
        return FALSE;
    }
    return TRUE;
}

int EscapeFixture(const char *input) {
    if (!connected) return 0;
    if (input) factor = *input;
    return factor;
}
typedef struct {
    USHORT length, capacity;
    WCHAR *data;
} NATIVE_STRING;

extern LONG CALLBACK CPlApplet(HWND, UINT, LPARAM, LPARAM);
extern BOOL WINAPI DllMain(HINSTANCE, DWORD, LPVOID);
#define send(id, msg, w, l) SendDlgItemMessage(h, id, msg, w, (LPARAM)(l))

LONG WINAPI FakeSet(NATIVE_STRING *key, NATIVE_STRING *data) {
    assert(!lstrcmpW(key->data, L"MACDEFAULT"));
    selected = data->data[0] - '0';
    return 0;
}
LONG WINAPI FakeQuery(NATIVE_STRING *key, WCHAR *data, USHORT size, USHORT *bytes) {
    *bytes = 2;
    *data = '0' + selected;
    return 0;
}
LONG WINAPI FakePrivilege(ULONG privilege, BYTE enable, BYTE thread, BYTE *previous) {
    *previous = 0;
    return 0;
}

static HWND Select(HWND sheet, int index) {
    PropSheet_SetCurSel(sheet, NULL, index - GENERAL);
    HWND h = PropSheet_GetCurrentPageHwnd(sheet);
    assert(h);
    return h;
}

static void CALLBACK Exercise(HWND unused, UINT message, UINT_PTR timer, DWORD now) {
    HWND sheet = FindWindow("#32770", "Macintosh Properties");
    if (!sheet) return;
    KillTimer(NULL, timer);
    exercised = TRUE;
    char buf[512];
    HWND h = Select(sheet, GENERAL);
    GetDlgItemText(h, CLOCK, buf, sizeof(buf));
    if (connected) assert(!lstrcmp(buf, "450 MHz"));
    h = Select(sheet, MONITOR);
    assert(!!IsWindowEnabled(GetDlgItem(h, CURVE)) == connected);
    if (connected) {
        send(CURVE, TBM_SETPOS, TRUE, 12);
        SendMessage(h, WM_HSCROLL, 0, (LPARAM)GetDlgItem(h, CURVE));
    }
    h = Select(sheet, SOUND);
    assert(!!IsWindowEnabled(GetDlgItem(h, OUTPUT)) == connected);
    if (connected) {
        send(OUTPUT, CB_SETCURSEL, 2, 0);
        SendMessage(h, WM_COMMAND, MAKEWPARAM(OUTPUT, CBN_SELCHANGE), 0);
    }
    h = Select(sheet, STARTUP);
    assert(send(ENTRIES, LB_GETCOUNT, 0, 0) == (connected ? 2 : 0));
    if (connected) {
        send(ENTRIES, LB_SETCURSEL, 1, 0);
        SendMessage(h, WM_COMMAND, MAKEWPARAM(ENTRIES, LBN_SELCHANGE), 0);
        assert(selected == 0 && route == 0 && factor == 10);
        PropSheet_Apply(sheet);
        assert(selected == 1 && route == 2 && factor == 12);
    }
    h = Select(sheet, FIRMWARE);
    SetDlgItemText(h, VALUE, "hd:3");
    GetDlgItemText(h, COMMAND, buf, sizeof(buf));
    assert(!lstrcmp(buf, "setenv boot-device hd:3"));
    send(KEYLIST, CB_SETCURSEL, 2, 0);
    SendMessage(h, WM_COMMAND, MAKEWPARAM(KEYLIST, CBN_SELCHANGE), 0);
    SetDlgItemText(h, VALUE, "maybe");
    GetDlgItemText(h, COMMAND, buf, sizeof(buf));
    assert(!lstrcmp(buf, "Enter true or false."));
    SetDlgItemText(h, VALUE, "false");
    GetDlgItemText(h, COMMAND, buf, sizeof(buf));
    assert(!lstrcmp(buf, "setenv auto-boot? false"));
    h = Select(sheet, USB);
    assert(TreeView_GetCount(GetDlgItem(h, DEVICES)) == (connected ? 5 : 0));
    if (connected) {
        oversized = TRUE;
        send(ACTION, BM_CLICK, 0, 0);
        assert(TreeView_GetCount(GetDlgItem(h, DEVICES)) == 0);
        oversized = FALSE;
        send(ACTION, BM_CLICK, 0, 0);
        assert(TreeView_GetCount(GetDlgItem(h, DEVICES)) == 5);
    }
    h = Select(sheet, TESTS);
    send(ACTION, BM_CLICK, 0, 0);
    GetDlgItemText(h, REPORT, buf, sizeof(buf));
    assert(strstr(buf, "Passed"));
    if (connected) {
        h = Select(sheet, MONITOR);
        send(CURVE, TBM_SETPOS, TRUE, 7);
        SendMessage(h, WM_HSCROLL, 0, (LPARAM)GetDlgItem(h, CURVE));
    }
    PropSheet_PressButton(sheet, PSBTN_CANCEL);
}

int main(int argc, char **argv) {
    CPLINFO info;
    assert(DllMain(GetModuleHandle(NULL), DLL_PROCESS_ATTACH, NULL));
    assert(CPlApplet(NULL, CPL_INIT, 0, 0));
    assert(CPlApplet(NULL, CPL_GETCOUNT, 0, 0) == 1);
    CPlApplet(NULL, CPL_INQUIRE, 0, (LPARAM)&info);
    assert(info.idIcon == CLASSIC && info.idName == 1 && info.idInfo == 2);
    if (argc > 1) return CPlApplet(NULL, CPL_DBLCLK, 0, 0);
    for (connected = TRUE; connected >= 0; connected--) {
        exercised = FALSE;
        assert(SetTimer(NULL, 0, 200, Exercise));
        CPlApplet(NULL, CPL_DBLCLK, 0, 0);
        assert(exercised && factor == 12);
    }
    puts("Macintosh property sheet checks passed");
    return 0;
}
