// SPDX-License-Identifier: GPL-2.0-only
//! Global allocator backed by the Win32 process heap (`HeapAlloc` /
//! `HeapFree`).

use core::{
	alloc::{GlobalAlloc, Layout},
	ffi::c_void,
	ptr,
};

unsafe extern "system" {
	fn GetProcessHeap() -> *mut c_void;
	fn HeapAlloc(heap: *mut c_void, flags: u32, bytes: usize) -> *mut c_void;
	fn HeapFree(heap: *mut c_void, flags: u32, mem: *mut c_void) -> i32;
}

pub struct WinHeapAllocator;

unsafe impl GlobalAlloc for WinHeapAllocator {
	unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
		let align = layout.align().max(core::mem::size_of::<usize>());
		let total = match layout.size().checked_add(align) {
			Some(n) => n,
			None => return ptr::null_mut(),
		};
		let raw = unsafe { HeapAlloc(GetProcessHeap(), 0, total) } as *mut u8;
		if raw.is_null() {
			return ptr::null_mut();
		}
		let raw_addr = raw as usize;
		let aligned_addr = (raw_addr + core::mem::size_of::<usize>() + (align - 1)) & !(align - 1);
		let aligned = aligned_addr as *mut u8;
		// Store original HeapAlloc pointer right before the aligned allocation.
		unsafe {
			*(aligned.sub(core::mem::size_of::<usize>()).cast::<*mut u8>()) = raw;
		}
		aligned
	}

	unsafe fn dealloc(&self, ptr: *mut u8, _layout: Layout) {
		if ptr.is_null() {
			return;
		}
		unsafe {
			let raw = *(ptr.sub(core::mem::size_of::<usize>()).cast::<*mut u8>());
			HeapFree(GetProcessHeap(), 0, raw.cast());
		}
	}
}
