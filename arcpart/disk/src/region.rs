// SPDX-License-Identifier: GPL-2.0-only
//! Logical regions: one list the viewer can draw as a bar, built from
//! whichever maps the disk has. The raw maps stay available on `Disk`.

use crate::{
	Disk, Format, MAX_APM_ENTRIES, Unsupported,
	apm::Entry,
	hybrid::{self, Layout},
};

/// Room for every map entry plus the gaps and aliases added here.
pub const MAX_REGIONS: usize = MAX_APM_ENTRIES + 8;

/// What a stretch of the disk is for, as the viewer shows it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Role {
	/// The partition map itself and ARC's backup MBR sector.
	PartitionMap,
	/// Mac OS drivers, patches and the HFS volume stage 1 boots from.
	BootSupport,
	Nt,
	ArcSystem,
	MacVolume,
	Free,
	/// Apple_Free written by the old repartitioner past the declared count.
	LegacyFree,
	/// Space no map entry covers.
	Unallocated,
	Other,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Region {
	pub start: u64,
	pub count: u64,
	pub role: Role,
	/// Zero-based APM entry (sector = index + 1) this region comes from.
	pub apm: Option<u8>,
	/// Zero-based MBR slot that maps the same sectors.
	pub mbr: Option<u8>,
}

impl Region {
	#[must_use]
	pub fn end(&self) -> u64 {
		self.start + self.count
	}
}

const EMPTY: Region = Region {
	start: 0,
	count: 0,
	role: Role::Other,
	apm: None,
	mbr: None,
};

pub(crate) struct Regions {
	items: [Region; MAX_REGIONS],
	len: usize,
}

impl Regions {
	pub(crate) const fn new() -> Self {
		Self {
			items: [EMPTY; MAX_REGIONS],
			len: 0,
		}
	}

	pub(crate) fn as_slice(&self) -> &[Region] {
		&self.items[..self.len]
	}

	fn push(&mut self, start: u64, count: u64, role: Role, apm: Option<usize>, mbr: Option<u8>) {
		// at most 63 entries plus a handful of extras, so this never fills
		if count == 0 || self.len == MAX_REGIONS {
			return;
		}
		self.items[self.len] = Region {
			start,
			count,
			role,
			apm: apm.map(|i| i as u8),
			mbr,
		};
		self.len += 1;
	}

	fn push_entry(&mut self, e: &Entry, index: usize, role: Role, mbr: Option<u8>) {
		self.push(
			u64::from(e.start),
			u64::from(e.count),
			role,
			Some(index),
			mbr,
		);
	}

	/// Unmapped space from `from` up to capacity.
	fn push_tail(&mut self, from: u64, capacity: u64) {
		if from < capacity {
			self.push(from, capacity - from, Role::Unallocated, None, None);
		}
	}

	fn end(&self) -> u64 {
		self.as_slice().iter().map(Region::end).max().unwrap_or(0)
	}
}

pub(crate) fn build(disk: &Disk) -> Regions {
	let mut out = Regions::new();
	match disk.format() {
		Format::ArcHybrid | Format::HiddenMbr => {
			let layout = disk.layout().expect("hybrid formats always carry a layout");
			hybrid_regions(&mut out, disk, &layout);
		}
		// a foreign hybrid's Apple map is fine to look at, just not to edit
		Format::Apm | Format::Unsupported(Unsupported::ForeignHybrid) => {
			disk.entries()
				.iter()
				.enumerate()
				.for_each(|(i, e)| out.push_entry(e, i, apm_role(e), None));
		}
		Format::Mbr => mbr_regions(&mut out, disk),
		Format::Empty => out.push_tail(0, disk.capacity()),
		Format::DamagedApm { .. }
		| Format::Unsupported(
			Unsupported::Geometry | Unsupported::OversizedMap { .. } | Unsupported::Unknown,
		) => {}
	}
	out
}

fn hybrid_regions(out: &mut Regions, disk: &Disk, layout: &Layout) {
	let entries = disk.entries();
	out.push_entry(&entries[0], 0, Role::PartitionMap, None);
	out.push_entry(&entries[1], 1, Role::PartitionMap, None);
	(2..6).for_each(|i| out.push_entry(&entries[i], i, Role::BootSupport, None));
	// the filler entry runs from 1345 up to ARC System so Mac OS leaves NT
	// alone; only its first MiB is boot support, the rest is NT via slot 1
	let filler = &entries[6];
	let filler_head = u64::from(layout.nt_start - filler.start);
	out.push(
		u64::from(filler.start),
		filler_head,
		Role::BootSupport,
		Some(6),
		None,
	);
	out.push(
		u64::from(layout.nt_start),
		u64::from(layout.nt_count),
		Role::Nt,
		Some(6),
		Some(1),
	);
	out.push_entry(&entries[7], 7, Role::ArcSystem, Some(2));
	for (i, e) in entries.iter().enumerate().skip(hybrid::FIXED_ENTRIES) {
		let role = match e.type_is(b"Apple_Free") {
			true => Role::Free,
			false => apm_role(e),
		};
		out.push_entry(e, i, role, None);
	}
	if let Some(free) = disk.legacy_free() {
		out.push_entry(free, hybrid::FIXED_ENTRIES, Role::LegacyFree, None);
	}
	out.push_tail(out.end(), disk.capacity());
}

fn apm_role(e: &Entry) -> Role {
	const BOOT_SUPPORT: [&[u8]; 4] = [
		b"Apple_Driver_ATA",
		b"Apple_Driver43",
		b"Apple_Patches",
		b"Apple_Boot",
	];
	if e.type_is(b"Apple_partition_map") {
		Role::PartitionMap
	} else if e.type_is(b"Apple_Free") {
		Role::Free
	} else if e.type_is(b"Apple_HFS") || e.type_is(b"Apple_HFSX") {
		Role::MacVolume
	} else if BOOT_SUPPORT.iter().any(|k| e.type_is(k)) {
		Role::BootSupport
	} else {
		Role::Other
	}
}

fn mbr_regions(out: &mut Regions, disk: &Disk) {
	let mbr = disk.mbr();
	let mut used = [(0u64, 0u64, 0u8); 4];
	let mut n = 0;
	for (i, slot) in mbr.slots.iter().enumerate().filter(|(_, s)| !s.is_empty()) {
		used[n] = (u64::from(slot.start), slot.end(), i as u8);
		n += 1;
	}
	used[..n].sort_unstable();
	out.push(0, 1, Role::PartitionMap, None, None);
	let mut cursor = 1;
	for &(start, end, slot) in &used[..n] {
		if start > cursor {
			out.push(cursor, start - cursor, Role::Unallocated, None, None);
		}
		let role = match mbr.slots[usize::from(slot)].kind {
			0x07 => Role::Nt,
			_ => Role::Other,
		};
		out.push(start, end.saturating_sub(start), role, None, Some(slot));
		cursor = cursor.max(end);
	}
	out.push_tail(cursor, disk.capacity());
}
