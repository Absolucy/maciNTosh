#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-2.0-only
"""Make a separate BYOND 334 DLL for offline worlds with busy background loops."""

import argparse
import hashlib
from pathlib import Path


ORIGINAL_SHA256 = "0c3723a67954fb7e8bc01fa989ffc9541a3c8f034e3d7f00687806eba67ba1ff"
PATCHED_SHA256 = "5a4c590ec961d21a8c752068c28af1db28548fcb21a0835051d154d88c332af9"


def patch_bytes(data: bytes) -> bytes:
	# TimeLib::Backlogged skips the currently running timer (RVA 0xde342).
	# When it's the only eligible timer, a busy world never yields to the UI.
	# As in the host334v3 workaround bundled with space2003-bitperfect, let
	# it reach the normal flag check and half-second deadline comparison.
	offset = 0xdd742
	if hashlib.sha256(data).hexdigest() != ORIGINAL_SHA256:
		raise ValueError("expected the original byond.dll from BYOND 334")
	if data[offset:offset + 2] != b"\x74\x05":
		raise ValueError("unexpected timer branch")
	patched = data[:offset] + b"\x90\x90" + data[offset + 2:]
	if hashlib.sha256(patched).hexdigest() != PATCHED_SHA256:
		raise ValueError("BYOND timer patch verification failed")
	return patched


def main() -> None:
	parser = argparse.ArgumentParser(description=__doc__)
	parser.add_argument("source", type=Path, help="original byond.dll")
	parser.add_argument("output", type=Path, help="new file for the patched DLL")
	args = parser.parse_args()
	try:
		patched = patch_bytes(args.source.read_bytes())
		with args.output.open("xb") as out:
			out.write(patched)
	except (ValueError, OSError) as err:
		parser.error(str(err))
	print(f"Wrote {args.output}. Rebuild its .aot.dll before installing the pair.")


if __name__ == "__main__":
	main()
