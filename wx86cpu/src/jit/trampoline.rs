// SPDX-License-Identifier: GPL-2.0-only

use crate::{
	cpu::CpuState,
	jit::{
		DispatchEntry, JitExit, OFF_EFLAGS, OFF_FS_BASE, OFF_REGS, jit_materialize_flags,
		materialize_flags,
	},
};
use core::{
	arch::{asm, global_asm},
	ffi::c_void,
};

/// Returns the direct `.text` code address of `jit_materialize_flags` by
/// dereferencing its NT4 PowerPC function descriptor (`{ code, toc }`).
#[inline]
#[must_use]
pub fn materialize_flags_code_addr() -> u32 {
	let desc = jit_materialize_flags as *const () as *const u32;
	unsafe { *desc }
}

/// Flushes data cache lines and invalidates instruction cache lines covering
/// `[ptr, ptr + byte_len)` using unprivileged user-mode PPC cache ops.
#[inline]
pub fn flush_icache_range(ptr: *const u32, byte_len: usize) {
	if byte_len == 0 {
		return;
	}
	let start = (ptr as usize) & !15;
	let end = (ptr as usize).wrapping_add(byte_len);
	let mut cur = start;
	while cur < end {
		unsafe {
			asm!("dcbst 0, {p}", p = in(reg) cur, options(nostack, preserves_flags));
		}
		cur = cur.wrapping_add(16);
	}
	unsafe {
		asm!("sync", options(nostack, preserves_flags));
	}
	cur = start;
	while cur < end {
		unsafe {
			asm!("icbi 0, {p}", p = in(reg) cur, options(nostack, preserves_flags));
		}
		cur = cur.wrapping_add(16);
	}
	unsafe {
		asm!("sync; isync", options(nostack, preserves_flags));
	}
}

#[repr(C)]
#[derive(Default)]
struct RawExit {
	next_eip: u32,
	reason: u32,
	payload: u32,
	lazy_op: u32,
	lazy_lhs: u32,
	lazy_rhs: u32,
	lazy_res: u32,
}

unsafe extern "C" {
	fn jit_enter_ppc_raw(
		ppc_entry: u32,
		cpu: *mut c_void,
		dispatch: *const DispatchEntry,
		budget: u32,
		out: *mut RawExit,
		writer_state: *const u32,
	);
}

// Standard NT4 PowerPC WinCOFF function descriptor + .pdata unwind table so
// hardware faults inside translated JIT code unwind cleanly through this frame
// (restoring r14..r31 and LR) to WX86.DLL's CpuSimulationExFilter.
global_asm!(
	".section .rdata,\"dr\"",
	".p2align 2, 0x0",
	".globl jit_enter_ppc_raw",
	"jit_enter_ppc_raw:",
	".long ..jit_enter_ppc_raw",
	".long .toc",
	".text",
	".globl ..jit_enter_ppc_raw",
	".p2align 2",
	"..jit_enter_ppc_raw:",
	"mflr 0",
	"stwu 1, -160(1)",
	"stw 0, 152(1)",
	"stw 14, 72(1)",
	"stw 15, 76(1)",
	"stw 16, 80(1)",
	"stw 17, 84(1)",
	"stw 18, 88(1)",
	"stw 19, 92(1)",
	"stw 20, 96(1)",
	"stw 21, 100(1)",
	"stw 22, 104(1)",
	"stw 23, 108(1)",
	"stw 24, 112(1)",
	"stw 25, 116(1)",
	"stw 26, 120(1)",
	"stw 27, 124(1)",
	"stw 28, 128(1)",
	"stw 29, 132(1)",
	"stw 30, 136(1)",
	"stw 31, 140(1)",
	".Ljit_prolog_end:",
	"stw 7, 64(1)",
	// Slots above the ABI parameter save area, below the saved GPRs.
	"stw 8, 56(1)",
	"li 0, {slices}",
	"stw 0, 60(1)",
	"mtctr 3",
	"mr 22, 4",
	"mr 30, 5",
	"mr 29, 6",
	"lwz 14, {off_r0}(22)",
	"lwz 15, {off_r1}(22)",
	"lwz 16, {off_r2}(22)",
	"lwz 17, {off_r3}(22)",
	"lwz 18, {off_r4}(22)",
	"lwz 19, {off_r5}(22)",
	"lwz 20, {off_r6}(22)",
	"lwz 21, {off_r7}(22)",
	"lwz 23, {off_efl}(22)",
	"lwz 24, {off_fs}(22)",
	"li 25, 0",
	"li 26, 0",
	"li 27, 0",
	"li 28, 0",
	"bl .Ljit_get_exit",
	".Ljit_get_exit:",
	"mflr 31",
	"addi 31, 31, 12",
	"bctrl",
	// Budget exits already have the next guest PC in r3 and an exact
	// lazy tuple. Reuse it while we still own the reader lock. A writer,
	// suspension request, collision or periodic full poll ends the chain.
	"cmpwi 4, {budget_exit}",
	"bne .Ljit_spill",
	"lwz 8, 56(1)",
	"cmpwi 8, 0",
	"beq .Ljit_spill",
	"lwz 9, 60(1)",
	"lwz 10, 0(8)",
	"lwz 11, {off_suspend}(22)",
	"addic. 9, 9, -1",
	"ble .Ljit_spill",
	"cmpwi 10, 0", // high bit set if a writer is waiting
	"blt .Ljit_spill",
	"cmpwi 11, 0",
	"bne .Ljit_spill",
	"srwi 6, 3, 12",
	"xor 6, 6, 3",
	"rlwinm 6, 6, 3, {slot_mask}, 28",
	"add 6, 30, 6",
	"lwz 7, 0(6)",
	"lwz 8, 4(6)",
	"cmpw 7, 3",
	"bne .Ljit_spill",
	"cmpwi 8, 0",
	"beq .Ljit_spill",
	"stw 9, 60(1)",
	"li 29, {slice}",
	"mtctr 8",
	"bctr",
	".Ljit_spill:",
	"stw 14, {off_r0}(22)",
	"stw 15, {off_r1}(22)",
	"stw 16, {off_r2}(22)",
	"stw 17, {off_r3}(22)",
	"stw 18, {off_r4}(22)",
	"stw 19, {off_r5}(22)",
	"stw 20, {off_r6}(22)",
	"stw 21, {off_r7}(22)",
	"stw 23, {off_efl}(22)",
	"lwz 7, 64(1)",
	"stw 3, 0(7)",
	"stw 4, 4(7)",
	"stw 5, 8(7)",
	"stw 25, 12(7)",
	"stw 26, 16(7)",
	"stw 27, 20(7)",
	"stw 28, 24(7)",
	"lwz 14, 72(1)",
	"lwz 15, 76(1)",
	"lwz 16, 80(1)",
	"lwz 17, 84(1)",
	"lwz 18, 88(1)",
	"lwz 19, 92(1)",
	"lwz 20, 96(1)",
	"lwz 21, 100(1)",
	"lwz 22, 104(1)",
	"lwz 23, 108(1)",
	"lwz 24, 112(1)",
	"lwz 25, 116(1)",
	"lwz 26, 120(1)",
	"lwz 27, 124(1)",
	"lwz 28, 128(1)",
	"lwz 29, 132(1)",
	"lwz 30, 136(1)",
	"lwz 31, 140(1)",
	"lwz 0, 152(1)",
	"addi 1, 1, 160",
	"mtlr 0",
	"blr",
	".Ljit_end:",
	".section .pdata,\"dr\"",
	".p2align 2, 0x0",
	".long ..jit_enter_ppc_raw",
	".long .Ljit_end",
	".long 0",
	".long 0",
	".long .Ljit_prolog_end",
	".text",
	off_suspend = const core::mem::offset_of!(CpuState, suspend_req),
	budget_exit = const super::EXIT_BUDGET,
	slice = const super::BLOCK_BUDGET,
	slices = const super::BUDGET_SLICES,
	slot_mask = const 32 - super::DISPATCH_TABLE_BITS - 3,
	off_r0 = const OFF_REGS,
	off_r1 = const OFF_REGS + 4,
	off_r2 = const OFF_REGS + 8,
	off_r3 = const OFF_REGS + 12,
	off_r4 = const OFF_REGS + 16,
	off_r5 = const OFF_REGS + 20,
	off_r6 = const OFF_REGS + 24,
	off_r7 = const OFF_REGS + 28,
	off_efl = const OFF_EFLAGS,
	off_fs = const OFF_FS_BASE,
);

/// Enters translated PPCLE JIT code at `ppc_entry`, pinning `CpuState` GPRs in
/// `r14..r21` and lazy-flag state in `r23..r28`.
#[inline]
pub unsafe fn jit_enter_ppc(
	ppc_entry: u32,
	cpu: &mut CpuState,
	dispatch: *const DispatchEntry,
	budget: u32,
	writer_state: *const u32,
) -> JitExit {
	let mut raw = RawExit::default();
	unsafe {
		jit_enter_ppc_raw(
			ppc_entry,
			core::ptr::from_mut(cpu).cast::<c_void>(),
			dispatch,
			budget,
			&mut raw,
			writer_state,
		);
	}
	cpu.eflags = materialize_flags(
		cpu.eflags,
		raw.lazy_op,
		raw.lazy_lhs,
		raw.lazy_rhs,
		raw.lazy_res,
	);
	cpu.eip = raw.next_eip;
	JitExit {
		next_eip: raw.next_eip,
		reason: raw.reason,
		payload: raw.payload,
	}
}
