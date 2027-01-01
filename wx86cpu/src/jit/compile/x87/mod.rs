// SPDX-License-Identifier: GPL-2.0-only

extern crate alloc;

mod compare;
mod convert;

use super::{BlockCompiler, BlockTarget, LazyState};
use crate::{
	cpu::{
		CpuState,
		alu::Width,
		fpu::{
			FpuState, SW_B, SW_C0, SW_C1, SW_C2, SW_C3, SW_ES, SW_PE, TAG_EMPTY, TAG_VALID,
			TAG_ZERO, block, is_x87_store,
		},
	},
	jit::{
		LAZY_NONE, OFF_SCRATCH_F64, OFF_TSC, PENDING_FILD,
		ppc::{
			BranchFixup, R_CPU, R_EFLAGS, R_EXIT, R_LAZY_OP, R_S0, R_S1, R_S2, R_S3, R_S4, R_S5,
			R_S6, R_S7, R_S8, R_S9, R_ZERO,
		},
	},
};
use alloc::vec::Vec;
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

enum X87SlowKind {
	Compare {
		load: Instruction,
		compare: Instruction,
		status: bool,
	},
	Call {
		instr: Instruction,
		mark_pair_slow: bool,
	},
	Store {
		load: Option<Instruction>,
		store: Instruction,
		aligned_gprs: u8,
	},
}

pub(super) struct X87Slow {
	branches: Vec<BranchFixup>,
	resume: usize,
	kind: X87SlowKind,
}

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
	pub(super) fn emit_x87_slow(&mut self) {
		for slow in core::mem::take(&mut self.x87_slow) {
			for br in slow.branches {
				self.em.patch_here(br);
			}
			match slow.kind {
				X87SlowKind::Compare {
					load,
					compare,
					status,
				} => {
					self.slow_fcom(&load, &compare, status);
				}
				X87SlowKind::Call {
					instr,
					mark_pair_slow,
				} => {
					self.x87_call(&instr);
					if mark_pair_slow {
						self.em.li(R_S6, 255);
					}
				}
				X87SlowKind::Store {
					load,
					store,
					aligned_gprs,
				} => {
					if let Some(load) = load {
						self.emit_guest_address(R_S4, load.ip32());
						self.x87_call(&load);
					}
					// Later instructions may have changed alignment.
					self.aligned_gprs = aligned_gprs;
					self.x87_store(&store);
				}
			}
			self.em.b_to(slow.resume);
		}
	}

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
			Mnemonic::Fld if memory && i.memory_size() == MemorySize::Float32 => {
				self.emit_fld_m32(i, false);
			}
			Mnemonic::Fld if memory && i.memory_size() == MemorySize::Float64 => {
				self.emit_fld_m64(i);
			}
			Mnemonic::Fild if memory && i.memory_size() == MemorySize::Int32 => {
				self.emit_fild_m32(i);
			}
			Mnemonic::Fst | Mnemonic::Fstp if memory && i.memory_size() == MemorySize::Float32 => {
				self.emit_fst_m32(i);
			}
			Mnemonic::Fst | Mnemonic::Fstp if memory && i.memory_size() == MemorySize::Float64 => {
				self.emit_fst_m64(i);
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

	// Block ABI v8. Only bracket a faultable access, never a call or an
	// exit. Keep the first address and operand in R_S2 and R_S3 until the
	// marker is cleared. The low half remains the original lazy flags.
	fn defer_x87_load(&mut self, load: &Instruction, access: &Instruction) {
		let mut marker = access.ip32().wrapping_sub(load.ip32()) as u16;
		debug_assert!((1..PENDING_FILD).contains(&marker));
		if load.mnemonic() == Mnemonic::Fild {
			marker |= PENDING_FILD;
		}
		self.em.oris(R_LAZY_OP, R_LAZY_OP, marker);
	}

	fn clear_x87_load(&mut self) {
		self.em.rlwinm(R_LAZY_OP, R_LAZY_OP, 0, 16, 31);
	}

	// A balanced push/pop has no net effect on TOP or the tag word
	// unless the push overflows. R_S0 points at the physical slot.
	fn x87_push_slot(&mut self) -> BranchFixup {
		self.em.lbz(R_S0, R_CPU, TOP);
		self.em.addi(R_S0, R_S0, -1);
		self.em.rlwinm(R_S0, R_S0, 0, 29, 31);
		self.em.add(R_S1, R_CPU, R_S0);
		self.em.lbz(R_S7, R_S1, TAGS);
		self.em.cmpwi(R_S7, TAG_EMPTY as i16);
		let full = self.em.bne_placeholder();
		self.em.slwi(R_S0, R_S0, 4);
		self.em.add(R_S0, R_CPU, R_S0);
		full
	}

	// Expand +/-zero and normal binary32 from R_S3 into R_S1 (high
	// significand) and R_S7 (sign/exponent). Optionally map the sign
	// and magnitude to a signed key in R_S4, with both zeros equal.
	fn expand_f32(&mut self, compare: bool) -> BranchFixup {
		self.em.rlwinm_dot(R_S4, R_S3, 0, 1, 31);
		self.em.srwi(R_S7, R_S4, 23);
		self.em.slwi(R_S1, R_S4, 8);
		let zero_lhs = self.em.beq_placeholder();
		self.em.addi(R_S8, R_S7, -1);
		self.em.cmplwi(R_S8, 253);
		let special = self.em.bgt_placeholder();
		self.em.oris(R_S1, R_S1, 0x8000);
		self.em.addi(R_S7, R_S7, 16383 - 127);
		if compare {
			self.em.srawi(R_S9, R_S3, 31);
			self.em.xor(R_S4, R_S4, R_S9);
			self.em.sub(R_S4, R_S4, R_S9);
		}
		self.em.patch_here(zero_lhs);
		self.em.rlwimi(R_S7, R_S3, 16, 16, 16);
		special
	}

	// An empty slot still has observable contents in MMX and FSAVE.
	fn save_f32_slot(&mut self) {
		self.em.li(R_ZERO, 0);
		self.em.stw(R_ZERO, R_S0, FPU);
		self.em.stw(R_S1, R_S0, FPU + 4);
		self.em.stw(R_S7, R_S0, FPU + 8);
		self.em.stw(R_ZERO, R_S0, FPU + 12);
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
		self.x87_pointers();
		self.x87_tick();
	}

	fn x87_pointers(&mut self) {
		self.em.lhz(R_S0, R_CPU, CS);
		self.em.lhz(R_S1, R_CPU, DS);
		self.em.stw(R_S4, R_CPU, FIP);
		self.em.stw(R_S2, R_CPU, FDP);
		self.em.sth(R_S0, R_CPU, FCS);
		self.em.sth(R_S1, R_CPU, FDS);
	}

	fn x87_status(&mut self) {
		self.em.lhz(R_S0, R_CPU, SW);
		self.x87_status_from_sw();
	}

	fn x87_status_from_sw(&mut self) {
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
		self.x87_ticks(1);
	}

	fn x87_ticks(&mut self, count: i16) {
		self.em.lwz(R_S0, R_CPU, OFF_TSC);
		self.em.addic_dot(R_S0, R_S0, count);
		self.em.stw(R_S0, R_CPU, OFF_TSC);
		let no_wrap = if count == 1 {
			self.em.bne_placeholder()
		} else {
			// A wrap can leave any low word less than count.
			self.em.cmplwi(R_S0, count as u16);
			self.em.bge_placeholder()
		};
		self.em.lwz(R_S1, R_CPU, OFF_TSC + 4);
		self.em.addi(R_S1, R_S1, 1);
		self.em.stw(R_S1, R_CPU, OFF_TSC + 4);
		self.em.patch_here(no_wrap);
	}

	/// Inline `FLD m32` for normal and zero operands. On stack full, Inf, NaN,
	/// or denormal, branches to a cold `x87_call` stub. When `cache_f0` is
	/// true, leaves the loaded float in `f0`, its physical slot address in
	/// `R_S5`, and its biased exponent in `R_S6` (`255` on cold fallback).
	fn emit_fld_m32(&mut self, load: &Instruction, cache_f0: bool) {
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
		if cache_f0 {
			self.em.stw(R_S3, R_CPU, OFF_SCRATCH_F64);
		}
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
		if cache_f0 {
			self.em.lfs(0, R_CPU, OFF_SCRATCH_F64);
		}
		self.x87_finish_memory();
		let resume = self.em.len();
		self.live_cr = 0;
		self.x87_slow.push(X87Slow {
			branches: alloc::vec![full, special, denormal],
			resume,
			kind: X87SlowKind::Call {
				instr: *load,
				mark_pair_slow: cache_f0,
			},
		});
	}

	// Nonzero signed i32 in R_S3 to a left-justified significand and
	// signed extended exponent. The low 32 significand bits are zero.
	fn normalize_i32(&mut self, sig: u8, exp: u8, sign: u8) {
		// Branchless unsigned_abs (including i32::MIN -> 0x8000_0000).
		self.em.srawi(sign, R_S3, 31);
		self.em.xor(sig, R_S3, sign);
		self.em.sub(sig, sig, sign);
		self.em.cntlzw(exp, sig);
		self.em.slw(sig, sig, exp);
		self.em.subfic(exp, exp, 16383 + 31);
		self.em.rlwimi(exp, R_S3, 16, 16, 16); // sign
	}

	/// Inline `FILD m32` using pure-integer `cntlzw` normalization. Exact for
	/// all 2^32 signed 32-bit values; only bails to cold `x87_call` on stack
	/// overflow (`TAGS[TOP - 1] != TAG_EMPTY`).
	fn emit_fild_m32(&mut self, i: &Instruction) {
		let aligned = self.is_linear_addr_aligned(i, Width::B32);
		self.emit_linear_addr(i, R_S2, R_S7);
		self.emit_load_mem(i.ip32(), R_S2, Width::B32, R_S3, aligned);
		self.emit_guest_address(R_S4, i.ip32());
		self.em.lbz(R_S0, R_CPU, TOP);
		self.em.addi(R_S0, R_S0, -1);
		self.em.andi_dot(R_S0, R_S0, 7);
		self.em.add(R_S1, R_CPU, R_S0);
		self.em.lbz(R_S7, R_S1, TAGS);
		self.em.cmpwi(R_S7, TAG_EMPTY as i16);
		let full = self.em.bne_placeholder();

		self.em.slwi(R_S5, R_S0, 4);
		self.em.add(R_S5, R_CPU, R_S5);
		self.em.cmpwi(R_S3, 0);
		let nonzero = self.em.bne_placeholder();
		self.em.li(R_S8, TAG_ZERO as i16);
		self.em.li(R_S7, 0);
		self.em.li(R_S9, 0);
		let done_val = self.em.b_placeholder();

		self.em.patch_here(nonzero);
		self.em.li(R_S8, TAG_VALID as i16);
		self.normalize_i32(R_S7, R_S9, R_S6);

		self.em.patch_here(done_val);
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
		self.x87_finish_memory();
		let resume = self.em.len();
		self.live_cr = 0;
		self.x87_slow.push(X87Slow {
			branches: alloc::vec![full],
			resume,
			kind: X87SlowKind::Call {
				instr: *i,
				mark_pair_slow: false,
			},
		});
	}

	/// Inline `FLD m64` for normal and zero doubles. Leaves `R_S2..R_S5`
	/// untouched across all guards so cold `x87_call` gets the already-loaded
	/// operands directly.
	fn emit_fld_m64(&mut self, i: &Instruction) {
		self.emit_linear_addr(i, R_S2, R_S7);
		self.x87_transfer(i, false);
		self.emit_guest_address(R_S4, i.ip32());
		self.em.lbz(R_S0, R_CPU, TOP);
		self.em.addi(R_S0, R_S0, -1);
		self.em.andi_dot(R_S0, R_S0, 7);
		self.em.add(R_S1, R_CPU, R_S0);
		self.em.lbz(R_S7, R_S1, TAGS);
		self.em.cmpwi(R_S7, TAG_EMPTY as i16);
		let full = self.em.bne_placeholder();

		self.em.rlwinm(R_S6, R_S5, 12, 21, 31); // 11-bit exponent
		self.em.cmplwi(R_S6, 0x7FF);
		let special = self.em.beq_placeholder();
		self.em.cmpwi(R_S6, 0);
		let normal = self.em.bne_placeholder();
		self.em.rlwinm(R_S7, R_S5, 0, 12, 31);
		self.em.or_dot(R_ZERO, R_S7, R_S3);
		let denormal = self.em.bne_placeholder();
		self.em.li(R_S8, TAG_ZERO as i16);
		self.em.li(R_S6, 0);
		self.em.li(R_S7, 0);
		self.em.li(R_S9, 0);
		let zero = self.em.b_placeholder();

		self.em.patch_here(normal);
		self.em.li(R_S8, TAG_VALID as i16);
		self.em.addi(R_S9, R_S6, 16383 - 1023);
		self.em.slwi(R_S7, R_S5, 11);
		self.em.oris(R_S7, R_S7, 0x8000);
		self.em.rlwimi(R_S7, R_S3, 11, 21, 31);
		self.em.slwi(R_S6, R_S3, 11);

		self.em.patch_here(zero);
		self.em.rlwimi(R_S9, R_S5, 16, 16, 16); // sign
		self.em.stb(R_S8, R_S1, TAGS);
		self.em.stb(R_S0, R_CPU, TOP);
		self.em.slwi(R_S5, R_S0, 4);
		self.em.add(R_S5, R_CPU, R_S5);
		self.em.li(R_S0, 0);
		self.em.lhz(R_S1, R_CPU, SW);
		self.em.stw(R_S6, R_S5, FPU);
		self.em.stw(R_S7, R_S5, FPU + 4);
		self.em.stw(R_S9, R_S5, FPU + 8);
		self.em.stw(R_S0, R_S5, FPU + 12);
		self.em.andi_dot(R_S1, R_S1, !SW_C1);
		self.em.sth(R_S1, R_CPU, SW);
		self.x87_finish_memory();
		let resume = self.em.len();
		self.live_cr = 0;
		self.x87_slow.push(X87Slow {
			branches: alloc::vec![full, special, denormal],
			resume,
			kind: X87SlowKind::Call {
				instr: *i,
				mark_pair_slow: false,
			},
		});
	}

	/// Inline `FST`/`FSTP m32` for zeros, exact finite normals (any rounding
	/// mode), and inexact finite normals under default round-to-nearest-even.
	/// Commits `SW`, `TOP`, and `FIP`/`FDP` only after the guest store
	/// succeeds so faults leave architectural state intact.
	fn emit_fst_m32(&mut self, i: &Instruction) {
		let ip = i.ip32();
		self.em.lbz(R_S1, R_CPU, TOP);
		self.em.add(R_S5, R_CPU, R_S1);
		self.em.lbz(R_S0, R_S5, TAGS);
		self.em.slwi(R_S5, R_S1, 4);
		self.em.add(R_S5, R_CPU, R_S5);
		self.em.lhz(R_S7, R_S5, FPU + 8);
		self.em.lhz(R_S6, R_CPU, SW);
		self.em.andi_dot(R_S6, R_S6, !SW_C1);

		self.em.cmpwi(R_S0, TAG_ZERO as i16);
		let is_zero = self.em.beq_placeholder();
		self.em.cmpwi(R_S0, TAG_VALID as i16);
		let not_valid = self.em.bne_placeholder();

		self.em.lwz(R_S3, R_S5, FPU + 4);
		self.em.lwz(R_S4, R_S5, FPU);
		self.em.cmpwi(R_S3, 0);
		let unnormal = self.em.bge_placeholder();
		self.em.andi_dot(R_S9, R_S7, 0x7FFF);
		self.em.addi(R_S9, R_S9, -(16383 - 127));
		self.em.addi(R_S0, R_S9, -1);
		self.em.cmplwi(R_S0, 253);
		let out_of_range = self.em.bgt_placeholder();

		self.em.andi_dot(R_S0, R_S3, 0xFF);
		self.em.or_dot(R_ZERO, R_S0, R_S4);
		let inexact = self.em.bne_placeholder();
		// Exact finite normal: lossless across all 4 rounding modes.
		self.em.rlwinm(R_S3, R_S3, 24, 9, 31);
		self.em.rlwimi(R_S3, R_S9, 23, 1, 8);
		self.em.rlwimi(R_S3, R_S7, 16, 0, 0);
		let exact_ready = self.em.b_placeholder();

		// Inexact finite normal: handle default round-to-nearest-even inline.
		self.em.patch_here(inexact);
		self.em.lhz(R_S2, R_CPU, CW);
		self.em.andi_dot(R_S2, R_S2, 0x0C00);
		let non_rn = self.em.bne_placeholder();
		self.em.cmpwi(R_S4, 0);
		let no_low_sticky = self.em.beq_placeholder();
		self.em.ori(R_S0, R_S0, 1);
		self.em.patch_here(no_low_sticky);
		self.em.srwi(R_S2, R_S3, 8);
		self.em.cmpwi(R_S0, 0x80);
		let round_down_lt = self.em.blt_placeholder();
		let round_up_gt = self.em.bne_placeholder();
		self.em.andi_dot(R_ZERO, R_S2, 1);
		let round_down_even = self.em.beq_placeholder();

		self.em.patch_here(round_up_gt);
		self.em.addi(R_S2, R_S2, 1);
		self.em.addi(R_S9, R_S9, -1);
		self.em.slwi(R_S9, R_S9, 23);
		self.em.add(R_S3, R_S9, R_S2);
		self.em.srwi(R_S0, R_S3, 23);
		self.em.cmplwi(R_S0, 255);
		let overflow = self.em.bge_placeholder();
		self.em.rlwimi(R_S3, R_S7, 16, 0, 0);
		self.em.ori(R_S6, R_S6, SW_PE | SW_C1);
		let round_up_ready = self.em.b_placeholder();

		self.em.patch_here(round_down_lt);
		self.em.patch_here(round_down_even);
		self.em.rlwinm(R_S3, R_S2, 0, 9, 31);
		self.em.rlwimi(R_S3, R_S9, 23, 1, 8);
		self.em.rlwimi(R_S3, R_S7, 16, 0, 0);
		self.em.ori(R_S6, R_S6, SW_PE);
		let round_down_ready = self.em.b_placeholder();

		self.em.patch_here(is_zero);
		self.em.rlwinm(R_S3, R_S7, 16, 0, 0);

		self.em.patch_here(exact_ready);
		self.em.patch_here(round_up_ready);
		self.em.patch_here(round_down_ready);
		let aligned = self.is_linear_addr_aligned(i, Width::B32);
		self.emit_linear_addr(i, R_S2, R_S7);
		self.emit_store_mem(ip, R_S2, Width::B32, R_S3, aligned);
		self.em.sth(R_S6, R_CPU, SW);
		if i.mnemonic() == Mnemonic::Fstp {
			self.x87_pop();
		}
		self.emit_guest_address(R_S4, ip);
		self.x87_finish_memory();
		let resume = self.em.len();
		self.live_cr = 0;
		self.x87_slow.push(X87Slow {
			branches: alloc::vec![not_valid, unnormal, out_of_range, non_rn, overflow],
			resume,
			kind: X87SlowKind::Store {
				load: None,
				store: *i,
				aligned_gprs: self.aligned_gprs,
			},
		});
	}

	/// Inline `FST`/`FSTP m64` for zeros and exact 53-bit finite normals.
	fn emit_fst_m64(&mut self, i: &Instruction) {
		let ip = i.ip32();
		self.em.lbz(R_S1, R_CPU, TOP);
		self.em.add(R_S5, R_CPU, R_S1);
		self.em.lbz(R_S0, R_S5, TAGS);
		self.em.slwi(R_S5, R_S1, 4);
		self.em.add(R_S5, R_CPU, R_S5);
		self.em.lhz(R_S7, R_S5, FPU + 8);
		self.em.lhz(R_S6, R_CPU, SW);
		self.em.andi_dot(R_S6, R_S6, !SW_C1);

		self.em.cmpwi(R_S0, TAG_ZERO as i16);
		let is_zero = self.em.beq_placeholder();
		self.em.cmpwi(R_S0, TAG_VALID as i16);
		let not_valid = self.em.bne_placeholder();

		self.em.lwz(R_S0, R_S5, FPU + 4);
		self.em.lwz(R_S4, R_S5, FPU);
		self.em.cmpwi(R_S0, 0);
		let unnormal = self.em.bge_placeholder();
		self.em.andi_dot(R_ZERO, R_S4, 0x7FF);
		let inexact = self.em.bne_placeholder();
		self.em.andi_dot(R_S1, R_S7, 0x7FFF);
		self.em.addi(R_S1, R_S1, -(16383 - 1023));
		self.em.addi(R_S2, R_S1, -1);
		self.em.cmplwi(R_S2, 0x7FD);
		let out_of_range = self.em.bgt_placeholder();

		self.em.srwi(R_S3, R_S4, 11);
		self.em.rlwimi(R_S3, R_S0, 21, 0, 10);
		self.em.rlwinm(R_S5, R_S0, 21, 12, 31);
		self.em.rlwimi(R_S5, R_S1, 20, 1, 11);
		self.em.rlwimi(R_S5, R_S7, 16, 0, 0);
		let normal_ready = self.em.b_placeholder();

		self.em.patch_here(is_zero);
		self.em.li(R_S3, 0);
		self.em.rlwinm(R_S5, R_S7, 16, 0, 0);

		self.em.patch_here(normal_ready);
		let aligned = self.is_linear_addr_aligned(i, Width::B32);
		self.emit_linear_addr(i, R_S2, R_S7);
		self.emit_store_mem(ip, R_S2, Width::B32, R_S3, aligned);
		self.em.addi(R_S7, R_S2, 4);
		self.emit_store_mem(ip, R_S7, Width::B32, R_S5, aligned);
		self.em.sth(R_S6, R_CPU, SW);
		if i.mnemonic() == Mnemonic::Fstp {
			self.x87_pop();
		}
		self.emit_guest_address(R_S4, ip);
		self.x87_finish_memory();
		let resume = self.em.len();
		self.live_cr = 0;
		self.x87_slow.push(X87Slow {
			branches: alloc::vec![not_valid, unnormal, inexact, out_of_range],
			resume,
			kind: X87SlowKind::Store {
				load: None,
				store: *i,
				aligned_gprs: self.aligned_gprs,
			},
		});
	}
}

impl<T: BlockTarget> BlockCompiler<'_, T> {
	// Keep the freshly loaded float in f0 for a second operation. Commit
	// FLD first: the second load may fault or straddle two guest pages.
	pub(super) fn try_fld_arithmetic(&mut self, load: &Instruction, next: &Instruction) -> bool {
		let m = next.mnemonic();
		if load.memory_size() != MemorySize::Float32
			|| next.memory_size() != MemorySize::Float32
			|| !matches!(
				m,
				Mnemonic::Fadd | Mnemonic::Fsub | Mnemonic::Fsubr | Mnemonic::Fmul
			) {
			return false;
		}
		self.emit_fld_m32(load, true);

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
		let mut guards = alloc::vec![slow_first, special, denormal];
		// Products of two binary32 normals have at most 48 significant
		// bits. For sums allow 24 + exponent gap + one carry bit.
		self.em.lhz(R_S0, R_CPU, CW);
		self.em.andi_dot(R_S0, R_S0, 0x200);
		guards.push(self.em.beq_placeholder());
		if m != Mnemonic::Fmul {
			self.em.sub(R_S1, R_S6, R_S7);
			self.em.addi(R_S1, R_S1, 28);
			self.em.cmplwi(R_S1, 56);
			guards.push(self.em.bgt_placeholder());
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
		guards.push(self.em.beq_placeholder());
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
		self.x87_finish_memory();
		let resume = self.em.len();
		self.live_cr = 0;
		self.x87_slow.push(X87Slow {
			branches: guards,
			resume,
			kind: X87SlowKind::Call {
				instr: *next,
				mark_pair_slow: false,
			},
		});
		true
	}
}
