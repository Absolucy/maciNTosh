// SPDX-License-Identifier: GPL-2.0-only

use crate::nt4::{BopInstr, TEB_VDM_OFFSET, WX86_TIB_SIZE, Wx86Tib};
use core::{
	alloc::{GlobalAlloc, Layout},
	arch::asm,
	ffi::c_void,
	ptr::null_mut,
};

pub const HEAP_ZERO_MEMORY: u32 = 0x0000_0008;
pub const WAIT_OBJECT_0: u32 = 0x0000_0000;
pub const MEM_COMMIT: u32 = 0x0000_1000;
pub const MEM_RESERVE: u32 = 0x0000_2000;
pub const MEM_IMAGE: u32 = 0x0100_0000;
pub const PAGE_EXECUTE_READWRITE: u32 = 0x0000_0040;
pub const INVALID_FILE_ATTRIBUTES: u32 = 0xFFFF_FFFF;

#[repr(C)]
#[derive(Clone, Copy)]
pub struct MemoryBasicInformation {
	pub base_address: *mut c_void,
	pub allocation_base: *mut c_void,
	pub allocation_protect: u32,
	pub region_size: usize,
	pub state: u32,
	pub protect: u32,
	pub mem_type: u32,
}

unsafe extern "C" {
	pub fn Wx86DispatchBop(bop: *const BopInstr);
	pub fn GetDirectCallInfo(bop: *const BopInstr) -> *const c_void;
	pub fn Wx86RaiseInterrupt(int_num: u32, eip: u32, esp: u32, has_param: i32, param: u32);
	pub fn Wx86RaiseStatus(status: u32);
	pub fn ExitError(fmt: *const u8, ...);

	pub fn GetProcessHeap() -> *mut c_void;
	pub fn HeapAlloc(heap: *mut c_void, flags: u32, bytes: usize) -> *mut c_void;
	pub fn HeapFree(heap: *mut c_void, flags: u32, ptr: *mut c_void) -> i32;
	pub fn VirtualAlloc(
		address: *mut c_void,
		size: usize,
		alloc_type: u32,
		protect: u32,
	) -> *mut c_void;
	pub fn VirtualQuery(
		address: *const c_void,
		buffer: *mut MemoryBasicInformation,
		length: usize,
	) -> usize;
	pub fn GetModuleFileNameA(module: *mut c_void, filename: *mut u8, size: u32) -> u32;
	pub fn GetFileAttributesA(filename: *const u8) -> u32;
	pub fn LoadLibraryA(filename: *const u8) -> *mut c_void;
	pub fn GetProcAddress(module: *mut c_void, proc_name: *const u8) -> *const c_void;
	pub fn FreeLibrary(module: *mut c_void) -> i32;
	pub fn CreateEventA(
		sec_attr: *mut c_void,
		manual_reset: i32,
		initial_state: i32,
		name: *const u8,
	) -> *mut c_void;
	pub fn SetEvent(event: *mut c_void) -> i32;
	pub fn ResetEvent(event: *mut c_void) -> i32;
	pub fn WaitForSingleObject(handle: *mut c_void, millis: u32) -> u32;
	pub fn CloseHandle(handle: *mut c_void) -> i32;
	pub fn Sleep(millis: u32);
	pub fn SuspendThread(thread: *mut c_void) -> u32;
	pub fn TerminateThread(thread: *mut c_void, exit_code: u32) -> i32;
	#[cfg(feature = "profile")]
	pub fn CreateFileA(
		name: *const u8,
		access: u32,
		share: u32,
		sec: *mut c_void,
		disp: u32,
		flags: u32,
		tmpl: *mut c_void,
	) -> *mut c_void;
	#[cfg(feature = "profile")]
	pub fn WriteFile(
		file: *mut c_void,
		buf: *const u8,
		len: u32,
		written: *mut u32,
		overlapped: *mut c_void,
	) -> i32;
	#[cfg(feature = "profile")]
	pub fn GetTickCount() -> u32;
	#[cfg(feature = "profile")]
	pub fn GetCurrentProcessId() -> u32;
}

/// Process-heap allocator so `iced-x86`'s lazy decode tables work under
/// `#![no_std]`.
struct NtHeapAlloc;

#[global_allocator]
static ALLOCATOR: NtHeapAlloc = NtHeapAlloc;

unsafe impl GlobalAlloc for NtHeapAlloc {
	unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
		// NT4 HeapAlloc guarantees 8-byte alignment; store the raw pointer
		// right before an aligned sub-slice when stricter alignment is
		// requested.
		let align = layout.align().max(8);
		let total = match layout.size().checked_add(align) {
			Some(n) => n,
			None => return null_mut(),
		};
		unsafe {
			let raw = HeapAlloc(GetProcessHeap(), 0, total) as usize;
			if raw == 0 {
				return null_mut();
			}
			let aligned = (raw + align) & !(align - 1);
			*((aligned - core::mem::size_of::<usize>()) as *mut usize) = raw;
			aligned as *mut u8
		}
	}

	unsafe fn dealloc(&self, ptr: *mut u8, _layout: Layout) {
		if ptr.is_null() {
			return;
		}
		unsafe {
			let raw = *((ptr as usize - core::mem::size_of::<usize>()) as *const usize);
			HeapFree(GetProcessHeap(), 0, raw as *mut c_void);
		}
	}
}

/// Returns the current thread's native NT 4.0 PowerPC TEB pointer (`r13`).
#[inline(always)]
pub unsafe fn nt_current_teb() -> *mut u8 {
	let teb: *mut u8;
	unsafe {
		asm!("mr {}, 13", out(reg) teb, options(nomem, nostack, preserves_flags));
	}
	teb
}

/// Mirrors `Wx86CurrentTib()` from `ntpsapi.h` (`NtCurrentTeb()->Vdm`).
#[inline]
pub unsafe fn wx86_current_tib() -> *mut Wx86Tib {
	unsafe {
		let teb = nt_current_teb();
		if teb.is_null() {
			return null_mut();
		}
		let tib = *(teb.add(TEB_VDM_OFFSET) as *const *mut Wx86Tib);
		if tib.is_null() || (*tib).size != WX86_TIB_SIZE {
			return null_mut();
		}
		tib
	}
}
