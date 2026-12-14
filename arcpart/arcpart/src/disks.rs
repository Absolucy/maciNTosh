// SPDX-License-Identifier: GPL-2.0-only
//! Finds disks the way arcunin/source/arcdisk.c registers them: IDE under
//! multi(1)multi(0), then USB under multi(0)scsi(0), each as
//! `disk(key)rdisk(0)`. That order is ARC's own hdNN numbering.

use crate::firmware::{self, ReadOnly};
use core::fmt::Write;
use disk::{ReadError, Sector, SectorSource};
use ui::text::Text;

pub const MAX_DISKS: usize = 16;
const DISK_CONTROLLER: u32 = 13;
const DISK_PERIPHERAL: u32 = 25;

const CONTROLLERS: [(&[u8], &str); 2] = [
	(b"multi(1)multi(0)\0", "IDE"),
	(b"multi(0)scsi(0)\0", "USB"),
];

#[derive(Clone, Copy)]
pub struct Entry {
	/// NUL-terminated ARC path.
	pub path: Text<48>,
	pub name: Text<8>,
	pub bus: &'static str,
}

pub struct List {
	pub entries: [Option<Entry>; MAX_DISKS],
	pub len: usize,
}

pub fn scan() -> List {
	let mut list = List {
		entries: [None; MAX_DISKS],
		len: 0,
	};
	for (controller, bus) in CONTROLLERS {
		let Some(base) = firmware::component(controller) else {
			continue;
		};
		// ARC numbers disks in key order within each controller
		let mut keys = [0u32; MAX_DISKS];
		let mut found = 0;
		let mut next = base.child();
		while let Some(c) = next {
			next = c.peer();
			let is_disk = c.kind() == DISK_CONTROLLER
				&& c.child().is_some_and(|p| p.kind() == DISK_PERIPHERAL);
			if is_disk && found < MAX_DISKS {
				keys[found] = c.key();
				found += 1;
			}
		}
		keys[..found].sort_unstable();
		let prefix = core::str::from_utf8(&controller[..controller.len() - 1]).unwrap_or("");
		for &key in keys[..found].iter().take(MAX_DISKS - list.len) {
			let mut path = Text::new();
			let _ = write!(path, "{prefix}disk({key})rdisk(0)\0");
			let mut name = Text::new();
			let _ = write!(name, "hd{:02}", list.len);
			list.entries[list.len] = Some(Entry { path, name, bus });
			list.len += 1;
		}
	}
	list
}

/// An opened disk as a sector source for the shared parser.
pub struct Source {
	device: ReadOnly,
	sectors: u64,
}

impl Source {
	pub fn open(entry: &Entry) -> Result<Self, ReadError> {
		let fail = |code| ReadError { lba: 0, code };
		let device = ReadOnly::open(entry.path.as_str().as_bytes()).map_err(fail)?;
		let bytes = device.size().map_err(fail)?;
		Ok(Self {
			device,
			sectors: bytes / 512,
		})
	}
}

impl SectorSource for Source {
	fn sector_count(&self) -> u64 {
		self.sectors
	}

	fn read(&mut self, lba: u64, buf: &mut Sector) -> Result<(), ReadError> {
		let offset = lba.checked_mul(512).ok_or(ReadError { lba, code: 0 })?;
		self.device
			.read_at(offset, buf)
			.map_err(|code| ReadError { lba, code })
	}
}
