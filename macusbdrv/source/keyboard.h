// USB boot-protocol keyboard port driver interface (feeds NT4 kbdclass).
// Adapted from Wack0/entii-for-workcubes iosusbdrv (GPL-2.0).
#pragma once

#define DEVL 1
#include <ntddk.h>

typedef struct _USB_KBD_REPORT {
    UCHAR Modifiers;
    UCHAR Reserved;
    UCHAR KeyCode[6];
} USB_KBD_REPORT, *PUSB_KBD_REPORT;

extern PDEVICE_OBJECT KbdDeviceObject;

NTSTATUS KbdInit(PDRIVER_OBJECT Driver, PUNICODE_STRING RegistryPath);
VOID KbdShutdown(VOID);
NTSTATUS KbdIoctl(PDEVICE_OBJECT Device, PIRP Irp);
VOID KbdReadComplete(PUSB_KBD_REPORT OldReport, const USB_KBD_REPORT *Report);
VOID KbdReleaseAll(PUSB_KBD_REPORT OldReport);

// Called from USB polling thread to fetch any pending LED update from kbdclass.
BOOLEAN KbdConsumePendingLeds(PUCHAR LedsOut);
