// SPDX-License-Identifier: GPL-2.0-only
//! A 0x00RRGGBB pixel buffer, the same layout ARC's console writes.

pub const WIDTH: usize = 1024;
pub const HEIGHT: usize = 768;

/// Packs a color the way ARC's console and the framebuffer expect: 0x00RRGGBB.
#[must_use]
pub const fn rgb(r: u8, g: u8, b: u8) -> u32 {
	(r as u32) << 16 | (g as u32) << 8 | b as u32
}

pub struct Surface<'a> {
	pub pixels: &'a mut [u32],
	pub width: usize,
	pub height: usize,
}

impl<'a> Surface<'a> {
	/// A `width` x `height` screen in the front of `pixels`, rows packed with
	/// no padding. At most `WIDTH` x `HEIGHT`, the size of the static buffer.
	pub fn new(pixels: &'a mut [u32], width: usize, height: usize) -> Self {
		assert!(width <= WIDTH && height <= HEIGHT && pixels.len() >= width * height);
		Self {
			pixels: &mut pixels[..width * height],
			width,
			height,
		}
	}

	/// Native XGA layout. Smaller modes retain their original font metrics.
	#[must_use]
	pub fn xga(&self) -> bool {
		self.width >= 1024 && self.height >= 768
	}

	/// Clips a rectangle to the surface, returning (x0, y0, x1, y1).
	fn clip(&self, x: i32, y: i32, w: i32, h: i32) -> Option<(usize, usize, usize, usize)> {
		let x0 = x.max(0) as usize;
		let y0 = y.max(0) as usize;
		let x1 = (x.saturating_add(w)).clamp(0, self.width as i32) as usize;
		let y1 = (y.saturating_add(h)).clamp(0, self.height as i32) as usize;
		(x0 < x1 && y0 < y1).then_some((x0, y0, x1, y1))
	}

	pub fn fill(&mut self, x: i32, y: i32, w: i32, h: i32, color: u32) {
		let Some((x0, y0, x1, y1)) = self.clip(x, y, w, h) else {
			return;
		};
		for row in y0..y1 {
			self.pixels[row * self.width + x0..row * self.width + x1].fill(color);
		}
	}

	/// Raised (or, with the colors swapped, sunken) edge: light top-left,
	/// dark bottom-right, like the mockup's inset box shadows.
	pub fn bevel(&mut self, x: i32, y: i32, w: i32, h: i32, light: u32, dark: u32) {
		self.fill(x, y, w, 1, light);
		self.fill(x, y, 1, h, light);
		self.fill(x, y + h - 1, w, 1, dark);
		self.fill(x + w - 1, y, 1, h, dark);
	}

	pub fn outline(&mut self, x: i32, y: i32, w: i32, h: i32, color: u32) {
		self.bevel(x, y, w, h, color, color);
	}

	/// Diagonal stripes for free space, period 5 like the mockup.
	pub fn hatch(&mut self, x: i32, y: i32, w: i32, h: i32, base: u32, stripe: u32) {
		let Some((x0, y0, x1, y1)) = self.clip(x, y, w, h) else {
			return;
		};
		for row in y0..y1 {
			for col in x0..x1 {
				let on = (col + row) % 5 >= 3;
				self.pixels[row * self.width + col] = if on { stripe } else { base };
			}
		}
	}

	/// Blends a `w`-wide alpha mask in `color` with its top-left at (x, y).
	pub fn blend_mask(&mut self, x: i32, y: i32, w: usize, mask: &[u8], color: u32) {
		if w == 0 {
			return;
		}
		for (r, row) in mask.chunks_exact(w).enumerate() {
			let py = y + r as i32;
			if py < 0 || py >= self.height as i32 {
				continue;
			}
			for (c, &a) in row.iter().enumerate() {
				let px = x + c as i32;
				if a == 0 || px < 0 || px >= self.width as i32 {
					continue;
				}
				let i = py as usize * self.width + px as usize;
				self.pixels[i] = mix(self.pixels[i], color, a);
			}
		}
	}
}

/// `bg` toward `fg` by `a`/255 per channel.
#[must_use]
pub fn mix(bg: u32, fg: u32, a: u8) -> u32 {
	let a = u32::from(a);
	let channel = |shift: u32| {
		let b = (bg >> shift) & 0xFF;
		let f = (fg >> shift) & 0xFF;
		((f * a + b * (255 - a) + 127) / 255) << shift
	};
	channel(16) | channel(8) | channel(0)
}
