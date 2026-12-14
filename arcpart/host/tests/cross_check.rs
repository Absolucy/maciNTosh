// SPDX-License-Identifier: GPL-2.0-only
//! arcpart's parser against part-tables 0.2.0, an independent implementation,
//! for every field both of them represent.

use disk::{Disk, ReadError, Sector, SectorSource, trim_name};
use part_tables::{apm::Apm, mbr::Mbr};
use std::{fs::File, os::unix::fs::FileExt, path::Path, process::Command};

struct ImageFile(File, u64);

impl SectorSource for ImageFile {
	fn sector_count(&self) -> u64 {
		self.1
	}

	fn read(&mut self, lba: u64, buf: &mut Sector) -> Result<(), ReadError> {
		self.0
			.read_exact_at(buf, lba * 512)
			.map_err(|_| ReadError { lba, code: 0 })
	}
}

fn compare(path: &Path) {
	let file = File::open(path).expect("image");
	let sectors = file.metadata().expect("metadata").len() / 512;
	let mut disk = Box::new(Disk::new());
	disk.read(&mut ImageFile(file, sectors))
		.expect("arcpart read");
	let mut file = File::open(path).expect("image");
	let theirs = Apm::parse(&mut file).expect("part-tables APM");
	let ddt = disk.ddt();
	assert_eq!(
		(
			ddt.signature,
			ddt.block_size,
			ddt.block_count,
			ddt.driver_count
		),
		(
			theirs.ddr.signature,
			theirs.ddr.block_size,
			theirs.ddr.block_count,
			theirs.ddr.driver_count
		)
	);
	assert_eq!(
		disk.entries().len(),
		theirs.entries.len(),
		"{}",
		path.display()
	);
	for (ours, theirs) in disk.entries().iter().zip(&theirs.entries) {
		assert_eq!(
			(
				ours.map_entries,
				ours.start,
				ours.count,
				ours.data_count,
				ours.status
			),
			(
				theirs.map_entries,
				theirs.start_block,
				theirs.block_count,
				theirs.data_count,
				theirs.status
			)
		);
		assert_eq!(trim_name(&ours.name), theirs.name.as_bytes());
		assert_eq!(trim_name(&ours.kind), theirs.partition_type.as_bytes());
	}
	// both must agree on whether there is an MBR at all
	let Ok(mbr) = Mbr::parse(disk.sector0()) else {
		assert!(!disk.mbr().is_valid(), "{}", path.display());
		return;
	};
	assert!(disk.mbr().is_valid());
	assert_eq!(disk.mbr().disk_signature, mbr.disk_signature);
	for (ours, theirs) in disk.mbr().slots.iter().zip(&mbr.entries) {
		assert_eq!(
			(ours.kind, ours.start, ours.count),
			(
				theirs.partition_type,
				theirs.start_lba,
				theirs.total_sectors
			)
		);
	}
}

fn make_hybrid(dir: &Path, name: &str, args: &[&str]) -> std::path::PathBuf {
	let out = dir.join(name);
	let script = Path::new(env!("CARGO_MANIFEST_DIR")).join("../tools/make_hybrid.py");
	let status = Command::new("python3")
		.arg("-I")
		.arg(script)
		.arg(&out)
		.args(args)
		.status()
		.expect("python3");
	assert!(status.success());
	out
}

#[test]
fn generated_hybrids_agree() {
	let dir = Path::new(env!("CARGO_TARGET_TMPDIR"));
	compare(&make_hybrid(dir, "mac6g.raw", &[
		"6144", "2049", "512", "1024",
	]));
	compare(&make_hybrid(dir, "legacy1g.raw", &["1024", "512"]));
	compare(&make_hybrid(dir, "exact3g.raw", &["3072", "2015", "1024"]));
}

#[test]
#[ignore = "needs the local release images in ~/Documents/maciNTosh-releases/local"]
fn reference_images_agree() {
	let dir = Path::new(env!("HOME")).join("Documents/maciNTosh-releases/local");
	for name in ["nt4disk-clean.img", "nt4disk.img", "nt_arcfw_mac99_usb.img"] {
		compare(&dir.join(name));
	}
}
