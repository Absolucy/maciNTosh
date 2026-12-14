# /// script
# dependencies = ["qemu.qmp"]
# ///
"""Exercise the physical initialization protocol against private QEMU images."""
import argparse
import struct
import tempfile
import zlib
from contextlib import contextmanager
from pathlib import Path

from boot_usb import build
from recovery import BASE, inspect
from vm import Vm, make_disk
from smoke_writer import wait_screen

parser = argparse.ArgumentParser(description=__doc__)
parser.add_argument("stage", type=Path)
mode = parser.add_mutually_exclusive_group()
mode.add_argument("--preserve", action="store_true", help="keep existing HFS and HFSX partitions")
mode.add_argument("--reset", action="store_true", help="replace overlapping MBR entries on a sparse 512 GB disk")
mode.add_argument("--large", action="store_true", help="exercise LBA48 on a sparse 160 GiB disk")
args = parser.parse_args()
stage = args.stage.resolve()
case = Path(tempfile.mkdtemp(dir=stage))
print(case, flush=True)
disk = case / "test.raw"
stick = case / "recovery.raw"
make_disk(disk, str(1000215216 * 512) if args.reset else "160G" if args.large else "4096M")
build(stage, stick)
saved = stick.read_bytes()
base = BASE * 512
code = zlib.crc32(struct.pack("<41s21s", b"QEMU HARDDISK", b"QM00001")) % 1000000


original = bytearray(65 * 512)
phrase = f"erase {code:06}\n"
if args.preserve:
	phrase = f"keep {code:06}\n"
	end = disk.stat().st_size // 512
	start = 3072 * 2048 + 7
	struct.pack_into(">2sHI", original, 0, b"ER", 512, end)
	entries = [
		(1, 63, b"Apple_partition_map"),
		(start, 100003, b"Apple_HFS"),
		(start + 100003, 19, b"Apple_Free"),
		(start + 100022, end - start - 100022, b"Apple_HFSX"),
		(64, start - 64, b"Apple_Free"),
	]
	with disk.open("r+b") as f:
		for i, (lba, length, kind) in enumerate(entries, 1):
			struct.pack_into(">4sIII32s32sIII", original, i * 512, b"PM", len(entries), lba,
				length, b"Mac\xff".ljust(32, b"!"), kind, 0, length, 0x4000007f)
			original[i * 512 + 499] = i
			if kind.startswith(b"Apple_HFS"):
				for offset in (2, length // 2, length - 2):
					f.seek((lba + offset) * 512)
					f.write(bytes([i]) * 512)
else:
	# A real, populated primary MBR partition.
	struct.pack_into("<B3xB3xII", original, 446, 0x80, 7, 2048, 2097152)
	original[510:512] = b"\x55\xaa"
if args.reset:
	# Overlap the first partition. Ordinary erase must not authorize this.
	struct.pack_into("<B3xB3xII", original, 462, 0, 7, 4096, 65536)
	phrase = f"reset {code:06}\n"
with disk.open("r+b") as f:
	f.write(original)


@contextmanager
def boot(name):
	out = case / name
	out.mkdir()
	vm = Vm(out, stage / "boot.iso", disk, ["ide_sector_write"], usb_only=True, usb_disks=[stick])
	try:
		wait_screen(vm, "menu", "Detected block")
		vm.key("down")
		vm.key("ret", settle=2)
		vm.key("down")
		vm.key("ret", settle=8)
		vm.screenshot("entry")
		yield vm
	finally:
		vm.quit()


def submit(vm, prompt="then Enter"):
	size = ["s", "1", "2", "8", "g", "ret"] if args.large else []
	keys = ["p"] if args.preserve else ["l", "left", "down", "spc", *size]
	if args.reset:
		keys = ["l", *["right"] * 4, "down", "spc", "right", "down", "spc", *["right"] * 4]
		if prompt == "then Enter":
			prompt = "Type reset"
	for k in [*keys, "ret", "r", "ret"]:
		vm.key(k, settle=0.5 if args.reset else 1)
	wait_screen(vm, "prompt", prompt)


with boot("cancel") as vm:
	submit(vm)
	vm.key("e" if args.reset else "esc")
	wait_screen(vm, "result", "cancelled")
	assert vm.trace_size() == 0
assert stick.read_bytes() == saved
with disk.open("r+b") as f:
	f.seek(-512, 2)
	f.write(b"EFI PART")
with boot("conflict") as vm:
	submit(vm, "backup GPT signature")
	assert vm.trace_size() == 0
assert stick.read_bytes() == saved
with disk.open("r+b") as f:
	f.seek(-512, 2)
	f.write(bytes(512))
with boot("interrupt") as vm:
	submit(vm)
	vm.type(phrase)
	wait_screen(vm, "first", "First [uw]rite complete")
	assert vm.trace_size() > 0
assert stick.read_bytes()[base + 148 * 512] == 2
assert stick.read_bytes()[:base + 512] == saved[:base + 512]
assert stick.read_bytes()[base + 1024:base + 67 * 512] == original
with disk.open("rb") as f:
	assert f.read(64 * 512) == original[:64 * 512]
	assert any(f.read(512))
with boot("interrupted") as vm:
	wait_screen(vm, "result", "Interrupted initialization")
	assert vm.trace_size() == 0

with disk.open("r+b") as f:
	f.write(original)
interrupted = stick.read_bytes()
with boot("apply") as vm:
	wait_screen(vm, "warning", "Interrupted initialization")
	vm.key("spc", settle=6)
	submit(vm)
	vm.type(phrase)
	wait_screen(vm, "first", "First [uw]rite complete")
	vm.key("spc")
	wait_screen(vm, "result", "Layout verified")
	assert vm.trace_size() > 0
assert stick.read_bytes()[:base + 150 * 512] == interrupted[:base + 150 * 512]
assert stick.read_bytes()[base + 151 * 512:base + 216 * 512] == original
expected = []
with disk.open("rb") as f:
	for lba, size, crc in inspect(stick):
		f.seek(lba * 512)
		assert zlib.crc32(f.read(size)) == crc, lba
		expected.extend(range(lba, lba + (size + 511) // 512))
actual = []
for line in (case / "apply/writes.log").read_text().splitlines():
	_, sector, count = line.split()
	lba = int(sector.split("=")[1])
	actual.extend(range(lba, lba + int(count.split("=")[1])))
assert actual == expected
if args.preserve:
	assert max(actual) < start - 7
	with disk.open("rb") as f:
		for old, new in [(2, 10), (4, 12)]:
			record = original[old * 512:(old + 1) * 512]
			struct.pack_into(">I", record, 4, 12)
			f.seek(new * 512)
			assert f.read(512) == record
			lba, length, _ = entries[old - 1]
			for offset in (2, length // 2, length - 2):
				f.seek((lba + offset) * 512)
				assert f.read(512) == bytes([old]) * 512
if args.reset:
	with disk.open("rb") as f:
		for index, start, count in [(7, 1345, 16446143), (8, 16447488, 65536),
				(9, 16513024, 4194304), (10, 20707328, 16777216), (11, 37484544, 962729984)]:
			f.seek(index * 512)
			assert struct.unpack(">4I", f.read(16)) == (0x504d0000, 11, start, count)
if args.large:
	# The alternate HFS header is two sectors before the end of the Mac volume.
	assert max(actual) == (33 + 3072 + 128 * 1024) * 2048 - 2
with boot("verify") as vm:
	wait_screen(vm, "result", "recheck passed")
	assert vm.trace_size() == 0
# Change an NTFS sector well outside the map fingerprint.
with disk.open("r+b") as f:
	f.seek(2048 * 512)
	f.write(b"broken")
with boot("damaged") as vm:
	wait_screen(vm, "result", "Readback failed at sector 2048")
	assert vm.trace_size() == 0
