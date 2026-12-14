// SPDX-License-Identifier: GPL-2.0-only
//! Test build only (`--features handoff-test`): keys 1-8 send ARC a sample
//! request for the shown disk, valid or deliberately broken, so the QEMU
//! tests can exercise every refusal in arcunin/source/arcpart.c.

use disk::{
	Disk,
	plan::{self, MAX_MAC},
	request::{Kind, PlannedVolume, Request, Target},
};

/// Fills `request` for key `k` and returns true, or false for other keys.
pub fn send(k: u8, request: &mut Request, disk: &Disk, path: &[u8]) -> bool {
	let target = Target {
		path,
		capacity_sectors: disk.capacity(),
		fingerprint: disk.fingerprint(),
	};
	let disk_mib = (disk.capacity() / 2048) as u32;
	let with_mac = disk_mib >= 33 + 1 + 512;
	let sample = [PlannedVolume {
		name: b"Test volume",
		mib: 512,
		kind: Kind::Hfs,
	}];
	let mac = &sample[..usize::from(with_mac)];
	let nt = (disk_mib - 33 - if with_mac { 512 } else { 0 }).min(plan::MAX_NT_MIB);
	match k {
		b'1' => request.fill(&target, nt, mac).is_ok(),
		b'2' => {
			let ok = request.fill(&target, nt, mac).is_ok();
			request.volume_count = 200;
			ok
		}
		b'3' => {
			let ok = request.fill(&target, nt, mac).is_ok();
			request.ranges[7].count += 1;
			ok
		}
		b'4' => request
			.fill(
				&Target {
					fingerprint: target.fingerprint ^ 1,
					..target
				},
				nt,
				mac,
			)
			.is_ok(),
		b'5' => request
			.fill(&target, nt, &[PlannedVolume {
				name: b"Bad\x07name",
				..sample[0]
			}])
			.is_ok(),
		b'6' => {
			// 55 volumes means 64 entries; the Rust planner refuses, so ARC
			// must refuse too when handed it anyway
			let many = [PlannedVolume {
				name: b"Tiny",
				mib: 1,
				kind: Kind::Hfs,
			}; MAX_MAC + 1];
			request.fill_unchecked(&target, 1, &many, &[]);
			true
		}
		b'7' => request
			.fill(
				&target,
				1,
				&[PlannedVolume {
					name: b"Tiny",
					mib: 1,
					kind: Kind::Hfs,
				}; MAX_MAC],
			)
			.is_ok(),
		b'8' => {
			request.fill_unchecked(&target, 8031, &[], &[]);
			true
		}
		_ => false,
	}
}
