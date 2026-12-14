// SPDX-License-Identifier: GPL-2.0-only

use super::{Amount, BSD, CLASSIC, LINUX, NAMES, PROPOSAL_ROWS, Page, Planner};
use crate::{
	surface::Surface,
	text, theme,
	viewer::{
		Shown, draw,
		layout::Layout,
		rows::{self, Row},
	},
};
use disk::{Disk, Role, hybrid::NT_START, plan::Range, request::Kind};

#[derive(Clone)]
struct Part<'a> {
	name: &'a str,
	color: Option<u32>,
	range: Range,
	format: &'a str,
}

impl Planner {
	pub fn render(&self, disk: &Disk, shown: &Shown, s: &mut Surface) {
		let l = Layout::of(s);
		let preserve = self.draft.preserve_limit.is_some();
		let choices = if preserve { 1 } else { NAMES.len() as i32 };
		let mode = if matches!(self.page, Page::Blocked(_)) {
			"Partition editor"
		} else if preserve {
			"Keep Mac volumes"
		} else if self.draft.enabled[0] {
			"ARC hybrid"
		} else {
			"Plain APM"
		};
		let title = match self.page {
			Page::Review(_) if preserve => "Review NT layout",
			Page::Preview if preserve => "NT preview",
			_ if preserve => "Allocate NT",
			Page::Review(_) => "Review full replacement",
			Page::Preview => "Full replacement preview",
			_ => "New disk layout",
		};
		draw::window(
			&l,
			s,
			text!(64, "{mode} · {title} · {}", shown.name).as_str(),
		);
		let m = l.margin;
		let w = l.inner();
		if let Page::Blocked(reason) = self.page {
			draw::warn(s, reason, m, 44, w);
			s.bold().draw(s, "Esc  Back", m, 100, theme::KEY);
			return;
		}
		draw::warn(
			s,
			if preserve {
				"Replace boot data, NT and ARC System. Keep Mac volumes in place."
			} else {
				"Applying this layout would erase all volumes on this disk."
			},
			m,
			38,
			w,
		);
		let Ok(layout) = self.draft.layout(disk) else {
			return;
		};
		let parts = self.parts(&layout, disk);
		let total = parts.clone().count();
		let count = if preserve {
			(total - self.proposed).min(PROPOSAL_ROWS)
		} else {
			total
		} as i32;
		let first = self.proposed;
		let review = matches!(self.page, Page::Review(_));
		let preview = matches!(self.page, Page::Preview);
		let max_step = if s.xga() {
			if review { 29 } else { 38 }
		} else if l.h >= 600 {
			if review { 25 } else { 28 }
		} else {
			22
		};
		let bar_height = if s.xga() {
			64
		} else if preview {
			60
		} else if l.h >= 600 || count <= 8 {
			36
		} else {
			0
		};
		// Leave the entire proposed map visible even with every preset enabled.
		let step = (if review {
			max_step.min((l.h - 136 - 58) / (count + 1))
		} else if preview {
			max_step.min((l.h - 117 - bar_height - 56) / count)
		} else {
			max_step.min((l.h - 117 - bar_height - 56) / (count + choices))
		})
		.max(1);
		let y = match self.page {
			Page::Review(selected) => current(s, &l, disk, selected, step, count),
			_ => {
				if !preview {
					self.choices(s, &l, step);
				}
				let y = if preview { 78 } else { 80 + choices * step };
				let h = bar_height;
				if h > 0 {
					bar(s, &l, y, h, disk.capacity(), parts.clone());
				}
				y + h + 7
			}
		};
		let label = text!(
			64,
			"Proposed · {}-{} of {total}",
			first + 1,
			first + count as usize
		);
		heading(
			s,
			&l,
			y,
			if preserve {
				label.as_str()
			} else {
				"Proposed sectors"
			},
			"Planned format",
		);
		for (i, p) in parts.skip(first).take(count as usize).enumerate() {
			line(s, &l, y + 30 + i as i32 * step, step, &p, false);
		}
		let hint = match self.page {
			Page::Layout | Page::Size(_) if preserve => {
				"←→ 1 GiB    S Set size    Z Undo    Esc Cancel    Enter Use layout"
			}
			Page::Review(_) if self.connected => {
				"↑↓ Current ranges     Esc Back     Enter Submit to ARC for review"
			}
			Page::Review(_) => {
				"↑↓ Current ranges     Esc Back     Standalone simulation · Cannot submit"
			}
			Page::Preview => "L Edit layout      Z Undo      Esc Discard      R Review",
			_ => {
				"↑↓ Select   ←→ 1 GiB   Space Toggle   S Set size   Z Undo   Esc Cancel   Enter \
				 Use layout"
			}
		};
		let free = layout
			.as_slice()
			.get(self.prefix_len() + self.draft.volumes().count())
			.map_or(0, |r| r.count / u64::from(disk::hybrid::MIB_SECTORS));
		let note = if !self.draft.enabled.contains(&true) {
			"Space enables a volume. Choose at least one."
		} else if self.draft.enabled[BSD] {
			"OpenBSD installer assigns filesystems inside its partition."
		} else if self.draft.enabled[LINUX] {
			"Linux root size excludes bootstrap and swap."
		} else {
			"Mac installers can format Apple_HFS as HFS+."
		};
		let status = if let Some(limit) = self.draft.preserve_limit {
			if total > count as usize && (review || preview) {
				text!(
					100,
					"NT limit {limit} MiB · PgUp/PgDn scroll proposed ranges"
				)
			} else {
				text!(
					100,
					"NT limit {limit} MiB · Mac partition numbers may change."
				)
			}
		} else {
			text!(100, "{free} MiB available · {note}")
		};
		s.small().draw(
			s,
			self.notice.unwrap_or(status.as_str()),
			m + 3,
			l.h - 44,
			theme::TEXT_DIM,
		);
		s.fill(m, l.h - 35, w, 1, theme::RULE);
		s.small_bold().draw(s, hint, m + 3, l.h - 13, theme::KEY);
		if let Page::Size(amount) = &self.page {
			dialog(
				s,
				&l,
				amount,
				NAMES[self.row],
				self.draft.max(disk, self.row),
			);
		}
	}

	fn prefix_len(&self) -> usize {
		if self.draft.enabled[0] {
			disk::hybrid::FIXED_ENTRIES
		} else {
			disk::plan::plain_prefix(self.draft.enabled[CLASSIC]).len()
		}
	}

	fn parts<'a>(
		&'a self,
		layout: &'a disk::plan::Layout,
		disk: &'a Disk,
	) -> impl Clone + Iterator<Item = Part<'a>> + 'a {
		let prefix = self.prefix_len();
		let fixed = if self.draft.enabled[0] {
			let system = layout.as_slice()[prefix - 1];
			let start = u64::from(NT_START);
			[
				Some(Part {
					name: "Mac boot support",
					color: Some(theme::role_color(Role::BootSupport)),
					range: Range {
						start: 0,
						count: start,
					},
					format: "Maps, drivers, HFS boot",
				}),
				Some(Part {
					name: NAMES[0],
					color: Some(theme::role_color(Role::Nt)),
					range: Range {
						start,
						count: system.start - start,
					},
					format: if self.draft.mib[0] > 2048 {
						"NTFS"
					} else {
						"NT Setup chooses"
					},
				}),
				Some(Part {
					name: "ARC System",
					color: Some(theme::role_color(Role::ArcSystem)),
					range: system,
					format: "FAT16",
				}),
			]
		} else {
			let start = disk::plan::plain_start(false);
			[
				Some(Part {
					name: "Apple partition map",
					color: Some(theme::role_color(Role::PartitionMap)),
					range: Range {
						start: 0,
						count: start,
					},
					format: "Descriptor and map",
				}),
				self.draft.enabled[CLASSIC].then(|| Part {
					name: "Mac OS 9 drivers",
					color: Some(theme::role_color(Role::BootSupport)),
					range: Range {
						start,
						count: disk::plan::plain_start(true) - start,
					},
					format: "ATA drivers and patches",
				}),
				None,
			]
		};
		let mut volumes = self.draft.volumes();
		let tail = layout.as_slice()[prefix..]
			.iter()
			.map(move |&range| match volumes.next() {
				Some(volume) => Part {
					name: core::str::from_utf8(volume.name).expect("ASCII preset"),
					color: Some(match volume.kind {
						Kind::MacOs9 | Kind::Hfs => theme::role_color(Role::MacVolume),
						Kind::LinuxBootstrap => 0xf5dc7b,
						Kind::LinuxRoot => 0xffb568,
						Kind::LinuxSwap => 0xef9e98,
						Kind::OpenBsd => 0x66d2df,
					}),
					range,
					format: match volume.kind {
						Kind::MacOs9 | Kind::Hfs => "Apple_HFS · unformatted",
						Kind::LinuxBootstrap => "Apple_Bootstrap · HFS",
						Kind::LinuxRoot => "Apple_UNIX_SVR2 · ext3",
						Kind::LinuxSwap => "Apple_UNIX_SVR2 · swap",
						Kind::OpenBsd => "OpenBSD · disklabel",
					},
				},
				None if self.draft.preserve_limit.is_some()
					&& let Some(entry) = disk.entries().iter().find(|e| {
						u64::from(e.start) == range.start
							&& (e.type_is(b"Apple_HFS") || e.type_is(b"Apple_HFSX"))
					}) =>
				{
					Part {
						name: core::str::from_utf8(disk::trim_name(&entry.name))
							.ok()
							.filter(|s| !s.is_empty() && s.bytes().all(|b| (32..127).contains(&b)))
							.unwrap_or("Mac volume"),
						color: Some(theme::role_color(Role::MacVolume)),
						range,
						format: if entry.type_is(b"Apple_HFSX") {
							"Keep Apple_HFSX"
						} else {
							"Keep Apple_HFS"
						},
					}
				}
				None => Part {
					name: "Free space",
					color: None,
					range,
					format: "Apple_Free",
				},
			});
		fixed.into_iter().flatten().chain(tail)
	}

	fn choices(&self, s: &mut Surface, l: &Layout, step: i32) {
		let names = if self.draft.preserve_limit.is_some() {
			&NAMES[..1]
		} else {
			&NAMES[..]
		};
		draw::panel(s, l.margin, 72, l.inner(), names.len() as i32 * step);
		for (i, name) in names.iter().enumerate() {
			let y = 72 + i as i32 * step;
			let base = y + step / 2 + 5;
			let fg = if i == self.row {
				s.fill(l.margin, y, l.inner(), step, theme::ROW_ACTIVE);
				s.fill(l.margin, y, 3, step, theme::ROW_MARK);
				theme::ACTIVE_TEXT
			} else if !self.draft.enabled[i] {
				theme::TEXT_DIM
			} else {
				theme::TEXT
			};
			s.bold().draw(s, name, l.margin + 14, base, fg);
			let note = match i {
				0 if self.draft.preserve_limit.is_some() => "Includes 32 MiB ARC System",
				0 if self.draft.enabled[0] => "Space removes NT and ARC System",
				0 => "Space adds NT and ARC System",
				CLASSIC if !self.draft.enabled[0] => "Includes ATA drivers and patches",
				2 => "HFS+ via Mac OS X installer",
				LINUX => "Root + 1 MiB bootstrap + 1 GiB swap",
				BSD => "One partition for the BSD disklabel",
				_ => "",
			};
			if !note.is_empty() {
				s.small().draw(
					s,
					note,
					l.margin + if s.xga() { 190 } else { 160 },
					base,
					theme::TEXT_DIM,
				);
			}
			let value = text!(24, "{} MiB", self.draft.mib[i]);
			s.bold().draw_centered(
				s,
				if self.draft.enabled[i] {
					value.as_str()
				} else {
					"Off"
				},
				l.w - l.margin - 85,
				base,
				fg,
			);
			if self.draft.enabled[i] {
				s.bold()
					.draw(s, "←", l.w - l.margin - 162, base, theme::KEY);
				s.bold().draw(s, "→", l.w - l.margin - 24, base, theme::KEY);
			}
		}
	}
}

fn current(
	s: &mut Surface,
	l: &Layout,
	disk: &Disk,
	selected: usize,
	step: i32,
	proposed: i32,
) -> i32 {
	let count = disk.regions().len();
	let visible = ((l.h - 136 - 58) / step - proposed).max(1) as usize;
	let first = selected.saturating_sub(visible - 1);
	let label = text!(
		80,
		"Current sectors · {}-{} of {count}",
		first + 1,
		(first + visible).min(count)
	);
	heading(s, l, 72, label.as_str(), "Current type");
	for (i, &r) in disk.regions().iter().skip(first).take(visible).enumerate() {
		let row = Row::Region(r);
		line(
			s,
			l,
			102 + i as i32 * step,
			step,
			&Part {
				name: rows::name(disk, &row).as_str(),
				color: (!theme::is_free(r.role)).then(|| theme::role_color(r.role)),
				range: Range {
					start: r.start,
					count: r.count,
				},
				format: rows::kind(disk, &row).as_str(),
			},
			i + first == selected,
		);
	}
	106 + count.min(visible) as i32 * step
}

fn bar<'a>(
	s: &mut Surface,
	l: &Layout,
	y: i32,
	h: i32,
	capacity: u64,
	parts: impl Clone + Iterator<Item = Part<'a>>,
) {
	let m = l.margin;
	let w = l.inner();
	let mut x = m;
	let total = parts.clone().count() as i32;
	let mut remaining = total;
	for p in parts {
		remaining -= 1;
		let end = p.range.start + p.range.count;
		let edge =
			m + 8 * (total - remaining) + ((w - 8 * total).max(0) as u64 * end / capacity) as i32;
		let edge = if remaining == 0 {
			m + w
		} else {
			edge.max(x + 8).min(m + w - 8 * remaining)
		};
		let width = edge - x;
		let fg = if let Some(color) = p.color {
			s.fill(x, y, width, h, color);
			theme::BAR_TEXT
		} else {
			s.hatch(x, y, width, h, theme::FREE_BASE, theme::FREE_STRIPE);
			theme::FREE_TEXT
		};
		s.outline(x, y, width, h, theme::SEGMENT_EDGE);
		if s.small_bold().width(p.name) + 8 <= width {
			s.small_bold()
				.draw_centered(s, p.name, x + width / 2, y + h / 2 + 5, fg);
		}
		x = edge;
	}
}

fn heading(s: &mut Surface, l: &Layout, y: i32, label: &str, kind: &str) {
	draw::cap(s, l.margin, y, l.inner());
	s.small_bold()
		.draw(s, label, l.margin + 9, y + 20, theme::TEXT);
	if s.xga() {
		s.small_bold()
			.draw_right(s, "Size", l.w / 2 - 110, y + 20, theme::TEXT);
	}
	s.small_bold()
		.draw(s, kind, l.w / 2 - 76, y + 20, theme::TEXT);
	s.small_bold()
		.draw_right(s, "First", l.w - l.margin - 119, y + 20, theme::TEXT);
	s.small_bold()
		.draw_right(s, "Last", l.w - l.margin - 10, y + 20, theme::TEXT);
}

fn line(s: &mut Surface, l: &Layout, y: i32, step: i32, p: &Part, active: bool) {
	s.fill(
		l.margin,
		y,
		l.inner(),
		step,
		if active {
			theme::ROW_ACTIVE
		} else {
			theme::PANEL
		},
	);
	let base = y + step / 2 + 5;
	match p.color {
		Some(color) => s.fill(l.margin + 9, base - 12, 14, 14, color),
		None => draw::swatch(s, Role::Free, l.margin + 9, base - 12),
	}
	let limit = if s.xga() {
		let size = crate::text::size(p.range.count, 2);
		s.small()
			.draw_right(s, size.as_str(), l.w / 2 - 110, base, theme::TEXT);
		l.w / 2 - 228
	} else {
		l.w / 2 - 83
	};
	s.bold()
		.draw_clipped(s, p.name, l.margin + 32, base, limit, theme::TEXT);
	s.small().draw_clipped(
		s,
		p.format,
		l.w / 2 - 76,
		base,
		l.w - l.margin - 207,
		theme::TEXT_DIM,
	);
	let first = p.range.start;
	s.small().draw_right(
		s,
		text!(24, "{first}").as_str(),
		l.w - l.margin - 119,
		base,
		theme::TEXT,
	);
	s.small().draw_right(
		s,
		text!(24, "{}", first + p.range.count - 1).as_str(),
		l.w - l.margin - 10,
		base,
		theme::TEXT,
	);
}

fn dialog(s: &mut Surface, l: &Layout, amount: &Amount, name: &str, max: u32) {
	for pixel in &mut *s.pixels {
		*pixel = (*pixel >> 2) & 0x3f3f3f;
	}
	let width = if s.xga() { 500 } else { 420 };
	let x = (l.w - width) / 2;
	let y = l.h / 2 - 110;
	s.fill(x, y, width, 220, theme::WINDOW);
	s.bevel(x, y, width, 220, theme::CAP_LIGHT, theme::CAP_DARK);
	s.bold().draw_centered(
		s,
		text!(48, "Set size · {name}").as_str(),
		l.w / 2,
		y + 28,
		theme::TITLE,
	);
	s.regular().draw(
		s,
		text!(64, "Size · 1 to {max} MiB").as_str(),
		x + 16,
		y + 58,
		theme::TEXT,
	);
	s.fill(
		x + 16,
		y + 72,
		width - 120,
		32,
		if amount.selected {
			theme::ROW_ACTIVE
		} else {
			theme::PANEL
		},
	);
	s.outline(x + 16, y + 72, width - 120, 32, theme::KEY);
	s.bold()
		.draw(s, amount.label(), x + 26, y + 94, theme::TEXT);
	s.bold().draw(
		s,
		if amount.gib { "GiB" } else { "MiB" },
		x + width - 78,
		y + 94,
		theme::KEY,
	);
	let value = match amount.value(max) {
		Ok((n, true)) => text!(64, "Rounded to {n} MiB"),
		Ok((n, false)) => text!(64, "= {n} MiB"),
		Err(e) => text!(64, "{e}"),
	};
	s.regular()
		.draw(s, value.as_str(), x + 16, y + 128, theme::WARN_TEXT);
	s.regular().draw(
		s,
		"Type 12G or 512M. Tab converts units.",
		x + 16,
		y + 158,
		theme::TEXT,
	);
	s.bold()
		.draw(s, "Esc  Cancel", x + 16, y + 198, theme::TEXT);
	s.bold()
		.draw_right(s, "Enter  Set size", x + width - 20, y + 198, theme::KEY);
}
