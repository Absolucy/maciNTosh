// SPDX-License-Identifier: GPL-2.0-only
//! Finding the request buffer ARC's Partition editor entry prepared.
//! Launched any other way (Run a program), there is no buffer and arcpart
//! only simulates layouts.

use core::mem::size_of;
use disk::request::{Request, VERSION};

/// ARC hands out firmware memory from the first 256 MiB, mapped at 0x8xxxxxxx.
const RAM: core::ops::Range<usize> = 0x8000_0000..0x9000_0000;

/// The request named by `request=0x..`, `length=..` and `version=..`
/// arguments, if they all agree and ARC's fresh header is really there.
/// A made-up address never turns into a write target.
pub fn from_args(argc: u32, argv: *const u32) -> Option<&'static mut Request> {
	let (mut addr, mut length, mut version) = (None, None, None);
	for i in 1..argc as usize {
		// SAFETY: ARC passes argc NUL-terminated strings (CopyArguments in
		// arcload.c)
		let arg = unsafe { c_str(*argv.add(i) as *const u8) };
		if let Some(v) = arg.strip_prefix(b"request=0x") {
			addr = parse(v, 16);
		} else if let Some(v) = arg.strip_prefix(b"length=") {
			length = parse(v, 10);
		} else if let Some(v) = arg.strip_prefix(b"version=") {
			version = parse(v, 10);
		}
	}
	let addr = addr? as usize;
	if length? as usize != size_of::<Request>() || version? != VERSION {
		return None;
	}
	let fits = RAM.contains(&addr)
		&& addr
			.checked_add(size_of::<Request>())
			.is_some_and(|end| end <= RAM.end);
	if !fits || addr % 8 != 0 {
		return None;
	}
	// SAFETY: aligned, inside firmware RAM, and the header check below
	// confirms ARC put a request there for this launch
	let request = unsafe { &mut *(addr as *mut Request) };
	request.is_fresh().then_some(request)
}

/// Up to 64 bytes of a C string; ARC's argument buffer is smaller anyway.
unsafe fn c_str(p: *const u8) -> &'static [u8] {
	if p.is_null() {
		return &[];
	}
	let mut len = 0;
	// SAFETY: caller passes a NUL-terminated string
	while len < 64 && unsafe { *p.add(len) } != 0 {
		len += 1;
	}
	// SAFETY: the bytes just scanned
	unsafe { core::slice::from_raw_parts(p, len) }
}

fn parse(digits: &[u8], radix: u32) -> Option<u32> {
	let text = core::str::from_utf8(digits).ok()?;
	u32::from_str_radix(text, radix).ok()
}
