// SPDX-License-Identifier: GPL-2.0-only

//! Direct JIT-to-native PowerPC `ntdll.dll` bridge for XP SP1 heap exports.
//!
//! `..wowppc_fast_heap` unlocks `JIT_LOCK`, swaps `TEB->StackBase`/`StackLimit`
//! to the thread's native PowerPC stack bounds so native `ntdll.dll` SEH works,
//! invokes the native `Rtl*Heap` routine directly through its snapped IAT
//! descriptor, and returns directly to `JitCache`. Any uncaught native
//! exception (such as `HEAP_GENERATE_EXCEPTIONS` or `RtlSizeHeap(NULL)`)
//! unwinds through `wowppc_fast_heap_handler` (running every inner `ntdll.dll`
//! `__finally` block to release heap locks) and exits cleanly via
//! `EXIT_NATIVE_EXC` for x86 SEH dispatch.

use crate::{
	cpu::CpuState,
	jit::{EXIT_DISPATCH, EXIT_NATIVE_EXC, fast_exports::FastHeapAddresses},
	wowppc::{
		ExceptionRecord, TEB_STACK_BASE_OFFSET, TEB_STACK_LIMIT_OFFSET, TEB_VDM_OFFSET,
		exports::WowPpcThread,
		nt::{RtlPcToFileHeader, RtlUnwind, nt_current_teb},
	},
};
use core::{
	arch::global_asm,
	ffi::c_void,
	mem::offset_of,
	ptr::{null_mut, read_unaligned},
};

#[repr(C)]
struct RuntimeFunction {
	begin_address: u32,
	end_address: u32,
	exception_handler: u32,
	handler_data: u32,
	prolog_end_address: u32,
}

#[repr(C)]
pub struct DispatcherContext {
	control_pc: u32,
	function_entry: *const RuntimeFunction,
	establisher_frame: u32,
	context_record: *mut c_void,
}

const _: () = {
	assert!(offset_of!(CpuState, fast_sc_ctx) < 32768);
	assert!(offset_of!(CpuState, jit_in_code) < 32768);
	assert!(offset_of!(CpuState, suspend_req) < 32768);
	assert!(offset_of!(WowPpcThread, native_stack_limit) < 32768);
	assert!(offset_of!(WowPpcThread, native_stack_base) < 32768);
	assert!(offset_of!(WowPpcThread, in_native_call) < 32768);
};

// Direct pointers to native PowerPC ntdll.dll's snapped function descriptors
// (`{ code_va, ntdll_toc }`) from the IAT, bypassing IMGLUE thunks.
unsafe extern "C" {
	static __imp_RtlAllocateHeap: *const [u32; 2];
	static __imp_RtlFreeHeap: *const [u32; 2];
	static __imp_RtlReAllocateHeap: *const [u32; 2];
	static __imp_RtlSizeHeap: *const [u32; 2];
	static __imp_RtlLockHeap: *const [u32; 2];
	static __imp_RtlUnlockHeap: *const [u32; 2];
	static __imp_RtlGetUserInfoHeap: *const [u32; 2];
	static __imp_RtlSetUserValueHeap: *const [u32; 2];
	static __imp_RtlSetUserFlagsHeap: *const [u32; 2];

	fn wowppc_fast_heap_code_addr_raw() -> u32;
}

/// WinNT PowerPC `.pdata` exception handler for `..wowppc_fast_heap`.
/// Captures any uncaught native exception from `ntdll!Rtl*Heap` and unwinds
/// (executing every inner `ntdll.dll` `__finally` block) to
/// `.Lwowppc_fast_heap_catch`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn wowppc_fast_heap_handler(
	exception_record: *mut ExceptionRecord,
	establisher_frame: u32,
	_context_record: *mut c_void,
	dispatcher_context: *mut DispatcherContext,
) -> u32 {
	const EXCEPTION_UNWIND: u32 = 0x66;
	const EXCEPTION_CONTINUE_SEARCH: u32 = 1;

	if exception_record.is_null() || dispatcher_context.is_null() {
		return EXCEPTION_CONTINUE_SEARCH;
	}
	let er = unsafe { read_unaligned(exception_record) };
	if (er.exception_flags & EXCEPTION_UNWIND) != 0 {
		return EXCEPTION_CONTINUE_SEARCH;
	}
	let teb = unsafe { nt_current_teb() };
	let thread_ptr =
		unsafe { read_unaligned(teb.add(TEB_VDM_OFFSET).cast::<u32>()) } as *mut WowPpcThread;
	if thread_ptr.is_null() {
		return EXCEPTION_CONTINUE_SEARCH;
	}
	unsafe {
		(*thread_ptr).native_exc = er;
		let target_ip = (*(*dispatcher_context).function_entry).handler_data;
		RtlUnwind(
			establisher_frame as *mut c_void,
			target_ip as *mut c_void,
			exception_record.cast::<c_void>(),
			null_mut(),
		);
	}
	EXCEPTION_CONTINUE_SEARCH
}

// Called from JIT stubs via `bctrl` with:
//   - r3..r7  = up to 5 x86 stdcall arguments (preserved untouched until bctrl)
//   - r8      = native PPC ntdll.dll function descriptor ({ code_va, toc_va })
//   - r9      = x86 entry_eip (used as ExceptionAddress if native SEH escapes)
//   - r10     = pop_bytes (low 15 bits), sign bit forces a zero return
//   - r11     = x86 ret_eip (loaded from [R_ESP + 0] in the JIT stub)
//   - r13     = TEB, r14..r31 = JIT registers, r2 = wowppc.dll TOC
//   - JIT_LOCK reader lock held, cpu.jit_in_code == IN_JIT (1)
//
// Frame layout (144 bytes, 16-byte aligned; standard WinNT PPC prologue):
//   [r1 + 0..23]   WinNT PPC linkage area
//   [r1 + 24..55]  callee parameter save area
//   [r1 + 56]      saved r2 (wowppc.dll TOC)
//   [r1 + 60]      saved entry_eip
//   [r1 + 64]      saved pop_bytes
//   [r1 + 68]      saved ret_eip
//   [r1 + 72]      saved cache_gen
//   [r1 + 76]      saved live x86 TEB->StackBase
//   [r1 + 80]      saved live x86 TEB->StackLimit
//   [r1 + 84]      saved thread_ptr (TEB->Vdm)
//   [r1 + 136]     saved LR (written at -8(caller_sp) by prologue)
global_asm!(
	".section .rdata,\"dr\"",
	".p2align 2, 0x0",
	".globl wowppc_fast_heap_code_addr_raw",
	"wowppc_fast_heap_code_addr_raw:",
	".long ..wowppc_fast_heap_code_addr_raw",
	".long .toc",
	".text",
	".p2align 2, 0x0",
	"..wowppc_fast_heap:",
	"mflr 0",
	"stw 0, -8(1)",
	"stwu 1, -144(1)",
	".Lwowppc_fast_heap_prolog:",
	"stw 2, 56(1)",
	"stw 9, 60(1)",
	"stw 10, 64(1)",
	"stw 11, 68(1)",
	// Snapshot cache_gen, clear jit_in_code, unlock JIT_LOCK reader lock.
	// Only touches r0, r9, r10, r11, r12 so r3..r8 stay intact for the call.
	"lwz 11, {off_fast_sc_ctx}(22)",
	"lwz 12, 4(11)",
	"lwz 9, 0(12)",
	"stw 9, 72(1)",
	"sync",
	"li 0, 0",
	"stw 0, {off_jit_in_code}(22)",
	"lwz 12, 0(11)",
	".Lfast_heap_unlock:",
	"lwarx 9, 0, 12",
	"subi 9, 9, 1",
	"stwcx. 9, 0, 12",
	"bne- .Lfast_heap_unlock",
	// Swap TEB stack limits to the native PPC stack for RtlpGetStackLimits.
	"lwz 11, {off_teb_vdm}(13)",
	"stw 11, 84(1)",
	"lwz 9, {off_teb_sb}(13)",
	"lwz 10, {off_teb_sl}(13)",
	"stw 9, 76(1)",
	"stw 10, 80(1)",
	"lwz 9, {off_thr_nsb}(11)",
	"lwz 10, {off_thr_nsl}(11)",
	"stw 9, {off_teb_sb}(13)",
	"stw 10, {off_teb_sl}(13)",
	"li 0, 1",
	"stw 0, {off_thr_incall}(11)",
	// Direct call to native PPC ntdll!Rtl*Heap.
	"lwz 0, 0(8)",
	"lwz 2, 4(8)",
	"mtctr 0",
	"bctrl",
	// Normal return: restore wowppc TOC, in_native_call, and x86 stack limits.
	"lwz 2, 56(1)",
	"lwz 11, 84(1)",
	"lwz 5, 64(1)",
	"li 0, 0",
	"stw 0, {off_thr_incall}(11)",
	"lwz 9, 76(1)",
	"lwz 10, 80(1)",
	// A negative pop count requests NULL instead of RtlFreeHeap's BOOL.
	"srawi 0, 5, 31",
	"rlwinm 5, 5, 0, 17, 31",
	"stw 9, {off_teb_sb}(13)",
	"stw 10, {off_teb_sl}(13)",
	// Commit both results before a cache flush or suspend can send us
	// directly to the dispatcher.
	"andc 14, 3, 0",
	"add 18, 18, 5",
	// Relock JIT_LOCK reader lock.
	"lwz 11, {off_fast_sc_ctx}(22)",
	"lwz 12, 0(11)",
	".Lfast_heap_relock:",
	"lwarx 6, 0, 12",
	"cmpwi 6, 0",
	"blt- .Lfast_heap_relock_slow",
	"addi 6, 6, 1",
	"stwcx. 6, 0, 12",
	"bne- .Lfast_heap_relock",
	"isync",
	"b .Lfast_heap_check_gen",
	".Lfast_heap_relock_slow:",
	"lwz 0, 8(11)",
	"mtctr 0",
	"bctrl",
	"lwz 11, {off_fast_sc_ctx}(22)",
	".Lfast_heap_check_gen:",
	"lwz 12, 4(11)",
	"lwz 6, 0(12)",
	"lwz 7, 72(1)",
	"lwz 8, {off_suspend}(22)",
	"cmpw 6, 7",
	"bne- .Lfast_heap_bail",
	"cmpwi 8, 0",
	"bne- .Lfast_heap_bail",
	"li 0, 1",
	"stw 0, {off_jit_in_code}(22)",
	"lwz 3, 68(1)",
	"lwz 0, 136(1)",
	"mtlr 0",
	"addi 1, 1, 144",
	"blr",
	".Lfast_heap_bail:",
	"lwz 3, 68(1)",
	"li 4, {exit_dispatch}",
	"li 5, 0",
	"addi 1, 1, 144",
	"mtctr 31",
	"bctr",
	// Uncaught native SEH unwinds here after all inner ntdll __finally blocks.
	".Lwowppc_fast_heap_catch:",
	"lwz 2, 56(1)",
	"lwz 11, 84(1)",
	"li 0, 0",
	"stw 0, {off_thr_incall}(11)",
	"lwz 9, 76(1)",
	"lwz 10, 80(1)",
	"stw 9, {off_teb_sb}(13)",
	"stw 10, {off_teb_sl}(13)",
	"lwz 11, {off_fast_sc_ctx}(22)",
	"lwz 12, 0(11)",
	".Lfast_heap_exc_relock:",
	"lwarx 6, 0, 12",
	"cmpwi 6, 0",
	"blt- .Lfast_heap_exc_relock_slow",
	"addi 6, 6, 1",
	"stwcx. 6, 0, 12",
	"bne- .Lfast_heap_exc_relock",
	"isync",
	"b .Lfast_heap_exc_exit",
	".Lfast_heap_exc_relock_slow:",
	"lwz 0, 8(11)",
	"mtctr 0",
	"bctrl",
	".Lfast_heap_exc_exit:",
	"lwz 3, 60(1)",
	"li 4, {exit_native_exc}",
	"li 5, 0",
	"addi 1, 1, 144",
	"mtctr 31",
	"bctr",
	".Lwowppc_fast_heap_end:",
	".p2align 2, 0x0",
	".globl ..wowppc_fast_heap_code_addr_raw",
	"..wowppc_fast_heap_code_addr_raw:",
	"mflr 0",
	"bl 1f",
	"1:",
	"mflr 4",
	"mtlr 0",
	"addi 3, 4, ..wowppc_fast_heap - 1b",
	"blr",
	".section .pdata,\"dr\"",
	".p2align 2, 0x0",
	".long ..wowppc_fast_heap",
	".long .Lwowppc_fast_heap_end",
	".long wowppc_fast_heap_handler",
	".long .Lwowppc_fast_heap_catch",
	".long .Lwowppc_fast_heap_prolog",
	".text",
	off_fast_sc_ctx = const offset_of!(CpuState, fast_sc_ctx),
	off_jit_in_code = const offset_of!(CpuState, jit_in_code),
	off_suspend = const offset_of!(CpuState, suspend_req),
	off_teb_sb = const TEB_STACK_BASE_OFFSET,
	off_teb_sl = const TEB_STACK_LIMIT_OFFSET,
	off_teb_vdm = const TEB_VDM_OFFSET,
	off_thr_nsb = const offset_of!(WowPpcThread, native_stack_base),
	off_thr_nsl = const offset_of!(WowPpcThread, native_stack_limit),
	off_thr_incall = const offset_of!(WowPpcThread, in_native_call),
	exit_dispatch = const EXIT_DISPATCH,
	exit_native_exc = const EXIT_NATIVE_EXC,
);

/// Resolves the bridge entry address and the snapped native PPC `ntdll.dll`
/// descriptors for all redirected heap exports.
#[must_use]
pub fn resolve_fast_heap_addrs() -> FastHeapAddresses {
	unsafe {
		FastHeapAddresses {
			bridge_code: wowppc_fast_heap_code_addr_raw(),
			rtl_allocate_heap: __imp_RtlAllocateHeap as u32,
			rtl_free_heap: __imp_RtlFreeHeap as u32,
			rtl_reallocate_heap: __imp_RtlReAllocateHeap as u32,
			rtl_size_heap: __imp_RtlSizeHeap as u32,
			rtl_lock_heap: __imp_RtlLockHeap as u32,
			rtl_unlock_heap: __imp_RtlUnlockHeap as u32,
			rtl_get_user_info_heap: __imp_RtlGetUserInfoHeap as u32,
			rtl_set_user_value_heap: __imp_RtlSetUserValueHeap as u32,
			rtl_set_user_flags_heap: __imp_RtlSetUserFlagsHeap as u32,
		}
	}
}

/// Probes whether native PPC `ntdll.dll`'s `RtlPcToFileHeader` resolves both
/// `wowppc.dll` and native `ntdll.dll` once `PEB->Ldr` is cleared for x86.
/// Without that lookup, native PPC SEH inside `RtlFreeHeap` / lookasides /
/// `HEAP_GENERATE_EXCEPTIONS` cannot unwind cleanly.
#[must_use]
pub fn native_seh_ready(addrs: &FastHeapAddresses) -> bool {
	if addrs.bridge_code == 0 || addrs.rtl_allocate_heap == 0 {
		return false;
	}
	let ntdll_code = unsafe { (*(addrs.rtl_allocate_heap as *const [u32; 2]))[0] };
	if ntdll_code == 0 {
		return false;
	}
	let mut base1: *mut c_void = null_mut();
	let mut base2: *mut c_void = null_mut();
	let ok1 =
		unsafe { !RtlPcToFileHeader(addrs.bridge_code as *const c_void, &mut base1).is_null() };
	let ok2 = unsafe { !RtlPcToFileHeader(ntdll_code as *const c_void, &mut base2).is_null() };
	ok1 && ok2
}
