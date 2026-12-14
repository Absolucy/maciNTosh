// SPDX-License-Identifier: GPL-2.0-only
//! Geometry for the XGA, 800x600 and compact viewer layouts.

use crate::surface::Surface;

pub struct Layout {
	pub w: i32,
	pub h: i32,
	pub margin: i32,
	pub bar_y: i32,
	pub bar_h: i32,
	pub split_y: i32,
	pub split_h: i32,
	pub list_w: i32,
	pub details_x: i32,
	pub details_w: i32,
	pub footer_y: i32,
	pub col_type: i32,
	pub col_format: i32,
}

impl Layout {
	#[must_use]
	pub fn of(s: &Surface) -> Self {
		let (w, h) = (s.width as i32, s.height as i32);
		let (margin, bar_y, bar_h, details_w, col_type, col_format) = if s.xga() {
			(16, 100, 82, 306, 296, 492)
		} else if w >= 800 {
			(12, 92, 65, 232, 210, 372)
		} else {
			(8, 88, 52, 196, 156, 300)
		};
		let split_y = bar_y + bar_h + 11;
		let footer_y = h - if w >= 800 { 80 } else { 56 };
		let list_w = w - 2 * margin - details_w - 10;
		Self {
			w,
			h,
			margin,
			bar_y,
			bar_h,
			split_y,
			split_h: footer_y - 14 - split_y,
			list_w,
			details_x: margin + list_w + 10,
			details_w,
			footer_y,
			col_type,
			col_format,
		}
	}

	/// Inner width between the side margins.
	#[must_use]
	pub fn inner(&self) -> i32 {
		self.w - 2 * self.margin
	}
}
