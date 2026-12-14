#define WIN32_LEAN_AND_MEAN
#include <windows.h>
#include <winioctl.h>
#include <commctrl.h>
#include <prsht.h>
#include <cpl.h>
#include <mmsystem.h>
#include "ids.h"
#include "macinfo.h"
#include "../macsnddrv/inc/macsnd_ioctl.h"

static HINSTANCE module;
typedef struct {
    MAC_INFO info;
    BOOL connected;
    BOOL dirty[7];
    ULONG route;
    MACSND_MIXER_STATE mixer;
} PANEL;

#define text(id, value) SetDlgItemText(h, id, value)
#define send(id, msg, w, l) SendDlgItemMessage(h, id, msg, w, (LPARAM)(l))
#define enable(id, value) EnableWindow(GetDlgItem(h, id), value)
#define slider(id) ((ULONG)send(id, TBM_GETPOS, 0, 0))

static BOOL Device(LPCWSTR name, ULONG code, void *in, ULONG size, void *out, ULONG length) {
    DWORD bytes;
    HANDLE file = CreateFileW(name, size ? GENERIC_READ | GENERIC_WRITE : GENERIC_READ,
                              FILE_SHARE_READ | FILE_SHARE_WRITE, NULL, OPEN_EXISTING, 0, NULL);
    if (file == INVALID_HANDLE_VALUE) return FALSE;
    BOOL ok = DeviceIoControl(file, code, in, size, out, length, &bytes, NULL);
    CloseHandle(file);
    return ok && bytes == length;
}

static BOOL ReadInfo(MAC_INFO *info) {
    MAC_BOOT *b = &info->Firmware.Boot;
    ULONG i;
    if (!Device(L"\\\\.\\MacInfo", MAC_QUERY, NULL, 0, info, sizeof(*info)) ||
        info->Firmware.Count > MAC_ENTRIES) {
        ZeroMemory(info, sizeof(*info));
        return FALSE;
    }
    b->Model[sizeof(b->Model) - 1] = 0;
    b->BootDevice[sizeof(b->BootDevice) - 1] = 0;
    b->BootFile[sizeof(b->BootFile) - 1] = 0;
    b->AutoBoot[sizeof(b->AutoBoot) - 1] = 0;
    b->Input[sizeof(b->Input) - 1] = 0;
    b->Output[sizeof(b->Output) - 1] = 0;
    for (i = 0; i < info->Firmware.Count; i++)
        info->Firmware.Entries[i][sizeof(info->Firmware.Entries[i]) - 1] = 0;
    return TRUE;
}

static void Cooling(HWND h, MAC_INFO *info) {
    ULONG temp = info ? info->Temperature : 0;
    char buf[80];
    wsprintf(buf, "About %lu C  (thermal assist unit)", temp);
    text(TEMP, temp ? buf : "No reading available");
    if (info && info->FanPresent) {
        wsprintf(buf, "%lu RPM", info->FanRpm);
        text(FAN, buf);
    } else
        text(FAN, "No tachometer data");
}

static void General(HWND h, PANEL *p) {
    MAC_BOOT *b = &p->info.Firmware.Boot;
    MEMORYSTATUS mem;
    char buf[256];
    ULONG family = p->info.Pvr >> 16, l2 = b->L2;
    const char *cpu = "PowerPC";
    const char *model = "Power Macintosh";
    int icon = CLASSIC;
    HKEY key;
    DWORD mhz = 0, type, len = sizeof(mhz);
    switch (family) {
    case 8:
        cpu = "PowerPC 750 (G3)";
        break;
    case 0x7000:
        cpu = "PowerPC 750FX (G3)";
        break;
    case 12:
        cpu = "PowerPC 7400 (G4)";
        break;
    case 0x800c:
        cpu = "PowerPC 7410 (G4)";
        break;
    case 0x8000:
        cpu = "PowerPC 7450 (G4)";
        break;
    case 0x8001:
        cpu = "PowerPC 7455 (G4)";
        break;
    case 0x8002:
        cpu = "PowerPC 7447/7457 (G4)";
        break;
    }
    if (!lstrcmp(b->Model, "PowerMac3,1")) {
        model = "Power Mac G4 (AGP Graphics)";
        icon = TOWER;
    } else if (!lstrcmp(b->Model, "PowerMac2,1") || !lstrcmp(b->Model, "PowerMac2,2") ||
               !lstrcmp(b->Model, "PowerMac4,1")) {
        model = "iMac G3 (Slot Loading)";
        icon = IMAC;
    }
    send(MODEL, STM_SETICON, (WPARAM)LoadIcon(module, MAKEINTRESOURCE(icon)), 0);
    wsprintf(buf, "%s    %s", model, b->Model);
    text(MACHINE, buf);
    mem.dwLength = sizeof(mem);
    GlobalMemoryStatus(&mem);
    wsprintf(buf, "%lu MB of RAM", (mem.dwTotalPhys + 524288u) >> 20);
    text(MEMORY, buf);
    wsprintf(buf, "%s    PVR %08lX", cpu, p->info.Pvr);
    if (!p->connected) lstrcpy(buf, "Unavailable");
    if (!RegOpenKeyEx(HKEY_LOCAL_MACHINE, "HARDWARE\\DESCRIPTION\\System\\CentralProcessor\\0", 0,
                      KEY_QUERY_VALUE, &key)) {
        if (RegQueryValueEx(key, "~MHz", NULL, &type, (BYTE *)&mhz, &len) || type != REG_DWORD) mhz = 0;
        len = sizeof(buf);
        if (!p->connected && !RegQueryValueEx(key, "Identifier", NULL, &type, (BYTE *)buf, &len))
            buf[sizeof(buf) - 1] = 0;
        RegCloseKey(key);
    }
    text(CPU, buf);
    if (b->Clock) mhz = (b->Clock + 500000u) / 1000000u;
    wsprintf(buf, "%lu MHz", mhz);
    text(CLOCK, mhz ? buf : "Not reported");
    wsprintf(buf, "%lu KB instruction, %lu KB data", b->ICache / 1024, b->DCache / 1024);
    text(CACHE, b->ICache && b->DCache ? buf : "Not reported");
    if (family == 8 || family == 12 || family == 0x800c) {
        ULONG control = p->info.L2Control;
        if (!l2 && (control & 0x80000000u) && (control & 0x30000000u)) l2 = 131072u << ((control >> 28) & 3);
        wsprintf(buf, "%lu KB  (%s)", l2 / 1024, control & 0x80000000u ? "enabled" : "disabled");
    } else
        wsprintf(buf, "%lu KB", l2 / 1024);
    text(LEVEL2, l2 ? buf : "Not reported");
    Cooling(h, &p->info);
    OSVERSIONINFO version;
    version.dwOSVersionInfoSize = sizeof(version);
    lstrcpy(buf, "Windows NT");
    if (GetVersionEx(&version))
        wsprintf(buf, "Windows NT %lu.%lu    (Build %lu)", version.dwMajorVersion, version.dwMinorVersion,
                 version.dwBuildNumber & 0xffff);
    text(STATUSLINE, !p->connected ? "Install and start the MacInfo driver for hardware details."
                     : !b->Magic   ? "Start with updated Mac99 firmware for additional details."
                                   : buf);
    if (b->Magic) SetTimer(h, 1, 5000, NULL);
}

static int Gamma(BYTE factor) {
    HDC dc = GetDC(NULL);
    int value = ExtEscape(dc, MAC_GAMMA, factor ? 1 : 0, factor ? (char *)&factor : NULL, 0, NULL);
    ReleaseDC(NULL, dc);
    return value >= 7 && value <= 15 ? value : 0;
}

static void ShowFactor(HWND h) {
    char buf[48];
    ULONG factor = slider(CURVE);
    wsprintf(buf, "Gamma factor   %lu.%lu", factor / 10, factor % 10);
    text(VALUE, buf);
}

static void Monitor(HWND h) {
    char buf[128];
    HDC dc = GetDC(NULL);
    int factor = Gamma(0);
    int hz = GetDeviceCaps(dc, VREFRESH);
    wsprintf(buf, "%d by %d pixels,  %d bits per pixel", GetDeviceCaps(dc, HORZRES),
             GetDeviceCaps(dc, VERTRES), GetDeviceCaps(dc, BITSPIXEL) * GetDeviceCaps(dc, PLANES));
    if (hz > 1) wsprintf(buf + lstrlen(buf), ",  %d Hz", hz);
    ReleaseDC(NULL, dc);
    text(STATUSLINE, buf);
    send(CURVE, TBM_SETRANGE, TRUE, MAKELONG(7, 15));
    send(CURVE, TBM_SETPOS, TRUE, factor ? factor : 10);
    enable(CURVE, factor);
    if (factor) ShowFactor(h);
    text(COMMAND, factor
                      ? "Choose 1.0 for normal brightness. The setting lasts until the display mode changes."
                      : "Gamma requires the updated Rage 128 display driver in 16-bit or 32-bit color.");
}

static void Patches(DRAWITEMSTRUCT *d) {
    int i;
    RECT r = d->rcItem;
    DrawEdge(d->hDC, &r, EDGE_SUNKEN, BF_RECT | BF_ADJUST);
    for (i = 0; i < 16; i++) {
        RECT patch = r;
        BYTE c = i * 17;
        HBRUSH brush = CreateSolidBrush(RGB(c, c, c));
        patch.left = r.left + (r.right - r.left) * i / 16;
        patch.right = r.left + (r.right - r.left) * (i + 1) / 16;
        FillRect(d->hDC, &patch, brush);
        DeleteObject(brush);
    }
}

static BOOL Mixer(MACSND_MIXER_STATE *m) {
    return Device(MACSND_USER_PATH_W, IOCTL_MACSND_GET_MIXER, NULL, 0, m, sizeof(*m));
}

static void Sound(HWND h, PANEL *p) {
    BOOL ok = Mixer(&p->mixer);
    BOOL route = ok && Device(MACSND_USER_PATH_W, IOCTL_MACSND_GET_ROUTE, NULL, 0, &p->route, 4);
    send(OUTPUT, CB_ADDSTRING, 0, "Automatic (use jack detection)");
    send(OUTPUT, CB_ADDSTRING, 0, "Internal speaker only");
    send(OUTPUT, CB_ADDSTRING, 0, "Headphones or line out only");
    send(OUTPUT, CB_SETCURSEL, p->route, 0);
    enable(OUTPUT, route);
    enable(LEFTVOL, ok);
    enable(RIGHTVOL, ok);
    enable(MUTED, ok);
    enable(ACTION, ok);
    text(STATUSLINE, !ok                         ? "The MacSnd driver is unavailable."
                     : !route                    ? "Update MacSnd for manual output selection."
                     : p->mixer.HeadphonePlugged ? "Headphones or line out connected."
                                                 : "Headphone jack empty.");
    send(LEFTVOL, TBM_SETRANGE, TRUE, MAKELONG(0, 15));
    send(RIGHTVOL, TBM_SETRANGE, TRUE, MAKELONG(0, 15));
    send(LEFTVOL, TBM_SETPOS, TRUE, (p->mixer.MasterVolLeft + 2184) / 4369);
    send(RIGHTVOL, TBM_SETPOS, TRUE, (p->mixer.MasterVolRight + 2184) / 4369);
    CheckDlgButton(h, MUTED, p->mixer.MasterMute);
}

static BOOL ApplySound(HWND h, PANEL *p) {
    MACSND_MIXER_STATE m = p->mixer;
    ULONG route = (ULONG)send(OUTPUT, CB_GETCURSEL, 0, 0);
    m.Mask = MACSND_MIX_MASTER_MUTE | MACSND_MIX_MASTER_VOL;
    m.MasterVolLeft = slider(LEFTVOL) * 4369;
    m.MasterVolRight = slider(RIGHTVOL) * 4369;
    m.MasterMute = IsDlgButtonChecked(h, MUTED);
    if (!Device(MACSND_USER_PATH_W, IOCTL_MACSND_SET_MIXER, &m, sizeof(m), NULL, 0)) return FALSE;
    if (route != p->route && !Device(MACSND_USER_PATH_W, IOCTL_MACSND_SET_ROUTE, &route, 4, NULL, 0)) {
        p->mixer.Mask = m.Mask;
        Device(MACSND_USER_PATH_W, IOCTL_MACSND_SET_MIXER, &p->mixer, sizeof(m), NULL, 0);
        return FALSE;
    }
    p->route = route;
    p->mixer = m;
    return TRUE;
}

// Use NT's privilege-checked ARC service. Only one menu index is ever written.
#ifdef DECLARE_TEST_STUBS
#define NATIVE_IMPORT
#else
#define NATIVE_IMPORT __declspec(dllimport)
#endif
typedef struct {
    USHORT length, capacity;
    WCHAR *data;
} NATIVE_STRING;
NATIVE_IMPORT LONG WINAPI NtSetSystemEnvironmentValue(NATIVE_STRING *, NATIVE_STRING *);
NATIVE_IMPORT LONG WINAPI NtQuerySystemEnvironmentValue(NATIVE_STRING *, WCHAR *, USHORT, USHORT *);
NATIVE_IMPORT LONG WINAPI RtlAdjustPrivilege(ULONG, BYTE, BYTE, BYTE *);

static BOOL DefaultEntry(BOOL write, ULONG *index) {
    WCHAR name[] = L"MACDEFAULT", value[4];
    NATIVE_STRING key = {sizeof(name) - 2, sizeof(name), name}, data = {2, sizeof(value), value};
    BYTE previous, ignored;
    USHORT bytes = 0;
    LONG status;
    if (RtlAdjustPrivilege(22, TRUE, FALSE, &previous) < 0) return FALSE;
    if (write) {
        value[0] = (WCHAR)('0' + *index);
        value[1] = 0;
        status = NtSetSystemEnvironmentValue(&key, &data);
    } else {
        status = NtQuerySystemEnvironmentValue(&key, value, sizeof(value), &bytes);
        if (status >= 0 && bytes >= 2 && value[0] >= '0' && value[0] < '0' + MAC_ENTRIES)
            *index = value[0] - '0';
    }
    RtlAdjustPrivilege(22, previous, FALSE, &ignored);
    return status >= 0;
}

static void Startup(HWND h, MAC_FIRMWARE *fw) {
    ULONG i, initial = fw->Selected;
    for (i = 0; i < fw->Count; i++)
        send(ENTRIES, LB_ADDSTRING, 0, fw->Entries[i]);
    if (fw->Count) DefaultEntry(FALSE, &initial);
    send(ENTRIES, LB_SETCURSEL, initial < fw->Count ? initial : 0, 0);
    send(ENTRIES, LB_SETHORIZONTALEXTENT, 850, 0);
    enable(ENTRIES, fw->Count > 1);
    text(STATUSLINE,
         !fw->Boot.Magic ? "Requires MacInfo and the updated Mac99 boot files."
         : !fw->Count    ? "ARC reported no installed startup entries."
         : fw->Count == 1
             ? "There is only one startup entry."
             : "Changes take effect at the next ARC startup. Administrator privileges are required.");
}

static const char *keys[] = {"boot-device", "boot-file", "auto-boot?", "input-device", "output-device"};
static void ShowVariable(HWND h, MAC_BOOT *boot) {
    const char *values[] = {boot->BootDevice, boot->BootFile, boot->AutoBoot, boot->Input, boot->Output};
    int i = (int)send(KEYLIST, CB_GETCURSEL, 0, 0);
    if (i < 0 || i >= 5) return;
    text(STATUSLINE, values[i][0]  ? values[i]
                     : boot->Magic ? "(empty or unavailable)"
                                   : "(no firmware data)");
    text(VALUE, values[i]);
}

static void Command(HWND h) {
    char value[160], buf[200];
    int i = (int)send(KEYLIST, CB_GETCURSEL, 0, 0);
    if (i < 0 || i >= 5) return;
    GetDlgItemText(h, VALUE, value, sizeof(value));
    if (!value[0]) {
        text(COMMAND, "");
        return;
    }
    if (i == 2 && lstrcmp(value, "true") && lstrcmp(value, "false")) {
        text(COMMAND, "Enter true or false.");
        return;
    }
    wsprintf(buf, "setenv %s %s", keys[i], value);
    text(COMMAND, buf);
}

static HTREEITEM Item(HWND tree, HTREEITEM parent, char *name) {
    TV_INSERTSTRUCT item;
    ZeroMemory(&item, sizeof(item));
    item.hParent = parent;
    item.hInsertAfter = TVI_LAST;
    item.item.mask = TVIF_TEXT;
    item.item.pszText = name;
    return TreeView_InsertItem(tree, &item);
}

static BOOL ReadTree(MAC_TREE *tree) {
    return tree && Device(L"\\\\.\\MacUsbTree", MAC_USB_QUERY, NULL, 0, tree, sizeof(*tree)) &&
           tree->Count <= 128;
}

static void Usb(HWND h) {
    HWND view = GetDlgItem(h, DEVICES);
    char buf[200];
    MAC_TREE *tree = LocalAlloc(LPTR, sizeof(*tree));
    TreeView_DeleteAllItems(view);
    if (ReadTree(tree)) {
        ULONG c, i, pass;
        for (c = 0; c < 4; c++) {
            HTREEITEM items[32];
            if (!(tree->Active & (1u << c))) continue;
            ZeroMemory(items, sizeof(items));
            wsprintf(buf, "OHCI controller %lu", c + 1);
            items[0] = Item(view, TVI_ROOT, buf);
            // Address reuse can put a child before its parent.
            for (pass = 0; pass < 32; pass++) {
                BOOL added = FALSE;
                for (i = 0; i < tree->Count; i++) {
                    MAC_NODE *n = &tree->Nodes[i];
                    if (n->Controller != c || n->Address >= 32 || n->Parent >= 32 || items[n->Address] ||
                        !items[n->Parent])
                        continue;
                    n->Name[sizeof(n->Name) - 1] = 0;
                    wsprintf(buf, "Port %u: %s%s%s%s  [%04X:%04X]  %s", n->Port,
                             n->Name[0] ? n->Name
                             : n->Hub   ? "Hub"
                                        : "USB device",
                             n->Keyboard ? " (keyboard)" : "", n->Mouse ? " (mouse)" : "",
                             n->Hub && n->Name[0] ? " (hub)" : "", n->Vendor, n->Product,
                             n->LowSpeed ? "1.5 Mbps" : "12 Mbps");
                    items[n->Address] = Item(view, items[n->Parent], buf);
                    TreeView_Expand(view, items[n->Parent], TVE_EXPAND);
                    added = TRUE;
                }
                if (!added) break;
            }
        }
        wsprintf(buf, "%lu USB device%s connected.", tree->Count, tree->Count == 1 ? "" : "s");
        text(STATUSLINE, tree->Active ? buf : "No active USB controllers.");
    } else
        text(STATUSLINE, "Install the updated MacUsb driver and restart Windows.");
    if (tree) LocalFree(tree);
}

static const char *MemoryTest(void) {
    volatile ULONG *block = VirtualAlloc(NULL, 262144, MEM_RESERVE | MEM_COMMIT, PAGE_READWRITE);
    ULONG i, mask;
    BOOL ok = TRUE;
    if (!block) return "Skipped (allocation failed)";
    for (mask = 0; mask < 2; mask++) {
        ULONG bits = mask ? 0xaaaaaaaa : 0x55555555;
        for (i = 0; i < 65536; i++)
            block[i] = bits ^ i;
        for (i = 0; i < 65536; i++)
            if (block[i] != (bits ^ i)) ok = FALSE;
    }
    VirtualFree((PVOID)block, 0, MEM_RELEASE);
    return ok ? "Passed" : "Data mismatch";
}

static void Diagnostics(HWND h) {
    char buf[512];
    MAC_INFO info;
    MACSND_MIXER_STATE mixer;
    MAC_TREE *tree = LocalAlloc(LPTR, sizeof(*tree));
    LARGE_INTEGER first, last;
    BOOL ok = QueryPerformanceCounter(&first);
    Sleep(30);
    ok = ok && QueryPerformanceCounter(&last) && last.QuadPart > first.QuadPart;
    BOOL cpu = ReadInfo(&info);
    wsprintf(buf,
             "Memory pattern (256 KB):  %s\r\nPerformance counter:  %s\r\n"
             "Processor ID:  %s\r\nMac99 firmware:  %s\r\nUSB controller:  %s\r\n"
             "Audio mixer:  %s\r\nDisplay gamma:  %s",
             MemoryTest(), ok ? "Advancing" : "Check failed", cpu && info.Pvr ? "Read" : "Unavailable",
             cpu && info.Firmware.Boot.Magic ? "Present" : "Unavailable",
             ReadTree(tree) && tree->Active ? "Active" : "Unavailable",
             Mixer(&mixer) ? "Responding" : "Unavailable", Gamma(0) ? "Supported" : "Unavailable");
    text(REPORT, buf);
    text(STATUSLINE, "Tests complete.");
    if (tree) LocalFree(tree);
}

#ifdef _WIN64
#define RESULT INT_PTR
#define Store(h, id, v) SetWindowLongPtr(h, id, (LONG_PTR)(v))
#define Load(h, id) GetWindowLongPtr(h, id)
#else
#define RESULT BOOL
#define Store(h, id, v) SetWindowLong(h, id, (LONG)(v))
#define Load(h, id) GetWindowLong(h, id)
#define DWLP_USER DWL_USER
#define DWLP_MSGRESULT DWL_MSGRESULT
#endif

static RESULT CALLBACK Page(HWND h, UINT msg, WPARAM w, LPARAM l) {
    PROPSHEETPAGE *page = (PROPSHEETPAGE *)Load(h, DWLP_USER);
    if (msg == WM_INITDIALOG) {
        page = (PROPSHEETPAGE *)l;
        Store(h, DWLP_USER, page);
    }
    if (!page) return FALSE;
    PANEL *p = (PANEL *)page->lParam;
    int id = LOWORD((LPARAM)page->pszTemplate);
    BOOL *dirty = &p->dirty[id - GENERAL];
    if (msg == WM_INITDIALOG) {
        int i;
        switch (id) {
        case GENERAL:
            General(h, p);
            break;
        case MONITOR:
            Monitor(h);
            break;
        case SOUND:
            Sound(h, p);
            break;
        case STARTUP:
            Startup(h, &p->info.Firmware);
            break;
        case FIRMWARE:
            for (i = 0; i < 5; i++)
                send(KEYLIST, CB_ADDSTRING, 0, keys[i]);
            send(KEYLIST, CB_SETCURSEL, 0, 0);
            send(VALUE, EM_LIMITTEXT, 159, 0);
            ShowVariable(h, &p->info.Firmware.Boot);
            break;
        case USB:
            Usb(h);
            break;
        case TESTS:
            text(REPORT, "Select Run tests to begin.");
            break;
        }
        return TRUE;
    }
    if (msg == WM_TIMER && id == GENERAL && IsWindowVisible(h)) {
        MAC_INFO info;
        Cooling(h, ReadInfo(&info) ? &info : NULL);
        return TRUE;
    }
    if (msg == WM_DRAWITEM && w == PATCHES) {
        Patches((DRAWITEMSTRUCT *)l);
        return TRUE;
    }
    if (msg == WM_COMMAND) {
        if (LOWORD(w) == ACTION) {
            if (id == USB) Usb(h);
            if (id == TESTS) Diagnostics(h);
            if (id == SOUND && !PlaySound("SystemAsterisk", NULL, SND_ALIAS | SND_ASYNC))
                MessageBox(h, "Windows could not play the test sound.", "Macintosh", MB_ICONEXCLAMATION);
            if (id == MONITOR) {
                char exe[MAX_PATH + 32];
                exe[0] = '"';
                UINT len = GetSystemDirectory(exe + 1, MAX_PATH);
                if (len && len < MAX_PATH) {
                    lstrcat(exe, "\\control.exe\" desk.cpl");
                    if (WinExec(exe, SW_SHOW) < 32)
                        MessageBox(h, "Cannot open Display Properties.", "Macintosh", MB_ICONEXCLAMATION);
                }
            }
            return TRUE;
        }
        if (LOWORD(w) == KEYLIST && HIWORD(w) == CBN_SELCHANGE) ShowVariable(h, &p->info.Firmware.Boot);
        if (LOWORD(w) == VALUE && HIWORD(w) == EN_CHANGE) Command(h);
        if ((LOWORD(w) == OUTPUT && HIWORD(w) == CBN_SELCHANGE) ||
            (LOWORD(w) == MUTED && HIWORD(w) == BN_CLICKED) ||
            (LOWORD(w) == ENTRIES && HIWORD(w) == LBN_SELCHANGE))
            *dirty = TRUE;
        else
            return FALSE;
    } else if (msg == WM_HSCROLL && (id == MONITOR || id == SOUND)) {
        if (id == MONITOR) ShowFactor(h);
        *dirty = TRUE;
    } else if (msg == WM_NOTIFY && ((NMHDR *)l)->code == PSN_APPLY) {
        BOOL ok = TRUE;
        if (*dirty) {
            if (id == MONITOR) ok = Gamma((BYTE)slider(CURVE)) != 0;
            if (id == SOUND) ok = ApplySound(h, p);
            if (id == STARTUP) {
                ULONG index = (ULONG)send(ENTRIES, LB_GETCURSEL, 0, 0);
                ok = index < p->info.Firmware.Count && DefaultEntry(TRUE, &index);
            }
        }
        if (ok)
            *dirty = FALSE;
        else
            MessageBox(h,
                       id == STARTUP ? "Cannot save the ARC startup entry. Check your system environment "
                                       "privilege and the ARC disk."
                                     : "The driver could not apply these settings.",
                       "Macintosh", MB_ICONEXCLAMATION);
        Store(h, DWLP_MSGRESULT, ok ? PSNRET_NOERROR : PSNRET_INVALID);
        return TRUE;
    } else
        return FALSE;
    PropSheet_Changed(GetParent(h), h);
    return TRUE;
}

static int Show(HWND owner) {
    PROPSHEETPAGE pages[7];
    PROPSHEETHEADER sheet;
    PANEL p;
    int i;
    InitCommonControls();
    ZeroMemory(&p, sizeof(p));
    p.connected = ReadInfo(&p.info);
    ZeroMemory(pages, sizeof(pages));
    for (i = 0; i < 7; i++) {
        pages[i].dwSize = sizeof(pages[i]);
        pages[i].hInstance = module;
        pages[i].pszTemplate = MAKEINTRESOURCE(GENERAL + i);
        pages[i].pfnDlgProc = Page;
        pages[i].lParam = (LPARAM)&p;
    }
    ZeroMemory(&sheet, sizeof(sheet));
    sheet.dwSize = sizeof(sheet);
    sheet.dwFlags = PSH_PROPSHEETPAGE | PSH_USEICONID;
    sheet.hwndParent = owner;
    sheet.hInstance = module;
    sheet.pszIcon = MAKEINTRESOURCE(CLASSIC);
    sheet.pszCaption = "Macintosh Properties";
    sheet.nPages = 7;
    sheet.ppsp = pages;
    return (int)PropertySheet(&sheet);
}

LONG CALLBACK CPlApplet(HWND owner, UINT msg, LPARAM a, LPARAM b) {
    switch (msg) {
    case CPL_INIT:
    case CPL_GETCOUNT:
        return 1;
    case CPL_INQUIRE: {
        CPLINFO *info = (CPLINFO *)b;
        info->idIcon = CLASSIC;
        info->idName = 1;
        info->idInfo = 2;
        info->lData = 0;
        break;
    }
    case CPL_DBLCLK:
        if (Show(owner) < 0)
            MessageBox(owner, "Could not create Macintosh Properties.", "Macintosh", MB_ICONSTOP);
        break;
    }
    return 0;
}

BOOL WINAPI DllMain(HINSTANCE instance, DWORD reason, LPVOID reserved) {
    if (reason == DLL_PROCESS_ATTACH) module = instance;
    return TRUE;
}
