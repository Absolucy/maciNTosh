# /// script
# dependencies = ["qemu.qmp"]
# ///
"""Stage with ARCPART_QEMU_TEST=1 ARCPART_FEATURES=handoff-test, then run with uv."""

import argparse
import concurrent.futures
import re
import shutil
import struct
import subprocess
import tempfile
import time
from pathlib import Path

from vm import Vm, make_disk

ROOT = Path(__file__).resolve().parents[1]
MIB = 2048
HFS = "Apple_HFS"
LINUX = [
	("Linux bootstrap", "Apple_Bootstrap", 1),
	("Linux root", "Apple_UNIX_SVR2", 256),
	("Linux swap", "Apple_UNIX_SVR2", 1024),
]
CLASSIC = ("Mac OS 9", HFS, 128)
OSX = ("Mac OS X", HFS, 128)
BSD = ("OpenBSD", "OpenBSD", 128)
# disk MiB, NT MiB, ordered user entries, optional handoff fixture key
CASES = {
	"ntfs": (4096, 2049, [("Mac OS 9", HFS, 512)], None),
	"tail": (4096, 2048, [], None),
	"exact": (2081, 2048, [], None),
	"max": (9216, 8030, [CLASSIC, OSX, ("Shared data", HFS, 897)], None),
	"mixed": (2048, 128, [OSX, *LINUX, BSD], None),
	"classic": (2048, 0, [CLASSIC, *LINUX, BSD], None),
	"plain": (2048, 0, [OSX], None),
	"linux": (2048, 0, LINUX, None),
	"full": (100, 1, [("Tiny", HFS, 1)] * 54, "7"),
	"overflow": (100, 1, [], "6"),
	"oversize": (9216, 8031, [], "8"),
	"changed": (2048, 1, [], "4"),
	"badname": (2048, 1, [], "5"),
	"badcount": (2048, 1, [], "2"),
	"mismatch": (2048, 1, [], "3"),
	"cancel": (4096, 2049, [], None),
}


REJECT = {"changed", "badname", "badcount", "mismatch", "overflow", "oversize"}


def seed(disk, size, nt, volumes):
	make_disk(disk, f"{size}M")
	next_lba = (33 + nt) * MIB if nt else (832 if CLASSIC in volumes else 64)
	points = {64, 1345, 2048, (nt + 1) * MIB + 2, size * MIB - 1}
	for _, _, mib in volumes:
		end = next_lba + mib * MIB
		if nt and end == size * MIB:
			end -= 4
		points.update([next_lba, next_lba + 2, end - 2, (next_lba - 2) // 512])
		next_lba = end
	with disk.open("r+b") as f:
		for point in points:
			for lba in range(point - 1, point + 3):
				if 64 <= lba < size * MIB:
					f.seek(lba * 512)
					f.write(bytes([lba % 251 + 1]) * 512)
		f.seek(63 * 512)
		f.write(b"arcpart disposable QEMU image\0")


def edit(vm, nt, volumes):
	def amount(mib):
		for k in ["s", *str(mib), "m", "ret"]:
			vm.key(k, settle=0.35)

	vm.key("l", settle=0.5)
	if nt:
		amount(nt)
	else:
		vm.key("spc", settle=0.5)
	for name in ["Mac OS 9", "Mac OS X", "Shared data", "Linux root", "OpenBSD"]:
		vm.key("down", settle=0.35)
		for label, _, mib in volumes:
			if name == label:
				vm.key("spc", settle=0.5)
				amount(mib)
	vm.key("ret", settle=1)
	vm.screenshot("preview")
	vm.key("r", settle=1)
	vm.screenshot("review")
	vm.key("ret", settle=2)


def run(stage, name):
	size, nt, volumes, key = CASES[name]
	case = Path(tempfile.mkdtemp(prefix=name + "-", dir=stage))
	print(case, flush=True)
	disk = case / "test.raw"
	seed(disk, size, nt, volumes)
	subprocess.run(["cp", "--sparse=always", disk, case / "before.raw"], check=True)
	shutil.copyfile(stage / "boot.iso", case / "boot.iso")
	vm = Vm(case, case / "boot.iso", disk, ["ide_sector_write", "blk_co_pwritev"], usb_only=True)
	try:
		time.sleep(18)
		vm.key("down")
		vm.key("ret", settle=2)
		vm.key("down")
		vm.key("ret", settle=8)
		vm.screenshot("viewer")
		if key:
			vm.key(key, settle=2)
		else:
			edit(vm, nt, volumes)
		vm.screenshot("validation")
		assert vm.trace_size() == 0
		if name == "cancel":
			wait_screen(vm, "validation", "Press .* to erase")
			vm.key("n", settle=1)
			message = "Cancelled"
		elif name in REJECT:
			message = "REJECTED"
		else:
			vm.key("y", settle=2)
			wait_screen(vm, "before-cleanup", "Before HFS cleanup")
			start = vm.trace_size()
			vm.key("spc", settle=2)
			count = sum(kind == HFS for _, kind, _ in volumes) * 2
			digits = str(count).replace("0", "[0O]")
			wait_screen(vm, "after-cleanup", rf"cleanup OK, {digits} ")
			end = vm.trace_size()
			(case / "offsets").write_text(f"{start} {end}")
			vm.key("spc", settle=2)
			message = "written successfully"
		wait_screen(vm, "result", message)
	finally:
		vm.quit()
	verify(stage, case, name)
	print(f"{name} passed", flush=True)


def requests(log):
	ide, block = [], []
	assert not log or log.endswith(b"\n"), "partial trace line"
	for line in log.splitlines():
		if m := re.fullmatch(rb"ide_sector_write sector=(\d+) nsectors=(\d+)", line):
			ide.append(tuple(int(n) for n in m.groups()))
		else:
			m = re.match(rb"blk_co_pwritev .* offset (\d+) bytes (\d+) flags ", line)
			assert m, line
			block.append(tuple(int(n) for n in m.groups()))
	assert [(s * 512, n * 512) for s, n in ide] == block
	return [i for start, count in ide for i in range(start, start + count)]


def expected(size, nt, volumes):
	entries = [(1, 63, "Apple", "Apple_partition_map")]
	if nt:
		entries.append((64, 1, "Extra", "CD_partition_scheme"))
	if nt or CLASSIC in volumes:
		base = 64 + bool(nt)
		entries.extend(
			[
				(base, 128, "Macintosh", "Apple_Driver_ATA"),
				(base + 128, 128, "Macintosh", "Apple_Driver_ATA"),
				(base + 256, 512, "Patch Partition", "Apple_Patches"),
			]
		)
	if nt:
		system = (1 + nt) * MIB
		entries.extend(
			[
				(833, 512, "Windows NT", HFS),
				(1345, system - 1345, "Extra", "CD_partition_scheme"),
				(system, 65536, "ARC System Partition", "DOS_FAT_16"),
			]
		)
	next_lba = entries[-1][0] + entries[-1][1]
	cleanup = []
	for label, kind, mib in volumes:
		length = mib * MIB
		if nt and next_lba + length == size * MIB:
			length -= 4
		entries.append((next_lba, length, label, kind))
		if kind == HFS:
			cleanup.extend([next_lba + 2, next_lba + length - 2])
		next_lba += length
	if next_lba < size * MIB:
		entries.append((next_lba, size * MIB - next_lba, "Extra", "Apple_Free"))
	return entries, cleanup


def check_drivers(iso, sector, hybrid):
	base = 64 + hybrid
	writes = []
	for i, tag in enumerate(["ptDR", "wiki"]):
		data = (iso / "Drivers" / f"Apple_Driver_ATA.{tag}.drvr").read_bytes()
		if i and hybrid:
			data = data.replace(b"\x01\xfe\x0c", b"\0\0\x0c", 1)
		# Open Firmware reads the staged ISO in 2048-byte blocks.
		length = (len(data) + 2047) & ~2047
		n = (length + 511) // 512
		lba = base + i * 128
		entry = sector(2 + hybrid + i)
		assert struct.unpack_from(">IHH", sector(0), 18 + i * 8) == (lba, n, [0x701, 0xF8FF][i])
		assert struct.unpack_from(">I", entry, 96)[0] == length
		assert entry[136:140] == tag.encode()
		payload = sector(lba, n)[:length]
		assert payload.startswith(data)
		checksum = 0
		for byte in payload:
			value = (checksum + byte) & 65535
			checksum = ((value << 1) & 65535) | (value >> 15)
		assert struct.unpack_from(">I", entry, 116)[0] == (checksum or 65535)
		writes.extend(range(lba, lba + n))
	assert sector(base + 256) == bytes(512)
	return writes + [base + 256]


def check_hybrid(iso, sector, size, nt):
	system = (nt + 1) * MIB
	guard = system + 65536
	assert sector(0)[510:] == b"\x55\xaa" and sector(0)[440:444] != bytes(4)
	assert sector(64) == bytes(440) + sector(0)[440:]
	slots = [
		(0, 0x41, 64, 1984),
		(0, 7 if nt > 2048 else 6, 2048, nt * MIB),
		(0, 6, system, 65536),
		(127, 238, guard, min(size, 8192) * MIB - guard),
	]
	for i, slot in enumerate(slots):
		assert struct.unpack_from("<B3xB3xII", sector(0), 446 + i * 16) == slot
	template = (iso / "boot.img").read_bytes()
	boot = bytearray(template)
	for i in (1, 2):
		pos = template.index(f"*STAGE{i}*".encode())
		data = (iso / f"stage{i}.elf").read_bytes()
		boot[pos : pos + len(data)] = data
	assert sector(833, 512) == boot
	assert sector(1345, 2) == b"SYSTEMPARTITION=multi(1)multi(0)disk(0)rdisk(0)partition(3)".ljust(
		1024, b"\0"
	)
	assert sector(system)[54:62] == b"FAT16   " and sector(system)[510:] == b"\x55\xaa"
	assert sector(system + 1, 160) == (b"\xf8\xff\xff\xff".ljust(64 * 512, b"\0") * 2 + bytes(32 * 512))
	writes = [*range(833, 1347), *range(system, system + 161)]
	if nt <= 2048:
		assert sector(2048) == bytes(512)
		return writes + [2048]
	assert sector(2048)[3:11] == b"NTFS    " and sector(2048) == sector(system - 1)
	assert struct.unpack_from("<Q", sector(2048), 40)[0] == nt * MIB - 1
	mirror = 2048 + ((nt * MIB - 1) // 16) * 8
	assert sector(2080)[:4] == b"FILE" and sector(2080, 32) == sector(mirror, 32)
	# Boot, bitmap and MFT. Then mirror, log, AttrDef, root, allocation bitmap and upcase.
	clusters = 4 + 1024 + 9 + 1 + (nt + 127) // 128 + 32
	return writes + [*range(2048, 2208), *range(mirror, mirror + clusters * 8), system - 1]


def verify(stage, case, name):
	size, nt, volumes, _ = CASES[name]
	disk = case / "test.raw"
	log = (case / "writes.log").read_bytes()
	before = case / "before.raw"
	if name == "cancel" or name in REJECT:
		assert not log
		subprocess.run(["cmp", before, disk], check=True)
		return
	entries, cleanup = expected(size, nt, volumes)
	start, end = map(int, (case / "offsets").read_text().split())
	assert 0 < start <= end == len(log)
	assert requests(log[start:end]) == cleanup
	assert log[start:end].count(b"ide_sector_write") == len(cleanup)
	report = subprocess.check_output([ROOT / "target/debug/host", "inspect", disk], text=True)
	(case / "inspect.txt").write_text(report)
	assert ("format ArcHybrid" if nt else "format Apm") in report
	with disk.open("rb") as f:

		def sector(lba, count=1):
			f.seek(lba * 512)
			return f.read(count * 512)

		drivers = bool(nt or CLASSIC in volumes)
		assert struct.unpack_from(">HHI8xH", sector(0)) == (0x4552, 512, size * MIB, 2 * drivers)
		for i, (lba, length, label, kind) in enumerate(entries, 1):
			raw = sector(i)
			assert struct.unpack_from(">4I", raw) == (0x504D0000, len(entries), lba, length)
			assert raw[16:80] == struct.pack(">32s32s", label.encode(), kind.encode())
			assert struct.unpack_from(">II", raw, 80) == (0, length)
			assert (
				f'apm {i} count {len(entries)} start {lba} len {length} name "{label}" type "{kind}"'
				in report
			)
		assert not any(sector(len(entries) + 1, 63 - len(entries)))
		writes = list(range(65 if nt else 64))
		if drivers:
			writes += check_drivers(stage / "iso", sector, bool(nt))
		if nt:
			writes += check_hybrid(stage / "iso", sector, size, nt)
		else:
			assert not any(sector(0)[440:])
		assert all(sector(lba) == bytes(512) for lba in cleanup)
		assert requests(log[:start]) == writes
		# Restore only the declared writes in a scratch copy, then compare the entire image.
		scratch = case / "untouched.raw"
		subprocess.run(["cp", "--sparse=always", disk, scratch], check=True)
		with scratch.open("r+b") as copy, before.open("rb") as original:
			for lba in writes + cleanup:
				original.seek(lba * 512)
				copy.seek(lba * 512)
				copy.write(original.read(512))
		subprocess.run(["cmp", before, scratch], check=True)
		scratch.unlink()


def wait_screen(vm, shot, pattern):
	deadline = time.monotonic() + 45
	while True:
		path = vm.screenshot(shot)
		text = subprocess.check_output(["tesseract", path, "stdout", "--psm", "6"], text=True)
		if re.search(pattern, text, re.IGNORECASE):
			return
		if time.monotonic() > deadline:
			raise RuntimeError(f"{path}: expected {pattern}, got {text}")
		time.sleep(1)


def main():
	parser = argparse.ArgumentParser()
	parser.add_argument("stage", type=Path)
	parser.add_argument("cases", nargs="*")
	args = parser.parse_args()
	subprocess.run(["cargo", "build", "-p", "host"], cwd=ROOT, check=True)
	names = list(args.cases or CASES)
	if set(names) - CASES.keys():
		parser.error("unknown case, choose from " + ", ".join(CASES))
	# Establish a positive control before accepting any zero-write results.
	if set(names) & (REJECT | {"cancel"}):
		run(args.stage.resolve(), "tail")
		if "tail" in names:
			names.remove("tail")
	with concurrent.futures.ThreadPoolExecutor(6) as pool:
		list(pool.map(lambda name: run(args.stage.resolve(), name), names))


if __name__ == "__main__":
	main()
