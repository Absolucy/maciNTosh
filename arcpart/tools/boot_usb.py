"""Build a Mac99 USB image from stage.sh output with a reserved recovery partition."""
import argparse
import os
import shutil
import struct
import subprocess
import tempfile
from pathlib import Path

from recovery import BASE, MARKER, SECTORS


def build(stage, output, installer=None):
	# The original installer starts its FAT16 volume immediately after 4 MiB.
	# Preserve it and its MBR verbatim. Only the HFS volume is rebuilt.
	end = BASE + SECTORS
	header = bytearray(512)
	entries = [
		(1, 63, b"Apple", b"Apple_partition_map"),
		(64, BASE - 64, b"NT_arcfw", b"Apple_HFS"),
		(BASE, SECTORS, b"arcpart", b"ArcPart_Recovery"),
	]
	if installer:
		with installer.open("rb") as src:
			header[:] = src.read(512)
		start, size = struct.unpack_from("<II", header, 454)
		if (header[510:] != b"\x55\xaa" or header[450] != 6 or start != end or not size
			or any(header[462:510]) or installer.stat().st_size != (start + size) * 512):
			raise ValueError("expected the Mac99 single FAT16 installer at sector 8192")
		entries.append((start, size, b"NT4_Install", b"DOS_FAT_16"))
		end += size
	struct.pack_into(">2sHI", header, 0, b"ER", 512, end)
	with output.open("xb") as f:
		f.write(header)
		for start, size, name, kind in entries:
			entry = bytearray(512)
			struct.pack_into(">2s2xIII32s32sIII", entry, 0, b"PM", len(entries), start, size, name, kind,
				0, size, 3 if start == 1 else 0x33)
			f.write(entry)
		f.seek(BASE * 512)
		f.write(MARKER)
		f.truncate((BASE + SECTORS) * 512)
		if installer:
			with installer.open("rb") as src:
				src.seek((BASE + SECTORS) * 512)
				f.seek(src.tell())
				shutil.copyfileobj(src, f)

	with tempfile.TemporaryDirectory() as home:
		def run(*args):
			subprocess.run(args, env={**os.environ, "HOME": home}, check=True)

		run("hformat", "-l", "NT_arcfw", output, "1")
		run("hmount", output, "1")
		try:
			run("hmkdir", ":Drivers", ":System")
			for src in sorted((stage / "iso").rglob("*")):
				if not src.is_file():
					continue
				dst = ":" + ":".join(src.relative_to(stage / "iso").parts)
				run("hcopy", "-r", src, dst)
				image = src.suffix == ".img"
				run("hattrib", "-t", "DDim" if image else "tbxi" if src.name == "BootX" else "????",
					"-c", "ddsk" if image else "UNIX", dst)
			run("hattrib", "-b", ":System")
		finally:
			run("humount")


if __name__ == "__main__":
	parser = argparse.ArgumentParser(description=__doc__)
	parser.add_argument("stage", type=Path)
	parser.add_argument("output", type=Path)
	parser.add_argument("--installer", type=Path)
	args = parser.parse_args()
	build(args.stage, args.output, args.installer)
