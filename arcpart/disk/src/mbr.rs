// SPDX-License-Identifier: GPL-2.0-only
//! The little-endian half of sector 0 (and of ARC's backup copy at sector 64).

use crate::{Sector, le16, le32};

pub const BOOT_SIGNATURE: u16 = 0xAA55;
pub const TABLE_OFFSET: usize = 0x1BE;
/// Disk signature, reserved word, the four slots and the boot signature:
/// everything ARC compares between sector 0 and its backup.
pub const TAIL_OFFSET: usize = 0x1B8;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Slot {
	pub active: u8,
	pub start_chs: [u8; 3],
	pub kind: u8,
	pub end_chs: [u8; 3],
	pub start: u32,
	pub count: u32,
}

impl Slot {
	#[must_use]
	pub fn is_empty(&self) -> bool {
		self.kind == 0
	}

	#[must_use]
	pub fn end(&self) -> u64 {
		u64::from(self.start) + u64::from(self.count)
	}
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Mbr {
	pub disk_signature: u32,
	pub slots: [Slot; 4],
	pub boot_signature: u16,
}

impl Mbr {
	#[must_use]
	pub fn parse(sector: &Sector) -> Self {
		let slot = |i: usize| {
			let b = &sector[TABLE_OFFSET + i * 16..TABLE_OFFSET + i * 16 + 16];
			Slot {
				active: b[0],
				start_chs: [b[1], b[2], b[3]],
				kind: b[4],
				end_chs: [b[5], b[6], b[7]],
				start: le32(b, 8),
				count: le32(b, 12),
			}
		};
		Self {
			disk_signature: le32(sector, 0x1B8),
			slots: [slot(0), slot(1), slot(2), slot(3)],
			boot_signature: le16(sector, 0x1FE),
		}
	}

	#[must_use]
	pub fn is_valid(&self) -> bool {
		self.boot_signature == BOOT_SIGNATURE
	}
}

/// Plain-language guess from the type byte. Only a guess: the type byte says
/// what a partition was created as, not what is on it now.
#[must_use]
pub fn type_name(kind: u8) -> &'static str {
	match kind {
		0x00 => "empty",
		0x01 => "FAT12",
		0x04 | 0x06 | 0x0E => "FAT16",
		// also HPFS in theory, but nothing here would carry HPFS
		0x07 => "NTFS",
		0x0B | 0x0C => "FAT32",
		0x05 | 0x0F => "extended",
		0x41 => "PReP boot",
		0x82 => "Linux swap",
		0x83 => "Linux",
		0xEE => "protective",
		_ => "unknown",
	}
}
