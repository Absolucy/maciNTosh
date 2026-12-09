#!/usr/bin/env python3
# Reads what the probe build of stage2.elf left on the USB stick:
#  - the text log at LBA 820000 (read-checksum lines are verified, not printed),
#  - the boot ROM and card ROM dumps at LBA 830000+.
# usage: read_probe.py /dev/sdX [OUTDIR]
import sys
import zlib
from pathlib import Path

SECTOR = 512
LOG_LBA = 820000
LOG_SECTORS = 512
ROMDUMP_LBA = 830000
CARDHDR_LBA = 832056


def read_sectors(dev, lba, count):
	dev.seek(lba * SECTOR)
	return dev.read(count * SECTOR)


# The firmware runs the CPU in PowerPC pseudo little-endian mode, so a byte-exact
# copy in physical memory reaches the stick with each 8-byte group reversed.
def unswap8(data):
	return b"".join(data[i:i + 8][::-1] for i in range(0, len(data), 8))


def check_runs(dev, lines):
	runs = [line.split() for line in lines if line.startswith("R ")]
	bad = []
	sectors = 0
	for _, lba, count, crc in runs:
		lba, count, crc = int(lba), int(count), int(crc, 16)
		sectors += count
		if zlib.crc32(read_sectors(dev, lba, count)) != crc:
			bad.append((lba, count))
	print(f"read checksums: {len(runs)} runs, {sectors} sectors, {len(bad)} mismatched")
	for lba, count in bad[:50]:
		print(f"  MISMATCH lba {lba} count {count}")


def read_header(dev, lba, magic):
	header = read_sectors(dev, lba, 1).split(b"\x00", 1)[0].decode("ascii", "replace")
	if not header.startswith(magic):
		return None, {}
	print(header.rstrip())
	fields = {}
	for line in header.splitlines():
		parts = line.split()
		if parts and parts[0] in ("boot", "card"):
			fields.setdefault(parts[0], {}).update(p.split("=", 1) for p in parts[1:] if "=" in p)
	return header, fields


def dump_roms(dev, outdir):
	outdir.mkdir(parents=True, exist_ok=True)
	header, fields = read_header(dev, ROMDUMP_LBA, "ROMDUMP1")
	boot = fields.get("boot")
	if boot:
		data = unswap8(read_sectors(dev, int(boot["lba"]), int(boot["len"], 16) // SECTOR))
		(outdir / "sawtooth_bootrom.bin").write_bytes(data)
		print(f"wrote {outdir / 'sawtooth_bootrom.bin'} ({len(data)} bytes)")
	# Older probe builds kept the card ROM in the boot ROM header, newer ones in their own.
	card_header, card_fields = read_header(dev, CARDHDR_LBA, "CARDROM2")
	if card_header is not None:
		header, fields = card_header, card_fields
	card = fields.get("card")
	if header and card and int(card.get("size", "0"), 16) and "card dump ok" in header:
		data = unswap8(read_sectors(dev, int(card["lba"]), int(card["size"], 16) // SECTOR))
		(outdir / "card_rom.bin").write_bytes(data)
		print(f"wrote {outdir / 'card_rom.bin'} ({len(data)} bytes, starts {data[:2].hex()})")


def main():
	if len(sys.argv) < 2:
		sys.exit("usage: read_probe.py /dev/sdX [OUTDIR]")
	outdir = Path(sys.argv[2] if len(sys.argv) > 2 else ".")
	with open(sys.argv[1], "rb") as dev:
		log = read_sectors(dev, LOG_LBA, LOG_SECTORS).split(b"\x00", 1)[0].decode("ascii", "replace")
		lines = log.splitlines()
		for line in lines:
			if not line.startswith("R "):
				print(line)
		check_runs(dev, lines)
		dump_roms(dev, outdir)


main()
