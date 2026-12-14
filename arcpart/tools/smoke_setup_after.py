# /// script
# dependencies = ["qemu.qmp"]
# ///
"""Optionally runs arcpart.exe, then starts NT setupldr from the NT CD in the
same boot and walks the HAL disk prompt, which reads drivers.img.

Proves a returned program, and the firmware changes, leave NT setup working.
usage: uv run tools/smoke_setup_after.py <case-dir> [boot-iso] [--no-arcpart]
"""

import sys
import time
from pathlib import Path

sys.path.insert(0, str(Path(__file__).parent))
from vm import Vm, make_disk

RAMDISK_PATH = "multi(5)disk(0)fdisk(0)\\arcpart.exe"
SETUPLDR_PATH = "cd01:\\ppc\\setupldr"

args = [a for a in sys.argv[1:] if not a.startswith("--")]
run_arcpart = "--no-arcpart" not in sys.argv
case = Path(args[0]).resolve()
boot_iso = Path(args[1]).resolve() if len(args) > 1 else case / "boot.iso"
disk = case / "test.raw"
make_disk(disk, "4G")
vm = Vm(case, boot_iso, disk)
try:
	time.sleep(25)
	if run_arcpart:
		vm.key("ret")
		time.sleep(1)
		vm.type(RAMDISK_PATH)
		vm.key("ret")
		time.sleep(8)
		vm.screenshot("20-arcpart")
		vm.key("esc")
		time.sleep(1)
		vm.key("spc")
		time.sleep(2)
	vm.key("ret")
	time.sleep(1)
	vm.type(SETUPLDR_PATH)
	vm.key("ret")
	time.sleep(90)
	vm.screenshot("30-setup")
	# "Other" is preselected; setup then asks for the manufacturer disk
	vm.key("ret")
	time.sleep(5)
	vm.screenshot("31-oem-prompt")
	vm.key("ret")
	time.sleep(15)
	vm.screenshot("32-oem-list")
finally:
	vm.quit()
