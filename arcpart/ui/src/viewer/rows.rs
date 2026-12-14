// SPDX-License-Identifier: GPL-2.0-only
//! Turns a disk's regions into list rows, folding the boot support entries
//! into one "Mac boot support" row unless the user expands it.

use crate::text::Text;
use disk::{Disk, Format, MAX_APM_ENTRIES, Region, Role, mbr, trim_name};

const MAX_ROWS: usize = MAX_APM_ENTRIES + 8;

#[derive(Clone, Copy)]
pub enum Row {
	/// Every PartitionMap and BootSupport region, folded together.
	BootGroup {
		count: u64,
		first: u64,
	},
	Region(Region),
}

impl Row {
	#[must_use]
	pub fn role(&self) -> Role {
		match self {
			Row::BootGroup { .. } => Role::BootSupport,
			Row::Region(r) => r.role,
		}
	}

	#[must_use]
	pub fn sectors(&self) -> u64 {
		match self {
			Row::BootGroup { count, .. } => *count,
			Row::Region(r) => r.count,
		}
	}

	#[must_use]
	pub fn first(&self) -> u64 {
		match self {
			Row::BootGroup { first, .. } => *first,
			Row::Region(r) => r.start,
		}
	}
}

pub struct Rows {
	items: [Option<Row>; MAX_ROWS],
	len: usize,
}

impl Rows {
	#[must_use]
	pub fn build(disk: &Disk, expanded: bool) -> Self {
		let mut rows = Self {
			items: [None; MAX_ROWS],
			len: 0,
		};
		let reserved = |r: &Region| matches!(r.role, Role::PartitionMap | Role::BootSupport);
		let mut group: Option<(usize, u64, u64)> = None;
		for r in disk.regions() {
			if !expanded && reserved(r) {
				match &mut group {
					Some((_, count, first)) => {
						*count += r.count;
						*first = (*first).min(r.start);
					}
					None => {
						group = Some((rows.len, r.count, r.start));
						rows.push(Row::BootGroup {
							count: r.count,
							first: r.start,
						});
					}
				}
				continue;
			}
			rows.push(Row::Region(*r));
		}
		if let Some((at, count, first)) = group {
			rows.items[at] = Some(Row::BootGroup { count, first });
		}
		rows
	}

	fn push(&mut self, row: Row) {
		if self.len < MAX_ROWS {
			self.items[self.len] = Some(row);
			self.len += 1;
		}
	}

	#[must_use]
	pub fn len(&self) -> usize {
		self.len
	}

	#[must_use]
	pub fn is_empty(&self) -> bool {
		self.len == 0
	}

	#[must_use]
	pub fn get(&self, i: usize) -> Option<Row> {
		self.items.get(i).copied().flatten()
	}

	pub fn iter(&self) -> impl Iterator<Item = Row> + '_ {
		self.items[..self.len].iter().filter_map(|r| *r)
	}
}

/// Row name: the APM name where one exists, a role name otherwise.
#[must_use]
pub fn name(disk: &Disk, row: &Row) -> Text<40> {
	let mut out = Text::new();
	let fixed = match row {
		Row::BootGroup { .. } => Some("Mac boot support"),
		Row::Region(r) => match r.role {
			// the APM entry behind NT is ARC's "Extra" filler, which says
			// nothing
			Role::Nt => Some("Windows NT"),
			Role::Free => Some("Free space"),
			Role::LegacyFree => Some("Free space (unlisted)"),
			Role::Unallocated => Some("Unallocated"),
			Role::ArcSystem
			| Role::MacVolume
			| Role::PartitionMap
			| Role::BootSupport
			| Role::Other => None,
		},
	};
	match (fixed, row) {
		(Some(s), _) => {
			let _ = core::fmt::Write::write_str(&mut out, s);
		}
		(None, Row::Region(Region { apm: Some(i), .. })) => {
			match disk.entries().get(usize::from(*i)) {
				Some(e) => out.push_name(trim_name(&e.name)),
				None => out.push_name(b"Map entry"),
			}
		}
		(
			None,
			Row::Region(Region {
				mbr: Some(slot), ..
			}),
		) => {
			let _ = core::fmt::Write::write_fmt(&mut out, format_args!("Partition {}", slot + 1));
		}
		(None, _) => out.push_name(b"Region"),
	}
	out
}

/// Type column: the APM type string, or the MBR type byte.
#[must_use]
pub fn kind(disk: &Disk, row: &Row) -> Text<40> {
	let mut out = Text::new();
	match row {
		Row::BootGroup { .. } => out.push_name(b"Reserved"),
		Row::Region(r) if r.role == Role::Nt || r.apm.is_none() => match r.mbr {
			Some(slot) => {
				let k = disk.mbr().slots[usize::from(slot)].kind;
				let _ = core::fmt::Write::write_fmt(&mut out, format_args!("MBR 0x{k:02X}"));
			}
			None => out.push_name(b"-"),
		},
		Row::Region(Region { apm: Some(i), .. }) => match disk.entries().get(usize::from(*i)) {
			Some(e) => out.push_name(trim_name(&e.kind)),
			None => out.push_name(b"Apple_Free"),
		},
		Row::Region(_) => out.push_name(b"-"),
	}
	out
}

/// Likely filesystem, from type bytes only: nothing is read from the volume.
#[must_use]
pub fn format_guess(disk: &Disk, row: &Row) -> &'static str {
	match row {
		Row::BootGroup { .. } => "-",
		Row::Region(r) => match (r.role, r.mbr) {
			(Role::Nt | Role::ArcSystem | Role::Other, Some(slot)) => {
				mbr::type_name(disk.mbr().slots[usize::from(slot)].kind)
			}
			// ARC leaves new Mac volumes unformatted, so only "maybe"
			(Role::MacVolume, _) => "HFS?",
			_ => "-",
		},
	}
}

/// How NT 4 should see this volume: "NT C:" style when this is the only
/// disk (its two recognized primaries become C: and D:), plain "NT" when
/// other disks take part in the letter order.
/// Returns (list tag, details text).
#[must_use]
pub fn nt_volume(disk: &Disk, row: &Row, only_disk: bool) -> Option<(&'static str, &'static str)> {
	if !matches!(disk.format(), Format::ArcHybrid | Format::HiddenMbr) {
		return None;
	}
	match (row.role(), only_disk) {
		(Role::Nt, true) => Some(("NT C:", "C: expected")),
		(Role::ArcSystem, true) => Some(("NT D:", "D: expected")),
		(Role::Nt | Role::ArcSystem, false) => Some(("NT", "Yes")),
		_ => None,
	}
}
