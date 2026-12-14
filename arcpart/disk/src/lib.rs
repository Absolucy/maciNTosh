// SPDX-License-Identifier: GPL-2.0-only
//! Read-only view of a disk's partition maps: the little-endian MBR, the
//! big-endian Apple driver descriptor that shares sector 0 with it, and the
//! Apple partition map from sector 1. No heap, so the firmware build can keep
//! one `Disk` in static storage and reuse it for every disk it opens.

#![no_std]

pub mod apm;
mod disk;
pub mod fingerprint;
pub mod hybrid;
pub mod mbr;
pub mod plan;
mod region;
pub mod request;

pub use disk::{Disk, Format, Unsupported};
pub use region::{Region, Role};

pub const SECTOR_SIZE: usize = 512;
pub type Sector = [u8; SECTOR_SIZE];

/// Highest map size arcpart handles. ARC hybrids reserve sectors 1-63 for the
/// map; anything larger is reported as unsupported instead of half-read.
pub const MAX_APM_ENTRIES: usize = 63;

/// Somewhere to read whole sectors from: firmware disk handles, or image files
/// on the host.
pub trait SectorSource {
	/// Capacity in 512-byte sectors.
	fn sector_count(&self) -> u64;
	fn read(&mut self, lba: u64, buf: &mut Sector) -> Result<(), ReadError>;
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ReadError {
	pub lba: u64,
	/// Firmware status or errno, 0 when the read came back short.
	pub code: u32,
}

pub(crate) fn be16(b: &[u8], at: usize) -> u16 {
	u16::from_be_bytes([b[at], b[at + 1]])
}

pub(crate) fn be32(b: &[u8], at: usize) -> u32 {
	u32::from_be_bytes([b[at], b[at + 1], b[at + 2], b[at + 3]])
}

pub(crate) fn le16(b: &[u8], at: usize) -> u16 {
	u16::from_le_bytes([b[at], b[at + 1]])
}

pub(crate) fn le32(b: &[u8], at: usize) -> u32 {
	u32::from_le_bytes([b[at], b[at + 1], b[at + 2], b[at + 3]])
}

/// Bytes of a fixed-width, NUL-padded name field up to the first NUL.
#[must_use]
pub fn trim_name(field: &[u8]) -> &[u8] {
	let end = field.iter().position(|&b| b == 0).unwrap_or(field.len());
	&field[..end]
}
