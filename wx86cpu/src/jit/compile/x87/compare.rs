// SPDX-License-Identifier: GPL-2.0-only

//! Compare two binary32 operands in integer registers. A successful
//! FLD / FCOMP leaves TOP and the tags unchanged if the push slot was
//! empty. Its physical contents remain visible to MMX and context saves.

use super::{
	super::DecodedStep, BlockCompiler, BlockTarget, OFF_SCRATCH_F64, R_CPU, R_S0, R_S1, R_S2, R_S3,
	R_S4, R_S5, R_S6, R_S7, R_S8, R_S9, SW, SW_C0, SW_C1, SW_C2, SW_C3, TAGS, TOP, Width, X87Slow,
	X87SlowKind, alloc,
};
use iced_x86::{Code, Instruction, Mnemonic, OpKind, Register};

impl<T: BlockTarget> BlockCompiler<'_, T> {
	pub(in crate::jit::compile) fn try_fld_compare(
		&mut self,
		load: &Instruction,
		rest: &[DecodedStep],
	) -> Option<usize> {
		if load.code() != Code::Fld_m32fp {
			return None;
		}
		let [DecodedStep::Insn(next), ..] = rest else {
			return None;
		};
		// A register move or LEA can compute the address of the second
		// operand. Execute it in order and retain its result on faults.
		let gap = next.code() == Code::Lea_r32_m
			|| (next.mnemonic() == Mnemonic::Mov
				&& next.op0_kind() == OpKind::Register
				&& next.op1_kind() == OpKind::Register
				&& matches!(next.code(), Code::Mov_r32_rm32 | Code::Mov_rm32_r32));
		let [DecodedStep::Insn(compare), tail @ ..] = &rest[usize::from(gap)..] else {
			return None;
		};
		if !matches!(compare.code(), Code::Fcomp_m32fp | Code::Fcom_m32fp) {
			return None;
		}
		let status =
			matches!(tail.first(), Some(DecodedStep::Insn(i)) if i.code() == Code::Fnstsw_AX);

		let aligned = self.is_linear_addr_aligned(load, Width::B32);
		self.emit_linear_addr(load, R_S2, R_S7);
		self.emit_load_mem(load.ip32(), R_S2, Width::B32, R_S3, aligned);
		if gap {
			self.emit_insn(next, 0);
		}
		let aligned = self.is_linear_addr_aligned(compare, Width::B32);
		self.emit_linear_addr(compare, R_S5, R_S7);

		self.defer_x87_load(load, compare);
		self.emit_load_mem(compare.ip32(), R_S5, Width::B32, R_S6, aligned);
		self.clear_x87_load();
		self.emit_fcom_bits(load, compare, status);
		if let [DecodedStep::Insn(i), ..] = tail
			&& status
		{
			self.update_aligned_gprs(i);
		}
		Some(2 + usize::from(gap) + usize::from(status))
	}

	fn emit_fcom_bits(&mut self, load: &Instruction, compare: &Instruction, status: bool) {
		// Keep both original addresses and bit patterns intact until the
		// last guard. None of the slow paths repeat a guest load.
		let full = self.x87_push_slot();
		let special_lhs = self.expand_f32(true);
		// Use the same signed key for the RHS. Comparing against either
		// zero bypasses all the exponent and sign handling.
		self.em.rlwinm_dot(R_S8, R_S6, 0, 1, 31);
		let zero_rhs = self.em.beq_placeholder();
		self.em.srwi(R_S9, R_S8, 23);
		self.em.addi(R_S9, R_S9, -1);
		self.em.cmplwi(R_S9, 253);
		let special_rhs = self.em.bgt_placeholder();
		self.em.srawi(R_S9, R_S6, 31);
		self.em.xor(R_S8, R_S8, R_S9);
		self.em.sub(R_S8, R_S8, R_S9);
		self.em.patch_here(zero_rhs);
		self.em.cmpw(R_S4, R_S8);

		self.em.lhz(R_S2, R_CPU, SW);
		self.save_f32_slot();
		if compare.mnemonic() == Mnemonic::Fcom {
			// FCOM keeps the push. The high significand bit is set for
			// normals (tag 0) and clear for both signed zeros (tag 1).
			self.em.sub(R_S4, R_S0, R_CPU);
			self.em.srwi(R_S4, R_S4, 4);
			self.em.stb(R_S4, R_CPU, TOP);
			self.em.add(R_S4, R_CPU, R_S4);
			self.em.srwi(R_S1, R_S1, 31);
			self.em.xori(R_S1, R_S1, 1);
			self.em.stb(R_S1, R_S4, TAGS);
		}
		self.em.mfcr(R_S3);
		self.em
			.andi_dot(R_S0, R_S2, !(SW_C0 | SW_C1 | SW_C2 | SW_C3));
		self.em.rlwimi(R_S0, R_S3, 9, 23, 23); // LT -> C0
		self.em.rlwimi(R_S0, R_S3, 17, 17, 17); // EQ -> C3
		self.em.sth(R_S0, R_CPU, SW);
		if status {
			self.x87_status_from_sw();
			self.emit_write_reg(Register::AX, R_S0);
		}
		self.emit_guest_address(R_S4, compare.ip32());
		self.em.mr(R_S2, R_S5);
		self.x87_pointers();
		self.x87_ticks(if status { 3 } else { 2 });
		self.live_cr = 0;
		self.x87_slow.push(X87Slow {
			branches: alloc::vec![full, special_lhs, special_rhs],
			resume: self.em.len(),
			kind: X87SlowKind::Compare {
				load: *load,
				compare: *compare,
				status,
			},
		});
	}

	pub(super) fn slow_fcom(&mut self, load: &Instruction, compare: &Instruction, status: bool) {
		// The first helper can destroy every volatile register. Save the
		// second operand in private scratch across the call.
		self.em.stw(R_S5, R_CPU, OFF_SCRATCH_F64);
		self.em.stw(R_S6, R_CPU, OFF_SCRATCH_F64 + 4);
		self.emit_guest_address(R_S4, load.ip32());
		self.x87_call(load);
		self.em.lwz(R_S2, R_CPU, OFF_SCRATCH_F64);
		self.em.lwz(R_S3, R_CPU, OFF_SCRATCH_F64 + 4);
		self.emit_guest_address(R_S4, compare.ip32());
		self.x87_call(compare);
		if status {
			self.x87_status();
			self.emit_write_reg(Register::AX, R_S0);
			self.x87_tick();
		}
	}
}
