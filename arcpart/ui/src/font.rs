// SPDX-License-Identifier: GPL-2.0-only
//! Baked Liberation Sans (see build.rs and fonts/LICENSE-LiberationSans).

use crate::surface::Surface;

pub struct Glyph {
	ch: char,
	/// Pen advance in whole pixels.
	advance: i32,
	/// Bitmap left edge relative to the pen.
	x: i32,
	/// Bitmap top edge above the baseline.
	top: i32,
	w: usize,
	h: usize,
	offset: usize,
}

pub struct Face {
	pub ascent: i32,
	pub line_height: i32,
	glyphs: &'static [Glyph],
}

static ALPHA: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/glyphs.bin"));
include!(concat!(env!("OUT_DIR"), "/faces.rs"));

impl Face {
	fn glyph(&self, ch: char) -> &Glyph {
		// printable ASCII sits at the front in order, the few extras follow
		let ascii = (ch as usize).wrapping_sub(0x20);
		if ascii < 95 {
			return &self.glyphs[ascii];
		}
		self.glyphs[95..]
			.iter()
			.find(|g| g.ch == ch)
			.unwrap_or(&self.glyphs[usize::from(b'?' - 0x20)])
	}

	#[must_use]
	pub fn width(&self, text: &str) -> i32 {
		text.chars().map(|c| self.glyph(c).advance).sum()
	}

	/// Draws `text` with its baseline at `y`, returning the pen position.
	pub fn draw(&self, s: &mut Surface, text: &str, x: i32, y: i32, color: u32) -> i32 {
		text.chars().fold(x, |pen, c| {
			let g = self.glyph(c);
			let mask = &ALPHA[g.offset..g.offset + g.w * g.h];
			s.blend_mask(pen + g.x, y - g.top, g.w, mask, color);
			pen + g.advance
		})
	}

	/// Like `draw`, but cuts the text with "..." so it ends before `max_x`.
	pub fn draw_clipped(
		&self,
		s: &mut Surface,
		text: &str,
		x: i32,
		y: i32,
		max_x: i32,
		color: u32,
	) {
		if x + self.width(text) <= max_x {
			self.draw(s, text, x, y, color);
			return;
		}
		let budget = max_x - x - self.width("...");
		let mut used = 0;
		let cut = text
			.char_indices()
			.find(|&(_, c)| {
				used += self.glyph(c).advance;
				used > budget
			})
			.map_or(text.len(), |(i, _)| i);
		let pen = self.draw(s, &text[..cut], x, y, color);
		self.draw(s, "...", pen, y, color);
	}

	/// Right-aligns `text` so it ends at `right`.
	pub fn draw_right(&self, s: &mut Surface, text: &str, right: i32, y: i32, color: u32) {
		self.draw(s, text, right - self.width(text), y, color);
	}

	/// Centers `text` on `center_x`.
	pub fn draw_centered(&self, s: &mut Surface, text: &str, center_x: i32, y: i32, color: u32) {
		self.draw(s, text, center_x - self.width(text) / 2, y, color);
	}
}

impl Surface<'_> {
	#[must_use]
	pub fn bold(&self) -> &'static Face {
		if self.xga() { &XGA_BOLD } else { &BOLD }
	}
	#[must_use]
	pub fn regular(&self) -> &'static Face {
		if self.xga() { &XGA_REGULAR } else { &REGULAR }
	}
	#[must_use]
	pub fn small(&self) -> &'static Face {
		if self.xga() { &XGA_SMALL } else { &SMALL }
	}
	#[must_use]
	pub fn small_bold(&self) -> &'static Face {
		if self.xga() {
			&XGA_SMALL_BOLD
		} else {
			&SMALL_BOLD
		}
	}
}
