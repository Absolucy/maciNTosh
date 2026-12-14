// SPDX-License-Identifier: GPL-2.0-only
//! What ARC compares before trusting a request: CRC-32 over the raw bytes of
//! sectors 0 through 64, which covers sector 0, the 63-sector map area and
//! ARC's backup MBR. Same CRC as `Crc32` in arcunin/source/arcfs.c.

use crate::{ReadError, SectorSource};

pub const SECTORS: u64 = 65;

#[must_use]
pub fn crc32_update(mut crc: u32, bytes: &[u8]) -> u32 {
	for &b in bytes {
		crc ^= u32::from(b);
		for _ in 0..8 {
			let mask = (crc & 1).wrapping_neg();
			crc = (crc >> 1) ^ (0xEDB8_8320 & mask);
		}
	}
	crc
}

/// CRC-32 of sectors 0..=64, or of every sector on disks smaller than that.
pub fn of(src: &mut impl SectorSource) -> Result<u32, ReadError> {
	let mut crc = !0;
	let mut buf = [0; 512];
	for lba in 0..SECTORS.min(src.sector_count()) {
		src.read(lba, &mut buf)?;
		crc = crc32_update(crc, &buf);
	}
	Ok(!crc)
}

#[cfg(test)]
mod tests {
	use super::crc32_update;

	#[test]
	fn standard_check_value() {
		assert_eq!(!crc32_update(!0, b"123456789"), 0xCBF4_3926);
	}
}
