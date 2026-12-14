// SPDX-License-Identifier: GPL-2.0-only
//! The rules for putting a rendered screen onto ARC's framebuffer, kept free
//! of hardware access so the host tests can check them.

use crate::surface::{HEIGHT, WIDTH};

/// `FRAME_BUFFER` from inc/runtime.h, as ARC publishes it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Info {
	pub physical: u32,
	pub length: u32,
	pub width: u32,
	pub height: u32,
	pub stride: u32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Invalid {
	Empty,
	/// A row is narrower than `width` 32-bit pixels.
	Stride,
	/// `length` does not cover `stride * height`.
	Length,
	/// The last byte would wrap past 4 GiB.
	Overflow,
}

impl Info {
	/// Stage 1 sets 32 bpp, but row padding means stride/width cannot prove
	/// it, so only check that the numbers are self-consistent.
	pub fn validate(&self) -> Result<(), Invalid> {
		if self.width == 0 || self.height == 0 {
			return Err(Invalid::Empty);
		}
		let row = self.width.checked_mul(4).ok_or(Invalid::Overflow)?;
		if self.stride < row {
			return Err(Invalid::Stride);
		}
		let needed = self
			.stride
			.checked_mul(self.height)
			.ok_or(Invalid::Overflow)?;
		if self.length < needed {
			return Err(Invalid::Length);
		}
		self.physical
			.checked_add(needed - 1)
			.ok_or(Invalid::Overflow)?;
		Ok(())
	}

	/// The size to draw at: the whole framebuffer up to 1024x768. The
	/// Sawtooth's Rage 128 comes up at 640x480.
	#[must_use]
	pub fn screen_size(&self) -> (usize, usize) {
		(
			(self.width as usize).min(WIDTH),
			(self.height as usize).min(HEIGHT),
		)
	}

	/// Where firmware code reaches the framebuffer: `PciPhysToVirt` in
	/// arcunin/source/main.c. 0x8xxxxxxx sits behind a BAT at 0x6xxxxxxx,
	/// every other PCI address is mapped 1:1.
	#[must_use]
	pub fn virtual_base(&self) -> u32 {
		match self.physical & 0xF000_0000 {
			0x8000_0000 => (self.physical & 0x0FFF_FFFF) | 0x6000_0000,
			_ => self.physical,
		}
	}
}

/// Copies a screen of `info.screen_size()` onto the framebuffer, centered
/// when the framebuffer is bigger. `store(byte_offset, pixel)` does
/// the actual write so the caller decides how device memory is touched.
pub fn blit(screen: &[u32], info: &Info, mut store: impl FnMut(u32, u32)) {
	let (w, h) = info.screen_size();
	let left = (info.width as usize - w) / 2;
	let top = (info.height as usize - h) / 2;
	for row in 0..h {
		let src = &screen[row * w..][..w];
		let base = (top + row) * info.stride as usize + left * 4;
		for (col, &px) in src.iter().enumerate() {
			store((base + col * 4) as u32, px);
		}
	}
}

#[cfg(test)]
mod tests {
	extern crate std;

	use super::{Info, Invalid, blit};
	use crate::surface::{HEIGHT, WIDTH};
	use std::vec::Vec;

	fn info(width: u32, height: u32, stride: u32) -> Info {
		Info {
			physical: 0x8100_0000,
			length: stride * height,
			width,
			height,
			stride,
		}
	}

	#[test]
	fn mapping_follows_the_bat_rule() {
		assert_eq!(
			Info {
				physical: 0x8100_0000,
				..info(800, 600, 3200)
			}
			.virtual_base(),
			0x6100_0000
		);
		assert_eq!(
			Info {
				physical: 0x8FFF_F000,
				..info(800, 600, 3200)
			}
			.virtual_base(),
			0x6FFF_F000
		);
		assert_eq!(
			Info {
				physical: 0x9100_0000,
				..info(800, 600, 3200)
			}
			.virtual_base(),
			0x9100_0000
		);
	}

	#[test]
	fn validation_uses_stride_and_checked_math() {
		assert_eq!(info(800, 600, 3200).validate(), Ok(()));
		assert_eq!(info(800, 600, 4096).validate(), Ok(()));
		assert_eq!(info(800, 600, 3196).validate(), Err(Invalid::Stride));
		assert_eq!(
			Info {
				length: 3200 * 599,
				..info(800, 600, 3200)
			}
			.validate(),
			Err(Invalid::Length)
		);
		assert_eq!(
			Info {
				physical: 0xFFFF_0000,
				..info(800, 600, 3200)
			}
			.validate(),
			Err(Invalid::Overflow)
		);
		assert_eq!(
			Info {
				stride: u32::MAX,
				..info(800, 600, 3200)
			}
			.validate(),
			Err(Invalid::Overflow)
		);
	}

	#[test]
	fn native_modes_cover_every_pixel_and_skip_padding() {
		for (width, height, stride) in [(800, 600, 3200), (1024, 768, 4096), (1024, 768, 4352)] {
			let fb = info(width, height, stride);
			assert_eq!(fb.validate(), Ok(()));
			assert_eq!(fb.screen_size(), (width as usize, height as usize));
			let pixels: Vec<u32> = (0..width * height).collect();
			let mut count = 0;
			blit(&pixels, &fb, |offset, pixel| {
				assert_eq!(pixel, count);
				assert_eq!(offset, (count / width) * stride + (count % width) * 4);
				count += 1;
			});
			assert_eq!(count, width * height);
		}
	}

	#[test]
	fn padded_rows_and_centering() {
		let screen: Vec<u32> = (0..(WIDTH * HEIGHT) as u32).collect();
		let fb = info(1280, 1024, 5376);
		let mut writes = Vec::new();
		blit(&screen, &fb, |off, px| writes.push((off, px)));
		assert_eq!(writes.len(), WIDTH * HEIGHT);
		// first pixel lands 128 px right and 128 rows down
		assert_eq!(writes[0], (128 * 5376 + 128 * 4, 0));
		assert_eq!(writes[WIDTH], (129 * 5376 + 128 * 4, WIDTH as u32));
		assert!(writes.iter().all(|&(off, _)| off < fb.length));
	}

	#[test]
	fn sawtooth_640x480_with_padded_rows() {
		// what the Rage 128 reported through stage 1's ATI fallback
		let fb = Info {
			physical: 0x9400_8000,
			length: 1_474_560,
			width: 640,
			height: 480,
			stride: 3072,
		};
		assert_eq!(fb.validate(), Ok(()));
		assert_eq!(fb.screen_size(), (640, 480));
		let screen: Vec<u32> = (0..640 * 480).collect();
		let mut writes = Vec::new();
		blit(&screen, &fb, |off, px| writes.push((off, px)));
		assert_eq!(writes.len(), 640 * 480);
		assert_eq!(writes[0], (0, 0));
		assert_eq!(writes[640], (3072, 640));
		assert_eq!(
			*writes.last().unwrap(),
			(479 * 3072 + 639 * 4, 640 * 480 - 1)
		);
	}
}
