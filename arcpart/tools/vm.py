"""Drives the Mac99 test VM over QMP.

Same command line as the local nt-mac99 wrapper, but every run gets its own
boot iso, disk image and QMP socket inside a case directory, so the
known-good images in ~/Documents are never opened.
"""

import os
import subprocess
import time
from pathlib import Path

from qemu.qmp.legacy import QEMUMonitorProtocol

NT_ISO = Path.home() / "Documents/Microsoft-Windows-NT-4.0-Workstation-PowerPC.iso"

# qcodes for characters that are not plain lowercase letters or digits
QCODES = {
	" ": ["spc"],
	"\\": ["backslash"],
	".": ["dot"],
	"-": ["minus"],
	"_": ["shift", "minus"],
	":": ["shift", "semicolon"],
	"(": ["shift", "9"],
	")": ["shift", "0"],
	"/": ["slash"],
	"=": ["equal"],
	",": ["comma"],
	"\n": ["ret"],
}


def qcodes(ch: str) -> list[str]:
	if ch in QCODES:
		return QCODES[ch]
	if ch.isupper():
		return ["shift", ch.lower()]
	return [ch]


class Vm:
	def __init__(
		self,
		case_dir: Path,
		boot_iso: Path,
		disk: Path,
		trace_events: list[str] | None = None,
		usb_only: bool = False,
		second_ide: Path | None = None,
		usb_disks: list[Path] = [],
		memory_mib: int = 512,
		resolution: str | None = None,
	):
		self.case_dir = case_dir
		qmp_path = case_dir / "qmp.sock"
		qmp_path.unlink(missing_ok=True)
		args = [
			"qemu-system-ppc-nt",
			"-M", f"mac99,via={'pmu' if usb_only else 'pmu-adb'}", "-m", str(memory_mib),
			"-display", "none",
			"-qmp", f"unix:{qmp_path},server=on,wait=off",
			"-serial", f"file:{case_dir / 'serial.log'}",
			"-drive", f"file={disk},format=raw,if=ide,index=0",
			"-drive", f"file={boot_iso},format=raw,media=cdrom,if=ide,index=2,readonly=on",
			"-drive", f"file={NT_ISO},format=raw,media=cdrom,if=ide,index=3,readonly=on",
			"-boot", "d",
		]
		if resolution:
			args += ["-g", resolution]
		if second_ide:
			args += ["-drive", f"file={second_ide},format=raw,if=ide,index=1"]
		for i, path in enumerate(usb_disks):
			args += ["-drive", f"if=none,id=usb{i},file={path},format=raw", "-device", f"usb-storage,drive=usb{i}"]
		self.trace_log = None
		if trace_events:
			events = case_dir / "events"
			events.write_text("".join(f"{e}\n" for e in trace_events))
			self.trace_log = case_dir / "writes.log"
			args += ["-trace", f"events={events},file={self.trace_log}"]
		self.proc = subprocess.Popen(args, stdout=open(case_dir / "qemu.log", "w"), stderr=subprocess.STDOUT)
		for _ in range(100):
			if qmp_path.exists():
				break
			time.sleep(0.1)
		self.qmp = QEMUMonitorProtocol(str(qmp_path))
		self.qmp.connect()

	def key(self, *codes: str, settle: float = 0.15):
		self.qmp.cmd("send-key", keys=[{"type": "qcode", "data": c} for c in codes])
		time.sleep(settle)

	def type(self, text: str):
		for ch in text:
			self.key(*qcodes(ch))

	def screenshot(self, name: str) -> Path:
		path = self.case_dir / f"{name}.png"
		self.qmp.cmd("screendump", filename=str(path), format="png")
		return path

	def trace_size(self) -> int:
		"""Write-trace length with the guest paused, so no request is half-logged."""
		self.stop()
		size = self.trace_log.stat().st_size if self.trace_log.exists() else 0
		self.cont()
		return size

	def stop(self):
		self.qmp.cmd("stop")

	def cont(self):
		self.qmp.cmd("cont")

	def quit(self):
		# qemu may hang up before answering quit, which qemu.qmp reports as EOF
		try:
			self.qmp.cmd("quit")
		except EOFError:
			pass
		try:
			self.qmp.close()
		except EOFError:
			pass
		self.proc.wait(timeout=30)


def make_disk(path: Path, size: str):
	path.unlink(missing_ok=True)
	subprocess.run(["qemu-img", "create", "-q", "-f", "raw", str(path), size], check=True)
	os.chmod(path, 0o600)
