// SPDX-License-Identifier: GPL-2.0-only

//! Shared indirect transfer paths. r3 contains the actual guest target.
//! All guest accesses, including the RET pop, have already succeeded.

use super::{
	EXIT_BUDGET, EXIT_DISPATCH, INDIRECT_SLOTS, OFF_INDIRECTS, OFF_RETURNS, RETURN_SLOTS,
	ppc::{PpcEmitter, R_BUDGET, R_CPU, R_DISPATCH, R_S0, R_S1, R_S2, R_S3, R_S4, R_S5},
};

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum ProbeMode {
	GlobalOnly,
	Return,
	Indirect,
}

pub(super) fn emit_probe(em: &mut PpcEmitter, bits: u32, mode: ProbeMode) {
	let l1 = match mode {
		ProbeMode::GlobalOnly => None,
		ProbeMode::Return => (RETURN_SLOTS != 0).then_some((OFF_RETURNS, RETURN_SLOTS)),
		ProbeMode::Indirect => (INDIRECT_SLOTS != 0).then_some((OFF_INDIRECTS, INDIRECT_SLOTS)),
	};
	// Guest targets are byte addresses. Form the scaled index alongside the
	// budget check. The non-recording add leaves CR0 intact for ble.
	if let Some((_, slots)) = l1 {
		em.rlwinm(R_S5, R_S0, 3, 29 - slots.ilog2() as u8, 28);
	}
	em.addic_dot(R_BUDGET, R_BUDGET, -1);
	if l1.is_some() {
		em.add(R_S5, R_CPU, R_S5);
	}
	let miss_budget = em.ble_placeholder();
	if let Some((table_off, _)) = l1 {
		// Load the target and move it to CTR before the tag compare to hide
		// CTR latency on MPC7400.
		em.lwz(R_S3, R_S5, table_off + 4);
		em.lwz(R_S4, R_S5, table_off);
		em.mtctr(R_S3);
		em.cmpw(R_S4, R_S0);
		em.beqctr_taken();
	}

	// dispatch_index(eip) * size_of::<DispatchEntry>()
	let mb = 32 - bits as u8 - 3;
	em.srwi(R_S1, R_S0, 12);
	em.xor(R_S1, R_S0, R_S1);
	em.rlwinm(R_S1, R_S1, 3, mb, 28);
	let probe = em.len();
	em.add(R_S2, R_DISPATCH, R_S1);
	em.lwz(R_S3, R_S2, 4);
	em.lwz(R_S4, R_S2, 0);
	em.mtctr(R_S3);
	em.cmpwi(R_S3, 0);
	let miss_empty = em.beq_placeholder();
	em.cmpw(R_S4, R_S0);
	if let Some((table_off, _)) = l1 {
		let collision = em.bne_placeholder();
		em.stw(R_S0, R_S5, table_off);
		em.stw(R_S3, R_S5, table_off + 4);
		em.bctr();
		em.patch_here(collision);
	} else {
		em.beqctr_taken();
	}

	if cfg!(feature = "wowppc") {
		// Byte offset for find_slot's odd stride. The offset is aligned, so
		// the low three EIP bits cannot carry and are masked off below.
		em.ori(R_S2, R_S0, 8);
		em.add(R_S1, R_S1, R_S2);
	} else {
		em.addi(R_S1, R_S1, 8);
	}
	em.rlwinm(R_S1, R_S1, 0, mb, 28);
	em.b_to(probe);

	em.patch_here(miss_budget);
	em.li(R_S1, EXIT_BUDGET as i16);
	em.li(R_S2, 0);
	em.blr();
	em.patch_here(miss_empty);
	em.li(R_S1, EXIT_DISPATCH as i16);
	em.li(R_S2, 0);
	em.blr();
}
