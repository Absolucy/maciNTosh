// SPDX-License-Identifier: GPL-2.0-only
//! Plain-text dump of what the parser saw, for comparing against the
//! firmware viewer and against independent tools.

use disk::{Disk, apm::Ddt, mbr, trim_name};
use std::fmt::Write;

pub fn report(disk: &Disk) -> String {
	let mut out = String::new();
	let ddt = disk.ddt();
	let _ = writeln!(out, "capacity {} sectors", disk.capacity());
	let _ = writeln!(
		out,
		"fingerprint {:#010x} (CRC-32 of sectors 0-64)",
		disk.fingerprint()
	);
	let _ = writeln!(out, "format {:?}", disk.format());
	if ddt.is_valid() {
		let _ = writeln!(
			out,
			"ddt block_size {} block_count {} drivers {}",
			ddt.block_size, ddt.block_count, ddt.driver_count
		);
		for i in 0..usize::from(ddt.driver_count).min(4) {
			if let Some(d) = Ddt::driver(disk.sector0(), i) {
				let _ = writeln!(
					out,
					"  driver {i} start {} count {} os {:#06x}",
					d.start, d.count, d.os_type
				);
			}
		}
	}
	let m = disk.mbr();
	let _ = writeln!(
		out,
		"mbr signature {:#06x} disk {:#010x}",
		m.boot_signature, m.disk_signature
	);
	for (i, s) in m.slots.iter().enumerate() {
		let _ = writeln!(
			out,
			"  slot {i} active {:#04x} type {:#04x} ({}) start {} count {}",
			s.active,
			s.kind,
			mbr::type_name(s.kind),
			s.start,
			s.count
		);
	}
	if let Some(same) = disk.backup_matches() {
		let _ = writeln!(out, "backup sector 64 matches sector 0 tail: {same}");
	}
	for (i, e) in disk.entries().iter().enumerate() {
		let _ = writeln!(
			out,
			"apm {} count {} start {} len {} name {:?} type {:?} status {:#x}",
			i + 1,
			e.map_entries,
			e.start,
			e.count,
			String::from_utf8_lossy(trim_name(&e.name)),
			String::from_utf8_lossy(trim_name(&e.kind)),
			e.status
		);
	}
	if let Some(e) = disk.legacy_free() {
		let _ = writeln!(
			out,
			"legacy unlisted free: start {} len {}",
			e.start, e.count
		);
	}
	for r in disk.regions() {
		let _ = writeln!(
			out,
			"region {:?} start {} count {} apm {:?} mbr {:?}",
			r.role, r.start, r.count, r.apm, r.mbr
		);
	}
	out
}
