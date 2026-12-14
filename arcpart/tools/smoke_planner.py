# /// script
# dependencies = ["qemu.qmp", "pillow"]
# ///
"""Replay identical edits in Linux and the shipping ARC editor on a private disk.
Run with uv run tools/smoke_planner.py <case-dir> [--size 1024x768] after tools/stage.sh.
"""

import argparse
import subprocess
import time
from pathlib import Path

from PIL import Image, ImageChops
from vm import Vm

root = Path(__file__).resolve().parents[1]
source = Path.home() / "Documents/maciNTosh-releases/local/nt4disk-clean.img"
parser = argparse.ArgumentParser()
parser.add_argument("case", type=Path)
parser.add_argument("--size", choices=["800x600", "1024x768"], default="800x600")
modes = parser.add_mutually_exclusive_group()
modes.add_argument("--plain", action="store_true", help="toggle NT off and review a plain Apple partition map")
modes.add_argument("--presets", action="store_true", help="review Mac OS X, Linux and OpenBSD together")
args = parser.parse_args()
case = args.case.resolve()
disk = case / "planner.raw"
disk.unlink(missing_ok=True)
subprocess.run(["cp", "--sparse=always", source, disk], check=True)
disk.chmod(0o600)
subprocess.run(["cargo", "build", "-p", "host"], cwd=root, check=True)

steps = [
	("invalid", "l,s,2,0,1,6,m,enter"),
	("disabled", "esc,down,s"),
	("rounded", "up,s,1,.,1,g"),
	("converted", "tab"),
	("draft", "enter,down,space,s,5,1,2,m,enter"),
	("undo", "space,z"),
	("preview", "down,down,space,enter"),
	("restored", "l,space,esc"),
	("review", "r"),
]
if args.presets:
	# Tiny sizes exercise geometry on the disposable 2 GiB reference image.
	steps = [
		("osx", "l,s,1,2,8,m,enter,down,down,space,s,1,2,8,m,enter"),
		("draft", "down,down,space,s,2,5,6,m,enter"),
		("undo", "space,z"),
		("mixed", "down,space"),
		("preview", "enter"),
		("restored", "l,space,esc"),
		("review", "r"),
	]
if args.plain:
	steps = [
		("empty", "l,space,enter"),
		("classic", "down,space,s,1,2,8,m,enter"),
		("draft", "down,down,down,space,s,2,5,6,m,enter"),
		("undo", "space,z"),
		("mixed", "down,space"),
		("preview", "enter"),
		("restored", "l,space,esc"),
		("review", "r"),
	]
codes = {"enter": "ret", "space": "spc", ".": "dot"}
vm = Vm(case, case / "boot.iso", disk, trace_events=["ide_sector_write", "blk_co_pwritev"], usb_only=True, resolution=args.size)
try:
	time.sleep(18)
	vm.key("down")
	vm.key("down")
	vm.key("ret", settle=2)
	vm.key("down")
	vm.key("ret", settle=8)
	vm.screenshot("viewer")
	vm.key("m", settle=1)
	vm.screenshot("maps")
	vm.key("esc", settle=1)
	for name, edit in steps:
		for key in edit.split(","):
			vm.key(codes.get(key, key), settle=0.35)
		time.sleep(1)
		vm.screenshot(name)
	vm.key("ret", settle=3)
	vm.screenshot("validation")
	vm.key("spc", settle=2)
	vm.key("down")
	vm.key("ret", settle=8)
	for key in ["l", "left", "ret", "r", "esc", "esc", "esc"]:
		vm.key(key, settle=0.4)
	time.sleep(2)
	vm.screenshot("cancel")
finally:
	vm.quit()

assert vm.trace_log.stat().st_size == 0, "unexpected disk writes"
subprocess.run(["cmp", source, disk], check=True)
for before, after in [("draft", "undo"), ("preview", "restored")]:
	subprocess.run(["cmp", case / f"{before}.png", case / f"{after}.png"], check=True)

def compare_screen(name, keys):
	host = case / f"host-{name}.png"
	subprocess.run([
		root / "target/debug/host", "render", "--size", args.size,
		"--detail", "IDE multi(1)multi(0)disk(0)rdisk(0)",
		"-o", host, "-k", ",".join(keys), disk,
	], check=True)
	with Image.open(host) as expected, Image.open(case / f"{name}.png") as actual:
		diff = ImageChops.difference(expected.convert("RGB"), actual.convert("RGB"))
		# Standalone mode replaces only the submission hint on the review screen.
		if name == "review":
			diff = diff.crop((0, 0, expected.width, expected.height - 35))
		assert diff.getbbox() is None, (name, diff.getbbox())

compare_screen("viewer", [])
compare_screen("maps", ["m"])
keys = []
for name, edit in steps:
	keys.extend(edit.split(","))
	compare_screen(name, keys)
print("All planner screens match Linux. Zero writes, identical disk. Check validation.png and cancel.png.")
