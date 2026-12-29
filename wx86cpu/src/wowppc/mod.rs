// SPDX-License-Identifier: GPL-2.0-only

#[cfg(all(target_arch = "powerpc", target_os = "windows"))]
pub mod exports;
pub mod path;
#[cfg(all(target_arch = "powerpc", target_os = "windows"))]
pub mod syscall;
pub mod utf16;

use crate::nt4::ContextWx86;
use core::ffi::c_void;

pub const TEB_STACK_BASE_OFFSET: usize = 0x0004;
pub const TEB_STACK_LIMIT_OFFSET: usize = 0x0008;
pub const TEB_SELF_OFFSET: usize = 0x0018;
pub const TEB_PEB_OFFSET: usize = 0x0030;
pub const TEB_DEALLOCATION_STACK_OFFSET: usize = 0x0E0C;
pub const TEB_VDM_OFFSET: usize = 0x0F18;

pub const PEB_IMAGE_BASE_OFFSET: usize = 0x0008;
pub const PEB_LDR_OFFSET: usize = 0x000C;
pub const PEB_PROCESS_HEAP_OFFSET: usize = 0x0018;
pub const PEB_FAST_PEB_LOCK_OFFSET: usize = 0x001C;
pub const PEB_FAST_PEB_LOCK_ROUTINE_OFFSET: usize = 0x0020;
pub const PEB_FAST_PEB_UNLOCK_ROUTINE_OFFSET: usize = 0x0024;
pub const PEB_KERNEL_CALLBACK_TABLE_OFFSET: usize = 0x002C;
pub const PEB_TLS_BITMAP_OFFSET: usize = 0x0040;
pub const PEB_TLS_BITMAP_BITS_OFFSET: usize = 0x0044;
pub const PEB_NUMBER_OF_HEAPS_OFFSET: usize = 0x0088;
pub const PEB_LOADER_LOCK_OFFSET: usize = 0x00A0;
pub const PEB_TLS_EXPANSION_BITMAP_OFFSET: usize = 0x0150;

pub const PPC_CTX_GPR1_OFFSET: usize = 0x010C;
pub const PPC_CTX_GPR3_OFFSET: usize = 0x0114;
pub const PPC_CTX_GPR4_OFFSET: usize = 0x0118;
pub const PPC_CTX_MSR_OFFSET: usize = 0x0190;
pub const PPC_CTX_IAR_OFFSET: usize = 0x0194;
pub const PPC_CTX_FLAGS_OFFSET: usize = 0x01A0;
pub const PPC_CTX_SIZE: usize = 0x01D0;

pub const STATUS_SUCCESS: i32 = 0;
pub const STATUS_OBJECT_NAME_NOT_FOUND: i32 = 0xC000_0034u32 as i32;
pub const STATUS_OBJECT_PATH_NOT_FOUND: i32 = 0xC000_003Au32 as i32;
pub const STATUS_UNSUCCESSFUL: i32 = 0xC000_0001u32 as i32;
pub const STATUS_NOT_IMPLEMENTED: i32 = 0xC000_0002u32 as i32;
pub const STATUS_ACCESS_VIOLATION: u32 = 0xC000_0005;
pub const STATUS_ILLEGAL_INSTRUCTION: u32 = 0xC000_001D;
pub const STATUS_INTEGER_DIVIDE_BY_ZERO: u32 = 0xC000_0094;
pub const STATUS_INTEGER_OVERFLOW: u32 = 0xC000_0095;
pub const STATUS_BREAKPOINT: u32 = 0x8000_0003;
pub const STATUS_SINGLE_STEP: u32 = 0x8000_0004;

pub const HEAP_GROWABLE: u32 = 0x0000_0002;

pub const MEM_COMMIT: u32 = 0x0000_1000;
pub const MEM_RESERVE: u32 = 0x0000_2000;
pub const MEM_RELEASE: u32 = 0x0000_8000;
pub const PAGE_READWRITE: u32 = 0x04;
pub const PAGE_EXECUTE_READWRITE: u32 = 0x40;
pub const PAGE_GUARD: u32 = 0x100;
pub const SEC_IMAGE: u32 = 0x0100_0000;

pub const OBJ_CASE_INSENSITIVE: u32 = 0x0000_0040;
pub const FILE_READ_DATA: u32 = 0x0001;
pub const FILE_EXECUTE: u32 = 0x0020;
pub const SYNCHRONIZE: u32 = 0x0010_0000;
pub const FILE_SHARE_READ: u32 = 0x0001;
pub const FILE_SHARE_DELETE: u32 = 0x0004;
pub const FILE_SYNCHRONOUS_IO_NONALERT: u32 = 0x0020;
pub const SECTION_ALL_ACCESS: u32 = 0x000F_001F;
pub const VIEW_SHARE: u32 = 1;
pub const CURRENT_PROCESS: *mut c_void = !0usize as *mut c_void;
pub const CURRENT_THREAD: *mut c_void = (!0usize - 1) as *mut c_void;

/// Full Windows XP 32-bit x86 `CONTEXT` (716 bytes: 204-byte core + 512-byte
/// FXSAVE tail).
#[repr(C)]
#[derive(Clone, Copy)]
pub struct X86Context {
	pub core: ContextWx86,
	pub extended_registers: [u8; 512],
}

impl X86Context {
	#[must_use]
	pub const fn zeroed() -> Self {
		Self {
			core: ContextWx86 {
				context_flags: 0,
				dr0: 0,
				dr1: 0,
				dr2: 0,
				dr3: 0,
				dr6: 0,
				dr7: 0,
				float_save: crate::nt4::FloatingSaveArea::reset(),
				seg_gs: 0,
				seg_fs: 0,
				seg_es: 0,
				seg_ds: 0,
				edi: 0,
				esi: 0,
				ebx: 0,
				edx: 0,
				ecx: 0,
				eax: 0,
				ebp: 0,
				eip: 0,
				seg_cs: 0,
				eflags: 0,
				esp: 0,
				seg_ss: 0,
			},
			extended_registers: [0; 512],
		}
	}
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct UnicodeString {
	pub length: u16,
	pub maximum_length: u16,
	pub buffer: *mut u16,
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct ObjectAttributes {
	pub length: u32,
	pub root_directory: *mut c_void,
	pub object_name: *mut UnicodeString,
	pub attributes: u32,
	pub security_descriptor: *mut c_void,
	pub security_quality_of_service: *mut c_void,
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct IoStatusBlock {
	pub status: i32,
	pub information: usize,
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct InitialTeb {
	pub old_stack_base: *mut c_void,
	pub old_stack_limit: *mut c_void,
	pub stack_base: *mut c_void,
	pub stack_limit: *mut c_void,
	pub stack_allocation_base: *mut c_void,
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct ExceptionRecord {
	pub exception_code: u32,
	pub exception_flags: u32,
	pub exception_record: u32,
	pub exception_address: u32,
	pub number_parameters: u32,
	pub exception_information: [u32; 15],
}

impl ExceptionRecord {
	#[must_use]
	pub const fn new(code: u32, address: u32) -> Self {
		Self {
			exception_code: code,
			exception_flags: 0,
			exception_record: 0,
			exception_address: address,
			number_parameters: 0,
			exception_information: [0; 15],
		}
	}
}

const _: () = {
	assert!(core::mem::size_of::<X86Context>() == 716);
	assert!(core::mem::size_of::<ExceptionRecord>() == 80);
	#[cfg(target_pointer_width = "32")]
	assert!(core::mem::size_of::<UnicodeString>() == 8);
	#[cfg(target_pointer_width = "32")]
	assert!(core::mem::size_of::<ObjectAttributes>() == 24);
};

#[cfg(all(target_arch = "powerpc", target_os = "windows"))]
pub mod nt {
	use super::{
		CURRENT_PROCESS, HEAP_GROWABLE, IoStatusBlock, MEM_COMMIT, MEM_RELEASE, MEM_RESERVE,
		ObjectAttributes, PAGE_READWRITE,
	};
	use core::{
		alloc::{GlobalAlloc, Layout},
		arch::asm,
		ffi::c_void,
		ptr::null_mut,
		sync::atomic::{AtomicUsize, Ordering},
	};

	static PRIVATE_HEAP: AtomicUsize = AtomicUsize::new(0);

	unsafe extern "C" {
		pub fn NtAllocateVirtualMemory(
			process: *mut c_void,
			base: *mut *mut c_void,
			zero_bits: usize,
			region_size: *mut usize,
			alloc_type: u32,
			protect: u32,
		) -> i32;
		pub fn NtFreeVirtualMemory(
			process: *mut c_void,
			base: *mut *mut c_void,
			region_size: *mut usize,
			free_type: u32,
		) -> i32;
		pub fn NtOpenFile(
			file_handle: *mut *mut c_void,
			desired_access: u32,
			object_attributes: *mut ObjectAttributes,
			io_status: *mut IoStatusBlock,
			share_access: u32,
			open_options: u32,
		) -> i32;
		pub fn NtCreateSection(
			section_handle: *mut *mut c_void,
			desired_access: u32,
			object_attributes: *mut ObjectAttributes,
			maximum_size: *mut i64,
			page_attributes: u32,
			section_attributes: u32,
			file_handle: *mut c_void,
		) -> i32;
		pub fn NtMapViewOfSection(
			section_handle: *mut c_void,
			process_handle: *mut c_void,
			base_address: *mut *mut c_void,
			zero_bits: usize,
			commit_size: usize,
			section_offset: *mut i64,
			view_size: *mut usize,
			inherit_disposition: u32,
			allocation_type: u32,
			protect: u32,
		) -> i32;
		pub fn NtClose(handle: *mut c_void) -> i32;
		pub fn NtTerminateProcess(process: *mut c_void, exit_status: i32) -> i32;
		pub fn NtFlushInstructionCache(
			process: *mut c_void,
			base: *const c_void,
			length: usize,
		) -> i32;
		pub fn NtTestAlert() -> i32;
		pub fn NtYieldExecution() -> i32;
		pub fn NtDelayExecution(alertable: u8, delay_interval: *const i64) -> i32;
		pub fn NtCallbackReturn(result: *mut c_void, result_length: u32, status: i32) -> i32;
		pub fn NtDisplayString(string: *mut super::UnicodeString) -> i32;
		pub fn RtlCreateHeap(
			flags: u32,
			heap_base: *mut c_void,
			reserve_size: usize,
			commit_size: usize,
			lock: *mut c_void,
			parameters: *mut c_void,
		) -> *mut c_void;
		pub fn RtlAllocateHeap(heap: *mut c_void, flags: u32, size: usize) -> *mut c_void;
		pub fn RtlFreeHeap(heap: *mut c_void, flags: u32, base: *mut c_void) -> u8;
		pub fn DbgPrint(fmt: *const u8, ...) -> u32;
	}

	/// Creates `wowppc.dll`'s private NT heap before handing `PEB->ProcessHeap`
	/// over to x86 `ntdll.dll`.
	pub unsafe fn init_private_heap() {
		if PRIVATE_HEAP.load(Ordering::Acquire) != 0 {
			return;
		}
		let h = unsafe {
			RtlCreateHeap(
				HEAP_GROWABLE,
				null_mut(),
				0x0010_0000,
				0x0004_0000,
				null_mut(),
				null_mut(),
			)
		};
		if !h.is_null() {
			PRIVATE_HEAP.store(h as usize, Ordering::Release);
		}
	}

	pub fn log_ascii(msg: &str) {
		let mut buf = [0u16; 256];
		let n = msg.len().min(buf.len());
		for (dst, &b) in buf[..n].iter_mut().zip(msg.as_bytes()[..n].iter()) {
			*dst = u16::from(b);
		}
		let mut us = super::UnicodeString {
			length: (n * 2) as u16,
			maximum_length: (buf.len() * 2) as u16,
			buffer: buf.as_mut_ptr(),
		};
		unsafe {
			let _ = NtDisplayString(&mut us);
		}
	}

	pub fn log_hex(prefix: &str, vals: &[u32]) {
		let mut out = [0u8; 256];
		let mut pos = 0usize;
		for &b in prefix.as_bytes() {
			if pos < out.len() - 1 {
				out[pos] = b;
				pos += 1;
			}
		}
		const HEX: &[u8; 16] = b"0123456789abcdef";
		for &v in vals {
			if pos + 10 >= out.len() {
				break;
			}
			out[pos] = b' ';
			pos += 1;
			for shift in (0..8).rev() {
				out[pos] = HEX[((v >> (shift * 4)) & 0xF) as usize];
				pos += 1;
			}
		}
		if pos < out.len() {
			out[pos] = b'\n';
			pos += 1;
		}
		if let Ok(s) = core::str::from_utf8(&out[..pos]) {
			log_ascii(s);
		}
	}

	/// Private VM-backed allocator so `wowppc.dll` never touches
	/// `PEB->ProcessHeap` after handing ownership of the PEB over to x86
	/// `ntdll.dll`.
	struct NtVmAlloc;

	#[global_allocator]
	static ALLOCATOR: NtVmAlloc = NtVmAlloc;

	unsafe impl GlobalAlloc for NtVmAlloc {
		unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
			let size = layout.size().max(1);
			let heap = PRIVATE_HEAP.load(Ordering::Acquire);
			if heap != 0 && layout.align() <= 8 {
				return unsafe { RtlAllocateHeap(heap as *mut c_void, 0, size) }.cast::<u8>();
			}
			let mut base: *mut c_void = null_mut();
			let mut region = size;
			let st = unsafe {
				NtAllocateVirtualMemory(
					CURRENT_PROCESS,
					&mut base,
					0,
					&mut region,
					MEM_COMMIT | MEM_RESERVE,
					PAGE_READWRITE,
				)
			};
			if st < 0 {
				return null_mut();
			}
			base.cast::<u8>()
		}

		unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
			if ptr.is_null() {
				return;
			}
			let heap = PRIVATE_HEAP.load(Ordering::Acquire);
			if heap != 0 && layout.align() <= 8 {
				unsafe {
					let _ = RtlFreeHeap(heap as *mut c_void, 0, ptr.cast::<c_void>());
				}
				return;
			}
			let mut base = ptr.cast::<c_void>();
			let mut size: usize = 0;
			unsafe {
				let _ = NtFreeVirtualMemory(CURRENT_PROCESS, &mut base, &mut size, MEM_RELEASE);
			}
		}
	}

	#[panic_handler]
	fn panic(_info: &core::panic::PanicInfo<'_>) -> ! {
		unsafe {
			DbgPrint(c"wowppc: rust panic\n".as_ptr().cast::<u8>());
			NtTerminateProcess(CURRENT_PROCESS, 0xC000_00E5u32 as i32);
		}
		loop {
			core::hint::spin_loop();
		}
	}

	#[inline(always)]
	pub unsafe fn nt_current_teb() -> *mut u8 {
		let teb: *mut u8;
		unsafe {
			asm!("mr {}, 13", out(reg) teb, options(nomem, nostack, preserves_flags));
		}
		teb
	}
}
