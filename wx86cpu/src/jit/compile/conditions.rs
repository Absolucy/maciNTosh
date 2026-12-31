// SPDX-License-Identifier: GPL-2.0-only

//! Compile-time knowledge of the existing r25..r28 lazy flag tuple. The
//! tuple, not the volatile CR fields, is authoritative at faults and exits.

use super::{BlockCompiler, BlockTarget, LazyState};
use crate::{
	cpu::alu::Width,
	jit::{
		LAZY_ADD8, LAZY_ADD16, LAZY_ADD32, LAZY_DEC8, LAZY_DEC16, LAZY_DEC32, LAZY_INC8,
		LAZY_INC16, LAZY_INC32, LAZY_LOGIC8, LAZY_LOGIC16, LAZY_LOGIC32, LAZY_SAR8, LAZY_SAR16,
		LAZY_SAR32, LAZY_SHL8, LAZY_SHL16, LAZY_SHL32, LAZY_SHR8, LAZY_SHR16, LAZY_SHR32,
		LAZY_SUB8, LAZY_SUB16, LAZY_SUB32,
		ppc::{
			BO_FALSE, BO_TRUE, BranchFixup, CR0_EQ, CR0_GT, CR0_LT, R_EFLAGS, R_LAZY_LHS,
			R_LAZY_OP, R_LAZY_RES, R_LAZY_RHS, R_S5, R_S6,
		},
	},
};

// ensure_carry(Unknown) tests INC..=DEC and LOGIC with one biased subtract.
const _: () = assert!(LAZY_LOGIC8 == LAZY_DEC32 + 1);

// Alignment guards, branch chaining and the FPU use CR0. CR2..4 are
// nonvolatile in the NT ABI. These three fields survive intervening guest
// MOVs, stack operations and each other, but not native helper calls.
const RESULT: u8 = 5;
const SIGNED: u8 = 6;
const UNSIGNED: u8 = 7;

impl<T: BlockTarget> BlockCompiler<'_, T> {
	/// A three-way comparison can branch to another Jcc in a different
	/// block. Reuse the pinned operands on that edge. Other predecessors
	/// still use the normal EFLAGS path, including direct trampoline entry.
	pub(super) fn incoming_comparison(&mut self, cc: u8) -> Option<(BranchFixup, BranchFixup)> {
		if self.lazy != LazyState::Unknown || !matches!(cc, 2 | 3 | 6 | 7) {
			return None;
		}
		self.em.cmpwi(R_LAZY_OP, LAZY_SUB32 as i16);
		let other = self.em.bne_placeholder();
		// SBB shares the SUB tag. An incoming borrow changes the result.
		self.em.sub(R_S5, R_LAZY_LHS, R_LAZY_RHS);
		self.em.cmpw(R_S5, R_LAZY_RES);
		let borrow = self.em.bne_placeholder();
		self.em.cmplw(R_LAZY_LHS, R_LAZY_RHS);
		let taken = match cc {
			2 => self.em.blt_placeholder(),
			3 => self.em.bge_placeholder(),
			6 => self.em.ble_placeholder(),
			7 => self.em.bgt_placeholder(),
			_ => unreachable!(),
		};
		let fallthrough = self.em.b_placeholder();
		self.em.patch_here(other);
		self.em.patch_here(borrow);
		Some((taken, fallthrough))
	}

	/// Return the PPC branch option and condition bit, or fall back to
	/// architectural EFLAGS for conditions such as parity and overflow.
	pub(super) fn deferred_condition(&mut self, cc: u8) -> Option<(u8, u8)> {
		let LazyState::Dirty { op, carry_in } = self.lazy else {
			return None;
		};
		let logic = matches!(op, LAZY_LOGIC8 | LAZY_LOGIC16 | LAZY_LOGIC32);
		let sub = !carry_in && matches!(op, LAZY_SUB8 | LAZY_SUB16 | LAZY_SUB32);
		let add = !carry_in && matches!(op, LAZY_ADD8 | LAZY_ADD16 | LAZY_ADD32);
		let inc = matches!(op, LAZY_INC8 | LAZY_INC16 | LAZY_INC32);
		let dec = matches!(op, LAZY_DEC8 | LAZY_DEC16 | LAZY_DEC32);
		let (field, bit, when_set) = match cc & !1 {
			0 | 2 if logic => {
				// CF and OF are both known clear. Compare a register to itself
				// to supply an always-set EQ bit without a helper.
				self.em.cmpw(R_LAZY_RES, R_LAZY_RES);
				return Some((if cc & 1 == 0 { BO_FALSE } else { BO_TRUE }, CR0_EQ));
			}
			2 if sub || add => (UNSIGNED, CR0_LT, true),
			4 if sub => (UNSIGNED, CR0_EQ, true),
			4 => (RESULT, CR0_EQ, true),
			6 if sub => (UNSIGNED, CR0_GT, false),
			6 if logic => (RESULT, CR0_EQ, true),
			8 => (RESULT, CR0_LT, true),
			12 if sub || inc || dec => (SIGNED, CR0_LT, true),
			14 if sub || inc || dec => (SIGNED, CR0_GT, false),
			12 if logic => (RESULT, CR0_LT, true),
			14 if logic => (RESULT, CR0_GT, false),
			_ => return None,
		};

		if self.live_cr & (1 << field) == 0 {
			let width = match op {
				LAZY_ADD8 | LAZY_SUB8 | LAZY_INC8 | LAZY_DEC8 | LAZY_LOGIC8 | LAZY_SHL8
				| LAZY_SHR8 | LAZY_SAR8 => Width::B8,
				LAZY_ADD16 | LAZY_SUB16 | LAZY_INC16 | LAZY_DEC16 | LAZY_LOGIC16 | LAZY_SHL16
				| LAZY_SHR16 | LAZY_SAR16 => Width::B16,
				_ => Width::B32,
			};
			match field {
				RESULT => {
					let res = self.signed_operand(R_LAZY_RES, R_S5, width);
					self.em.compare_zero(RESULT, res);
				}
				SIGNED if inc || dec => {
					// DEC x sets the same SF/ZF/OF as SUB x, 1; INC x matches
					// SUB x, -1.
					let lhs = self.signed_operand(R_LAZY_LHS, R_S5, width);
					self.em.compare_imm(SIGNED, lhs, if dec { 1 } else { -1 });
				}
				SIGNED => {
					let lhs = self.signed_operand(R_LAZY_LHS, R_S5, width);
					let rhs = self.signed_operand(R_LAZY_RHS, R_S6, width);
					self.em.compare(SIGNED, true, lhs, rhs);
				}
				// Plain ADD carries if the truncated result is below the
				// original LHS. ADC and SBB need their incoming carry too.
				UNSIGNED if add => self.em.compare(UNSIGNED, false, R_LAZY_RES, R_LAZY_LHS),
				UNSIGNED => self.em.compare(UNSIGNED, false, R_LAZY_LHS, R_LAZY_RHS),
				_ => unreachable!(),
			}
			self.live_cr |= 1 << field;
		}
		let on_set = when_set ^ (cc & 1 != 0);
		Some((if on_set { BO_TRUE } else { BO_FALSE }, field * 4 + bit))
	}

	fn signed_operand(&mut self, reg: u8, tmp: u8, w: Width) -> u8 {
		if w == Width::B32 {
			return reg;
		}
		self.emit_sext_width(tmp, reg, w);
		tmp
	}

	// Branchless CF = (subtrahend > minuend) || (subtrahend == minuend && rhs
	// != 0), exact for both plain ADD/SUB and carry-in ADC/SBB.
	fn emit_carry_sub32(&mut self, subtrahend: u8, minuend: u8) {
		self.em.subfic(R_S5, R_LAZY_RHS, 0);
		self.em.subfe(R_S5, subtrahend, minuend);
		self.em.subfe(R_S5, R_S5, R_S5);
		self.em.rlwimi(R_EFLAGS, R_S5, 0, 31, 31);
	}

	/// INC/DEC must preserve carry, and ADC/SBB consume it. Preserve the
	/// previous lazy tuple until all memory accesses have succeeded.
	pub(super) fn ensure_carry(&mut self) {
		match self.lazy {
			LazyState::Clean => {}
			LazyState::Unknown => {
				// Fast-path common incoming lazy tags without touching R_LAZY_*
				// so a fault before commit still reconstructs the prior flags.
				self.em.cmpwi(R_LAZY_OP, 0);
				let clean = self.em.beq_placeholder();
				self.em.cmpwi(R_LAZY_OP, LAZY_SUB32 as i16);
				let not_sub32 = self.em.bne_placeholder();
				self.em.subfic(R_S5, R_LAZY_RHS, 0);
				self.em.subfe(R_S5, R_LAZY_RES, R_LAZY_LHS);
				let set_ca = self.em.len();
				self.em.subfe(R_S5, R_S5, R_S5);
				let set_cf = self.em.len();
				self.em.rlwimi(R_EFLAGS, R_S5, 0, 31, 31);
				let done_cf = self.em.b_placeholder();

				self.em.patch_here(not_sub32);
				self.em.addi(R_S5, R_LAZY_OP, -(LAZY_INC8 as i16));
				self.em.cmplwi(R_S5, (LAZY_DEC32 - LAZY_INC8) as u16);
				let preserved = self.em.ble_placeholder();
				self.em.cmplwi(R_S5, (LAZY_LOGIC32 - LAZY_INC8) as u16);
				let not_logic = self.em.bgt_placeholder();
				self.em.rlwinm(R_EFLAGS, R_EFLAGS, 0, 0, 30);
				let done_logic = self.em.b_placeholder();

				self.em.patch_here(not_logic);
				self.em.cmpwi(R_LAZY_OP, LAZY_ADD32 as i16);
				let not_add32 = self.em.bne_placeholder();
				self.em.subfic(R_S5, R_LAZY_RHS, 0);
				self.em.subfe(R_S5, R_LAZY_LHS, R_LAZY_RES);
				self.em.b_to(set_ca);

				self.em.patch_here(not_add32);
				self.em.cmpwi(R_LAZY_OP, LAZY_SHL32 as i16);
				let not_shl32 = self.em.bne_placeholder();
				self.em.subfic(R_S5, R_LAZY_RHS, 32);
				self.em.srw(R_S5, R_LAZY_LHS, R_S5);
				self.em.b_to(set_cf);

				self.em.patch_here(not_shl32);
				self.emit_materialize_call();
				self.em.patch_here(done_cf);
				self.em.patch_here(done_logic);
				self.em.patch_here(preserved);
				self.em.patch_here(clean);
			}
			LazyState::Dirty {
				op: LAZY_INC8..=LAZY_DEC32,
				..
			} => {}
			LazyState::Dirty {
				op: LAZY_LOGIC8..=LAZY_LOGIC32,
				..
			} => {
				self.em.rlwinm(R_EFLAGS, R_EFLAGS, 0, 0, 30);
			}
			LazyState::Dirty { op: LAZY_SUB32, .. } => {
				self.emit_carry_sub32(R_LAZY_RES, R_LAZY_LHS);
			}
			LazyState::Dirty { op: LAZY_ADD32, .. } => {
				self.emit_carry_sub32(R_LAZY_LHS, R_LAZY_RES);
			}
			LazyState::Dirty { op: LAZY_SHL32, .. } => {
				self.em.subfic(R_S5, R_LAZY_RHS, 32);
				self.em.srw(R_S5, R_LAZY_LHS, R_S5);
				self.em.rlwimi(R_EFLAGS, R_S5, 0, 31, 31);
			}
			LazyState::Dirty {
				op: LAZY_SHR32 | LAZY_SAR32,
				..
			} => {
				self.em.addi(R_S5, R_LAZY_RHS, -1);
				self.em.srw(R_S5, R_LAZY_LHS, R_S5);
				self.em.rlwimi(R_EFLAGS, R_S5, 0, 31, 31);
			}
			_ => {
				if let Some((BO_TRUE, bit)) = self.deferred_condition(2) {
					self.em.mfcr(R_S5);
					self.em.rlwimi(R_EFLAGS, R_S5, (bit + 1) & 31, 31, 31);
				} else {
					self.materialize_flags_if_needed();
				}
			}
		}
	}
}
