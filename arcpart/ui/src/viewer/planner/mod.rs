// SPDX-License-Identifier: GPL-2.0-only

mod amount;
mod render;

use super::Action;
use crate::key::Key;
use amount::Amount;
use disk::{
	Disk, Format,
	hybrid::MIB_SECTORS,
	plan,
	request::{Kind, PlannedVolume, Request, Target},
};

const NAMES: [&str; 6] = [
	"Windows NT",
	"Mac OS 9",
	"Mac OS X",
	"Shared data",
	"Linux",
	"OpenBSD/macppc",
];
const CLASSIC: usize = 1;
const LINUX: usize = 4;
const BSD: usize = 5;
const BOOT_MIB: u32 = 1;
const SWAP_MIB: u32 = 1024;
const VOLUMES: usize = NAMES.len() - 1 + 2; // Linux expands to three entries
const HISTORY: usize = 16;
// Leave room for the current map and headings at 640x480.
const PROPOSAL_ROWS: usize = 10;

#[derive(Clone, Copy, Default, PartialEq, Eq)]
struct Draft {
	preserve_limit: Option<u32>,
	mib: [u32; NAMES.len()],
	enabled: [bool; NAMES.len()],
}

impl Draft {
	fn volumes(&self) -> impl Clone + Iterator<Item = PlannedVolume<'static>> + '_ {
		[
			(CLASSIC, Kind::MacOs9, NAMES[CLASSIC], self.mib[CLASSIC]),
			(2, Kind::Hfs, NAMES[2], self.mib[2]),
			(3, Kind::Hfs, NAMES[3], self.mib[3]),
			(LINUX, Kind::LinuxBootstrap, "Linux bootstrap", BOOT_MIB),
			(LINUX, Kind::LinuxRoot, "Linux root", self.mib[LINUX]),
			(LINUX, Kind::LinuxSwap, "Linux swap", SWAP_MIB),
			(BSD, Kind::OpenBsd, "OpenBSD", self.mib[BSD]),
		]
		.into_iter()
		.filter(|(row, ..)| self.enabled[*row])
		.map(|(_, kind, name, mib)| PlannedVolume {
			name: name.as_bytes(),
			kind,
			mib,
		})
	}

	fn nt_mib(&self) -> u32 {
		if self.enabled[0] { self.mib[0] } else { 0 }
	}

	fn layout(&self, disk: &Disk) -> Result<plan::Layout, plan::Refused> {
		if self.preserve_limit.is_some() {
			return plan::preserve(disk, self.mib[0]);
		}
		let mut sizes = [0; VOLUMES];
		let mut n = 0;
		for volume in self.volumes() {
			sizes[n] = volume.mib;
			n += 1;
		}
		if self.enabled[0] {
			plan::layout(disk.capacity(), self.mib[0], &sizes[..n])
		} else {
			plan::plain(disk.capacity(), self.enabled[CLASSIC], &sizes[..n])
		}
	}

	fn max(&self, disk: &Disk, row: usize) -> u32 {
		if let Some(limit) = self.preserve_limit {
			return limit;
		}
		// Include the overhead of the candidate preset before enabling it.
		let available = if row == 0 || self.enabled[0] {
			(disk.capacity() / u64::from(MIB_SECTORS)).saturating_sub(33)
		} else {
			disk.capacity()
				.saturating_sub(plan::plain_start(row == CLASSIC || self.enabled[CLASSIC]))
				/ u64::from(MIB_SECTORS)
		};
		let mut used = 0;
		if row == LINUX || self.enabled[LINUX] {
			used += BOOT_MIB + SWAP_MIB;
		}
		for i in 0..NAMES.len() {
			if i != row && self.enabled[i] {
				used += self.mib[i];
			}
		}
		let limit = if row == 0 {
			plan::MAX_NT_MIB
		} else {
			plan::MAX_VOLUME_MIB
		};
		available
			.saturating_sub(u64::from(used))
			.min(u64::from(limit)) as u32
	}
}

#[derive(Default)]
enum Page {
	#[default]
	Closed,
	Layout,
	Size(Amount),
	Preview,
	Review(usize),
	Blocked(&'static str),
}

#[derive(Default)]
pub(super) struct Planner {
	page: Page,
	row: usize,
	draft: Draft,
	accepted: Option<Draft>,
	previous: Option<Draft>,
	history: [Draft; HISTORY],
	len: usize,
	notice: Option<&'static str>,
	pub connected: bool,
	proposed: usize,
}

impl Planner {
	pub fn open(&self) -> bool {
		!matches!(self.page, Page::Closed)
	}

	pub fn start(&mut self, disk: &Disk, preserve: bool) {
		self.proposed = 0;
		self.draft = Draft::default();
		let preserve_limit = if preserve {
			match plan::preserve_limit(disk) {
				Ok(limit) => Some(limit),
				Err(plan::Refused::DoesNotFit) => {
					self.page = Page::Blocked(
						"Need 34 MiB before the first Mac volume. Cannot move or shrink it.",
					);
					return;
				}
				Err(_) => {
					self.page =
						Page::Blocked("Need a complete Mac APM or ARC hybrid with HFS volumes.");
					return;
				}
			}
		} else {
			None
		};
		let mut draft = Draft {
			preserve_limit,
			mib: [4096, 1024, 4096, 1024, 8192, 8192],
			enabled: [true, false, false, false, false, false],
		};
		let max_nt = draft.max(disk, 0);
		if max_nt == 0 {
			draft.enabled[0] = false;
		} else {
			draft.mib[0] = draft.mib[0].min(max_nt);
		}
		if preserve && draft.layout(disk).is_err() {
			draft.mib[0] = max_nt;
		}
		self.page = match disk.format() {
			_ if preserve && draft.layout(disk).is_err() => {
				Page::Blocked("Too many entries for the ARC map.")
			}
			Format::Unsupported(_) | Format::DamagedApm { .. } => {
				Page::Blocked("Cannot review all existing ranges on this disk.")
			}
			_ if draft.layout(disk).is_err()
				|| (!draft.enabled[0] && draft.max(disk, BSD) == 0) =>
			{
				Page::Blocked("APM needs room for the map and a volume on a disk below 2 TiB.")
			}
			_ => Page::Layout,
		};
		self.draft = draft;
		self.row = 0;
		self.len = 0;
		self.accepted = None;
		self.previous = None;
		self.notice = None;
	}

	fn change(&mut self, next: Draft) {
		if self.draft == next {
			return;
		}
		if self.len == HISTORY {
			self.history.rotate_left(1);
			self.len -= 1;
		}
		self.history[self.len] = self.draft;
		self.len += 1;
		self.draft = next;
	}

	pub fn key(&mut self, key: Key, disk: &Disk) -> Action {
		let i = self.row;
		let max = self.draft.max(disk, i);
		self.notice = None;
		if self.draft.preserve_limit.is_some()
			&& matches!(self.page, Page::Review(_) | Page::Preview)
		{
			match key {
				Key::PageUp => self.proposed = self.proposed.saturating_sub(PROPOSAL_ROWS),
				Key::PageDown => {
					if let Ok(layout) = self.draft.layout(disk) {
						let rows = layout.len - disk::hybrid::FIXED_ENTRIES + 3;
						if self.proposed + PROPOSAL_ROWS < rows {
							self.proposed += PROPOSAL_ROWS;
						}
					}
				}
				_ => {}
			}
		}
		match &mut self.page {
			Page::Closed => return Action::Nothing,
			Page::Blocked(_) => {
				if key == Key::Esc {
					self.page = Page::Closed;
				}
			}
			Page::Review(selected) => match key {
				Key::Esc => self.page = Page::Preview,
				Key::Up => *selected = selected.saturating_sub(1),
				Key::Down => {
					*selected = (*selected + 1).min(disk.regions().len().saturating_sub(1))
				}
				Key::Enter if self.connected => return Action::Submit,
				_ => {}
			},
			Page::Size(amount) => match key {
				Key::Esc => self.page = Page::Layout,
				Key::Enter => {
					if let Ok((mib, _)) = amount.value(max) {
						let mut next = self.draft;
						next.mib[i] = mib;
						if next.layout(disk).is_ok() {
							self.change(next);
						} else {
							self.notice = Some("No map slot for extra free space.");
						}
						self.page = Page::Layout;
					}
				}
				_ => amount.key(key, max),
			},
			Page::Preview => match key {
				Key::Esc => self.page = Page::Closed,
				Key::Char(b'l' | b'L') => {
					self.proposed = 0;
					self.accepted = Some(self.draft);
					self.len = 0;
					self.page = Page::Layout;
				}
				Key::Char(b'z' | b'Z') => match self.previous.take() {
					Some(previous) => {
						self.proposed = 0;
						self.draft = previous;
					}
					None => self.page = Page::Closed,
				},
				Key::Char(b'r' | b'R') => {
					self.page = Page::Review(
						disk.regions()
							.iter()
							.position(|r| r.role == disk::Role::Nt)
							.unwrap_or(0),
					)
				}
				_ => {}
			},
			Page::Layout => {
				self.layout_key(key, disk, max);
			}
		}
		Action::Redraw
	}

	fn layout_key(&mut self, key: Key, disk: &Disk, max: u32) {
		let i = self.row;
		let mut next = self.draft;
		match key {
			Key::Esc => {
				if let Some(previous) = self.accepted.take() {
					self.draft = previous;
					self.page = Page::Preview;
				} else {
					self.page = Page::Closed;
				}
				return;
			}
			Key::Enter if !next.enabled.contains(&true) => {
				self.notice = Some("Select at least one volume before continuing.");
			}
			Key::Enter if next.layout(disk).is_ok() => {
				if self.accepted != Some(next) {
					self.previous = self.accepted.take();
				}
				self.page = Page::Preview;
			}
			Key::Down | Key::Char(b' ') if next.preserve_limit.is_some() => {
				self.notice = Some("Only the NT size can change while keeping Mac volumes.");
			}
			Key::Up => self.row = i.saturating_sub(1),
			Key::Down => self.row = (i + 1).min(NAMES.len() - 1),
			Key::Char(b'z' | b'Z') => {
				if self.len > 0 {
					self.len -= 1;
					self.draft = self.history[self.len];
				} else {
					self.notice = Some("Nothing to undo.");
				}
				return;
			}

			Key::Char(b' ') if next.enabled[i] => next.enabled[i] = false,
			Key::Char(b' ') if max == 0 => self.notice = Some("Shrink another volume first."),
			Key::Char(b' ') => {
				next.enabled[i] = true;
				if next.mib[i] > max {
					next.mib[i] = max;
					self.notice = Some("Limited to remaining space.");
				}
			}
			Key::Left | Key::Right | Key::Char(b's' | b'S') if !next.enabled[i] => {
				self.notice = Some("Press Space to enable this volume.")
			}
			Key::Left => next.mib[i] = next.mib[i].saturating_sub(1024).max(1),
			Key::Right => next.mib[i] = (next.mib[i] + 1024).min(max),
			Key::Char(b's' | b'S') => {
				self.page = Page::Size(Amount::new(next.mib[i], next.mib[i] >= 1024))
			}
			_ => return,
		}
		if next.layout(disk).is_ok() {
			self.change(next);
			self.proposed = 0;
		} else {
			self.notice = Some("No map slot for extra free space.");
		}
	}

	pub fn submit(&self, req: &mut Request, disk: &Disk, path: &[u8]) -> bool {
		if !matches!(self.page, Page::Review(_)) || !self.connected || !req.is_fresh() {
			return false;
		}
		if self.draft.preserve_limit.is_some() {
			return req.fill_preserving(disk, path, self.draft.nt_mib()).is_ok();
		}
		let target = Target {
			path,
			capacity_sectors: disk.capacity(),
			fingerprint: disk.fingerprint(),
		};
		let mut volumes = [PlannedVolume {
			name: b"",
			mib: 0,
			kind: Kind::Hfs,
		}; VOLUMES];
		let mut n = 0;
		for volume in self.draft.volumes() {
			volumes[n] = volume;
			n += 1;
		}
		req.fill(&target, self.draft.nt_mib(), &volumes[..n])
			.is_ok()
	}
}

#[cfg(test)]
mod tests;
