// SPDX-License-Identifier: GPL-2.0-only

use crate::{key::Key, text};

#[derive(Default)]
pub(super) struct Amount {
	digits: [u8; 20],
	len: usize,
	pub gib: bool,
	pub selected: bool,
	overflow: bool,
}

impl Amount {
	pub fn new(mib: u32, gib: bool) -> Self {
		// One MiB is exactly 0.0009765625 GiB.
		let value = if gib {
			text!(
				20,
				"{}.{:010}",
				mib / 1024,
				u64::from(mib % 1024) * 9_765_625
			)
		} else {
			text!(20, "{mib}")
		};
		let value = if gib {
			value.as_str().trim_end_matches('0').trim_end_matches('.')
		} else {
			value.as_str()
		};
		let mut out = Self {
			gib,
			selected: true,
			len: value.len(),
			..Self::default()
		};
		out.digits[..out.len].copy_from_slice(value.as_bytes());
		out
	}

	pub fn label(&self) -> &str {
		core::str::from_utf8(&self.digits[..self.len]).unwrap_or("")
	}

	// Check the unrounded value against the limit. Avoid floating point and
	// accept enough decimal places to round-trip every whole MiB.
	pub fn value(&self, max: u32) -> Result<(u32, bool), &'static str> {
		let bad = "Enter a number with up to 10 decimal places.";
		if self.overflow {
			return Err("Too long. Use Backspace to edit.");
		}
		let (whole, fraction) = self.label().split_once('.').unwrap_or((self.label(), ""));
		if !whole
			.bytes()
			.chain(fraction.bytes())
			.all(|c| c.is_ascii_digit())
			|| fraction.len() > 10
			|| (whole.is_empty() && fraction.is_empty())
		{
			return Err(bad);
		}
		let parse = |s: &str| {
			if s.is_empty() {
				Ok(0u64)
			} else {
				s.parse::<u64>().map_err(|_| bad)
			}
		};
		let scale = 10u64.pow(fraction.len() as u32);
		let unit = if self.gib { 1024 } else { 1 };
		let part = parse(fraction)? * unit;
		let range = "Size outside the allowed range.";
		let mib = parse(whole)?
			.checked_mul(unit)
			.and_then(|n| n.checked_add(part / scale))
			.ok_or(range)?;
		let remainder = part % scale;
		if mib == 0 || mib > u64::from(max) || (mib == u64::from(max) && remainder != 0) {
			return Err(range);
		}
		if !self.gib && remainder != 0 {
			return Err("Enter a whole number of MiB.");
		}
		Ok((
			mib as u32 + u32::from(remainder * 2 >= scale),
			remainder != 0,
		))
	}

	pub fn key(&mut self, key: Key, max: u32) {
		match key {
			Key::Tab | Key::Left | Key::Right => {
				if let Ok((mib, _)) = self.value(max) {
					*self = Self::new(mib, !self.gib);
				}
			}
			Key::Char(c @ (b'g' | b'G' | b'm' | b'M')) => self.gib = matches!(c, b'g' | b'G'),
			Key::Char(8 | 127) => {
				if self.selected {
					self.len = 0;
				} else if !self.overflow {
					self.len = self.len.saturating_sub(1);
				}
				self.selected = false;
				self.overflow = false;
			}
			Key::Char(c @ 32..=126) => {
				if self.selected {
					self.len = 0;
					self.selected = false;
				}
				if let Some(dst) = self.digits.get_mut(self.len) {
					*dst = c;
					self.len += 1;
				} else {
					self.overflow = true;
				}
			}
			_ => {}
		}
	}
}
