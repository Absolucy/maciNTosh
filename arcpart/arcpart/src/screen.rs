// SPDX-License-Identifier: GPL-2.0-only
//! Gets rendered pixels onto ARC's framebuffer.

use crate::firmware;
use ui::framebuffer::{self, Info, Invalid};

const RUNTIME_FRAME_BUFFER: usize = 0;

pub fn info() -> Result<Info, Invalid> {
	let p = firmware::runtime_pointer(RUNTIME_FRAME_BUFFER) as *const u32;
	if p.is_null() {
		return Err(Invalid::Empty);
	}
	// SAFETY: ARC fills this FRAME_BUFFER before any program runs
	let info = unsafe {
		Info {
			physical: *p,
			length: *p.add(1),
			width: *p.add(2),
			height: *p.add(3),
			stride: *p.add(4),
		}
	};
	info.validate()?;
	Ok(info)
}

pub fn show(screen: &[u32], info: &Info) {
	let base = info.virtual_base();
	framebuffer::blit(screen, info, |offset, px| {
		// Same as NativeWrite32 in inc/runtime.h on Uni-North: the CPU runs
		// with MSR_LE and swizzles the low address bits, the bus is
		// big-endian, so store a plain word at address ^ 4 to land 0x00RRGGBB
		// where the console's own pixels go.
		let addr = (base + offset) ^ 4;
		// SAFETY: blit keeps offset inside the validated framebuffer
		unsafe { core::ptr::write_volatile(addr as *mut u32, px) };
	});
}
