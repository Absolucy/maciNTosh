// Layout of the probe blob's data block, shared by probe_blob.S and probe.c.
// The blob is copied to physical 0x6000 (inside the FirmwarePermanent page range
// at 0x4000-0x7fff), so the NT kernel's KSEG0 BAT always covers it.
#pragma once

#define PB_PHYS          0x6000
#define PB_VA            0x80006000

#define PB_BATU          0x00 // temp DBAT3U: VA 0xE0000000, 256MB, Vs
#define PB_BATL          0x04 // temp DBAT3L: framebuffer's 256MB region, I|G, rw
#define PB_FB            0x08 // framebuffer VA under the temp BAT
#define PB_STRIDE        0x0C
#define PB_KENTRY_FN     0x10 // arcunin C callback for kernel entry
#define PB_SV_MSR        0x14
#define PB_SV_BATU       0x18
#define PB_SV_BATL       0x1C
#define PB_SV_COUNT      0x20
#define PB_FG            0x24 // hex digit colour
#define PB_MAGIC         0x28 // PB_MAGIC_VALUE once the blob is installed
#define PB_HOLD          0x2C // nonzero: stop after painting this slot, for emulator screenshots
#define PB_IRQ_COUNT     0x30 // HalEnableSystemInterrupt calls so far
#define PB_FLAGS         0x40 // one byte per slot, set once a slot has been painted
#define PB_COLORS        0x60 // 32 words, slot colour = PB_COLORS[slot & 31]
#define PB_VALS          0xE0 // 16 words handed to the hex painter
#define PB_FONT          0x120 // 16 halfwords, 3x5 glyphs, bit 14 = top left
#define PB_PIXOFF        0x140 // 15 words, byte offset of glyph pixel k from the digit origin, stored at [14 - k]
#define PB_RSAVE         0x180 // 16 words, register save area for the real-mode stubs
#define PB_DATA_SIZE     0x1C0

#define PB_MAGIC_VALUE   0x31425250 // "PRB1"

// 16 squares per row; slot n is at row n / 16, column n % 16
#define PB_SLOT_Y        120
#define PB_SLOT_X        16
#define PB_SLOT_PITCH    34
#define PB_SLOT_ROW_PITCH 36
#define PB_SLOT_SIZE     28
#define PB_HEX_Y         200
#define PB_HEX_X         16
#define PB_HEX_ROW_PITCH 28
