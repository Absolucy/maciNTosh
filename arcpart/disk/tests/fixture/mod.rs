// SPDX-License-Identifier: GPL-2.0-only
//! Disk images built byte by byte from the constants in arcunin's
//! `ArcFsRepartitionDisk`, not from the parser under test.

use disk::{ReadError, Sector, SectorSource};
use std::collections::HashMap;

pub const MIB: u32 = 2048;

/// Sparse in-memory disk: unwritten sectors read as zeros.
pub struct Image {
	pub capacity: u64,
	pub sectors: HashMap<u64, Sector>,
	/// Reads of this sector fail, to prove errors are never "empty".
	pub fail_at: Option<u64>,
}

impl Image {
	pub fn blank(capacity: u64) -> Self {
		Self {
			capacity,
			sectors: HashMap::new(),
			fail_at: None,
		}
	}

	pub fn sector(&mut self, lba: u64) -> &mut Sector {
		self.sectors.entry(lba).or_insert([0; 512])
	}
}

impl SectorSource for Image {
	fn sector_count(&self) -> u64 {
		self.capacity
	}

	fn read(&mut self, lba: u64, buf: &mut Sector) -> Result<(), ReadError> {
		if self.fail_at == Some(lba) || lba >= self.capacity {
			return Err(ReadError { lba, code: 5 });
		}
		*buf = self.sectors.get(&lba).copied().unwrap_or([0; 512]);
		Ok(())
	}
}

fn put_be32(s: &mut Sector, at: usize, v: u32) {
	s[at..at + 4].copy_from_slice(&v.to_be_bytes());
}

fn put_le32(s: &mut Sector, at: usize, v: u32) {
	s[at..at + 4].copy_from_slice(&v.to_le_bytes());
}

fn put_str(s: &mut Sector, at: usize, text: &str) {
	s[at..at + text.len()].copy_from_slice(text.as_bytes());
}

pub fn apm_entry(
	img: &mut Image,
	index: u64,
	count: u32,
	start: u32,
	len: u32,
	name: &str,
	kind: &str,
) {
	let s = img.sector(index + 1);
	s[0] = b'P';
	s[1] = b'M';
	put_be32(s, 4, count);
	put_be32(s, 8, start);
	put_be32(s, 12, len);
	put_str(s, 16, name);
	put_str(s, 48, kind);
	put_be32(s, 84, len);
	put_be32(s, 88, 0x7F);
}

pub fn mbr_slot(s: &mut Sector, slot: usize, active: u8, kind: u8, start: u32, count: u32) {
	let at = 0x1BE + slot * 16;
	s[at] = active;
	s[at + 4] = kind;
	put_le32(s, at + 8, start);
	put_le32(s, at + 12, count);
}

/// What ARC's repartitioner writes for `nt_mib` of NT and the given Mac
/// volumes, including its quirks: the last Mac volume loses four sectors on
/// an exact fit, and Apple_Free is written past the declared count when
/// there are no Mac volumes.
pub fn arc_hybrid(capacity: u64, nt_mib: u32, mac_mib: &[u32]) -> Image {
	let mut img = Image::blank(capacity);
	let disk_mib = (capacity / u64::from(MIB)) as u32;
	let system = 2048 + nt_mib * MIB;
	let mut count = 8 + mac_mib.len() as u32;
	if !mac_mib.is_empty() {
		count += 1;
	}

	let entries: [(u32, u32, &str, &str); 8] = [
		(1, 63, "Apple", "Apple_partition_map"),
		(64, 1, "Extra", "CD_partition_scheme"),
		(65, 128, "Macintosh", "Apple_Driver_ATA"),
		(193, 128, "Macintosh", "Apple_Driver_ATA"),
		(321, 512, "Patch Partition", "Apple_Patches"),
		(833, 512, "Windows NT", "Apple_HFS"),
		(1345, system - 1345, "Extra", "CD_partition_scheme"),
		(system, 32 * MIB, "ARC System Partition", "DOS_FAT_16"),
	];
	for (i, (start, len, name, kind)) in entries.into_iter().enumerate() {
		apm_entry(&mut img, i as u64, count, start, len, name, kind);
	}
	let mut next = system + 32 * MIB;
	for (i, &mib) in mac_mib.iter().enumerate() {
		let mut len = mib * MIB;
		if i == mac_mib.len() - 1 && disk_mib * MIB == next + len {
			len -= 4;
		}
		apm_entry(
			&mut img,
			8 + i as u64,
			count,
			next,
			len,
			&format!("Mac Partition {i:02}"),
			"Apple_HFS",
		);
		next += len;
	}
	let free = disk_mib * MIB - next;
	if free > 0 {
		apm_entry(
			&mut img,
			8 + mac_mib.len() as u64,
			count,
			next,
			free,
			"Extra",
			"Apple_Free",
		);
	}

	let s0 = img.sector(0);
	s0[0] = 0x45;
	s0[1] = 0x52;
	s0[2] = 0x02;
	s0[3] = 0x00;
	put_be32(s0, 4, capacity as u32);
	put_le32(s0, 0x1B8, 0x1234_5678);
	let chs_end = capacity.min(8192 * u64::from(MIB)) as u32;
	mbr_slot(s0, 0, 0, 0x41, 64, 1984);
	mbr_slot(
		s0,
		1,
		0,
		if nt_mib > 2048 { 0x07 } else { 0x06 },
		2048,
		nt_mib * MIB,
	);
	mbr_slot(s0, 2, 0, 0x06, system, 32 * MIB);
	mbr_slot(
		s0,
		3,
		0x7F,
		0xEE,
		system + 32 * MIB,
		chs_end - (system + 32 * MIB),
	);
	s0[0x1FE] = 0x55;
	s0[0x1FF] = 0xAA;
	let mut backup = *s0;
	backup[..0x1B8].fill(0);
	*img.sector(64) = backup;
	img
}
