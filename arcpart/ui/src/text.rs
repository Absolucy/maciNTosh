// SPDX-License-Identifier: GPL-2.0-only
//! Fixed-capacity strings, since the firmware build has no heap.

use core::fmt::{self, Write};

#[derive(Clone, Copy)]
pub struct Text<const N: usize> {
	buf: [u8; N],
	len: usize,
}

impl<const N: usize> Text<N> {
	#[must_use]
	pub const fn new() -> Self {
		Self {
			buf: [0; N],
			len: 0,
		}
	}

	#[must_use]
	pub fn as_str(&self) -> &str {
		// only whole UTF-8 chars ever get pushed
		core::str::from_utf8(&self.buf[..self.len]).unwrap_or("")
	}

	/// Raw name bytes from a partition map: printable ASCII kept, anything
	/// else shown as '?'. The raw bytes stay untouched on the `Disk`.
	pub fn push_name(&mut self, bytes: &[u8]) {
		for &b in bytes {
			let c = if (0x20..0x7F).contains(&b) { b } else { b'?' };
			let _ = self.write_char(char::from(c));
		}
	}
}

impl<const N: usize> Default for Text<N> {
	fn default() -> Self {
		Self::new()
	}
}

impl<const N: usize> Write for Text<N> {
	fn write_str(&mut self, s: &str) -> fmt::Result {
		// truncate at a char boundary instead of failing the whole format
		let room = N - self.len;
		let take = match s.len() <= room {
			true => s.len(),
			false => (0..=room)
				.rev()
				.find(|&i| s.is_char_boundary(i))
				.unwrap_or(0),
		};
		self.buf[self.len..self.len + take].copy_from_slice(&s.as_bytes()[..take]);
		self.len += take;
		Ok(())
	}
}

/// `Text` from format arguments.
#[macro_export]
macro_rules! text {
	($n:literal, $($arg:tt)*) => {{
		let mut t = $crate::text::Text::<$n>::new();
		let _ = core::fmt::Write::write_fmt(&mut t, format_args!($($arg)*));
		t
	}};
}

/// Human size of `sectors` 512-byte sectors: "512 KiB", "32 MiB",
/// "21.5 GiB". Up to `decimals` digits, trailing zeros dropped. Values of
/// 1000 or more move up a unit, so 2047 sectors reads "1 MiB".
#[must_use]
pub fn size(sectors: u64, decimals: u32) -> Text<16> {
	const UNITS: [(&str, u64); 4] = [
		("TiB", 1 << 31),
		("GiB", 1 << 21),
		("MiB", 1 << 11),
		("KiB", 2),
	];
	let Some(&(unit, per)) = UNITS.iter().find(|&&(_, per)| sectors * 1024 >= per * 1000) else {
		return text!(16, "{} B", sectors * 512);
	};
	let scale = 10u64.pow(decimals);
	let scaled = (u128::from(sectors) * u128::from(scale) + u128::from(per) / 2) / u128::from(per);
	let whole = scaled / u128::from(scale);
	let mut frac = (scaled % u128::from(scale)) as u64;
	let mut digits = decimals as usize;
	while digits > 0 && frac.is_multiple_of(10) {
		frac /= 10;
		digits -= 1;
	}
	match digits {
		0 => text!(16, "{whole} {unit}"),
		_ => text!(16, "{whole}.{frac:0digits$} {unit}"),
	}
}

/// Digit grouping for sector numbers: 25,233,408.
#[must_use]
pub fn grouped(n: u64) -> Text<32> {
	let mut digits = [0u8; 20];
	let mut len = 0;
	let mut rest = n;
	loop {
		digits[len] = b'0' + (rest % 10) as u8;
		len += 1;
		rest /= 10;
		if rest == 0 {
			break;
		}
	}
	let mut out = Text::new();
	for i in (0..len).rev() {
		let _ = out.write_char(char::from(digits[i]));
		if i > 0 && i % 3 == 0 {
			let _ = out.write_char(',');
		}
	}
	out
}

#[cfg(test)]
mod tests {
	use super::{grouped, size};

	#[test]
	fn sizes_match_the_mockup() {
		assert_eq!(size(2048, 1).as_str(), "1 MiB");
		assert_eq!(size(65_536, 1).as_str(), "32 MiB");
		assert_eq!(size(45_088_768, 1).as_str(), "21.5 GiB");
		assert_eq!(size(156_301_488, 2).as_str(), "74.53 GiB");
		assert_eq!(size(2047, 1).as_str(), "1 MiB");
		assert_eq!(size(4_126_720, 2).as_str(), "1.97 GiB");
		assert_eq!(size(1, 1).as_str(), "512 B");
	}

	#[test]
	fn grouping() {
		assert_eq!(grouped(25_233_408).as_str(), "25,233,408");
		assert_eq!(grouped(0).as_str(), "0");
		assert_eq!(grouped(999).as_str(), "999");
		assert_eq!(grouped(1000).as_str(), "1,000");
	}
}
