// SPDX-License-Identifier: GPL-2.0-only

const SYSTEM32_UPPER: &[u16] = &[
	b'\\' as u16,
	b'S' as u16,
	b'Y' as u16,
	b'S' as u16,
	b'T' as u16,
	b'E' as u16,
	b'M' as u16,
	b'3' as u16,
	b'2' as u16,
	b'\\' as u16,
];

const SYSWOW32: &[u16] = &[
	b'\\' as u16,
	b'S' as u16,
	b'y' as u16,
	b's' as u16,
	b'W' as u16,
	b'O' as u16,
	b'W' as u16,
	b'3' as u16,
	b'2' as u16,
	b'\\' as u16,
];

const KNOWNDLLS_UPPER: &[u16] = &[
	b'\\' as u16,
	b'K' as u16,
	b'N' as u16,
	b'O' as u16,
	b'W' as u16,
	b'N' as u16,
	b'D' as u16,
	b'L' as u16,
	b'L' as u16,
	b'S' as u16,
];

#[inline]
fn ascii_upper(ch: u16) -> u16 {
	if (b'a' as u16..=b'z' as u16).contains(&ch) {
		ch - 32
	} else {
		ch
	}
}

/// Returns true if `path` is `\KnownDlls` or starts with `\KnownDlls\`.
#[must_use]
pub fn is_known_dlls_path(path: &[u16]) -> bool {
	if path.len() < KNOWNDLLS_UPPER.len() {
		return false;
	}
	for (a, &b) in path.iter().zip(KNOWNDLLS_UPPER.iter()) {
		if ascii_upper(*a) != b {
			return false;
		}
	}
	path.len() == KNOWNDLLS_UPPER.len() || path[KNOWNDLLS_UPPER.len()] == b'\\' as u16
}

/// Rewrites `\System32\` to `\SysWOW32\` inside `path`, copying into `out`.
/// Returns `Some(len)` (in UTF-16 code units) if rewritten, `None` if no match
/// or if `out` is too small. Both tokens are 10 code units, so length is
/// unchanged.
#[must_use]
pub fn redirect_system32_path(path: &[u16], out: &mut [u16]) -> Option<usize> {
	let needle_len = SYSTEM32_UPPER.len();
	if path.len() < needle_len || out.len() < path.len() {
		return None;
	}
	let mut match_pos = None;
	for i in 0..=(path.len() - needle_len) {
		let mut ok = true;
		for j in 0..needle_len {
			if ascii_upper(path[i + j]) != SYSTEM32_UPPER[j] {
				ok = false;
				break;
			}
		}
		if ok {
			match_pos = Some(i);
			break;
		}
	}
	let pos = match_pos?;
	out[..path.len()].copy_from_slice(path);
	out[pos..pos + needle_len].copy_from_slice(SYSWOW32);
	Some(path.len())
}

#[cfg(test)]
mod tests {
	use super::{is_known_dlls_path, redirect_system32_path};

	fn to_u16(s: &str) -> Vec<u16> {
		s.encode_utf16().collect()
	}

	#[test]
	fn detects_known_dlls() {
		assert!(is_known_dlls_path(&to_u16(r"\KnownDlls")));
		assert!(is_known_dlls_path(&to_u16(r"\KNOWNDLLS\kernel32.dll")));
		assert!(!is_known_dlls_path(&to_u16(r"\KnownDlls32")));
		assert!(!is_known_dlls_path(&to_u16(
			r"\??\C:\WINDOWS\system32\kernel32.dll"
		)));
	}

	#[test]
	fn rewrites_system32_to_syswow32() {
		let src = to_u16(r"\??\C:\WINDOWS\system32\kernel32.dll");
		let mut dst = [0u16; 128];
		let len = redirect_system32_path(&src, &mut dst).expect("should match");
		assert_eq!(
			String::from_utf16(&dst[..len]).unwrap(),
			r"\??\C:\WINDOWS\SysWOW32\kernel32.dll"
		);

		let untouched = to_u16(r"\??\C:\WINDOWS\SysWOW32\kernel32.dll");
		assert!(redirect_system32_path(&untouched, &mut dst).is_none());
	}
}
