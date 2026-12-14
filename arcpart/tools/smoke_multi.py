# /// script
# dependencies = ["qemu.qmp"]
# ///
"""Viewer across several disks: the reference disk, a 6 GiB hybrid with Mac
volumes on the second IDE slot, and a 1 GiB legacy NT-only hybrid on USB
storage. Tab walks them; the write trace must stay empty.

usage: uv run tools/smoke_multi.py <case-dir>   (after tools/stage.sh <case-dir>)
"""

import subprocess
import sys
import time
from pathlib import Path

sys.path.insert(0, str(Path(__file__).parent))
from vm import Vm

RAMDISK_PATH = "multi(5)disk(0)fdisk(0)\\arcpart.exe"
SOURCE = Path.home() / "Documents/maciNTosh-releases/local/nt4disk-clean.img"
tools = Path(__file__).parent
case = Path(sys.argv[1]).resolve()

disk = case / "test.raw"
disk.unlink(missing_ok=True)
subprocess.run(["cp", "--sparse=always", str(SOURCE), str(disk)], check=True)
mac = case / "mac6g.raw"
usb = case / "usb1g.raw"
subprocess.run([sys.executable, "-I", str(tools / "make_hybrid.py"), str(mac), "6144", "2049", "512", "1024"], check=True)
subprocess.run([sys.executable, "-I", str(tools / "make_hybrid.py"), str(usb), "1024", "512"], check=True)
originals = {p: p.read_bytes()[: 64 * 512 + 512] for p in (mac, usb)}

vm = Vm(case, case / "boot.iso", disk, trace_events=["ide_sector_write", "blk_co_pwritev"], usb_only=True, second_ide=mac, usb_disks=[usb])
try:
	time.sleep(18)
	vm.key("down")
	time.sleep(2)
	vm.screenshot("m00-menu")
	vm.key("ret")
	time.sleep(1)
	vm.type(RAMDISK_PATH)
	vm.key("ret")
	time.sleep(8)
	vm.screenshot("m10-hd00")
	vm.key("tab")
	time.sleep(3)
	vm.screenshot("m20-hd01")
	for _ in range(3):
		vm.key("down")
	time.sleep(1)
	vm.screenshot("m21-hd01-mac")
	vm.key("end")
	time.sleep(1)
	vm.screenshot("m22-hd01-free")
	vm.key("tab")
	time.sleep(3)
	vm.screenshot("m30-hd02")
	vm.key("end")
	time.sleep(1)
	vm.screenshot("m31-hd02-legacy")
	vm.key("esc")
	time.sleep(2)
finally:
	vm.quit()

log = vm.trace_log.read_text(errors="replace") if vm.trace_log.exists() else ""
print(f"write trace lines for the whole run: {len(log.splitlines())}")
print("\n".join(log.splitlines()[:6]))
for p, head in originals.items():
	print(f"{p.name} metadata unchanged: {p.read_bytes()[: len(head)] == head}")
