// SPDX-License-Identifier: GPL-2.0-only

extern crate alloc;
use crate::{
	cpu::{CpuState, REG_EAX, REG_EDX},
	jit::{ContextPpc, EXIT_DISPATCH, OFF_EFLAGS, OFF_EIP, OFF_REGS, intercepted_syscall_words},
	wowppc::{
		CURRENT_PROCESS, CURRENT_THREAD, ExceptionRecord, FNID_CALLWINDOWPROC, FNID_EDIT,
		GCL_WNDPROC, GWL_WNDPROC, InitialTeb, IoStatusBlock, MEM_COMMIT, MEM_RELEASE, MEM_RESERVE,
		ObjectAttributes, PAGE_READWRITE, PENDING_THREAD_MAGIC, PendingThread,
		STATUS_NOT_IMPLEMENTED, STATUS_OBJECT_NAME_NOT_FOUND, STATUS_OBJECT_PATH_NOT_FOUND,
		STATUS_SUCCESS, UnicodeString, X86Context,
		exports::{
			WowPpcThread, flush_translations, push_x86_exception_frame, set_gpsi,
			translate_ppc_user_pfn, translate_x86_user_pfn,
		},
		nt::{
			DbgPrint, NtAllocateVirtualMemory, NtFlushInstructionCache, NtFreeVirtualMemory,
			NtTerminateProcess, NtTestAlert, log_hex,
		},
		path::{
			is_known_dlls_path, is_ksecdd_path, is_svcctrl_start_event, redirect_system32_path,
		},
	},
};
use alloc::vec;
use core::{
	arch::global_asm,
	ffi::c_void,
	mem::offset_of,
	ptr::{copy_nonoverlapping, null_mut, read_unaligned, write_unaligned},
	sync::atomic::{AtomicU32, Ordering},
};

// XP SP1 x86 NT syscall indices match all 284 entries in the PPC systable.s.
pub const SYS_CALLBACK_RETURN: u32 = 0x0014;
pub const SYS_CLOSE: u32 = 0x0019;
pub const SYS_CONNECT_PORT: u32 = 0x001F;
pub const SYS_CONTINUE: u32 = 0x0020;
pub const SYS_CREATE_EVENT: u32 = 0x0023;
pub const SYS_CREATE_FILE: u32 = 0x0025;
pub const SYS_CREATE_THREAD: u32 = 0x0035;
pub const SYS_DEVICE_IO_CONTROL_FILE: u32 = 0x0042;
pub const SYS_FLUSH_INSTRUCTION_CACHE: u32 = 0x004E;
pub const SYS_FREE_VIRTUAL_MEMORY: u32 = 0x0053;
pub const SYS_GET_CONTEXT_THREAD: u32 = 0x0055;
pub const SYS_MAP_VIEW_OF_SECTION: u32 = 0x006C;
pub const SYS_OPEN_DIRECTORY_OBJECT: u32 = 0x0071;
pub const SYS_OPEN_FILE: u32 = 0x0074;
pub const SYS_OPEN_SECTION: u32 = 0x007D;
pub const SYS_QUERY_ATTRIBUTES_FILE: u32 = 0x008B;
pub const SYS_QUERY_DIRECTORY_FILE: u32 = 0x0091;
pub const SYS_QUERY_FULL_ATTRIBUTES_FILE: u32 = 0x0095;
pub const SYS_QUERY_INFORMATION_FILE: u32 = 0x0097;
pub const SYS_QUERY_SYSTEM_INFORMATION: u32 = 0x00AD;
pub const SYS_QUERY_VOLUME_INFORMATION_FILE: u32 = 0x00B3;
pub const SYS_RAISE_EXCEPTION: u32 = 0x00B5;
pub const SYS_REQUEST_WAIT_REPLY_PORT: u32 = 0x00C8;
pub const SYS_SECURE_CONNECT_PORT: u32 = 0x00D2;
pub const SYS_SET_CONTEXT_THREAD: u32 = 0x00D5;
pub const SYS_SET_INFORMATION_FILE: u32 = 0x00E0;
pub const SYS_SET_VOLUME_INFORMATION_FILE: u32 = 0x00F8;
pub const SYS_UNMAP_VIEW_OF_SECTION: u32 = 0x010B;
pub const SYS_USER_GET_CLASS_INFO: u32 = 0x1183;
pub const SYS_USER_GET_CPD: u32 = 0x118E;
pub const SYS_USER_INITIALIZE_CLIENT_PFN_ARRAYS: u32 = 0x11BF;
pub const SYS_USER_MESSAGE_CALL: u32 = 0x11CC;
pub const SYS_USER_REGISTER_CLASS_EX_WOW: u32 = 0x11E8;
pub const SYS_USER_SET_CLASS_LONG: u32 = 0x11FA;
pub const SYS_USER_SET_WINDOW_LONG: u32 = 0x1220;

static CSR_REMOTE_DELTA: AtomicU32 = AtomicU32::new(0);
static KSECDD_RNG_SEQ: AtomicU32 = AtomicU32::new(1);

// Synthetic handle returned when `\Device\KsecDD` is absent on XP PPC so
// `advapi32!RtlGenRandom` / `rpcrt4!UuidCreate` / `ole32!DllMain` succeed.
const KSECDD_SYNTH_HANDLE: u32 = 0x7F5E_CDD0;
const IOCTL_KSEC_RNG: u32 = 0x0039_0008;
const IOCTL_KSEC_RNG_REKEY: u32 = 0x0039_000C;
const STATUS_ACCESS_DENIED: i32 = 0xC000_0022u32 as i32;

unsafe fn fill_ksecdd_random(dst: *mut u8, len: usize, tsc: u64) {
	let seq = KSECDD_RNG_SEQ.fetch_add(1, Ordering::Relaxed);
	let lo = unsafe { read_unaligned(0xFFFF_E008 as *const u32) };
	let hi = unsafe { read_unaligned(0xFFFF_E00C as *const u32) };
	let mut state = ((u64::from(hi) << 32) | u64::from(lo))
		^ tsc.rotate_left(17)
		^ (u64::from(seq).wrapping_mul(0x9E37_79B9_7F4A_7C15));
	if state == 0 {
		state = 0xA5A5_5A5A_1234_5678;
	}
	let mut off = 0usize;
	while off < len {
		state = state.wrapping_add(0x9E37_79B9_7F4A_7C15);
		let mut z = state;
		z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
		z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
		z ^= z >> 31;
		let bytes = z.to_le_bytes();
		let take = (len - off).min(8);
		for (i, &b) in bytes[..take].iter().enumerate() {
			unsafe {
				*dst.add(off + i) = b;
			}
		}
		off += take;
	}
}

pub const MAX_SYSCALL_WORDS: u32 = 18;

pub enum SyscallAction {
	Continue,
	Redirected,
	CallbackReturn {
		result: u32,
		result_len: u32,
		status: i32,
	},
}

/// Shared addresses read by `wowppc_fast_syscall` through
/// `CpuState.fast_sc_ctx`.
#[repr(C)]
pub struct FastSyscallCtx {
	pub lock_state: *const u32,
	pub cache_gen: *const u32,
	pub lock_slow_code: u32,
	pub profile_code: u32,
}

unsafe impl Sync for FastSyscallCtx {}

const _: () = {
	assert!(offset_of!(FastSyscallCtx, lock_state) == 0);
	assert!(offset_of!(FastSyscallCtx, cache_gen) == 4);
	assert!(offset_of!(FastSyscallCtx, lock_slow_code) == 8);
	assert!(offset_of!(FastSyscallCtx, profile_code) == 12);
	assert!(offset_of!(CpuState, fast_sc_ctx) < 32768);
	assert!(offset_of!(CpuState, jit_in_code) < 32768);
	assert!(offset_of!(CpuState, suspend_req) < 32768);
};

unsafe extern "C" {
	fn wowppc_raw_syscall_raw(num: u32, args: *const u32, words: u32) -> i32;
	fn wowppc_fast_syscall_bounds(out_bounds: *mut [u32; 3]);
}

/// Returns `(entry_va, load_fault_range)` for the JIT/AOT fast-path syscall
/// helper. Faults inside `load_fault_range` happen while `JIT_LOCK` is held
/// and `LR = bctrl + 4`, so `WowPpcPrepareForException` rolls back cleanly to
/// the x86 syscall stub entry.
pub fn fast_syscall_helper() -> (u32, core::ops::Range<u32>) {
	let mut bounds = [0u32; 3];
	unsafe { wowppc_fast_syscall_bounds(&mut bounds) };
	(bounds[0], bounds[1]..bounds[2])
}

// Direct JIT/AOT pass-through syscall helper.
//
// Called from JIT/AOT code via `bctrl` with:
//   - r3 = XP SP1 syscall number (0..=0x129A)
//   - r4 = exact argument word count (0..=18)
//   - r18 (R_ESP) = 4-byte aligned x86 stack pointer (return address at
//     [r18+0])
//   - r22 (R_CPU) = &mut CpuState (with fast_sc_ctx populated)
//   - r2  = wowppc.dll TOC, r31 (R_EXIT) = trampoline exit, LR = bctrl + 4
//   - JIT_LOCK reader lock held, cpu.jit_in_code == IN_JIT (1)
//
// Frame layout (160 bytes, 16-byte aligned):
//   [r1 + 0..56]    WinNT PPC linkage + parameter save area (callee-owned)
//   [r1 + 56..96]   syscall stack args 9..18 (read by KiSystemServiceDispatch)
//   [r1 + 96..128]  syscall reg args 0..7 (private across lock_slow/profile
// calls)   [r1 + 128]      saved LR (bctrl + 4)
//   [r1 + 132]      saved r2 (TOC)
//   [r1 + 136]      saved popped_ret ([r18 + 0])
//   [r1 + 140]      saved pop_bytes = (arg_words + 1) * 4
//   [r1 + 144]      saved cache_gen
//   [r1 + 148]      saved num
//   [r1 + 152]      saved arg_words
global_asm!(
	".section .rdata,\"dr\"",
	".p2align 2, 0x0",
	".globl wowppc_fast_syscall_bounds",
	"wowppc_fast_syscall_bounds:",
	".long ..wowppc_fast_syscall_bounds",
	".long .toc",
	".text",
	".p2align 2, 0x0",
	"..wowppc_fast_syscall:",
	"stwu 1, -160(1)",
	"mflr 0",
	"stw 0, 128(1)",
	"stw 2, 132(1)",
	"stw 3, 148(1)",
	"stw 4, 152(1)",
	"addi 5, 4, 1",
	"slwi 5, 5, 2",
	"stw 5, 140(1)",
	".Lwowppc_fast_sc_load_start:",
	"lwz 5, 0(18)",
	"stw 5, 136(1)",
	"cmpwi 4, 8",
	"ble .Lfast_sc_reg_copy",
	"subi 0, 4, 8",
	"mtctr 0",
	"addi 11, 18, 32",
	"addi 12, 1, 52",
	".Lfast_sc_stk_loop:",
	"lwzu 0, 4(11)",
	"stwu 0, 4(12)",
	"bdnz .Lfast_sc_stk_loop",
	".Lfast_sc_reg_copy:",
	"cmpwi 4, 0",
	"beq .Lfast_sc_load_done",
	"mr 5, 4",
	"cmpwi 5, 8",
	"ble .Lfast_sc_reg_cnt",
	"li 5, 8",
	".Lfast_sc_reg_cnt:",
	"mtctr 5",
	"mr 11, 18",
	"addi 12, 1, 92",
	".Lfast_sc_reg_loop:",
	"lwzu 0, 4(11)",
	"stwu 0, 4(12)",
	"bdnz .Lfast_sc_reg_loop",
	".Lfast_sc_load_done:",
	".Lwowppc_fast_sc_load_end:",
	"lwz 11, {off_fast_sc_ctx}(22)",
	"lwz 12, 4(11)",
	"lwz 6, 0(12)",
	"stw 6, 144(1)",
	"stw 14, {off_r0}(22)",
	"stw 15, {off_r1}(22)",
	"stw 16, {off_r2}(22)",
	"stw 17, {off_r3}(22)",
	"stw 18, {off_r4}(22)",
	"stw 19, {off_r5}(22)",
	"stw 20, {off_r6}(22)",
	"stw 21, {off_r7}(22)",
	"lwz 5, 136(1)",
	"stw 5, {off_eip}(22)",
	"stw 23, {off_efl}(22)",
	"sync",
	"li 0, 0",
	"stw 0, {off_jit_in_code}(22)",
	"lwz 12, 0(11)",
	".Lfast_sc_unlock:",
	"lwarx 6, 0, 12",
	"subi 6, 6, 1",
	"stwcx. 6, 0, 12",
	"bne- .Lfast_sc_unlock",
	"lwz 0, 12(11)",
	"cmpwi 0, 0",
	"beq+ .Lfast_sc_no_prof",
	"mtctr 0",
	"lwz 3, 148(1)",
	"bctrl",
	".Lfast_sc_no_prof:",
	"lwz 2, 148(1)",
	"lwz 12, 152(1)",
	"li 3, 0",
	"li 4, 0",
	"li 5, 0",
	"li 6, 0",
	"li 7, 0",
	"li 8, 0",
	"li 9, 0",
	"li 10, 0",
	"cmpwi 12, 1",
	"blt .Lfast_sc_do",
	"lwz 3, 96(1)",
	"cmpwi 12, 2",
	"blt .Lfast_sc_do",
	"lwz 4, 100(1)",
	"cmpwi 12, 3",
	"blt .Lfast_sc_do",
	"lwz 5, 104(1)",
	"cmpwi 12, 4",
	"blt .Lfast_sc_do",
	"lwz 6, 108(1)",
	"cmpwi 12, 5",
	"blt .Lfast_sc_do",
	"lwz 7, 112(1)",
	"cmpwi 12, 6",
	"blt .Lfast_sc_do",
	"lwz 8, 116(1)",
	"cmpwi 12, 7",
	"blt .Lfast_sc_do",
	"lwz 9, 120(1)",
	"cmpwi 12, 8",
	"blt .Lfast_sc_do",
	"lwz 10, 124(1)",
	".Lfast_sc_do:",
	"bl .Lfast_sc_trap",
	"lwz 2, 132(1)",
	"mr 14, 3",
	"addi 16, 18, 4",
	"lwz 5, 140(1)",
	"add 18, 18, 5",
	"lwz 11, {off_fast_sc_ctx}(22)",
	"lwz 12, 0(11)",
	".Lfast_sc_relock:",
	"lwarx 6, 0, 12",
	"cmpwi 6, 0",
	"blt- .Lfast_sc_relock_slow",
	"addi 6, 6, 1",
	"stwcx. 6, 0, 12",
	"bne- .Lfast_sc_relock",
	"isync",
	"b .Lfast_sc_check_gen",
	".Lfast_sc_relock_slow:",
	"lwz 0, 8(11)",
	"mtctr 0",
	"bctrl",
	"lwz 11, {off_fast_sc_ctx}(22)",
	".Lfast_sc_check_gen:",
	"lwz 12, 4(11)",
	"lwz 6, 0(12)",
	"lwz 7, 144(1)",
	"lwz 8, {off_suspend}(22)",
	"cmpw 6, 7",
	"bne- .Lfast_sc_bail",
	"cmpwi 8, 0",
	"bne- .Lfast_sc_bail",
	"li 0, 1",
	"stw 0, {off_jit_in_code}(22)",
	"lwz 3, 136(1)",
	"lwz 0, 128(1)",
	"mtlr 0",
	"addi 1, 1, 160",
	"blr",
	".Lfast_sc_bail:",
	"lwz 3, 136(1)",
	"li 4, {exit_dispatch}",
	"li 5, 0",
	"addi 1, 1, 160",
	"mtctr 31",
	"bctr",
	".Lfast_sc_trap:",
	"sc",
	"blr",
	".p2align 2, 0x0",
	".globl ..wowppc_fast_syscall_bounds",
	"..wowppc_fast_syscall_bounds:",
	"mflr 0",
	"bl 1f",
	"1:",
	"mflr 4",
	"mtlr 0",
	"addi 5, 4, ..wowppc_fast_syscall - 1b",
	"addi 6, 4, .Lwowppc_fast_sc_load_start - 1b",
	"addi 7, 4, .Lwowppc_fast_sc_load_end - 1b",
	"stw 5, 0(3)",
	"stw 6, 4(3)",
	"stw 7, 8(3)",
	"blr",
	off_fast_sc_ctx = const offset_of!(CpuState, fast_sc_ctx),
	off_r0 = const OFF_REGS,
	off_r1 = const OFF_REGS + 4,
	off_r2 = const OFF_REGS + 8,
	off_r3 = const OFF_REGS + 12,
	off_r4 = const OFF_REGS + 16,
	off_r5 = const OFF_REGS + 20,
	off_r6 = const OFF_REGS + 24,
	off_r7 = const OFF_REGS + 28,
	off_eip = const OFF_EIP,
	off_efl = const OFF_EFLAGS,
	off_jit_in_code = const offset_of!(CpuState, jit_in_code),
	off_suspend = const offset_of!(CpuState, suspend_req),
	exit_dispatch = const EXIT_DISPATCH,
);

// Generic NT / Win32k PowerPC syscall trampoline.
//
// `KiSystemService` (real0.s) expects:
//   - r2 = syscall number (0..283 for ntoskrnl, 0x1000..0x129A for win32k)
//   - r3..r10 = first 8 arguments
//   - [r1 + 56 .. r1 + 96] = arguments 9..18
//   - LR = return address after `sc` (kernel `rfi`s to `LR`, NOT `SRR0`!)
global_asm!(
	".section .rdata,\"dr\"",
	".p2align 2, 0x0",
	".globl wowppc_raw_syscall_raw",
	"wowppc_raw_syscall_raw:",
	".long ..wowppc_raw_syscall_raw",
	".long .toc",
	".text",
	".p2align 2, 0x0",
	".globl ..wowppc_raw_syscall_raw",
	"..wowppc_raw_syscall_raw:",
	"stwu 1, -128(1)",
	"mflr 0",
	"stw 2, 104(1)",
	"stw 0, 108(1)",
	// Copy args[8..words] to [r1 + 56 ..] when words > 8.
	"cmpwi 5, 8",
	"ble 2f",
	"subi 0, 5, 8",
	"mtctr 0",
	"addi 11, 4, 28",
	"addi 12, 1, 52",
	"1:",
	"lwzu 0, 4(11)",
	"stwu 0, 4(12)",
	"bdnz 1b",
	"2:",
	"mr 2, 3",
	"mr 11, 4",
	"mr 12, 5",
	"li 3, 0",
	"li 4, 0",
	"li 5, 0",
	"li 6, 0",
	"li 7, 0",
	"li 8, 0",
	"li 9, 0",
	"li 10, 0",
	"cmpwi 12, 1",
	"blt 3f",
	"lwz 3, 0(11)",
	"cmpwi 12, 2",
	"blt 3f",
	"lwz 4, 4(11)",
	"cmpwi 12, 3",
	"blt 3f",
	"lwz 5, 8(11)",
	"cmpwi 12, 4",
	"blt 3f",
	"lwz 6, 12(11)",
	"cmpwi 12, 5",
	"blt 3f",
	"lwz 7, 16(11)",
	"cmpwi 12, 6",
	"blt 3f",
	"lwz 8, 20(11)",
	"cmpwi 12, 7",
	"blt 3f",
	"lwz 9, 24(11)",
	"cmpwi 12, 8",
	"blt 3f",
	"lwz 10, 28(11)",
	"3:",
	"bl 4f",
	"lwz 2, 104(1)",
	"lwz 0, 108(1)",
	"mtlr 0",
	"addi 1, 1, 128",
	"blr",
	"4:",
	"sc",
	"blr",
);

#[inline]
pub unsafe fn raw_syscall(num: u32, args: *const u32, words: u32) -> i32 {
	unsafe { wowppc_raw_syscall_raw(num, args, words.min(MAX_SYSCALL_WORDS)) }
}

/// Computes how many 32-bit arg words are safely readable at `arg_ptr` without
/// crossing `stack_base` when `arg_ptr` lies inside the x86 stack.
#[inline]
fn safe_arg_words(arg_ptr: u32, stack_limit: u32, stack_base: u32) -> u32 {
	if arg_ptr >= stack_limit && arg_ptr < stack_base {
		let avail = (stack_base - arg_ptr) / 4;
		avail.min(MAX_SYSCALL_WORDS)
	} else {
		MAX_SYSCALL_WORDS
	}
}

/// Captures `CpuState` into a 716-byte XP x86 `CONTEXT`.
pub fn cpu_to_x86_context(cpu: &CpuState, out: &mut X86Context) {
	cpu.save_context(&mut out.core);
}

/// Applies a 716-byte XP x86 `CONTEXT` to `CpuState`.
pub fn x86_context_to_cpu(ctx: &X86Context, cpu: &mut CpuState) {
	cpu.load_context(&ctx.core);
}

/// Extracts UTF-16 slice from a guest `OBJECT_ATTRIBUTES` pointer.
unsafe fn oa_name_slice<'a>(oa_ptr: u32) -> Option<(&'a ObjectAttributes, &'a [u16])> {
	if oa_ptr == 0 {
		return None;
	}
	let oa = unsafe { &*(oa_ptr as *const ObjectAttributes) };
	if oa.object_name.is_null() {
		return None;
	}
	let us = unsafe { &*oa.object_name };
	if us.buffer.is_null() || us.length == 0 {
		return None;
	}
	let len = (us.length / 2) as usize;
	let slice = unsafe { core::slice::from_raw_parts(us.buffer, len) };
	Some((oa, slice))
}

const STATUS_BUFFER_OVERFLOW: i32 = 0x8000_0005u32 as i32;

/// Runs an I/O query/set syscall whose buffer at `args[buf_idx]` (`len` at
/// `args[len_idx]`) may only be 4-byte aligned on x86, while PowerPC XP
/// `iomgr` probes `IopQuerySetAlignmentRequirement` (8-byte alignment for
/// structs containing `LARGE_INTEGER`).
unsafe fn dispatch_with_aligned_io_buf(
	num: u32,
	args: *const u32,
	words: u32,
	buf_idx: usize,
	len_idx: usize,
	is_output: bool,
) -> i32 {
	let buf_ptr = unsafe { read_unaligned(args.add(buf_idx)) };
	let len = unsafe { read_unaligned(args.add(len_idx)) } as usize;
	if buf_ptr == 0 || (buf_ptr & 7) == 0 || len == 0 || len > 0x0010_0000 {
		return unsafe { raw_syscall(num, args, words) };
	}

	let mut local_args = [0u32; MAX_SYSCALL_WORDS as usize];
	let count = words.min(MAX_SYSCALL_WORDS) as usize;
	for i in 0..count {
		local_args[i] = unsafe { read_unaligned(args.add(i)) };
	}

	let mut stack_buf = [0u64; 512];
	let mut heap_buf;
	let aligned_ptr: *mut u8 = if len <= core::mem::size_of_val(&stack_buf) {
		stack_buf.as_mut_ptr().cast::<u8>()
	} else {
		heap_buf = vec![0u64; len.div_ceil(8)];
		heap_buf.as_mut_ptr().cast::<u8>()
	};

	if !is_output {
		unsafe {
			copy_nonoverlapping(buf_ptr as *const u8, aligned_ptr, len);
		}
	}
	local_args[buf_idx] = aligned_ptr as u32;
	let st = unsafe { raw_syscall(num, local_args.as_ptr(), words) };
	if is_output && (st >= 0 || st == STATUS_BUFFER_OVERFLOW) {
		unsafe {
			copy_nonoverlapping(aligned_ptr, buf_ptr as *mut u8, len);
		}
	}
	st
}

/// Calls a file/object syscall whose `OBJECT_ATTRIBUTES*` sits at
/// `args[oa_idx]`, redirecting `\System32\` -> `\SysWOW32\` first and falling
/// back to the original path if the `SysWOW32` file does not exist.
unsafe fn dispatch_with_syswow32_redirect(
	num: u32,
	args: *const u32,
	words: u32,
	oa_idx: usize,
) -> i32 {
	let oa_ptr = unsafe { read_unaligned(args.add(oa_idx)) };
	if let Some((oa, name)) = unsafe { oa_name_slice(oa_ptr) } {
		if is_known_dlls_path(name) {
			return STATUS_OBJECT_NAME_NOT_FOUND;
		}
		let mut buf = [0u16; 320];
		if let Some(new_len) = redirect_system32_path(name, &mut buf) {
			let mut new_us = UnicodeString {
				length: (new_len * 2) as u16,
				maximum_length: (new_len * 2) as u16,
				buffer: buf.as_mut_ptr(),
			};
			let mut new_oa = *oa;
			new_oa.object_name = &mut new_us;
			let mut local_args = [0u32; MAX_SYSCALL_WORDS as usize];
			let count = words.min(MAX_SYSCALL_WORDS) as usize;
			for i in 0..count {
				local_args[i] = unsafe { read_unaligned(args.add(i)) };
			}
			local_args[oa_idx] = (&mut new_oa as *mut ObjectAttributes) as u32;
			let st = unsafe { raw_syscall(num, local_args.as_ptr(), words) };
			if st != STATUS_OBJECT_NAME_NOT_FOUND && st != STATUS_OBJECT_PATH_NOT_FOUND {
				return st;
			}
		}
	}
	unsafe { raw_syscall(num, args, words) }
}

/// Handles `INT 0x2E` (`EAX` = syscall number, `EDX` = pointer to x86 args).
/// Takes a raw `*mut WowPpcThread` instead of `&mut CpuState` so nested
/// `WowPpcUserCallback` invocations during `win32k` syscalls do not alias
/// `&mut`.
pub unsafe fn dispatch_int2e(thread: *mut WowPpcThread) -> SyscallAction {
	let (num, arg_ptr, stack_limit, stack_base) = unsafe {
		let t = &*thread;
		(
			t.cpu.regs[REG_EAX],
			t.cpu.regs[REG_EDX],
			t.stack_limit,
			t.stack_base,
		)
	};
	let args = arg_ptr as *const u32;
	let mut words = safe_arg_words(arg_ptr, stack_limit, stack_base);
	if let Some(exact) = intercepted_syscall_words(num) {
		words = words.min(exact);
	}

	#[cfg(feature = "hw-profile")]
	{
		super::profile::syscall(num);
		// XP SP1 NtTerminateProcess and NtTerminateThread may never return.
		super::exports::checkpoint(matches!(num, 0x101 | 0x102));
	}
	let status = match num {
		SYS_CALLBACK_RETURN => {
			let result = unsafe { read_unaligned(args) };
			let result_len = unsafe { read_unaligned(args.add(1)) };
			let status = unsafe { read_unaligned(args.add(2)) } as i32;
			return SyscallAction::CallbackReturn {
				result,
				result_len,
				status,
			};
		}

		SYS_CONTINUE => {
			// NtContinue(PCONTEXT ContextRecord, BOOLEAN TestAlert)
			let ctx_ptr = unsafe { read_unaligned(args) } as *const X86Context;
			let test_alert = unsafe { read_unaligned(args.add(1)) };
			if !ctx_ptr.is_null() {
				let ctx = unsafe { read_unaligned(ctx_ptr) };
				unsafe {
					x86_context_to_cpu(&ctx, &mut (*thread).cpu);
				}
				if (test_alert & 0xFF) != 0 {
					unsafe {
						let _ = NtTestAlert();
					}
				}
				return SyscallAction::Redirected;
			}
			STATUS_NOT_IMPLEMENTED
		}

		SYS_RAISE_EXCEPTION => {
			// NtRaiseException(PEXCEPTION_RECORD Er, PCONTEXT Ctx, BOOLEAN
			// FirstChance)
			let er_ptr = unsafe { read_unaligned(args) } as *const ExceptionRecord;
			let ctx_ptr = unsafe { read_unaligned(args.add(1)) } as *const X86Context;
			let first_chance = unsafe { read_unaligned(args.add(2)) };
			if !er_ptr.is_null() && !ctx_ptr.is_null() {
				let er = unsafe { read_unaligned(er_ptr) };
				let ctx = unsafe { read_unaligned(ctx_ptr) };
				if (first_chance & 0xFF) != 0 {
					unsafe {
						push_x86_exception_frame(&mut (*thread).cpu, &er, &ctx);
					}
					return SyscallAction::Redirected;
				}
				log_hex("[wowppc] unhandled x86 exception code/addr/eip:", &[
					er.exception_code,
					er.exception_address,
					ctx.core.eip,
				]);
				unsafe {
					let _ = NtTerminateProcess(CURRENT_PROCESS, er.exception_code as i32);
				}
			}
			STATUS_NOT_IMPLEMENTED
		}

		SYS_CREATE_EVENT => {
			// When services.exe (SCM) is not running on minimal XP PPC,
			// advapi32!ScWaitForServiceController tries OpenEventW on
			// SvcctrlStartEvent_A3752DX, falls back to CreateEventW
			// (unsignaled), and then blocks for 180 seconds waiting for SCM.
			// Fail that fallback creation immediately; once services.exe is
			// running, OpenEventW succeeds before CreateEventW is ever reached.
			let oa_ptr = unsafe { read_unaligned(args.add(2)) };
			let initial_state = unsafe { read_unaligned(args.add(4)) };
			if (initial_state & 0xFF) == 0
				&& unsafe { oa_name_slice(oa_ptr) }.is_some_and(|(_, n)| is_svcctrl_start_event(n))
			{
				STATUS_ACCESS_DENIED
			} else {
				unsafe { raw_syscall(num, args, words) }
			}
		}

		SYS_CLOSE => {
			let h = unsafe { read_unaligned(args) };
			if h == KSECDD_SYNTH_HANDLE {
				STATUS_SUCCESS
			} else {
				unsafe { raw_syscall(num, args, words) }
			}
		}

		SYS_DEVICE_IO_CONTROL_FILE => {
			let h = unsafe { read_unaligned(args) };
			let ioctl = unsafe { read_unaligned(args.add(5)) };
			if h == KSECDD_SYNTH_HANDLE
				&& (ioctl == IOCTL_KSEC_RNG || ioctl == IOCTL_KSEC_RNG_REKEY)
			{
				let iosb_ptr = unsafe { read_unaligned(args.add(4)) } as *mut IoStatusBlock;
				let out_buf = unsafe { read_unaligned(args.add(8)) } as *mut u8;
				let out_len = unsafe { read_unaligned(args.add(9)) } as usize;
				if out_buf.is_null() {
					0xC000_000Du32 as i32 // STATUS_INVALID_PARAMETER
				} else {
					let tsc = unsafe { (*thread).cpu.tsc };
					unsafe {
						fill_ksecdd_random(out_buf, out_len, tsc);
						if !iosb_ptr.is_null() {
							write_unaligned(iosb_ptr, IoStatusBlock {
								status: STATUS_SUCCESS,
								information: out_len,
							});
						}
					}
					STATUS_SUCCESS
				}
			} else {
				unsafe { raw_syscall(num, args, words) }
			}
		}

		SYS_OPEN_DIRECTORY_OBJECT | SYS_OPEN_SECTION => unsafe {
			dispatch_with_syswow32_redirect(num, args, words, 2)
		},

		SYS_OPEN_FILE | SYS_CREATE_FILE => {
			let st = unsafe { dispatch_with_syswow32_redirect(num, args, words, 2) };
			if st < 0 {
				let oa_ptr = unsafe { read_unaligned(args.add(2)) };
				if let Some((_, name)) = unsafe { oa_name_slice(oa_ptr) }
					&& is_ksecdd_path(name)
				{
					let handle_out = unsafe { read_unaligned(args) } as *mut u32;
					let iosb_ptr = unsafe { read_unaligned(args.add(3)) } as *mut IoStatusBlock;
					if !handle_out.is_null() {
						unsafe {
							write_unaligned(handle_out, KSECDD_SYNTH_HANDLE);
							if !iosb_ptr.is_null() {
								write_unaligned(iosb_ptr, IoStatusBlock {
									status: STATUS_SUCCESS,
									information: 1, // FILE_OPENED
								});
							}
						}
						STATUS_SUCCESS
					} else {
						st
					}
				} else {
					st
				}
			} else {
				st
			}
		}

		SYS_MAP_VIEW_OF_SECTION => {
			// Swap machine-type mismatch semantics between PPC (0x01F0) and
			// i386 (0x014C): i386 images are native for an x86 process, while
			// PPC images are foreign.
			let base_out_ptr = unsafe { read_unaligned(args.add(2)) } as *const u32;
			let view_sz_ptr = unsafe { read_unaligned(args.add(6)) } as *const u32;
			let st = unsafe { raw_syscall(num, args, words) };
			if st >= 0 && !base_out_ptr.is_null() {
				let mapped_base = unsafe { read_unaligned(base_out_ptr) };
				let view_sz = if !view_sz_ptr.is_null() {
					unsafe { read_unaligned(view_sz_ptr) }
				} else {
					0
				};
				if mapped_base >= 0x0001_0000
					&& view_sz >= 0x1000
					&& unsafe { read_unaligned(mapped_base as *const u16) } == 0x5A4D
				{
					let e_lfanew = unsafe { read_unaligned((mapped_base + 0x3C) as *const u32) };
					if e_lfanew < 0x1000
						&& e_lfanew + 64 <= view_sz
						&& unsafe { read_unaligned((mapped_base + e_lfanew) as *const u32) }
							== 0x0000_4550
					{
						let pe = mapped_base + e_lfanew;
						let machine = unsafe { read_unaligned((pe + 4) as *const u16) };
						if st == 0x4000_000E && machine == 0x014C {
							let pref_base = unsafe { read_unaligned((pe + 24 + 28) as *const u32) };
							if mapped_base == pref_base {
								STATUS_SUCCESS
							} else {
								0x4000_0003 // STATUS_IMAGE_NOT_AT_BASE
							}
						} else if machine == 0x01F0 {
							0x4000_000E // STATUS_IMAGE_MACHINE_TYPE_MISMATCH
						} else {
							st
						}
					} else {
						st
					}
				} else {
					st
				}
			} else {
				st
			}
		}

		SYS_QUERY_ATTRIBUTES_FILE | SYS_QUERY_FULL_ATTRIBUTES_FILE => unsafe {
			dispatch_with_syswow32_redirect(num, args, words, 0)
		},

		SYS_QUERY_DIRECTORY_FILE => {
			let event = unsafe { read_unaligned(args.add(1)) };
			let apc = unsafe { read_unaligned(args.add(2)) };
			if event == 0 && apc == 0 {
				unsafe { dispatch_with_aligned_io_buf(num, args, words, 5, 6, true) }
			} else {
				unsafe { raw_syscall(num, args, words) }
			}
		}

		SYS_QUERY_INFORMATION_FILE | SYS_QUERY_VOLUME_INFORMATION_FILE => unsafe {
			dispatch_with_aligned_io_buf(num, args, words, 2, 3, true)
		},

		SYS_SET_INFORMATION_FILE | SYS_SET_VOLUME_INFORMATION_FILE => unsafe {
			dispatch_with_aligned_io_buf(num, args, words, 2, 3, false)
		},

		SYS_FLUSH_INSTRUCTION_CACHE => {
			let proc_h = unsafe { read_unaligned(args) } as *mut c_void;
			let base = unsafe { read_unaligned(args.add(1)) };
			let len = unsafe { read_unaligned(args.add(2)) };
			if proc_h == CURRENT_PROCESS {
				unsafe {
					flush_translations(base, len);
				}
			}
			unsafe { NtFlushInstructionCache(proc_h, base as *const c_void, len as usize) }
		}

		SYS_FREE_VIRTUAL_MEMORY => {
			let proc_h = unsafe { read_unaligned(args) } as *mut c_void;
			let base_ptr = unsafe { read_unaligned(args.add(1)) } as *const u32;
			let size_ptr = unsafe { read_unaligned(args.add(2)) } as *const u32;
			let st = unsafe { raw_syscall(num, args, words) };
			if st >= 0 && proc_h == CURRENT_PROCESS && !base_ptr.is_null() && !size_ptr.is_null() {
				// The kernel returns the page-rounded range, including the
				// entire allocation for MEM_RELEASE with a zero input size.
				unsafe { flush_translations(read_unaligned(base_ptr), read_unaligned(size_ptr)) };
			}
			st
		}

		SYS_UNMAP_VIEW_OF_SECTION => {
			let proc_h = unsafe { read_unaligned(args) } as *mut c_void;
			let base = unsafe { read_unaligned(args.add(1)) };
			let view = if proc_h == CURRENT_PROCESS && base != 0 {
				super::image::allocation(base)
			} else {
				None
			};
			let st = unsafe { raw_syscall(num, args, words) };
			if st >= 0 && proc_h == CURRENT_PROCESS && base != 0 {
				let range = view.unwrap_or(0..u32::MAX);
				unsafe { flush_translations(range.start, range.end - range.start) };
			}
			st
		}

		SYS_GET_CONTEXT_THREAD => {
			let thread_h = unsafe { read_unaligned(args) } as *mut c_void;
			let ctx_ptr = unsafe { read_unaligned(args.add(1)) } as *mut X86Context;
			if thread_h == CURRENT_THREAD && !ctx_ptr.is_null() {
				let mut ctx = unsafe { read_unaligned(ctx_ptr) };
				unsafe {
					cpu_to_x86_context(&(*thread).cpu, &mut ctx);
					write_unaligned(ctx_ptr, ctx);
				}
				STATUS_SUCCESS
			} else {
				unsafe {
					DbgPrint(
						c"wowppc: NtGetContextThread on non-current handle %p\n"
							.as_ptr()
							.cast::<u8>(),
						thread_h,
					);
				}
				STATUS_NOT_IMPLEMENTED
			}
		}

		SYS_SET_CONTEXT_THREAD => {
			let thread_h = unsafe { read_unaligned(args) } as *mut c_void;
			let ctx_ptr = unsafe { read_unaligned(args.add(1)) } as *const X86Context;
			if thread_h == CURRENT_THREAD && !ctx_ptr.is_null() {
				let ctx = unsafe { read_unaligned(ctx_ptr) };
				unsafe {
					x86_context_to_cpu(&ctx, &mut (*thread).cpu);
				}
				STATUS_SUCCESS
			} else {
				STATUS_NOT_IMPLEMENTED
			}
		}

		SYS_CREATE_THREAD => {
			// NtCreateThread(ThreadHandle*, DesiredAccess, ObjectAttributes*,
			//   ProcessHandle, ClientId*, ThreadContext*, InitialTeb*,
			// CreateSuspended)
			let proc_h = unsafe { read_unaligned(args.add(3)) } as *mut c_void;
			let ctx_ptr = unsafe { read_unaligned(args.add(5)) } as *const X86Context;
			let iteb_ptr = unsafe { read_unaligned(args.add(6)) } as *const InitialTeb;
			if ctx_ptr.is_null() || iteb_ptr.is_null() {
				STATUS_NOT_IMPLEMENTED
			} else {
				let x86_ctx = unsafe { read_unaligned(ctx_ptr) };
				let x86_teb = unsafe { read_unaligned(iteb_ptr) };
				// Allocate a 128 KiB native PPC stack in the target process for
				// wowppc.
				let mut native_stack: *mut c_void = null_mut();
				let mut native_size: usize = 0x20000;
				let st_alloc = unsafe {
					NtAllocateVirtualMemory(
						proc_h,
						&mut native_stack,
						0,
						&mut native_size,
						MEM_COMMIT | MEM_RESERVE,
						PAGE_READWRITE,
					)
				};
				if st_alloc < 0 {
					st_alloc
				} else {
					let native_top = (native_stack as usize + native_size) as *mut c_void;
					// ContextPpc is 8-byte aligned (required by
					// NtCreateThread's CONTEXT_ALIGN probe).
					let mut ppc_ctx: ContextPpc = unsafe { core::mem::zeroed() };
					if proc_h == CURRENT_PROCESS {
						if let Some((pending_ptr, initial_sp)) = unsafe {
							PendingThread::write_to_stack(
								native_stack as usize,
								native_top as usize,
								x86_ctx,
								x86_teb,
							)
						} {
							ppc_ctx.gpr[1] = initial_sp as u32;
							ppc_ctx.gpr[4] = pending_ptr as u32;
							ppc_ctx.gpr[5] = PENDING_THREAD_MAGIC;
						} else {
							ppc_ctx.gpr[1] = (native_top as u32).wrapping_sub(0x40);
						}
					} else {
						ppc_ctx.gpr[1] = (native_top as u32).wrapping_sub(0x40);
					}
					ppc_ctx.gpr[3] = x86_ctx.core.eax;
					ppc_ctx.msr = 0x0001_F931;
					ppc_ctx.iar = 0x0000_0004;
					ppc_ctx.context_flags = 0x0000_0007;
					let native_iteb = InitialTeb {
						old_stack_base: null_mut(),
						old_stack_limit: null_mut(),
						stack_base: native_top,
						stack_limit: native_stack,
						stack_allocation_base: native_stack,
					};
					let mut local_args = [0u32; 8];
					for i in 0..8 {
						local_args[i] = unsafe { read_unaligned(args.add(i)) };
					}
					local_args[5] = (&ppc_ctx as *const ContextPpc) as u32;
					local_args[6] = (&native_iteb as *const InitialTeb) as u32;
					let st = unsafe { raw_syscall(SYS_CREATE_THREAD, local_args.as_ptr(), 8) };
					if st < 0 {
						let mut free_base = native_stack;
						let mut free_size: usize = 0;
						unsafe {
							let _ = NtFreeVirtualMemory(
								proc_h,
								&mut free_base,
								&mut free_size,
								MEM_RELEASE,
							);
						}
					}
					st
				}
			}
		}

		SYS_QUERY_SYSTEM_INFORMATION => {
			let class = unsafe { read_unaligned(args) };
			let buf = unsafe { read_unaligned(args.add(1)) };
			let len = unsafe { read_unaligned(args.add(2)) };
			let st = unsafe { raw_syscall(num, args, words) };
			// SystemProcessorInformation (1): report x86 Pentium Pro (level 6)
			// to x86 apps.
			if st >= 0 && class == 1 && buf != 0 && len >= 12 {
				unsafe {
					write_unaligned(buf as *mut u16, 0); // PROCESSOR_ARCHITECTURE_INTEL
					write_unaligned((buf + 2) as *mut u16, 6); // ProcessorLevel = 6
					write_unaligned((buf + 4) as *mut u16, 0x0801); // ProcessorRevision
				}
			}
			st
		}

		SYS_CONNECT_PORT | SYS_SECURE_CONNECT_PORT => {
			// Record CsrPortMemoryRemoteDelta from PORT_VIEW (args[3]) so we
			// can inspect CSR capture-buffer replies (such as
			// USERCONNECT.siClient.psi).
			let client_view = unsafe { read_unaligned(args.add(3)) };
			let st = unsafe { raw_syscall(num, args, words) };
			if st >= 0 && client_view != 0 {
				let view_base = unsafe { read_unaligned((client_view + 0x10) as *const u32) };
				let remote_base = unsafe { read_unaligned((client_view + 0x14) as *const u32) };
				if view_base != 0 && remote_base != 0 {
					CSR_REMOTE_DELTA.store(remote_base.wrapping_sub(view_base), Ordering::Release);
				}
			}
			st
		}

		SYS_REQUEST_WAIT_REPLY_PORT => {
			// NtRequestWaitReplyPort(PortHandle, RequestMessage, ReplyMessage)
			let req_ptr = unsafe { read_unaligned(args.add(1)) };
			let rep_ptr = unsafe { read_unaligned(args.add(2)) };
			let api_num = if req_ptr != 0 {
				unsafe { read_unaligned((req_ptr + 0x1C) as *const u32) }
			} else {
				0
			};
			let st = unsafe { raw_syscall(num, args, words) };
			let ret_val = if rep_ptr != 0 {
				unsafe { read_unaligned((rep_ptr + 0x20) as *const u32) }
			} else {
				0
			};
			// Capture win32k's shared SERVERINFO (gpsi) from CsrpClientConnect
			// for USERSRV_SERVERDLL_INDEX (3).
			if st >= 0 && ret_val == 0 && api_num == 0 && rep_ptr != 0 {
				let server_idx = unsafe { read_unaligned((rep_ptr + 0x28) as *const u32) };
				if server_idx == 3 {
					let remote_uc = unsafe { read_unaligned((rep_ptr + 0x2C) as *const u32) };
					let uc_len = unsafe { read_unaligned((rep_ptr + 0x30) as *const u32) };
					let delta = CSR_REMOTE_DELTA.load(Ordering::Acquire);
					let client_uc = remote_uc.wrapping_sub(delta);
					if client_uc >= 0x0001_0000 && uc_len >= 0x10 {
						let gpsi = unsafe { read_unaligned((client_uc + 0x0C) as *const u32) };
						if gpsi != 0 {
							set_gpsi(gpsi);
						}
					}
				}
			}
			st
		}

		SYS_USER_INITIALIZE_CLIENT_PFN_ARRAYS => {
			// Never let an x86 process overwrite win32k's shared PPC
			// gpsi->apfnClient*.
			STATUS_SUCCESS
		}

		SYS_USER_REGISTER_CLASS_EX_WOW => {
			// Translate x86 user32.dll built-in WndProcs (from
			// RW_RegisterControls or apps registering DefWindowProcA/W) to
			// win32k's canonical PPC gpsi->apfnClient* entries so
			// MapClientToServerPfn and MapClientNeuterToClientPfn match.
			let wc_ptr = unsafe { read_unaligned(args) };
			if wc_ptr != 0 {
				let lpfn = unsafe { read_unaligned((wc_ptr + 8) as *const u32) };
				let fnid = (unsafe { read_unaligned(args.add(4)) } & 0xFFFF) as u16;
				if let Some(ppc_pfn) = translate_x86_user_pfn(lpfn, Some(fnid), None) {
					let mut local_wc = [0u32; 12];
					for (i, slot) in local_wc.iter_mut().enumerate() {
						*slot = unsafe { read_unaligned((wc_ptr + (i as u32) * 4) as *const u32) };
					}
					local_wc[2] = ppc_pfn;
					let mut local_args = [0u32; 7];
					for (i, slot) in local_args.iter_mut().enumerate() {
						*slot = unsafe { read_unaligned(args.add(i)) };
					}
					local_args[0] = local_wc.as_ptr() as u32;
					unsafe { raw_syscall(num, local_args.as_ptr(), 7) }
				} else {
					unsafe { raw_syscall(num, args, words) }
				}
			} else {
				unsafe { raw_syscall(num, args, words) }
			}
		}

		SYS_USER_GET_CLASS_INFO => {
			let wc_ptr = unsafe { read_unaligned(args.add(2)) };
			let st = unsafe { raw_syscall(num, args, words) };
			if st != 0 && wc_ptr != 0 {
				let lpfn = unsafe { read_unaligned((wc_ptr + 8) as *const u32) };
				if let Some(x86_pfn) = translate_ppc_user_pfn(lpfn) {
					unsafe {
						write_unaligned((wc_ptr + 8) as *mut u32, x86_pfn);
					}
				}
			}
			st
		}

		SYS_USER_SET_WINDOW_LONG | SYS_USER_SET_CLASS_LONG => {
			let want_idx = if num == SYS_USER_SET_WINDOW_LONG {
				GWL_WNDPROC
			} else {
				GCL_WNDPROC
			};
			let n_index = unsafe { read_unaligned(args.add(1)) } as i32;
			if n_index == want_idx {
				let new_long = unsafe { read_unaligned(args.add(2)) };
				let b_ansi = unsafe { read_unaligned(args.add(3)) } != 0;
				let st = if let Some(ppc_pfn) = translate_x86_user_pfn(new_long, None, Some(b_ansi))
				{
					let mut local_args = [0u32; 4];
					for (i, slot) in local_args.iter_mut().enumerate() {
						*slot = unsafe { read_unaligned(args.add(i)) };
					}
					local_args[2] = ppc_pfn;
					unsafe { raw_syscall(num, local_args.as_ptr(), 4) }
				} else {
					unsafe { raw_syscall(num, args, words) }
				};
				if let Some(x86_pfn) = translate_ppc_user_pfn(st as u32) {
					x86_pfn as i32
				} else {
					st
				}
			} else {
				unsafe { raw_syscall(num, args, words) }
			}
		}

		SYS_USER_MESSAGE_CALL => {
			let xpfn_proc = unsafe { read_unaligned(args.add(5)) };
			if xpfn_proc == FNID_CALLWINDOWPROC || xpfn_proc == FNID_EDIT {
				let x_param = unsafe { read_unaligned(args.add(4)) };
				let b_ansi = unsafe { read_unaligned(args.add(6)) } != 0;
				let fnid_hint = if xpfn_proc == FNID_EDIT {
					Some(FNID_EDIT as u16)
				} else {
					None
				};
				if let Some(ppc_pfn) = translate_x86_user_pfn(x_param, fnid_hint, Some(b_ansi)) {
					let mut local_args = [0u32; 7];
					for (i, slot) in local_args.iter_mut().enumerate() {
						*slot = unsafe { read_unaligned(args.add(i)) };
					}
					local_args[4] = ppc_pfn;
					unsafe { raw_syscall(num, local_args.as_ptr(), 7) }
				} else {
					unsafe { raw_syscall(num, args, words) }
				}
			} else {
				unsafe { raw_syscall(num, args, words) }
			}
		}

		SYS_USER_GET_CPD => {
			let dw_data = unsafe { read_unaligned(args.add(2)) };
			if let Some(ppc_pfn) = translate_x86_user_pfn(dw_data, None, None) {
				let mut local_args = [0u32; 3];
				for (i, slot) in local_args.iter_mut().enumerate() {
					*slot = unsafe { read_unaligned(args.add(i)) };
				}
				local_args[2] = ppc_pfn;
				unsafe { raw_syscall(num, local_args.as_ptr(), 3) }
			} else {
				unsafe { raw_syscall(num, args, words) }
			}
		}

		_ => unsafe { raw_syscall(num, args, words) },
	};

	unsafe {
		(*thread).cpu.regs[REG_EAX] = status as u32;
	}
	SyscallAction::Continue
}
