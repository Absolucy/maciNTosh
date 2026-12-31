// SPDX-License-Identifier: GPL-2.0-only

use super::{BlockCompiler, BlockTarget, mem_width, reg_base_idx, reg_width};
use crate::{
	cpu::alu::Width,
	jit::ppc::{BranchFixup, R_S8, R_S9, x86_gpr},
};
use iced_x86::{Instruction, OpKind, Register};

#[derive(Clone, Copy)]
enum Transfer {
	Load(u8),
	Store(u8),
}

pub(super) struct Unaligned {
	branch: BranchFixup,
	ip: u32,
	base: u8,
	disp: i16,
	width: Width,
	transfer: Transfer,
}

impl<T: BlockTarget> BlockCompiler<'_, T> {
	// D-form offsets must be signed and preserve the base alignment test.
	// This also leaves room for every byte of a split access at +32767.
	fn memory_address(&mut self, instr: &Instruction, tmp: u8, scratch: u8) -> (u8, i16) {
		let base = instr.memory_base();
		if instr.memory_index() == Register::None
			&& instr.memory_segment() != Register::FS
			&& reg_width(base) == Width::B32
			&& instr.memory_displ_size() != 2
			&& let Some(idx) = reg_base_idx(base)
			&& let Ok(disp) = i16::try_from(instr.memory_displacement32() as i32)
			&& disp & (mem_width(instr.memory_size()).bytes() as i16 - 1) == 0
			&& !self.target.relocated(instr.ip32(), OpKind::Memory)
		{
			return (x86_gpr(idx), disp);
		}
		self.emit_linear_addr(instr, tmp, scratch);
		(tmp, 0)
	}

	pub(super) fn load_operand(&mut self, instr: &Instruction, dst: u8, tmp: u8, scratch: u8) {
		let (base, disp) = self.memory_address(instr, tmp, scratch);
		self.transfer(
			instr.ip32(),
			base,
			disp,
			mem_width(instr.memory_size()),
			Transfer::Load(dst),
		);
	}

	pub(super) fn store_operand(&mut self, instr: &Instruction, src: u8, tmp: u8, scratch: u8) {
		let (base, disp) = self.memory_address(instr, tmp, scratch);
		self.transfer(
			instr.ip32(),
			base,
			disp,
			mem_width(instr.memory_size()),
			Transfer::Store(src),
		);
	}

	pub(super) fn emit_load_mem(&mut self, ip: u32, addr: u8, width: Width, dst: u8) {
		self.transfer(ip, addr, 0, width, Transfer::Load(dst));
	}

	pub(super) fn emit_store_mem(&mut self, ip: u32, addr: u8, width: Width, src: u8) {
		self.transfer(ip, addr, 0, width, Transfer::Store(src));
	}

	fn transfer(&mut self, ip: u32, base: u8, disp: i16, width: Width, transfer: Transfer) {
		if width != Width::B8 {
			self.em.andi_dot(R_S8, base, width.bytes() as u16 - 1);
		}
		self.transfer_after_alignment_test(ip, base, disp, width, transfer);
	}

	// The list walker can reuse CR0.EQ for the next field of the same
	// node. Each load still has its own byte path and fault PCs.
	pub(super) fn load_link_after_alignment_test(&mut self, ip: u32, node: u8, disp: i16) {
		debug_assert_eq!(disp & 3, 0);
		self.transfer_after_alignment_test(ip, node, disp, Width::B32, Transfer::Load(node));
	}

	fn transfer_after_alignment_test(
		&mut self,
		ip: u32,
		base: u8,
		disp: i16,
		width: Width,
		transfer: Transfer,
	) {
		if width != Width::B8 {
			self.unaligned.push(Unaligned {
				branch: self.em.bne_placeholder(),
				ip,
				base,
				disp,
				width,
				transfer,
			});
		}
		self.record_fault(ip);
		match (transfer, width) {
			(Transfer::Load(dst), Width::B8) => self.em.lbz(dst, base, disp),
			(Transfer::Load(dst), Width::B16) => self.em.lhz(dst, base, disp),
			(Transfer::Load(dst), Width::B32) => self.em.lwz(dst, base, disp),
			(Transfer::Store(src), Width::B8) => self.em.stb(src, base, disp),
			(Transfer::Store(src), Width::B16) => self.em.sth(src, base, disp),
			(Transfer::Store(src), Width::B32) => self.em.stw(src, base, disp),
		}
	}

	// In little-endian mode unaligned accesses trap on hardware and can
	// cross a swizzled doubleword in QEMU. Append byte paths after all
	// exits so aligned accesses fall through and fault PCs stay sorted.
	pub(super) fn emit_unaligned_paths(&mut self) {
		for slow in core::mem::take(&mut self.unaligned) {
			let Unaligned {
				branch,
				ip,
				base,
				disp,
				width,
				transfer,
			} = slow;
			self.em.patch_here(branch);
			match transfer {
				Transfer::Load(dst) => {
					self.record_fault(ip);
					self.em.lbz(R_S8, base, disp);
					for i in 1..width.bytes() {
						self.record_fault(ip);
						self.em.lbz(R_S9, base, disp + i as i16);
						let shift = (8 * i) as u8;
						self.em.rlwimi(R_S8, R_S9, shift, 24 - shift, 31 - shift);
					}
					self.em.mr(dst, R_S8);
				}
				Transfer::Store(src) => {
					self.record_fault(ip);
					self.em.stb(src, base, disp);
					for i in 1..width.bytes() {
						self.em.srwi(R_S8, src, (8 * i) as u8);
						self.record_fault(ip);
						self.em.stb(R_S8, base, disp + i as i16);
					}
				}
			}
			// One aligned load/store follows the conditional branch.
			self.em.b_to(branch.insn_idx + 2);
		}
	}
}
