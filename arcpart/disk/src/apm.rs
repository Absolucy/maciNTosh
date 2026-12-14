// SPDX-License-Identifier: GPL-2.0-only
//! The big-endian Apple side: the driver descriptor in sector 0 and one
//! partition map entry per sector from sector 1.

use crate::{Sector, be16, be32, trim_name};

pub const DDT_SIGNATURE: u16 = 0x4552; // "ER"
pub const ENTRY_SIGNATURE: u16 = 0x504D; // "PM"
/// Driver slots that fit in front of the MBR's disk signature.
pub const DDT_MAX_DRIVERS: usize = 0x34;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct DdtDriver {
	pub start: u32,
	pub count: u16,
	pub os_type: u16,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Ddt {
	pub signature: u16,
	pub block_size: u16,
	pub block_count: u32,
	pub device_type: u16,
	pub device_id: u16,
	pub data: u32,
	pub driver_count: u16,
}

impl Ddt {
	#[must_use]
	pub fn parse(sector: &Sector) -> Self {
		Self {
			signature: be16(sector, 0),
			block_size: be16(sector, 2),
			block_count: be32(sector, 4),
			device_type: be16(sector, 8),
			device_id: be16(sector, 10),
			data: be32(sector, 12),
			driver_count: be16(sector, 16),
		}
	}

	#[must_use]
	pub fn is_valid(&self) -> bool {
		self.signature == DDT_SIGNATURE
	}

	/// Driver `i` straight from the sector, `None` past the slots that fit.
	#[must_use]
	pub fn driver(sector: &Sector, i: usize) -> Option<DdtDriver> {
		if i >= DDT_MAX_DRIVERS {
			return None;
		}
		let at = 18 + i * 8;
		Some(DdtDriver {
			start: be32(sector, at),
			count: be16(sector, at + 4),
			os_type: be16(sector, at + 6),
		})
	}
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Entry {
	pub signature: u16,
	pub reserved: u16,
	pub map_entries: u32,
	pub start: u32,
	pub count: u32,
	pub name: [u8; 32],
	pub kind: [u8; 32],
	pub data_start: u32,
	pub data_count: u32,
	pub status: u32,
	pub boot_start: u32,
	pub boot_size: u32,
	pub boot_load: u32,
	pub boot_entry: u32,
	pub boot_checksum: u32,
	pub processor: [u8; 16],
}

impl Entry {
	pub const ZERO: Self = Self {
		signature: 0,
		reserved: 0,
		map_entries: 0,
		start: 0,
		count: 0,
		name: [0; 32],
		kind: [0; 32],
		data_start: 0,
		data_count: 0,
		status: 0,
		boot_start: 0,
		boot_size: 0,
		boot_load: 0,
		boot_entry: 0,
		boot_checksum: 0,
		processor: [0; 16],
	};

	#[must_use]
	pub fn parse(sector: &Sector) -> Self {
		let mut name = [0; 32];
		let mut kind = [0; 32];
		let mut processor = [0; 16];
		name.copy_from_slice(&sector[16..48]);
		kind.copy_from_slice(&sector[48..80]);
		processor.copy_from_slice(&sector[120..136]);
		Self {
			signature: be16(sector, 0),
			reserved: be16(sector, 2),
			map_entries: be32(sector, 4),
			start: be32(sector, 8),
			count: be32(sector, 12),
			name,
			kind,
			data_start: be32(sector, 80),
			data_count: be32(sector, 84),
			status: be32(sector, 88),
			boot_start: be32(sector, 92),
			boot_size: be32(sector, 96),
			boot_load: be32(sector, 100),
			boot_entry: be32(sector, 108),
			boot_checksum: be32(sector, 116),
			processor,
		}
	}

	#[must_use]
	pub fn is_valid(&self) -> bool {
		self.signature == ENTRY_SIGNATURE
	}

	#[must_use]
	pub fn end(&self) -> u64 {
		u64::from(self.start) + u64::from(self.count)
	}

	#[must_use]
	pub fn type_is(&self, kind: &[u8]) -> bool {
		trim_name(&self.kind) == kind
	}

	#[must_use]
	pub fn name_is(&self, name: &[u8]) -> bool {
		trim_name(&self.name) == name
	}
}
