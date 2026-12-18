// SPDX-License-Identifier: GPL-2.0-only
//! Minimal Win32 console output and file reading helpers for NT 4.0.

use alloc::{string::String, vec, vec::Vec};
use core::{ffi::c_void, ptr};

use windows_sys::Win32::{
	Foundation::{CloseHandle, GENERIC_READ, INVALID_HANDLE_VALUE},
	Storage::FileSystem::{
		CreateFileA, FILE_ATTRIBUTE_NORMAL, FILE_SHARE_READ, GetFileSize, OPEN_EXISTING, ReadFile,
		WriteFile,
	},
};

const STD_OUTPUT_HANDLE: u32 = (-11i32) as u32;

unsafe extern "system" {
	fn GetStdHandle(n_std_handle: u32) -> *mut c_void;
}

pub fn print(s: &str) {
	let h = unsafe { GetStdHandle(STD_OUTPUT_HANDLE) };
	if h.is_null() || h == INVALID_HANDLE_VALUE {
		return;
	}
	let mut written = 0u32;
	unsafe {
		WriteFile(
			h,
			s.as_ptr(),
			s.len() as u32,
			&mut written,
			ptr::null_mut(),
		);
	}
}

pub fn println(s: &str) {
	print(s);
	print("\r\n");
}

pub fn read_text_file(path: &str) -> Option<String> {
	let mut cpath = Vec::with_capacity(path.len() + 1);
	cpath.extend_from_slice(path.as_bytes());
	cpath.push(0);

	let h = unsafe {
		CreateFileA(
			cpath.as_ptr(),
			GENERIC_READ,
			FILE_SHARE_READ,
			ptr::null(),
			OPEN_EXISTING,
			FILE_ATTRIBUTE_NORMAL,
			ptr::null_mut(),
		)
	};
	if h == INVALID_HANDLE_VALUE {
		return None;
	}
	let size = unsafe { GetFileSize(h, ptr::null_mut()) };
	if size == u32::MAX || size > 64 * 1024 {
		unsafe { CloseHandle(h) };
		return None;
	}
	let mut buf = vec![0u8; size as usize];
	let mut read = 0u32;
	let ok = unsafe { ReadFile(h, buf.as_mut_ptr(), size, &mut read, ptr::null_mut()) };
	unsafe { CloseHandle(h) };
	if ok == 0 {
		return None;
	}
	buf.truncate(read as usize);
	String::from_utf8(buf).ok()
}
