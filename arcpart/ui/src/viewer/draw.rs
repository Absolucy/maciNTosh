// SPDX-License-Identifier: GPL-2.0-only
//! Main viewer screen, laid out after mockups/arcpart-editor.png and scaled
//! down by `Layout` for smaller screens.

use super::{
	Shown,
	layout::Layout,
	rows::{self, Row, Rows},
};
use crate::{
	surface::{Surface, mix},
	text,
	text::{grouped, size},
	theme::{self, is_free, role_color},
};
use disk::{Disk, Format, ReadError, Role, Unsupported, apm::Entry, hybrid, trim_name};

const CAP_H: i32 = 30;

/// Window, title, disk header and key hints: everything but the content.
pub fn frame(shown: &Shown, s: &mut Surface, raw: bool) {
	let l = Layout::of(s);
	window(&l, s, "arcpart · Partition Viewer");
	header(&l, shown, s);
	footer(&l, s, raw);
}

pub(super) fn window(l: &Layout, s: &mut Surface, label: &str) {
	s.fill(0, 0, l.w, l.h, theme::WINDOW);
	s.bevel(0, 0, l.w, l.h, theme::WINDOW_LIGHT, theme::WINDOW_DARK);
	s.bevel(
		1,
		1,
		l.w - 2,
		l.h - 2,
		theme::WINDOW_LIGHT,
		theme::WINDOW_DARK,
	);
	let center = l.w / 2;
	let half = s.bold().width(label) / 2;
	let (left, right) = (center - half - 28, center + half + 28);
	for y in 0..16 {
		let color = match y % 4 {
			0 => theme::TITLE_STRIPE_DARK,
			1 => theme::TITLE_STRIPE_LIGHT,
			_ => continue,
		};
		s.fill(l.margin, 8 + y, left - l.margin, 1, color);
		s.fill(right, 8 + y, l.w - l.margin - right, 1, color);
	}
	for x in [left + 6, right - 18] {
		s.fill(x, 10, 12, 12, theme::CAP);
		s.bevel(x, 10, 12, 12, theme::CAP_LIGHT, theme::CAP_DARK);
	}
	s.bold().draw_centered(s, label, center, 22, theme::TITLE);
	s.fill(l.margin, 30, l.inner(), 1, theme::HEADER_RULE_DARK);
	s.fill(l.margin, 31, l.inner(), 1, theme::HEADER_RULE_LIGHT);
}

fn header(l: &Layout, shown: &Shown, s: &mut Surface) {
	// a plain drive glyph, not the mockup's icon
	let m = l.margin;
	s.fill(m + 2, 44, 40, 28, theme::TEXT_DIM);
	s.bevel(m + 2, 44, 40, 28, theme::WHITE, theme::PANEL_LIGHT);
	s.fill(m + 8, 62, 28, 3, theme::PANEL_LIGHT);
	s.fill(m + 32, 50, 4, 4, theme::ACCENT);

	let x = m + 56;
	let pen = s.bold().draw(s, shown.name, x, 54, theme::WHITE);
	let position = text!(16, "{} of {}", shown.index + 1, shown.count);
	s.small()
		.draw(s, position.as_str(), pen + 12, 54, theme::TEXT_DIM);
	let line = match shown.disk {
		Ok(d) => text!(96, "{} \u{B7} {}", shown.detail, format_name(d.format())),
		Err(_) => text!(96, "{}", shown.detail),
	};
	let right = l.w - m;
	s.regular()
		.draw_clipped(s, line.as_str(), x, 74, right - 130, theme::TEXT_DIM);

	let Ok(disk) = shown.disk else {
		return;
	};
	s.bold().draw_right(
		s,
		size(disk.capacity(), 2).as_str(),
		right,
		54,
		theme::WHITE,
	);
	let free: u64 = disk
		.regions()
		.iter()
		.filter(|r| is_free(r.role))
		.map(|r| r.count)
		.sum();
	let free = match free {
		0 => text!(24, "No free space"),
		n => text!(24, "{} free", size(n, 1).as_str()),
	};
	s.regular()
		.draw_right(s, free.as_str(), right, 74, theme::ACCENT);
}

fn format_name(f: Format) -> &'static str {
	match f {
		Format::Empty => "Empty disk",
		Format::Mbr => "MBR",
		Format::Apm => "Apple partition map",
		Format::ArcHybrid => "ARC hybrid",
		Format::HiddenMbr => "ARC hybrid, MBR hidden",
		Format::DamagedApm { .. } => "Damaged map",
		Format::Unsupported(_) => "Unsupported",
	}
}

fn footer(l: &Layout, s: &mut Surface, raw: bool) {
	s.fill(l.margin, l.footer_y, l.inner(), 1, theme::HEADER_RULE_DARK);
	s.fill(l.margin, l.footer_y + 1, l.inner(), 1, theme::RULE);
	let hints: &[(&str, &str)] = match raw {
		true => &[
			("\u{2191}\u{2193}", "Scroll"),
			("M", "Partitions"),
			("Tab", "Disk"),
			("Esc", "Back"),
		],
		false => &[
			("\u{2191}\u{2193}", "Select"),
			("Enter", "Expand"),
			("M", "Maps"),
			("P", "Keep Mac"),
			("L", "Replace"),
			("T", "Test"),
			("Tab", "Disk"),
			("Esc", "Exit"),
		],
	};
	let y = l.footer_y + (l.h - l.footer_y) / 2 + 6;
	let gap = if l.w >= 800 { 14 } else { 7 };
	hints.iter().fold(l.margin + 2, |x, (key, what)| {
		let pen = s.small_bold().draw(s, key, x, y, theme::TEXT_BRIGHT);
		s.small().draw(s, what, pen + 6, y, theme::TEXT_KEYS) + gap
	});
	s.small()
		.draw_right(s, "Read only", l.w - l.margin, y, theme::TEXT_KEYS);
}

pub(super) fn panel(s: &mut Surface, x: i32, y: i32, w: i32, h: i32) {
	s.fill(x, y, w, h, theme::PANEL);
	s.bevel(
		x - 1,
		y - 1,
		w + 2,
		h + 2,
		theme::PANEL_DARK,
		theme::PANEL_LIGHT,
	);
}

pub(super) fn cap(s: &mut Surface, x: i32, y: i32, w: i32) {
	s.fill(x, y, w, CAP_H, theme::CAP);
	s.bevel(x, y, w, CAP_H, theme::CAP_LIGHT, theme::CAP_DARK);
}

pub fn bar(disk: &Disk, rows: &Rows, selected: usize, s: &mut Surface) {
	let l = Layout::of(s);
	panel(s, l.margin, l.bar_y, l.inner(), l.bar_h);
	let (x0, y, h) = (l.margin + 3, l.bar_y + 3, l.bar_h - 6);
	let width = l.inner() - 6;
	let min_w = 8;
	let total: u64 = rows.iter().map(|r| r.sectors()).sum::<u64>().max(1);
	let spare = i64::from(width - min_w * rows.len() as i32).max(0);
	let mut x = x0;
	let mut used: u64 = 0;
	for (i, row) in rows.iter().enumerate() {
		used += row.sectors();
		// place each edge from the running total so rounding never drifts
		let edge = x0 + min_w * (i as i32 + 1) + (spare * used as i64 / total as i64) as i32;
		let w = match i + 1 == rows.len() {
			true => x0 + width - x,
			false => edge - x,
		};
		segment(disk, &row, i == selected, (x, y, w, h), s);
		x += w;
	}
}

fn segment(
	disk: &Disk,
	row: &Row,
	active: bool,
	(x, y, w, h): (i32, i32, i32, i32),
	s: &mut Surface,
) {
	let role = row.role();
	let text_color = match is_free(role) {
		true => {
			s.hatch(x, y, w, h, theme::FREE_BASE, theme::FREE_STRIPE);
			theme::FREE_TEXT
		}
		false => {
			let c = role_color(role);
			s.fill(x, y, w, h, c);
			s.bevel(x, y, w, h, mix(c, theme::WHITE, 100), mix(c, 0, 50));
			theme::BAR_TEXT
		}
	};
	s.fill(x + w - 1, y, 1, h, theme::SEGMENT_EDGE);
	if active {
		s.outline(x, y, w, h, theme::SEGMENT_ACTIVE);
		s.outline(x + 1, y + 1, w - 2, h - 2, theme::SEGMENT_ACTIVE);
		s.outline(x + 2, y + 2, w - 4, h - 4, theme::SEGMENT_ACTIVE_RIM);
	}
	let name = rows::name(disk, row);
	let sz = size(row.sectors(), 2);
	let fits = s
		.small_bold()
		.width(name.as_str())
		.max(s.small().width(sz.as_str()))
		+ 8
		<= w;
	if fits {
		// two lines centered in the segment, whatever its height
		let mid = y + h / 2;
		s.small_bold()
			.draw_centered(s, name.as_str(), x + w / 2, mid - 3, text_color);
		s.small()
			.draw_centered(s, sz.as_str(), x + w / 2, mid + 15, text_color);
	}
}

pub(super) fn swatch(s: &mut Surface, role: Role, x: i32, y: i32) {
	match is_free(role) {
		true => s.hatch(x, y, 14, 14, theme::FREE_BASE, theme::ACCENT),
		false => s.fill(x, y, 14, 14, role_color(role)),
	}
	s.outline(x - 1, y - 1, 16, 16, theme::SWATCH_EDGE);
}

pub fn list(disk: &Disk, rows: &Rows, selected: usize, only_disk: bool, s: &mut Surface) {
	let l = Layout::of(s);
	let (x, y, w) = (l.margin, l.split_y, l.list_w);
	panel(s, x, y, w, l.split_h);
	cap(s, x, y, w);
	let head_y = y + 20;
	s.small_bold()
		.draw(s, "Name", x + 8, head_y, theme::TEXT_BRIGHT);
	s.small_bold()
		.draw(s, "Type", x + l.col_type, head_y, theme::TEXT_BRIGHT);
	s.small_bold()
		.draw(s, "Format", x + l.col_format, head_y, theme::TEXT_BRIGHT);
	s.small_bold()
		.draw_right(s, "Size", x + w - 8, head_y, theme::TEXT_BRIGHT);

	let note = format_note(disk);
	if let Some(note) = &note {
		warn(s, note.as_str(), x + 8, y + CAP_H + 8, w - 16);
		if rows.is_empty() {
			return;
		}
	}
	let row_h = if s.xga() { 38 } else { 32 };
	let first_y = y + CAP_H + if note.is_some() { 40 } else { 0 };
	let fit = ((y + l.split_h - first_y) / row_h).max(1) as usize;
	let top = selected.saturating_sub(fit - 1);
	for (n, (i, row)) in rows.iter().enumerate().skip(top).take(fit).enumerate() {
		let ry = first_y + n as i32 * row_h;
		let active = i == selected;
		if active {
			s.fill(x, ry, w, row_h, theme::ROW_ACTIVE);
			s.fill(x, ry, 3, row_h, theme::ROW_MARK);
		} else if i % 2 == 1 {
			s.fill(x, ry, w, row_h, theme::ROW_ALT);
		}
		let fg = if active {
			theme::ACTIVE_TEXT
		} else {
			theme::TEXT
		};
		let base = ry + row_h / 2 + 5;
		swatch(s, row.role(), x + 9, base - 12);
		let name = rows::name(disk, &row);
		let tag = rows::nt_volume(disk, &row, only_disk).map(|(tag, _)| tag);
		let name_max = x + l.col_type - 10 - tag.map_or(0, |t| s.small().width(t) + 14);
		s.bold()
			.draw_clipped(s, name.as_str(), x + 30, base, name_max, fg);
		if let Some(tag) = tag {
			let tx = (x + 30 + s.bold().width(name.as_str())).min(name_max) + 6;
			let tw = s.small().width(tag) + 8;
			let height = if s.xga() { 19 } else { 17 };
			s.fill(tx, base + 5 - height, tw, height, theme::TAG);
			s.outline(tx, base + 5 - height, tw, height, theme::PANEL_DARK);
			s.small().draw(s, tag, tx + 4, base, theme::TAG_TEXT);
		}
		let kind = rows::kind(disk, &row);
		s.regular().draw_clipped(
			s,
			kind.as_str(),
			x + l.col_type,
			base,
			x + l.col_format - 8,
			fg,
		);
		let format = rows::format_guess(disk, &row);
		s.regular().draw_clipped(
			s,
			format,
			x + l.col_format,
			base,
			x + w - if s.xga() { 104 } else { 70 },
			fg,
		);
		s.regular()
			.draw_right(s, size(row.sectors(), 2).as_str(), x + w - 8, base, fg);
	}
}

pub(super) fn warn(s: &mut Surface, msg: &str, x: i32, y: i32, w: i32) {
	s.fill(x, y, w, 28, theme::WARN);
	s.outline(x, y, w, 28, theme::PANEL_DARK);
	s.regular()
		.draw_clipped(s, msg, x + 9, y + 19, x + w - 9, theme::WARN_TEXT);
}

/// One line about anything odd: hidden MBR, damage, unsupported maps.
fn format_note(disk: &Disk) -> Option<text::Text<96>> {
	let note = match disk.format() {
		Format::HiddenMbr => text!(
			96,
			"MBR hidden for Mac OS. ARC restores it from sector 64 at boot."
		),
		Format::DamagedApm { entry } => text!(
			96,
			"Damaged map: entry {} is missing or disagrees on the count.",
			entry + 1
		),
		Format::Unsupported(Unsupported::OversizedMap { declared }) => {
			text!(
				96,
				"Map declares {declared} entries; arcpart reads at most 63."
			)
		}
		Format::Unsupported(Unsupported::Geometry) => {
			text!(96, "Unsupported sector size or driver descriptor.")
		}
		Format::Unsupported(Unsupported::ForeignHybrid) => {
			text!(96, "Apple map and MBR, but not ARC's layout. View only.")
		}
		Format::Unsupported(Unsupported::Unknown) => {
			text!(96, "Sector 0 holds data arcpart does not recognize.")
		}
		Format::ArcHybrid if disk.backup_matches() == Some(false) => {
			text!(96, "Sector 64 backup differs from the MBR in sector 0.")
		}
		Format::ArcHybrid | Format::Empty | Format::Mbr | Format::Apm => return None,
	};
	Some(note)
}

pub fn details(disk: &Disk, row: Option<Row>, only_disk: bool, s: &mut Surface) {
	let l = Layout::of(s);
	let (x, y, w) = (l.details_x, l.split_y, l.details_w);
	panel(s, x, y, w, l.split_h);
	cap(s, x, y, w);
	s.bold()
		.draw(s, "Partition details", x + 9, y + 20, theme::TEXT_BRIGHT);
	let Some(row) = row else {
		return;
	};
	swatch(s, row.role(), x + 10, y + 44);
	let name = rows::name(disk, &row);
	s.bold()
		.draw_clipped(s, name.as_str(), x + 32, y + 57, x + w - 8, theme::TITLE);

	// smaller screens keep the same lines but closer together
	let step = if s.xga() {
		30
	} else if l.w >= 800 {
		23
	} else {
		20
	};
	let mut line_y = y + 86;
	let bottom = y + l.split_h - 6;
	let mut prop = |s: &mut Surface, label: &str, value: &str| {
		if line_y > bottom {
			return;
		}
		s.regular().draw(s, label, x + 10, line_y, theme::TEXT_DIM);
		s.regular()
			.draw_right(s, value, x + w - 10, line_y, theme::TEXT);
		line_y += step;
	};
	prop(s, "Type", rows::kind(disk, &row).as_str());
	prop(s, "Likely format", rows::format_guess(disk, &row));
	prop(s, "Size", size(row.sectors(), 2).as_str());
	prop(s, "First sector", grouped(row.first()).as_str());
	let last = row.first() + row.sectors().max(1) - 1;
	prop(s, "Last sector", grouped(last).as_str());
	let nt = rows::nt_volume(disk, &row, only_disk).map_or("No", |(_, detail)| detail);
	prop(s, "NT volume", nt);
	let entry: Option<(usize, &Entry)> = match row {
		Row::Region(r) => r.apm.map(usize::from).and_then(|i| {
			let e = disk
				.entries()
				.get(i)
				.or(disk.legacy_free().filter(|_| i == hybrid::FIXED_ENTRIES))?;
			Some((i, e))
		}),
		Row::BootGroup { .. } => None,
	};
	if let Some((i, e)) = entry {
		prop(
			s,
			"Map entry",
			text!(24, "{} of {}", i + 1, e.map_entries).as_str(),
		);
		prop(s, "Status", text!(16, "0x{:08X}", e.status).as_str());
		let mut proc = text::Text::<20>::new();
		proc.push_name(trim_name(&e.processor));
		if !proc.as_str().is_empty() {
			prop(s, "Processor", proc.as_str());
		}
	}
	if let Row::Region(r) = row
		&& let Some(slot) = r.mbr
	{
		let kind = disk.mbr().slots[usize::from(slot)].kind;
		prop(
			s,
			"MBR slot",
			text!(24, "{} (0x{:02X})", slot + 1, kind).as_str(),
		);
	}
	if row.role() == Role::LegacyFree {
		s.small().draw(
			s,
			"Past the declared count.",
			x + 10,
			line_y + 4,
			theme::WARN_TEXT,
		);
	}
}

pub fn read_error(e: ReadError, s: &mut Surface) {
	let l = Layout::of(s);
	panel(
		s,
		l.margin,
		l.bar_y,
		l.inner(),
		l.split_y + l.split_h - l.bar_y,
	);
	let msg = text!(
		96,
		"Could not read sector {} (error {}). Nothing is shown for this disk.",
		e.lba,
		e.code
	);
	warn(s, msg.as_str(), l.margin + 10, l.bar_y + 10, l.inner() - 20);
}
