// SPDX-License-Identifier: GPL-2.0-only

pub mod cache;
pub mod compile;
mod dispatch;
#[cfg(any(
	test,
	all(feature = "wowppc", target_arch = "powerpc", target_os = "windows")
))]
pub(crate) mod fast_exports;
pub mod ppc;
#[cfg(any(
	feature = "wowppc",
	not(all(target_arch = "powerpc", target_os = "windows"))
))]
mod shared;
#[cfg(any(
	test,
	all(feature = "wowppc", target_arch = "powerpc", target_os = "windows")
))]
pub(crate) use shared::intercepted_syscall_words;
#[cfg(any(
	feature = "wowppc",
	not(all(target_arch = "powerpc", target_os = "windows"))
))]
pub(crate) use shared::{is_passthrough_syscall, x86_shared_byte};
#[cfg(test)]
mod tests;
#[cfg(all(target_arch = "powerpc", target_os = "windows"))]
pub mod trampoline;

use crate::cpu::{
	CpuState,
	alu::Width,
	flags::{AF, ARITH_MASK, CF, OF, RESERVED1},
};
use core::{ffi::c_void, mem::offset_of};

// Keep the XP block index to half of the Sawtooth G4's 1 MiB L2.
const WOWPPC_DISPATCH_BITS: u32 = 16;
pub const DISPATCH_TABLE_BITS: u32 = if cfg!(feature = "wowppc") {
	WOWPPC_DISPATCH_BITS
} else {
	15
};
pub const DISPATCH_TABLE_LEN: usize = 1 << DISPATCH_TABLE_BITS;
pub const DISPATCH_TABLE_MASK: u32 = (DISPATCH_TABLE_LEN as u32) - 1;

/// Transitions between safepoints. NT4 always returns to its dispatcher.
pub const BLOCK_BUDGET: u32 = if cfg!(feature = "wowppc") { 1024 } else { 256 };
/// Bound the time under the reader lock even without competing writers.
pub const BUDGET_SLICES: u32 = 4;

// NT4 has no shared indirect probes. The offline tool records a fixup and
// the WOWPPC runtime supplies the native offsets at install time.
// Each return set holds two [x86_eip, ppc_entry] ways (16 bytes, aligned to
// 16 so both ways always share one 32-byte MPC7400 L1D cache line).
pub(crate) const RETURN_SETS: usize = if cfg!(any(test, feature = "wowppc")) {
	512
} else {
	0
};
pub(crate) const INDIRECT_SLOTS: usize = if cfg!(any(test, feature = "wowppc")) {
	256
} else {
	0
};
#[repr(C, align(16))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct ReturnSet(pub [[u32; 2]; 2]);

/// Empty tags hash to a different slot, including a target of address zero.
pub(crate) const EMPTY_RETURNS: [ReturnSet; RETURN_SETS] = {
	let mut entries = [ReturnSet([[0; 2]; 2]); RETURN_SETS];
	if let Some(first) = entries.first_mut() {
		first.0[0][0] = 1;
		first.0[1][0] = 1;
	}
	entries
};
pub(crate) const EMPTY_INDIRECTS: [[u32; 2]; INDIRECT_SLOTS] = {
	let mut entries = [[0; 2]; INDIRECT_SLOTS];
	if let Some(first) = entries.first_mut() {
		first[0] = 1;
	}
	entries
};
pub(crate) const OFF_RETURNS: i16 = offset_of!(CpuState, returns) as i16;
pub(crate) const OFF_INDIRECTS: i16 = offset_of!(CpuState, indirects) as i16;
#[cfg(feature = "hw-profile")]
pub(crate) const OFF_EDGE_CTR: i16 = offset_of!(CpuState, edge_ctr) as i16;
#[cfg(feature = "hw-profile")]
pub(crate) const EDGE_SAMPLE_PERIOD: i16 = 2039;
#[cfg(feature = "hw-profile")]
pub(crate) const EDGE_RETN_WAY0: u32 = 0;
#[cfg(feature = "hw-profile")]
pub(crate) const EDGE_RETN_WAY1: u32 = 1;
#[cfg(feature = "hw-profile")]
pub(crate) const EDGE_RETN_GLOBAL: u32 = 2;
#[cfg(feature = "hw-profile")]
pub(crate) const EDGE_INDR_L1: u32 = 3;
#[cfg(feature = "hw-profile")]
pub(crate) const EDGE_INDR_GLOBAL: u32 = 4;
const _: () = {
	assert!(RETURN_SETS == 0 || RETURN_SETS.is_power_of_two());
	assert!(core::mem::size_of::<ReturnSet>() == 16);
	assert!(offset_of!(CpuState, returns).is_multiple_of(16));
	assert!(offset_of!(CpuState, returns) + RETURN_SETS * 16 <= 32768);
	assert!(offset_of!(CpuState, indirects) + INDIRECT_SLOTS * 8 <= 32768);
	#[cfg(feature = "hw-profile")]
	assert!(offset_of!(CpuState, edge_ctr) < 32768);
};

/// Well within PowerPC's +/-32 MiB direct branch range. The block count and
/// byte capacity are separate caps.
pub const CODE_CACHE_BYTES: usize = if cfg!(feature = "wowppc") {
	12 * 1024 * 1024
} else {
	DISPATCH_TABLE_LEN / 2 * 256
};

// Lazy flag opcodes occupy the low half of `R_LAZY_OP` (r25). During a
// faultable access in a fused x87 pair, the high half holds the byte
// distance back to FLD m32 or FILD m32, with bit 15 set for the latter.
const PENDING_FILD: u16 = 1 << 15;
pub const LAZY_NONE: u32 = 0;
pub const LAZY_ADD8: u32 = 1;
pub const LAZY_ADD16: u32 = 2;
pub const LAZY_ADD32: u32 = 3;
pub const LAZY_SUB8: u32 = 4;
pub const LAZY_SUB16: u32 = 5;
pub const LAZY_SUB32: u32 = 6;
pub const LAZY_INC8: u32 = 7;
pub const LAZY_INC16: u32 = 8;
pub const LAZY_INC32: u32 = 9;
pub const LAZY_DEC8: u32 = 10;
pub const LAZY_DEC16: u32 = 11;
pub const LAZY_DEC32: u32 = 12;
pub const LAZY_LOGIC8: u32 = 13;
pub const LAZY_LOGIC16: u32 = 14;
pub const LAZY_LOGIC32: u32 = 15;
pub const LAZY_SHL8: u32 = 16;
pub const LAZY_SHL16: u32 = 17;
pub const LAZY_SHL32: u32 = 18;
pub const LAZY_SHR8: u32 = 19;
pub const LAZY_SHR16: u32 = 20;
pub const LAZY_SHR32: u32 = 21;
pub const LAZY_SAR8: u32 = 22;
pub const LAZY_SAR16: u32 = 23;
pub const LAZY_SAR32: u32 = 24;

// Exit reason codes returned in `r4` from JIT blocks into the trampoline.
pub const EXIT_DISPATCH: u32 = 0;
pub const EXIT_BUDGET: u32 = 1;
pub const EXIT_CHAIN: u32 = 2;
pub const EXIT_INTERPRET: u32 = 3;
pub const EXIT_BOP: u32 = 4;
pub const EXIT_UNSIMULATE: u32 = 5;
pub const EXIT_NATIVE_EXC: u32 = 6;

/// Shared open-addressed block index. The JIT probes the same slots as Rust
/// for indirect jumps, calls and returns. A zero PPC entry ends the search.
#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct DispatchEntry {
	pub x86_eip: u32,
	pub ppc_entry: u32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FaultEntry {
	pub ppc_pc: u32,
	pub x86_eip: u32,
}

/// Result returned by `jit_enter_ppc` / test VM after leaving JIT code.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct JitExit {
	pub next_eip: u32,
	pub reason: u32,
	pub payload: u32,
}

/// Runtime helper function descriptors passed to the JIT compiler so emitted
/// PPC code can invoke Rust helpers directly without spilling `r14..r31`.
#[derive(Clone, Copy, Debug, Default)]
pub struct JitHelpers {
	/// Direct code address of `jit_materialize_flags` (shares our DLL's TOC).
	pub materialize_flags_code: u32,
	/// Direct code address of the WOWPPC x87 block helper.
	pub x87_code: u32,
	/// Direct code address of the PowerXP 64-bit CAS user helper
	/// (`0xFFFFEC40`).
	pub cmpxchg64_code: u32,
	/// Direct code address of the WOWPPC fast-path syscall helper.
	pub syscall_code: u32,
	/// Direct code address of `jit_div64_32` for wide 64/32 DIV/IDIV.
	pub div64_code: u32,
}

/// NT 4.0 PowerPC `CONTEXT` layout (`winnt.h`, 464 bytes).
#[repr(C)]
#[derive(Clone, Copy)]
pub struct ContextPpc {
	pub fpr: [f64; 32],
	pub fpscr: f64,
	pub gpr: [u32; 32],
	pub cr: u32,
	pub xer: u32,
	pub msr: u32,
	pub iar: u32,
	pub lr: u32,
	pub ctr: u32,
	pub context_flags: u32,
	pub fill: [u32; 3],
	pub dr: [u32; 8],
}

#[repr(C)]
pub struct ExceptionPointers {
	pub exception_record: *mut c_void,
	pub context_record: *mut ContextPpc,
}

const _: () = {
	assert!(core::mem::size_of::<ContextPpc>() == 464);
	assert!(offset_of!(ContextPpc, gpr) == 0x108);
	assert!(offset_of!(ContextPpc, iar) == 0x194);
	assert!(core::mem::size_of::<DispatchEntry>() == 8);
};

// `CpuState` byte offsets used by JIT codegen and the PPC trampoline.
pub const OFF_REGS: i16 = offset_of!(CpuState, regs) as i16;
pub const OFF_EIP: i16 = offset_of!(CpuState, eip) as i16;
pub const OFF_EFLAGS: i16 = offset_of!(CpuState, eflags) as i16;
pub const OFF_FS_BASE: i16 = offset_of!(CpuState, fs_base) as i16;
pub const OFF_XMM: i16 = offset_of!(CpuState, xmm) as i16;
pub const OFF_MXCSR: i16 = offset_of!(CpuState, mxcsr) as i16;
pub const OFF_TSC: i16 = offset_of!(CpuState, tsc) as i16;
pub const OFF_SCRATCH_F64: i16 = offset_of!(CpuState, jit_scratch_f64) as i16;

const _: () = {
	assert!(OFF_XMM % 8 == 0);
	assert!(OFF_SCRATCH_F64 == 0xB0);
};

#[inline]
#[must_use]
pub const fn dispatch_index(eip: u32) -> usize {
	((eip ^ (eip >> 12)) & DISPATCH_TABLE_MASK) as usize
}

/// Resolves deferred arithmetic/shift flags into architectural `EFLAGS`.
/// Shared by JIT slow paths, trampoline exits, and SEH fault rollback.
#[must_use]
pub fn materialize_flags(eflags: u32, op: u32, lhs: u32, rhs: u32, res: u32) -> u32 {
	if op == LAZY_NONE {
		return eflags | RESERVED1;
	}
	match op {
		LAZY_ADD8 => materialize_add(eflags, Width::B8, lhs, rhs, res, false),
		LAZY_ADD16 => materialize_add(eflags, Width::B16, lhs, rhs, res, false),
		LAZY_ADD32 => materialize_add(eflags, Width::B32, lhs, rhs, res, false),
		LAZY_INC8 => materialize_add(eflags, Width::B8, lhs, 1, res, true),
		LAZY_INC16 => materialize_add(eflags, Width::B16, lhs, 1, res, true),
		LAZY_INC32 => materialize_add(eflags, Width::B32, lhs, 1, res, true),
		LAZY_SUB8 => materialize_sub(eflags, Width::B8, lhs, rhs, res, false),
		LAZY_SUB16 => materialize_sub(eflags, Width::B16, lhs, rhs, res, false),
		LAZY_SUB32 => materialize_sub(eflags, Width::B32, lhs, rhs, res, false),
		LAZY_DEC8 => materialize_sub(eflags, Width::B8, lhs, 1, res, true),
		LAZY_DEC16 => materialize_sub(eflags, Width::B16, lhs, 1, res, true),
		LAZY_DEC32 => materialize_sub(eflags, Width::B32, lhs, 1, res, true),
		LAZY_LOGIC8 => materialize_logic(eflags, Width::B8, res),
		LAZY_LOGIC16 => materialize_logic(eflags, Width::B16, res),
		LAZY_LOGIC32 => materialize_logic(eflags, Width::B32, res),
		LAZY_SHL8 => materialize_shl(eflags, Width::B8, lhs, rhs, res),
		LAZY_SHL16 => materialize_shl(eflags, Width::B16, lhs, rhs, res),
		LAZY_SHL32 => materialize_shl(eflags, Width::B32, lhs, rhs, res),
		LAZY_SHR8 => materialize_shr(eflags, Width::B8, lhs, rhs, res),
		LAZY_SHR16 => materialize_shr(eflags, Width::B16, lhs, rhs, res),
		LAZY_SHR32 => materialize_shr(eflags, Width::B32, lhs, rhs, res),
		LAZY_SAR8 => materialize_sar(eflags, Width::B8, lhs, rhs, res),
		LAZY_SAR16 => materialize_sar(eflags, Width::B16, lhs, rhs, res),
		LAZY_SAR32 => materialize_sar(eflags, Width::B32, lhs, rhs, res),
		_ => eflags | RESERVED1,
	}
}

#[inline]
fn materialize_add(eflags: u32, w: Width, lhs: u32, rhs: u32, res: u32, preserve_cf: bool) -> u32 {
	let mask = w.mask();
	let sign = w.sign_bit();
	let a = lhs & mask;
	let b = rhs & mask;
	let r = res & mask;
	// Holds for both ADD (cin=0) and ADC (cin=0 or 1).
	let cf = if preserve_cf {
		eflags & CF
	} else if r < a || (r == a && b != 0) {
		CF
	} else {
		0
	};
	let af = if ((a ^ b ^ r) & 0x10) != 0 { AF } else { 0 };
	let of = if ((!(a ^ b) & (a ^ r)) & sign) != 0 {
		OF
	} else {
		0
	};
	(eflags & !ARITH_MASK) | w.szp(r) | cf | af | of | RESERVED1
}

#[inline]
fn materialize_sub(eflags: u32, w: Width, lhs: u32, rhs: u32, res: u32, preserve_cf: bool) -> u32 {
	let mask = w.mask();
	let sign = w.sign_bit();
	let a = lhs & mask;
	let b = rhs & mask;
	let r = res & mask;
	// Holds for both SUB (bin=0) and SBB (bin=0 or 1).
	let cf = if preserve_cf {
		eflags & CF
	} else if r > a || (r == a && b != 0) {
		CF
	} else {
		0
	};
	let af = if ((a ^ b ^ r) & 0x10) != 0 { AF } else { 0 };
	let of = if (((a ^ b) & (a ^ r)) & sign) != 0 {
		OF
	} else {
		0
	};
	(eflags & !ARITH_MASK) | w.szp(r) | cf | af | of | RESERVED1
}

#[inline]
fn materialize_logic(eflags: u32, w: Width, res: u32) -> u32 {
	let r = res & w.mask();
	(eflags & !ARITH_MASK) | w.szp(r) | RESERVED1
}

#[inline]
fn materialize_shl(eflags: u32, w: Width, lhs: u32, rhs: u32, res: u32) -> u32 {
	let count = rhs & 0x1F;
	if count == 0 {
		return eflags | RESERVED1;
	}
	let bits = w.bits();
	let v = lhs & w.mask();
	let r = res & w.mask();
	let cf_bit = if count < bits {
		(v >> (bits - count)) & 1
	} else if count == bits {
		v & 1
	} else {
		0
	};
	let cf = if cf_bit != 0 { CF } else { 0 };
	let msb = u32::from((r & w.sign_bit()) != 0);
	let of = if (msb ^ cf_bit) != 0 { OF } else { 0 };
	(eflags & !ARITH_MASK) | w.szp(r) | cf | of | RESERVED1
}

#[inline]
fn materialize_shr(eflags: u32, w: Width, lhs: u32, rhs: u32, res: u32) -> u32 {
	let count = rhs & 0x1F;
	if count == 0 {
		return eflags | RESERVED1;
	}
	let bits = w.bits();
	let v = lhs & w.mask();
	let r = res & w.mask();
	let cf_bit = if count < bits {
		(v >> (count - 1)) & 1
	} else if count == bits {
		(v >> (bits - 1)) & 1
	} else {
		0
	};
	let cf = if cf_bit != 0 { CF } else { 0 };
	let of = if count == 1 && (v & w.sign_bit()) != 0 {
		OF
	} else {
		0
	};
	(eflags & !ARITH_MASK) | w.szp(r) | cf | of | RESERVED1
}

#[inline]
fn materialize_sar(eflags: u32, w: Width, lhs: u32, rhs: u32, res: u32) -> u32 {
	let count = rhs & 0x1F;
	if count == 0 {
		return eflags | RESERVED1;
	}
	let bits = w.bits();
	let sv = w.sign_extend_i32(lhs);
	let r = res & w.mask();
	let cf_bit = if count < bits {
		((sv >> (count - 1)) as u32) & 1
	} else {
		u32::from(sv < 0)
	};
	let cf = if cf_bit != 0 { CF } else { 0 };
	(eflags & !ARITH_MASK) | w.szp(r) | cf | RESERVED1
}

pub extern "C" fn jit_materialize_flags(eflags: u32, op: u32, lhs: u32, rhs: u32, res: u32) -> u32 {
	materialize_flags(eflags, op, lhs, rhs, res)
}

/// Wide 64/32 `DIV`/`IDIV` helper invoked from cold JIT/AOT code when
/// `EDX:EAX` does not fit in a single 32-bit PPC `divwu`/`divw`. Writes
/// `(quotient, remainder)` into `cpu.jit_scratch_f64` and returns `1`, or
/// returns `0` on `#DE` (divide by zero or quotient overflow) without touching
/// architectural state.
pub extern "C" fn jit_div64_32(
	cpu: &mut CpuState,
	eax: u32,
	edx: u32,
	divisor: u32,
	signed: u32,
) -> u32 {
	if divisor == 0 {
		return 0;
	}
	let dividend = u64::from(eax) | (u64::from(edx) << 32);
	let (q, r) = if signed != 0 {
		let num = dividend as i64;
		let den = i64::from(divisor as i32);
		if num == i64::MIN && den == -1 {
			return 0;
		}
		let q = num / den;
		let r = num % den;
		let Ok(q32) = i32::try_from(q) else {
			return 0;
		};
		(q32 as u32, (r as i32) as u32)
	} else {
		let den = u64::from(divisor);
		let q = dividend / den;
		let r = dividend % den;
		let Ok(q32) = u32::try_from(q) else {
			return 0;
		};
		(q32, r as u32)
	};
	cpu.jit_scratch_f64 = u64::from(q) | (u64::from(r) << 32);
	1
}

/// Reconstructs exact architectural `CpuState` from a faulting NT4 PowerPC
/// `CONTEXT` when a hardware exception occurs inside translated JIT code.
/// Returns `true` if `ctx.iar` matched a recorded JIT fault entry.
pub fn rollback_from_ppc_context(
	cpu: &mut CpuState,
	ctx: &ContextPpc,
	faults: &[FaultEntry],
) -> bool {
	rollback_from_ppc_context_with_helper(cpu, ctx, faults, &[])
}

/// Like `rollback_from_ppc_context`, also unwinding faults raised inside a
/// leaf helper called directly from JIT code via `bctrl` (where `ctx.lr - 4`
/// identifies the recorded `bctrl` fault entry).
pub fn rollback_from_ppc_context_with_helper(
	cpu: &mut CpuState,
	ctx: &ContextPpc,
	faults: &[FaultEntry],
	helper_ranges: &[core::ops::Range<u32>],
) -> bool {
	let lookup_pc = if helper_ranges.iter().any(|r| r.contains(&ctx.iar)) {
		ctx.lr.wrapping_sub(4)
	} else {
		ctx.iar
	};
	let Ok(idx) = faults.binary_search_by_key(&lookup_pc, |e| e.ppc_pc) else {
		return false;
	};
	for i in 0..8 {
		cpu.regs[i] = ctx.gpr[ppc::x86_gpr(i) as usize];
	}
	cpu.eip = faults[idx].x86_eip;
	let lazy = ctx.gpr[ppc::R_LAZY_OP as usize];
	// r5 and r6 hold the first address and raw bits even on the unaligned
	// byte path. The intervening PUSH may already have changed the source.
	let pending = (lazy >> 16) as u16;
	if pending != 0 {
		crate::cpu::fpu::block::recover_load(
			cpu,
			pending & PENDING_FILD != 0,
			cpu.eip.wrapping_sub(u32::from(pending & !PENDING_FILD)),
			ctx.gpr[ppc::R_S2 as usize],
			ctx.gpr[ppc::R_S3 as usize],
		);
	}
	cpu.eflags = materialize_flags(
		ctx.gpr[ppc::R_EFLAGS as usize],
		lazy & 0xffff,
		ctx.gpr[ppc::R_LAZY_LHS as usize],
		ctx.gpr[ppc::R_LAZY_RHS as usize],
		ctx.gpr[ppc::R_LAZY_RES as usize],
	);
	true
}
