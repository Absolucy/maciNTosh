// SPDX-License-Identifier: GPL-2.0-only

/// Computes the number of UTF-16 code units needed to encode `s`.
#[must_use]
pub const fn utf16_len(s: &str) -> usize {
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
	len
}

/// Encodes a UTF-8 string into a UTF-16 code-unit array at compile time.
#[must_use]
pub const fn encode_utf16<const N: usize>(s: &str) -> [u16; N] {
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
	out
}

/// Encodes a string literal into a compile-time `&'static [u16]` slice.
macro_rules! utf16 {
	($s:literal) => {{
		const LEN: usize = $crate::wowppc::utf16::utf16_len($s);
		const BUF: [u16; LEN] = $crate::wowppc::utf16::encode_utf16::<LEN>($s);
		BUF.as_slice()
	}};
}

pub(crate) use utf16;

#[cfg(test)]
mod tests {
	#[test]
	fn encodes_empty_ascii_bmp_and_surrogates() {
		assert_eq!(utf16!(""), &[] as &[u16]);

		let ascii = r"\??\C:\WINDOWS\SysWOW32\ntdll.dll";
		assert_eq!(
			utf16!(r"\??\C:\WINDOWS\SysWOW32\ntdll.dll"),
			ascii.encode_utf16().collect::<Vec<u16>>()
		);

		// 2-byte UTF-8, 3-byte UTF-8, and 4-byte non-BMP (surrogate pair)
		let unicode = "caf\u{00E9}-\u{65E5}\u{672C}-\u{1F980}";
		assert_eq!(
			utf16!("caf\u{00E9}-\u{65E5}\u{672C}-\u{1F980}"),
			unicode.encode_utf16().collect::<Vec<u16>>()
		);
	}
}
