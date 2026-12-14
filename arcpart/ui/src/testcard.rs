// SPDX-License-Identifier: GPL-2.0-only
//! A test card for checking a real framebuffer: edge ticks to count what the
//! monitor cuts off, pure color bars and a gray ramp to spot channel swaps
//! and gamma, and the framebuffer numbers ARC reported.

use crate::{
	framebuffer::Info,
	surface::{Surface, rgb},
	text,
	theme::{self, role_color},
};
use disk::Role;

const WHITE: u32 = rgb(0xff, 0xff, 0xff);
const BLACK: u32 = rgb(0, 0, 0);

pub fn render(fb: Option<&Info>, s: &mut Surface) {
	let (w, h) = (s.width as i32, s.height as i32);
	let roomy = h >= 600;
	s.fill(0, 0, w, h, BLACK);
	edge_ticks(s, w, h);

	let x = if roomy { 60 } else { 30 };
	let cell = (w - 2 * x) / 8;
	let swatch_h = if s.xga() {
		110
	} else if roomy {
		60
	} else {
		40
	};
	let mut y = if roomy { 50 } else { 36 };
	s.bold().draw(s, "arcpart test card", x, y, WHITE);
	y += 22;
	let line = match fb {
		Some(fb) => text!(
			120,
			"framebuffer 0x{:08X}  {} x {}  stride {}  length {}",
			fb.physical,
			fb.width,
			fb.height,
			fb.stride,
			fb.length
		),
		None => text!(120, "framebuffer: no numbers from ARC"),
	};
	s.regular().draw(s, line.as_str(), x, y, WHITE);
	y += 20;
	if let Some(fb) = fb {
		let place = text!(
			80,
			"this {w} x {h} screen starts at {}, {}",
			(fb.width as i32 - w) / 2,
			(fb.height as i32 - h) / 2
		);
		s.regular().draw(s, place.as_str(), x, y, WHITE);
	}
	y += 20;
	s.small().draw(
		s,
		"Ticks every 10 px, long ones every 50.",
		x,
		y,
		theme::TEXT_DIM,
	);
	y += 16;

	let bars = [
		("white", WHITE),
		("red", rgb(0xff, 0, 0)),
		("green", rgb(0, 0xff, 0)),
		("blue", rgb(0, 0, 0xff)),
		("cyan", rgb(0, 0xff, 0xff)),
		("magenta", rgb(0xff, 0, 0xff)),
		("yellow", rgb(0xff, 0xff, 0)),
		("black", BLACK),
	];
	y = strip(s, x, y, cell, swatch_h, &bars) + 10;

	// 16 grays from black to white
	let step = cell / 2;
	for i in 0..16 {
		let v = (i * 17) as u8;
		s.fill(x + i * step, y, step, swatch_h - 10, rgb(v, v, v));
	}
	y += swatch_h - 10 + 18;
	s.small().draw(s, "0x00", x, y, WHITE);
	s.small().draw_right(s, "0xFF", x + 16 * step, y, WHITE);
	y += 10;

	let palette = [
		("window", theme::WINDOW),
		("panel", theme::PANEL),
		("row", theme::ROW_ACTIVE),
		("NT", role_color(Role::Nt)),
		("ARC", role_color(Role::ArcSystem)),
		("Mac", role_color(Role::MacVolume)),
		("text", theme::TEXT),
		("title", theme::TITLE),
	];
	strip(s, x, y, cell, swatch_h, &palette);
	s.small().draw(
		s,
		"T or Esc returns to the viewer",
		x,
		h - 24,
		theme::TEXT_DIM,
	);
}

/// Eight labeled swatches with their hex values underneath; returns the
/// y just below the labels.
fn strip(s: &mut Surface, x0: i32, y: i32, cell: i32, height: i32, items: &[(&str, u32)]) -> i32 {
	for (i, &(name, color)) in items.iter().enumerate() {
		let x = x0 + i as i32 * cell;
		s.fill(x, y, cell, height, color);
		s.outline(x, y, cell, height, rgb(0x40, 0x40, 0x40));
		s.small().draw(s, name, x + 4, y + height + 16, WHITE);
		s.small().draw(
			s,
			text!(8, "{color:06X}").as_str(),
			x + 4,
			y + height + 32,
			theme::TEXT_DIM,
		);
	}
	y + height + 36
}

fn edge_ticks(s: &mut Surface, w: i32, h: i32) {
	s.outline(0, 0, w, h, WHITE);
	for x in (0..w).step_by(10) {
		let len = if x % 50 == 0 { 14 } else { 6 };
		s.fill(x, 0, 1, len, WHITE);
		s.fill(x, h - len, 1, len, WHITE);
	}
	for y in (0..h).step_by(10) {
		let len = if y % 50 == 0 { 14 } else { 6 };
		s.fill(0, y, len, 1, WHITE);
		s.fill(w - len, y, len, 1, WHITE);
	}
}
