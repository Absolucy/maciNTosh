// USB boot-protocol mouse port driver for NT4 (feeds mouclass).
// Adapted from Wack0/entii-for-workcubes iosusbdrv/source/mouse.c (GPL-2.0).
#define DEVL 1
#include <ntddk.h>
#include <kbdmou.h>
#include <stdio.h>
#include "mouse.h"

static const USHORT sc_UsbToPs2ButtonUp[3] = {
    MOUSE_BUTTON_1_UP,
    MOUSE_BUTTON_2_UP,
    MOUSE_BUTTON_3_UP
};

static const USHORT sc_UsbToPs2ButtonDown[3] = {
    MOUSE_BUTTON_1_DOWN,
    MOUSE_BUTTON_2_DOWN,
    MOUSE_BUTTON_3_DOWN
};

PDEVICE_OBJECT MouDeviceObject = NULL;
static KSPIN_LOCK s_MouLock;
static CONNECT_DATA s_ClassConnection;
static LONG s_EnableCount = 0;
static MOUSE_INPUT_DATA s_InputData;

VOID MouReadComplete(PUCHAR OldButtons, const UCHAR *Report, ULONG Length) {
    PMOUSE_INPUT_DATA inputEnd = &s_InputData + 1;
    UCHAR buttons, buttonsDelta;
    SCHAR dx, dy, wheel;
    ULONG bit;
    PSERVICE_CALLBACK_ROUTINE onMouseInput;
    KIRQL oldIrql;
    ULONG elementsRead = 0;

    if (OldButtons == NULL || Report == NULL || Length < 3) {
        return;
    }
    if (s_EnableCount <= 0 || s_ClassConnection.ClassService == NULL) {
        return;
    }

    buttons = Report[0];
    dx = (SCHAR)Report[1];
    dy = (SCHAR)Report[2];
    wheel = (Length >= 4) ? (SCHAR)Report[3] : 0;

    KeAcquireSpinLock(&s_MouLock, &oldIrql);

    buttonsDelta = (UCHAR)(buttons ^ *OldButtons);
    RtlZeroMemory(&s_InputData, sizeof(s_InputData));

    for (bit = 0; bit < 3; bit++) {
        if ((buttonsDelta & (1u << bit)) == 0) {
            continue;
        }
        if ((buttons & (1u << bit)) != 0) {
            s_InputData.ButtonFlags |= sc_UsbToPs2ButtonDown[bit];
        } else {
            s_InputData.ButtonFlags |= sc_UsbToPs2ButtonUp[bit];
        }
    }
    *OldButtons = buttons;

    s_InputData.LastX = (LONG)dx;
    s_InputData.LastY = (LONG)dy;
    if (wheel != 0) {
        s_InputData.ButtonFlags |= MOUSE_WHEEL;
        s_InputData.ButtonData = (USHORT)(SHORT)((LONG)wheel * 120);
    }

    if (s_InputData.ButtonFlags != 0 || s_InputData.LastX != 0 || s_InputData.LastY != 0) {
        onMouseInput = (PSERVICE_CALLBACK_ROUTINE)s_ClassConnection.ClassService;
        onMouseInput(
            s_ClassConnection.ClassDeviceObject,
            &s_InputData,
            inputEnd,
            &elementsRead
            );
    }

    KeReleaseSpinLock(&s_MouLock, oldIrql);
}

VOID MouReleaseAll(PUCHAR OldButtons) {
    UCHAR empty[4] = { 0, 0, 0, 0 };
    MouReadComplete(OldButtons, empty, sizeof(empty));
}

static NTSTATUS MoupIoctl(PDEVICE_OBJECT Device, PIRP Irp) {
    PIO_STACK_LOCATION stack = IoGetCurrentIrpStackLocation(Irp);
    ULONG code = stack->Parameters.DeviceIoControl.IoControlCode;
    ULONG inLen = stack->Parameters.DeviceIoControl.InputBufferLength;
    ULONG outLen = stack->Parameters.DeviceIoControl.OutputBufferLength;

    (VOID)Device;
    Irp->IoStatus.Information = 0;

    switch (code) {
    case IOCTL_INTERNAL_MOUSE_CONNECT:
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
        DbgPrint("[macusb] mouclass connected (dev=%p svc=%p)\n",
            s_ClassConnection.ClassDeviceObject, s_ClassConnection.ClassService);
        return STATUS_SUCCESS;

    case IOCTL_INTERNAL_MOUSE_DISCONNECT:
        return STATUS_NOT_IMPLEMENTED;

    case IOCTL_INTERNAL_MOUSE_ENABLE:
        InterlockedIncrement(&s_EnableCount);
        DbgPrint("[macusb] mouse enabled (count=%d)\n", s_EnableCount);
        return STATUS_SUCCESS;

    case IOCTL_INTERNAL_MOUSE_DISABLE:
        if (s_EnableCount <= 0) {
            return STATUS_DEVICE_DATA_ERROR;
        }
        InterlockedDecrement(&s_EnableCount);
        return STATUS_SUCCESS;

    case IOCTL_MOUSE_QUERY_ATTRIBUTES:
        if (outLen < sizeof(MOUSE_ATTRIBUTES)) {
            return STATUS_BUFFER_TOO_SMALL;
        }
        {
            PMOUSE_ATTRIBUTES attrs = (PMOUSE_ATTRIBUTES)Irp->AssociatedIrp.SystemBuffer;
            RtlZeroMemory(attrs, sizeof(*attrs));
            attrs->SampleRate = 0;
            attrs->InputDataQueueLength = 2;
            attrs->NumberOfButtons = 3;
            attrs->MouseIdentifier = WHEELMOUSE_I8042_HARDWARE;
            Irp->IoStatus.Information = sizeof(MOUSE_ATTRIBUTES);
        }
        return STATUS_SUCCESS;

    default:
        return STATUS_INVALID_DEVICE_REQUEST;
    }
}

NTSTATUS MouIoctl(PDEVICE_OBJECT Device, PIRP Irp) {
    NTSTATUS status = MoupIoctl(Device, Irp);
    Irp->IoStatus.Status = status;
    IoCompleteRequest(Irp, IO_NO_INCREMENT);
    return status;
}

NTSTATUS MouInit(PDRIVER_OBJECT Driver, PUNICODE_STRING RegistryPath) {
    static WCHAR s_MousePortKey[] = L"PointerPort";
    NTSTATUS status = STATUS_UNSUCCESSFUL;
    ULONG i;

    if (MouDeviceObject != NULL) {
        return STATUS_SHARING_VIOLATION;
    }

    KeInitializeSpinLock(&s_MouLock);
    RtlZeroMemory(&s_ClassConnection, sizeof(s_ClassConnection));
    RtlZeroMemory(&s_InputData, sizeof(s_InputData));

    for (i = 0; i < POINTER_PORTS_MAXIMUM; i++) {
        CHAR ntName[64];
        STRING ntNameStr;
        UNICODE_STRING ntNameUs;

        _snprintf(ntName, sizeof(ntName), "\\Device\\PointerPort%u", i);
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
            &MouDeviceObject
            );
        if (!NT_SUCCESS(status)) {
            RtlFreeUnicodeString(&ntNameUs);
            continue;
        }

        status = RtlWriteRegistryValue(
            RTL_REGISTRY_DEVICEMAP,
            s_MousePortKey,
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

VOID MouShutdown(VOID) {
    if (MouDeviceObject != NULL) {
        IoDeleteDevice(MouDeviceObject);
        MouDeviceObject = NULL;
    }
}
