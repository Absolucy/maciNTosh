// SPDX-License-Identifier: GPL-2.0-only
//! Disk images as a sector source. Opened read-only, always.

use color_eyre::eyre::{Result, WrapErr};
use disk::{ReadError, Sector, SectorSource};
use std::{fs::File, os::unix::fs::FileExt, path::Path};

pub struct ImageFile {
	file: File,
	sectors: u64,
}

impl ImageFile {
	pub fn open(path: &Path) -> Result<Self> {
		let file =
			File::open(path).wrap_err_with(|| format!("failed to open {}", path.display()))?;
		let len = file.metadata()?.len();
		Ok(Self {
			file,
			sectors: len / 512,
		})
	}
}

impl SectorSource for ImageFile {
	fn sector_count(&self) -> u64 {
		self.sectors
	}

	fn read(&mut self, lba: u64, buf: &mut Sector) -> Result<(), ReadError> {
		let offset = lba.checked_mul(512).ok_or(ReadError { lba, code: 0 })?;
		self.file.read_exact_at(buf, offset).map_err(|e| ReadError {
			lba,
			code: e.raw_os_error().unwrap_or(0) as u32,
		})
	}
}

#[cfg(test)]
mod tests {
	use super::*;

	#[test]
	fn read_beyond_four_gib_without_wrapping() -> Result<()> {
		let path = std::env::temp_dir().join(format!("arcpart-high-{}.raw", std::process::id()));
		let file = File::create_new(&path)?;
		let lba = (1_u64 << 32) / 512 + 2;
		file.write_all_at(&[0x5a; 512], lba * 512)?;
		let mut image = ImageFile::open(&path)?;
		std::fs::remove_file(path)?;
		let mut buf = [0; 512];
		image.read(lba, &mut buf).expect("high sector");
		assert_eq!(buf, [0x5a; 512]);
		image.read(2, &mut buf).expect("low sector");
		assert_eq!(buf, [0; 512]);
		assert!(image.read(u64::MAX, &mut buf).is_err());
		Ok(())
	}
}
