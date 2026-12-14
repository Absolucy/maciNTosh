// SPDX-License-Identifier: GPL-2.0-only

use super::{Amount, HISTORY, Page};
use crate::{
	key::Key,
	viewer::{Action, Viewer},
};
use disk::{
	Disk, ReadError, Sector, SectorSource,
	request::{MAGIC, READY, Request, VERSION},
	trim_name,
};

struct Blank(u64);
impl SectorSource for Blank {
	fn sector_count(&self) -> u64 {
		self.0
	}
	fn read(&mut self, lba: u64, buf: &mut Sector) -> Result<(), ReadError> {
		assert!(lba < self.0);
		buf.fill(0);
		Ok(())
	}
}

fn blank(mib: u64) -> Disk {
	let mut disk = Disk::new();
	disk.read(&mut Blank(mib * 2048)).expect("blank disk");
	disk
}

fn fresh_request() -> Request {
	// SAFETY: Request contains only integer fields and arrays of integers.
	let mut req: Request = unsafe { core::mem::zeroed() };
	req.magic = MAGIC;
	req.version = VERSION;
	req.length = size_of::<Request>() as u32;
	req
}

fn replay(viewer: &mut Viewer, disk: &Disk, keys: &str) {
	for c in keys.bytes() {
		let key = match c {
			b'<' => Key::Left,
			b'>' => Key::Right,
			b'v' => Key::Down,
			b'^' => Key::Up,
			b'!' => Key::Esc,
			b'\n' => Key::Enter,
			b'\t' => Key::Tab,
			_ => Key::Char(c),
		};
		assert!(matches!(
			viewer.key(key, Some(disk)),
			Action::Redraw | Action::Nothing
		));
	}
}

#[test]
fn exact_conversion_and_rounding() {
	for n in [1, 512, 1023, 1024, 1025, 8030, 2_097_151] {
		let mut amount = Amount::new(n, true);
		for _ in 0..3 {
			assert_eq!(amount.value(n), Ok((n, false)));
			amount.key(Key::Tab, n);
		}
	}
	let mut amount = Amount::new(1, false);
	for c in b"12G" {
		amount.key(Key::Char(*c), 13000);
	}
	assert_eq!(amount.value(13000), Ok((12288, false)));
	amount.key(Key::Tab, 13000);
	assert_eq!(amount.label(), "12288");
	for c in b"1.2g" {
		amount.key(Key::Char(*c), 13000);
	}
	assert_eq!(amount.value(13000), Ok((1229, true)));
	assert!(amount.value(1228).is_err());
}

#[test]
fn invalid_input_cannot_commit() {
	let disk = blank(16384);
	let mut v = Viewer::new(true);
	replay(&mut v, &disk, "l");
	for bad in [
		"8031m",
		"0M",
		"1.1m",
		"1..2G",
		"foo",
		"123456789012345678901",
		"18446744073709551615G",
		".0009g",
		"7.842g",
	] {
		replay(&mut v, &disk, "s");
		replay(&mut v, &disk, bad);
		replay(&mut v, &disk, "\n");
		assert!(matches!(v.planner.page, Page::Size(_)), "{bad}");
		replay(&mut v, &disk, "!");
	}
	assert_eq!(v.planner.len, 0);
	replay(&mut v, &disk, "s8030M\n>");
	assert_eq!(v.planner.draft.mib[0], 8030);
}

#[test]
fn cancellation_disabled_presets_and_undo() {
	let disk = blank(2048);
	let mut v = Viewer::default();
	replay(&mut v, &disk, "lv s>");
	assert_eq!(v.planner.len, 0);
	replay(&mut v, &disk, "^<v s512m\n  ");
	assert_eq!(v.planner.draft.mib[1], 512);
	assert!(v.planner.draft.enabled[1]);
	replay(&mut v, &disk, "z");
	assert!(!v.planner.draft.enabled[1]);
	replay(&mut v, &disk, " \nl !r\n");
	assert!(matches!(v.planner.page, Page::Review(_)));
	assert!(v.planner.draft.enabled[1]);
	replay(&mut v, &disk, "!!");
	assert!(v.viewing_disk());
	replay(&mut v, &disk, "l");
	for _ in 0..HISTORY {
		replay(&mut v, &disk, "<>");
	}
	assert_eq!(v.planner.len, HISTORY);
	for _ in 0..HISTORY {
		replay(&mut v, &disk, "z");
	}
	assert_eq!(v.planner.draft.mib[0], 2015);
}

#[test]
fn refuses_unrepresentable_disks_and_read_failures() {
	let mut v = Viewer::new(true);
	assert_eq!(v.key(Key::Char(b'l'), None), Action::Nothing);
	for mib in [1, 2_097_152] {
		replay(&mut v, &blank(mib), "l\nr\n");
		assert!(matches!(v.planner.page, Page::Blocked(_)));
		v.reset();
	}
}

#[test]
fn review_survives_transfer_to_arc() {
	let disk = blank(2048);
	let mut v = Viewer::new(true);
	let mut req = fresh_request();
	let path = b"multi(0)disk(0)rdisk(0)";
	replay(&mut v, &disk, "ls1.1g\t\nv s512M\n zvv \n");
	assert!(!v.submit(&mut req, &disk, path));
	assert_eq!(req.ready, 0);
	replay(&mut v, &disk, "r");
	assert_eq!(v.key(Key::Enter, Some(&disk)), Action::Submit);
	assert!(v.submit(&mut req, &disk, path));
	assert_eq!(req.ready, READY);
	assert_eq!(trim_name(&req.path), path);
	assert_eq!(req.fingerprint, disk.fingerprint());
	assert_eq!(
		(req.nt_mib, req.volume_count, req.range_count),
		(1126, 2, 11)
	);
	assert_eq!(trim_name(&req.volumes[0].name), b"Mac OS 9");
	assert_eq!(trim_name(&req.volumes[1].name), b"Shared data");
	assert_eq!((req.volumes[0].mib, req.volumes[1].mib), (512, 377));
	assert_eq!(req.ranges[9].start, 3422208);
	assert_eq!(req.ranges[9].count, 772092);
	assert_eq!(req.ranges[10].count, 4);
	assert!(!v.submit(&mut req, &disk, path));
}

#[test]
fn preview_undo_restores_prior_plan_and_reset_drops_it() {
	let disk = blank(32 * 1024);
	let mut v = Viewer::new(true);
	replay(&mut v, &disk, "lv v s12G\nv \n");
	let original = v.planner.draft;
	assert_eq!(original.enabled, [true, true, true, true, false, false]);
	assert_eq!(original.mib, [4096, 1024, 12288, 1024, 8192, 8192]);
	replay(&mut v, &disk, "l \n");
	assert!(!v.planner.draft.enabled[3]);
	replay(&mut v, &disk, "z");
	assert!(original == v.planner.draft);
	replay(&mut v, &disk, "r");
	v.reset();
	assert!(v.viewing_disk());
	replay(&mut v, &disk, "l\nr");
	assert_eq!(v.planner.draft.enabled, [
		true, false, false, false, false, false
	]);
	assert_eq!(v.key(Key::Enter, Some(&disk)), Action::Submit);
}

#[test]
fn mixed_presets_match_reviewed_ranges() {
	use disk::request::Kind;
	let disk = blank(2048);
	let mut v = Viewer::new(true);
	replay(&mut v, &disk, "ls128m\nvv s128m\nvv s256m\n zv \nr");
	let mut req = fresh_request();
	assert!(v.submit(&mut req, &disk, b"hd00"));
	assert_eq!((req.volume_count, req.range_count), (5, 14));
	for (i, (name, kind, mib, lba)) in [
		("Mac OS X", Kind::Hfs, 128, 329728),
		("Linux bootstrap", Kind::LinuxBootstrap, 1, 591872),
		("Linux root", Kind::LinuxRoot, 256, 593920),
		("Linux swap", Kind::LinuxSwap, 1024, 1118208),
		("OpenBSD", Kind::OpenBsd, 478, 3215360),
	]
	.into_iter()
	.enumerate()
	{
		let volume = req.volumes[i];
		assert_eq!(trim_name(&volume.name), name.as_bytes());
		assert_eq!((volume.kind, volume.mib), (kind as u32, mib));
		assert_eq!(req.ranges[i + 8].start, lba);
	}
	assert_eq!(req.ranges[13].count, 4);
}

#[test]
fn linux_requires_room_for_bootstrap_root_and_swap() {
	let disk = blank(2048);
	let mut v = Viewer::default();
	replay(&mut v, &disk, "ls990m\nvvvv ");
	assert!(!v.planner.draft.enabled[super::LINUX]);
	replay(&mut v, &disk, "^^^^s989m\nvvvv ");
	assert_eq!(v.planner.draft.mib[super::LINUX], 1);
	assert_eq!(v.planner.draft.volumes().count(), 3);
	replay(&mut v, &disk, "v ");
	assert!(!v.planner.draft.enabled[super::BSD]);
	replay(&mut v, &disk, "^ v ");
	assert_eq!(v.planner.draft.mib[super::BSD], 1026);
}

#[test]
fn plain_apm_toggle_undo_and_no_empty_submission() {
	let disk = blank(2048);
	let mut v = Viewer::new(true);
	replay(&mut v, &disk, "ls512m\n \n");
	assert!(matches!(v.planner.page, Page::Layout));
	assert_eq!(v.planner.draft.nt_mib(), 0);
	replay(&mut v, &disk, "z");
	assert_eq!(v.planner.draft.nt_mib(), 512);
	replay(&mut v, &disk, " vv ");
	assert_eq!(v.planner.draft.mib[2], 2047);
	replay(&mut v, &disk, "^^ ");
	assert_eq!(v.planner.draft.nt_mib(), 0);
	replay(&mut v, &disk, "vv s"); // disable Mac OS X, then try to edit it
	replay(&mut v, &disk, "^^ ");
	assert_eq!(v.planner.draft.nt_mib(), 512);
}

#[test]
fn plain_single_presets_skip_arc_and_keep_the_whole_tail() {
	let disk = blank(16384);
	for (keys, first, volumes) in [
		("l v ", 832, 1),
		("l vv ", 64, 1),
		("l vvv ", 64, 1),
		("l vvvv ", 64, 3),
		("l vvvvv ", 64, 1),
	] {
		let mut v = Viewer::new(true);
		replay(&mut v, &disk, keys);
		replay(&mut v, &disk, "\nr");
		let mut req = fresh_request();
		assert!(v.submit(&mut req, &disk, b"hd00"));
		assert_eq!((req.nt_mib, req.volume_count), (0, volumes));
		let prefix = if first == 832 { 4 } else { 1 };
		assert_eq!(req.range_count as usize, prefix + volumes as usize + 1);
		assert_eq!(req.ranges[prefix].start, first);
		let last = req.ranges[req.range_count as usize - 1];
		assert_eq!(last.start + last.count, disk.capacity());
	}
}

#[test]
fn small_disk_starts_plain_and_classic_needs_driver_space() {
	let mut disk = Disk::new();
	disk.read(&mut Blank(64 + 32 * 2048)).expect("blank disk");
	let mut v = Viewer::default();
	replay(&mut v, &disk, "l");
	assert_eq!(v.planner.draft.nt_mib(), 0);
	replay(&mut v, &disk, "vv ");
	assert_eq!(v.planner.draft.mib[2], 32);
	replay(&mut v, &disk, "^ ");
	assert!(!v.planner.draft.enabled[1]);
	replay(&mut v, &disk, "v ^ ");
	assert_eq!(v.planner.draft.mib[1], 31);
}

#[test]
fn plain_request_needs_a_volume_and_matching_firmware() {
	let mut req = fresh_request();
	req.version = 2;
	assert!(!req.is_fresh());
	req.version = VERSION;
	let target = disk::request::Target {
		path: b"hd00",
		capacity_sectors: 4194304,
		fingerprint: 0,
	};
	assert_eq!(req.fill(&target, 0, &[]), Err(disk::plan::Refused::Empty));
	assert!(req.is_fresh());
}

#[test]
fn switching_layouts_preserves_the_other_presets() {
	let disk = blank(32768);
	let mut v = Viewer::default();
	replay(&mut v, &disk, "lv v v v v ^^^^^");
	let hybrid = v.planner.draft;
	replay(&mut v, &disk, " ");
	assert_eq!(v.planner.draft.nt_mib(), 0);
	assert_eq!(v.planner.draft.mib, hybrid.mib);
	assert_eq!(v.planner.draft.enabled[1..], hybrid.enabled[1..]);
	replay(&mut v, &disk, " ");
	assert!(v.planner.draft == hybrid);
}

#[test]
fn keep_mac_is_explicit_and_cannot_enable_new_volumes() {
	let mut viewer = Viewer::new(true);
	let mut disk = blank(100);
	replay(&mut viewer, &disk, "p\nr");
	assert!(matches!(viewer.planner.page, Page::Blocked(_)));
	replay(&mut viewer, &disk, "!");
	struct Mac;
	impl SectorSource for Mac {
		fn sector_count(&self) -> u64 {
			100 * 2048
		}
		fn read(&mut self, lba: u64, buf: &mut Sector) -> Result<(), ReadError> {
			buf.fill(0);
			if lba == 0 {
				buf[..4].copy_from_slice(b"ER\x02\x00");
				buf[4..8].copy_from_slice(&204800u32.to_be_bytes());
			} else if lba <= 3 {
				let (start, count, kind): (u32, u32, &[u8]) = match lba {
					1 => (1, 63, b"Apple_partition_map"),
					2 => (64, 102336, b"Apple_Free"),
					_ => (102400, 102400, b"Apple_HFS"),
				};
				buf[..2].copy_from_slice(b"PM");
				buf[7] = 3;
				buf[8..12].copy_from_slice(&start.to_be_bytes());
				buf[12..16].copy_from_slice(&count.to_be_bytes());
				buf[48..48 + kind.len()].copy_from_slice(kind);
			}
			Ok(())
		}
	}
	disk.read(&mut Mac).expect("APM");
	replay(&mut viewer, &disk, "pv >s10m\n\nr");
	let mut req = fresh_request();
	assert!(viewer.submit(&mut req, &disk, b"disk"));
	assert_eq!((req.preserve_mac, req.nt_mib, req.volume_count), (1, 10, 0));
	assert_eq!(req.range_count, 10);
	assert_eq!(req.ranges[9].start, 102400);
	replay(&mut viewer, &disk, "!!l\nr");
	let mut replace = fresh_request();
	assert!(viewer.submit(&mut replace, &disk, b"disk"));
	assert_eq!(replace.preserve_mac, 0);
}
