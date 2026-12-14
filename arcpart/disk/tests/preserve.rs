// SPDX-License-Identifier: GPL-2.0-only
mod fixture;

use disk::{
	Disk,
	plan::{Range, Refused, preserve, preserve_limit},
};
use fixture::{Image, MIB, apm_entry, arc_hybrid};

fn read(mut image: Image) -> Disk {
	let mut disk = Disk::new();
	disk.read(&mut image).expect("fixture");
	disk
}

fn plain(start: u32, volumes: u32) -> Image {
	let capacity = start + 1001 * volumes;
	let mut image = Image::blank(capacity.into());
	let header = image.sector(0);
	header[..4].copy_from_slice(b"ER\x02\x00");
	header[4..8].copy_from_slice(&capacity.to_be_bytes());
	let count = 3 + volumes;
	apm_entry(&mut image, 0, count, 1, 63, "Apple", "Apple_partition_map");
	apm_entry(
		&mut image,
		1,
		count,
		64,
		128,
		"Macintosh",
		"Apple_Driver_ATA",
	);
	for i in 0..volumes {
		apm_entry(
			&mut image,
			2 + u64::from(i),
			count,
			start + i * 1001,
			1001,
			"Mac",
			"Apple_HFS",
		);
	}
	apm_entry(
		&mut image,
		u64::from(count - 1),
		count,
		192,
		start - 192,
		"Extra",
		"Apple_Free",
	);
	image
}

#[test]
fn use_only_the_leading_space() {
	let start = 100 * MIB + 3;
	let disk = read(plain(start, 2));
	assert_eq!(preserve_limit(&disk), Ok(67));
	let layout = preserve(&disk, 67).expect("fits");
	assert_eq!(&layout.as_slice()[8..], &[
		Range {
			start: 204800,
			count: 3
		},
		Range {
			start: 204803,
			count: 1001
		},
		Range {
			start: 205804,
			count: 1001
		},
	]);
	assert!(matches!(preserve(&disk, 68), Err(Refused::DoesNotFit)));
	assert_eq!(
		preserve_limit(&read(plain(34 * MIB - 1, 1))),
		Err(Refused::DoesNotFit)
	);
}

#[test]
fn preserve_exact_hybrid_extents_across_nt_replacement() {
	let disk = read(arc_hybrid(100 * u64::from(MIB), 50, &[17]));
	assert_eq!(preserve_limit(&disk), Ok(50));
	let layout = preserve(&disk, 49).expect("smaller NT");
	assert_eq!(&layout.as_slice()[8..], &[
		Range {
			start: 82 * 2048,
			count: 2048
		},
		Range {
			start: 83 * 2048,
			count: 17 * 2048 - 4
		},
		Range {
			start: 100 * 2048 - 4,
			count: 4
		},
	]);
	assert!(preserve(&disk, 51).is_err());
}

#[test]
fn refuse_overlap_holes_unknown_roles_and_stale_capacity() {
	for length in [0, 1000, 1002, u32::MAX] {
		let mut img = plain(100 * MIB, 2);
		img.sector(3)[12..16].copy_from_slice(&length.to_be_bytes());
		assert!(preserve(&read(img), 1).is_err());
	}
	let mut img = plain(100 * MIB, 2);
	img.sector(4)[48] = b'X';
	assert!(preserve(&read(img), 1).is_err());
	let mut img = plain(100 * MIB, 2);
	img.sector(3)[80..84].copy_from_slice(&1u32.to_be_bytes());
	assert!(preserve(&read(img), 1).is_err());
	let mut img = plain(100 * MIB, 2);
	img.capacity += 1;
	assert!(preserve(&read(img), 1).is_err());
	assert!(preserve(&read(arc_hybrid(100 * u64::from(MIB), 50, &[])), 1).is_err());
}

#[test]
fn free_record_must_fit_in_map() {
	let disk = read(plain(100 * MIB, 55));
	assert_eq!(preserve(&disk, 67).expect("last slot").len, 63);
	assert!(matches!(preserve(&disk, 66), Err(Refused::TooManyVolumes)));
}
