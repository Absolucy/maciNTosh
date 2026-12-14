"""Writes a sparse ARC hybrid disk image the way ArcFsRepartitionDisk lays one
out, for viewer tests. Partition tables only: no payloads, no filesystems.

usage: python3 tools/make_hybrid.py <out.raw> <capacity-mib> <nt-mib> [mac-mib ...]
"""

import struct
import sys

MIB = 2048
out, capacity_mib, nt_mib, *macs = sys.argv[1:]
capacity_mib, nt_mib = int(capacity_mib), int(nt_mib)
macs = [int(m) for m in macs]
capacity = capacity_mib * MIB
system = 2048 + nt_mib * MIB
count = 8 + len(macs) + (1 if macs else 0)


def entry(start, length, name, kind, status=0x7F):
	s = bytearray(512)
	struct.pack_into(">2sHIII32s32sIII", s, 0, b"PM", 0, count, start, length, name.encode(), kind.encode(), 0, length, status)
	return bytes(s)


entries = [
	entry(1, 63, "Apple", "Apple_partition_map", 3),
	entry(64, 1, "Extra", "CD_partition_scheme", 0),
	entry(65, 128, "Macintosh", "Apple_Driver_ATA", 0x77F),
	entry(193, 128, "Macintosh", "Apple_Driver_ATA", 0x37F),
	entry(321, 512, "Patch Partition", "Apple_Patches", 1),
	entry(833, 512, "Windows NT", "Apple_HFS", 0x40000033),
	entry(1345, system - 1345, "Extra", "CD_partition_scheme", 0),
	entry(system, 32 * MIB, "ARC System Partition", "DOS_FAT_16", 0x40000033),
]
start = system + 32 * MIB
for i, mib in enumerate(macs):
	length = mib * MIB
	if i == len(macs) - 1 and start + length == capacity:
		length -= 4
	entries.append(entry(start, length, f"Mac Partition {i:02d}", "Apple_HFS", 0x40000033))
	start += length
if capacity > start:
	entries.append(entry(start, capacity - start, "Extra", "Apple_Free", 0))

mbr = bytearray(512)
struct.pack_into(">HHI", mbr, 0, 0x4552, 512, capacity)
struct.pack_into("<I", mbr, 0x1B8, 0xC0FFEE11)
guard_end = min(capacity, 8192 * MIB)
slots = [
	(0, 0x41, 64, 1984),
	(0, 0x07 if nt_mib > 2048 else 0x06, 2048, nt_mib * MIB),
	(0, 0x06, system, 32 * MIB),
	(0x7F, 0xEE, system + 32 * MIB, guard_end - (system + 32 * MIB)),
]
for i, (active, kind, lba, n) in enumerate(slots):
	struct.pack_into("<B3xB3xII", mbr, 0x1BE + 16 * i, active, kind, lba, n)
mbr[0x1FE:0x200] = b"\x55\xaa"
backup = bytearray(mbr)
backup[:0x1B8] = bytes(0x1B8)

with open(out, "wb") as f:
	f.truncate(capacity * 512)
	f.seek(0)
	f.write(mbr)
	for e in entries:
		f.write(e)
	f.seek(64 * 512)
	f.write(backup)
