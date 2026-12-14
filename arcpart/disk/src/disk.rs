// SPDX-License-Identifier: GPL-2.0-only

use crate::{
	MAX_APM_ENTRIES, ReadError, Region, Sector, SectorSource,
	apm::{Ddt, Entry},
	fingerprint,
	hybrid::{self, BACKUP_MBR, Layout},
	mbr::{self, Mbr},
	region::{self, Regions},
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Format {
	/// Sector 0 is all zeros and sector 1 holds no map.
	Empty,
	Mbr,
	Apm,
	ArcHybrid,
	/// An ARC hybrid whose sector 0 boot signature was cleared for Mac OS
	/// ("Reboot to OSX install or OS8/OS9"). ARC restores it from the backup.
	HiddenMbr,
	/// Entry 1 is a map, but a later entry is missing or disagrees on the
	/// count. `entry` is zero-based.
	DamagedApm {
		entry: u8,
	},
	Unsupported(Unsupported),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Unsupported {
	/// Not 512-byte sectors, or too small to hold a map.
	Geometry,
	/// The map declares more entries than arcpart reads.
	OversizedMap { declared: u32 },
	/// Both maps are valid but they are not an ARC hybrid.
	ForeignHybrid,
	/// Sector 0 holds data nothing here recognizes.
	Unknown,
}

/// Everything read from one disk: raw sectors plus parsed copies. About
/// 43 KiB and allocation-free, so firmware code keeps one in static storage.
pub struct Disk {
	capacity: u64,
	fingerprint: u32,
	sector0: Sector,
	backup: Sector,
	has_backup: bool,
	raw_entries: [Sector; MAX_APM_ENTRIES],
	entries: [Entry; MAX_APM_ENTRIES],
	entry_count: usize,
	legacy_free: Option<Entry>,
	format: Format,
	layout: Option<Layout>,
	regions: Regions,
}

impl Disk {
	#[must_use]
	pub const fn new() -> Self {
		Self {
			capacity: 0,
			fingerprint: 0,
			sector0: [0; 512],
			backup: [0; 512],
			has_backup: false,
			raw_entries: [[0; 512]; MAX_APM_ENTRIES],
			entries: [Entry::ZERO; MAX_APM_ENTRIES],
			entry_count: 0,
			legacy_free: None,
			format: Format::Empty,
			layout: None,
			regions: Regions::new(),
		}
	}

	/// Reads and classifies a disk, replacing whatever was here. A failed read
	/// leaves the disk unclassified: callers must show the error, never treat
	/// the disk as empty.
	pub fn read(&mut self, src: &mut impl SectorSource) -> Result<(), ReadError> {
		self.capacity = src.sector_count();
		self.has_backup = false;
		self.entry_count = 0;
		self.legacy_free = None;
		self.layout = None;
		self.regions = Regions::new();
		self.format = Format::Unsupported(Unsupported::Unknown);

		if self.capacity < 2 {
			self.format = Format::Unsupported(Unsupported::Geometry);
			return Ok(());
		}
		self.fingerprint = fingerprint::of(src)?;
		src.read(0, &mut self.sector0)?;
		src.read(1, &mut self.raw_entries[0])?;
		let first = Entry::parse(&self.raw_entries[0]);
		self.format = match first.is_valid() {
			true => self.read_apm(src, first)?,
			false => self.classify_without_apm(),
		};
		self.regions = region::build(self);
		Ok(())
	}

	fn classify_without_apm(&self) -> Format {
		if self.sector0.iter().all(|&b| b == 0) {
			return Format::Empty;
		}
		match Mbr::parse(&self.sector0).is_valid() {
			true => Format::Mbr,
			false => Format::Unsupported(Unsupported::Unknown),
		}
	}

	fn read_apm(&mut self, src: &mut impl SectorSource, first: Entry) -> Result<Format, ReadError> {
		let declared = first.map_entries;
		if declared == 0 {
			return Ok(Format::DamagedApm { entry: 0 });
		}
		if declared as usize > MAX_APM_ENTRIES || u64::from(declared) >= self.capacity {
			return Ok(Format::Unsupported(Unsupported::OversizedMap { declared }));
		}
		self.entries[0] = first;
		self.entry_count = 1;
		for i in 1..declared as usize {
			src.read(i as u64 + 1, &mut self.raw_entries[i])?;
			let entry = Entry::parse(&self.raw_entries[i]);
			if !entry.is_valid() || entry.map_entries != declared {
				return Ok(Format::DamagedApm { entry: i as u8 });
			}
			self.entries[i] = entry;
			self.entry_count = i + 1;
		}

		let ddt = Ddt::parse(&self.sector0);
		let mbr = Mbr::parse(&self.sector0);
		let created_with = u64::from(ddt.block_count);
		let Some(layout) = hybrid::recognize(self.entries(), &mbr, created_with) else {
			return Ok(match mbr.is_valid() {
				true => Format::Unsupported(Unsupported::ForeignHybrid),
				false => Format::Apm,
			});
		};
		if !ddt.is_valid() || ddt.block_size != 512 {
			return Ok(Format::Unsupported(Unsupported::Geometry));
		}

		// the backup only means anything once the layout says sector 64 is
		// ARC's
		src.read(BACKUP_MBR, &mut self.backup)?;
		self.has_backup = true;
		self.layout = Some(layout);

		if declared as usize == hybrid::FIXED_ENTRIES {
			let mut ninth = [0; 512];
			src.read(hybrid::FIXED_ENTRIES as u64 + 1, &mut ninth)?;
			let ninth = Entry::parse(&ninth);
			if hybrid::is_legacy_free(&ninth, &layout, created_with) {
				self.legacy_free = Some(ninth);
			}
		}

		let hidden = !mbr.is_valid() && Mbr::parse(&self.backup).is_valid();
		Ok(match hidden {
			true => Format::HiddenMbr,
			false => Format::ArcHybrid,
		})
	}

	#[must_use]
	pub fn format(&self) -> Format {
		self.format
	}

	/// Sectors the disk reports now, which can differ from the driver
	/// descriptor's count if the image was copied to another disk.
	#[must_use]
	pub fn capacity(&self) -> u64 {
		self.capacity
	}

	/// CRC-32 of sectors 0-64 as read (see `fingerprint`).
	#[must_use]
	pub fn fingerprint(&self) -> u32 {
		self.fingerprint
	}

	#[must_use]
	pub fn sector0(&self) -> &Sector {
		&self.sector0
	}

	#[must_use]
	pub fn mbr(&self) -> Mbr {
		Mbr::parse(&self.sector0)
	}

	#[must_use]
	pub fn ddt(&self) -> Ddt {
		Ddt::parse(&self.sector0)
	}

	/// ARC's backup copy of sector 0, read only for recognized hybrids.
	#[must_use]
	pub fn backup(&self) -> Option<&Sector> {
		self.has_backup.then_some(&self.backup)
	}

	/// Whether bytes 440-511 of sector 0 and the backup agree, for hybrids.
	#[must_use]
	pub fn backup_matches(&self) -> Option<bool> {
		self.backup()
			.map(|b| b[mbr::TAIL_OFFSET..] == self.sector0[mbr::TAIL_OFFSET..])
	}

	/// The map entries that were read and validated.
	#[must_use]
	pub fn entries(&self) -> &[Entry] {
		&self.entries[..self.entry_count]
	}

	#[must_use]
	pub fn raw_entry(&self, index: usize) -> Option<&Sector> {
		(index < self.entry_count).then(|| &self.raw_entries[index])
	}

	/// The old writer's unlisted Apple_Free entry in sector 9, if recognized.
	#[must_use]
	pub fn legacy_free(&self) -> Option<&Entry> {
		self.legacy_free.as_ref()
	}

	#[must_use]
	pub fn layout(&self) -> Option<Layout> {
		self.layout
	}

	#[must_use]
	pub fn regions(&self) -> &[Region] {
		self.regions.as_slice()
	}
}

impl Default for Disk {
	fn default() -> Self {
		Self::new()
	}
}
