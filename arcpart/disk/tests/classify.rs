// SPDX-License-Identifier: GPL-2.0-only
mod fixture;

use disk::{Disk, Format, ReadError, Role, Unsupported};
use fixture::{Image, MIB, apm_entry, arc_hybrid, mbr_slot};

const GIB: u64 = 1024 * MIB as u64;

fn read(img: &mut Image) -> Box<Disk> {
	let mut disk = Box::new(Disk::new());
	disk.read(img).expect("fixture reads cannot fail");
	disk
}

fn roles(disk: &Disk) -> Vec<(u64, u64, Role)> {
	disk.regions()
		.iter()
		.map(|r| (r.start, r.count, r.role))
		.collect()
}

#[test]
fn zeroed_disk_is_empty_and_all_unallocated() {
	let disk = read(&mut Image::blank(4 * GIB));
	assert_eq!(disk.format(), Format::Empty);
	assert_eq!(roles(&disk), [(0, 4 * GIB, Role::Unallocated)]);
}

#[test]
fn failed_read_is_an_error_not_an_empty_disk() {
	let mut img = Image::blank(4 * GIB);
	img.fail_at = Some(1);
	let mut disk = Disk::new();
	assert_eq!(disk.read(&mut img), Err(ReadError { lba: 1, code: 5 }));
	assert!(disk.regions().is_empty());
	assert_ne!(disk.format(), Format::Empty);
}

#[test]
fn reference_layout_2015_mib_nt_exact_fit() {
	// same numbers as the two 2 GiB reference images
	let mut img = arc_hybrid(2 * GIB, 2015, &[]);
	let disk = read(&mut img);
	assert_eq!(disk.format(), Format::ArcHybrid);
	assert_eq!(disk.backup_matches(), Some(true));
	assert!(disk.legacy_free().is_none());
	let layout = disk.layout().unwrap();
	assert_eq!(
		(layout.nt_start, layout.nt_count, layout.arc_system_start),
		(2048, 4_126_720, 4_128_768)
	);
	assert_eq!(roles(&disk), [
		(1, 63, Role::PartitionMap),
		(64, 1, Role::PartitionMap),
		(65, 128, Role::BootSupport),
		(193, 128, Role::BootSupport),
		(321, 512, Role::BootSupport),
		(833, 512, Role::BootSupport),
		(1345, 703, Role::BootSupport),
		(2048, 4_126_720, Role::Nt),
		(4_128_768, 65_536, Role::ArcSystem),
	]);
}

#[test]
fn mac_volumes_and_free_tail() {
	let mut img = arc_hybrid(4 * GIB, 2049, &[512, 256]);
	let disk = read(&mut img);
	assert_eq!(disk.format(), Format::ArcHybrid);
	let system = 2048 + 2049 * u64::from(MIB);
	let mac0 = system + 32 * u64::from(MIB);
	let mac1 = mac0 + 512 * u64::from(MIB);
	let free = mac1 + 256 * u64::from(MIB);
	assert_eq!(roles(&disk)[8..], [
		(system, 65_536, Role::ArcSystem),
		(mac0, 512 * u64::from(MIB), Role::MacVolume),
		(mac1, 256 * u64::from(MIB), Role::MacVolume),
		(free, 4 * GIB - free, Role::Free),
	]);
	assert_eq!(disk.entries()[9].name[..16], *b"Mac Partition 01");
}

#[test]
fn exact_fit_last_volume_loses_four_sectors_and_leaves_free() {
	// 2015 + 32 + 1 MiB fill 2048 MiB, so one 1 GiB volume needs a 3 GiB disk
	let mut img = arc_hybrid(3 * GIB, 2015, &[1024]);
	let disk = read(&mut img);
	assert_eq!(disk.format(), Format::ArcHybrid);
	let tail = &roles(&disk)[9..];
	assert_eq!(tail[0].1, 1024 * u64::from(MIB) - 4);
	assert_eq!(tail[1], (3 * GIB - 4, 4, Role::Free));
}

#[test]
fn eight_gib_guard_slot_ends_at_chs_limit_on_big_disks() {
	let mut img = arc_hybrid(20 * GIB, 8030, &[4096]);
	let disk = read(&mut img);
	assert_eq!(disk.format(), Format::ArcHybrid);
	let guard = disk.mbr().slots[3];
	assert_eq!(guard.end(), 8 * GIB);
}

#[test]
fn legacy_nt_only_free_entry_past_declared_count() {
	let mut img = arc_hybrid(4 * GIB, 2015, &[]);
	let disk = read(&mut img);
	assert_eq!(disk.format(), Format::ArcHybrid);
	assert_eq!(disk.entries().len(), 8);
	let free = disk
		.legacy_free()
		.expect("ninth sector should be recognized");
	assert_eq!(free.map_entries, 8);
	let last = *disk.regions().last().unwrap();
	assert_eq!(
		(last.start, last.end(), last.role),
		(2 * GIB, 4 * GIB, Role::LegacyFree)
	);
}

#[test]
fn corrected_count_of_nine_lists_free_normally() {
	let mut img = arc_hybrid(4 * GIB, 2015, &[]);
	for i in 0..9 {
		img.sector(i + 1)[4..8].copy_from_slice(&9u32.to_be_bytes());
	}
	let disk = read(&mut img);
	assert_eq!(disk.format(), Format::ArcHybrid);
	assert_eq!(disk.entries().len(), 9);
	assert!(disk.legacy_free().is_none());
	assert_eq!(disk.regions().last().unwrap().role, Role::Free);
}

#[test]
fn trailing_record_that_does_not_end_at_whole_mib_is_ignored() {
	let mut img = arc_hybrid(4 * GIB, 2015, &[]);
	apm_entry(
		&mut img,
		8,
		8,
		2 * GIB as u32,
		2 * GIB as u32 + 1,
		"Extra",
		"Apple_Free",
	);
	let disk = read(&mut img);
	assert!(disk.legacy_free().is_none());
	assert_eq!(disk.regions().last().unwrap().role, Role::Unallocated);
}

#[test]
fn trailing_record_of_another_type_is_ignored() {
	let mut img = arc_hybrid(4 * GIB, 2015, &[]);
	img.sector(9)[48..58].copy_from_slice(b"Apple_HFS\0");
	let disk = read(&mut img);
	assert!(disk.legacy_free().is_none());
}

#[test]
fn hidden_mbr_restorable_from_backup() {
	let mut img = arc_hybrid(4 * GIB, 2015, &[]);
	img.sector(0)[0x1FE..].copy_from_slice(&[0x55, 0x55]);
	let disk = read(&mut img);
	assert_eq!(disk.format(), Format::HiddenMbr);
	assert_eq!(disk.backup_matches(), Some(false));
}

#[test]
fn broken_later_entry_is_damaged() {
	let mut img = arc_hybrid(4 * GIB, 2015, &[512]);
	img.sector(5)[0] = 0;
	assert_eq!(read(&mut img).format(), Format::DamagedApm { entry: 4 });
}

#[test]
fn count_mismatch_is_damaged() {
	let mut img = arc_hybrid(4 * GIB, 2015, &[512]);
	img.sector(3)[7] = 12;
	assert_eq!(read(&mut img).format(), Format::DamagedApm { entry: 2 });
}

#[test]
fn oversized_map_is_unsupported_not_partly_read() {
	let mut img = Image::blank(4 * GIB);
	apm_entry(&mut img, 0, 64, 1, 63, "Apple", "Apple_partition_map");
	let disk = read(&mut img);
	assert_eq!(
		disk.format(),
		Format::Unsupported(Unsupported::OversizedMap { declared: 64 })
	);
	assert!(disk.regions().is_empty());
}

#[test]
fn plain_apm_without_mbr() {
	let mut img = Image::blank(GIB);
	apm_entry(&mut img, 0, 3, 1, 63, "Apple", "Apple_partition_map");
	apm_entry(&mut img, 1, 3, 64, 1000, "Mac", "Apple_HFS");
	apm_entry(
		&mut img,
		2,
		3,
		1064,
		GIB as u32 - 1064,
		"Extra",
		"Apple_Free",
	);
	let disk = read(&mut img);
	assert_eq!(disk.format(), Format::Apm);
	assert_eq!(roles(&disk)[1], (64, 1000, Role::MacVolume));
	assert!(disk.backup().is_none());
}

#[test]
fn apm_plus_mbr_that_is_not_arc_is_unsupported() {
	let mut img = Image::blank(GIB);
	apm_entry(&mut img, 0, 2, 1, 63, "Apple", "Apple_partition_map");
	apm_entry(&mut img, 1, 2, 64, 1000, "Mac", "Apple_HFS");
	let s0 = img.sector(0);
	mbr_slot(s0, 0, 0, 0x0C, 2048, 4096);
	s0[0x1FE] = 0x55;
	s0[0x1FF] = 0xAA;
	assert_eq!(
		read(&mut img).format(),
		Format::Unsupported(Unsupported::ForeignHybrid)
	);
}

#[test]
fn plain_mbr_with_gaps() {
	let mut img = Image::blank(GIB);
	let s0 = img.sector(0);
	mbr_slot(s0, 1, 0, 0x07, 4096, 2048);
	mbr_slot(s0, 0, 0x80, 0x06, 2048, 1024);
	s0[0x1FE] = 0x55;
	s0[0x1FF] = 0xAA;
	let disk = read(&mut img);
	assert_eq!(disk.format(), Format::Mbr);
	assert_eq!(roles(&disk), [
		(0, 1, Role::PartitionMap),
		(1, 2047, Role::Unallocated),
		(2048, 1024, Role::Other),
		(3072, 1024, Role::Unallocated),
		(4096, 2048, Role::Nt),
		(6144, GIB - 6144, Role::Unallocated),
	]);
}

#[test]
fn unknown_data_in_sector_zero_is_unsupported() {
	let mut img = Image::blank(GIB);
	img.sector(0)[0] = 0xEB;
	assert_eq!(
		read(&mut img).format(),
		Format::Unsupported(Unsupported::Unknown)
	);
}

#[test]
fn raw_names_and_status_bytes_survive() {
	let mut img = arc_hybrid(4 * GIB, 2015, &[512]);
	img.sector(9)[16..48].copy_from_slice(&[0xFF; 32]);
	let disk = read(&mut img);
	assert_eq!(disk.entries()[8].name, [0xFF; 32]);
	assert_eq!(disk.entries()[8].status, 0x7F);
	assert_eq!(disk.raw_entry(8).unwrap()[16..48], [0xFF; 32]);
}
