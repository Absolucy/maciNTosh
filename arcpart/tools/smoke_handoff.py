# /// script
# dependencies = ["qemu.qmp"]
# ///
"""Exercises the Partition editor handoff with the handoff-test build: a
valid request, a cancel right after it (the buffer must have been cleared),
and every malformed variant. ARC must report each one and write nothing.

usage: ARCPART_FEATURES=handoff-test tools/stage.sh <case-dir>
       uv run tools/smoke_handoff.py <case-dir>
"""

import subprocess
import sys
import time
from pathlib import Path

sys.path.insert(0, str(Path(__file__).parent))
from vm import Vm

SOURCE = Path.home() / "Documents/maciNTosh-releases/local/nt4disk-clean.img"
case = Path(sys.argv[1]).resolve()
disk = case / "test.raw"
disk.unlink(missing_ok=True)
subprocess.run(["cp", "--sparse=always", str(SOURCE), str(disk)], check=True)
disk.chmod(0o600)

# key sent inside arcpart (None = Esc), screenshot name
RUNS = [
	("1", "h1-valid"),
	(None, "h2-cancel-after-ready"),
	("2", "h3-bad-count"),
	("3", "h4-mismatched-preview"),
	("4", "h5-changed-disk"),
	("5", "h6-bad-name"),
	("6", "h7-55-volumes"),
]

vm = Vm(case, case / "boot.iso", disk, trace_events=["ide_sector_write", "blk_co_pwritev"], usb_only=True)
try:
	time.sleep(18)
	# cancel auto-boot, then Run firmware setup
	vm.key("down")
	vm.key("down")
	vm.key("ret")
	time.sleep(2)
	vm.screenshot("h0-setup-menu")
	for key, shot in RUNS:
		vm.key("down")  # Partition editor
		vm.key("ret")
		time.sleep(8)
		if key is None:
			vm.key("esc")
		else:
			vm.key(key)
		time.sleep(3)
		vm.screenshot(shot)
		vm.key("spc")
		time.sleep(2)
	during = vm.trace_size()
finally:
	vm.quit()

same = subprocess.run(["cmp", "-s", str(SOURCE), str(disk)]).returncode == 0
print(f"write trace bytes for the whole run: {during}")
print(f"disk identical to source: {same}")
