"""Inspect the most recent metadata backup on a Mac99 boot image."""
import argparse
import struct
import zlib
from pathlib import Path

BASE = 6144
SECTORS = 2048
STRIDE = 149
MARKER = b"arcpart boot recovery v2".ljust(512, b"\0")


def inspect(path):
	with path.open("rb") as f:
		f.seek(BASE * 512)
		if f.read(512) != MARKER:
			raise ValueError("missing recovery marker")
		for i in range(SECTORS // STRIDE):
			f.seek((BASE + i * STRIDE + 1) * 512)
			if f.read(512) == bytes(512):
				break
		else:
			i = SECTORS // STRIDE
		if not i:
			print("No backups")
			return
		print(f"Backup {i}")
		f.seek((BASE + (i - 1) * STRIDE + 1) * 512)
		header = f.read(512)
		if len(header) != 512 or zlib.crc32(header[:508]) != int.from_bytes(header[508:], "little"):
			raise ValueError("invalid recovery header")
		state, sectors, review, crc, count, log_crc = struct.unpack_from("<6I", header)
		if sectors < 98:
			raise ValueError("invalid geometry")
		backup = f.read(98 * 512)
		if len(backup) != 98 * 512 or zlib.crc32(backup) != crc:
			raise ValueError("metadata backup damaged")
		model, serial, device = (field.partition(b"\0")[0] for field in struct.unpack_from("<41s21s64s", header, 24))
		print(f"{model!r} serial {serial!r} on {device!r}, {sectors} sectors, plan {review:08x}")
		print(f"Metadata verified for LBAs 0..64 and {sectors - 33}..{sectors - 1}")
		log = f.read(2048 * 12)
		progress = f.read(512)
		if state != 1 or count or log_crc:
			raise ValueError("invalid backup state")
		if progress == bytes(512):
			print("Saved")
			return
		if (len(progress) != 512 or progress[4:16] != header[4:16] or progress[24:508] != header[24:508]
			or zlib.crc32(progress[:508]) != int.from_bytes(progress[508:], "little")):
			raise ValueError("invalid progress record")
		state, _, _, _, count, log_crc = struct.unpack_from("<6I", progress)
		if state == 2:
			print("Interrupted or incomplete")
			return
		if state != 3:
			raise ValueError("unknown progress")
		if not 0 < count <= 2048 or len(log) != 2048 * 12 or zlib.crc32(log) != log_crc:
			raise ValueError("invalid readback manifest")
		print("Completed")
		return list(struct.iter_unpack("<III", log[:count * 12]))


if __name__ == "__main__":
	parser = argparse.ArgumentParser(description=__doc__)
	parser.add_argument("image", type=Path)
	inspect(parser.parse_args().image)
