# /// script
# dependencies = ["qemu.qmp"]
# ///
"""Firmware setup after the Partition editor entry moved the other items
down: the old repartitioner and the boot partition updater still open their
disk lists and cancel, and the shipping arcpart build reports that nothing
was submitted. Runs with 128 MiB of RAM; the write trace must stay empty.

usage: uv run tools/smoke_setup_menu.py <case-dir>   (after tools/stage.sh <case-dir>)
"""

import sys
import time
from pathlib import Path

sys.path.insert(0, str(Path(__file__).parent))
from vm import Vm, make_disk

case = Path(sys.argv[1]).resolve()
disk = case / "blank.raw"
make_disk(disk, "4G")


def enter_setup(vm: Vm):
	# blank disk: no boot entries, so the menu is Run a program / Run firmware setup /
	# Start Windows NT Setup / Restart
	vm.key("ret")
	time.sleep(2)


vm = Vm(case, case / "boot.iso", disk, trace_events=["ide_sector_write", "blk_co_pwritev"], usb_only=True, memory_mib=128)
try:
	time.sleep(25)
	vm.key("down")
	enter_setup(vm)
	vm.screenshot("s0-setup-menu")

	vm.key("ret")  # Repartition disk for NT installation
	time.sleep(2)
	vm.screenshot("s1-repartition-disks")
	vm.key("down")  # Cancel, after the single disk
	vm.key("ret")
	time.sleep(2)

	enter_setup(vm)
	vm.key("down")
	vm.key("down")  # Update boot partition on disk
	vm.key("ret")
	time.sleep(2)
	vm.screenshot("s2-update-disks")
	vm.key("down")
	vm.key("ret")
	time.sleep(2)

	enter_setup(vm)
	vm.key("down")  # Partition editor
	vm.key("ret")
	time.sleep(8)
	vm.screenshot("s3-editor")
	vm.key("esc")
	time.sleep(2)
	vm.screenshot("s4-nothing-submitted")
	vm.key("spc")
	time.sleep(2)
	vm.screenshot("s5-back-in-setup")
	size = vm.trace_size()
finally:
	vm.quit()
print(f"write trace bytes for the whole run: {size}")
