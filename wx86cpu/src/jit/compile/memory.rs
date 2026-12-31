// SPDX-License-Identifier: GPL-2.0-only

use super::{BlockCompiler, BlockTarget, mem_width, reg_base_idx, reg_width};
use crate::{
	cpu::alu::Width,
	jit::ppc::{BranchFixup, R_FSBASE, R_S8, R_S9, R_ZERO, x86_gpr},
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
	fn is_addr16(instr: &Instruction) -> bool {
		instr.memory_displ_size() == 2
			|| matches!(
				instr.memory_base(),
				Register::BX | Register::BP | Register::SI | Register::DI
			)
			|| matches!(instr.memory_index(), Register::SI | Register::DI)
	}

	/// Returns whether `instr`'s effective (and linear, since NT's TEB at
	/// `R_FSBASE` is page-aligned) address is statically guaranteed to be
	/// naturally aligned for `width`.
	pub(super) fn is_linear_addr_aligned(&self, instr: &Instruction, width: Width) -> bool {
		if width == Width::B8 {
			return true;
		}
		if Self::is_addr16(instr) {
			return false;
		}
		let mask = width.bytes() - 1;
		// NT HIGHLOW relocations are 64 KiB-aligned, so low alignment bits of
		// `disp` are invariant across rebasing.
		if (instr.memory_displacement32() & mask) != 0 {
			return false;
		}
		let base = instr.memory_base();
		let base_ok = base == Register::None
			|| (reg_width(base) == Width::B32
				&& reg_base_idx(base).is_some_and(|idx| self.is_gpr_aligned(idx)));
		if !base_ok {
			return false;
		}
		let index = instr.memory_index();
		index == Register::None
			|| (instr.memory_index_scale() & mask) == 0
			|| (reg_width(index) == Width::B32
				&& reg_base_idx(index).is_some_and(|idx| self.is_gpr_aligned(idx)))
	}

	// Returns `(ppc_base, disp16, known_aligned)`.
	// D-form offsets must be signed and preserve the base alignment test.
	// This also leaves room for every byte of a split access at +32767.
	pub(super) fn memory_address(
		&mut self,
		instr: &Instruction,
		tmp: u8,
		scratch: u8,
	) -> (u8, i16, bool) {
		let width = mem_width(instr.memory_size());
		let align_mask = width.bytes() - 1;
		let base = instr.memory_base();
		let index = instr.memory_index();
		let seg = instr.memory_segment();
		let disp = instr.memory_displacement32();
		let addr16 = Self::is_addr16(instr);
		let reloc = self.target.relocated(instr.ip32(), OpKind::Memory);

		// Direct NT TEB access (`fs:[disp]`) in one D-form instruction.
		if seg == Register::FS
			&& base == Register::None
			&& index == Register::None
			&& !addr16
			&& !reloc
			&& (disp & align_mask) == 0
			&& let Ok(disp16) = i16::try_from(disp as i32)
		{
			return (R_FSBASE, disp16, true);
		}

		// Aligned absolute global (`[disp32]`): one D-form load/store when
		// signed 16-bit (e.g. `0xFFFF_E000` KUSER_SHARED_DATA), else `lis` +
		// D-form load/store (relocatable via `lis`).
		if seg != Register::FS
			&& base == Register::None
			&& index == Register::None
			&& !addr16
			&& (disp & align_mask) == 0
		{
			let lo = disp as i16;
			let hi = (disp.wrapping_add(0x8000) >> 16) as i16;
			if !reloc && hi == 0 {
				return (R_ZERO, lo, true);
			}
			if reloc {
				self.target.rebase(self.em.len());
			}
			self.em.lis(tmp, hi);
			return (tmp, lo, true);
		}

		if index == Register::None
			&& seg != Register::FS
			&& reg_width(base) == Width::B32
			&& !addr16
			&& !reloc
			&& let Some(idx) = reg_base_idx(base)
			&& let Ok(disp16) = i16::try_from(disp as i32)
			&& (disp16 & (align_mask as i16)) == 0
		{
			let known_aligned = width == Width::B8 || self.is_gpr_aligned(idx);
			return (x86_gpr(idx), disp16, known_aligned);
		}

		let known_aligned = self.is_linear_addr_aligned(instr, width);
		self.emit_linear_addr(instr, tmp, scratch);
		(tmp, 0, known_aligned)
	}

	pub(super) fn load_operand(&mut self, instr: &Instruction, dst: u8, tmp: u8, scratch: u8) {
		let (base, disp, aligned) = self.memory_address(instr, tmp, scratch);
		self.load_at(
			instr.ip32(),
			base,
			disp,
			mem_width(instr.memory_size()),
			dst,
			aligned,
		);
	}

	pub(super) fn store_operand(&mut self, instr: &Instruction, src: u8, tmp: u8, scratch: u8) {
		let (base, disp, aligned) = self.memory_address(instr, tmp, scratch);
		self.store_at(
			instr.ip32(),
			base,
			disp,
			mem_width(instr.memory_size()),
			src,
			aligned,
		);
	}

	pub(super) fn load_at(
		&mut self,
		ip: u32,
		base: u8,
		disp: i16,
		width: Width,
		dst: u8,
		aligned: bool,
	) {
		self.transfer(ip, base, disp, width, aligned, Transfer::Load(dst));
	}

	pub(super) fn store_at(
		&mut self,
		ip: u32,
		base: u8,
		disp: i16,
		width: Width,
		src: u8,
		aligned: bool,
	) {
		self.transfer(ip, base, disp, width, aligned, Transfer::Store(src));
	}

	pub(super) fn emit_load_mem(
		&mut self,
		ip: u32,
		addr: u8,
		width: Width,
		dst: u8,
		aligned: bool,
	) {
		self.load_at(ip, addr, 0, width, dst, aligned);
	}

	pub(super) fn emit_store_mem(
		&mut self,
		ip: u32,
		addr: u8,
		width: Width,
		src: u8,
		aligned: bool,
	) {
		self.store_at(ip, addr, 0, width, src, aligned);
	}

	fn transfer(
		&mut self,
		ip: u32,
		base: u8,
		disp: i16,
		width: Width,
		known_aligned: bool,
		transfer: Transfer,
	) {
		if known_aligned || width == Width::B8 {
			self.emit_aligned_transfer(ip, base, disp, width, transfer);
			return;
		}
		self.em.andi_dot(R_S8, base, width.bytes() as u16 - 1);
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
		self.emit_aligned_transfer(ip, base, disp, width, transfer);
	}

	fn emit_aligned_transfer(
		&mut self,
		ip: u32,
		base: u8,
		disp: i16,
		width: Width,
		transfer: Transfer,
	) {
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
