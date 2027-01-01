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
			BO_FALSE, BO_TRUE, BranchFixup, CR0_EQ, CR0_GT, CR0_LT, PpcEmitter, R_EFLAGS, R_EXIT,
			R_LAZY_LHS, R_LAZY_OP, R_LAZY_RES, R_LAZY_RHS, R_S5, R_S6, R_S7, R_S8,
		},
	},
};

// Shared carry sync relies on contiguous ADD, SUB, INC..DEC, LOGIC, and shift tags.
const _: () = assert!(LAZY_LOGIC8 == LAZY_DEC32 + 1);

/// Shared pure-leaf PPC routine that synchronizes architectural `CF` (bit 0 of
/// `R_EFLAGS`) from the pending lazy tuple without touching `R_LAZY_*`, guest
/// GPRs, or `CR5..7`, and without ever faulting or calling Rust.
pub(crate) fn emit_ensure_carry_stub(em: &mut PpcEmitter) {
	// Hot path 1: clean flags -> return immediately.
	em.cmpwi(R_LAZY_OP, 0);
	em.beqlr();

	// Hot path 2: 32-bit SUB / CMP / SBB.
	em.cmpwi(R_LAZY_OP, LAZY_SUB32 as i16);
	let not_sub32 = em.bne_placeholder();
	em.subfic(R_S5, R_LAZY_RHS, 0);
	em.subfe(R_S5, R_LAZY_RES, R_LAZY_LHS);
	let finish_ca = em.len();
	em.subfe(R_S5, R_S5, R_S5);
	let finish_cf = em.len();
	em.rlwimi(R_EFLAGS, R_S5, 0, 31, 31);
	em.blr();

	// Hot path 3: INC..DEC preserve CF; LOGIC8..32 clear CF.
	em.patch_here(not_sub32);
	em.addi(R_S5, R_LAZY_OP, -(LAZY_INC8 as i16));
	em.cmplwi(R_S5, (LAZY_DEC32 - LAZY_INC8) as u16);
	em.blelr();
	em.cmplwi(R_S5, (LAZY_LOGIC32 - LAZY_INC8) as u16);
	let not_logic = em.bgt_placeholder();
	em.rlwinm(R_EFLAGS, R_EFLAGS, 0, 0, 30);
	em.blr();

	// Hot path 4: 32-bit ADD / ADC.
	em.patch_here(not_logic);
	em.cmpwi(R_LAZY_OP, LAZY_ADD32 as i16);
	let not_add32 = em.bne_placeholder();
	em.subfic(R_S5, R_LAZY_RHS, 0);
	em.subfe(R_S5, R_LAZY_LHS, R_LAZY_RES);
	em.b_to(finish_ca);

	// Narrow SUB8 / SUB16 (very frequent from byte tag / word bytecode compares).
	em.patch_here(not_add32);
	em.cmpwi(R_LAZY_OP, LAZY_SUB8 as i16);
	let not_sub8 = em.bne_placeholder();
	em.rlwinm(R_S6, R_LAZY_LHS, 0, 24, 31);
	em.rlwinm(R_S7, R_LAZY_RHS, 0, 24, 31);
	em.rlwinm(R_S8, R_LAZY_RES, 0, 24, 31);
	let sub_masked = em.len();
	em.subfic(R_S5, R_S7, 0);
	em.subfe(R_S5, R_S8, R_S6);
	em.b_to(finish_ca);

	em.patch_here(not_sub8);
	em.cmpwi(R_LAZY_OP, LAZY_SUB16 as i16);
	let not_sub16 = em.bne_placeholder();
	em.rlwinm(R_S6, R_LAZY_LHS, 0, 16, 31);
	em.rlwinm(R_S7, R_LAZY_RHS, 0, 16, 31);
	em.rlwinm(R_S8, R_LAZY_RES, 0, 16, 31);
	em.b_to(sub_masked);

	// Narrow ADD8 / ADD16.
	em.patch_here(not_sub16);
	em.cmpwi(R_LAZY_OP, LAZY_ADD8 as i16);
	let not_add8 = em.bne_placeholder();
	em.rlwinm(R_S6, R_LAZY_LHS, 0, 24, 31);
	em.rlwinm(R_S7, R_LAZY_RHS, 0, 24, 31);
	em.rlwinm(R_S8, R_LAZY_RES, 0, 24, 31);
	let add_masked = em.len();
	em.subfic(R_S5, R_S7, 0);
	em.subfe(R_S5, R_S6, R_S8);
	em.b_to(finish_ca);

	em.patch_here(not_add8);
	em.cmpwi(R_LAZY_OP, LAZY_ADD16 as i16);
	let not_add16 = em.bne_placeholder();
	em.rlwinm(R_S6, R_LAZY_LHS, 0, 16, 31);
	em.rlwinm(R_S7, R_LAZY_RHS, 0, 16, 31);
	em.rlwinm(R_S8, R_LAZY_RES, 0, 16, 31);
	em.b_to(add_masked);

	// Shifts: SHL8..32, SHR8..32, SAR8..32. Zero count preserves CF.
	em.patch_here(not_add16);
	em.andi_dot(R_S5, R_LAZY_RHS, 31);
	em.beqlr();

	// 32-bit shifts first.
	em.cmpwi(R_LAZY_OP, LAZY_SHL32 as i16);
	let not_shl32 = em.bne_placeholder();
	em.subfic(R_S5, R_S5, 32);
	em.srw(R_S5, R_LAZY_LHS, R_S5);
	em.b_to(finish_cf);

	em.patch_here(not_shl32);
	em.cmpwi(R_LAZY_OP, LAZY_SHR32 as i16);
	let not_shr32 = em.bne_placeholder();
	em.addi(R_S5, R_S5, -1);
	em.srw(R_S5, R_LAZY_LHS, R_S5);
	em.b_to(finish_cf);

	em.patch_here(not_shr32);
	em.cmpwi(R_LAZY_OP, LAZY_SAR32 as i16);
	let not_sar32 = em.bne_placeholder();
	em.addi(R_S5, R_S5, -1);
	em.sraw(R_S5, R_LAZY_LHS, R_S5);
	em.b_to(finish_cf);

	// Narrow shifts. On PPC32, srw by (bits - count) yields 0 whenever
	// count > bits because (bits - count) & 63 lies in 32..=63.
	em.patch_here(not_sar32);
	em.cmpwi(R_LAZY_OP, LAZY_SHL8 as i16);
	let not_shl8 = em.bne_placeholder();
	em.rlwinm(R_S6, R_LAZY_LHS, 0, 24, 31);
	em.subfic(R_S5, R_S5, 8);
	em.srw(R_S5, R_S6, R_S5);
	em.b_to(finish_cf);

	em.patch_here(not_shl8);
	em.cmpwi(R_LAZY_OP, LAZY_SHL16 as i16);
	let not_shl16 = em.bne_placeholder();
	em.rlwinm(R_S6, R_LAZY_LHS, 0, 16, 31);
	em.subfic(R_S5, R_S5, 16);
	em.srw(R_S5, R_S6, R_S5);
	em.b_to(finish_cf);

	em.patch_here(not_shl16);
	em.cmpwi(R_LAZY_OP, LAZY_SHR8 as i16);
	let not_shr8 = em.bne_placeholder();
	em.rlwinm(R_S6, R_LAZY_LHS, 0, 24, 31);
	em.addi(R_S5, R_S5, -1);
	em.srw(R_S5, R_S6, R_S5);
	em.b_to(finish_cf);

	em.patch_here(not_shr8);
	em.cmpwi(R_LAZY_OP, LAZY_SHR16 as i16);
	let not_shr16 = em.bne_placeholder();
	em.rlwinm(R_S6, R_LAZY_LHS, 0, 16, 31);
	em.addi(R_S5, R_S5, -1);
	em.srw(R_S5, R_S6, R_S5);
	em.b_to(finish_cf);

	em.patch_here(not_shr16);
	em.cmpwi(R_LAZY_OP, LAZY_SAR8 as i16);
	let not_sar8 = em.bne_placeholder();
	em.extsb(R_S6, R_LAZY_LHS);
	em.addi(R_S5, R_S5, -1);
	em.sraw(R_S5, R_S6, R_S5);
	em.b_to(finish_cf);

	em.patch_here(not_sar8);
	em.cmpwi(R_LAZY_OP, LAZY_SAR16 as i16);
	em.bnelr();
	em.extsh(R_S6, R_LAZY_LHS);
	em.addi(R_S5, R_S5, -1);
	em.sraw(R_S5, R_S6, R_S5);
	em.b_to(finish_cf);
}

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

	fn emit_carry_stub_call(&mut self) {
		let at = self.em.bl_placeholder();
		self.carry_fixups.push(at);
		if T::OFFLINE {
			self.target.helper(at);
		}
		self.em.mtlr(R_EXIT);
	}

	/// INC/DEC must preserve carry, and ADC/SBB consume it. Preserve the
	/// previous lazy tuple until all memory accesses have succeeded.
	pub(super) fn ensure_carry(&mut self) {
		match self.lazy {
			LazyState::Clean => {}
			LazyState::Unknown if T::WOWPPC => {
				self.emit_carry_stub_call();
			}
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
				} else if T::WOWPPC {
					self.emit_carry_stub_call();
				} else {
					self.materialize_flags_if_needed();
				}
			}
		}
	}
}
