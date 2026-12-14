// SPDX-License-Identifier: GPL-2.0-only
//! Raw map view: the driver descriptor, all four MBR slots and every APM
//! entry exactly as stored, numbers unrounded.

use super::layout::Layout;
use crate::{surface::Surface, text, text::Text, theme};
use disk::{Disk, MAX_APM_ENTRIES, apm::Entry, mbr, trim_name};

/// Scrolling stops once the last entry is on screen; this only caps the key
/// repeat.
pub const MAX_SCROLL: usize = MAX_APM_ENTRIES;
/// Column positions designed for the 756 px inner width at 800x600.
const MBR_COLS: [i32; 6] = [0, 50, 120, 190, 300, 410];
const APM_COLS: [i32; 6] = [0, 36, 120, 200, 380, 630];
const DESIGN_INNER: i32 = 756;

struct Area {
	x: i32,
	w: i32,
}

pub fn render(disk: &Disk, scroll: usize, s: &mut Surface) {
	let l = Layout::of(s);
	let (x, y0, w) = (l.margin, l.bar_y, l.inner());
	let h = l.footer_y - 14 - y0;
	s.fill(x, y0, w, h, theme::PANEL);
	s.bevel(
		x - 1,
		y0 - 1,
		w + 2,
		h + 2,
		theme::PANEL_DARK,
		theme::PANEL_LIGHT,
	);
	let area = Area { x, w };
	let mut y = y0 + 20;
	let spacing = if s.xga() { 24 } else { 19 };
	let ddt = disk.ddt();
	let line = text!(
		120,
		"Driver descriptor: signature 0x{:04X}  block size {}  blocks {}  drivers {}",
		ddt.signature,
		ddt.block_size,
		ddt.block_count,
		ddt.driver_count
	);
	s.small()
		.draw_clipped(s, line.as_str(), x + 10, y, x + w - 10, theme::TEXT);
	y += spacing + 6;

	let m = disk.mbr();
	let head = text!(
		80,
		"MBR  signature 0x{:04X}  disk 0x{:08X}",
		m.boot_signature,
		m.disk_signature
	);
	s.small_bold()
		.draw(s, head.as_str(), x + 10, y, theme::TITLE);
	if let Some(same) = disk.backup_matches() {
		let (label, color) = match same {
			true => ("backup matches", theme::ACCENT),
			false => ("backup differs", theme::WARN_TEXT),
		};
		s.small().draw_right(s, label, x + w - 10, y, color);
	}
	y += spacing;
	columns(
		&area,
		s,
		y,
		&["Slot", "Active", "Type", "Start", "Count", "Guess"],
		&MBR_COLS,
	);
	for (i, slot) in m.slots.iter().enumerate() {
		y += spacing;
		let cells: [Text<24>; 6] = [
			text!(24, "{}", i + 1),
			text!(24, "0x{:02X}", slot.active),
			text!(24, "0x{:02X}", slot.kind),
			text!(24, "{}", slot.start),
			text!(24, "{}", slot.count),
			text!(24, "{}", mbr::type_name(slot.kind)),
		];
		row(&area, s, y, &cells, &MBR_COLS);
	}
	y += spacing + 8;

	let entries = disk.entries();
	let head = text!(64, "Apple partition map  {} entries", entries.len());
	s.small_bold()
		.draw(s, head.as_str(), x + 10, y, theme::TITLE);
	y += spacing;
	columns(
		&area,
		s,
		y,
		&["#", "Start", "Count", "Type", "Name", "Status"],
		&APM_COLS,
	);
	let lines = ((y0 + h - 8 - y) / spacing).max(1) as usize;
	let legacy = disk.legacy_free().map(|e| (MAX_APM_ENTRIES, e));
	let total = entries.len() + usize::from(legacy.is_some());
	let first = scroll.min(total.saturating_sub(lines));
	let all = entries.iter().enumerate().chain(legacy);
	for (i, e) in all.skip(first).take(lines) {
		y += spacing;
		row(&area, s, y, &entry_cells(i, e, entries.len()), &APM_COLS);
	}
}

fn scaled(area: &Area, cx: i32) -> i32 {
	area.x + 10 + cx * (area.w - 20) / DESIGN_INNER
}

fn columns(area: &Area, s: &mut Surface, y: i32, names: &[&str], cols: &[i32]) {
	for (name, &cx) in names.iter().zip(cols) {
		s.small_bold()
			.draw(s, name, scaled(area, cx), y, theme::TEXT_KEYS);
	}
}

fn row<const N: usize>(area: &Area, s: &mut Surface, y: i32, cells: &[Text<N>], cols: &[i32]) {
	for (i, (cell, &cx)) in cells.iter().zip(cols).enumerate() {
		let max = cols
			.get(i + 1)
			.map_or(area.x + area.w - 10, |&next| scaled(area, next) - 8);
		s.small()
			.draw_clipped(s, cell.as_str(), scaled(area, cx), y, max, theme::TEXT);
	}
}

fn entry_cells(i: usize, e: &Entry, listed: usize) -> [Text<40>; 6] {
	let mut kind = Text::new();
	kind.push_name(trim_name(&e.kind));
	let mut name = Text::new();
	name.push_name(trim_name(&e.name));
	// the legacy record is shown under its real sector number
	let number = match i == MAX_APM_ENTRIES {
		true => text!(40, "{}*", listed + 1),
		false => text!(40, "{}", i + 1),
	};
	[
		number,
		text!(40, "{}", e.start),
		text!(40, "{}", e.count),
		kind,
		name,
		text!(40, "0x{:08X}", e.status),
	]
}
