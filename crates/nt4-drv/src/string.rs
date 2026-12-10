// SPDX-License-Identifier: GPL-2.0-only
use alloc::vec::Vec;
use nt4_ddk_sys::UNICODE_STRING;

/// Owned NUL-terminated UTF-16LE string compatible with NT `UNICODE_STRING`.
pub struct NtUnicodeString {
	buf: Vec<u16>,
}

impl NtUnicodeString {
	#[must_use]
	pub fn from_str(s: &str) -> Self {
		let mut buf: Vec<u16> = s.encode_utf16().collect();
		buf.push(0);
		Self { buf }
	}

	/// Builds a `UNICODE_STRING` view borrowing this buffer.
	#[must_use]
	pub fn as_raw(&self) -> UNICODE_STRING {
		unicode_string_from_nul_slice(&self.buf)
	}

	#[must_use]
	pub fn as_slice(&self) -> &[u16] {
		&self.buf[..self.buf.len().saturating_sub(1)]
	}
}

/// Builds a `UNICODE_STRING` view over a NUL-terminated UTF-16LE slice (such as
/// one created by [`utf16!`]).
#[inline]
#[must_use]
pub const fn unicode_string_from_nul_slice(buf: &[u16]) -> UNICODE_STRING {
	let units = buf.len().saturating_sub(1);
	UNICODE_STRING {
		length: (units * 2) as u16,
		maximum_length: (buf.len() * 2) as u16,
		buffer: buf.as_ptr().cast_mut(),
	}
}

/// Computes the number of UTF-16 code units (including the trailing NUL) for a
/// UTF-8 string.
#[doc(hidden)]
pub const fn utf16_nul_len(s: &str) -> usize {
	let bytes = s.as_bytes();
	let mut i = 0;
	let mut len = 0;
	while i < bytes.len() {
		let b = bytes[i];
		if b < 0x80 {
			i += 1;
			len += 1;
		} else if b < 0xE0 {
			i += 2;
			len += 1;
		} else if b < 0xF0 {
			i += 3;
			len += 1;
		} else {
			i += 4;
			len += 2;
		}
	}
	len + 1
}

/// Encodes a UTF-8 string literal into a NUL-terminated UTF-16LE array at
/// compile time.
#[doc(hidden)]
pub const fn encode_utf16_nul<const N: usize>(s: &str) -> [u16; N] {
	let bytes = s.as_bytes();
	let mut out = [0u16; N];
	let mut i = 0;
	let mut o = 0;
	while i < bytes.len() {
		let b0 = bytes[i] as u32;
		let cp = if b0 < 0x80 {
			i += 1;
			b0
		} else if b0 < 0xE0 {
			let b1 = (bytes[i + 1] & 0x3F) as u32;
			i += 2;
			((b0 & 0x1F) << 6) | b1
		} else if b0 < 0xF0 {
			let b1 = (bytes[i + 1] & 0x3F) as u32;
			let b2 = (bytes[i + 2] & 0x3F) as u32;
			i += 3;
			((b0 & 0x0F) << 12) | (b1 << 6) | b2
		} else {
			let b1 = (bytes[i + 1] & 0x3F) as u32;
			let b2 = (bytes[i + 2] & 0x3F) as u32;
			let b3 = (bytes[i + 3] & 0x3F) as u32;
			i += 4;
			((b0 & 0x07) << 18) | (b1 << 12) | (b2 << 6) | b3
		};

		if cp < 0x1_0000 {
			out[o] = cp as u16;
			o += 1;
		} else {
			let adj = cp - 0x1_0000;
			out[o] = (0xD800 + (adj >> 10)) as u16;
			out[o + 1] = (0xDC00 + (adj & 0x3FF)) as u16;
			o += 2;
		}
	}
	out[o] = 0;
	out
}

/// Encodes a string literal as a compile-time NUL-terminated `&'static [u16]`
/// slice with zero runtime allocation.
#[macro_export]
macro_rules! utf16 {
	($s:literal) => {{
		const __LEN: usize = $crate::string::utf16_nul_len($s);
		const __BUF: [u16; __LEN] = $crate::string::encode_utf16_nul::<__LEN>($s);
		&__BUF[..]
	}};
}

/// Builds a compile-time `UNICODE_STRING` backed by a static NUL-terminated
/// UTF-16LE slice.
#[macro_export]
macro_rules! nt_unicode_str {
	($s:literal) => {
		$crate::string::unicode_string_from_nul_slice($crate::utf16!($s))
	};
}
