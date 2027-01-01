// SPDX-License-Identifier: GPL-2.0-only

use super::{BlockCompiler, BlockTarget, DecodedStep, is_high_byte, reg_base_idx, reg_width};
use crate::{
	cpu::alu::Width,
	jit::{
		LAZY_ADD32, LAZY_DEC32, LAZY_INC32, LAZY_LOGIC8, LAZY_LOGIC32, LAZY_SUB32,
		ppc::{R_EAX, R_LAZY_LHS, R_LAZY_RES, R_LAZY_RHS, R_S0, R_S4, x86_gpr},
	},
};
use iced_x86::{Instruction, Mnemonic, OpKind, Register};

fn gpr(reg: Register) -> Option<u8> {
	reg_base_idx(reg)
		.filter(|_| reg_width(reg) == Width::B32)
		.map(x86_gpr)
}

impl<T: BlockTarget> BlockCompiler<'_, T> {
	/// Fuse TEST r8, imm8 with a terminal JE/JNE. CR0.EQ comes directly
	/// from the mask. Preserve the byte result for flags at either exit.
	pub(super) fn try_byte_test_branch(
		&mut self,
		test: &Instruction,
		branch: &Instruction,
	) -> bool {
		let reg = test.op0_register();
		if test.op1_kind() != OpKind::Immediate8
			|| test.op0_kind() != OpKind::Register
			|| reg_width(reg) != Width::B8
			|| !matches!(branch.mnemonic(), Mnemonic::Je | Mnemonic::Jne)
		{
			return false;
		}
		let Some(idx) = reg_base_idx(reg) else {
			return false;
		};
		let mask = test.immediate8();
		let shift = if is_high_byte(reg) { 8 } else { 0 };
		if mask != 0 && mask.leading_zeros() + mask.trailing_zeros() == mask.count_zeros() {
			self.em.rlwinm_dot(
				R_LAZY_RES,
				x86_gpr(idx),
				(32 - shift) & 31,
				24 + mask.leading_zeros() as u8,
				31 - mask.trailing_zeros() as u8,
			);
		} else {
			self.em
				.andi_dot(R_LAZY_RES, x86_gpr(idx), u16::from(mask) << shift);
			if shift != 0 {
				self.em.srwi(R_LAZY_RES, R_LAZY_RES, shift);
			}
		}
		self.set_lazy_op(LAZY_LOGIC8);
		let taken = if branch.mnemonic() == Mnemonic::Je {
			self.em.beq_placeholder()
		} else {
			self.em.bne_placeholder()
		};
		self.emit_chain_exit(branch.next_ip32());
		self.em.patch_here(taken);
		self.emit_chain_exit(branch.near_branch32());
		true
	}

	// A HIGHLOW operand might happen to be a mask at the preferred base.
	// Leave it on the relocation-aware path.
	fn literal(&self, instr: &Instruction) -> Option<u32> {
		match instr.op1_kind() {
			OpKind::Immediate8to32 => Some(instr.immediate8to32() as u32),
			OpKind::Immediate32 if !self.target.relocated(instr.ip32(), OpKind::Immediate32) => {
				Some(instr.immediate32())
			}
			_ => None,
		}
	}

	/// Combine a register copy and a mask, optionally separated by a
	/// zero idiom. Neither instruction can fault. Reading the source before
	/// zeroing it matters for MOV EDX,ESI / XOR ESI,ESI / AND EDX,0xffff.
	pub(super) fn try_copy_mask(
		&mut self,
		mov: &Instruction,
		tail: &[DecodedStep],
		flags: &[u32],
	) -> Option<usize> {
		let dst = gpr(mov.op0_register())?;
		let src = gpr(mov.op1_register())?;
		let DecodedStep::Insn(next) = tail.first()? else {
			return None;
		};
		let (mask, zero, n) =
			if next.mnemonic() == Mnemonic::Xor && next.op0_register() == next.op1_register() {
				let zero = gpr(next.op0_register())?;
				if zero == dst || flags[0] != 0 {
					return None;
				}
				let DecodedStep::Insn(mask) = tail.get(1)? else {
					return None;
				};
				(mask, Some(zero), 2)
			} else {
				(next, None, 1)
			};
		if mask.mnemonic() != Mnemonic::And || mask.op0_register() != mov.op0_register() {
			return None;
		}
		let mask_val = self.literal(mask)?;
		self.mask_word(dst, src, mask_val);
		if let Some(reg) = zero {
			self.em.li(reg, 0);
		}
		if flags[n - 1] != 0 {
			self.set_lazy_logic(LAZY_LOGIC32, dst);
		}
		let dst_aligned = (mask_val & 3) == 0 || self.is_gpr_aligned((src - R_EAX) as usize);
		self.set_gpr_aligned((dst - R_EAX) as usize, dst_aligned);
		if let Some(reg) = zero {
			self.set_gpr_aligned((reg - R_EAX) as usize, true);
		}
		Some(n)
	}

	fn mask_word(&mut self, dst: u8, src: u8, mask: u32) {
		// rlwinm accepts contiguous masks, including ones wrapping from
		// the low end to the high end. PPC numbers the MSB as bit zero.
		if mask == 0 {
			self.em.li(dst, 0);
		} else if mask == u32::MAX {
			self.em.mr(dst, src);
		} else if mask.leading_zeros() + mask.trailing_zeros() == mask.count_zeros() {
			self.em.rlwinm(
				dst,
				src,
				0,
				mask.leading_zeros() as u8,
				31 - mask.trailing_zeros() as u8,
			);
		} else if mask.leading_ones() + mask.trailing_ones() == mask.count_ones() {
			self.em.rlwinm(
				dst,
				src,
				0,
				32 - mask.trailing_ones() as u8,
				mask.leading_ones() as u8 - 1,
			);
		} else if mask <= 0xffff {
			self.em.andi_dot(dst, src, mask as u16);
		} else if mask as u16 == 0 {
			self.em.andis_dot(dst, src, (mask >> 16) as u16);
		} else {
			self.em.li32(R_S0, mask);
			self.em.and(dst, src, R_S0);
		}
	}

	/// A full-width register result can be written directly, with a copy
	/// in r28 only if the flags are live. TEST never writes its input.
	pub(super) fn try_word_logic(&mut self, instr: &Instruction, flags: u32) -> bool {
		let Some(lhs) = gpr(instr.op0_register()) else {
			return false;
		};
		let m = instr.mnemonic();
		if m == Mnemonic::Test && flags == 0 && instr.op1_kind() != OpKind::Memory {
			return true;
		}
		let dst = if m == Mnemonic::Test { R_LAZY_RES } else { lhs };
		if let Some(rhs) = gpr(instr.op1_register()) {
			match m {
				Mnemonic::Xor if lhs == rhs => self.em.li(dst, 0),
				Mnemonic::Xor => self.em.xor(dst, lhs, rhs),
				Mnemonic::Or if lhs != rhs => self.em.or(dst, lhs, rhs),
				_ if lhs == rhs => self.em.mr(dst, lhs),
				_ => self.em.and(dst, lhs, rhs),
			}
		} else if let Some(imm) = self.literal(instr) {
			match m {
				Mnemonic::And | Mnemonic::Test => self.mask_word(dst, lhs, imm),
				Mnemonic::Xor | Mnemonic::Or => {
					let xor = m == Mnemonic::Xor;
					if imm as u16 != 0 {
						if xor {
							self.em.xori(dst, dst, imm as u16);
						} else {
							self.em.ori(dst, dst, imm as u16);
						}
					}
					if imm >> 16 != 0 {
						if xor {
							self.em.xoris(dst, dst, (imm >> 16) as u16);
						} else {
							self.em.oris(dst, dst, (imm >> 16) as u16);
						}
					}
				}
				_ => unreachable!(),
			}
		} else {
			return false;
		}
		if flags != 0 {
			self.set_lazy_logic(LAZY_LOGIC32, dst);
		}
		true
	}

	pub(super) fn try_word_arithmetic(&mut self, instr: &Instruction, flags: u32) -> bool {
		let Some(dst) = gpr(instr.op0_register()) else {
			return false;
		};
		let sub = instr.mnemonic() == Mnemonic::Sub;
		if instr.op1_kind() == OpKind::Memory {
			return false;
		}
		if sub && instr.op0_register() == instr.op1_register() {
			self.em.li(dst, 0);
			if flags != 0 {
				self.set_lazy_logic(LAZY_LOGIC32, dst);
			}
			return true;
		}
		if flags != 0 {
			self.em.mr(R_LAZY_LHS, dst);
			self.emit_read_op(instr, 1, R_LAZY_RHS, R_S4);
			if sub {
				self.em.sub(dst, dst, R_LAZY_RHS);
			} else {
				self.em.add(dst, dst, R_LAZY_RHS);
			}
			self.em.mr(R_LAZY_RES, dst);
			self.set_lazy_op(if sub { LAZY_SUB32 } else { LAZY_ADD32 });
		} else if let Some(rhs) = gpr(instr.op1_register()) {
			if sub {
				self.em.sub(dst, dst, rhs);
			} else {
				self.em.add(dst, dst, rhs);
			}
		} else if let Some(imm) = self.literal(instr) {
			self.em
				.add_imm32(dst, dst, if sub { imm.wrapping_neg() } else { imm });
		} else {
			return false;
		}
		true
	}

	pub(super) fn try_word_inc_dec(&mut self, instr: &Instruction, flags: u32) -> bool {
		let Some(dst) = gpr(instr.op0_register()) else {
			return false;
		};
		let dec = instr.mnemonic() == Mnemonic::Dec;
		if flags != 0 {
			self.ensure_carry();
			self.em.mr(R_LAZY_LHS, dst);
		}
		self.em.addi(dst, dst, if dec { -1 } else { 1 });
		if flags != 0 {
			// materialize_flags supplies the implicit RHS of one.
			self.em.mr(R_LAZY_RES, dst);
			self.set_lazy_op(if dec { LAZY_DEC32 } else { LAZY_INC32 });
		}
		true
	}

	/// PPC CA is carry on addition, but no-borrow on subtraction.
	/// Only fuse adjacent dword register operations. Neither instruction
	/// can fault and the only intervening instructions are moves or loads
	/// of constants, so CA never spans a helper, guard or block boundary.
	pub(super) fn try_carry_pair(
		&mut self,
		low: &Instruction,
		high: &Instruction,
		flags: u32,
	) -> bool {
		let sub = high.mnemonic() == Mnemonic::Sbb;
		match low.mnemonic() {
			Mnemonic::Add if !sub => {}
			Mnemonic::Sub | Mnemonic::Cmp | Mnemonic::Neg if sub => {}
			_ => return false,
		}
		let (Some(a), Some(b)) = (gpr(low.op0_register()), gpr(high.op0_register())) else {
			return false;
		};
		if high.op1_kind() == OpKind::Memory || low.op1_kind() == OpKind::Memory {
			return false;
		}
		if low.mnemonic() == Mnemonic::Neg {
			self.em.subfic(a, a, 0);
		} else {
			let rhs = gpr(low.op1_register()).unwrap_or_else(|| {
				self.emit_read_op(low, 1, R_S0, R_S4);
				R_S0
			});
			match low.mnemonic() {
				Mnemonic::Add => self.em.addc(a, a, rhs),
				Mnemonic::Sub => self.em.subfc(a, rhs, a),
				Mnemonic::Cmp => self.em.subfc(R_S0, rhs, a),
				_ => unreachable!(),
			}
		}
		// Save the high operands after the low write: registers may alias.
		let rhs = if flags != 0 {
			self.em.mr(R_LAZY_LHS, b);
			self.emit_read_op(high, 1, R_LAZY_RHS, R_S4);
			R_LAZY_RHS
		} else {
			gpr(high.op1_register()).unwrap_or_else(|| {
				self.emit_read_op(high, 1, R_S0, R_S4);
				R_S0
			})
		};
		if sub {
			self.em.subfe(b, rhs, b);
		} else {
			self.em.adde(b, b, rhs);
		}
		if flags != 0 {
			self.em.mr(R_LAZY_RES, b);
			let op = if sub { LAZY_SUB32 } else { LAZY_ADD32 };
			self.set_lazy_op(op);
			self.lazy = super::LazyState::Dirty { op, carry_in: true };
		}
		if low.mnemonic() != Mnemonic::Cmp {
			self.set_gpr_aligned((a - R_EAX) as usize, false);
		}
		self.set_gpr_aligned((b - R_EAX) as usize, false);
		true
	}
}
