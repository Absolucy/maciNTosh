// SPDX-License-Identifier: GPL-2.0-only
//! Plain APM and ARC hybrid layouts: which sectors every APM entry would
//! cover. This is the preview arcpart shows and hands to ARC, which recomputes
//! it with its own C code (arcunin/source/arcplan.c and arcfs.c) and refuses
//! any disagreement.

use crate::hybrid::{ARC_SYSTEM_SECTORS, MIB_SECTORS, NT_START};

pub const MAX_NT_MIB: u32 = 8063 - 33;
pub const MAX_ENTRIES: usize = 63;
/// 8 fixed entries and one Apple_Free leave room for this many.
pub const MAX_MAC: usize = MAX_ENTRIES - 8 - 1;
pub const MAX_VOLUME_MIB: u32 = 0x1F_FFFF;
const FILLER_START: u64 = 1345;
/// ARC always leaves this many sectors after an exact-fit last Mac volume.
const EXACT_FIT_GAP: u64 = 4;

const FIXED: [(u64, u64); 6] = [
	(1, 63),
	(64, 1),
	(65, 128),
	(193, 128),
	(321, 512),
	(833, 512),
];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Range {
	pub start: u64,
	pub count: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Refused {
	UnsafeMap,
	Empty,
	NtSize,
	TooManyVolumes,
	VolumeSize,
	DoesNotFit,
	/// Past what 32-bit APM sector fields can describe.
	DiskTooBig,
}

pub struct Layout {
	pub ranges: [Range; MAX_ENTRIES],
	pub len: usize,
}

impl Layout {
	#[must_use]
	pub fn as_slice(&self) -> &[Range] {
		&self.ranges[..self.len]
	}

	fn try_push(&mut self, start: u64, count: u64) -> Result<(), Refused> {
		if self.len == MAX_ENTRIES {
			return Err(Refused::TooManyVolumes);
		}
		self.push(start, count);
		Ok(())
	}

	fn push(&mut self, start: u64, count: u64) {
		self.ranges[self.len] = Range { start, count };
		self.len += 1;
	}
}

pub fn layout(disk_sectors: u64, nt_mib: u32, mac_mib: &[u32]) -> Result<Layout, Refused> {
	if nt_mib == 0 || nt_mib > MAX_NT_MIB {
		return Err(Refused::NtSize);
	}
	if mac_mib.len() > MAX_MAC {
		return Err(Refused::TooManyVolumes);
	}
	if mac_mib.iter().any(|&m| m == 0 || m > MAX_VOLUME_MIB) {
		return Err(Refused::VolumeSize);
	}
	let mib = u64::from(MIB_SECTORS);
	let end = disk_sectors / mib * mib;
	if end > u64::from(u32::MAX) {
		return Err(Refused::DiskTooBig);
	}
	let needed_mib = 33 + u64::from(nt_mib) + mac_mib.iter().map(|&m| u64::from(m)).sum::<u64>();
	if needed_mib * mib > end {
		return Err(Refused::DoesNotFit);
	}

	let mut out = Layout {
		ranges: [Range { start: 0, count: 0 }; MAX_ENTRIES],
		len: 0,
	};
	FIXED
		.iter()
		.for_each(|&(start, count)| out.push(start, count));
	let system = u64::from(NT_START) + u64::from(nt_mib) * mib;
	out.push(FILLER_START, system - FILLER_START);
	out.push(system, u64::from(ARC_SYSTEM_SECTORS));
	let mut next = system + u64::from(ARC_SYSTEM_SECTORS);
	for (i, &m) in mac_mib.iter().enumerate() {
		let mut count = u64::from(m) * mib;
		if i + 1 == mac_mib.len() && next + count == end {
			count -= EXACT_FIT_GAP;
		}
		out.push(next, count);
		next += count;
	}
	if next < end {
		out.push(next, end - next);
	}
	Ok(out)
}

/// Sector 0 holds the driver descriptor. The map occupies sectors 1..=63.
/// Classic Mac OS adds two ATA driver slots and patches, sized as in ARC but
/// packed directly after the map since there is no MBR backup.
const PLAIN_FIXED: [(u64, u64); 4] = [(1, 63), (64, 128), (192, 128), (320, 512)];

#[must_use]
pub fn plain_prefix(classic: bool) -> &'static [(u64, u64)] {
	if classic {
		&PLAIN_FIXED
	} else {
		&PLAIN_FIXED[..1]
	}
}

#[must_use]
pub fn plain_start(classic: bool) -> u64 {
	let &(start, count) = plain_prefix(classic).last().expect("APM always has a map");
	start + count
}

/// Plain APM retains every sector, including a sub-MiB free tail. An empty
/// selection can be previewed while editing but cannot be submitted.
pub fn plain(disk_sectors: u64, classic: bool, sizes: &[u32]) -> Result<Layout, Refused> {
	if disk_sectors > u64::from(u32::MAX) {
		return Err(Refused::DiskTooBig);
	}
	if sizes.len() > MAX_MAC {
		return Err(Refused::TooManyVolumes);
	}
	let mut out = Layout {
		ranges: [Range { start: 0, count: 0 }; MAX_ENTRIES],
		len: 0,
	};
	for &(start, count) in plain_prefix(classic) {
		out.push(start, count);
	}
	let mut next = plain_start(classic);
	if next > disk_sectors {
		return Err(Refused::DoesNotFit);
	}
	for &size in sizes {
		if !(1..=MAX_VOLUME_MIB).contains(&size) {
			return Err(Refused::VolumeSize);
		}
		let count = u64::from(size) * u64::from(MIB_SECTORS);
		if count > disk_sectors - next {
			return Err(Refused::DoesNotFit);
		}
		out.push(next, count);
		next += count;
	}
	if next < disk_sectors {
		out.push(next, disk_sectors - next);
	}
	Ok(out)
}

/// ARC owns a fixed prefix. Never treat a hole in the source map as free.
/// Walk in physical order because Mac tools can append Apple_Free out of order.
fn mac_entries(disk: &crate::Disk) -> Result<([usize; MAX_ENTRIES], usize), Refused> {
	use crate::{Format, hybrid::FIXED_ENTRIES, trim_name};
	let entries = disk.entries();
	let ddt = disk.ddt();
	let hybrid = match disk.format() {
		Format::Apm => false,
		Format::ArcHybrid if disk.mbr().is_valid() => true,
		_ => return Err(Refused::UnsafeMap),
	};
	if !ddt.is_valid()
		|| ddt.block_size != 512
		|| u64::from(ddt.block_count) != disk.capacity()
		|| entries[0].start != 1
		|| entries[0].count < entries.len() as u32
		|| !entries[0].type_is(b"Apple_partition_map")
		|| entries
			.iter()
			.any(|e| e.reserved != 0 || e.count == 0 || e.end() > disk.capacity())
	{
		return Err(Refused::UnsafeMap);
	}
	let first = if hybrid { FIXED_ENTRIES } else { 1 };
	let mut order = [0; MAX_ENTRIES];
	let tail = &mut order[..entries.len() - first];
	for (i, slot) in tail.iter_mut().enumerate() {
		*slot = first + i;
	}
	tail.sort_unstable_by_key(|&i| entries[i].start);
	let mut cursor = entries[first - 1].end();
	let mut kept = 0;
	for j in 0..tail.len() {
		let i = tail[j];
		let e = &entries[i];
		if u64::from(e.start) != cursor {
			return Err(Refused::UnsafeMap);
		}
		cursor = e.end();
		match trim_name(&e.kind) {
			b"Apple_Free" => {}
			b"Apple_HFS" | b"Apple_HFSX" => {
				if e.data_start > e.count || e.data_count > e.count - e.data_start {
					return Err(Refused::UnsafeMap);
				}
				tail[kept] = i;
				kept += 1;
			}
			b"Apple_Driver43"
			| b"Apple_Driver_ATA"
			| b"Apple_Driver_IOKit"
			| b"Apple_FWDriver"
			| b"Apple_Patches"
				if !hybrid && cursor <= u64::from(NT_START) => {}
			_ => return Err(Refused::UnsafeMap),
		}
	}
	if kept == 0
		|| (cursor != disk.capacity()
			&& !(hybrid && cursor == disk.capacity() - disk.capacity() % u64::from(MIB_SECTORS)))
	{
		return Err(Refused::UnsafeMap);
	}
	Ok((order, kept))
}

pub fn preserve_limit(disk: &crate::Disk) -> Result<u32, Refused> {
	let (indices, _) = mac_entries(disk)?;
	let start = disk.entries()[indices[0]].start;
	let max = (start / MIB_SECTORS).saturating_sub(33).min(MAX_NT_MIB);
	if max == 0 {
		return Err(Refused::DoesNotFit);
	}
	Ok(max)
}

/// Rebuild only the prefix and free records. Keep exact Mac sector lengths,
/// including non-MiB tails and the old writer's four-sector adjustment.
pub fn preserve(disk: &crate::Disk, nt_mib: u32) -> Result<Layout, Refused> {
	let (indices, kept) = mac_entries(disk)?;
	let mut out = layout(disk.capacity(), nt_mib, &[])?;
	out.len = crate::hybrid::FIXED_ENTRIES;
	let mut next = out.ranges[7].start + out.ranges[7].count;
	for &i in &indices[..kept] {
		let entry = &disk.entries()[i];
		let start = u64::from(entry.start);
		if start < next {
			return Err(Refused::DoesNotFit);
		}
		if next < start {
			out.try_push(next, start - next)?;
		}
		out.try_push(start, u64::from(entry.count))?;
		next = entry.end();
	}
	if next < disk.capacity() {
		out.try_push(next, disk.capacity() - next)?;
	}
	Ok(out)
}
