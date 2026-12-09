// USB boot-protocol keyboard port driver for NT4 (feeds kbdclass).
// USB HID usage to PS/2 Set 1 scancode tables adapted from
// Wack0/entii-for-workcubes iosusbdrv/source/keyboard.c (GPL-2.0).
#define DEVL 1
#include <ntddk.h>
#include <kbdmou.h>
#include <stdio.h>
#include "keyboard.h"

#define SIZEOF_ARRAY(x) (sizeof((x)) / sizeof((x)[0]))
#define BIT(x) (1u << (x))

enum {
    CONVERT_TYPE_KEY_UP = 0,
    CONVERT_TYPE_KEY_DOWN = 1
};

enum {
    SECONDARY_PAD = 0,
    SECONDARY_MOD = 1,
    SECONDARY_VEN = 2,
    SECONDARY_PRSC = 3
};

enum {
    KEY_MODIFIER_LCTRL = BIT(0),
    KEY_MODIFIER_LSHIFT = BIT(1),
    KEY_MODIFIER_LALT = BIT(2),
    KEY_MODIFIER_LWIN = BIT(3),
    KEY_MODIFIER_RCTRL = BIT(4),
    KEY_MODIFIER_RSHIFT = BIT(5),
    KEY_MODIFIER_RALT = BIT(6),
    KEY_MODIFIER_RWIN = BIT(7),

    KEY_MODIFIER_CTRL = KEY_MODIFIER_LCTRL | KEY_MODIFIER_RCTRL,
    KEY_MODIFIER_SHIFT = KEY_MODIFIER_LSHIFT | KEY_MODIFIER_RSHIFT,
    KEY_MODIFIER_ALT = KEY_MODIFIER_LALT | KEY_MODIFIER_RALT,

    KEY_MODIFIER_CAPSLOCK = BIT(8),
    KEY_MODIFIER_SCROLLLOCK = BIT(9),
    KEY_MODIFIER_NUMLOCK = BIT(10),

    KEYLED_NUM = BIT(0),
    KEYLED_CAPS = BIT(1),
    KEYLED_SCROLL = BIT(2),

    KEY_ERROR_OVF = 1
};

typedef enum _KEYBOARD_SCAN_STATE {
    ScanNormal = 0,
    ScanGotE0,
    ScanGotE1
} KEYBOARD_SCAN_STATE;

static const INDICATOR_LIST sc_IndicatorList[] = {
    { 0x3A, KEYBOARD_CAPS_LOCK_ON },
    { 0x45, KEYBOARD_NUM_LOCK_ON },
    { 0x46, KEYBOARD_SCROLL_LOCK_ON }
};

#define INVALID 0xFFu
#define TABLE_SUB(x, b) (((ULONG)(x) << 8) | (ULONG)(b))
#define PAD(x)  TABLE_SUB(x, 0xF0)
#define MOD(x)  TABLE_SUB(x, 0xF1)
#define VEN(x)  TABLE_SUB(x, 0xF2)
#define PRSC(x) TABLE_SUB(x, 0xF3)

static const ULONG sc_UsbToPs2Table[256] = {
    INVALID,  INVALID,  INVALID,  INVALID,  0x1E,     0x30,     0x2E,     0x20,
    0x12,     0x21,     0x22,     0x23,     0x17,     0x24,     0x25,     0x26,
    0x32,     0x31,     0x18,     0x19,     0x10,     0x13,     0x1F,     0x14,
    0x16,     0x2F,     0x11,     0x2D,     0x15,     0x2C,     0x02,     0x03,
    0x04,     0x05,     0x06,     0x07,     0x08,     0x09,     0x0A,     0x0B,
    0x1C,     0x01,     0x0E,     0x0F,     0x39,     0x0C,     0x0D,     0x1A,
    0x1B,     0x2B,     0x2B,     0x27,     0x28,     0x29,     0x33,     0x34,
    0x35,     MOD(8),   0x3B,     0x3C,     0x3D,     0x3E,     0x3F,     0x40,
    0x41,     0x42,     0x43,     0x44,     0x57,     0x58,     PRSC(0),  MOD(9),
    0x451DE1, PAD(0),   PAD(1),   PAD(2),   PAD(3),   PAD(4),   PAD(5),   PAD(6),
    PAD(7),   PAD(8),   PAD(9),   MOD(0xA), 0x35E0,   0x37,     0x4A,     0x4E,
    0x1CE0,   0x4F,     0x50,     0x51,     0x4B,     0x4C,     0x4D,     0x47,
    0x48,     0x49,     0x52,     0x53,     0x56,     0x5DE0,   0x5EE0,   0x59,
    0x64,     0x65,     0x66,     0x67,     0x68,     0x69,     0x6A,     0x6B,
    0x6C,     0x6D,     0x6E,     0x76,     INVALID,  INVALID,  INVALID,  INVALID,
    INVALID,  INVALID,  INVALID,  INVALID,  INVALID,  INVALID,  INVALID,  INVALID,
    INVALID,  INVALID,  INVALID,  INVALID,  INVALID,  0x7E,     INVALID,  0x73,
    0x70,     0x7D,     0x79,     0x7B,     0x5C,     INVALID,  INVALID,  INVALID,
    VEN(0),   VEN(1),   0x78,     0x77,     0x76,     INVALID,  INVALID,  INVALID,
    INVALID,  INVALID,  INVALID,  INVALID,  INVALID,  INVALID,  INVALID,  INVALID,
    INVALID,  INVALID,  INVALID,  INVALID,  INVALID,  INVALID,  INVALID,  INVALID,
    INVALID,  INVALID,  INVALID,  INVALID,  INVALID,  INVALID,  INVALID,  INVALID,
    INVALID,  INVALID,  INVALID,  INVALID,  INVALID,  INVALID,  INVALID,  INVALID,
    INVALID,  INVALID,  INVALID,  INVALID,  INVALID,  INVALID,  INVALID,  INVALID,
    INVALID,  INVALID,  INVALID,  INVALID,  INVALID,  INVALID,  INVALID,  INVALID,
    INVALID,  INVALID,  INVALID,  INVALID,  INVALID,  INVALID,  INVALID,  INVALID,
    INVALID,  INVALID,  INVALID,  INVALID,  INVALID,  INVALID,  INVALID,  INVALID,
    INVALID,  INVALID,  INVALID,  INVALID,  INVALID,  INVALID,  INVALID,  INVALID,
    MOD(0),   MOD(1),   MOD(2),   MOD(3),   MOD(4),   MOD(5),   MOD(6),   MOD(7),
    INVALID,  0x5EE0,   0x5FE0,   0x63E0,   INVALID,  INVALID,  INVALID,  INVALID,
    INVALID,  INVALID,  INVALID,  INVALID,  INVALID,  INVALID,  INVALID,  INVALID,
    INVALID,  INVALID,  INVALID,  INVALID,  INVALID,  INVALID,  INVALID,  INVALID
};

static const ULONG sc_UsbToPs2PadTable[] = {
    0x52E0, 0x47E0, 0x49E0, 0x53E0, 0x4FE0, 0x51E0, 0x4DE0, 0x4BE0,
    0x50E0, 0x48E0
};

// LCTRL, LSHIFT, LALT, LWIN, RCTRL, RSHIFT, RALT, RWIN, CAPSLOCK, SCROLLLOCK, NUMLOCK
static const ULONG sc_UsbToPs2ModTable[] = {
    0x1D, 0x2A, 0x38, 0x5BE0, 0x1DE0, 0x36, 0x38E0, 0x5CE0,
    0x3A, 0x46, 0x45
};

static const ULONG sc_UsbToPs2VenTable[] = {
    0xF2, 0xF1
};

PDEVICE_OBJECT KbdDeviceObject = NULL;
static CONNECT_DATA s_ClassConnection;
static USB_KBD_REPORT s_OldReport;
static ULONG s_ModifierState = 0;
static KEYBOARD_INPUT_DATA s_InputData;
static KEYBOARD_SCAN_STATE s_ScanState = ScanNormal;
static KEYBOARD_INDICATOR_PARAMETERS s_Indicators;
static LONG s_EnableCount = 0;
static volatile BOOLEAN s_LedDirty = FALSE;
static volatile UCHAR s_PendingLeds = 0;

static VOID KbdpSendToClass(const UCHAR *Ps2ScanCodes, ULONG Length) {
    PKEYBOARD_INPUT_DATA inputEnd = &s_InputData + 1;
    ULONG index;

    for (index = 0; index < Length; index++) {
        UCHAR scanCode = Ps2ScanCodes[index];

        if (scanCode == 0xFF) {
            s_InputData.MakeCode = KEYBOARD_OVERRUN_MAKE_CODE;
            s_InputData.Flags = 0;
            s_ScanState = ScanNormal;
            continue;
        }
        if (s_ScanState == ScanNormal) {
            if (scanCode == 0xE0) {
                s_InputData.Flags |= KEY_E0;
                s_ScanState = ScanGotE0;
                continue;
            }
            if (scanCode == 0xE1) {
                s_InputData.Flags |= KEY_E1;
                s_ScanState = ScanGotE1;
                continue;
            }
        }

        s_InputData.MakeCode = scanCode & ~0x80u;
        if ((scanCode & 0x80u) != 0) {
            s_InputData.Flags |= KEY_BREAK;
        }
        s_ScanState = ScanNormal;

        if (s_EnableCount > 0 && s_ClassConnection.ClassService != NULL) {
            PSERVICE_CALLBACK_ROUTINE onKbdInput =
                (PSERVICE_CALLBACK_ROUTINE)s_ClassConnection.ClassService;
            KIRQL oldIrql;
            ULONG elementsRead = 0;

            KeRaiseIrql(DISPATCH_LEVEL, &oldIrql);
            onKbdInput(
                s_ClassConnection.ClassDeviceObject,
                &s_InputData,
                inputEnd,
                &elementsRead
                );
            KeLowerIrql(oldIrql);
        }
        s_InputData.Flags = 0;
    }
}

static VOID KbdpMixTypeAndSend(ULONG Code, ULONG Type) {
    UCHAR bytes[4];
    ULONG length = 0;
    ULONG i;

    bytes[0] = (UCHAR)(Code & 0xFFu);
    bytes[1] = (UCHAR)((Code >> 8) & 0xFFu);
    bytes[2] = (UCHAR)((Code >> 16) & 0xFFu);
    bytes[3] = (UCHAR)((Code >> 24) & 0xFFu);
    if (bytes[0] == 0) {
        return;
    }

    for (i = 0; i < 4; i++) {
        if (bytes[i] == 0) {
            break;
        }
        if (Type == CONVERT_TYPE_KEY_UP) {
            bytes[i] |= 0x80u;
        }
        length++;
    }
    KbdpSendToClass(bytes, length);
}

static VOID KbdpUsbToPs2Modifier(UCHAR Index, ULONG Type) {
    if (Type == CONVERT_TYPE_KEY_UP) {
        s_ModifierState &= ~(1u << Index);
    } else {
        s_ModifierState |= (1u << Index);
    }
    KbdpMixTypeAndSend(sc_UsbToPs2ModTable[Index], Type);
}

static VOID KbdpUsbToPs2Modifiers(UCHAR Modifiers, ULONG Type) {
    ULONG bit;
    for (bit = 0; bit < 8 && Modifiers != 0; bit++, Modifiers >>= 1) {
        if ((Modifiers & 1u) != 0) {
            KbdpUsbToPs2Modifier((UCHAR)bit, Type);
        }
    }
}

static VOID KbdpUsbToPs2(const UCHAR *Buffer, ULONG Length, UCHAR ModifiersChanged, ULONG Type) {
    static const UCHAR sc_PrintScreenHalf[] = { 0xE0, 0x2A };
    static const UCHAR sc_PrintScreenHalfUp[] = { 0xE0, 0xAA };
    ULONG i;

    KbdpUsbToPs2Modifiers(ModifiersChanged, Type);

    for (i = 0; i < Length; i++) {
        UCHAR usb = Buffer[i];
        ULONG ps2;
        UCHAR secondaryTable, secondaryIndex;

        if (usb == 0) {
            break;
        }

        ps2 = sc_UsbToPs2Table[usb];
        if ((ps2 & 0xF0u) != 0xF0u) {
            KbdpMixTypeAndSend(ps2, Type);
            continue;
        }

        secondaryTable = (UCHAR)(ps2 & 0x0Fu);
        secondaryIndex = (UCHAR)(ps2 >> 8);

        if (secondaryTable == SECONDARY_PAD) {
            if ((s_ModifierState & KEY_MODIFIER_NUMLOCK) != 0 && Type == CONVERT_TYPE_KEY_DOWN) {
                KbdpSendToClass(sc_PrintScreenHalf, sizeof(sc_PrintScreenHalf));
            }
            KbdpMixTypeAndSend(sc_UsbToPs2PadTable[secondaryIndex], Type);
            if ((s_ModifierState & KEY_MODIFIER_NUMLOCK) != 0 && Type == CONVERT_TYPE_KEY_UP) {
                KbdpSendToClass(sc_PrintScreenHalfUp, sizeof(sc_PrintScreenHalfUp));
            }
        } else if (secondaryTable == SECONDARY_MOD) {
            UCHAR bitFirst = (UCHAR)(secondaryIndex + 16);
            if (Type == CONVERT_TYPE_KEY_UP) {
                s_ModifierState &= ~(1u << bitFirst);
            } else if ((s_ModifierState & (1u << bitFirst)) == 0) {
                s_ModifierState |= (1u << bitFirst);
                s_ModifierState ^= (1u << secondaryIndex);
            }
            KbdpMixTypeAndSend(sc_UsbToPs2ModTable[secondaryIndex], Type);
        } else if (secondaryTable == SECONDARY_VEN) {
            if (Type != CONVERT_TYPE_KEY_UP) {
                KbdpMixTypeAndSend(sc_UsbToPs2VenTable[secondaryIndex], Type);
            }
        } else if (secondaryTable == SECONDARY_PRSC) {
            if ((s_ModifierState & KEY_MODIFIER_ALT) != 0) {
                KbdpMixTypeAndSend(0x54, Type);
            } else if ((s_ModifierState & (KEY_MODIFIER_CTRL | KEY_MODIFIER_SHIFT)) != 0) {
                KbdpMixTypeAndSend(0x37E0, Type);
            } else {
                if (Type == CONVERT_TYPE_KEY_DOWN) {
                    KbdpSendToClass(sc_PrintScreenHalf, sizeof(sc_PrintScreenHalf));
                }
                KbdpMixTypeAndSend(0x37E0, Type);
                if (Type == CONVERT_TYPE_KEY_UP) {
                    KbdpSendToClass(sc_PrintScreenHalfUp, sizeof(sc_PrintScreenHalfUp));
                }
            }
        }
    }
}

VOID KbdReadComplete(const USB_KBD_REPORT *Report) {
    BOOLEAN reportIsDifferent = FALSE;
    UCHAR modifiersDown = 0, modifiersUp = 0;
    UCHAR keysDown[6], keysUp[6];
    UCHAR indexDown = 0, indexUp = 0;
    UCHAR i, j;

    if (s_EnableCount <= 0 || s_ClassConnection.ClassService == NULL) {
        return;
    }
    if (Report->KeyCode[0] == KEY_ERROR_OVF) {
        return;
    }

    if (Report->Modifiers != s_OldReport.Modifiers) {
        reportIsDifferent = TRUE;
        modifiersDown = (UCHAR)(Report->Modifiers & ~s_OldReport.Modifiers);
        modifiersUp = (UCHAR)(~Report->Modifiers & s_OldReport.Modifiers);
    }

    for (i = 0; i < 6; i++) {
        UCHAR oldKey = s_OldReport.KeyCode[i];
        BOOLEAN inNew = FALSE;
        if (oldKey == 0) {
            break;
        }
        if (oldKey < 0x04) {
            continue;
        }
        for (j = 0; j < 6; j++) {
            if (Report->KeyCode[j] == 0) {
                break;
            }
            if (Report->KeyCode[j] == oldKey) {
                inNew = TRUE;
                break;
            }
        }
        if (!inNew) {
            reportIsDifferent = TRUE;
            keysUp[indexUp++] = oldKey;
        }
    }

    for (i = 0; i < 6; i++) {
        UCHAR newKey = Report->KeyCode[i];
        BOOLEAN inOld = FALSE;
        if (newKey == 0) {
            break;
        }
        if (newKey < 0x04) {
            continue;
        }
        for (j = 0; j < 6; j++) {
            if (s_OldReport.KeyCode[j] == 0) {
                break;
            }
            if (s_OldReport.KeyCode[j] == newKey) {
                inOld = TRUE;
                break;
            }
        }
        if (!inOld) {
            reportIsDifferent = TRUE;
            keysDown[indexDown++] = newKey;
        }
    }

    if (!reportIsDifferent) {
        return;
    }

    KbdpUsbToPs2(keysUp, indexUp, modifiersUp, CONVERT_TYPE_KEY_UP);
    KbdpUsbToPs2(keysDown, indexDown, modifiersDown, CONVERT_TYPE_KEY_DOWN);
    RtlCopyMemory(&s_OldReport, Report, sizeof(s_OldReport));
}

VOID KbdReleaseAll(VOID) {
    USB_KBD_REPORT empty;
    RtlZeroMemory(&empty, sizeof(empty));
    KbdReadComplete(&empty);
}

BOOLEAN KbdConsumePendingLeds(PUCHAR LedsOut) {
    if (!s_LedDirty) {
        return FALSE;
    }
    s_LedDirty = FALSE;
    *LedsOut = s_PendingLeds;
    return TRUE;
}

static UCHAR KbdpIndicatorsToUsbLeds(USHORT LedFlags) {
    UCHAR usb = 0;
    if ((LedFlags & KEYBOARD_SCROLL_LOCK_ON) != 0) {
        usb |= KEYLED_SCROLL;
    }
    if ((LedFlags & KEYBOARD_NUM_LOCK_ON) != 0) {
        usb |= KEYLED_NUM;
    }
    if ((LedFlags & KEYBOARD_CAPS_LOCK_ON) != 0) {
        usb |= KEYLED_CAPS;
    }
    return usb;
}

static NTSTATUS KbdpIoctl(PDEVICE_OBJECT Device, PIRP Irp) {
    PIO_STACK_LOCATION stack = IoGetCurrentIrpStackLocation(Irp);
    ULONG code = stack->Parameters.DeviceIoControl.IoControlCode;
    ULONG inLen = stack->Parameters.DeviceIoControl.InputBufferLength;
    ULONG outLen = stack->Parameters.DeviceIoControl.OutputBufferLength;

    (VOID)Device;
    Irp->IoStatus.Information = 0;

    switch (code) {
    case IOCTL_INTERNAL_KEYBOARD_CONNECT:
        if (s_ClassConnection.ClassService != NULL) {
            return STATUS_SHARING_VIOLATION;
        }
        if (inLen < sizeof(s_ClassConnection)) {
            return STATUS_INVALID_PARAMETER;
        }
        RtlCopyMemory(
            &s_ClassConnection,
            stack->Parameters.DeviceIoControl.Type3InputBuffer,
            sizeof(s_ClassConnection)
            );
        DbgPrint("[macusb] kbdclass connected (dev=%p svc=%p)\n",
            s_ClassConnection.ClassDeviceObject, s_ClassConnection.ClassService);
        return STATUS_SUCCESS;

    case IOCTL_INTERNAL_KEYBOARD_DISCONNECT:
        return STATUS_NOT_IMPLEMENTED;

    case IOCTL_INTERNAL_KEYBOARD_ENABLE:
        InterlockedIncrement(&s_EnableCount);
        DbgPrint("[macusb] keyboard enabled (count=%d)\n", s_EnableCount);
        return STATUS_SUCCESS;

    case IOCTL_INTERNAL_KEYBOARD_DISABLE:
        if (s_EnableCount <= 0) {
            return STATUS_DEVICE_DATA_ERROR;
        }
        InterlockedDecrement(&s_EnableCount);
        return STATUS_SUCCESS;

    case IOCTL_KEYBOARD_QUERY_ATTRIBUTES:
        if (outLen < sizeof(KEYBOARD_ATTRIBUTES)) {
            return STATUS_BUFFER_TOO_SMALL;
        }
        {
            PKEYBOARD_ATTRIBUTES attrs = (PKEYBOARD_ATTRIBUTES)Irp->AssociatedIrp.SystemBuffer;
            RtlZeroMemory(attrs, sizeof(*attrs));
            attrs->KeyboardIdentifier.Type = 81;
            attrs->KeyboardMode = 1;
            attrs->NumberOfFunctionKeys = 12;
            attrs->NumberOfIndicators = 3;
            attrs->NumberOfKeysTotal = 101;
            attrs->InputDataQueueLength = 1;
            Irp->IoStatus.Information = sizeof(KEYBOARD_ATTRIBUTES);
        }
        return STATUS_SUCCESS;

    case IOCTL_KEYBOARD_QUERY_INDICATOR_TRANSLATION:
        {
            ULONG listBytes = sizeof(INDICATOR_LIST) * SIZEOF_ARRAY(sc_IndicatorList);
            ULONG baseBytes = (ULONG)__builtin_offsetof(KEYBOARD_INDICATOR_TRANSLATION, IndicatorList);
            ULONG totalBytes = baseBytes + listBytes;
            PKEYBOARD_INDICATOR_TRANSLATION trans;
            if (outLen < totalBytes) {
                return STATUS_BUFFER_TOO_SMALL;
            }
            trans = (PKEYBOARD_INDICATOR_TRANSLATION)Irp->AssociatedIrp.SystemBuffer;
            trans->NumberOfIndicatorKeys = SIZEOF_ARRAY(sc_IndicatorList);
            RtlCopyMemory(trans->IndicatorList, sc_IndicatorList, listBytes);
            Irp->IoStatus.Information = totalBytes;
            return STATUS_SUCCESS;
        }

    case IOCTL_KEYBOARD_QUERY_INDICATORS:
        if (outLen < sizeof(s_Indicators)) {
            return STATUS_BUFFER_TOO_SMALL;
        }
        RtlCopyMemory(Irp->AssociatedIrp.SystemBuffer, &s_Indicators, sizeof(s_Indicators));
        Irp->IoStatus.Information = sizeof(s_Indicators);
        return STATUS_SUCCESS;

    case IOCTL_KEYBOARD_SET_INDICATORS:
        if (inLen < sizeof(s_Indicators)) {
            return STATUS_INVALID_PARAMETER;
        }
        RtlCopyMemory(&s_Indicators, Irp->AssociatedIrp.SystemBuffer, sizeof(s_Indicators));
        s_PendingLeds = KbdpIndicatorsToUsbLeds(s_Indicators.LedFlags);
        s_LedDirty = TRUE;
        return STATUS_SUCCESS;

    case IOCTL_KEYBOARD_SET_TYPEMATIC:
        return STATUS_NOT_IMPLEMENTED;

    default:
        return STATUS_INVALID_DEVICE_REQUEST;
    }
}

NTSTATUS KbdIoctl(PDEVICE_OBJECT Device, PIRP Irp) {
    NTSTATUS status = KbdpIoctl(Device, Irp);
    Irp->IoStatus.Status = status;
    IoCompleteRequest(Irp, IO_NO_INCREMENT);
    return status;
}

NTSTATUS KbdInit(PDRIVER_OBJECT Driver, PUNICODE_STRING RegistryPath) {
    static WCHAR s_KeyboardPortKey[] = L"KeyboardPort";
    NTSTATUS status = STATUS_UNSUCCESSFUL;
    ULONG i;

    if (KbdDeviceObject != NULL) {
        return STATUS_SHARING_VIOLATION;
    }

    RtlZeroMemory(&s_ClassConnection, sizeof(s_ClassConnection));
    RtlZeroMemory(&s_OldReport, sizeof(s_OldReport));
    RtlZeroMemory(&s_InputData, sizeof(s_InputData));
    RtlZeroMemory(&s_Indicators, sizeof(s_Indicators));

    for (i = 0; i < KEYBOARD_PORTS_MAXIMUM; i++) {
        CHAR ntName[64];
        STRING ntNameStr;
        UNICODE_STRING ntNameUs;

        _snprintf(ntName, sizeof(ntName), "\\Device\\KeyboardPort%u", i);
        RtlInitString(&ntNameStr, ntName);
        status = RtlAnsiStringToUnicodeString(&ntNameUs, &ntNameStr, TRUE);
        if (!NT_SUCCESS(status)) {
            continue;
        }

        status = IoCreateDevice(
            Driver,
            0,
            &ntNameUs,
            FILE_DEVICE_8042_PORT,
            0,
            FALSE,
            &KbdDeviceObject
            );
        if (!NT_SUCCESS(status)) {
            RtlFreeUnicodeString(&ntNameUs);
            continue;
        }

        status = RtlWriteRegistryValue(
            RTL_REGISTRY_DEVICEMAP,
            s_KeyboardPortKey,
            ntNameUs.Buffer,
            REG_SZ,
            RegistryPath->Buffer,
            RegistryPath->Length
            );
        DbgPrint("[macusb] created %s (devicemap status=%08x)\n", ntName, status);
        RtlFreeUnicodeString(&ntNameUs);
        return STATUS_SUCCESS;
    }

    return status;
}

VOID KbdShutdown(VOID) {
    if (KbdDeviceObject != NULL) {
        IoDeleteDevice(KbdDeviceObject);
        KbdDeviceObject = NULL;
    }
}
