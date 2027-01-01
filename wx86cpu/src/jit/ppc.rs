// SPDX-License-Identifier: GPL-2.0-only

//! 32-bit PowerPC instruction encoder targeting NT 4.0 PowerPC
//! (MPC604/750/7400).
//!
//! Only emits base 32-bit PowerPC instructions valid on 604, G3 (750), and G4
//! (7400) without 64-bit, `fsqrt`, `isel`, or `popcntb` extensions.

extern crate alloc;

use alloc::vec::Vec;

// Fixed register map while inside JIT code. All 18 callee-saved GPRs r14..r31
// stay live across C helper calls, so CpuResetToConsistentState can reconstruct
// architectural x86 state directly from NT4's PPC CONTEXT record.
pub const R_ZERO: u8 = 0;
pub const R_SP: u8 = 1;
pub const R_TOC: u8 = 2;
pub const R_S0: u8 = 3;
pub const R_S1: u8 = 4;
pub const R_S2: u8 = 5;
pub const R_S3: u8 = 6;
pub const R_S4: u8 = 7;
pub const R_S5: u8 = 8;
pub const R_S6: u8 = 9;
pub const R_S7: u8 = 10;
pub const R_S8: u8 = 11;
pub const R_S9: u8 = 12;
pub const R_TEB: u8 = 13;

pub const R_EAX: u8 = 14;
pub const R_ECX: u8 = 15;
pub const R_EDX: u8 = 16;
pub const R_EBX: u8 = 17;
pub const R_ESP: u8 = 18;
pub const R_EBP: u8 = 19;
pub const R_ESI: u8 = 20;
pub const R_EDI: u8 = 21;
pub const R_CPU: u8 = 22;
pub const R_EFLAGS: u8 = 23;
pub const R_FSBASE: u8 = 24;
pub const R_LAZY_OP: u8 = 25;
pub const R_LAZY_LHS: u8 = 26;
pub const R_LAZY_RHS: u8 = 27;
pub const R_LAZY_RES: u8 = 28;
pub const R_BUDGET: u8 = 29;
pub const R_DISPATCH: u8 = 30;
pub const R_EXIT: u8 = 31;

/// Returns the pinned PPC GPR holding 32-bit x86 GPR `idx` (`0..=7`).
#[inline]
#[must_use]
pub const fn x86_gpr(idx: usize) -> u8 {
	R_EAX + (idx as u8)
}

// PPC branch condition (BO, BI) pairs for CR0 (LT=0, GT=1, EQ=2, SO/UN=3).
pub const BO_TRUE: u8 = 12;
pub const BO_FALSE: u8 = 4;
pub const CR0_LT: u8 = 0;
pub const CR0_GT: u8 = 1;
pub const CR0_EQ: u8 = 2;
pub const CR0_SO: u8 = 3;

#[derive(Clone, Copy, Debug)]
pub struct BranchFixup {
	pub insn_idx: usize,
	pub kind: FixupKind,
}

#[derive(Clone, Copy, Debug)]
pub enum FixupKind {
	B,
	Bc { bo: u8, bi: u8 },
}

pub struct PpcEmitter {
	pub code: Vec<u32>,
}

impl Default for PpcEmitter {
	fn default() -> Self {
		Self::new()
	}
}

impl PpcEmitter {
	#[must_use]
	pub fn new() -> Self {
		Self {
			code: Vec::with_capacity(256),
		}
	}

	pub fn clear(&mut self) {
		self.code.clear();
	}

	#[inline]
	#[must_use]
	pub fn len(&self) -> usize {
		self.code.len()
	}

	#[inline]
	#[must_use]
	pub fn is_empty(&self) -> bool {
		self.code.is_empty()
	}

	#[inline]
	#[must_use]
	pub fn byte_offset(&self) -> u32 {
		(self.code.len() * 4) as u32
	}

	#[inline]
	pub fn emit(&mut self, word: u32) {
		self.code.push(word);
	}

	// Instruction format helpers (PowerPC Book I bit numbering: bit 0 is MSB).
	#[inline]
	const fn d_form(op: u32, rt: u8, ra: u8, d: u16) -> u32 {
		(op << 26) | ((rt as u32) << 21) | ((ra as u32) << 16) | (d as u32)
	}

	#[inline]
	const fn x_form(op: u32, rt: u8, ra: u8, rb: u8, xo: u32, rc: bool) -> u32 {
		(op << 26)
			| ((rt as u32) << 21)
			| ((ra as u32) << 16)
			| ((rb as u32) << 11)
			| (xo << 1)
			| (rc as u32)
	}

	#[inline]
	const fn xo_form(op: u32, rt: u8, ra: u8, rb: u8, oe: bool, xo: u32, rc: bool) -> u32 {
		(op << 26)
			| ((rt as u32) << 21)
			| ((ra as u32) << 16)
			| ((rb as u32) << 11)
			| ((oe as u32) << 10)
			| (xo << 1)
			| (rc as u32)
	}

	#[inline]
	const fn m_form(op: u32, rs: u8, ra: u8, sh: u8, mb: u8, me: u8, rc: bool) -> u32 {
		(op << 26)
			| ((rs as u32) << 21)
			| ((ra as u32) << 16)
			| ((sh as u32) << 11)
			| ((mb as u32) << 6)
			| ((me as u32) << 1)
			| (rc as u32)
	}

	#[inline]
	const fn a_form(op: u32, frt: u8, fra: u8, frb: u8, frc: u8, xo: u32, rc: bool) -> u32 {
		(op << 26)
			| ((frt as u32) << 21)
			| ((fra as u32) << 16)
			| ((frb as u32) << 11)
			| ((frc as u32) << 6)
			| (xo << 1)
			| (rc as u32)
	}

	// --- Immediates and moves ---

	pub fn nop(&mut self) {
		self.emit(0x6000_0000);
	}

	pub fn mr(&mut self, ra: u8, rs: u8) {
		if ra != rs {
			self.or(ra, rs, rs);
		}
	}

	pub fn li(&mut self, rt: u8, imm: i16) {
		self.emit(Self::d_form(14, rt, 0, imm as u16));
	}

	pub fn lis(&mut self, rt: u8, imm: i16) {
		self.emit(Self::d_form(15, rt, 0, imm as u16));
	}

	pub fn li32(&mut self, rt: u8, val: u32) {
		let lo = val as i16;
		if (lo as i32 as u32) == val {
			self.li(rt, lo);
		} else if (val & 0xFFFF) == 0 {
			self.lis(rt, (val >> 16) as i16);
		} else {
			self.lis(rt, (val >> 16) as i16);
			self.ori(rt, rt, val as u16);
		}
	}

	/// Emits a fixed 2-instruction 32-bit immediate load (always 8 bytes,
	/// suitable for later in-place patching).
	pub fn li32_fixed(&mut self, rt: u8, val: u32) {
		self.lis(rt, (val >> 16) as i16);
		self.ori(rt, rt, val as u16);
	}

	// --- Integer arithmetic ---

	pub fn addi(&mut self, rt: u8, ra: u8, si: i16) {
		debug_assert_ne!(ra, 0, "addi with r0 is li");
		self.emit(Self::d_form(14, rt, ra, si as u16));
	}

	pub fn addis(&mut self, rt: u8, ra: u8, si: i16) {
		debug_assert_ne!(ra, 0, "addis with r0 is lis");
		self.emit(Self::d_form(15, rt, ra, si as u16));
	}

	pub fn addic_dot(&mut self, rt: u8, ra: u8, si: i16) {
		self.emit(Self::d_form(13, rt, ra, si as u16));
	}

	pub fn subfic(&mut self, rt: u8, ra: u8, si: i16) {
		self.emit(Self::d_form(8, rt, ra, si as u16));
	}

	pub fn add(&mut self, rt: u8, ra: u8, rb: u8) {
		self.emit(Self::xo_form(31, rt, ra, rb, false, 266, false));
	}

	pub fn add_dot(&mut self, rt: u8, ra: u8, rb: u8) {
		self.emit(Self::xo_form(31, rt, ra, rb, false, 266, true));
	}

	/// `rt = rb - ra` (PPC operand order!).
	pub fn subf(&mut self, rt: u8, ra: u8, rb: u8) {
		self.emit(Self::xo_form(31, rt, ra, rb, false, 40, false));
	}

	/// `rt = lhs - rhs` (normal order wrapper over `subf`).
	pub fn sub(&mut self, rt: u8, lhs: u8, rhs: u8) {
		self.subf(rt, rhs, lhs);
	}

	pub fn addc(&mut self, rt: u8, ra: u8, rb: u8) {
		self.emit(Self::xo_form(31, rt, ra, rb, false, 10, false));
	}

	pub fn adde(&mut self, rt: u8, ra: u8, rb: u8) {
		self.emit(Self::xo_form(31, rt, ra, rb, false, 138, false));
	}

	pub fn subfc(&mut self, rt: u8, ra: u8, rb: u8) {
		self.emit(Self::xo_form(31, rt, ra, rb, false, 8, false));
	}

	pub fn subfe(&mut self, rt: u8, ra: u8, rb: u8) {
		self.emit(Self::xo_form(31, rt, ra, rb, false, 136, false));
	}

	pub fn neg(&mut self, rt: u8, ra: u8) {
		self.emit(Self::xo_form(31, rt, ra, 0, false, 104, false));
	}

	pub fn mullw(&mut self, rt: u8, ra: u8, rb: u8) {
		self.emit(Self::xo_form(31, rt, ra, rb, false, 235, false));
	}

	pub fn mulhw(&mut self, rt: u8, ra: u8, rb: u8) {
		self.emit(Self::xo_form(31, rt, ra, rb, false, 75, false));
	}

	pub fn mulhwu(&mut self, rt: u8, ra: u8, rb: u8) {
		self.emit(Self::xo_form(31, rt, ra, rb, false, 11, false));
	}

	pub fn divw(&mut self, rt: u8, ra: u8, rb: u8) {
		self.emit(Self::xo_form(31, rt, ra, rb, false, 491, false));
	}

	pub fn divwu(&mut self, rt: u8, ra: u8, rb: u8) {
		self.emit(Self::xo_form(31, rt, ra, rb, false, 459, false));
	}

	pub fn add_imm32(&mut self, rt: u8, ra: u8, imm: u32) {
		if imm == 0 {
			self.mr(rt, ra);
			return;
		}
		let lo = imm as i16;
		if (lo as i32 as u32) == imm {
			self.addi(rt, ra, lo);
		} else {
			let hi = ((imm.wrapping_add(0x8000)) >> 16) as i16;
			self.addis(rt, ra, hi);
			if lo != 0 {
				self.addi(rt, rt, lo);
			}
		}
	}

	// --- Bitwise, shifts, rotates, extensions ---

	pub fn ori(&mut self, ra: u8, rs: u8, ui: u16) {
		self.emit(Self::d_form(24, rs, ra, ui));
	}

	pub fn oris(&mut self, ra: u8, rs: u8, ui: u16) {
		self.emit(Self::d_form(25, rs, ra, ui));
	}

	pub fn xori(&mut self, ra: u8, rs: u8, ui: u16) {
		self.emit(Self::d_form(26, rs, ra, ui));
	}

	pub fn xoris(&mut self, ra: u8, rs: u8, ui: u16) {
		self.emit(Self::d_form(27, rs, ra, ui));
	}

	pub fn andi_dot(&mut self, ra: u8, rs: u8, ui: u16) {
		self.emit(Self::d_form(28, rs, ra, ui));
	}

	pub fn andis_dot(&mut self, ra: u8, rs: u8, ui: u16) {
		self.emit(Self::d_form(29, rs, ra, ui));
	}

	pub fn and(&mut self, ra: u8, rs: u8, rb: u8) {
		self.emit(Self::x_form(31, rs, ra, rb, 28, false));
	}

	pub fn and_dot(&mut self, ra: u8, rs: u8, rb: u8) {
		self.emit(Self::x_form(31, rs, ra, rb, 28, true));
	}

	pub fn andc(&mut self, ra: u8, rs: u8, rb: u8) {
		self.emit(Self::x_form(31, rs, ra, rb, 60, false));
	}

	pub fn or(&mut self, ra: u8, rs: u8, rb: u8) {
		self.emit(Self::x_form(31, rs, ra, rb, 444, false));
	}

	pub fn or_dot(&mut self, ra: u8, rs: u8, rb: u8) {
		self.emit(Self::x_form(31, rs, ra, rb, 444, true));
	}

	pub fn xor(&mut self, ra: u8, rs: u8, rb: u8) {
		self.emit(Self::x_form(31, rs, ra, rb, 316, false));
	}

	pub fn xor_dot(&mut self, ra: u8, rs: u8, rb: u8) {
		self.emit(Self::x_form(31, rs, ra, rb, 316, true));
	}

	pub fn nor(&mut self, ra: u8, rs: u8, rb: u8) {
		self.emit(Self::x_form(31, rs, ra, rb, 124, false));
	}

	pub fn not(&mut self, ra: u8, rs: u8) {
		self.nor(ra, rs, rs);
	}

	pub fn slw(&mut self, ra: u8, rs: u8, rb: u8) {
		self.emit(Self::x_form(31, rs, ra, rb, 24, false));
	}

	pub fn srw(&mut self, ra: u8, rs: u8, rb: u8) {
		self.emit(Self::x_form(31, rs, ra, rb, 536, false));
	}

	pub fn sraw(&mut self, ra: u8, rs: u8, rb: u8) {
		self.emit(Self::x_form(31, rs, ra, rb, 792, false));
	}

	pub fn srawi(&mut self, ra: u8, rs: u8, sh: u8) {
		self.emit(Self::x_form(31, rs, ra, sh & 31, 824, false));
	}

	pub fn rlwinm(&mut self, ra: u8, rs: u8, sh: u8, mb: u8, me: u8) {
		self.emit(Self::m_form(21, rs, ra, sh & 31, mb & 31, me & 31, false));
	}

	pub fn rlwinm_dot(&mut self, ra: u8, rs: u8, sh: u8, mb: u8, me: u8) {
		self.emit(Self::m_form(21, rs, ra, sh & 31, mb & 31, me & 31, true));
	}

	pub fn rlwimi(&mut self, ra: u8, rs: u8, sh: u8, mb: u8, me: u8) {
		self.emit(Self::m_form(20, rs, ra, sh & 31, mb & 31, me & 31, false));
	}

	pub fn rlwnm(&mut self, ra: u8, rs: u8, rb: u8, mb: u8, me: u8) {
		self.emit(Self::m_form(23, rs, ra, rb, mb & 31, me & 31, false));
	}

	pub fn slwi(&mut self, ra: u8, rs: u8, n: u8) {
		if n == 0 {
			self.mr(ra, rs);
		} else {
			self.rlwinm(ra, rs, n, 0, 31 - n);
		}
	}

	pub fn srwi(&mut self, ra: u8, rs: u8, n: u8) {
		if n == 0 {
			self.mr(ra, rs);
		} else {
			self.rlwinm(ra, rs, 32 - n, n, 31);
		}
	}

	pub fn extsb(&mut self, ra: u8, rs: u8) {
		self.emit(Self::x_form(31, rs, ra, 0, 954, false));
	}

	pub fn extsh(&mut self, ra: u8, rs: u8) {
		self.emit(Self::x_form(31, rs, ra, 0, 922, false));
	}

	pub fn cntlzw(&mut self, ra: u8, rs: u8) {
		self.emit(Self::x_form(31, rs, ra, 0, 26, false));
	}

	// --- Compares ---

	pub fn cmpwi(&mut self, ra: u8, si: i16) {
		self.emit(Self::d_form(11, 0, ra, si as u16));
	}

	pub fn cmplwi(&mut self, ra: u8, ui: u16) {
		self.emit(Self::d_form(10, 0, ra, ui));
	}

	pub fn cmpw(&mut self, ra: u8, rb: u8) {
		self.emit(Self::x_form(31, 0, ra, rb, 0, false));
	}

	pub fn cmplw(&mut self, ra: u8, rb: u8) {
		self.emit(Self::x_form(31, 0, ra, rb, 32, false));
	}

	/// BF selects a condition register field. Keep the guard and cache
	/// dispatch comparisons in CR0 separate from deferred x86 conditions.
	pub fn compare(&mut self, bf: u8, signed: bool, ra: u8, rb: u8) {
		debug_assert!(bf < 8);
		self.emit(Self::x_form(
			31,
			bf << 2,
			ra,
			rb,
			if signed { 0 } else { 32 },
			false,
		));
	}

	pub fn compare_imm(&mut self, bf: u8, ra: u8, si: i16) {
		debug_assert!(bf < 8);
		self.emit(Self::d_form(11, bf << 2, ra, si as u16));
	}

	pub fn compare_zero(&mut self, bf: u8, ra: u8) {
		self.compare_imm(bf, ra, 0);
	}

	// --- Loads and stores ---

	pub fn lbz(&mut self, rt: u8, ra: u8, d: i16) {
		self.emit(Self::d_form(34, rt, ra, d as u16));
	}

	pub fn lhz(&mut self, rt: u8, ra: u8, d: i16) {
		self.emit(Self::d_form(40, rt, ra, d as u16));
	}

	pub fn lwz(&mut self, rt: u8, ra: u8, d: i16) {
		self.emit(Self::d_form(32, rt, ra, d as u16));
	}

	pub fn stb(&mut self, rs: u8, ra: u8, d: i16) {
		self.emit(Self::d_form(38, rs, ra, d as u16));
	}

	pub fn sth(&mut self, rs: u8, ra: u8, d: i16) {
		self.emit(Self::d_form(44, rs, ra, d as u16));
	}

	pub fn stw(&mut self, rs: u8, ra: u8, d: i16) {
		self.emit(Self::d_form(36, rs, ra, d as u16));
	}

	pub fn lbzx(&mut self, rt: u8, ra: u8, rb: u8) {
		self.emit(Self::x_form(31, rt, ra, rb, 87, false));
	}

	pub fn lhzx(&mut self, rt: u8, ra: u8, rb: u8) {
		self.emit(Self::x_form(31, rt, ra, rb, 279, false));
	}

	pub fn lwzx(&mut self, rt: u8, ra: u8, rb: u8) {
		self.emit(Self::x_form(31, rt, ra, rb, 23, false));
	}

	pub fn stbx(&mut self, rs: u8, ra: u8, rb: u8) {
		self.emit(Self::x_form(31, rs, ra, rb, 215, false));
	}

	pub fn sthx(&mut self, rs: u8, ra: u8, rb: u8) {
		self.emit(Self::x_form(31, rs, ra, rb, 407, false));
	}

	pub fn stwx(&mut self, rs: u8, ra: u8, rb: u8) {
		self.emit(Self::x_form(31, rs, ra, rb, 151, false));
	}

	// --- Floating point (IEEE 32/64-bit hardware FPU) ---

	pub fn lfs(&mut self, frt: u8, ra: u8, d: i16) {
		self.emit(Self::d_form(48, frt, ra, d as u16));
	}

	pub fn lfd(&mut self, frt: u8, ra: u8, d: i16) {
		self.emit(Self::d_form(50, frt, ra, d as u16));
	}

	pub fn stfs(&mut self, frs: u8, ra: u8, d: i16) {
		self.emit(Self::d_form(52, frs, ra, d as u16));
	}

	pub fn stfd(&mut self, frs: u8, ra: u8, d: i16) {
		self.emit(Self::d_form(54, frs, ra, d as u16));
	}

	pub fn fadds(&mut self, frt: u8, fra: u8, frb: u8) {
		self.emit(Self::a_form(59, frt, fra, frb, 0, 21, false));
	}

	pub fn fsubs(&mut self, frt: u8, fra: u8, frb: u8) {
		self.emit(Self::a_form(59, frt, fra, frb, 0, 20, false));
	}

	pub fn fmuls(&mut self, frt: u8, fra: u8, frc: u8) {
		self.emit(Self::a_form(59, frt, fra, 0, frc, 25, false));
	}

	pub fn fdivs(&mut self, frt: u8, fra: u8, frb: u8) {
		self.emit(Self::a_form(59, frt, fra, frb, 0, 18, false));
	}

	pub fn fadd(&mut self, frt: u8, fra: u8, frb: u8) {
		self.emit(Self::a_form(63, frt, fra, frb, 0, 21, false));
	}

	pub fn fsub(&mut self, frt: u8, fra: u8, frb: u8) {
		self.emit(Self::a_form(63, frt, fra, frb, 0, 20, false));
	}

	pub fn fmul(&mut self, frt: u8, fra: u8, frc: u8) {
		self.emit(Self::a_form(63, frt, fra, 0, frc, 25, false));
	}

	pub fn fdiv(&mut self, frt: u8, fra: u8, frb: u8) {
		self.emit(Self::a_form(63, frt, fra, frb, 0, 18, false));
	}

	pub fn frsp(&mut self, frt: u8, frb: u8) {
		self.emit(Self::x_form(63, frt, 0, frb, 12, false));
	}

	pub fn fmr(&mut self, frt: u8, frb: u8) {
		self.emit(Self::x_form(63, frt, 0, frb, 72, false));
	}

	pub fn fneg(&mut self, frt: u8, frb: u8) {
		self.emit(Self::x_form(63, frt, 0, frb, 40, false));
	}

	pub fn fabs(&mut self, frt: u8, frb: u8) {
		self.emit(Self::x_form(63, frt, 0, frb, 264, false));
	}

	pub fn fcmpu(&mut self, bf: u8, fra: u8, frb: u8) {
		self.emit(Self::x_form(63, bf << 2, fra, frb, 0, false));
	}

	pub fn fctiwz(&mut self, frt: u8, frb: u8) {
		self.emit(Self::x_form(63, frt, 0, frb, 15, false));
	}

	// --- Branches and SPRs ---

	#[inline]
	#[must_use]
	pub const fn encode_b(rel_bytes: i32) -> u32 {
		(18 << 26) | ((rel_bytes as u32) & 0x03FF_FFFC)
	}

	#[inline]
	#[must_use]
	pub const fn encode_bl(rel_bytes: i32) -> u32 {
		Self::encode_b(rel_bytes) | 1
	}

	#[inline]
	#[must_use]
	pub const fn encode_bc(bo: u8, bi: u8, rel_bytes: i32) -> u32 {
		(16 << 26) | ((bo as u32) << 21) | ((bi as u32) << 16) | ((rel_bytes as u32) & 0x0000_FFFC)
	}

	pub fn bl_placeholder(&mut self) -> usize {
		let insn_idx = self.code.len();
		self.emit(Self::encode_bl(0));
		insn_idx
	}

	pub fn b_placeholder(&mut self) -> BranchFixup {
		let insn_idx = self.code.len();
		self.nop();
		BranchFixup {
			insn_idx,
			kind: FixupKind::B,
		}
	}

	pub fn bc_placeholder(&mut self, bo: u8, bi: u8) -> BranchFixup {
		let insn_idx = self.code.len();
		self.nop();
		BranchFixup {
			insn_idx,
			kind: FixupKind::Bc { bo, bi },
		}
	}

	pub fn b_to(&mut self, target_idx: usize) {
		let rel = ((target_idx as isize - self.code.len() as isize) * 4) as i32;
		self.emit(Self::encode_b(rel));
	}

	pub fn bdnz_to(&mut self, target_idx: usize) {
		self.bc_to(16, 0, target_idx);
	}

	pub fn bc_to(&mut self, bo: u8, bi: u8, target_idx: usize) {
		let rel = ((target_idx as isize - self.code.len() as isize) * 4) as i32;
		self.emit(Self::encode_bc(bo, bi, rel));
	}

	pub fn patch_here(&mut self, fixup: BranchFixup) {
		self.patch_to(fixup, self.code.len());
	}

	pub fn patch_to(&mut self, fixup: BranchFixup, target_idx: usize) {
		let rel = ((target_idx as isize - fixup.insn_idx as isize) * 4) as i32;
		self.code[fixup.insn_idx] = match fixup.kind {
			FixupKind::B => Self::encode_b(rel),
			FixupKind::Bc { bo, bi } => Self::encode_bc(bo, bi, rel),
		};
	}

	pub fn beq_placeholder(&mut self) -> BranchFixup {
		self.bc_placeholder(BO_TRUE, CR0_EQ)
	}

	pub fn bne_placeholder(&mut self) -> BranchFixup {
		self.bc_placeholder(BO_FALSE, CR0_EQ)
	}

	pub fn blt_placeholder(&mut self) -> BranchFixup {
		self.bc_placeholder(BO_TRUE, CR0_LT)
	}

	pub fn bge_placeholder(&mut self) -> BranchFixup {
		self.bc_placeholder(BO_FALSE, CR0_LT)
	}

	pub fn bgt_placeholder(&mut self) -> BranchFixup {
		self.bc_placeholder(BO_TRUE, CR0_GT)
	}

	pub fn ble_placeholder(&mut self) -> BranchFixup {
		self.bc_placeholder(BO_FALSE, CR0_GT)
	}

	pub fn bun_placeholder(&mut self) -> BranchFixup {
		self.bc_placeholder(BO_TRUE, CR0_SO)
	}

	pub fn mtctr(&mut self, rs: u8) {
		// mtspr CTR (SPR 9 -> split field = 9 << 5)
		self.emit(Self::x_form(31, rs, 9, 0, 467, false));
	}

	pub fn mfctr(&mut self, rt: u8) {
		self.emit(Self::x_form(31, rt, 9, 0, 339, false));
	}

	pub fn mflr(&mut self, rt: u8) {
		self.emit(Self::x_form(31, rt, 8, 0, 339, false));
	}

	pub fn mtlr(&mut self, rs: u8) {
		// mtspr LR (SPR 8 -> split field = 8 << 5)
		self.emit(Self::x_form(31, rs, 8, 0, 467, false));
	}

	pub fn bctr(&mut self) {
		self.emit((19 << 26) | (20 << 21) | (528 << 1));
	}

	pub fn beqctr(&mut self) {
		self.emit((19 << 26) | (u32::from(BO_TRUE) << 21) | (u32::from(CR0_EQ) << 16) | (528 << 1));
	}

	/// `beqctr+`: sets the PowerPC `y` hint bit so MPC7400 statically predicts
	/// the indirect jump taken on hit.
	pub fn beqctr_taken(&mut self) {
		self.emit(
			(19 << 26) | (u32::from(BO_TRUE | 1) << 21) | (u32::from(CR0_EQ) << 16) | (528 << 1),
		);
	}

	pub fn bctrl(&mut self) {
		self.emit((19 << 26) | (20 << 21) | (528 << 1) | 1);
	}

	pub fn blr(&mut self) {
		self.emit((19 << 26) | (20 << 21) | (16 << 1));
	}

	pub fn bclr(&mut self, bo: u8, bi: u8) {
		self.emit((19 << 26) | (u32::from(bo) << 21) | (u32::from(bi) << 16) | (16 << 1));
	}

	pub fn beqlr(&mut self) {
		self.bclr(BO_TRUE, CR0_EQ);
	}

	pub fn bnelr(&mut self) {
		self.bclr(BO_FALSE, CR0_EQ);
	}

	pub fn blelr(&mut self) {
		self.bclr(BO_FALSE, CR0_GT);
	}

	pub fn mfcr(&mut self, rt: u8) {
		self.emit(Self::x_form(31, rt, 0, 0, 19, false));
	}

	pub fn lwarx(&mut self, rt: u8, ra: u8, rb: u8) {
		self.emit(Self::x_form(31, rt, ra, rb, 20, false));
	}

	pub fn stwcx_dot(&mut self, rs: u8, ra: u8, rb: u8) {
		self.emit(Self::x_form(31, rs, ra, rb, 150, true));
	}

	pub fn sync(&mut self) {
		self.emit(Self::x_form(31, 0, 0, 0, 598, false));
	}

	pub fn isync(&mut self) {
		self.emit(Self::x_form(19, 0, 0, 0, 150, false));
	}
}
