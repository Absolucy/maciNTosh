// SPDX-License-Identifier: GPL-2.0-only

extern crate alloc;
#[cfg(feature = "hw-profile")]
use super::profile::{self, nt::ticks};
use crate::{
	aot::{AOT_EXIT_BOP, AOT_EXIT_INTERPRET, AotRegistry},
	cpu::{
		BopHost, CpuState, Memory, REG_EAX, REG_ECX, REG_EDX, REG_ESP, SEG_CS_DEFAULT,
		SEG_DS_DEFAULT, SEG_FS_DEFAULT, StepOutcome, flags::TF,
	},
	jit::{
		BLOCK_BUDGET, CODE_CACHE_BYTES, ContextPpc, EXIT_BOP, EXIT_CHAIN, EXIT_INTERPRET,
		EXIT_NATIVE_EXC, EXIT_UNSIMULATE, JitHelpers,
		cache::{JitCache, MrswLock},
		compile::{CompileOutcome, compile_block},
		fast_exports::{
			FastDll, FastExportTable, FastHeapAddresses, LeafAddresses, build_leaf_library,
			compile_fast_export,
		},
		trampoline::{flush_icache_range, jit_enter_ppc, materialize_flags_code_addr},
	},
	nt4::{
		CONTEXT_CONTROL, CONTEXT_FLOATING_POINT, CONTEXT_INTEGER, CONTEXT_SEGMENTS,
		FloatingSaveArea,
	},
	wowppc::{
		CURRENT_PROCESS, ExceptionRecord, GCL_WNDPROC, GWL_WNDPROC, MEM_COMMIT, MEM_RESERVE,
		PAGE_EXECUTE_READWRITE, PAGE_GUARD, PAGE_READWRITE, PEB_FAST_PEB_LOCK_OFFSET,
		PEB_FAST_PEB_LOCK_ROUTINE_OFFSET, PEB_FAST_PEB_UNLOCK_ROUTINE_OFFSET,
		PEB_IMAGE_BASE_OFFSET, PEB_KERNEL_CALLBACK_TABLE_OFFSET, PEB_LDR_OFFSET,
		PEB_LOADER_LOCK_OFFSET, PEB_NUMBER_OF_HEAPS_OFFSET, PEB_PROCESS_HEAP_OFFSET,
		PEB_TLS_BITMAP_BITS_OFFSET, PEB_TLS_BITMAP_OFFSET, PEB_TLS_EXPANSION_BITMAP_OFFSET,
		PENDING_THREAD_MAGIC, PPC_CTX_GPR3_OFFSET, PPC_CTX_GPR4_OFFSET, PPC_CTX_GPR5_OFFSET,
		PendingThread, STATUS_ACCESS_VIOLATION, STATUS_BREAKPOINT, STATUS_ILLEGAL_INSTRUCTION,
		STATUS_INTEGER_DIVIDE_BY_ZERO, STATUS_INTEGER_OVERFLOW, STATUS_SINGLE_STEP,
		STATUS_UNSUCCESSFUL, TEB_DEALLOCATION_STACK_OFFSET, TEB_PEB_OFFSET, TEB_STACK_BASE_OFFSET,
		TEB_STACK_LIMIT_OFFSET, TEB_VDM_OFFSET, USER_PFN_COUNT, UserPfnTable, VIEW_SHARE,
		X86Context,
		dispatch::{IN_AOT, IN_JIT, run_aot, step_gate},
		heap, image,
		nt::{
			DbgPrint, NtAllocateVirtualMemory, NtCallbackReturn, NtDelayExecution,
			NtProtectVirtualMemory, NtTerminateProcess, NtUnmapViewOfSection, NtYieldExecution,
			init_private_heap, log_ascii, log_hex, nt_current_teb,
		},
		syscall::{
			FastSyscallCtx, SyscallAction, cpu_to_x86_context, dispatch_int2e, fast_syscall_helper,
		},
	},
};
use alloc::boxed::Box;
use core::{
	arch::global_asm,
	ffi::c_void,
	mem::offset_of,
	ptr::{null_mut, read_unaligned, write_unaligned},
	sync::atomic::{AtomicBool, AtomicU32, Ordering},
};

const POWERXP_USER_HELPER_VA: u32 = 0xFFFF_EC00;
const POWERXP_USER_HELPER_MAGIC: u32 = 0x5058_5048; // "PXPH"
const POWERXP_UHF_CMPXCHG64_SYSCALL: u32 = 1 << 0;

#[repr(C)]
struct PowerXpUserHelperHeader {
	magic: u32,
	version: u32,
	header_size: u32,
	features: u32,
	cmpxchg64_entry: u32,
	cmpxchg64_syscall: u32,
	ras_start: u32,
	ras_commit: u32,
	helper_end: u32,
	cmpxchg64_syscall_entry: u32,
}

unsafe extern "C" {
	fn wowppc_invoke_cmpxchg64_raw(
		entry: u32,
		addr: u32,
		exp_lo: u32,
		exp_hi: u32,
		des_lo: u32,
		des_hi: u32,
		out_obs: *mut u64,
	) -> u32;
	fn wowppc_cmpxchg64_fallback_bounds(out_bounds: *mut [u32; 2]);
}

// Invokes the kernel-owned 64-bit CAS user helper (or fallback) from Rust
// (Tier 0 / LLVM AOT) with a valid WinNT PPC stack frame and home area.
// Also provides a leaf fallback matching the exact register ABI if run on an
// older kernel without the PXPH helper block at 0xFFFFEC00.
global_asm!(
	".section .rdata,\"dr\"",
	".p2align 2, 0x0",
	".globl wowppc_invoke_cmpxchg64_raw",
	"wowppc_invoke_cmpxchg64_raw:",
	".long ..wowppc_invoke_cmpxchg64_raw",
	".long .toc",
	".globl wowppc_cmpxchg64_fallback_bounds",
	"wowppc_cmpxchg64_fallback_bounds:",
	".long ..wowppc_cmpxchg64_fallback_bounds",
	".long .toc",
	".text",
	".p2align 2",
	".globl ..wowppc_invoke_cmpxchg64_raw",
	"..wowppc_invoke_cmpxchg64_raw:",
	"mflr 0",
	"stwu 1, -80(1)",
	"stw 0, 76(1)",
	"stw 9, 64(1)",
	"mtctr 3",
	"mr 3, 4",
	"mr 4, 5",
	"mr 5, 6",
	"mr 6, 7",
	"mr 7, 8",
	"bctrl",
	"lwz 9, 64(1)",
	"stw 3, 0(9)",
	"stw 4, 4(9)",
	"mr 3, 5",
	"lwz 0, 76(1)",
	"mtlr 0",
	"addi 1, 1, 80",
	"blr",
	".p2align 2",
	".globl ..wowppc_cmpxchg64_fallback_bounds",
	"..wowppc_cmpxchg64_fallback_bounds:",
	"mflr 0",
	"bl 1f",
	"1:",
	"mflr 4",
	"mtlr 0",
	"addi 5, 4, .Lwowppc_cas64_fb_start - 1b",
	"addi 6, 4, .Lwowppc_cas64_fb_end - 1b",
	"stw 5, 0(3)",
	"stw 6, 4(3)",
	"blr",
	".p2align 2",
	".Lwowppc_cas64_fb_start:",
	"sync",
	"andi. 0, 3, 3",
	"bne- .Lwowppc_cas64_fb_unaligned",
	"lwz 8, 0(3)",
	"lwz 9, 4(3)",
	"cmpw 0, 8, 4",
	"cmpw 1, 9, 5",
	"bne 0, .Lwowppc_cas64_fb_miss_w",
	"bne 1, .Lwowppc_cas64_fb_miss_w",
	"stw 6, 0(3)",
	"stw 7, 4(3)",
	"li 10, 1",
	"b .Lwowppc_cas64_fb_done",
	".Lwowppc_cas64_fb_miss_w:",
	"stw 8, 0(3)",
	"stw 9, 4(3)",
	"li 10, 0",
	"b .Lwowppc_cas64_fb_done",
	".Lwowppc_cas64_fb_unaligned:",
	"lbz 8, 0(3)",
	"lbz 0, 1(3)",
	"rlwimi 8, 0, 8, 16, 23",
	"lbz 0, 2(3)",
	"rlwimi 8, 0, 16, 8, 15",
	"lbz 0, 3(3)",
	"rlwimi 8, 0, 24, 0, 7",
	"lbz 9, 4(3)",
	"lbz 0, 5(3)",
	"rlwimi 9, 0, 8, 16, 23",
	"lbz 0, 6(3)",
	"rlwimi 9, 0, 16, 8, 15",
	"lbz 0, 7(3)",
	"rlwimi 9, 0, 24, 0, 7",
	"cmpw 0, 8, 4",
	"cmpw 1, 9, 5",
	"bne 0, .Lwowppc_cas64_fb_miss_b",
	"bne 1, .Lwowppc_cas64_fb_miss_b",
	"mr 11, 6",
	"mr 12, 7",
	"li 10, 1",
	"b .Lwowppc_cas64_fb_store_b",
	".Lwowppc_cas64_fb_miss_b:",
	"mr 11, 8",
	"mr 12, 9",
	"li 10, 0",
	".Lwowppc_cas64_fb_store_b:",
	"stb 11, 0(3)",
	"srwi 0, 11, 8",
	"stb 0, 1(3)",
	"srwi 0, 11, 16",
	"stb 0, 2(3)",
	"srwi 0, 11, 24",
	"stb 0, 3(3)",
	"stb 12, 4(3)",
	"srwi 0, 12, 8",
	"stb 0, 5(3)",
	"srwi 0, 12, 16",
	"stb 0, 6(3)",
	"srwi 0, 12, 24",
	"stb 0, 7(3)",
	".Lwowppc_cas64_fb_done:",
	"sync",
	"mr 3, 8",
	"mr 4, 9",
	"mr 5, 10",
	"blr",
	".Lwowppc_cas64_fb_end:",
);

static CMPXCHG64_ENTRY: AtomicU32 = AtomicU32::new(0);
static CMPXCHG64_RANGE_START: AtomicU32 = AtomicU32::new(0);
static CMPXCHG64_RANGE_END: AtomicU32 = AtomicU32::new(0);

fn resolve_cmpxchg64_helper() -> (u32, core::ops::Range<u32>) {
	let cached = CMPXCHG64_ENTRY.load(Ordering::Acquire);
	if cached != 0 {
		let start = CMPXCHG64_RANGE_START.load(Ordering::Relaxed);
		let end = CMPXCHG64_RANGE_END.load(Ordering::Relaxed);
		return (cached, start..end);
	}
	let hdr = unsafe { read_unaligned(POWERXP_USER_HELPER_VA as *const PowerXpUserHelperHeader) };
	let (entry, start, end) = if hdr.magic == POWERXP_USER_HELPER_MAGIC
		&& hdr.version >= 1
		&& (hdr.features & POWERXP_UHF_CMPXCHG64_SYSCALL) != 0
		&& hdr.cmpxchg64_entry >= POWERXP_USER_HELPER_VA
		&& hdr.helper_end > hdr.cmpxchg64_entry
	{
		(hdr.cmpxchg64_entry, POWERXP_USER_HELPER_VA, hdr.helper_end)
	} else {
		let mut bounds = [0u32; 2];
		unsafe { wowppc_cmpxchg64_fallback_bounds(&mut bounds) };
		(bounds[0], bounds[0], bounds[1])
	};
	CMPXCHG64_RANGE_START.store(start, Ordering::Relaxed);
	CMPXCHG64_RANGE_END.store(end, Ordering::Relaxed);
	CMPXCHG64_ENTRY.store(entry, Ordering::Release);
	(entry, start..end)
}

const X86_STACK_RESERVE: usize = 0x0010_0000; // 1 MiB
const X86_STACK_COMMIT: usize = 0x0002_0000; // 128 KiB initial commit

static PROCESS_INITIALIZED: AtomicBool = AtomicBool::new(false);
static X86_NTDLL_BASE: AtomicU32 = AtomicU32::new(0);
static X86_LDR_INIT_THUNK: AtomicU32 = AtomicU32::new(0);
static X86_USER_APC_DISP: AtomicU32 = AtomicU32::new(0);
static X86_USER_EXC_DISP: AtomicU32 = AtomicU32::new(0);
static X86_USER_CB_DISP: AtomicU32 = AtomicU32::new(0);
static X86_EXIT_TRAMPOLINE: AtomicU32 = AtomicU32::new(0);
static X86_PFN_RET_TRAMPOLINE: AtomicU32 = AtomicU32::new(0);
static X86_APC_RET_TRAMPOLINE: AtomicU32 = AtomicU32::new(0);

static JIT_LOCK: MrswLock = MrswLock::new();
static mut JIT_CACHE: Option<JitCache> = None;
static mut AOT_REGISTRY: Option<AotRegistry> = None;
static CACHE_GENERATION: AtomicU32 = AtomicU32::new(1);
static mut LEAF_ADDRS: Option<LeafAddresses> = None;
static mut FAST_HEAP_ADDRS: Option<FastHeapAddresses> = None;
static mut FAST_EXPORTS: FastExportTable = FastExportTable::new();
static mut FAST_SC_CTX: FastSyscallCtx = FastSyscallCtx {
	lock_state: core::ptr::null(),
	cache_gen: core::ptr::null(),
	lock_slow_code: 0,
	profile_code: 0,
};
// Includes invalidations that race an in-flight first probe or compilation,
// even when neither cache contained any translations to discard yet.
static INVALIDATIONS: AtomicU32 = AtomicU32::new(0);

// 22 apfnClientA + 22 apfnClientW + 9 apfnClientWorker entries from win32k gpsi
// mapped to retail x86 user32.dll's corresponding client arrays.
const GPSI_APFN_CLIENT_A_OFFSET: u32 = 0xE8;
static GPSI_ADDR: AtomicU32 = AtomicU32::new(0);
static USER_PFNS_READY: AtomicBool = AtomicBool::new(false);
static mut USER_PFNS: UserPfnTable = UserPfnTable::zeroed();
static X86_GET_WIN_LONG_A: AtomicU32 = AtomicU32::new(0);
static X86_GET_WIN_LONG_W: AtomicU32 = AtomicU32::new(0);
static X86_GET_CLS_LONG_A: AtomicU32 = AtomicU32::new(0);
static X86_GET_CLS_LONG_W: AtomicU32 = AtomicU32::new(0);

pub fn set_gpsi(gpsi: u32) {
	GPSI_ADDR.store(gpsi, Ordering::Release);
	// PEB->KernelCallbackTable is already set before CsrClientConnectToServer,
	// so capture the PFN table eagerly before RW_RegisterControls runs.
	unsafe {
		ensure_user32_pfns();
	}
}

pub unsafe fn ensure_user32_pfns() {
	if USER_PFNS_READY.load(Ordering::Acquire) {
		return;
	}
	let gpsi = GPSI_ADDR.load(Ordering::Acquire);
	if gpsi == 0 {
		return;
	}
	let teb = unsafe { nt_current_teb() };
	let peb = unsafe { read_unaligned(teb.add(TEB_PEB_OFFSET).cast::<u32>()) } as *const u8;
	if peb.is_null() {
		return;
	}
	let cb_table =
		unsafe { read_unaligned(peb.add(PEB_KERNEL_CALLBACK_TABLE_OFFSET).cast::<u32>()) };
	if cb_table != 0 {
		unsafe {
			capture_user32_pfns(gpsi, cb_table);
		}
	}
}

/// Finds the mapped x86 `user32.dll` base containing `hint_va` and extracts its
/// `pfnClientA`, `pfnClientW`, and `pfnClientWorker` arrays alongside
/// `win32k`'s shared PPC `gpsi->apfnClient*` pointers.
unsafe fn capture_user32_pfns(gpsi: u32, hint_va: u32) {
	if USER_PFNS_READY.load(Ordering::Acquire) {
		return;
	}
	// Walk down in 64 KiB steps from `hint_va` to locate `user32.dll`'s MZ/PE
	// header.
	let mut base = hint_va & !0xFFFF;
	let mut found_base = 0u32;
	for _ in 0..32 {
		if base < 0x0001_0000 {
			break;
		}
		if unsafe { read_unaligned(base as *const u16) } == 0x5A4D {
			let lfanew = unsafe { read_unaligned((base + 0x3C) as *const u32) };
			if lfanew < 0x1000
				&& unsafe { read_unaligned((base + lfanew) as *const u32) } == 0x0000_4550
			{
				found_base = base;
				break;
			}
		}
		base = base.wrapping_sub(0x1_0000);
	}
	if found_base == 0 {
		return;
	}

	// Read first section (.text) range to find `mov eax, 0x11BF`
	// (NtUserInitializeClientPfnArrays).
	let lfanew = unsafe { read_unaligned((found_base + 0x3C) as *const u32) };
	let pe = found_base + lfanew;
	let opt_sz = u32::from(unsafe { read_unaligned((pe + 20) as *const u16) });
	let sec0 = pe + 24 + opt_sz;
	let text_va = found_base + unsafe { read_unaligned((sec0 + 12) as *const u32) };
	let text_sz = unsafe { read_unaligned((sec0 + 8) as *const u32) };
	let text = unsafe { core::slice::from_raw_parts(text_va as *const u8, text_sz as usize) };

	let mut stub_va = 0u32;
	for i in 0..text.len().saturating_sub(5) {
		if text[i..i + 5] == [0xB8, 0xBF, 0x11, 0x00, 0x00] {
			stub_va = text_va + i as u32;
			break;
		}
	}
	if stub_va == 0 {
		return;
	}

	// Locate `push &pfnClientWorker; push &pfnClientW; push &pfnClientA; call
	// stub_va`.
	let mut x86_a = 0u32;
	let mut x86_w = 0u32;
	let mut x86_wk = 0u32;
	for i in 15..text.len().saturating_sub(5) {
		if text[i] == 0xE8 {
			let rel = i32::from_le_bytes([text[i + 1], text[i + 2], text[i + 3], text[i + 4]]);
			let target = (text_va + i as u32 + 5).wrapping_add(rel as u32);
			if target == stub_va
				&& text[i - 15] == 0x68
				&& text[i - 10] == 0x68
				&& text[i - 5] == 0x68
			{
				x86_wk =
					u32::from_le_bytes([text[i - 14], text[i - 13], text[i - 12], text[i - 11]]);
				x86_w = u32::from_le_bytes([text[i - 9], text[i - 8], text[i - 7], text[i - 6]]);
				x86_a = u32::from_le_bytes([text[i - 4], text[i - 3], text[i - 2], text[i - 1]]);
				break;
			}
		}
	}
	if x86_a == 0 || x86_w == 0 || x86_wk == 0 {
		return;
	}

	unsafe {
		let tbl = &mut *core::ptr::addr_of_mut!(USER_PFNS);
		for i in 0..USER_PFN_COUNT {
			let addr =
				read_unaligned((gpsi + GPSI_APFN_CLIENT_A_OFFSET + (i as u32) * 4) as *const u32);
			tbl.set_ppc(i, addr);
		}
		for i in 0..22 {
			tbl.x86[i] = read_unaligned((x86_a + (i as u32) * 4) as *const u32);
			tbl.x86[22 + i] = read_unaligned((x86_w + (i as u32) * 4) as *const u32);
		}
		for i in 0..9 {
			tbl.x86[44 + i] = read_unaligned((x86_wk + (i as u32) * 4) as *const u32);
		}
		for (slot, name) in [
			(&X86_GET_WIN_LONG_A, b"GetWindowLongA".as_slice()),
			(&X86_GET_WIN_LONG_W, b"GetWindowLongW".as_slice()),
			(&X86_GET_CLS_LONG_A, b"GetClassLongA".as_slice()),
			(&X86_GET_CLS_LONG_W, b"GetClassLongW".as_slice()),
		] {
			if let Some(va) = lookup_pe32_export(found_base, name) {
				slot.store(va, Ordering::Release);
				flush_translations(va, 16);
			}
		}
	}
	USER_PFNS_READY.store(true, Ordering::Release);
}

#[inline]
pub fn translate_ppc_user_pfn(addr: u32) -> Option<u32> {
	if addr == 0 || !USER_PFNS_READY.load(Ordering::Acquire) {
		return None;
	}
	let tbl = unsafe { &*core::ptr::addr_of!(USER_PFNS) };
	tbl.ppc_to_x86(addr)
}

#[inline]
pub fn translate_x86_user_pfn(
	addr: u32,
	fnid: Option<u16>,
	prefer_ansi: Option<bool>,
) -> Option<u32> {
	if addr == 0 {
		return None;
	}
	if !USER_PFNS_READY.load(Ordering::Acquire) {
		unsafe {
			ensure_user32_pfns();
		}
		if !USER_PFNS_READY.load(Ordering::Acquire) {
			return None;
		}
	}
	let tbl = unsafe { &*core::ptr::addr_of!(USER_PFNS) };
	tbl.x86_to_ppc(addr, fnid, prefer_ansi)
}

#[inline]
fn get_long_wndproc_index(eip: u32) -> Option<i32> {
	if !USER_PFNS_READY.load(Ordering::Acquire) {
		return None;
	}
	if eip == X86_GET_WIN_LONG_A.load(Ordering::Relaxed)
		|| eip == X86_GET_WIN_LONG_W.load(Ordering::Relaxed)
	{
		Some(GWL_WNDPROC)
	} else if eip == X86_GET_CLS_LONG_A.load(Ordering::Relaxed)
		|| eip == X86_GET_CLS_LONG_W.load(Ordering::Relaxed)
	{
		Some(GCL_WNDPROC)
	} else {
		None
	}
}

const NTDLL_X86_PATH: &[u16] = super::utf16::utf16!(r"\??\C:\WINDOWS\SysWOW32\ntdll.dll");

#[repr(C)]
pub struct PpcRecoveryFrame {
	pub prev: *mut PpcRecoveryFrame,
	pub sp: u32,
	pub toc: u32,
	pub lr: u32,
	pub cr: u32,
	pub resume_iar: u32,
	pub gpr: [u32; 18], // r14..r31
	pub fpr: [f64; 18], // f14..f31
}

impl PpcRecoveryFrame {
	const fn zeroed() -> Self {
		Self {
			prev: null_mut(),
			sp: 0,
			toc: 0,
			lr: 0,
			cr: 0,
			resume_iar: 0,
			gpr: [0; 18],
			fpr: [0.0; 18],
		}
	}
}

const OFF_REC_SP: i16 = offset_of!(PpcRecoveryFrame, sp) as i16;
const OFF_REC_TOC: i16 = offset_of!(PpcRecoveryFrame, toc) as i16;
const OFF_REC_LR: i16 = offset_of!(PpcRecoveryFrame, lr) as i16;
const OFF_REC_CR: i16 = offset_of!(PpcRecoveryFrame, cr) as i16;
const OFF_REC_IAR: i16 = offset_of!(PpcRecoveryFrame, resume_iar) as i16;
const OFF_REC_GPR: i16 = offset_of!(PpcRecoveryFrame, gpr) as i16;
const OFF_REC_FPR: i16 = offset_of!(PpcRecoveryFrame, fpr) as i16;

const _: () = {
	assert!(OFF_REC_FPR % 8 == 0);
};

unsafe extern "C" {
	fn wowppc_call_guarded(
		frame: *mut PpcRecoveryFrame,
		body: unsafe extern "C" fn(*mut c_void),
		arg: *mut c_void,
	) -> u32;
}

// Saves non-volatile PowerPC state into `frame` and invokes `body(arg)`.
// Returns 0 on normal return, or 1 if `WowPpcPrepareForException` unwound back
// to `.Lrec_abort` via `ZwContinue` after a hardware fault inside emulation.
global_asm!(
	".section .rdata,\"dr\"",
	".p2align 2, 0x0",
	".globl wowppc_call_guarded",
	"wowppc_call_guarded:",
	".long ..wowppc_call_guarded",
	".long .toc",
	".text",
	".p2align 2, 0x0",
	".globl ..wowppc_call_guarded",
	"..wowppc_call_guarded:",
	"mflr 0",
	"mfcr 6",
	"stwu 1, -304(1)",
	"stw 0, 296(1)",
	"stw 6, 292(1)",
	"stw 2, 288(1)",
	"stw 14, 64(1)",
	"stw 15, 68(1)",
	"stw 16, 72(1)",
	"stw 17, 76(1)",
	"stw 18, 80(1)",
	"stw 19, 84(1)",
	"stw 20, 88(1)",
	"stw 21, 92(1)",
	"stw 22, 96(1)",
	"stw 23, 100(1)",
	"stw 24, 104(1)",
	"stw 25, 108(1)",
	"stw 26, 112(1)",
	"stw 27, 116(1)",
	"stw 28, 120(1)",
	"stw 29, 124(1)",
	"stw 30, 128(1)",
	"stw 31, 132(1)",
	"stfd 14, 144(1)",
	"stfd 15, 152(1)",
	"stfd 16, 160(1)",
	"stfd 17, 168(1)",
	"stfd 18, 176(1)",
	"stfd 19, 184(1)",
	"stfd 20, 192(1)",
	"stfd 21, 200(1)",
	"stfd 22, 208(1)",
	"stfd 23, 216(1)",
	"stfd 24, 224(1)",
	"stfd 25, 232(1)",
	"stfd 26, 240(1)",
	"stfd 27, 248(1)",
	"stfd 28, 256(1)",
	"stfd 29, 264(1)",
	"stfd 30, 272(1)",
	"stfd 31, 280(1)",
	"stw 1, {off_sp}(3)",
	"stw 2, {off_toc}(3)",
	"stw 0, {off_lr}(3)",
	"stw 6, {off_cr}(3)",
	"stw 14, {off_gpr}+0(3)",
	"stw 15, {off_gpr}+4(3)",
	"stw 16, {off_gpr}+8(3)",
	"stw 17, {off_gpr}+12(3)",
	"stw 18, {off_gpr}+16(3)",
	"stw 19, {off_gpr}+20(3)",
	"stw 20, {off_gpr}+24(3)",
	"stw 21, {off_gpr}+28(3)",
	"stw 22, {off_gpr}+32(3)",
	"stw 23, {off_gpr}+36(3)",
	"stw 24, {off_gpr}+40(3)",
	"stw 25, {off_gpr}+44(3)",
	"stw 26, {off_gpr}+48(3)",
	"stw 27, {off_gpr}+52(3)",
	"stw 28, {off_gpr}+56(3)",
	"stw 29, {off_gpr}+60(3)",
	"stw 30, {off_gpr}+64(3)",
	"stw 31, {off_gpr}+68(3)",
	"stfd 14, {off_fpr}+0(3)",
	"stfd 15, {off_fpr}+8(3)",
	"stfd 16, {off_fpr}+16(3)",
	"stfd 17, {off_fpr}+24(3)",
	"stfd 18, {off_fpr}+32(3)",
	"stfd 19, {off_fpr}+40(3)",
	"stfd 20, {off_fpr}+48(3)",
	"stfd 21, {off_fpr}+56(3)",
	"stfd 22, {off_fpr}+64(3)",
	"stfd 23, {off_fpr}+72(3)",
	"stfd 24, {off_fpr}+80(3)",
	"stfd 25, {off_fpr}+88(3)",
	"stfd 26, {off_fpr}+96(3)",
	"stfd 27, {off_fpr}+104(3)",
	"stfd 28, {off_fpr}+112(3)",
	"stfd 29, {off_fpr}+120(3)",
	"stfd 30, {off_fpr}+128(3)",
	"stfd 31, {off_fpr}+136(3)",
	"bl .Lrec_pc",
	".Lrec_pc:",
	"mflr 6",
	"addi 6, 6, (.Lrec_abort - .Lrec_pc)",
	"stw 6, {off_iar}(3)",
	"lwz 0, 0(4)",
	"lwz 2, 4(4)",
	"mtctr 0",
	"mr 3, 5",
	"bctrl",
	"lwz 2, 288(1)",
	"li 3, 0",
	"b .Lrec_epilog",
	".Lrec_abort:",
	"li 3, 1",
	".Lrec_epilog:",
	"lwz 14, 64(1)",
	"lwz 15, 68(1)",
	"lwz 16, 72(1)",
	"lwz 17, 76(1)",
	"lwz 18, 80(1)",
	"lwz 19, 84(1)",
	"lwz 20, 88(1)",
	"lwz 21, 92(1)",
	"lwz 22, 96(1)",
	"lwz 23, 100(1)",
	"lwz 24, 104(1)",
	"lwz 25, 108(1)",
	"lwz 26, 112(1)",
	"lwz 27, 116(1)",
	"lwz 28, 120(1)",
	"lwz 29, 124(1)",
	"lwz 30, 128(1)",
	"lwz 31, 132(1)",
	"lfd 14, 144(1)",
	"lfd 15, 152(1)",
	"lfd 16, 160(1)",
	"lfd 17, 168(1)",
	"lfd 18, 176(1)",
	"lfd 19, 184(1)",
	"lfd 20, 192(1)",
	"lfd 21, 200(1)",
	"lfd 22, 208(1)",
	"lfd 23, 216(1)",
	"lfd 24, 224(1)",
	"lfd 25, 232(1)",
	"lfd 26, 240(1)",
	"lfd 27, 248(1)",
	"lfd 28, 256(1)",
	"lfd 29, 264(1)",
	"lfd 30, 272(1)",
	"lfd 31, 280(1)",
	"lwz 6, 292(1)",
	"lwz 0, 296(1)",
	"mtcrf 0xFF, 6",
	"mtlr 0",
	"addi 1, 1, 304",
	"blr",
	off_sp = const OFF_REC_SP,
	off_toc = const OFF_REC_TOC,
	off_lr = const OFF_REC_LR,
	off_cr = const OFF_REC_CR,
	off_iar = const OFF_REC_IAR,
	off_gpr = const OFF_REC_GPR,
	off_fpr = const OFF_REC_FPR,
);

/// Per-thread state stored at `TEB + TEB_VDM_OFFSET` (`0xF18`).
pub struct WowPpcThread {
	pub cpu: CpuState,
	pub stack_limit: u32,
	pub stack_base: u32,
	pub native_stack_limit: u32,
	pub native_stack_base: u32,
	pub in_native_call: u32,
	pub native_exc: ExceptionRecord,
	pub recovery: *mut PpcRecoveryFrame,
	pub force_interpret_one: bool,
	pub pfn_ret_stack: [u32; 8],
	pub pfn_ret_depth: u8,
}

#[inline]
unsafe fn lock_read_nt() {
	let mut spins = 0u32;
	JIT_LOCK.lock_read(|| {
		#[cfg(feature = "hw-profile")]
		profile::RYLD.inc();
		spins = spins.wrapping_add(1);
		unsafe {
			if spins <= 16 {
				let _ = NtYieldExecution();
			} else {
				let delay: i64 = -10_000; // 1 ms relative
				let _ = NtDelayExecution(0, &delay);
			}
		}
	});
}

#[inline]
unsafe fn lock_write_nt() {
	let mut spins = 0u32;
	JIT_LOCK.lock_write(|| {
		#[cfg(feature = "hw-profile")]
		profile::WYLD.inc();
		spins = spins.wrapping_add(1);
		unsafe {
			if spins <= 16 {
				let _ = NtYieldExecution();
			} else {
				let delay: i64 = -10_000;
				let _ = NtDelayExecution(0, &delay);
			}
		}
	});
}

#[cfg(feature = "hw-profile")]
pub(super) fn checkpoint(force: bool) {
	let Some(now) = profile::nt::begin(force) else {
		return;
	};
	let cpu = profile::nt::cpu_ms();
	let pmu = profile::pmu::read();
	unsafe { lock_write_nt() };
	let rows = unsafe { (*core::ptr::addr_of_mut!(JIT_CACHE)).as_mut() }
		.and_then(|c| c.profile.as_mut())
		.map(|p| p.snapshot(now, cpu, pmu, force))
		.unwrap_or_default();
	JIT_LOCK.unlock_write();
	profile::nt::write(&rows);
}

pub unsafe fn flush_translations(base: u32, len: u32) {
	#[cfg(feature = "hw-profile")]
	profile::INVA.inc();
	let freed = unsafe {
		lock_write_nt();
		INVALIDATIONS.fetch_add(1, Ordering::Relaxed);
		if let Some(cache) = (*core::ptr::addr_of_mut!(JIT_CACHE)).as_mut() {
			cache.flush_range(base, len);
			CACHE_GENERATION.store(cache.generation(), Ordering::Release);
		}
		(*core::ptr::addr_of_mut!(FAST_EXPORTS)).remove_range(base, len);
		let freed = (*core::ptr::addr_of_mut!(AOT_REGISTRY))
			.as_mut()
			.map(|registry| registry.invalidate_range(base, len));
		JIT_LOCK.unlock_write();
		freed
	};
	if let Some(views) = freed {
		for base in views {
			unsafe { NtUnmapViewOfSection(CURRENT_PROCESS, base) };
		}
	}
}

/// Probe without holding the translation lock across I/O or guest memory
/// accesses. A racing flush requires a fresh lookup, even on a negative hit.
unsafe fn probe_aot(eip: u32, epoch: u32) -> bool {
	#[cfg(feature = "hw-profile")]
	profile::PROB.inc();
	let Some(mut probe) = image::probe(eip) else {
		return false;
	};
	let name = image::basename(probe.range.start);
	let include_heap = unsafe { (*core::ptr::addr_of!(FAST_HEAP_ADDRS)).is_some() };
	let dll_exports = name
		.as_deref()
		.and_then(FastDll::from_utf16_basename)
		.filter(|&d| !matches!(d, FastDll::Ntdll))
		.map(|dll| {
			let mut tmp = FastExportTable::new();
			tmp.register_pe_exports(&NativeMemory, probe.range.start, dll, include_heap);
			tmp
		});
	unsafe { lock_write_nt() };
	let mut retry = epoch != INVALIDATIONS.load(Ordering::Relaxed);
	let mut sidecar_registered = false;
	let mut fast_registered = false;
	if !retry && let Some(registry) = unsafe { (*core::ptr::addr_of_mut!(AOT_REGISTRY)).as_mut() } {
		retry = registry.is_eip_probed(eip);
		if !retry {
			#[cfg(feature = "hw-profile")]
			if let Some(ref name) = name
				&& let Some(cache) = unsafe { (*core::ptr::addr_of_mut!(JIT_CACHE)).as_mut() }
				&& let Some(p) = cache.profile.as_mut()
			{
				p.module(probe.range.start, probe.range.end, name);
			}
			registry.mark_probed_range(probe.range.start, probe.range.end);
			if let Some(extra) = dll_exports
				&& !extra.is_empty()
			{
				unsafe { (*core::ptr::addr_of_mut!(FAST_EXPORTS)).extend(extra) };
				fast_registered = true;
			}
			if let Some(sidecar) = &mut probe.sidecar {
				sidecar_registered = registry.register_image(
					sidecar.image.base,
					probe.range.start,
					&sidecar.header,
					sidecar.blocks.take(),
				);
			}
		}
	}
	JIT_LOCK.unlock_write();
	// Drop duplicate and rejected views outside the lock. The registry owns
	// successful mappings until flush_translations removes them.
	if sidecar_registered && let Some(sidecar) = probe.sidecar {
		#[cfg(feature = "hw-profile")]
		profile::SIDE.inc();
		let _base = sidecar.image.into_raw();
		#[cfg(feature = "profile")]
		log_hex("[wowppc] AOT guest/native/entries", &[
			probe.range.start,
			_base as u32,
			sidecar.header.entry_count,
		]);
	}
	retry || sidecar_registered || fast_registered
}

extern "C" fn aot_read_shared(addr: u32, bytes: u32) -> u64 {
	match bytes {
		1 => u64::from(NativeMemory.read_u8(addr)),
		2 => u64::from(NativeMemory.read_u16(addr)),
		4 => u64::from(NativeMemory.read_u32(addr)),
		8 => NativeMemory.read_u64(addr),
		_ => 0,
	}
}

struct NativeMemory;

#[inline(always)]
fn read_shared_byte(addr: u32) -> u8 {
	// PPC maps KUSER_SHARED_DATA at 0xFFFFE000. Only the guest sees the x86
	// machine type and executable syscall gate.
	let off = (addr & 0x0FFF) as usize;
	super::x86_shared_byte(off).unwrap_or_else(|| unsafe { *((0xFFFF_E000 | off) as *const u8) })
}

impl Memory for NativeMemory {
	#[inline(always)]
	fn read_u8(&self, addr: u32) -> u8 {
		if (addr & 0xFFFF_F000) == 0x7FFE_0000 {
			read_shared_byte(addr)
		} else {
			unsafe { *(addr as *const u8) }
		}
	}

	#[inline(always)]
	fn read_u16(&self, addr: u32) -> u16 {
		if (addr & 0xFFFF_F000) == 0x7FFE_0000 {
			u16::from_le_bytes([read_shared_byte(addr), read_shared_byte(addr + 1)])
		} else {
			unsafe { read_unaligned(addr as *const u16) }
		}
	}

	#[inline(always)]
	fn read_u32(&self, addr: u32) -> u32 {
		if (addr & 0xFFFF_F000) == 0x7FFE_0000 {
			u32::from_le_bytes([
				read_shared_byte(addr),
				read_shared_byte(addr + 1),
				read_shared_byte(addr + 2),
				read_shared_byte(addr + 3),
			])
		} else {
			unsafe { read_unaligned(addr as *const u32) }
		}
	}

	#[inline(always)]
	fn write_u8(&mut self, addr: u32, val: u8) {
		unsafe { *(addr as *mut u8) = val }
	}

	#[inline(always)]
	fn write_u16(&mut self, addr: u32, val: u16) {
		unsafe { write_unaligned(addr as *mut u16, val) }
	}

	#[inline(always)]
	fn write_u32(&mut self, addr: u32, val: u32) {
		unsafe { write_unaligned(addr as *mut u32, val) }
	}

	#[inline(always)]
	fn write_u64(&mut self, addr: u32, val: u64) {
		unsafe { write_unaligned(addr as *mut u64, val) }
	}

	#[inline(always)]
	fn write_u128(&mut self, addr: u32, val: u128) {
		unsafe { write_unaligned(addr as *mut u128, val) }
	}

	#[inline]
	fn atomic_cmpxchg32(&mut self, addr: u32, expected: u32, new: u32) -> Result<u32, u32> {
		if (addr & 3) == 0 {
			let cell = unsafe { &*(addr as *const AtomicU32) };
			cell.compare_exchange(expected, new, Ordering::SeqCst, Ordering::SeqCst)
		} else {
			let cur = self.read_u32(addr);
			if cur == expected {
				self.write_u32(addr, new);
				Ok(cur)
			} else {
				Err(cur)
			}
		}
	}

	#[inline]
	fn atomic_cmpxchg64(&mut self, addr: u32, expected: u64, new: u64) -> Result<u64, u64> {
		let (entry, _) = resolve_cmpxchg64_helper();
		let mut obs = 0u64;
		let exchanged = unsafe {
			wowppc_invoke_cmpxchg64_raw(
				entry,
				addr,
				expected as u32,
				(expected >> 32) as u32,
				new as u32,
				(new >> 32) as u32,
				&mut obs,
			)
		};
		if exchanged != 0 { Ok(obs) } else { Err(obs) }
	}

	#[inline]
	fn atomic_xadd32(&mut self, addr: u32, delta: u32) -> u32 {
		if (addr & 3) == 0 {
			let cell = unsafe { &*(addr as *const AtomicU32) };
			cell.fetch_add(delta, Ordering::SeqCst)
		} else {
			let cur = self.read_u32(addr);
			self.write_u32(addr, cur.wrapping_add(delta));
			cur
		}
	}

	#[inline]
	fn atomic_xchg32(&mut self, addr: u32, val: u32) -> u32 {
		if (addr & 3) == 0 {
			let cell = unsafe { &*(addr as *const AtomicU32) };
			cell.swap(val, Ordering::SeqCst)
		} else {
			let cur = self.read_u32(addr);
			self.write_u32(addr, val);
			cur
		}
	}
}

/// Pushes an x86 `KiUserExceptionDispatcher` frame (`[esp+0]=&er`,
/// `[esp+4]=&ctx`, followed by copies of `er` and `ctx`) onto `ctx.core.esp`
/// and redirects `cpu` to `x86_ntdll!KiUserExceptionDispatcher`.
pub unsafe fn push_x86_exception_frame(cpu: &mut CpuState, er: &ExceptionRecord, ctx: &X86Context) {
	let exc_disp = X86_USER_EXC_DISP.load(Ordering::Acquire);
	if exc_disp == 0 {
		log_hex(
			"[wowppc] missing KiUserExceptionDispatcher for code/addr:",
			&[er.exception_code, er.exception_address],
		);
		unsafe {
			let _ = NtTerminateProcess(CURRENT_PROCESS, er.exception_code as i32);
		}
		return;
	}
	let total =
		(8 + core::mem::size_of::<ExceptionRecord>() + core::mem::size_of::<X86Context>() + 15)
			& !15;
	let new_esp = ctx.core.esp.wrapping_sub(total as u32) & !15;
	let er_addr = new_esp + 8;
	let ctx_addr = er_addr + core::mem::size_of::<ExceptionRecord>() as u32;
	unsafe {
		write_unaligned(new_esp as *mut u32, er_addr);
		write_unaligned((new_esp + 4) as *mut u32, ctx_addr);
		write_unaligned(er_addr as *mut ExceptionRecord, *er);
		write_unaligned(ctx_addr as *mut X86Context, *ctx);
	}
	cpu.regs[REG_ESP] = new_esp;
	cpu.eip = exc_disp;
	// Clear DF and TF before entering the user exception dispatcher.
	cpu.eflags &= !(0x0000_0400 | TF);
}

unsafe fn dispatch_x86_exception(cpu: &mut CpuState, er: &ExceptionRecord) {
	let mut ctx = X86Context::zeroed();
	ctx.core.context_flags =
		CONTEXT_CONTROL | CONTEXT_INTEGER | CONTEXT_SEGMENTS | CONTEXT_FLOATING_POINT;
	cpu_to_x86_context(cpu, &mut ctx);
	unsafe {
		push_x86_exception_frame(cpu, er, &ctx);
	}
}

struct WowPpcHost {
	thread: *mut WowPpcThread,
	stop: bool,
	cb_return: Option<(u32, u32, i32)>,
}

impl BopHost for WowPpcHost {
	fn dispatch_bop(&mut self, cpu: &mut CpuState, bop_addr: u32) {
		let apc_ret = X86_APC_RET_TRAMPOLINE.load(Ordering::Acquire);
		if apc_ret != 0 && bop_addr == apc_ret {
			self.stop = true;
			return;
		}
		let pfn_ret = X86_PFN_RET_TRAMPOLINE.load(Ordering::Acquire);
		if pfn_ret != 0 && bop_addr == pfn_ret {
			// Return-value hook for GetWindowLongA/W(GWL_WNDPROC) and
			// GetClassLongA/W(GCL_WNDPROC): retail x86 user32.dll reads PPC
			// PFNs straight from shared gpsi without a syscall.
			let thread = unsafe { &mut *self.thread };
			if let Some(x86_pfn) = translate_ppc_user_pfn(cpu.regs[REG_EAX]) {
				cpu.regs[REG_EAX] = x86_pfn;
			}
			if thread.pfn_ret_depth > 0 {
				thread.pfn_ret_depth -= 1;
				cpu.eip = thread.pfn_ret_stack[thread.pfn_ret_depth as usize];
				return;
			}
		}
		unsafe {
			DbgPrint(
				c"wowppc: unexpected BOP at %08lx\n".as_ptr().cast::<u8>(),
				bop_addr,
			);
			NtTerminateProcess(CURRENT_PROCESS, STATUS_UNSUCCESSFUL);
		}
		cpu.eip = bop_addr;
		self.stop = true;
	}

	fn raise_interrupt(&mut self, cpu: &mut CpuState, vector: u32, _has_param: bool, _param: u32) {
		match vector {
			0x2E => unsafe {
				match dispatch_int2e(self.thread) {
					SyscallAction::Continue | SyscallAction::Redirected => {}
					SyscallAction::CallbackReturn {
						result,
						result_len,
						status,
					} => {
						self.cb_return = Some((result, result_len, status));
						self.stop = true;
					}
				}
			},
			0x2B => {
				// KiCallbackReturn: ecx = result, edx = result_len, eax =
				// status
				self.cb_return = Some((
					cpu.regs[REG_ECX],
					cpu.regs[REG_EDX],
					cpu.regs[REG_EAX] as i32,
				));
				self.stop = true;
			}
			0x2D => {
				// DebugService (DbgPrint / DbgLoadImageSymbols): always
				// followed by 0xCC.
				if cpu.regs[REG_EAX] == 1 {
					let ptr = cpu.regs[REG_ECX] as *const u8;
					let len = (cpu.regs[REG_EDX] as usize).min(240);
					if !ptr.is_null() && len > 0 {
						unsafe {
							DbgPrint(c"%.*s".as_ptr().cast::<u8>(), len as i32, ptr);
						}
					}
				}
				cpu.regs[REG_EAX] = 0;
				if unsafe { *(cpu.eip as *const u8) } == 0xCC {
					cpu.eip = cpu.eip.wrapping_add(1);
				}
			}
			0 => unsafe {
				let er = ExceptionRecord::new(STATUS_INTEGER_DIVIDE_BY_ZERO, cpu.eip);
				dispatch_x86_exception(cpu, &er);
			},
			1 => unsafe {
				let er = ExceptionRecord::new(STATUS_SINGLE_STEP, cpu.eip);
				dispatch_x86_exception(cpu, &er);
			},
			3 => unsafe {
				let er = ExceptionRecord::new(STATUS_BREAKPOINT, cpu.eip);
				dispatch_x86_exception(cpu, &er);
			},
			4 => unsafe {
				let er = ExceptionRecord::new(STATUS_INTEGER_OVERFLOW, cpu.eip);
				dispatch_x86_exception(cpu, &er);
			},
			6 => unsafe {
				let er = ExceptionRecord::new(STATUS_ILLEGAL_INSTRUCTION, cpu.eip);
				dispatch_x86_exception(cpu, &er);
			},
			_ => unsafe {
				log_hex("[wowppc] unhandled int/eip/esp:", &[
					vector,
					cpu.eip,
					cpu.regs[REG_ESP],
				]);
				NtTerminateProcess(CURRENT_PROCESS, STATUS_ILLEGAL_INSTRUCTION as i32);
			},
		}
	}
}

struct SimRunArgs {
	thread: *mut WowPpcThread,
	host: *mut WowPpcHost,
}

extern "C" fn wowppc_fast_sc_lock_slow() {
	unsafe { lock_read_nt() };
}

#[cfg(feature = "hw-profile")]
extern "C" fn wowppc_fast_sc_profile(num: u32) {
	profile::syscall(num);
}

unsafe fn init_fast_helpers() {
	unsafe {
		let ctx = &mut *core::ptr::addr_of_mut!(FAST_SC_CTX);
		ctx.lock_state = JIT_LOCK.state_ptr();
		ctx.cache_gen = CACHE_GENERATION.as_ptr();
		ctx.lock_slow_code = *(wowppc_fast_sc_lock_slow as *const () as *const u32);
		#[cfg(feature = "hw-profile")]
		{
			ctx.profile_code = *(wowppc_fast_sc_profile as *const () as *const u32);
		}
	}

	let lib = build_leaf_library();
	let byte_len = lib.code.len() * core::mem::size_of::<u32>();
	let mut base: *mut c_void = null_mut();
	let mut region = byte_len.next_multiple_of(0x1000);
	let st = unsafe {
		NtAllocateVirtualMemory(
			CURRENT_PROCESS,
			&mut base,
			0,
			&mut region,
			MEM_COMMIT | MEM_RESERVE,
			PAGE_EXECUTE_READWRITE,
		)
	};
	if st < 0 || base.is_null() {
		return;
	}
	unsafe {
		core::ptr::copy_nonoverlapping(lib.code.as_ptr(), base.cast::<u32>(), lib.code.len());
		flush_icache_range(base.cast::<u32>(), byte_len);
		const PAGE_EXECUTE_READ: u32 = 0x20;
		let mut prot_base = base;
		let mut prot_size = region;
		let mut old_prot = 0u32;
		let _ = NtProtectVirtualMemory(
			CURRENT_PROCESS,
			&mut prot_base,
			&mut prot_size,
			PAGE_EXECUTE_READ,
			&mut old_prot,
		);
		*core::ptr::addr_of_mut!(LEAF_ADDRS) = Some(lib.addresses(base as u32));
	}
}

/// Core AOT, JIT and interpreter loop, executed inside
/// `wowppc_call_guarded`.
unsafe extern "C" fn sim_loop_body(raw_arg: *mut c_void) {
	let args = unsafe { &*(raw_arg as *const SimRunArgs) };
	let thread_ptr = args.thread;
	let host_ptr = args.host;
	let mut mem = NativeMemory;
	let (cmpxchg64_code, _) = resolve_cmpxchg64_helper();
	let (syscall_code, _) = fast_syscall_helper();
	let helpers = JitHelpers {
		materialize_flags_code: materialize_flags_code_addr(),
		x87_code: unsafe { *(crate::cpu::fpu::block::execute as *const () as *const u32) },
		cmpxchg64_code,
		syscall_code,
		div64_code: unsafe { *(crate::jit::jit_div64_32 as *const () as *const u32) },
	};
	let block_helpers = crate::aot::blocks::BlockHelpers {
		materialize_flags: helpers.materialize_flags_code,
		x87: helpers.x87_code,
		cmpxchg64: helpers.cmpxchg64_code,
		syscall: helpers.syscall_code,
		div64: helpers.div64_code,
	};

	// Delay patching a direct JIT exit until the normal dispatcher has
	// handled hooks, sidecar discovery and the AOT lookup for its target.
	let mut pending_chain = None;
	#[cfg(feature = "hw-profile")]
	let mut poll = 0u32;
	loop {
		#[cfg(feature = "hw-profile")]
		{
			poll = poll.wrapping_add(1);
			if poll & 4095 == 0 {
				checkpoint(false);
			}
		}
		let chain = pending_chain.take();
		if unsafe { (*host_ptr).stop } {
			return;
		}
		let mut eip = unsafe { (*thread_ptr).cpu.eip };
		if let Some(x86_pfn) = translate_ppc_user_pfn(eip) {
			unsafe {
				(*thread_ptr).cpu.eip = x86_pfn;
			}
			eip = x86_pfn;
		}
		let hooked_get_long = if let Some(want_idx) = get_long_wndproc_index(eip) {
			unsafe {
				let t = &mut *thread_ptr;
				let esp = t.cpu.regs[REG_ESP];
				let n_index = read_unaligned((esp + 8) as *const i32);
				let tramp = X86_PFN_RET_TRAMPOLINE.load(Ordering::Acquire);
				if n_index == want_idx
					&& tramp != 0
					&& (t.pfn_ret_depth as usize) < t.pfn_ret_stack.len()
				{
					let real_ret = read_unaligned(esp as *const u32);
					t.pfn_ret_stack[t.pfn_ret_depth as usize] = real_ret;
					t.pfn_ret_depth += 1;
					write_unaligned(esp as *mut u32, tramp);
				}
			}
			true
		} else {
			false
		};
		let force_t0 = hooked_get_long
			|| unsafe {
				let t = &mut *thread_ptr;
				let f = t.force_interpret_one || (t.cpu.eflags & TF) != 0;
				t.force_interpret_one = false;
				f
			};
		let cpu = unsafe { &mut (*thread_ptr).cpu };
		if force_t0 {
			#[cfg(feature = "hw-profile")]
			profile::FORC.inc();
			if cpu.step(&mut mem, unsafe { &mut *host_ptr }) == StepOutcome::Unsimulate {
				unsafe { (*host_ptr).stop = true };
				return;
			}
			continue;
		}

		if step_gate(cpu, &mem, unsafe { &mut *host_ptr }) {
			continue;
		}

		unsafe { lock_read_nt() };
		let fast_kind = unsafe { (*core::ptr::addr_of!(FAST_EXPORTS)).lookup(eip) };
		let registry = unsafe { (*core::ptr::addr_of!(AOT_REGISTRY)).as_ref() };
		let aot_exit = if fast_kind.is_some() {
			None
		} else {
			registry.and_then(|r| unsafe {
				run_aot(r, cpu, aot_read_shared, |ip| {
					translate_ppc_user_pfn(ip).is_some()
						|| get_long_wndproc_index(ip).is_some()
						|| (*core::ptr::addr_of!(FAST_EXPORTS)).lookup(ip).is_some()
				})
			})
		};
		if let Some(reason) = aot_exit {
			#[cfg(feature = "hw-profile")]
			profile::LLVM.inc();
			JIT_LOCK.unlock_read();
			// The lifter leaves EIP on the BOP or unsupported instruction.
			// Let the interpreter advance it and issue any callbacks unlocked.
			if !matches!(reason, AOT_EXIT_BOP | AOT_EXIT_INTERPRET) {
				continue;
			}
		} else {
			let cache = unsafe { (*core::ptr::addr_of!(JIT_CACHE)).as_ref() };
			if let Some(cache) = cache
				&& let Some((entry, restore)) = cache.lookup_for_dispatch(eip)
			{
				let generation = cache.generation();
				let patch =
					chain.filter(|&(expected, _, target)| target == eip && expected == generation);
				if restore || patch.is_some() {
					JIT_LOCK.unlock_read();
					unsafe {
						lock_write_nt();
						if let Some(cache) = (*core::ptr::addr_of_mut!(JIT_CACHE)).as_mut() {
							if restore {
								cache.restore_index(generation, eip, entry);
							}
							if let Some((expected, slot, _)) = patch {
								cache.patch_chain_slot(
									expected,
									slot,
									eip,
									entry,
									flush_icache_range,
								);
							}
						}
					}
					JIT_LOCK.unlock_write();
					continue;
				}

				cache.prepare_returns(cpu);
				cpu.jit_in_code.store(IN_JIT, Ordering::Release);
				let exit = unsafe {
					jit_enter_ppc(
						entry,
						cpu,
						cache.dispatch_table_ptr(),
						BLOCK_BUDGET,
						JIT_LOCK.state_ptr(),
					)
				};
				cpu.jit_in_code.store(0, Ordering::Release);
				JIT_LOCK.unlock_read();
				#[cfg(feature = "hw-profile")]
				if let Some(counter) = profile::EXITS.get(exit.reason as usize) {
					counter.inc();
				}
				match exit.reason {
					EXIT_UNSIMULATE => {
						unsafe { (*host_ptr).stop = true };
						return;
					}
					EXIT_BOP => {
						unsafe { (*host_ptr).dispatch_bop(cpu, exit.payload) };
						continue;
					}
					EXIT_CHAIN => {
						pending_chain = Some((generation, exit.payload as usize, exit.next_eip));
						continue;
					}
					EXIT_NATIVE_EXC => {
						let mut er = unsafe { (*thread_ptr).native_exc };
						// Clear unwind bits so x86 SEH treats this as a fresh
						// first-chance exception at the intercepted export
						// entry.
						er.exception_flags &= !0x66;
						er.exception_address = cpu.eip;
						unsafe {
							dispatch_x86_exception(cpu, &er);
						}
						continue;
					}
					EXIT_INTERPRET => {}
					_ => continue,
				}
			} else {
				let epoch = INVALIDATIONS.load(Ordering::Relaxed);
				let have_jit = cache.is_some();
				let packed = registry.is_some_and(|r| r.has_blocks(eip));
				let probe = eip & 0xFFFF_F000 != 0x7FFE_0000
					&& registry.is_some_and(|r| !r.is_eip_probed(eip));
				JIT_LOCK.unlock_read();
				if probe {
					#[cfg(feature = "hw-profile")]
					let before = ticks();
					let retry = unsafe { probe_aot(eip, epoch) };
					#[cfg(feature = "hw-profile")]
					profile::PTIM.add(ticks().wrapping_sub(before));
					if retry {
						continue;
					}
				}

				// Fetch guest bytes outside the lock: an invalid EIP can fault.
				let compile = || {
					#[cfg(feature = "hw-profile")]
					let before = ticks();
					let result = compile_block(&mem, eip, helpers);
					#[cfg(feature = "hw-profile")]
					{
						profile::JTIM.add(ticks().wrapping_sub(before));
						profile::COMP.inc();
						if matches!(result, CompileOutcome::InterpretOne) {
							profile::SKIP.inc();
						}
					}
					result
				};
				let mut from_aot = false;
				let block = if !have_jit {
					CompileOutcome::InterpretOne
				} else if let Some(kind) = fast_kind
					&& let Some(leaves) = unsafe { (*core::ptr::addr_of!(LEAF_ADDRS)).as_ref() }
				{
					let heap_addrs = unsafe { (*core::ptr::addr_of!(FAST_HEAP_ADDRS)).as_ref() };
					CompileOutcome::Block(compile_fast_export(eip, kind, leaves, heap_addrs))
				} else if packed {
					#[cfg(feature = "hw-profile")]
					let before = ticks();
					unsafe { lock_write_nt() };
					let block = unsafe {
						(*core::ptr::addr_of_mut!(AOT_REGISTRY))
							.as_mut()
							.and_then(|registry| registry.block(eip, block_helpers))
					};
					JIT_LOCK.unlock_write();
					#[cfg(feature = "profile")]
					if block.is_some() {
						static HITS: AtomicU32 = AtomicU32::new(0);
						let n = HITS.fetch_add(1, Ordering::Relaxed) + 1;
						if n.is_power_of_two() {
							log_hex("[wowppc] AOT blocks/eip", &[n, eip]);
						}
					}
					from_aot = block.is_some();
					#[cfg(feature = "hw-profile")]
					{
						profile::ATIM.add(ticks().wrapping_sub(before));
						if !from_aot {
							profile::MISS.inc();
						}
					}
					block.map_or_else(compile, CompileOutcome::Block)
				} else {
					compile()
				};
				if let CompileOutcome::Block(buf) = block {
					#[cfg(feature = "hw-profile")]
					let before = ticks();
					unsafe { lock_write_nt() };
					let stale = epoch != INVALIDATIONS.load(Ordering::Relaxed);
					let mut installed = false;
					if !stale
						&& let Some(cache) =
							unsafe { (*core::ptr::addr_of_mut!(JIT_CACHE)).as_mut() }
						&& let Some(ppc) =
							cache.install_block_from(buf, from_aot, flush_icache_range)
					{
						CACHE_GENERATION.store(cache.generation(), Ordering::Release);
						installed = true;
						if let Some((expected, slot, target)) = chain
							&& target == eip
						{
							cache.patch_chain_slot(expected, slot, eip, ppc, flush_icache_range);
						}
					}
					JIT_LOCK.unlock_write();
					#[cfg(feature = "hw-profile")]
					{
						profile::ITIM.add(ticks().wrapping_sub(before));
						if stale {
							profile::RACE.inc();
						} else if !installed {
							profile::FAIL.inc();
						}
					}
					if stale || installed {
						continue;
					}
				}
			}
		}
		#[cfg(feature = "hw-profile")]
		profile::fallback(cpu.eip);
		if cpu.step_fallback(&mut mem, unsafe { &mut *host_ptr }) == StepOutcome::Unsimulate {
			unsafe { (*host_ptr).stop = true };
			return;
		}
	}
}

/// Runs `sim_loop_body` under a `PpcRecoveryFrame` so hardware faults inside
/// any execution tier unwind into `WowPpcPrepareForException` and
/// resume right here.
unsafe fn run_sim_loop_guarded(thread: *mut WowPpcThread, host: &mut WowPpcHost) {
	let mut rec = PpcRecoveryFrame::zeroed();
	let prev = unsafe { (*thread).recovery };
	rec.prev = prev;
	unsafe {
		(*thread).recovery = &mut rec;
	}
	let mut args = SimRunArgs {
		thread,
		host: host as *mut WowPpcHost,
	};
	while !host.stop {
		let _recovered = unsafe {
			wowppc_call_guarded(
				&mut rec,
				sim_loop_body,
				core::ptr::from_mut(&mut args).cast::<c_void>(),
			)
		};
	}
	unsafe {
		(*thread).recovery = prev;
	}
}

unsafe fn lookup_pe32_export(base: u32, wanted: &[u8]) -> Option<u32> {
	let e_lfanew = unsafe { read_unaligned((base + 0x3C) as *const u32) };
	let pe = base + e_lfanew;
	let exp_rva = unsafe { read_unaligned((pe + 24 + 96) as *const u32) };
	if exp_rva == 0 {
		return None;
	}
	let exp = base + exp_rva;
	let num_names = unsafe { read_unaligned((exp + 24) as *const u32) };
	let funcs = base + unsafe { read_unaligned((exp + 28) as *const u32) };
	let names = base + unsafe { read_unaligned((exp + 32) as *const u32) };
	let ords = base + unsafe { read_unaligned((exp + 36) as *const u32) };

	for i in 0..num_names {
		let name_rva = unsafe { read_unaligned((names + i * 4) as *const u32) };
		let ptr = (base + name_rva) as *const u8;
		let mut matches = true;
		for (j, &b) in wanted.iter().enumerate() {
			if unsafe { *ptr.add(j) } != b {
				matches = false;
				break;
			}
		}
		if matches && unsafe { *ptr.add(wanted.len()) } == 0 {
			let ord = u32::from(unsafe { read_unaligned((ords + i * 2) as *const u16) });
			let func_rva = unsafe { read_unaligned((funcs + ord * 4) as *const u32) };
			return Some(base + func_rva);
		}
	}
	None
}

unsafe fn map_x86_ntdll() -> Result<u32, i32> {
	let image = image::MappedImage::open(NTDLL_X86_PATH, VIEW_SHARE)?;
	let base = image.base;
	// The kernel reports machine mismatch even for a displaced x86 image.
	// LdrInitializeThunk needs absolute addresses before relocation.
	let pe = base as u32 + unsafe { read_unaligned(base.byte_add(0x3C).cast::<u32>()) };
	let preferred = unsafe { read_unaligned((pe + 24 + 28) as *const u32) };
	if base as u32 != preferred {
		const STATUS_CONFLICTING_ADDRESSES: i32 = 0xC000_0018u32 as i32;
		return Err(STATUS_CONFLICTING_ADDRESSES);
	}
	Ok(image.into_raw() as u32)
}

unsafe fn alloc_x86_stack() -> Result<(u32, u32, u32), i32> {
	let mut base: *mut c_void = null_mut();
	let mut size = X86_STACK_RESERVE;
	let st = unsafe {
		NtAllocateVirtualMemory(
			CURRENT_PROCESS,
			&mut base,
			0,
			&mut size,
			MEM_RESERVE,
			PAGE_READWRITE,
		)
	};
	if st < 0 {
		return Err(st);
	}
	let dealloc_base = base as u32;
	let stack_top = dealloc_base + size as u32;
	let commit_base = stack_top - X86_STACK_COMMIT as u32;
	let mut commit_ptr = commit_base as *mut c_void;
	let mut commit_sz = X86_STACK_COMMIT;
	let st = unsafe {
		NtAllocateVirtualMemory(
			CURRENT_PROCESS,
			&mut commit_ptr,
			0,
			&mut commit_sz,
			MEM_COMMIT,
			PAGE_READWRITE,
		)
	};
	if st < 0 {
		return Err(st);
	}
	// One guard page below committed stack so x86 `_chkstk` auto-grows cleanly.
	let mut guard_ptr = (commit_base - 0x1000) as *mut c_void;
	let mut guard_sz: usize = 0x1000;
	let _ = unsafe {
		NtAllocateVirtualMemory(
			CURRENT_PROCESS,
			&mut guard_ptr,
			0,
			&mut guard_sz,
			MEM_COMMIT,
			PAGE_READWRITE | PAGE_GUARD,
		)
	};
	Ok((dealloc_base, commit_base, stack_top))
}

/// Allocates a tiny 20-byte x86 entry wrapper:
///   call eax                  ; call EXE entry point
///   push eax                  ; ExitStatus
///   push -1                   ; NtCurrentProcess()
///   push 0                    ; dummy return address
///   lea edx, [esp + 4]        ; args pointer
///   mov eax, 0x0101           ; NtTerminateProcess
///   int 0x2e
///   jmp $
unsafe fn alloc_exit_trampoline() -> Result<u32, i32> {
	let mut base: *mut c_void = null_mut();
	let mut size: usize = 0x1000;
	let st = unsafe {
		NtAllocateVirtualMemory(
			CURRENT_PROCESS,
			&mut base,
			0,
			&mut size,
			MEM_COMMIT | MEM_RESERVE,
			PAGE_EXECUTE_READWRITE,
		)
	};
	if st < 0 {
		return Err(st);
	}
	const CODE: [u8; 40] = [
		0xFF, 0xD0, // call eax
		0x50, // push eax (ExitStatus)
		0x6A, 0xFF, // push -1 (NtCurrentProcess)
		0x6A, 0x00, // push 0 (dummy return)
		0x8D, 0x54, 0x24, 0x04, // lea edx, [esp + 4]
		0xB8, 0x01, 0x01, 0x00, 0x00, // mov eax, 0x0101 (NtTerminateProcess)
		0xCD, 0x2E, // int 0x2e
		0xEB, 0xFE, // jmp $
		0x90, 0x90, 0x90, 0x90, // pad to +24
		// +24: 8-byte BOP trampoline for translating PPC PFN return values.
		0xC4, 0xC4, 0x01, 0x00, 0x00, 0x00, 0x00, 0x00,
		// +32: 8-byte BOP trampoline for returning from WowPpcUserApc.
		0xC4, 0xC4, 0x02, 0x00, 0x00, 0x00, 0x00, 0x00,
	];
	unsafe {
		core::ptr::copy_nonoverlapping(CODE.as_ptr(), base.cast::<u8>(), CODE.len());
	}
	X86_PFN_RET_TRAMPOLINE.store((base as u32) + 24, Ordering::Release);
	X86_APC_RET_TRAMPOLINE.store((base as u32) + 32, Ordering::Release);
	Ok(base as u32)
}

/// Keep the smaller cache available on memory-constrained machines.
unsafe fn init_jit_cache(_peb: *mut u8) {
	for capacity in [CODE_CACHE_BYTES, 8 * 1024 * 1024, 4 * 1024 * 1024] {
		let mut buf: *mut c_void = null_mut();
		let mut size = capacity;
		let st = unsafe {
			NtAllocateVirtualMemory(
				CURRENT_PROCESS,
				&mut buf,
				0,
				&mut size,
				MEM_COMMIT | MEM_RESERVE,
				PAGE_EXECUTE_READWRITE,
			)
		};
		if st >= 0 && !buf.is_null() {
			let cache = JitCache::new(
				buf.cast::<u32>(),
				buf as u32,
				capacity / core::mem::size_of::<u32>(),
			);
			#[cfg(feature = "hw-profile")]
			let cache = {
				let exe = unsafe { read_unaligned(_peb.add(PEB_IMAGE_BASE_OFFSET).cast::<u32>()) };
				let mut cache = cache;
				cache.profile = profile::nt::start(buf as u32, capacity, exe);
				if cache.profile.is_some() {
					let helper = unsafe { *(profile::record_edge as *const () as *const u32) };
					cache.set_edge_helper(helper);
				}
				cache
			};
			unsafe {
				CACHE_GENERATION.store(cache.generation(), Ordering::Release);
				*core::ptr::addr_of_mut!(JIT_CACHE) = Some(cache);
			}
			return;
		}
	}
}

/// Resets loader/heap fields on the shared 32-bit PEB that native PPC `ntdll`
/// initialized before handing off to x86 `ntdll.dll`.
unsafe fn reset_peb_for_x86(peb: *mut u8) {
	unsafe {
		super::tune_guest_heap(peb);
		write_unaligned(peb.add(PEB_LDR_OFFSET).cast::<u32>(), 0);
		write_unaligned(peb.add(PEB_PROCESS_HEAP_OFFSET).cast::<u32>(), 0);
		write_unaligned(peb.add(PEB_FAST_PEB_LOCK_OFFSET).cast::<u32>(), 0);
		write_unaligned(peb.add(PEB_FAST_PEB_LOCK_ROUTINE_OFFSET).cast::<u32>(), 0);
		write_unaligned(peb.add(PEB_FAST_PEB_UNLOCK_ROUTINE_OFFSET).cast::<u32>(), 0);
		write_unaligned(peb.add(PEB_TLS_BITMAP_OFFSET).cast::<u32>(), 0);
		write_unaligned(peb.add(PEB_TLS_BITMAP_BITS_OFFSET).cast::<u32>(), 0);
		write_unaligned(peb.add(PEB_TLS_BITMAP_BITS_OFFSET + 4).cast::<u32>(), 0);
		write_unaligned(peb.add(PEB_NUMBER_OF_HEAPS_OFFSET).cast::<u32>(), 0);
		write_unaligned(peb.add(PEB_LOADER_LOCK_OFFSET).cast::<u32>(), 0);
		write_unaligned(peb.add(PEB_TLS_EXPANSION_BITMAP_OFFSET).cast::<u32>(), 0);
	}
}

unsafe fn enter_x86_ldr_init(
	teb: *mut u8,
	x86_ctx: &X86Context,
	stack_limit: u32,
	stack_base: u32,
	dealloc_base: u32,
	native_stack_limit: u32,
	native_stack_base: u32,
) -> ! {
	// Build x86 KiUserApcDispatcher stack layout:
	//   [esp + 0x00] = LdrInitializeThunk
	//   [esp + 0x04] = 0
	//   [esp + 0x08] = x86_ntdll_base
	//   [esp + 0x0C] = 0
	//   [esp + 0x10] = X86Context (716 bytes, passed to ZwContinue on return)
	let frame_size = (0x10 + core::mem::size_of::<X86Context>() as u32 + 15) & !15;
	let init_esp = x86_ctx.core.esp.wrapping_sub(frame_size) & !15;
	unsafe {
		write_unaligned(
			init_esp as *mut u32,
			X86_LDR_INIT_THUNK.load(Ordering::Acquire),
		);
		write_unaligned((init_esp + 4) as *mut u32, 0);
		write_unaligned(
			(init_esp + 8) as *mut u32,
			X86_NTDLL_BASE.load(Ordering::Acquire),
		);
		write_unaligned((init_esp + 12) as *mut u32, 0);
		write_unaligned((init_esp + 16) as *mut X86Context, *x86_ctx);
	}

	let mut thread = Box::new(WowPpcThread {
		cpu: CpuState::new(init_esp, teb as u32),
		stack_limit,
		stack_base,
		native_stack_limit,
		native_stack_base,
		in_native_call: 0,
		native_exc: ExceptionRecord::new(0, 0),
		recovery: null_mut(),
		force_interpret_one: false,
		pfn_ret_stack: [0; 8],
		pfn_ret_depth: 0,
	});
	thread.cpu.fast_sc_ctx = core::ptr::addr_of!(FAST_SC_CTX).cast::<c_void>();
	thread.cpu.eip = X86_USER_APC_DISP.load(Ordering::Acquire);
	let thread_ptr = &mut *thread as *mut WowPpcThread;
	unsafe {
		write_unaligned(teb.cast::<u32>(), 0xFFFF_FFFF); // ExceptionList = -1
		write_unaligned(teb.add(TEB_STACK_BASE_OFFSET).cast::<u32>(), stack_base);
		write_unaligned(teb.add(TEB_STACK_LIMIT_OFFSET).cast::<u32>(), stack_limit);
		write_unaligned(
			teb.add(TEB_DEALLOCATION_STACK_OFFSET).cast::<u32>(),
			dealloc_base,
		);
		write_unaligned(teb.add(TEB_VDM_OFFSET).cast::<u32>(), thread_ptr as u32);
	}

	let mut host = WowPpcHost {
		thread: thread_ptr,
		stop: false,
		cb_return: None,
	};
	unsafe {
		run_sim_loop_guarded(thread_ptr, &mut host);
		#[cfg(feature = "hw-profile")]
		checkpoint(true);
		NtTerminateProcess(CURRENT_PROCESS, 0);
	}
	loop {
		core::hint::spin_loop();
	}
}

unsafe fn take_pending_thread_from_ctx(ppc_ctx: *mut u8) -> Option<PendingThread> {
	if ppc_ctx.is_null() {
		return None;
	}
	let ptr = unsafe { read_unaligned(ppc_ctx.add(PPC_CTX_GPR4_OFFSET).cast::<u32>()) };
	let magic = unsafe { read_unaligned(ppc_ctx.add(PPC_CTX_GPR5_OFFSET).cast::<u32>()) };
	if magic != PENDING_THREAD_MAGIC || ptr == 0 {
		return None;
	}
	unsafe { PendingThread::take(ptr as *mut PendingThread) }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn WowPpcLdrpInitialize(ppc_ctx: *mut u8) -> ! {
	let teb = unsafe { nt_current_teb() };
	let peb = unsafe { read_unaligned(teb.add(TEB_PEB_OFFSET).cast::<u32>()) } as *mut u8;

	if !PROCESS_INITIALIZED.swap(true, Ordering::AcqRel) {
		// Pre-commit 128 KiB of the native PPC stack without PAGE_GUARD before
		// reassigning TEB->StackBase/StackLimit to the x86 stack, so win32k
		// KeUserModeCallback probes and native PPC SEH unwinds stay inside
		// committed stack bounds.
		let (native_stack_limit, native_stack_base) = unsafe {
			let native_base = read_unaligned(teb.add(TEB_STACK_BASE_OFFSET).cast::<u32>());
			let orig_limit = read_unaligned(teb.add(TEB_STACK_LIMIT_OFFSET).cast::<u32>());
			let native_dealloc =
				read_unaligned(teb.add(TEB_DEALLOCATION_STACK_OFFSET).cast::<u32>());
			let mut native_limit = orig_limit;
			if native_base > native_dealloc {
				let want = (native_base - native_dealloc).min(0x0002_0000);
				let mut commit_ptr = (native_base - want) as *mut c_void;
				let mut commit_sz = want as usize;
				if NtAllocateVirtualMemory(
					CURRENT_PROCESS,
					&mut commit_ptr,
					0,
					&mut commit_sz,
					MEM_COMMIT,
					PAGE_READWRITE,
				) >= 0
				{
					native_limit = native_limit.min(native_base - want);
				}
			}
			(native_limit, native_base)
		};

		// Create wowppc's private heap BEFORE clearing PEB->FastPebLock /
		// ProcessHeap.
		unsafe {
			init_private_heap();
			*core::ptr::addr_of_mut!(AOT_REGISTRY) = Some(AotRegistry::new());
			init_jit_cache(peb);
			init_fast_helpers();
		}

		let ntdll_base = match unsafe { map_x86_ntdll() } {
			Ok(b) => b,
			Err(st) => unsafe {
				log_hex("[wowppc] map ntdll failed:", &[st as u32]);
				NtTerminateProcess(CURRENT_PROCESS, st);
				loop {
					core::hint::spin_loop();
				}
			},
		};
		let ldr_init = match unsafe { lookup_pe32_export(ntdll_base, b"LdrInitializeThunk") } {
			Some(addr) => addr,
			None => unsafe {
				log_ascii("[wowppc] missing LdrInitializeThunk\n");
				NtTerminateProcess(CURRENT_PROCESS, STATUS_UNSUCCESSFUL);
				loop {
					core::hint::spin_loop();
				}
			},
		};
		let apc_disp = match unsafe { lookup_pe32_export(ntdll_base, b"KiUserApcDispatcher") } {
			Some(addr) => addr,
			None => unsafe {
				log_ascii("[wowppc] missing KiUserApcDispatcher\n");
				NtTerminateProcess(CURRENT_PROCESS, STATUS_UNSUCCESSFUL);
				loop {
					core::hint::spin_loop();
				}
			},
		};
		let exc_disp =
			unsafe { lookup_pe32_export(ntdll_base, b"KiUserExceptionDispatcher") }.unwrap_or(0);
		let cb_disp =
			unsafe { lookup_pe32_export(ntdll_base, b"KiUserCallbackDispatcher") }.unwrap_or(0);
		let exit_tramp = match unsafe { alloc_exit_trampoline() } {
			Ok(addr) => addr,
			Err(st) => unsafe {
				NtTerminateProcess(CURRENT_PROCESS, st);
				loop {
					core::hint::spin_loop();
				}
			},
		};
		X86_NTDLL_BASE.store(ntdll_base, Ordering::Release);
		X86_LDR_INIT_THUNK.store(ldr_init, Ordering::Release);
		X86_USER_APC_DISP.store(apc_disp, Ordering::Release);
		X86_USER_EXC_DISP.store(exc_disp, Ordering::Release);
		X86_USER_CB_DISP.store(cb_disp, Ordering::Release);
		X86_EXIT_TRAMPOLINE.store(exit_tramp, Ordering::Release);

		let (dealloc_base, stack_limit, stack_base) = match unsafe { alloc_x86_stack() } {
			Ok(s) => s,
			Err(st) => unsafe {
				NtTerminateProcess(CURRENT_PROCESS, st);
				loop {
					core::hint::spin_loop();
				}
			},
		};

		let mut exe_entry = if !ppc_ctx.is_null() {
			unsafe { read_unaligned(ppc_ctx.add(PPC_CTX_GPR3_OFFSET).cast::<u32>()) }
		} else {
			0
		};
		if exe_entry == 0 {
			let img_base = unsafe { read_unaligned(peb.add(PEB_IMAGE_BASE_OFFSET).cast::<u32>()) };
			let e_lfanew = unsafe { read_unaligned((img_base + 0x3C) as *const u32) };
			let ep_rva = unsafe { read_unaligned((img_base + e_lfanew + 24 + 16) as *const u32) };
			exe_entry = img_base + ep_rva;
		}

		unsafe {
			reset_peb_for_x86(peb);
		}
		// Probe native PPC SEH module lookup after clearing PEB->Ldr so older
		// ntdll.dll builds without the pctohdr WOWPPC fix gracefully fall back
		// to x86 heap code instead of breaking unwind.
		let heap_addrs = heap::resolve_fast_heap_addrs();
		let use_native_heap = heap::native_seh_ready(&heap_addrs);
		unsafe {
			if use_native_heap {
				*core::ptr::addr_of_mut!(FAST_HEAP_ADDRS) = Some(heap_addrs);
			}
			(*core::ptr::addr_of_mut!(FAST_EXPORTS)).register_pe_exports(
				&NativeMemory,
				ntdll_base,
				FastDll::Ntdll,
				use_native_heap,
			);
		}

		let mut x86_ctx = X86Context::zeroed();
		x86_ctx.core.context_flags =
			CONTEXT_CONTROL | CONTEXT_INTEGER | CONTEXT_SEGMENTS | CONTEXT_FLOATING_POINT;
		x86_ctx.core.eax = exe_entry;
		x86_ctx.core.ebx = peb as u32;
		x86_ctx.core.eip = exit_tramp;
		x86_ctx.core.esp = stack_base - 0x20;
		x86_ctx.core.eflags = 0x0000_0202;
		x86_ctx.core.seg_cs = u32::from(SEG_CS_DEFAULT);
		x86_ctx.core.seg_ds = u32::from(SEG_DS_DEFAULT);
		x86_ctx.core.seg_es = u32::from(SEG_DS_DEFAULT);
		x86_ctx.core.seg_ss = u32::from(SEG_DS_DEFAULT);
		x86_ctx.core.seg_fs = u32::from(SEG_FS_DEFAULT);
		x86_ctx.core.seg_gs = 0;

		unsafe {
			enter_x86_ldr_init(
				teb,
				&x86_ctx,
				stack_limit,
				stack_base,
				dealloc_base,
				native_stack_limit,
				native_stack_base,
			)
		}
	} else if let Some(pending) = unsafe { take_pending_thread_from_ctx(ppc_ctx) } {
		let native_stack_base =
			unsafe { read_unaligned(teb.add(TEB_STACK_BASE_OFFSET).cast::<u32>()) };
		let native_stack_limit =
			unsafe { read_unaligned(teb.add(TEB_STACK_LIMIT_OFFSET).cast::<u32>()) };
		let dealloc_base = pending.x86_teb.stack_allocation_base as u32;
		let stack_limit = pending.x86_teb.stack_limit as u32;
		let stack_base = pending.x86_teb.stack_base as u32;
		unsafe {
			enter_x86_ldr_init(
				teb,
				&pending.x86_ctx,
				stack_limit,
				stack_base,
				dealloc_base,
				native_stack_limit,
				native_stack_base,
			)
		}
	} else {
		unsafe {
			DbgPrint(
				c"wowppc: unexpected thread without stashed x86 context\n"
					.as_ptr()
					.cast::<u8>(),
			);
			NtTerminateProcess(CURRENT_PROCESS, STATUS_UNSUCCESSFUL);
		}
		loop {
			core::hint::spin_loop();
		}
	}
}

unsafe fn restore_ppc_recovery(ppc_ctx: &mut ContextPpc, rec: &PpcRecoveryFrame) {
	ppc_ctx.gpr[1] = rec.sp;
	ppc_ctx.gpr[2] = rec.toc;
	ppc_ctx.lr = rec.lr;
	ppc_ctx.cr = rec.cr;
	ppc_ctx.iar = rec.resume_iar;
	ppc_ctx.gpr[14..32].copy_from_slice(&rec.gpr);
	ppc_ctx.fpr[14..32].copy_from_slice(&rec.fpr);
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn WowPpcPrepareForException(
	exception_record: *mut c_void,
	context_record: *mut c_void,
) -> u8 {
	if exception_record.is_null() || context_record.is_null() {
		return 0;
	}
	let teb = unsafe { nt_current_teb() };
	let thread_ptr =
		unsafe { read_unaligned(teb.add(TEB_VDM_OFFSET).cast::<u32>()) } as *mut WowPpcThread;
	if thread_ptr.is_null() {
		return 0;
	}
	let thread = unsafe { &mut *thread_ptr };
	if thread.in_native_call != 0 {
		// Let native PPC RtlDispatchException run __try/__except/__finally
		// inside native ntdll.dll and our ..wowppc_fast_heap catch handler.
		return 0;
	}
	if thread.recovery.is_null() {
		return 0;
	}

	let er = unsafe { read_unaligned(exception_record.cast::<ExceptionRecord>()) };
	let ppc_ctx = unsafe { &mut *context_record.cast::<ContextPpc>() };
	let rec = unsafe { &*thread.recovery };

	#[cfg(feature = "hw-profile")]
	profile::FAUL.inc();
	let tier = thread.cpu.jit_in_code.swap(0, Ordering::AcqRel);
	if tier == IN_AOT {
		// LLVM keeps guest values in locals until the next sync point.
		// Retrying that interval could duplicate stores already performed.
		JIT_LOCK.unlock_read();
	} else if tier == IN_JIT {
		let (_, cas_range) = resolve_cmpxchg64_helper();
		let (_, sc_range) = fast_syscall_helper();
		let leaf_range = unsafe { (*core::ptr::addr_of!(LEAF_ADDRS)).as_ref() }
			.map_or(0..0, |l| l.range.clone());
		let ranges = [cas_range, sc_range, leaf_range];
		let rolled_back = unsafe {
			(*core::ptr::addr_of!(JIT_CACHE))
				.as_ref()
				.is_some_and(|c| c.rollback_context(&mut thread.cpu, ppc_ctx, &ranges))
		};
		JIT_LOCK.unlock_read();
		if !rolled_back {
			log_hex("[wowppc] JIT fault without fault entry iar/code:", &[
				ppc_ctx.iar,
				er.exception_code,
			]);
		}
		// Indirect register read of x86 KUSER_SHARED_DATA
		// (0x7FFE0000..0x7FFE0FFF) from JIT code: roll back and re-execute this
		// single instruction in Tier 0.
		if er.exception_code == STATUS_ACCESS_VIOLATION
			&& er.number_parameters >= 2
			&& (er.exception_information[1] & 0xFFFF_F000) == 0x7FFE_0000
		{
			#[cfg(feature = "hw-profile")]
			profile::RETR.inc();
			thread.force_interpret_one = true;
			unsafe {
				restore_ppc_recovery(ppc_ctx, rec);
			}
			return 1;
		}
	}

	// If x86 code jumped directly to a PPC gpsi->apfnClient* function pointer
	// (e.g. returned from GetWindowLong/GetClassLong), transparently redirect
	// EIP to x86 user32.dll's matching entry and resume without faulting.
	if er.exception_code == STATUS_ACCESS_VIOLATION
		&& let Some(x86_pfn) = translate_ppc_user_pfn(thread.cpu.eip)
	{
		thread.cpu.eip = x86_pfn;
		unsafe {
			restore_ppc_recovery(ppc_ctx, rec);
		}
		return 1;
	}

	let mut x86_er = er;
	x86_er.exception_address = thread.cpu.eip;
	unsafe {
		dispatch_x86_exception(&mut thread.cpu, &x86_er);
		restore_ppc_recovery(ppc_ctx, rec);
	}
	1
}

struct SavedX86State {
	regs: [u32; 8],
	eip: u32,
	eflags: u32,
	mxcsr: u32,
	xmm: [u128; 8],
	fpu: FloatingSaveArea,
}

impl SavedX86State {
	fn capture(cpu: &CpuState) -> Self {
		Self {
			regs: cpu.regs,
			eip: cpu.eip,
			eflags: cpu.eflags,
			mxcsr: cpu.mxcsr,
			xmm: cpu.xmm,
			fpu: cpu.fpu.to_floating_save_area(),
		}
	}

	fn restore(&self, cpu: &mut CpuState) {
		cpu.regs = self.regs;
		cpu.eip = self.eip;
		cpu.eflags = self.eflags;
		cpu.mxcsr = self.mxcsr;
		cpu.xmm = self.xmm;
		cpu.fpu.load_floating_save_area(&self.fpu);
	}
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn WowPpcUserCallback(
	api_number: u32,
	input_buffer: *mut c_void,
	input_length: u32,
) -> i32 {
	let cb_disp = X86_USER_CB_DISP.load(Ordering::Acquire);
	if cb_disp == 0 {
		return STATUS_UNSUCCESSFUL;
	}
	let teb = unsafe { nt_current_teb() };
	let thread_ptr =
		unsafe { read_unaligned(teb.add(TEB_VDM_OFFSET).cast::<u32>()) } as *mut WowPpcThread;
	if thread_ptr.is_null() {
		return STATUS_UNSUCCESSFUL;
	}

	// Skip win32k ClientLoadLibrary (0x42) callbacks carrying a native PPC
	// UserApiHook RVA (e.g. PPC uxtheme.dll ThemeInitApiHook at +0x20), since
	// that RVA does not match x86 SysWOW32\uxtheme.dll.
	if api_number == 0x42 && !input_buffer.is_null() && input_length >= 0x24 {
		let off_uah = unsafe { read_unaligned(input_buffer.cast::<u8>().add(0x20).cast::<u32>()) };
		if off_uah != 0 {
			let mut status_out = [0u32; 3]; // CALLBACKSTATUS { retval=0, cbOutput=0, pOutput=0 }
			return unsafe {
				NtCallbackReturn(
					status_out.as_mut_ptr().cast::<c_void>(),
					core::mem::size_of_val(&status_out) as u32,
					0,
				)
			};
		}
	}

	unsafe {
		ensure_user32_pfns();
	}

	// Translate any PPC gpsi->apfnClient* window-proc pointers inside the
	// callback's private input buffer copy to x86 user32.dll's equivalents.
	if !input_buffer.is_null() && input_length >= 4 && USER_PFNS_READY.load(Ordering::Acquire) {
		let words = (input_length / 4) as usize;
		let base = input_buffer.cast::<u32>();
		for i in 0..words {
			let ptr = unsafe { base.add(i) };
			let val = unsafe { read_unaligned(ptr) };
			if let Some(x86_pfn) = translate_ppc_user_pfn(val) {
				unsafe {
					write_unaligned(ptr, x86_pfn);
				}
			}
		}
	}

	// Save outer x86 state before reusing the thread's CpuState for the
	// callback.
	let saved = unsafe { SavedX86State::capture(&(*thread_ptr).cpu) };
	let saved_pfn_depth = unsafe { (*thread_ptr).pfn_ret_depth };

	// Build x86 KiUserCallbackDispatcher stack frame:
	//   [esp + 0]  = 0 (skipped by `add esp, 4`)
	//   [esp + 4]  = api_number (popped into edx)
	//   [esp + 8]  = input_buffer (arg 1 to
	// PEB->KernelCallbackTable[api_number])   [esp + 12] = input_length (arg 2)
	let cb_esp = saved.regs[REG_ESP].wrapping_sub(0x20) & !15;
	unsafe {
		write_unaligned(cb_esp as *mut u32, 0);
		write_unaligned((cb_esp + 4) as *mut u32, api_number);
		write_unaligned((cb_esp + 8) as *mut u32, input_buffer as u32);
		write_unaligned((cb_esp + 12) as *mut u32, input_length);
		let cpu = &mut (*thread_ptr).cpu;
		cpu.regs[REG_ESP] = cb_esp;
		cpu.eip = cb_disp;
		cpu.eflags &= !(0x0000_0400 | TF);
	}

	let mut host = WowPpcHost {
		thread: thread_ptr,
		stop: false,
		cb_return: None,
	};
	unsafe {
		run_sim_loop_guarded(thread_ptr, &mut host);
		// Restore outer x86 state BEFORE calling NtCallbackReturn, because
		// NtCallbackReturn unwinds the kernel callback stack and never returns
		// here.
		(*thread_ptr).pfn_ret_depth = saved_pfn_depth;
		saved.restore(&mut (*thread_ptr).cpu);
	}

	if let Some((result, result_len, status)) = host.cb_return {
		unsafe { NtCallbackReturn(result as *mut c_void, result_len, status) }
	} else {
		STATUS_UNSUCCESSFUL
	}
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn WowPpcUserApc(
	normal_context: u32,
	sys_arg1: u32,
	sys_arg2: u32,
	normal_routine: u32,
) {
	let apc_ret = X86_APC_RET_TRAMPOLINE.load(Ordering::Acquire);
	if apc_ret == 0 || normal_routine == 0 {
		return;
	}
	let teb = unsafe { nt_current_teb() };
	let thread_ptr =
		unsafe { read_unaligned(teb.add(TEB_VDM_OFFSET).cast::<u32>()) } as *mut WowPpcThread;
	if thread_ptr.is_null() {
		return;
	}

	let saved = unsafe { SavedX86State::capture(&(*thread_ptr).cpu) };
	let saved_pfn_depth = unsafe { (*thread_ptr).pfn_ret_depth };

	// Build x86 stdcall frame for NormalRoutine(NormalContext, SystemArgument1,
	// SystemArgument2) returning to the APC exit BOP trampoline.
	let apc_esp = saved.regs[REG_ESP].wrapping_sub(0x40) & !15;
	unsafe {
		write_unaligned(apc_esp as *mut u32, apc_ret);
		write_unaligned((apc_esp + 4) as *mut u32, normal_context);
		write_unaligned((apc_esp + 8) as *mut u32, sys_arg1);
		write_unaligned((apc_esp + 12) as *mut u32, sys_arg2);
		let cpu = &mut (*thread_ptr).cpu;
		cpu.regs[REG_ESP] = apc_esp;
		cpu.eip = normal_routine;
		cpu.eflags &= !(0x0000_0400 | TF);
	}

	let mut host = WowPpcHost {
		thread: thread_ptr,
		stop: false,
		cb_return: None,
	};
	unsafe {
		run_sim_loop_guarded(thread_ptr, &mut host);
		(*thread_ptr).pfn_ret_depth = saved_pfn_depth;
		saved.restore(&mut (*thread_ptr).cpu);
	}
}
