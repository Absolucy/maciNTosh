#include <stdarg.h>
#include <stdbool.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include "usblog.h"
#include "usbmsc.h"

#define USBLOG_SECTOR_SIZE 512u
#define USBLOG_BUF_SIZE    (USBLOG_SECTORS * USBLOG_SECTOR_SIZE)

static usbdev_t* s_LogDev = NULL;
static uint8_t*  s_LogBuf = NULL;
static uint32_t  s_WritePos = 0;
static uint32_t  s_FlushedPos = 0;
static bool      s_InFlush = false;

bool UsbLogIsActive(void) {
	return s_LogDev != NULL && s_LogBuf != NULL;
}

bool UsbLogIsDevice(const void* dev) {
	return s_LogDev != NULL && dev == s_LogDev;
}

bool UsbLogReadSector(ULONG lba, void* buf) {
	if (s_LogDev == NULL) return false;
	return readwrite_blocks(s_LogDev, lba, 1, cbw_direction_data_in, buf) == 0;
}

// One sector per transfer, like UsbLogFlush.
bool UsbLogWriteSectors(ULONG lba, const void* buf, ULONG count) {
	if (s_LogDev == NULL) return false;
	for (ULONG s = 0; s < count; s++) {
		if (readwrite_blocks(s_LogDev, lba + s, 1, cbw_direction_data_out,
			(u8*)buf + s * USBLOG_SECTOR_SIZE) != 0) return false;
	}
	return true;
}

bool UsbLogInit(usbdev_t* dev) {
	if (s_LogDev != NULL) return true;
	if (dev == NULL || MSC_INST(dev) == NULL) return false;
	if (MSC_INST(dev)->blocksize != USBLOG_SECTOR_SIZE) return false;
	if (MSC_INST(dev)->numblocks < (USBLOG_START_LBA + USBLOG_SECTORS + 64u)) return false;

	s_LogBuf = (uint8_t*)malloc(USBLOG_BUF_SIZE);
	if (s_LogBuf == NULL) return false;
	memset(s_LogBuf, 0, USBLOG_BUF_SIZE);

	s_LogDev = dev;
	s_WritePos = 0;
	s_FlushedPos = 0;

	// Clear the first 8 sectors (4 KB) so stale text from an earlier boot is wiped.
	s_InFlush = true;
	int err = 0;
	for (uint32_t s = 0; s < 8; s++) {
		err = readwrite_blocks(s_LogDev, USBLOG_START_LBA + s, 1, cbw_direction_data_out, s_LogBuf);
		if (err != 0) break;
	}
	s_InFlush = false;
	if (err != 0) {
		s_LogDev = NULL;
		return false;
	}

	UsbLogPrintf("=== MACLOG01 (LBA %u) ===\n", USBLOG_START_LBA);
	UsbLogFlush();
	return true;
}

void UsbLogPrintf(const char* fmt, ...) {
	if (s_LogDev == NULL || s_LogBuf == NULL) return;
	if (s_WritePos >= USBLOG_BUF_SIZE - 2u) return;

	va_list ap;
	va_start(ap, fmt);
	int n = vsnprintf((char*)(s_LogBuf + s_WritePos), USBLOG_BUF_SIZE - 1u - s_WritePos, fmt, ap);
	va_end(ap);

	if (n <= 0) return;
	uint32_t avail = USBLOG_BUF_SIZE - 1u - s_WritePos;
	if ((uint32_t)n > avail) n = (int)avail;
	s_WritePos += (uint32_t)n;
	s_LogBuf[s_WritePos] = '\0';
}

void UsbLogFlush(void) {
	if (s_LogDev == NULL || s_LogBuf == NULL) return;
	if (s_InFlush) return;
	if (s_WritePos == s_FlushedPos) return;

	s_InFlush = true;

	uint32_t firstSec = s_FlushedPos / USBLOG_SECTOR_SIZE;
	uint32_t lastSec = s_WritePos / USBLOG_SECTOR_SIZE;
	if (lastSec >= USBLOG_SECTORS) lastSec = USBLOG_SECTORS - 1u;

	// Write 1 sector (512 B) at a time for maximum compatibility with OHCI/QEMU/real USB sticks.
	for (uint32_t sec = firstSec; sec <= lastSec; sec++) {
		if (readwrite_blocks(s_LogDev, USBLOG_START_LBA + sec, 1, cbw_direction_data_out,
			s_LogBuf + (sec * USBLOG_SECTOR_SIZE)) != 0) {
			break;
		}
	}

	s_FlushedPos = s_WritePos;
	s_InFlush = false;
}
