# /// script
# dependencies = ["qemu.qmp"]
# ///
"""Runs the viewer against a private copy of a firmware-created disk,
screenshots each screen, launches it twice, and proves arcpart issued no
disk writes by slicing QEMU's write trace around the runs.

usage: uv run tools/smoke_viewer.py <case-dir> [source-image]   (after tools/stage.sh <case-dir>)
"""

import subprocess
import sys
import time
from pathlib import Path

sys.path.insert(0, str(Path(__file__).parent))
from vm import Vm

RAMDISK_PATH = "multi(5)disk(0)fdisk(0)\\arcpart.exe"
DEFAULT_SOURCE = Path.home() / "Documents/maciNTosh-releases/local/nt4disk-clean.img"
WRITE_EVENTS = ["ide_sector_write", "blk_co_pwritev"]

case = Path(sys.argv[1]).resolve()
source = Path(sys.argv[2]) if len(sys.argv) > 2 else DEFAULT_SOURCE
disk = case / "test.raw"
disk.unlink(missing_ok=True)
subprocess.run(["cp", "--sparse=always", str(source), str(disk)], check=True)
disk.chmod(0o600)


def launch(vm: Vm):
	vm.key("ret")
	time.sleep(1)
	vm.type(RAMDISK_PATH)
	vm.key("ret")
	time.sleep(8)


vm = Vm(case, case / "boot.iso", disk, trace_events=WRITE_EVENTS, usb_only=True)
try:
	time.sleep(18)
	# the reference disk has one NT boot entry: Down cancels auto-boot and
	# lands on "Run a program", which ARC keeps selected after a program returns
	vm.key("down")
	time.sleep(2)
	vm.screenshot("00-menu")
	start = vm.trace_size()

	launch(vm)
	vm.screenshot("10-viewer")
	vm.key("down")
	time.sleep(1)
	vm.screenshot("11-down")
	vm.key("up")
	vm.key("ret")
	time.sleep(1)
	vm.screenshot("12-expanded")
	vm.key("m")
	time.sleep(1)
	vm.screenshot("13-raw")
	vm.key("esc")
	vm.key("tab")
	time.sleep(2)
	vm.screenshot("14-tab")
	vm.key("esc")
	time.sleep(1)
	vm.screenshot("15-exited")
	vm.key("spc")
	time.sleep(2)
	vm.screenshot("16-menu-again")

	launch(vm)
	vm.screenshot("20-relaunch")
	vm.key("esc")
	time.sleep(1)
	vm.key("spc")
	time.sleep(2)
	end = vm.trace_size()
	vm.screenshot("21-menu-after-relaunch")
finally:
	vm.quit()

log = vm.trace_log.read_bytes() if vm.trace_log.exists() else b""
window = log[start:end]
print(f"trace bytes before arcpart: {start}, during: {len(window)}")
print("writes during arcpart:", window.decode(errors="replace").strip() or "none")
same = subprocess.run(["cmp", "-s", str(source), str(disk)]).returncode == 0
print("disk identical to source after the whole run:", same)
