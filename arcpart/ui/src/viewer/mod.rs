// SPDX-License-Identifier: GPL-2.0-only
//! The read-only viewer: one disk at a time, a partition bar, a list, a
//! details panel and a raw map view. Nothing here can write to a disk.

mod draw;
mod layout;
mod planner;
mod raw;
pub mod rows;

use crate::{framebuffer::Info, key::Key, surface::Surface, testcard};
use disk::{Disk, ReadError};
use rows::{Row, Rows};

/// One disk as the viewer shows it.
pub struct Shown<'a> {
	/// Short ARC name, such as "hd00".
	pub name: &'a str,
	/// Where the disk lives: an ARC path or an image file.
	pub detail: &'a str,
	pub disk: Result<&'a Disk, ReadError>,
	pub index: usize,
	pub count: usize,
	/// What ARC said about the screen, for the test card.
	pub fb: Option<&'a Info>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Action {
	Nothing,
	Redraw,
	NextDisk,
	Exit,
	Submit,
}

#[derive(Default)]
pub struct Viewer {
	planner: planner::Planner,
	selected: usize,
	expanded: bool,
	raw: bool,
	raw_scroll: usize,
	testcard: bool,
}

impl Viewer {
	#[must_use]
	pub fn new(connected: bool) -> Self {
		let mut viewer = Self::default();
		viewer.planner.connected = connected;
		viewer
	}

	#[must_use]
	pub fn viewing_disk(&self) -> bool {
		!self.planner.open() && !self.raw && !self.testcard
	}

	pub fn submit(&self, req: &mut disk::request::Request, disk: &Disk, path: &[u8]) -> bool {
		self.planner.submit(req, disk, path)
	}

	/// Call after switching disks.
	pub fn reset(&mut self) {
		*self = Self::new(self.planner.connected);
	}

	pub fn key(&mut self, key: Key, disk: Option<&Disk>) -> Action {
		if self.planner.open() {
			return disk.map_or(Action::Nothing, |d| self.planner.key(key, d));
		}
		let rows = disk.map(|d| Rows::build(d, self.expanded));
		let last = rows.as_ref().map_or(0, |r| r.len().saturating_sub(1));
		if self.testcard {
			return match key {
				Key::Esc | Key::Char(b't' | b'T') => {
					self.testcard = false;
					Action::Redraw
				}
				_ => Action::Nothing,
			};
		}
		if let Key::Char(b't' | b'T') = key {
			self.testcard = true;
			return Action::Redraw;
		}
		if self.raw {
			return self.raw_key(key);
		}
		match key {
			Key::Up => self.selected = self.selected.saturating_sub(1),
			Key::Down => self.selected = (self.selected + 1).min(last),
			Key::Home | Key::PageUp => self.selected = 0,
			Key::End | Key::PageDown => self.selected = last,
			Key::Enter => {
				let Some(row) = rows.as_ref().and_then(|r| r.get(self.selected)) else {
					return Action::Nothing;
				};
				if !matches!(row, Row::BootGroup { .. }) && !self.expanded {
					return Action::Nothing;
				}
				self.expanded = !self.expanded;
				// keep the cursor on the reserved block it was folded into
				self.selected = disk
					.map(|d| Rows::build(d, self.expanded))
					.and_then(|r| r.iter().position(|r| r.first() >= row.first()))
					.unwrap_or(0);
			}
			Key::Char(b'm' | b'M') => self.raw = true,
			Key::Char(b'l' | b'L') if let Some(d) = disk => self.planner.start(d, false),
			Key::Char(b'p' | b'P') if let Some(d) = disk => self.planner.start(d, true),
			Key::Tab => return Action::NextDisk,
			Key::Esc => return Action::Exit,
			Key::Left | Key::Right | Key::Char(_) => return Action::Nothing,
		}
		Action::Redraw
	}

	fn raw_key(&mut self, key: Key) -> Action {
		match key {
			Key::Up => self.raw_scroll = self.raw_scroll.saturating_sub(1),
			Key::Down => self.raw_scroll = (self.raw_scroll + 1).min(raw::MAX_SCROLL),
			Key::PageUp | Key::Home => self.raw_scroll = 0,
			Key::PageDown | Key::End => self.raw_scroll = raw::MAX_SCROLL,
			Key::Esc | Key::Char(b'm' | b'M') => self.raw = false,
			Key::Tab => return Action::NextDisk,
			Key::Left | Key::Right | Key::Enter | Key::Char(_) => return Action::Nothing,
		}
		Action::Redraw
	}

	pub fn render(&self, shown: &Shown, s: &mut Surface) {
		if self.testcard {
			testcard::render(shown.fb, s);
			return;
		}
		if self.planner.open()
			&& let Ok(disk) = shown.disk
		{
			self.planner.render(disk, shown, s);
			return;
		}
		draw::frame(shown, s, self.raw);
		match (shown.disk, self.raw) {
			(Ok(disk), true) => raw::render(disk, self.raw_scroll, s),
			(Ok(disk), false) => {
				let rows = Rows::build(disk, self.expanded);
				let selected = self.selected.min(rows.len().saturating_sub(1));
				draw::bar(disk, &rows, selected, s);
				let only_disk = shown.count == 1;
				draw::list(disk, &rows, selected, only_disk, s);
				draw::details(disk, rows.get(selected), only_disk, s);
			}
			(Err(e), _) => draw::read_error(e, s),
		}
	}
}
