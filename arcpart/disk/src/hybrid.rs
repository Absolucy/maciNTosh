// SPDX-License-Identifier: GPL-2.0-only
//! What ARC's repartitioner writes, from `arcunin/source/arcfs.h` and
//! `ArcFsRepartitionDisk`. A disk only counts as an ARC hybrid when every
//! fixed entry matches these exactly.

use crate::{apm::Entry, mbr::Mbr};

pub const MIB_SECTORS: u32 = 2048;
/// Sector of ARC's MBR backup, also APM entry 2.
pub const BACKUP_MBR: u64 = 64;
pub const NT_START: u32 = 2048;
pub const ARC_SYSTEM_SECTORS: u32 = 32 * MIB_SECTORS;
/// Where the fourth MBR slot stops, however big the disk is.
pub const CHS_LIMIT: u64 = 8 * 1024 * MIB_SECTORS as u64;
pub const FIXED_ENTRIES: usize = 8;

struct Fixed {
	start: u32,
	count: Option<u32>,
	kind: &'static [&'static [u8]],
}

const FIXED: [Fixed; 6] = [
	Fixed {
		start: 1,
		count: Some(63),
		kind: &[b"Apple_partition_map"],
	},
	Fixed {
		start: 64,
		count: Some(1),
		kind: &[b"CD_partition_scheme"],
	},
	Fixed {
		start: 65,
		count: Some(128),
		kind: &[b"Apple_Driver_ATA"],
	},
	Fixed {
		start: 193,
		count: Some(128),
		kind: &[b"Apple_Driver_ATA"],
	},
	Fixed {
		start: 321,
		count: Some(512),
		kind: &[b"Apple_Patches"],
	},
	// ArcFsUpdateBootPartition also accepts Apple_Boot here
	Fixed {
		start: 833,
		count: Some(512),
		kind: &[b"Apple_HFS", b"Apple_Boot"],
	},
];

/// Sector ranges of an ARC hybrid, taken from the entries that matched.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Layout {
	pub nt_start: u32,
	pub nt_count: u32,
	pub arc_system_start: u32,
}

/// Checks entries 1-8 against ARC's fixed layout and the MBR slots that alias
/// them. `capacity` is the sector count ARC saw when it wrote the map, which
/// is the driver descriptor's block count.
#[must_use]
pub fn recognize(entries: &[Entry], mbr: &Mbr, capacity: u64) -> Option<Layout> {
	if entries.len() < FIXED_ENTRIES {
		return None;
	}
	let fixed_ok = FIXED.iter().zip(entries).all(|(want, got)| {
		got.start == want.start
			&& want.count.is_none_or(|c| got.count == c)
			&& want.kind.iter().any(|k| got.type_is(k))
	});
	if !fixed_ok {
		return None;
	}

	// entry 7 is the filler that hides NT from Mac OS, entry 8 is ARC System
	let filler = &entries[6];
	let system = &entries[7];
	if !filler.type_is(b"CD_partition_scheme")
		|| filler.start != 1345
		|| filler.end() != u64::from(system.start)
		|| !system.type_is(b"DOS_FAT_16")
		|| system.count != ARC_SYSTEM_SECTORS
		|| system.start <= NT_START
	{
		return None;
	}

	let [prep, nt, arc, guard] = mbr.slots;
	let guard_end = capacity.min(CHS_LIMIT);
	let mbr_ok = prep.kind == 0x41
		&& prep.start == 64
		&& prep.count == 1984
		&& nt.start == NT_START
		&& nt.end() == u64::from(system.start)
		&& arc.start == system.start
		&& arc.count == ARC_SYSTEM_SECTORS
		&& guard.kind == 0xEE
		&& guard.active == 0x7F
		&& u64::from(guard.start) == system.end()
		&& guard.end() == guard_end;
	mbr_ok.then_some(Layout {
		nt_start: nt.start,
		nt_count: nt.count,
		arc_system_start: system.start,
	})
}

/// The old writer's unlisted free entry: a valid Apple_Free record in sector 9
/// that still declares eight entries, from the end of ARC System to capacity
/// rounded down to whole MiB. Anything else in sector 9 is ignored.
#[must_use]
pub fn is_legacy_free(entry: &Entry, layout: &Layout, capacity: u64) -> bool {
	let whole_mib = capacity / u64::from(MIB_SECTORS) * u64::from(MIB_SECTORS);
	let system_end = u64::from(layout.arc_system_start) + u64::from(ARC_SYSTEM_SECTORS);
	entry.is_valid()
		&& entry.map_entries == FIXED_ENTRIES as u32
		&& entry.type_is(b"Apple_Free")
		&& u64::from(entry.start) == system_end
		&& entry.count != 0
		&& entry.end() == whole_mib
}
