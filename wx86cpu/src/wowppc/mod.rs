// SPDX-License-Identifier: GPL-2.0-only

#[cfg(any(test, all(target_arch = "powerpc", target_os = "windows")))]
pub(crate) mod dispatch;
#[cfg(all(target_arch = "powerpc", target_os = "windows"))]
pub mod exports;
#[cfg(all(target_arch = "powerpc", target_os = "windows"))]
pub mod heap;
#[cfg(all(target_arch = "powerpc", target_os = "windows"))]
mod image;
pub mod path;
#[cfg(feature = "hw-profile")]
pub(crate) mod profile;
#[cfg(any(test, all(target_arch = "powerpc", target_os = "windows")))]
pub(crate) mod sidecar;
#[cfg(all(target_arch = "powerpc", target_os = "windows"))]
pub mod syscall;
pub mod utf16;

#[cfg(any(test, all(target_arch = "powerpc", target_os = "windows")))]
pub(crate) use crate::jit::x86_shared_byte;
use crate::{jit::ContextPpc, nt4::ContextWx86};
use core::{
	ffi::c_void,
	mem::offset_of,
	ptr::{read_unaligned, write_unaligned},
};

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
pub const PEB_HEAP_DECOMMIT_TOTAL_FREE_THRESHOLD_OFFSET: usize = 0x0080;
pub const PEB_HEAP_DECOMMIT_FREE_BLOCK_THRESHOLD_OFFSET: usize = 0x0084;
pub const PEB_NUMBER_OF_HEAPS_OFFSET: usize = 0x0088;
pub const PEB_LOADER_LOCK_OFFSET: usize = 0x00A0;
pub const PEB_TLS_EXPANSION_BITMAP_OFFSET: usize = 0x0150;

pub const PPC_CTX_GPR1_OFFSET: usize = 0x010C;
pub const PPC_CTX_GPR3_OFFSET: usize = 0x0114;
pub const PPC_CTX_GPR4_OFFSET: usize = 0x0118;
pub const PPC_CTX_GPR5_OFFSET: usize = 0x011C;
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

/// An interior decommit can cost a linear walk of the entire heap segment
/// on the next commit. Retain freed pages for reuse in the guest. XP SP1
/// can also evict a cached block over four times the request size, ignoring
/// the total-free threshold. A 128 KiB cutoff excludes that case since
/// ordinary x86 heap entries are smaller than 512 KiB.
///
/// # Safety
/// Called once during loader handoff with a writable XP SP1 32-bit PEB.
#[cfg(any(test, all(target_arch = "powerpc", target_os = "windows")))]
unsafe fn tune_guest_heap(peb: *mut u8) {
	const XP_TOTAL_FREE: u32 = 64 * 1024;
	const XP_FREE_BLOCK: u32 = 4 * 1024;

	// RtlCreateHeap uses these defaults only for unspecified parameters.
	// Leave both fields alone if the system supplied a custom policy.
	unsafe {
		let total = peb
			.add(PEB_HEAP_DECOMMIT_TOTAL_FREE_THRESHOLD_OFFSET)
			.cast::<u32>();
		let block = peb
			.add(PEB_HEAP_DECOMMIT_FREE_BLOCK_THRESHOLD_OFFSET)
			.cast::<u32>();
		if read_unaligned(total) == XP_TOTAL_FREE && read_unaligned(block) == XP_FREE_BLOCK {
			write_unaligned(total, 8 * 1024 * 1024);
			write_unaligned(block, 128 * 1024);
		}
	}
}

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

#[cfg(any(test, all(target_arch = "powerpc", target_os = "windows")))]
#[repr(C)]
#[derive(Default)]
struct MemoryInfo {
	base: u32,
	allocation_base: u32,
	allocation_protect: u32,
	region_size: u32,
	state: u32,
	protect: u32,
	kind: u32,
}

#[cfg(any(test, all(target_arch = "powerpc", target_os = "windows")))]
impl MemoryInfo {
	fn readable(&self) -> bool {
		const PAGE_NOACCESS: u32 = 1;
		self.state == MEM_COMMIT && self.protect & (PAGE_NOACCESS | PAGE_GUARD) == 0
	}

	/// Translate the kernel's PPC machine check for x86 image mappings.
	/// Data views may be reserved (OLE storage), guarded or contain a PE
	/// opened as an ordinary file. Never probe those views for an image.
	fn guest_status(
		&self,
		base: u32,
		status: i32,
		headers: impl FnOnce() -> Option<(u16, u32)>,
	) -> i32 {
		const IMAGE_MACHINE_TYPE_MISMATCH: i32 = 0x4000_000E;
		const IMAGE_NOT_AT_BASE: i32 = 0x4000_0003;
		if self.kind != SEC_IMAGE || self.allocation_base != base || !self.readable() {
			return status;
		}
		match headers() {
			Some((pelite::image::IMAGE_FILE_MACHINE_I386, preferred))
				if status == IMAGE_MACHINE_TYPE_MISMATCH =>
			{
				if preferred == base {
					STATUS_SUCCESS
				} else {
					IMAGE_NOT_AT_BASE
				}
			}
			Some((0x01F0, _)) => IMAGE_MACHINE_TYPE_MISMATCH,
			_ => status,
		}
	}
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

pub const USER_PFN_COUNT: usize = 53;
pub const FNID_START: u16 = 0x029A;
pub const FNID_CONTROLEND: u16 = 0x02A9;
pub const FNID_EDIT: u32 = 0x02A5;
pub const FNID_CALLWINDOWPROC: u32 = 0x02B3;
pub const GWL_WNDPROC: i32 = -4;
pub const GCL_WNDPROC: i32 = -24;

/// Bidirectional mapping between win32k's shared PPC `gpsi->apfnClient*`
/// (22 ANSI + 22 Unicode + 9 control worker pointers) and retail x86
/// `user32.dll`'s matching tables.
#[derive(Clone, Copy)]
pub struct UserPfnTable {
	ppc_min: u32,
	ppc_max: u32,
	ppc: [u32; USER_PFN_COUNT],
	pub x86: [u32; USER_PFN_COUNT],
}

impl UserPfnTable {
	pub const fn zeroed() -> Self {
		Self {
			ppc_min: u32::MAX,
			ppc_max: 0,
			ppc: [0; USER_PFN_COUNT],
			x86: [0; USER_PFN_COUNT],
		}
	}

	// This table is populated once. Most dispatcher entries are nowhere
	// near native USER32, so avoid scanning 53 pointers on each transition.
	pub fn set_ppc(&mut self, index: usize, addr: u32) {
		self.ppc[index] = addr;
		if addr != 0 {
			self.ppc_min = self.ppc_min.min(addr);
			self.ppc_max = self.ppc_max.max(addr);
		}
	}

	#[must_use]
	pub fn ppc_to_x86(&self, addr: u32) -> Option<u32> {
		if addr < self.ppc_min || addr > self.ppc_max {
			return None;
		}
		for i in 0..USER_PFN_COUNT {
			if self.ppc[i] == addr && self.x86[i] != 0 {
				return Some(self.x86[i]);
			}
		}
		None
	}

	#[must_use]
	pub fn x86_to_ppc(
		&self,
		addr: u32,
		fnid: Option<u16>,
		prefer_ansi: Option<bool>,
	) -> Option<u32> {
		if addr == 0 {
			return None;
		}
		// MSVC folds identical functions like ComboListBoxWndProc and
		// ListBoxWndProc to one x86 address while PPC keeps them separate, so
		// prefer the exact FNID slot first when known.
		if let Some(f) = fnid
			&& (FNID_START..=FNID_CONTROLEND).contains(&f)
		{
			let slot = (f - FNID_START) as usize;
			let pair = if prefer_ansi == Some(false) {
				[22 + slot, slot]
			} else {
				[slot, 22 + slot]
			};
			for idx in pair {
				if self.x86[idx] == addr && self.ppc[idx] != 0 {
					return Some(self.ppc[idx]);
				}
			}
		}
		if prefer_ansi == Some(false) {
			for i in 22..44 {
				if self.x86[i] == addr && self.ppc[i] != 0 {
					return Some(self.ppc[i]);
				}
			}
			for i in 0..22 {
				if self.x86[i] == addr && self.ppc[i] != 0 {
					return Some(self.ppc[i]);
				}
			}
			for i in 44..USER_PFN_COUNT {
				if self.x86[i] == addr && self.ppc[i] != 0 {
					return Some(self.ppc[i]);
				}
			}
		} else {
			for i in 0..USER_PFN_COUNT {
				if self.x86[i] == addr && self.ppc[i] != 0 {
					return Some(self.ppc[i]);
				}
			}
		}
		None
	}
}

pub const PENDING_THREAD_MAGIC: u32 = 0x5750_5448; // "WPTH"

/// Per-thread x86 startup state parked at the top of the new thread's native
/// PPC stack and passed via `ContextPpc.gpr[4..=5]` so concurrent or
/// out-of-order `NtCreateThread` calls never share a global slot.
#[repr(C)]
#[derive(Clone, Copy)]
pub struct PendingThread {
	pub magic: u32,
	pub x86_ctx: X86Context,
	pub x86_teb: InitialTeb,
}

impl PendingThread {
	pub const SLOT_BYTES: usize = (core::mem::size_of::<Self>() + 15) & !15;
	pub const STACK_SLACK: usize = 0x40;

	/// Writes `x86_ctx` and `x86_teb` into the top of `[stack_limit,
	/// stack_top)` and returns `(pending_ptr, initial_ppc_sp)` with
	/// `initial_ppc_sp` 16-byte aligned below the slot.
	///
	/// # Safety
	/// `[stack_limit, stack_top)` must point to writable memory owned by the
	/// current process.
	pub unsafe fn write_to_stack(
		stack_limit: usize,
		stack_top: usize,
		x86_ctx: X86Context,
		x86_teb: InitialTeb,
	) -> Option<(*mut Self, usize)> {
		let avail = stack_top.checked_sub(stack_limit)?;
		if avail < Self::SLOT_BYTES + Self::STACK_SLACK + 16 {
			return None;
		}
		let slot_addr = (stack_top - Self::SLOT_BYTES) & !15;
		let initial_sp = (slot_addr - Self::STACK_SLACK) & !15;
		let ptr = slot_addr as *mut Self;
		unsafe {
			write_unaligned(ptr, Self {
				magic: PENDING_THREAD_MAGIC,
				x86_ctx,
				x86_teb,
			});
		}
		Some((ptr, initial_sp))
	}

	/// Reads and invalidates a `PendingThread` previously written by
	/// `write_to_stack`.
	///
	/// # Safety
	/// If non-null, `ptr` must point to readable and writable memory covering a
	/// `PendingThread`.
	pub unsafe fn take(ptr: *mut Self) -> Option<Self> {
		if ptr.is_null() {
			return None;
		}
		let pending = unsafe { read_unaligned(ptr) };
		if pending.magic != PENDING_THREAD_MAGIC {
			return None;
		}
		unsafe {
			write_unaligned(ptr.cast::<u32>(), 0);
		}
		Some(pending)
	}
}

const _: () = {
	assert!(core::mem::size_of::<X86Context>() == 716);
	assert!(core::mem::size_of::<ExceptionRecord>() == 80);
	assert!(offset_of!(PendingThread, magic) == 0);
	assert!(offset_of!(ContextPpc, gpr) + 4 == PPC_CTX_GPR1_OFFSET);
	assert!(offset_of!(ContextPpc, gpr) + 12 == PPC_CTX_GPR3_OFFSET);
	assert!(offset_of!(ContextPpc, gpr) + 16 == PPC_CTX_GPR4_OFFSET);
	assert!(offset_of!(ContextPpc, gpr) + 20 == PPC_CTX_GPR5_OFFSET);
	#[cfg(target_pointer_width = "32")]
	assert!(core::mem::size_of::<UnicodeString>() == 8);
	#[cfg(target_pointer_width = "32")]
	assert!(core::mem::size_of::<ObjectAttributes>() == 24);
};

#[cfg(test)]
mod tests {
	use super::{
		FNID_START, InitialTeb, PENDING_THREAD_MAGIC, PendingThread, UserPfnTable, X86Context,
	};
	use core::ptr::null_mut;

	#[test]
	fn guest_machine_check_only_reads_committed_images() {
		use super::{MEM_COMMIT, MEM_RESERVE, MemoryInfo, PAGE_GUARD, PAGE_READWRITE, SEC_IMAGE};

		const BASE: u32 = 0x10000;
		const MISMATCH: i32 = 0x4000_000E;
		const MAPPED: u32 = 0x40000;
		let mut view = MemoryInfo {
			allocation_base: BASE,
			kind: MAPPED,
			state: MEM_RESERVE,
			..MemoryInfo::default()
		};
		let forbid_read = || panic!("unexpected header read");
		assert_eq!(view.guest_status(BASE, 0, forbid_read), 0);
		view.state = MEM_COMMIT;
		view.protect = PAGE_READWRITE;
		assert_eq!(view.guest_status(BASE, 0, forbid_read), 0);
		view.kind = SEC_IMAGE;
		view.protect |= PAGE_GUARD;
		assert_eq!(view.guest_status(BASE, 0, forbid_read), 0);
		view.protect = PAGE_READWRITE;
		assert_eq!(view.guest_status(BASE, MISMATCH, || None), MISMATCH);
		assert_eq!(view.guest_status(BASE, MISMATCH, || Some((0x14c, BASE))), 0);
		assert_eq!(
			view.guest_status(BASE, MISMATCH, || Some((0x14c, 0x20000))),
			0x4000_0003
		);
		assert_eq!(view.guest_status(BASE, 0, || Some((0x1f0, BASE))), MISMATCH);
	}

	#[test]
	fn guest_heap_only_changes_the_stock_decommit_policy() {
		for (total, block) in [(64u32, 4u32), (0, 4), (64, 8), (32, 4), (16384, 16)] {
			let mut peb = [0xa5; 0x90];
			peb[0x80..0x84].copy_from_slice(&(total * 1024).to_ne_bytes());
			peb[0x84..0x88].copy_from_slice(&(block * 1024).to_ne_bytes());
			let mut want = peb;
			if (total, block) == (64, 4) {
				want[0x80..0x84].copy_from_slice(&(8u32 << 20).to_ne_bytes());
				want[0x84..0x88].copy_from_slice(&(128u32 << 10).to_ne_bytes());
			}
			unsafe { super::tune_guest_heap(peb.as_mut_ptr()) };
			assert_eq!(peb, want);
		}
	}

	#[test]
	fn user_pfn_table_roundtrips_and_disambiguates_folded_fnids() {
		let mut tbl = UserPfnTable::zeroed();
		// DefWindowProcA/W at slot 4
		tbl.set_ppc(4, 0x77D1_0004);
		tbl.x86[4] = 0x7E42_C17E;
		tbl.set_ppc(22 + 4, 0x77D2_0004);
		tbl.x86[22 + 4] = 0x7E42_8D20;
		// ComboListBoxWndProcW (slot 9) and ListBoxWndProcW (slot 12) share one
		// ICF-folded x86 address but have distinct PPC addresses.
		tbl.set_ppc(22 + 9, 0x77D2_0009);
		tbl.x86[22 + 9] = 0x7E43_330C;
		tbl.set_ppc(22 + 12, 0x77D2_000C);
		tbl.x86[22 + 12] = 0x7E43_330C;

		assert_eq!(tbl.ppc_to_x86(0x77D1_0004), Some(0x7E42_C17E));
		assert_eq!(tbl.ppc_to_x86(0x77D2_0009), Some(0x7E43_330C));
		assert_eq!(tbl.ppc_to_x86(0x77D2_000C), Some(0x7E43_330C));
		assert_eq!(tbl.ppc_to_x86(0), None);
		assert_eq!(tbl.ppc_to_x86(0x1234_5678), None);

		assert_eq!(
			tbl.x86_to_ppc(0x7E42_C17E, None, Some(true)),
			Some(0x77D1_0004)
		);
		assert_eq!(
			tbl.x86_to_ppc(0x7E42_8D20, None, Some(false)),
			Some(0x77D2_0004)
		);
		assert_eq!(
			tbl.x86_to_ppc(0x7E43_330C, Some(FNID_START + 9), None),
			Some(0x77D2_0009)
		);
		assert_eq!(
			tbl.x86_to_ppc(0x7E43_330C, Some(FNID_START + 12), None),
			Some(0x77D2_000C)
		);
	}

	#[test]
	fn pending_threads_survive_concurrent_creation_and_out_of_order_start() {
		let mut stack_a = vec![0u8; 4096];
		let mut stack_b = vec![0u8; 4096];
		let a_lim = stack_a.as_mut_ptr() as usize;
		let a_top = a_lim + stack_a.len();
		let b_lim = stack_b.as_mut_ptr() as usize;
		let b_top = b_lim + stack_b.len();

		let mut ctx_a = X86Context::zeroed();
		ctx_a.core.eax = 0x1111_2222;
		ctx_a.core.esp = 0x0020_F000;
		let teb_a = InitialTeb {
			old_stack_base: null_mut(),
			old_stack_limit: null_mut(),
			stack_base: 0x0021_0000 as *mut _,
			stack_limit: 0x0020_0000 as *mut _,
			stack_allocation_base: 0x0011_0000 as *mut _,
		};

		let mut ctx_b = X86Context::zeroed();
		ctx_b.core.eax = 0x3333_4444;
		ctx_b.core.esp = 0x0030_F000;
		let teb_b = InitialTeb {
			old_stack_base: null_mut(),
			old_stack_limit: null_mut(),
			stack_base: 0x0031_0000 as *mut _,
			stack_limit: 0x0030_0000 as *mut _,
			stack_allocation_base: 0x0021_0000 as *mut _,
		};

		let (ptr_a, sp_a) = unsafe { PendingThread::write_to_stack(a_lim, a_top, ctx_a, teb_a) }
			.expect("stack A fits pending thread");
		let (ptr_b, sp_b) = unsafe { PendingThread::write_to_stack(b_lim, b_top, ctx_b, teb_b) }
			.expect("stack B fits pending thread");

		assert_eq!(sp_a & 15, 0);
		assert_eq!(sp_b & 15, 0);
		assert!(sp_a + PendingThread::STACK_SLACK <= ptr_a as usize);
		assert!(sp_b + PendingThread::STACK_SLACK <= ptr_b as usize);
		assert!(ptr_a as usize + core::mem::size_of::<PendingThread>() <= a_top);
		assert!(ptr_b as usize + core::mem::size_of::<PendingThread>() <= b_top);

		// Thread B starts before Thread A (e.g. A created suspended).
		let got_b = unsafe { PendingThread::take(ptr_b) }.expect("take B");
		assert_eq!(got_b.magic, PENDING_THREAD_MAGIC);
		assert_eq!(got_b.x86_ctx.core.eax, 0x3333_4444);
		assert_eq!(got_b.x86_teb.stack_base as usize, 0x0031_0000);

		let got_a = unsafe { PendingThread::take(ptr_a) }.expect("take A");
		assert_eq!(got_a.magic, PENDING_THREAD_MAGIC);
		assert_eq!(got_a.x86_ctx.core.eax, 0x1111_2222);
		assert_eq!(got_a.x86_teb.stack_base as usize, 0x0021_0000);

		// Slots are one-shot once consumed.
		assert!(unsafe { PendingThread::take(ptr_a) }.is_none());
		assert!(unsafe { PendingThread::take(ptr_b) }.is_none());
	}

	#[test]
	fn pending_thread_rejects_tiny_stack_or_bad_magic() {
		let mut tiny = [0u8; 64];
		let lim = tiny.as_mut_ptr() as usize;
		let teb = InitialTeb {
			old_stack_base: null_mut(),
			old_stack_limit: null_mut(),
			stack_base: null_mut(),
			stack_limit: null_mut(),
			stack_allocation_base: null_mut(),
		};
		assert!(
			unsafe {
				PendingThread::write_to_stack(lim, lim + tiny.len(), X86Context::zeroed(), teb)
			}
			.is_none()
		);

		let mut zeroed = PendingThread {
			magic: 0,
			x86_ctx: X86Context::zeroed(),
			x86_teb: teb,
		};
		assert!(unsafe { PendingThread::take(&mut zeroed) }.is_none());
	}
}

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
		pub fn NtUnmapViewOfSection(process: *mut c_void, address: *mut c_void) -> i32;
		pub fn NtQueryVirtualMemory(
			process: *mut c_void,
			address: *const c_void,
			class: u32,
			info: *mut c_void,
			length: usize,
			return_length: *mut usize,
		) -> i32;
		pub fn NtReadVirtualMemory(
			process: *mut c_void,
			address: *const c_void,
			buffer: *mut u8,
			length: usize,
			bytes_read: *mut usize,
		) -> i32;
		pub fn NtProtectVirtualMemory(
			process: *mut c_void,
			address: *mut *mut c_void,
			size: *mut usize,
			protection: u32,
			old_protection: *mut u32,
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
		pub fn RtlPcToFileHeader(pc: *const c_void, base_out: *mut *mut c_void) -> *mut c_void;
		pub fn RtlUnwind(
			target_frame: *mut c_void,
			target_ip: *mut c_void,
			exception_record: *mut c_void,
			return_value: *mut c_void,
		);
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
