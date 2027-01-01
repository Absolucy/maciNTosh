// SPDX-License-Identifier: GPL-2.0-only

use super::{
	super::DecodedStep, BlockCompiler, BlockTarget, BranchFixup, CW, R_CPU, R_S1, R_S2, R_S3, R_S4,
	R_S5, R_S6, R_S7, R_S8, R_S9, SW, SW_C1, SW_PE, Width, X87Slow, X87SlowKind, alloc,
};
use crate::{cpu::REG_ESP, jit::ppc::R_ESP};
use iced_x86::{Code, Instruction};

impl<T: BlockTarget> BlockCompiler<'_, T> {
	/// FLD/FILD m32, optional PUSH r32, FSTP m32. Keep the input in r5/r6
	/// through both possible faults, including when the push overwrites it.
	pub(in crate::jit::compile) fn try_x87_store_pair(
		&mut self,
		load: &Instruction,
		rest: &[DecodedStep],
	) -> Option<usize> {
		if !matches!(load.code(), Code::Fild_m32int | Code::Fld_m32fp) {
			return None;
		}
		let (push, store) = match rest {
			[DecodedStep::Insn(push), DecodedStep::Insn(store), ..]
				if push.code() == Code::Push_r32 =>
			{
				(Some(push), store)
			}
			[DecodedStep::Insn(store), ..] => (None, store),
			_ => return None,
		};
		if store.code() != Code::Fstp_m32fp {
			return None;
		}

		// Hoist the normal PUSH guard so a misaligned stack restarts at
		// the load, before we have a pending x87 operation.
		if push.is_some() && !self.is_gpr_aligned(REG_ESP) {
			self.guard_stack_alignment(load.ip32(), R_ESP);
			self.set_gpr_aligned(REG_ESP, true);
		}
		let aligned = self.is_linear_addr_aligned(load, Width::B32);
		self.emit_linear_addr(load, R_S2, R_S7);
		self.emit_load_mem(load.ip32(), R_S2, Width::B32, R_S3, aligned);
		if let Some(push) = push {
			self.defer_x87_load(load, push);
			self.emit_insn(push, 0);
			self.clear_x87_load();
		}

		let full = self.x87_push_slot();
		self.em.lhz(R_S6, R_CPU, SW);
		self.em.andi_dot(R_S6, R_S6, !SW_C1);
		let slow = if load.code() == Code::Fild_m32int {
			self.integer_to_single()
		} else {
			// Normal binary32 and signed zeros round-trip unchanged.
			let special = self.expand_f32(false);
			self.em.mr(R_S4, R_S3);
			special
		};

		let aligned = self.is_linear_addr_aligned(store, Width::B32);
		self.emit_linear_addr(store, R_S5, R_S8);
		self.defer_x87_load(load, store);
		self.emit_store_mem(store.ip32(), R_S5, Width::B32, R_S4, aligned);
		self.clear_x87_load();
		self.save_f32_slot();
		self.em.sth(R_S6, R_CPU, SW);
		self.emit_guest_address(R_S4, store.ip32());
		self.em.mr(R_S2, R_S5);
		self.x87_pointers();
		self.x87_ticks(2);
		self.live_cr = 0;
		self.x87_slow.push(X87Slow {
			branches: alloc::vec![full, slow],
			resume: self.em.len(),
			kind: X87SlowKind::Store {
				load: Some(*load),
				store: *store,
				aligned_gprs: self.aligned_gprs,
			},
		});
		Some(2 + usize::from(push.is_some()))
	}

	// R_S1/R_S7 carry the exact extended slot, R_S4 the rounded
	// binary32 result, and R_S6 the status to commit after the store.
	fn integer_to_single(&mut self) -> BranchFixup {
		self.em.mr(R_S4, R_S3);
		self.em.li(R_S1, 0);
		self.em.li(R_S7, 0);
		self.em.cmpwi(R_S3, 0);
		let zero = self.em.beq_placeholder();
		self.normalize_i32(R_S1, R_S7, R_S8);

		// The normalized significand's low byte is the entire remainder.
		// Every nonzero i32 maps to a normal float in all rounding modes.
		self.em.addi(R_S8, R_S7, -(16383 - 127));
		self.em.rlwimi(R_S4, R_S8, 23, 1, 8);
		self.em.rlwimi(R_S4, R_S1, 24, 9, 31);
		self.em.andi_dot(R_S8, R_S1, 0xff);
		let exact = self.em.beq_placeholder();

		self.em.lhz(R_S9, R_CPU, CW);
		self.em.andi_dot(R_S9, R_S9, 0x0c00);
		let directed = self.em.bne_placeholder();
		self.em.ori(R_S6, R_S6, SW_PE);
		// Nearest-even increments at a tie only if the retained bit
		// is odd. Carry into the exponent is intentional.
		self.em.andi_dot(R_S9, R_S4, 1);
		self.em.add(R_S8, R_S8, R_S9);
		self.em.cmpwi(R_S8, 128);
		let down = self.em.ble_placeholder();
		self.em.addi(R_S4, R_S4, 1);
		self.em.ori(R_S6, R_S6, SW_C1);
		self.em.patch_here(down);
		self.em.patch_here(exact);
		self.em.patch_here(zero);
		directed
	}
}
