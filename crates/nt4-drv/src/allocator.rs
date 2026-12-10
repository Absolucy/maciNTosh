// SPDX-License-Identifier: GPL-2.0-only
use core::{
	alloc::{GlobalAlloc, Layout},
	ffi::c_void,
	mem::size_of,
	ptr,
};
use nt4_ddk_sys::{ExAllocatePoolWithTag, ExFreePool, POOL_TYPE};

/// `GlobalAlloc` backed by NT 4.0 `NonPagedPool`.
///
/// Stores the raw pool pointer immediately before the aligned allocation so
/// alignments larger than NT's 8-byte pool granularity stay safe.
pub struct PoolAllocator {
	tag: u32,
}

impl PoolAllocator {
	#[must_use]
	pub const fn new(tag: [u8; 4]) -> Self {
		Self {
			tag: u32::from_le_bytes(tag),
		}
	}
}

unsafe impl GlobalAlloc for PoolAllocator {
	unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
		let align = layout.align().max(8);
		let hdr = size_of::<usize>();
		let Some(total) = layout
			.size()
			.checked_add(align)
			.and_then(|n| n.checked_add(hdr))
		else {
			return ptr::null_mut();
		};
		let raw =
			unsafe { ExAllocatePoolWithTag(POOL_TYPE::NonPagedPool, total, self.tag) } as usize;
		if raw == 0 {
			return ptr::null_mut();
		}
		let aligned = (raw + hdr + align - 1) & !(align - 1);
		unsafe {
			*((aligned - hdr) as *mut usize) = raw;
		}
		aligned as *mut u8
	}

	unsafe fn dealloc(&self, ptr: *mut u8, _layout: Layout) {
		if ptr.is_null() {
			return;
		}
		let hdr = size_of::<usize>();
		let raw = unsafe { *((ptr as usize - hdr) as *const usize) };
		unsafe { ExFreePool(raw as *mut c_void) };
	}
}
