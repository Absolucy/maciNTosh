// Single-byte Keywest combined reads. Only use a firmware-described ADT746x
// on Mac-IO channel 0. Never alter the thermostat configuration or fan PWM.
#include <ntddk.h>
#include "macinfo.h"

enum { Mode, Control, Status, Events, Interrupts, Address, Subaddress, Data };
enum { DataReady = 1, AddressSent = 2, Stopped = 4, Started = 8 };
static LONG inUse;

// Mac99 runs MSR_LE with a big-endian bus. Reverse byte lanes per doubleword.
static UCHAR Read(PUCHAR base, ULONG reg) {
    UCHAR value = *(volatile UCHAR *)(base + reg * 16 + 7);
    __asm__ volatile("eieio" ::: "memory");
    return value;
}

static void Write(PUCHAR base, ULONG reg, UCHAR value) {
    *(volatile UCHAR *)(base + reg * 16 + 7) = value;
    __asm__ volatile("eieio" ::: "memory");
    Read(base, Subaddress);
}

static BOOLEAN Wait(PUCHAR base, UCHAR event) {
    ULONG retry;
    for (retry = 0; retry < 500; retry++) {
        UCHAR flags = Read(base, Events);
        if (flags & Started) Write(base, Events, Started);
        if (flags & event) return TRUE;
        if (flags & Stopped) break;
        KeStallExecutionProcessor(5);
    }
    return FALSE;
}

static BOOLEAN SensorByte(PUCHAR base, UCHAR address, UCHAR reg, UCHAR *value) {
    if (Read(base, Status) & 1) return FALSE;
    Write(base, Status, 0);
    Write(base, Address, address | 1);
    Write(base, Subaddress, reg);
    Write(base, Control, 2);
    if (Wait(base, AddressSent) && (Read(base, Status) & 2)) {
        Write(base, Events, AddressSent);
        if (Wait(base, DataReady)) {
            *value = Read(base, Data);
            Write(base, Events, DataReady);
            if (Wait(base, Stopped)) {
                Write(base, Events, Stopped);
                return TRUE;
            }
        }
    }
    Write(base, Control, 4);
    Write(base, Events, Read(base, Events) & 15);
    if (Read(base, Status) & 1) Wait(base, Stopped);
    Write(base, Events, Read(base, Events) & 15);
    return FALSE;
}

VOID ReadFan(MAC_INFO *info) {
    ULONG sensor = info->Firmware.Boot.Sensor;
    UCHAR address = (UCHAR)sensor;
    PHYSICAL_ADDRESS phys;
    PUCHAR base;
    if (sensor < 0x80000000 || (sensor & 0xfff) != address ||
        (address != 0x58 && address != 0x5a && address != 0x5c) || KeGetCurrentIrql() != PASSIVE_LEVEL)
        return;
    if (InterlockedExchange(&inUse, 1)) return;
    phys.QuadPart = sensor & ~0xfffu;
    base = MmMapIoSpace(phys, PAGE_SIZE, MmNonCached);
    if (base) {
        if (!(Read(base, Status) & 1) && !Read(base, Interrupts) && !Read(base, Events)) {
            UCHAR mode = Read(base, Mode), vendor, lo, hi;
            Write(base, Mode, 0x0e); // combined, 25 kHz
            if (SensorByte(base, address, 0x3e, &vendor) && vendor == 0x41 &&
                SensorByte(base, address, 0x28, &lo) && SensorByte(base, address, 0x29, &hi)) {
                ULONG count = lo + (hi << 8);
                if (count) {
                    info->FanRpm = count == 65535 ? 0 : 5400000 / count;
                    info->FanPresent = 1;
                }
            }
            Write(base, Mode, mode);
        }
        MmUnmapIoSpace(base, PAGE_SIZE);
    }
    InterlockedExchange(&inUse, 0);
}
