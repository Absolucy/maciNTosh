// SPDX-License-Identifier: GPL-2.0-only

//! Shared indirect transfer paths. r3 contains the actual guest target.
//! All guest accesses, including the RET pop, have already succeeded.

extern crate alloc;

#[cfg(feature = "hw-profile")]
use super::{
	EDGE_INDR_GLOBAL, EDGE_INDR_L1, EDGE_RETN_GLOBAL, EDGE_RETN_WAY0, EDGE_RETN_WAY1,
	EDGE_SAMPLE_PERIOD, OFF_EDGE_CTR,
	ppc::{BO_FALSE, BranchFixup, R_EXIT, R_S6, R_S7, R_S8},
};
use super::{
	EXIT_BUDGET, EXIT_DISPATCH, INDIRECT_SLOTS, OFF_INDIRECTS, OFF_RETURNS, RETURN_SETS,
	ppc::{PpcEmitter, R_BUDGET, R_CPU, R_DISPATCH, R_S0, R_S1, R_S2, R_S3, R_S4, R_S5},
};
#[cfg(feature = "hw-profile")]
use alloc::vec::Vec;

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum ProbeMode {
	GlobalOnly,
	Return,
	Indirect,
}

pub(super) fn emit_probe(em: &mut PpcEmitter, bits: u32, mode: ProbeMode, _edge_helper: u32) {
	#[cfg(feature = "hw-profile")]
	let sample = _edge_helper != 0 && mode != ProbeMode::GlobalOnly;
	#[cfg(feature = "hw-profile")]
	let mut sample_sites: Vec<(BranchFixup, u8, u32)> = Vec::new();
	#[cfg(feature = "hw-profile")]
	if sample {
		// Blocks enter via `bl RETN`/`bl INDR` when edge sampling is active.
		// Capture bl_pc + 4 into r9 and restore LR = R_EXIT immediately so any
		// later exit or unwind sees the trampoline return address.
		em.mflr(R_S6);
		em.mtlr(R_EXIT);
		em.lwz(R_S7, R_CPU, OFF_EDGE_CTR);
		em.addi(R_S7, R_S7, -1);
		em.compare_zero(1, R_S7);
		em.stw(R_S7, R_CPU, OFF_EDGE_CTR);
	}

	let two_way_return = mode == ProbeMode::Return && RETURN_SETS != 0;
	let indirect_l1 = mode == ProbeMode::Indirect && INDIRECT_SLOTS != 0;

	// Guest targets are byte addresses. Form the scaled index alongside the
	// budget check. The non-recording add leaves CR0 intact for ble.
	if two_way_return {
		// ReturnSet is 16 bytes (2 ways of 8 bytes): (eip & (RETURN_SETS - 1)) << 4.
		em.rlwinm(R_S5, R_S0, 4, 28 - RETURN_SETS.max(1).ilog2() as u8, 27);
	} else if indirect_l1 {
		em.rlwinm(R_S5, R_S0, 3, 29 - INDIRECT_SLOTS.max(1).ilog2() as u8, 28);
	}
	em.addic_dot(R_BUDGET, R_BUDGET, -1);
	if two_way_return || indirect_l1 {
		em.add(R_S5, R_CPU, R_S5);
	}
	let miss_budget = em.ble_placeholder();

	if two_way_return {
		// Way 0 (same 5-insn hit path as direct-mapped).
		em.lwz(R_S3, R_S5, OFF_RETURNS + 4);
		em.lwz(R_S4, R_S5, OFF_RETURNS);
		em.mtctr(R_S3);
		em.cmpw(R_S4, R_S0);
		#[cfg(feature = "hw-profile")]
		if sample {
			let miss0 = em.bne_placeholder();
			sample_sites.push((em.bc_placeholder(BO_FALSE, 5), R_S3, EDGE_RETN_WAY0));
			em.bctr();
			em.patch_here(miss0);
		} else {
			em.beqctr_taken();
		}
		#[cfg(not(feature = "hw-profile"))]
		em.beqctr_taken();

		// Way 1 sits in the same 32-byte L1D cache line (0 extra cache misses).
		em.lwz(R_S1, R_S5, OFF_RETURNS + 12);
		em.lwz(R_S2, R_S5, OFF_RETURNS + 8);
		em.mtctr(R_S1);
		em.cmpw(R_S2, R_S0);
		#[cfg(feature = "hw-profile")]
		if sample {
			let miss1 = em.bne_placeholder();
			sample_sites.push((em.bc_placeholder(BO_FALSE, 5), R_S1, EDGE_RETN_WAY1));
			em.bctr();
			em.patch_here(miss1);
		} else {
			em.beqctr_taken();
		}
		#[cfg(not(feature = "hw-profile"))]
		em.beqctr_taken();
	} else if indirect_l1 {
		// Load the target and move it to CTR before the tag compare to hide
		// CTR latency on MPC7400.
		em.lwz(R_S3, R_S5, OFF_INDIRECTS + 4);
		em.lwz(R_S4, R_S5, OFF_INDIRECTS);
		em.mtctr(R_S3);
		em.cmpw(R_S4, R_S0);
		#[cfg(feature = "hw-profile")]
		if sample {
			let miss_l1 = em.bne_placeholder();
			sample_sites.push((em.bc_placeholder(BO_FALSE, 5), R_S3, EDGE_INDR_L1));
			em.bctr();
			em.patch_here(miss_l1);
		} else {
			em.beqctr_taken();
		}
		#[cfg(not(feature = "hw-profile"))]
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
	if two_way_return {
		let collision = em.bne_placeholder();
		// Demote old way 0 into way 1 (still hot in L1D) and install new MRU
		// entry into way 0.
		em.lwz(R_S1, R_S5, OFF_RETURNS);
		em.lwz(R_S2, R_S5, OFF_RETURNS + 4);
		em.stw(R_S1, R_S5, OFF_RETURNS + 8);
		em.stw(R_S2, R_S5, OFF_RETURNS + 12);
		em.stw(R_S0, R_S5, OFF_RETURNS);
		em.stw(R_S3, R_S5, OFF_RETURNS + 4);
		#[cfg(feature = "hw-profile")]
		if sample {
			sample_sites.push((em.bc_placeholder(BO_FALSE, 5), R_S3, EDGE_RETN_GLOBAL));
		}
		em.bctr();
		em.patch_here(collision);
	} else if indirect_l1 {
		let collision = em.bne_placeholder();
		em.stw(R_S0, R_S5, OFF_INDIRECTS);
		em.stw(R_S3, R_S5, OFF_INDIRECTS + 4);
		#[cfg(feature = "hw-profile")]
		if sample {
			sample_sites.push((em.bc_placeholder(BO_FALSE, 5), R_S3, EDGE_INDR_GLOBAL));
		}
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

	#[cfg(feature = "hw-profile")]
	if !sample_sites.is_empty() {
		let last = sample_sites.len() - 1;
		let mut to_call = Vec::with_capacity(last);
		for (i, (br, ppc_reg, kind)) in sample_sites.into_iter().enumerate() {
			em.patch_here(br);
			em.mr(R_S3, ppc_reg);
			em.li(R_S2, kind as i16);
			if i != last {
				to_call.push(em.b_placeholder());
			}
		}
		for br in to_call {
			em.patch_here(br);
		}
		em.li(R_S7, EDGE_SAMPLE_PERIOD);
		em.stw(R_S7, R_CPU, OFF_EDGE_CTR);
		em.mr(R_S1, R_S0);
		em.mr(R_S0, R_S6);
		em.li32(R_S8, _edge_helper);
		em.mtctr(R_S8);
		em.bctrl();
		em.mtlr(R_EXIT);
		em.mtctr(R_S0);
		em.bctr();
	}
}
