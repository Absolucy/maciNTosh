// SPDX-License-Identifier: GPL-2.0-only
//! Native NT 4.0 PowerPC SMB 2/3 Network Drive Manager (`smb2mount.exe`).
#![no_std]

extern crate alloc;

mod alloc_win;
mod config;
mod daemon;
mod installer;
mod net;
mod ui;

use crate::{alloc_win::WinHeapAllocator, net::init_winsock, ui::run_app};
use core::{ffi::CStr, ptr};
use windows_sys::Win32::System::{LibraryLoader::GetModuleHandleA, Threading::ExitProcess};

unsafe extern "system" {
	fn GetCommandLineA() -> *const u8;
}

#[global_allocator]
static ALLOC: WinHeapAllocator = WinHeapAllocator;

#[cfg(not(test))]
#[panic_handler]
fn panic(_info: &core::panic::PanicInfo<'_>) -> ! {
	unsafe { ExitProcess(1) }
}

fn entry_common() -> u32 {
	init_winsock();
	let instance = unsafe { GetModuleHandleA(ptr::null()) };
	let cmd_ptr = unsafe { GetCommandLineA() };
	let cmdline = if cmd_ptr.is_null() {
		""
	} else {
		unsafe { CStr::from_ptr(cmd_ptr.cast()).to_str().unwrap_or("") }
	};
	run_app(instance, cmdline)
}

#[cfg(not(feature = "smoke"))]
#[unsafe(no_mangle)]
pub extern "C" fn WinMainCRTStartup() -> ! {
	let code = entry_common();
	unsafe { ExitProcess(code) }
}

#[cfg(feature = "smoke")]
#[unsafe(no_mangle)]
pub extern "C" fn rust_eh_personality() {}

#[cfg(feature = "smoke")]
#[unsafe(no_mangle)]
pub extern "C" fn WinMain(_inst: isize, _prev: isize, _cmd: *const u8, _show: i32) -> i32 {
	entry_common() as i32
}
