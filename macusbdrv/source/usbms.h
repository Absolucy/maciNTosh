// USB Bulk-Only Mass Storage (BBB/BOT) driver interface for Mac99 NT4.
#pragma once

#include "usb.h"

NTSTATUS UsbMsInit(PDRIVER_OBJECT Driver);
VOID UsbMsSetBootScanComplete(VOID);
VOID UsbMsFlushDeferredDisks(VOID);
VOID UsbMsShutdown(VOID);

NTSTATUS UsbMsAttachDevice(
    PUSB_DEVICE Dev,
    UCHAR InterfaceNumber,
    UCHAR BulkInEp,
    USHORT BulkInMps,
    UCHAR BulkOutEp,
    USHORT BulkOutMps
    );
VOID UsbMsDetachDevice(PUSB_DEVICE Dev);

BOOLEAN UsbMsIsDevice(PDEVICE_OBJECT DeviceObject);
NTSTATUS UsbMsReadWrite(PDEVICE_OBJECT DeviceObject, PIRP Irp);
NTSTATUS UsbMsDeviceControl(PDEVICE_OBJECT DeviceObject, PIRP Irp);
