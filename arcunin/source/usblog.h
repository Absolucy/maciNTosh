#pragma once

#include <stdbool.h>
#include "usb.h"

#define USBLOG_START_LBA 820000u
#define USBLOG_SECTORS   512u

bool UsbLogInit(usbdev_t* dev);
bool UsbLogIsActive(void);
bool UsbLogIsDevice(const void* dev);
void UsbLogPrintf(const char* fmt, ...);
void UsbLogFlush(void);
bool UsbLogReadSector(ULONG lba, void* buf);
bool UsbLogWriteSectors(ULONG lba, const void* buf, ULONG count);
