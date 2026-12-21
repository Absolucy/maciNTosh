#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-2.0-only
# usage: patch_comctl32.py IN.dll [OUT.dll]
#
# Patches NT 4.0 PowerPC COMCTL32.dll (4.70 RTM and SP2) so TVM_GETNEXTITEM
# with TVGN_CHILD (4) treats hItem == TVI_ROOT (0xFFFF0000) the same as NULL,
# matching ComCtl32 4.71+ / NT5. Without this, apps using CTreeCtrl::GetChildItem
# with TVI_ROOT (such as BYOND 334 Dream Maker) crash dereferencing 0xFFFF0008.
#
# In TV_GetNextItem, the TVGN_CHILD NULL branch duplicates TVGN_ROOT's 3-insn
# return right above it, giving 5 instruction slots to replace:
#   cmplwi cr1, r8, 0           ->  addis   r11, r8, 1
#   bf     6, +0x28             ->  rlwinm. r11, r11, 0, 16, 14
#   lwz    r3, 28(r9)           ->  beq     -0x14  (reuse TVGN_ROOT return)
#   lwz    r3, 8(r3)            ->  b       +0x20  (fall through to non-root)
#   b      epilogue             ->  nop
# ((r8 + 0x10000) & ~0x10000) == 0 holds for exactly 0x00000000 and 0xFFFF0000.

import struct
import sys
from pathlib import Path

IMAGE_FILE_MACHINE_POWERPC = 0x01F0

# 3-word TVGN_ROOT prefix followed by the 5-word TVGN_CHILD block.
PREFIX = struct.pack("<3I", 0x8069001C, 0x80630008, 0x480000FC)
OLD_CHILD = struct.pack(
	"<5I",
	0x28880000,  # cmplwi cr1, r8, 0
	0x40860028,  # bf 6, +0x28
	0x8069001C,  # lwz r3, 28(r9)
	0x80630008,  # lwz r3, 8(r3)
	0x480000E8,  # b epilogue
)
NEW_CHILD = struct.pack(
	"<5I",
	0x3D680001,  # addis r11, r8, 1
	0x556B041D,  # rlwinm. r11, r11, 0, 16, 14
	0x4182FFEC,  # beq -0x14
	0x48000020,  # b +0x20
	0x60000000,  # nop
)

OLD_SEQ = PREFIX + OLD_CHILD
NEW_SEQ = PREFIX + NEW_CHILD


def pe_checksum(data: bytes | bytearray, checksum_off: int) -> int:
	total = 0
	for i in range(0, len(data) - 1, 2):
		if checksum_off <= i < checksum_off + 4:
			continue
		total += data[i] | (data[i + 1] << 8)
		total = (total & 0xFFFF) + (total >> 16)
	if len(data) % 2:
		total += data[-1]
		total = (total & 0xFFFF) + (total >> 16)
	total = (total & 0xFFFF) + (total >> 16)
	return (total + len(data)) & 0xFFFFFFFF


def text_span(data: bytes | bytearray, pe: int) -> tuple[int, int]:
	nsects = struct.unpack_from("<H", data, pe + 6)[0]
	opt_size = struct.unpack_from("<H", data, pe + 20)[0]
	table = pe + 24 + opt_size
	for i in range(nsects):
		off = table + i * 40
		name = bytes(data[off : off + 8]).rstrip(b"\0")
		if name == b".text":
			raw_size, raw_ptr = struct.unpack_from("<II", data, off + 16)
			return raw_ptr, raw_ptr + raw_size
	sys.exit("no .text section found")


def find_all(haystack: bytes | bytearray, needle: bytes, start: int, end: int) -> list[int]:
	hits = []
	pos = start
	while True:
		idx = haystack.find(needle, pos, end)
		if idx < 0:
			return hits
		hits.append(idx)
		pos = idx + 4


def patch_bytes(data: bytearray) -> tuple[bool, int, int, int]:
	if len(data) < 0x40 or data[:2] != b"MZ":
		sys.exit("not a PE file")
	pe = struct.unpack_from("<I", data, 0x3C)[0]
	if data[pe : pe + 4] != b"PE\0\0":
		sys.exit("bad PE signature")
	machine = struct.unpack_from("<H", data, pe + 4)[0]
	if machine != IMAGE_FILE_MACHINE_POWERPC:
		sys.exit(f"machine {machine:#06x}, expected PowerPC ({IMAGE_FILE_MACHINE_POWERPC:#06x})")

	checksum_off = pe + 24 + 64
	old_sum = struct.unpack_from("<I", data, checksum_off)[0]
	if old_sum != 0 and old_sum != pe_checksum(data, checksum_off):
		sys.exit("existing PE checksum mismatch; refusing to patch")

	start, end = text_span(data, pe)
	already = find_all(data, NEW_SEQ, start, end)
	if len(already) == 1 and not find_all(data, OLD_SEQ, start, end):
		return False, already[0] + len(PREFIX), old_sum, old_sum

	hits = find_all(data, OLD_SEQ, start, end)
	if len(hits) != 1:
		sys.exit(f"expected 1 TV_GetNextItem match in .text, found {len(hits)}")

	patch_off = hits[0] + len(PREFIX)
	data[patch_off : patch_off + len(NEW_CHILD)] = NEW_CHILD
	new_sum = pe_checksum(data, checksum_off) if old_sum != 0 else 0
	struct.pack_into("<I", data, checksum_off, new_sum)
	return True, patch_off, old_sum, new_sum


def main() -> None:
	if len(sys.argv) not in (2, 3):
		sys.exit(f"usage: {sys.argv[0]} IN.dll [OUT.dll]")
	src = Path(sys.argv[1])
	dst = Path(sys.argv[2]) if len(sys.argv) == 3 else src

	data = bytearray(src.read_bytes())
	changed, off, old_sum, new_sum = patch_bytes(data)
	if not changed:
		if dst != src:
			dst.write_bytes(data)
		print(f"{dst}: already patched at file offset {off:#x}")
		return

	dst.write_bytes(data)
	print(f"{dst}: patched TV_GetNextItem at file offset {off:#x}, checksum {old_sum:#010x} -> {new_sum:#010x}")


if __name__ == "__main__":
	main()
