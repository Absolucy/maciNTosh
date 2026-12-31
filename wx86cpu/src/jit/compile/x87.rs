// SPDX-License-Identifier: GPL-2.0-only

use super::{BlockCompiler, BlockTarget, LazyState};
use crate::{
	cpu::{
		CpuState,
		alu::Width,
		fpu::{
			FpuState, SW_B, SW_C0, SW_C1, SW_C2, SW_C3, SW_ES, TAG_EMPTY, TAG_VALID, TAG_ZERO,
			block, is_x87_store,
		},
	},
	jit::{
		LAZY_NONE, OFF_SCRATCH_F64, OFF_TSC,
		ppc::{
			R_CPU, R_EFLAGS, R_EXIT, R_LAZY_OP, R_S0, R_S1, R_S2, R_S3, R_S4, R_S5, R_S6, R_S7,
			R_S8, R_S9,
		},
	},
};
use core::mem::offset_of;
use iced_x86::{Instruction, MemorySize, Mnemonic, OpKind, Register};

const STORE: i16 = offset_of!(CpuState, jit_x87_store) as i16;
const CS: i16 = offset_of!(CpuState, cs) as i16;
const DS: i16 = offset_of!(CpuState, ds) as i16;
const FPU: i16 = offset_of!(CpuState, fpu) as i16;
const TAGS: i16 = FPU + offset_of!(FpuState, tags) as i16;
const CW: i16 = FPU + offset_of!(FpuState, cw) as i16;
const SW: i16 = FPU + offset_of!(FpuState, sw_flags) as i16;
const TOP: i16 = FPU + offset_of!(FpuState, top) as i16;
const FIP: i16 = FPU + offset_of!(FpuState, fip) as i16;
const FCS: i16 = FPU + offset_of!(FpuState, fcs) as i16;
const FDP: i16 = FPU + offset_of!(FpuState, fdp) as i16;
const FDS: i16 = FPU + offset_of!(FpuState, fds) as i16;

// Part of block AOT v3. Compile both the host tool and DLL against this layout.
const _: () = {
	assert!(OFF_TSC == 184 && STORE == 192 && CS == 204 && DS == 206);
	assert!(FPU == 240 && TAGS == 368 && CW == 376 && SW == 378 && TOP == 380);
	assert!(FIP == 384 && FCS == 388 && FDP == 392 && FDS == 396);
};

pub(crate) fn supports_x87(i: &Instruction) -> bool {
	block::supported(i.mnemonic())
		&& !i.has_lock_prefix()
		&& !i.has_rep_prefix()
		&& !i.has_repne_prefix()
		&& i.memory_segment() != Register::GS
		&& !(i.op0_kind() == OpKind::Memory
			&& i.memory_base() == Register::None
			&& i.memory_index() == Register::None
			&& i.memory_displacement32() & !0xfff == 0x7ffe_0000)
}

impl<T: BlockTarget> BlockCompiler<'_, T> {
	pub(super) fn emit_x87(&mut self, i: &Instruction) {
		let m = i.mnemonic();
		let ip = i.ip32();
		let memory = i.op0_kind() == OpKind::Memory;
		match m {
			Mnemonic::Wait => self.x87_tick(),
			Mnemonic::Fldcw => {
				let aligned = self.is_linear_addr_aligned(i, Width::B16);
				self.emit_linear_addr(i, R_S2, R_S7);
				self.emit_load_mem(ip, R_S2, Width::B16, R_S0, aligned);
				self.em.sth(R_S0, R_CPU, CW);
				self.x87_tick();
			}
			Mnemonic::Fnstcw | Mnemonic::Fnstsw => {
				if m == Mnemonic::Fnstcw {
					self.em.lhz(R_S0, R_CPU, CW);
				} else {
					self.x87_status();
				}
				if memory {
					let aligned = self.is_linear_addr_aligned(i, Width::B16);
					self.emit_linear_addr(i, R_S2, R_S7);
					self.emit_store_mem(ip, R_S2, Width::B16, R_S0, aligned);
				} else {
					self.emit_write_reg(Register::AX, R_S0);
				}
				self.x87_tick();
			}
			_ if memory && is_x87_store(m) => self.x87_store(i),
			_ => {
				if memory {
					self.emit_linear_addr(i, R_S2, R_S7);
					self.x87_transfer(i, false);
				} else if block::reads_flags(m) || block::writes_flags(m) {
					// FCOMI replaces all arithmetic flags, so pending
					// arithmetic can be discarded. FCMOV consumes the incoming
					// flags.
					if block::reads_flags(m) {
						self.materialize_flags_if_needed();
					}
					self.em.mr(R_S2, R_EFLAGS);
				}
				self.emit_guest_address(R_S4, ip);
				self.x87_call(i);
				if block::writes_flags(m) {
					self.em.mr(R_EFLAGS, R_S0);
					self.em.li(R_LAZY_OP, LAZY_NONE as i16);
					self.lazy = LazyState::Clean;
				}
			}
		}
	}

	fn x87_call(&mut self, i: &Instruction) {
		self.em.mr(R_S0, R_CPU);
		self.em.li(R_S1, block::encode(i));
		if T::OFFLINE {
			self.target.helper(self.em.len());
			self.em.li32_fixed(R_S8, 1);
		} else {
			self.em.li32(R_S8, self.helpers.x87_code);
		}
		self.em.mtctr(R_S8);
		self.em.bctrl();
		self.live_cr = 0;
		self.em.mtlr(R_EXIT);
	}

	// Keep accesses in translated code with a fault entry per PPC load or
	// store. Split at 32 bits even for a double: x86 only needs byte alignment.
	fn x87_transfer(&mut self, i: &Instruction, store: bool) {
		let size = i.memory_size();
		let aligned32 = self.is_linear_addr_aligned(i, Width::B32);
		let aligned16 = self.is_linear_addr_aligned(i, Width::B16);
		let mut part = |disp, width, reg, aligned| {
			let addr = if disp == 0 {
				R_S2
			} else {
				self.em.addi(R_S7, R_S2, disp);
				R_S7
			};
			if store {
				self.em.lwz(reg, R_CPU, STORE + disp);
				self.emit_store_mem(i.ip32(), addr, width, reg, aligned);
			} else {
				self.emit_load_mem(i.ip32(), addr, width, reg, aligned);
			}
		};
		if size == MemorySize::Int16 {
			part(0, Width::B16, R_S3, aligned16);
			return;
		}
		part(0, Width::B32, R_S3, aligned32);
		if matches!(
			size,
			MemorySize::Int64 | MemorySize::Float64 | MemorySize::Float80
		) {
			part(4, Width::B32, R_S5, aligned32);
			if size == MemorySize::Float80 {
				part(8, Width::B16, R_S6, aligned16);
			}
		}
	}

	fn x87_store(&mut self, i: &Instruction) {
		self.x87_call(i);
		self.emit_linear_addr(i, R_S2, R_S7);
		self.x87_transfer(i, true);
		// All writes succeeded. No architectural state changes before here.
		self.em.sth(R_S0, R_CPU, SW);
		if !matches!(i.mnemonic(), Mnemonic::Fst | Mnemonic::Fist) {
			self.x87_pop();
		}
		self.emit_guest_address(R_S4, i.ip32());
		self.x87_finish_memory();
	}

	fn x87_pop(&mut self) {
		self.em.lbz(R_S1, R_CPU, TOP);
		self.em.li(R_S3, TAG_EMPTY as i16);
		self.em.add(R_S0, R_CPU, R_S1);
		self.em.stb(R_S3, R_S0, TAGS);
		self.em.addi(R_S1, R_S1, 1);
		self.em.andi_dot(R_S1, R_S1, 7);
		self.em.stb(R_S1, R_CPU, TOP);
	}

	fn x87_finish_memory(&mut self) {
		self.em.lhz(R_S0, R_CPU, CS);
		self.em.lhz(R_S1, R_CPU, DS);
		self.em.stw(R_S4, R_CPU, FIP);
		self.em.stw(R_S2, R_CPU, FDP);
		self.em.sth(R_S0, R_CPU, FCS);
		self.em.sth(R_S1, R_CPU, FDS);
		self.x87_tick();
	}

	fn x87_status(&mut self) {
		self.em.lhz(R_S0, R_CPU, SW);
		self.em.lhz(R_S1, R_CPU, CW);
		self.em.lbz(R_S2, R_CPU, TOP);
		self.em.andc(R_S1, R_S0, R_S1);
		self.em.andi_dot(R_S0, R_S0, !(SW_B | SW_ES | 0x3800));
		self.em.andi_dot(R_S1, R_S1, 0x3f);
		self.em.rlwimi(R_S0, R_S2, 11, 18, 20);
		let masked = self.em.beq_placeholder();
		self.em.ori(R_S0, R_S0, SW_B | SW_ES);
		self.em.patch_here(masked);
	}

	fn x87_tick(&mut self) {
		self.em.lwz(R_S0, R_CPU, OFF_TSC);
		self.em.addic_dot(R_S0, R_S0, 1);
		self.em.stw(R_S0, R_CPU, OFF_TSC);
		let no_wrap = self.em.bne_placeholder();
		self.em.lwz(R_S1, R_CPU, OFF_TSC + 4);
		self.em.addi(R_S1, R_S1, 1);
		self.em.stw(R_S1, R_CPU, OFF_TSC + 4);
		self.em.patch_here(no_wrap);
	}
}

impl<T: BlockTarget> BlockCompiler<'_, T> {
	// Keep the freshly loaded float in f0 for a second operation. Commit
	// FLD first: the second load may fault or straddle two guest pages.
	pub(super) fn try_x87_pair(&mut self, load: &Instruction, next: &Instruction) -> bool {
		let m = next.mnemonic();
		if load.memory_size() != MemorySize::Float32
			|| next.memory_size() != MemorySize::Float32
			|| !matches!(
				m,
				Mnemonic::Fcom
					| Mnemonic::Fcomp
					| Mnemonic::Fadd
					| Mnemonic::Fsub
					| Mnemonic::Fsubr
					| Mnemonic::Fmul
			) {
			return false;
		}
		let compare = matches!(m, Mnemonic::Fcom | Mnemonic::Fcomp);
		let load_aligned = self.is_linear_addr_aligned(load, Width::B32);
		self.emit_linear_addr(load, R_S2, R_S7);
		self.emit_load_mem(load.ip32(), R_S2, Width::B32, R_S3, load_aligned);
		self.emit_guest_address(R_S4, load.ip32());
		self.em.lbz(R_S0, R_CPU, TOP);
		self.em.addi(R_S0, R_S0, -1);
		self.em.andi_dot(R_S0, R_S0, 7);
		self.em.add(R_S1, R_CPU, R_S0);
		self.em.lbz(R_S7, R_S1, TAGS);
		self.em.cmpwi(R_S7, TAG_EMPTY as i16);
		let full = self.em.bne_placeholder();
		self.em.rlwinm(R_S6, R_S3, 9, 24, 31); // exponent
		self.em.cmpwi(R_S6, 255);
		let special = self.em.beq_placeholder();
		self.em.slwi(R_S5, R_S0, 4);
		self.em.add(R_S5, R_CPU, R_S5);
		self.em.slwi(R_S7, R_S3, 9); // fraction, also detects subnormals
		self.em.cmpwi(R_S6, 0);
		let normal = self.em.bne_placeholder();
		self.em.cmpwi(R_S7, 0);
		let denormal = self.em.bne_placeholder();
		self.em.li(R_S8, TAG_ZERO as i16);
		self.em.li(R_S7, 0);
		self.em.li(R_S9, 0);
		let zero = self.em.b_placeholder();
		self.em.patch_here(normal);
		self.em.li(R_S8, TAG_VALID as i16);
		self.em.srwi(R_S7, R_S7, 1);
		self.em.oris(R_S7, R_S7, 0x8000);
		self.em.addi(R_S9, R_S6, 16383 - 127);
		self.em.patch_here(zero);
		self.em.rlwimi(R_S9, R_S3, 16, 16, 16); // sign
		self.em.stw(R_S3, R_CPU, OFF_SCRATCH_F64);
		self.em.stb(R_S8, R_S1, TAGS);
		self.em.stb(R_S0, R_CPU, TOP);
		self.em.li(R_S0, 0);
		self.em.lhz(R_S1, R_CPU, SW);
		self.em.stw(R_S0, R_S5, FPU);
		self.em.stw(R_S7, R_S5, FPU + 4);
		self.em.stw(R_S9, R_S5, FPU + 8);
		self.em.stw(R_S0, R_S5, FPU + 12);
		self.em.andi_dot(R_S1, R_S1, !SW_C1);
		self.em.sth(R_S1, R_CPU, SW);
		self.em.lfs(0, R_CPU, OFF_SCRATCH_F64);
		self.x87_finish_memory();
		let loaded = self.em.b_placeholder();
		for guard in [full, special, denormal] {
			self.em.patch_here(guard);
		}
		self.x87_call(load);
		self.em.li(R_S6, 255); // no valid cached f0
		self.em.patch_here(loaded);

		let next_aligned = self.is_linear_addr_aligned(next, Width::B32);
		self.emit_linear_addr(next, R_S2, R_S7);
		self.emit_load_mem(next.ip32(), R_S2, Width::B32, R_S3, next_aligned);
		self.emit_guest_address(R_S4, next.ip32());
		self.em.cmpwi(R_S6, 255);
		let slow_first = self.em.beq_placeholder();
		self.em.rlwinm(R_S7, R_S3, 9, 24, 31);
		self.em.cmpwi(R_S7, 255);
		let special = self.em.beq_placeholder();
		self.em.cmpwi(R_S7, 0);
		let normal = self.em.bne_placeholder();
		self.em.rlwinm_dot(R_S0, R_S3, 0, 9, 31);
		let denormal = self.em.bne_placeholder();
		self.em.patch_here(normal);
		self.em.stw(R_S3, R_CPU, OFF_SCRATCH_F64);
		self.em.lfs(1, R_CPU, OFF_SCRATCH_F64);
		let mut precision = None;
		let mut too_far = None;
		let mut cancelled = None;
		if compare {
			self.em.lhz(R_S1, R_CPU, SW);
			self.em
				.andi_dot(R_S1, R_S1, !(SW_C0 | SW_C1 | SW_C2 | SW_C3));
			self.em.fcmpu(0, 0, 1);
			self.em.mfcr(R_S0);
			self.em.rlwimi(R_S1, R_S0, 9, 23, 23); // LT -> C0
			self.em.rlwimi(R_S1, R_S0, 17, 17, 17); // EQ -> C3
			self.em.sth(R_S1, R_CPU, SW);
			if m == Mnemonic::Fcomp {
				self.x87_pop();
			}
		} else {
			// Products of two binary32 normals have at most 48 significant
			// bits. For sums allow 24 + exponent gap + one carry bit.
			self.em.lhz(R_S0, R_CPU, CW);
			self.em.andi_dot(R_S0, R_S0, 0x200);
			precision = Some(self.em.beq_placeholder());
			if m != Mnemonic::Fmul {
				self.em.sub(R_S1, R_S6, R_S7);
				self.em.addi(R_S1, R_S1, 28);
				self.em.cmplwi(R_S1, 56);
				too_far = Some(self.em.bgt_placeholder());
			}
			match m {
				Mnemonic::Fmul => self.em.fmul(0, 0, 1),
				Mnemonic::Fadd => self.em.fadd(0, 0, 1),
				Mnemonic::Fsub => self.em.fsub(0, 0, 1),
				_ => self.em.fsub(0, 1, 0),
			}
			// Every nonzero result here is normal in binary64. Leave exact
			// cancellation and signed zeros to the general rounding path.
			self.em.stfd(0, R_CPU, OFF_SCRATCH_F64);
			self.em.lwz(R_S0, R_CPU, OFF_SCRATCH_F64 + 4);
			self.em.lwz(R_S1, R_CPU, OFF_SCRATCH_F64);
			self.em.rlwinm_dot(R_S6, R_S0, 12, 21, 31);
			cancelled = Some(self.em.beq_placeholder());
			self.em.addi(R_S6, R_S6, 16383 - 1023);
			self.em.rlwimi(R_S6, R_S0, 16, 16, 16);
			self.em.slwi(R_S7, R_S0, 11);
			self.em.oris(R_S7, R_S7, 0x8000);
			self.em.rlwimi(R_S7, R_S1, 11, 21, 31);
			self.em.slwi(R_S1, R_S1, 11);
			self.em.stw(R_S1, R_S5, FPU);
			self.em.stw(R_S7, R_S5, FPU + 4);
			self.em.stw(R_S6, R_S5, FPU + 8);
			// A zero first operand can become nonzero after addition.
			if m != Mnemonic::Fmul {
				self.em.lbz(R_S1, R_CPU, TOP);
				self.em.li(R_S0, TAG_VALID as i16);
				self.em.add(R_S1, R_CPU, R_S1);
				self.em.stb(R_S0, R_S1, TAGS);
			}
		}
		self.x87_finish_memory();
		let done = self.em.b_placeholder();
		for guard in [slow_first, special, denormal] {
			self.em.patch_here(guard);
		}
		for guard in [precision, too_far, cancelled].into_iter().flatten() {
			self.em.patch_here(guard);
		}
		self.x87_call(next);
		self.em.patch_here(done);
		true
	}
}
