// HAL_DIAG: keeps a copy of everything HalDisplayString prints and, at drive
// letter time, writes it to a fixed spot on the USB stick so a run can be read
// back on the host instead of photographed.
//
// It only ever writes to a disk whose sector LOG_LBA already starts with
// LOG_MAGIC. The host puts that marker there first, so a disk renumbering can't
// point this at the internal SSD (840000 is inside its NT partition).
#ifdef HAL_DIAG
#include "halp.h"
#include <stdio.h>

#define LOG_LBA     840000u
#define LOG_SECTORS 128u
#define LOG_BYTES   (LOG_SECTORS * 512u)
#define LOG_MAGIC   "maciNTosh NT log v1 7c41d0e2\n"
#define MAGIC_LEN   (sizeof(LOG_MAGIC) - 1u)

NTSYSAPI NTSTATUS NTAPI ZwReadFile(HANDLE, HANDLE, PIO_APC_ROUTINE, PVOID,
    PIO_STATUS_BLOCK, PVOID, ULONG, PLARGE_INTEGER, PULONG);
NTSYSAPI NTSTATUS NTAPI ZwWriteFile(HANDLE, HANDLE, PIO_APC_ROUTINE, PVOID,
    PIO_STATUS_BLOCK, PVOID, ULONG, PLARGE_INTEGER, PULONG);

static UCHAR s_Log[LOG_BYTES];
static ULONG s_LogLen = MAGIC_LEN;
static ULONG s_LogDropped;

// called with HalpDisplayAdapterLock held
VOID HalpLogAppend(PUCHAR String) {
    while (*String != 0) {
        if (s_LogLen < LOG_BYTES) {
            s_Log[s_LogLen++] = *String;
        } else {
            s_LogDropped++;
        }
        String++;
    }
}

static BOOLEAN HasMagic(PUCHAR Sector) {
    ULONG i;
    for (i = 0; i < MAGIC_LEN; i++) {
        if (Sector[i] != (UCHAR)LOG_MAGIC[i]) {
            return FALSE;
        }
    }
    return TRUE;
}

// Tries \Device\Harddisk0..7. Returns the disk number written, or -1.
// Both buffers are pool: handing the I/O manager memory inside the HAL image
// bugchecked 0x50 in QEMU.
static LONG WriteToMarkedDisk(PUCHAR Data, PUCHAR Sector, PNTSTATUS Status) {
    WCHAR name[] = L"\\Device\\Harddisk0\\Partition0";
    UNICODE_STRING us;
    OBJECT_ATTRIBUTES oa;
    IO_STATUS_BLOCK iosb;
    LARGE_INTEGER offset;
    HANDLE h;
    NTSTATUS st;
    LONG d;

    offset.QuadPart = (LONGLONG)LOG_LBA * 512;
    *Status = STATUS_NO_SUCH_DEVICE;
    for (d = 0; d < 8; d++) {
        name[16] = (WCHAR)(L'0' + d);
        RtlInitUnicodeString(&us, name);
        InitializeObjectAttributes(&oa, &us, OBJ_CASE_INSENSITIVE, NULL, NULL);
        st = ZwOpenFile(&h, GENERIC_READ | GENERIC_WRITE | SYNCHRONIZE, &oa, &iosb,
            FILE_SHARE_READ | FILE_SHARE_WRITE, FILE_SYNCHRONOUS_IO_NONALERT);
        if (!NT_SUCCESS(st)) {
            continue;
        }
        st = ZwReadFile(h, NULL, NULL, NULL, &iosb, Sector, 512, &offset, NULL);
        if (NT_SUCCESS(st) && HasMagic(Sector)) {
            // fixed length so a shorter run never leaves an older tail behind
            *Status = ZwWriteFile(h, NULL, NULL, NULL, &iosb, Data, LOG_BYTES, &offset, NULL);
            ZwClose(h);
            return d;
        }
        ZwClose(h);
    }
    return -1;
}

// Must run at PASSIVE_LEVEL after the disk drivers are up. Lines printed after
// this aren't in the log.
BOOLEAN HalpLogSave(VOID) {
    CHAR buf[100];
    PUCHAR data;
    NTSTATUS st;
    ULONG i, len;
    LONG d;

    for (i = 0; i < MAGIC_LEN; i++) {
        s_Log[i] = (UCHAR)LOG_MAGIC[i];
    }
    _snprintf(buf, sizeof(buf) - 1, "[log] dropped=%u\r\n", s_LogDropped);
    buf[sizeof(buf) - 1] = 0;
    HalDisplayString((PUCHAR)buf);

    data = ExAllocatePool(NonPagedPool, LOG_BYTES + 512);
    if (data == NULL) {
        HalDisplayString((PUCHAR)"[log] no pool for the log copy\r\n");
        return FALSE;
    }
    len = s_LogLen;
    RtlCopyMemory(data, s_Log, LOG_BYTES);
    d = WriteToMarkedDisk(data, data + LOG_BYTES, &st);
    ExFreePool(data);
    if (d < 0) {
        _snprintf(buf, sizeof(buf) - 1, "[log] no disk has the log marker at LBA %u\r\n", LOG_LBA);
    } else {
        _snprintf(buf, sizeof(buf) - 1, "[log] Harddisk%d LBA %u, %u bytes, st=%08x\r\n",
            d, LOG_LBA, len, st);
    }
    buf[sizeof(buf) - 1] = 0;
    HalDisplayString((PUCHAR)buf);
    return d >= 0 && NT_SUCCESS(st);
}
#endif
