// SPDX-License-Identifier: GPL-2.0-only

//! Fuse a list search when the compare and link-following blocks form a
//! closed loop. A separate entry into the second block still compiles normally.

use super::{BlockCompiler, BlockTarget, jcc_code, reg_base_idx, reg_width};
use crate::{
	cpu::{Memory, alu::Width},
	jit::{
		EXIT_BUDGET, LAZY_LOGIC32, LAZY_SUB32,
		ppc::{
			CR0_EQ, R_BUDGET, R_LAZY_LHS, R_LAZY_OP, R_LAZY_RES, R_LAZY_RHS, R_S4, R_S7, x86_gpr,
		},
	},
};
use iced_x86::{Code, Decoder, DecoderOptions, Instruction, Mnemonic, OpKind, Register};

fn plain(i: &Instruction) -> bool {
	!i.has_lock_prefix()
		&& !i.has_rep_prefix()
		&& !i.has_repne_prefix()
		&& i.segment_prefix() == Register::None
}

fn decode_tail(
	mem: &impl Memory,
	start: u32,
	body: u32,
	base: Register,
	needle: Register,
) -> Option<(Option<u8>, Instruction, u32)> {
	// A taken branch must never fault fetching the untaken body. Only
	// inspect the current page, including when EIP wraps at 4 GiB.

	if (start ^ body) >> 12 != 0 {
		return None;
	}
	// Without prefixes, the longest tail is two seven-byte memory
	// instructions, a two-byte TEST and a six-byte near JNE.
	if !matches!(mem.read_u8(body), 0x8b | 0x8d) {
		return None;
	}
	let mut bytes = [0; 22];
	let len = bytes.len().min(4096 - (body as usize & 4095));
	mem.read_bytes(body, &mut bytes[..len]);
	let mut decoder = Decoder::with_ip(32, &bytes[..len], u64::from(body), DecoderOptions::NONE);
	let first = decoder.decode();
	let (prev, link) = if first.code() == Code::Lea_r32_m {
		let dst = first.op0_register();
		let link = decoder.decode();
		if !plain(&first)
			|| dst == base
			|| dst == needle
			|| first.memory_base() != base
			|| first.memory_index() != Register::None
			|| first.memory_displacement32() != link.memory_displacement32()
		{
			return None;
		}
		(Some(x86_gpr(reg_base_idx(dst)?)), link)
	} else {
		(None, first)
	};
	if link.code() != Code::Mov_r32_rm32
		|| link.op1_kind() != OpKind::Memory
		|| link.op0_register() != base
		|| link.memory_base() != base
		|| link.memory_index() != Register::None
		|| !plain(&link)
	{
		return None;
	}
	let test = decoder.decode();
	let back = decoder.decode();
	if test.code() != Code::Test_rm32_r32
		|| test.op0_kind() != OpKind::Register
		|| test.op0_register() != base
		|| test.op1_register() != base
		|| back.mnemonic() != Mnemonic::Jne
		|| back.op0_kind() != OpKind::NearBranch32
		|| back.near_branch32() != start
		|| !plain(&test)
		|| !plain(&back)
	{
		return None;
	}

	Some((prev, link, back.next_ip32()))
}

impl<T: BlockTarget> BlockCompiler<'_, T> {
	// cmp [node+key],needle / jcc done / [lea prev,[node+link]] /
	// mov node,[node+link] / test node,node / jnz cmp
	pub(super) fn try_list_walk(
		&mut self,
		mem: &impl Memory,
		cmp: &Instruction,
		branch: &Instruction,
	) -> Option<u32> {
		let (needle, field, other) = match cmp.code() {
			Code::Cmp_rm32_r32 if cmp.op0_kind() == OpKind::Memory => {
				(cmp.op1_register(), R_LAZY_LHS, R_LAZY_RHS)
			}
			Code::Cmp_r32_rm32 if cmp.op1_kind() == OpKind::Memory => {
				(cmp.op0_register(), R_LAZY_RHS, R_LAZY_LHS)
			}
			_ => return None,
		};
		let cc = jcc_code(branch.mnemonic())?;
		let base = cmp.memory_base();
		let node = x86_gpr(reg_base_idx(base)?);
		if !matches!(cc, 2..=7 | 12..=15)
			|| branch.op0_kind() != OpKind::NearBranch32
			|| reg_width(base) != Width::B32
			|| base == needle
			|| cmp.memory_index() != Register::None
			|| !plain(cmp)
			|| !plain(branch)
			|| self.target.relocated(cmp.ip32(), OpKind::Memory)
		{
			return None;
		}

		let start = cmp.ip32();
		let (prev, link, end) = decode_tail(mem, start, branch.next_ip32(), base, needle)?;
		// Tail displacements must be constants. Leave them out of decoded()
		// so compile_one rejects any HIGHLOW overlapping the fused tail.
		let needle = x86_gpr(reg_base_idx(needle)?);
		self.em.mtctr(R_BUDGET);
		let top = self.em.len();
		// A faulting load leaves its destination intact, even on the byte
		// path. Keep incoming flags until CMP succeeds, then preserve the
		// comparison tuple across the link load (including a completed LEA).
		self.load_operand(cmp, field, R_S4, R_S7);
		self.em.mr(other, needle);
		self.set_lazy_op(LAZY_SUB32);
		// These conditions use CMP's operands in CR6/7. Leave CR0.EQ
		// holding the alignment test and fill the compare-to-branch gap.
		let (bo, bit) = self
			.deferred_condition(cc)
			.expect("direct 32-bit comparison");
		self.em.sub(R_LAZY_RES, R_LAZY_LHS, R_LAZY_RHS);
		let found = self.em.bc_placeholder(bo, bit);
		if let Some(prev) = prev {
			self.em.add_imm32(prev, node, link.memory_displacement32());
		}
		if cmp.memory_displacement32() & 3 == 0
			&& let Ok(disp) = i16::try_from(link.memory_displacement32() as i32)
			&& disp & 3 == 0
		{
			self.load_link_after_alignment_test(link.ip32(), node, disp);
		} else {
			self.load_operand(&link, node, R_S4, R_S7);
		}
		self.em.li(R_LAZY_OP, LAZY_LOGIC32 as i16);
		self.em.or_dot(R_LAZY_RES, node, node);
		// bdnzf EQ: one budget unit per fused iteration. The next CMP
		// must see TEST flags on a fault or a budget exit.
		self.em.bc_to(0, CR0_EQ, top);
		let exhausted = self.em.bne_placeholder();
		if branch.near_branch32() != end {
			self.em.mfctr(R_BUDGET);
			self.emit_chain_exit(end);
		}
		self.em.patch_here(found);
		self.em.mfctr(R_BUDGET);
		self.emit_chain_exit(branch.near_branch32());
		self.em.patch_here(exhausted);
		self.emit_exit(start, EXIT_BUDGET, 0);
		Some(end)
	}
}
