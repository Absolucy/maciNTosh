// Fixed-width Mac99 firmware handoff. The first six words are native integers.
// Stage 1 converts the remaining bytes separately for MSR_LE.
#pragma once
#define MAC_BOOT_MAGIC 0x4d414331u
#define MAC_SLOT 8
#define MAC_RUNTIME_ADDRESS 0x80005400u
#define MAC_ENTRIES 5
typedef struct {
    ULONG Magic, Clock, ICache, DCache, L2;
    ULONG Sensor; // Keywest page base | ADT746x wire address (low byte)
    char Model[32], BootDevice[160], BootFile[96], AutoBoot[16], Input[64], Output[64];
} MAC_BOOT;

typedef struct {
    MAC_BOOT Boot;
    ULONG Count, Selected;
    char Entries[MAC_ENTRIES][128];
} MAC_FIRMWARE;

typedef struct {
    MAC_FIRMWARE Firmware;
    ULONG Pvr, L2Control, Temperature, FanPresent, FanRpm;
} MAC_INFO;

#define MAC_QUERY CTL_CODE(FILE_DEVICE_UNKNOWN, 0x810, METHOD_BUFFERED, FILE_READ_ACCESS)
#define MAC_USB_QUERY CTL_CODE(FILE_DEVICE_UNKNOWN, 0x811, METHOD_BUFFERED, FILE_READ_ACCESS)
typedef struct {
    UCHAR Controller, Address, Parent, Port, LowSpeed, Hub, Keyboard, Mouse;
    USHORT Vendor, Product;
    char Name[64];
} MAC_NODE;

typedef struct {
    ULONG Active, Count;
    MAC_NODE Nodes[128];
} MAC_TREE;
#define MAC_GAMMA 0x4d41
