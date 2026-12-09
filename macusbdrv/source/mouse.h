// USB boot-protocol mouse port driver interface (feeds NT4 mouclass).
// Adapted from Wack0/entii-for-workcubes iosusbdrv (GPL-2.0).
#pragma once

#define DEVL 1
#include <ntddk.h>

extern PDEVICE_OBJECT MouDeviceObject;

NTSTATUS MouInit(PDRIVER_OBJECT Driver, PUNICODE_STRING RegistryPath);
VOID MouShutdown(VOID);
NTSTATUS MouIoctl(PDEVICE_OBJECT Device, PIRP Irp);
VOID MouReadComplete(PUCHAR OldButtons, const UCHAR *Report, ULONG Length);
VOID MouReleaseAll(PUCHAR OldButtons);
