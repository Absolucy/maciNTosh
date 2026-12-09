// Read-only ARC firmware drivers.img floppy ramdisk device for NT4 text setup.
#pragma once

#define DEVL 1
#include <ntddk.h>

extern PDEVICE_OBJECT RamdiskDeviceObject;

NTSTATUS RamdiskInit(PDRIVER_OBJECT Driver);
VOID RamdiskShutdown(VOID);
NTSTATUS RamdiskRead(PDEVICE_OBJECT Device, PIRP Irp);
NTSTATUS RamdiskWrite(PDEVICE_OBJECT Device, PIRP Irp);
NTSTATUS RamdiskIoctl(PDEVICE_OBJECT Device, PIRP Irp);
