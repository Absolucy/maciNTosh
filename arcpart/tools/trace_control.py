# /// script
# dependencies = ["qemu.qmp"]
# ///
"""Positive control for the write trace: damages the sector 64 MBR backup on
a private disk copy so ARC's boot-time ArcFsRestoreMbr has to rewrite it.
If this trace stays empty, an empty trace elsewhere proves nothing.

usage: uv run tools/trace_control.py <case-dir>   (after tools/stage.sh <case-dir>)
"""

import subprocess
import sys
import time
from pathlib import Path

sys.path.insert(0, str(Path(__file__).parent))
from vm import Vm

SOURCE = Path.home() / "Documents/maciNTosh-releases/local/nt4disk-clean.img"
case = Path(sys.argv[1]).resolve()
disk = case / "control.raw"
disk.unlink(missing_ok=True)
subprocess.run(["cp", "--sparse=always", str(SOURCE), str(disk)], check=True)
disk.chmod(0o600)
with open(disk, "r+b") as f:
	# flip one byte of the disk signature in the backup at sector 64
	f.seek(64 * 512 + 0x1B8)
	b = f.read(1)
	f.seek(64 * 512 + 0x1B8)
	f.write(bytes([b[0] ^ 0xFF]))

vm = Vm(case, case / "boot.iso", disk, trace_events=["ide_sector_write", "blk_co_pwritev"], usb_only=True)
try:
	time.sleep(18)
	vm.key("down")
	time.sleep(2)
	# ARC repaired sector 64 during disk init, so the log should already
	# hold it while qemu is still running
	running = vm.trace_size()
finally:
	vm.quit()
log = vm.trace_log.read_text(errors="replace") if vm.trace_log.exists() else ""
print(f"trace bytes seen while running: {running}, after quit: {len(log.encode())}")
print(f"{len(log.splitlines())} trace lines")
print("\n".join(log.splitlines()[:4]))
