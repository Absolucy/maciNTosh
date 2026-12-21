// SPDX-License-Identifier: GPL-2.0-only

use crate::cpu::{
	CpuState, Memory,
	flags::{AF, CF, OF, PF, SF, ZF},
};
use iced_x86::{Code, Instruction, Mnemonic, OpKind, Register};
use rustc_apfloat::{
	Float, FloatConvert, Round, Status,
	ieee::{Double, Single},
};

pub const MXCSR_DEFAULT: u32 = 0x1F80;

#[inline]
fn is_xmm(reg: Register) -> bool {
	(reg as u32) >= (Register::XMM0 as u32) && (reg as u32) <= (Register::XMM7 as u32)
}

#[inline]
fn is_mm(reg: Register) -> bool {
	(reg as u32) >= (Register::MM0 as u32) && (reg as u32) <= (Register::MM7 as u32)
}

#[inline]
fn xmm_idx(reg: Register) -> usize {
	(reg as u32 - Register::XMM0 as u32) as usize
}

#[inline]
fn mm_idx(reg: Register) -> usize {
	(reg as u32 - Register::MM0 as u32) as usize
}

#[inline]
fn mxcsr_round(mxcsr: u32) -> Round {
	match (mxcsr >> 13) & 3 {
		0 => Round::NearestTiesToEven,
		1 => Round::TowardNegative,
		2 => Round::TowardPositive,
		_ => Round::TowardZero,
	}
}

#[inline]
fn sse_f32_binop(a_bits: u32, b_bits: u32, op: FpOp, round: Round) -> u32 {
	let a = f32::from_bits(a_bits);
	let b = f32::from_bits(b_bits);
	match op {
		FpOp::Min => {
			if a < b {
				a_bits
			} else {
				b_bits
			}
		}
		FpOp::Max => {
			if a > b {
				a_bits
			} else {
				b_bits
			}
		}
		_ if round == Round::NearestTiesToEven => {
			let r = match op {
				FpOp::Add => a + b,
				FpOp::Sub => a - b,
				FpOp::Mul => a * b,
				FpOp::Div => a / b,
				FpOp::Min | FpOp::Max => unreachable!(),
			};
			r.to_bits()
		}
		_ => {
			let fa = Single::from_bits(u128::from(a_bits));
			let fb = Single::from_bits(u128::from(b_bits));
			let res = match op {
				FpOp::Add => fa.add_r(fb, round),
				FpOp::Sub => fa.sub_r(fb, round),
				FpOp::Mul => fa.mul_r(fb, round),
				FpOp::Div => fa.div_r(fb, round),
				FpOp::Min | FpOp::Max => unreachable!(),
			};
			res.value.to_bits() as u32
		}
	}
}

#[inline]
fn sse_f64_binop(a_bits: u64, b_bits: u64, op: FpOp, round: Round) -> u64 {
	let a = f64::from_bits(a_bits);
	let b = f64::from_bits(b_bits);
	match op {
		FpOp::Min => {
			if a < b {
				a_bits
			} else {
				b_bits
			}
		}
		FpOp::Max => {
			if a > b {
				a_bits
			} else {
				b_bits
			}
		}
		_ if round == Round::NearestTiesToEven => {
			let r = match op {
				FpOp::Add => a + b,
				FpOp::Sub => a - b,
				FpOp::Mul => a * b,
				FpOp::Div => a / b,
				FpOp::Min | FpOp::Max => unreachable!(),
			};
			r.to_bits()
		}
		_ => {
			let fa = Double::from_bits(u128::from(a_bits));
			let fb = Double::from_bits(u128::from(b_bits));
			let res = match op {
				FpOp::Add => fa.add_r(fb, round),
				FpOp::Sub => fa.sub_r(fb, round),
				FpOp::Mul => fa.mul_r(fb, round),
				FpOp::Div => fa.div_r(fb, round),
				FpOp::Min | FpOp::Max => unreachable!(),
			};
			res.value.to_bits() as u64
		}
	}
}

#[inline]
fn sse_cmp_f32(a_bits: u32, b_bits: u32, imm: u8) -> u32 {
	let a = f32::from_bits(a_bits);
	let b = f32::from_bits(b_bits);
	let ord = a.partial_cmp(&b);
	let hit = match imm & 7 {
		0 => ord == Some(core::cmp::Ordering::Equal),
		1 => ord == Some(core::cmp::Ordering::Less),
		2 => matches!(
			ord,
			Some(core::cmp::Ordering::Less | core::cmp::Ordering::Equal)
		),
		3 => ord.is_none(),
		4 => ord != Some(core::cmp::Ordering::Equal),
		5 => ord != Some(core::cmp::Ordering::Less),
		6 => !matches!(
			ord,
			Some(core::cmp::Ordering::Less | core::cmp::Ordering::Equal)
		),
		_ => ord.is_some(),
	};
	if hit { u32::MAX } else { 0 }
}

#[inline]
fn sse_cmp_f64(a_bits: u64, b_bits: u64, imm: u8) -> u64 {
	let a = f64::from_bits(a_bits);
	let b = f64::from_bits(b_bits);
	let ord = a.partial_cmp(&b);
	let hit = match imm & 7 {
		0 => ord == Some(core::cmp::Ordering::Equal),
		1 => ord == Some(core::cmp::Ordering::Less),
		2 => matches!(
			ord,
			Some(core::cmp::Ordering::Less | core::cmp::Ordering::Equal)
		),
		3 => ord.is_none(),
		4 => ord != Some(core::cmp::Ordering::Equal),
		5 => ord != Some(core::cmp::Ordering::Less),
		6 => !matches!(
			ord,
			Some(core::cmp::Ordering::Less | core::cmp::Ordering::Equal)
		),
		_ => ord.is_some(),
	};
	if hit { u64::MAX } else { 0 }
}

#[inline]
fn f32_to_i32_sse(bits: u32, round: Round) -> i32 {
	let f = Single::from_bits(u128::from(bits));
	if !f.is_finite() {
		return i32::MIN;
	}
	let mut exact = true;
	let r = f.to_i128_r(32, round, &mut exact);
	if r.status.contains(Status::INVALID_OP) {
		i32::MIN
	} else {
		r.value as i32
	}
}

#[inline]
fn f64_to_i32_sse(bits: u64, round: Round) -> i32 {
	let f = Double::from_bits(u128::from(bits));
	if !f.is_finite() {
		return i32::MIN;
	}
	let mut exact = true;
	let r = f.to_i128_r(32, round, &mut exact);
	if r.status.contains(Status::INVALID_OP) {
		i32::MIN
	} else {
		r.value as i32
	}
}

#[inline]
fn i32_to_f32_sse(v: i32, round: Round) -> u32 {
	if round == Round::NearestTiesToEven {
		(v as f32).to_bits()
	} else {
		Single::from_i128_r(i128::from(v), round).value.to_bits() as u32
	}
}

#[inline]
fn f32_to_f64_sse(bits: u32) -> u64 {
	let mut loses = false;
	let r: rustc_apfloat::StatusAnd<Double> =
		Single::from_bits(u128::from(bits)).convert(&mut loses);
	r.value.to_bits() as u64
}

#[inline]
fn f64_to_f32_sse(bits: u64, round: Round) -> u32 {
	let mut loses = false;
	let r: rustc_apfloat::StatusAnd<Single> =
		Double::from_bits(u128::from(bits)).convert_r(round, &mut loses);
	r.value.to_bits() as u32
}

#[inline]
fn lanes_u32(v: u128) -> [u32; 4] {
	[
		v as u32,
		(v >> 32) as u32,
		(v >> 64) as u32,
		(v >> 96) as u32,
	]
}

#[inline]
fn pack_u32(l: [u32; 4]) -> u128 {
	u128::from(l[0])
		| (u128::from(l[1]) << 32)
		| (u128::from(l[2]) << 64)
		| (u128::from(l[3]) << 96)
}

#[inline]
fn lanes_u64(v: u128) -> [u64; 2] {
	[v as u64, (v >> 64) as u64]
}

#[inline]
fn pack_u64(l: [u64; 2]) -> u128 {
	u128::from(l[0]) | (u128::from(l[1]) << 64)
}

#[inline]
fn map_u8(a: u128, b: u128, n: usize, f: impl Fn(u8, u8) -> u8) -> u128 {
	let ab = a.to_le_bytes();
	let bb = b.to_le_bytes();
	let mut out = [0u8; 16];
	for i in 0..n {
		out[i] = f(ab[i], bb[i]);
	}
	u128::from_le_bytes(out)
}

#[inline]
fn map_u16(a: u128, b: u128, n: usize, f: impl Fn(u16, u16) -> u16) -> u128 {
	let ab = a.to_le_bytes();
	let bb = b.to_le_bytes();
	let mut out = [0u8; 16];
	for i in 0..n {
		let av = u16::from_le_bytes([ab[2 * i], ab[2 * i + 1]]);
		let bv = u16::from_le_bytes([bb[2 * i], bb[2 * i + 1]]);
		out[2 * i..2 * i + 2].copy_from_slice(&f(av, bv).to_le_bytes());
	}
	u128::from_le_bytes(out)
}

#[inline]
fn map_u32(a: u128, b: u128, n: usize, f: impl Fn(u32, u32) -> u32) -> u128 {
	let al = lanes_u32(a);
	let bl = lanes_u32(b);
	let mut out = [0u32; 4];
	for i in 0..n {
		out[i] = f(al[i], bl[i]);
	}
	pack_u32(out)
}

#[inline]
fn map_u64(a: u128, b: u128, n: usize, f: impl Fn(u64, u64) -> u64) -> u128 {
	let al = lanes_u64(a);
	let bl = lanes_u64(b);
	let mut out = [0u64; 2];
	for i in 0..n {
		out[i] = f(al[i], bl[i]);
	}
	pack_u64(out)
}

#[derive(Clone, Copy)]
enum FpOp {
	Add,
	Sub,
	Mul,
	Div,
	Min,
	Max,
}

impl CpuState {
	fn read_xmm_op<M: Memory>(&self, instr: &Instruction, idx: u32, mem: &M) -> u128 {
		match instr.op_kind(idx) {
			OpKind::Register => self.xmm[xmm_idx(instr.op_register(idx))],
			OpKind::Memory => mem.read_u128(self.linear_addr(instr)),
			_ => 0,
		}
	}

	fn read_mm_op<M: Memory>(&self, instr: &Instruction, idx: u32, mem: &M) -> u64 {
		match instr.op_kind(idx) {
			OpKind::Register => self.fpu.read_mm(mm_idx(instr.op_register(idx))),
			OpKind::Memory => mem.read_u64(self.linear_addr(instr)),
			_ => 0,
		}
	}

	fn read_vec_pair<M: Memory>(&self, instr: &Instruction, mem: &M) -> (bool, u128, u128) {
		let dst_reg = instr.op0_register();
		if is_xmm(dst_reg) {
			let a = self.xmm[xmm_idx(dst_reg)];
			let b = self.read_xmm_op(instr, 1, mem);
			(true, a, b)
		} else {
			let a = u128::from(self.fpu.read_mm(mm_idx(dst_reg)));
			let b = u128::from(self.read_mm_op(instr, 1, mem));
			(false, a, b)
		}
	}

	fn write_vec_dst(&mut self, instr: &Instruction, is_128: bool, val: u128) {
		let dst_reg = instr.op0_register();
		if is_128 {
			self.xmm[xmm_idx(dst_reg)] = val;
		} else {
			self.fpu.write_mm(mm_idx(dst_reg), val as u64);
		}
	}

	fn read_shift_count<M: Memory>(&self, instr: &Instruction, is_128: bool, mem: &M) -> u64 {
		match instr.op1_kind() {
			OpKind::Immediate8 => u64::from(instr.immediate8()),
			OpKind::Register => {
				let r = instr.op1_register();
				if is_xmm(r) {
					self.xmm[xmm_idx(r)] as u64
				} else {
					self.fpu.read_mm(mm_idx(r))
				}
			}
			OpKind::Memory => {
				let addr = self.linear_addr(instr);
				if is_128 {
					let lo = mem.read_u64(addr);
					let hi = mem.read_u64(addr.wrapping_add(8));
					if hi != 0 { u64::MAX } else { lo }
				} else {
					mem.read_u64(addr)
				}
			}
			_ => 0,
		}
	}

	pub(crate) fn exec_simd<M: Memory>(&mut self, instr: &Instruction, mem: &mut M) -> bool {
		let m = instr.mnemonic();
		let next_eip = instr.next_ip32();
		let round = mxcsr_round(self.mxcsr);

		match m {
			// Cache / fence / MXCSR / MMX control
			Mnemonic::Emms => {
				self.fpu.emms();
			}
			Mnemonic::Sfence
			| Mnemonic::Lfence
			| Mnemonic::Mfence
			| Mnemonic::Clflush
			| Mnemonic::Prefetchnta
			| Mnemonic::Prefetcht0
			| Mnemonic::Prefetcht1
			| Mnemonic::Prefetcht2 => {}
			Mnemonic::Ldmxcsr => {
				let addr = self.linear_addr(instr);
				self.mxcsr = mem.read_u32(addr) & 0xFFFF;
			}
			Mnemonic::Stmxcsr => {
				let addr = self.linear_addr(instr);
				mem.write_u32(addr, self.mxcsr);
			}

			// Data movement: integer/MMX/SSE2
			Mnemonic::Movd => {
				if instr.op0_kind() == OpKind::Register && is_xmm(instr.op0_register()) {
					let v = self.read_op(instr, 1, mem);
					self.xmm[xmm_idx(instr.op0_register())] = u128::from(v);
				} else if instr.op0_kind() == OpKind::Register && is_mm(instr.op0_register()) {
					let v = self.read_op(instr, 1, mem);
					self.fpu
						.write_mm(mm_idx(instr.op0_register()), u64::from(v));
				} else {
					let src = instr.op1_register();
					let v = if is_xmm(src) {
						self.xmm[xmm_idx(src)] as u32
					} else {
						self.fpu.read_mm(mm_idx(src)) as u32
					};
					self.write_op(instr, 0, v, mem);
				}
			}
			Mnemonic::Movq | Mnemonic::Movntq => {
				if instr.op0_kind() == OpKind::Memory {
					let src = instr.op1_register();
					let v = if is_xmm(src) {
						self.xmm[xmm_idx(src)] as u64
					} else {
						self.fpu.read_mm(mm_idx(src))
					};
					mem.write_u64(self.linear_addr(instr), v);
				} else {
					let dst = instr.op0_register();
					let v = match instr.op1_kind() {
						OpKind::Memory => mem.read_u64(self.linear_addr(instr)),
						OpKind::Register => {
							let s = instr.op1_register();
							if is_xmm(s) {
								self.xmm[xmm_idx(s)] as u64
							} else {
								self.fpu.read_mm(mm_idx(s))
							}
						}
						_ => 0,
					};
					if is_xmm(dst) {
						self.xmm[xmm_idx(dst)] = u128::from(v);
					} else {
						self.fpu.write_mm(mm_idx(dst), v);
					}
				}
			}
			Mnemonic::Movq2dq => {
				let v = self.fpu.read_mm(mm_idx(instr.op1_register()));
				self.xmm[xmm_idx(instr.op0_register())] = u128::from(v);
			}
			Mnemonic::Movdq2q => {
				let v = self.xmm[xmm_idx(instr.op1_register())] as u64;
				self.fpu.write_mm(mm_idx(instr.op0_register()), v);
			}
			Mnemonic::Movnti => {
				let v = self.read_op(instr, 1, mem);
				mem.write_u32(self.linear_addr(instr), v);
			}
			Mnemonic::Movdqa
			| Mnemonic::Movdqu
			| Mnemonic::Movntdq
			| Mnemonic::Movaps
			| Mnemonic::Movups
			| Mnemonic::Movntps
			| Mnemonic::Movapd
			| Mnemonic::Movupd
			| Mnemonic::Movntpd => {
				if instr.op0_kind() == OpKind::Memory {
					let v = self.xmm[xmm_idx(instr.op1_register())];
					mem.write_u128(self.linear_addr(instr), v);
				} else {
					let v = self.read_xmm_op(instr, 1, mem);
					self.xmm[xmm_idx(instr.op0_register())] = v;
				}
			}
			Mnemonic::Movss => {
				if instr.op0_kind() == OpKind::Memory {
					let v = self.xmm[xmm_idx(instr.op1_register())] as u32;
					mem.write_u32(self.linear_addr(instr), v);
				} else {
					let dst = xmm_idx(instr.op0_register());
					if instr.op1_kind() == OpKind::Memory {
						let v = mem.read_u32(self.linear_addr(instr));
						self.xmm[dst] = u128::from(v);
					} else {
						let src = self.xmm[xmm_idx(instr.op1_register())] as u32;
						self.xmm[dst] = (self.xmm[dst] & !0xFFFF_FFFFu128) | u128::from(src);
					}
				}
			}
			Mnemonic::Movsd if instr.code() != Code::Movsd_m32_m32 => {
				if instr.op0_kind() == OpKind::Memory {
					let v = self.xmm[xmm_idx(instr.op1_register())] as u64;
					mem.write_u64(self.linear_addr(instr), v);
				} else {
					let dst = xmm_idx(instr.op0_register());
					if instr.op1_kind() == OpKind::Memory {
						let v = mem.read_u64(self.linear_addr(instr));
						self.xmm[dst] = u128::from(v);
					} else {
						let src = self.xmm[xmm_idx(instr.op1_register())] as u64;
						self.xmm[dst] = (self.xmm[dst] & !u128::from(u64::MAX)) | u128::from(src);
					}
				}
			}
			Mnemonic::Movlps | Mnemonic::Movlpd => {
				if instr.op0_kind() == OpKind::Memory {
					let v = self.xmm[xmm_idx(instr.op1_register())] as u64;
					mem.write_u64(self.linear_addr(instr), v);
				} else {
					let dst = xmm_idx(instr.op0_register());
					let v = mem.read_u64(self.linear_addr(instr));
					self.xmm[dst] = (self.xmm[dst] & !u128::from(u64::MAX)) | u128::from(v);
				}
			}
			Mnemonic::Movhps | Mnemonic::Movhpd => {
				if instr.op0_kind() == OpKind::Memory {
					let v = (self.xmm[xmm_idx(instr.op1_register())] >> 64) as u64;
					mem.write_u64(self.linear_addr(instr), v);
				} else {
					let dst = xmm_idx(instr.op0_register());
					let v = mem.read_u64(self.linear_addr(instr));
					self.xmm[dst] = (self.xmm[dst] & u128::from(u64::MAX)) | (u128::from(v) << 64);
				}
			}
			Mnemonic::Movlhps => {
				let dst = xmm_idx(instr.op0_register());
				let src = self.xmm[xmm_idx(instr.op1_register())] as u64;
				self.xmm[dst] = (self.xmm[dst] & u128::from(u64::MAX)) | (u128::from(src) << 64);
			}
			Mnemonic::Movhlps => {
				let dst = xmm_idx(instr.op0_register());
				let src = (self.xmm[xmm_idx(instr.op1_register())] >> 64) as u64;
				self.xmm[dst] = (self.xmm[dst] & !u128::from(u64::MAX)) | u128::from(src);
			}
			Mnemonic::Movmskps => {
				let l = lanes_u32(self.xmm[xmm_idx(instr.op1_register())]);
				let mut mask = 0u32;
				for (i, &w) in l.iter().enumerate() {
					if (w & 0x8000_0000) != 0 {
						mask |= 1 << i;
					}
				}
				self.write_op(instr, 0, mask, mem);
			}
			Mnemonic::Movmskpd => {
				let l = lanes_u64(self.xmm[xmm_idx(instr.op1_register())]);
				let mask = u32::from((l[0] >> 63) as u8) | (u32::from((l[1] >> 63) as u8) << 1);
				self.write_op(instr, 0, mask, mem);
			}
			Mnemonic::Pmovmskb => {
				let src = instr.op1_register();
				let (bytes, n) = if is_xmm(src) {
					(self.xmm[xmm_idx(src)].to_le_bytes(), 16)
				} else {
					(u128::from(self.fpu.read_mm(mm_idx(src))).to_le_bytes(), 8)
				};
				let mut mask = 0u32;
				for (i, &b) in bytes[..n].iter().enumerate() {
					if (b & 0x80) != 0 {
						mask |= 1 << i;
					}
				}
				self.write_op(instr, 0, mask, mem);
			}
			Mnemonic::Maskmovq => {
				let src = self.fpu.read_mm(mm_idx(instr.op0_register())).to_le_bytes();
				let mask = self.fpu.read_mm(mm_idx(instr.op1_register())).to_le_bytes();
				let base = self
					.seg_base(instr.memory_segment())
					.wrapping_add(self.regs[crate::cpu::REG_EDI]);
				for i in 0..8 {
					if (mask[i] & 0x80) != 0 {
						mem.write_u8(base.wrapping_add(i as u32), src[i]);
					}
				}
			}
			Mnemonic::Maskmovdqu => {
				let src = self.xmm[xmm_idx(instr.op0_register())].to_le_bytes();
				let mask = self.xmm[xmm_idx(instr.op1_register())].to_le_bytes();
				let base = self
					.seg_base(instr.memory_segment())
					.wrapping_add(self.regs[crate::cpu::REG_EDI]);
				for i in 0..16 {
					if (mask[i] & 0x80) != 0 {
						mem.write_u8(base.wrapping_add(i as u32), src[i]);
					}
				}
			}

			// SSE/SSE2 floating-point bitwise
			Mnemonic::Andps | Mnemonic::Andpd => {
				let dst = xmm_idx(instr.op0_register());
				self.xmm[dst] &= self.read_xmm_op(instr, 1, mem);
			}
			Mnemonic::Andnps | Mnemonic::Andnpd => {
				let dst = xmm_idx(instr.op0_register());
				self.xmm[dst] = (!self.xmm[dst]) & self.read_xmm_op(instr, 1, mem);
			}
			Mnemonic::Orps | Mnemonic::Orpd => {
				let dst = xmm_idx(instr.op0_register());
				self.xmm[dst] |= self.read_xmm_op(instr, 1, mem);
			}
			Mnemonic::Xorps | Mnemonic::Xorpd => {
				let dst = xmm_idx(instr.op0_register());
				self.xmm[dst] ^= self.read_xmm_op(instr, 1, mem);
			}

			// SSE/SSE2 scalar & packed FP arithmetic
			Mnemonic::Addss
			| Mnemonic::Subss
			| Mnemonic::Mulss
			| Mnemonic::Divss
			| Mnemonic::Minss
			| Mnemonic::Maxss => {
				let op = match m {
					Mnemonic::Addss => FpOp::Add,
					Mnemonic::Subss => FpOp::Sub,
					Mnemonic::Mulss => FpOp::Mul,
					Mnemonic::Divss => FpOp::Div,
					Mnemonic::Minss => FpOp::Min,
					Mnemonic::Maxss => FpOp::Max,
					_ => unreachable!(),
				};
				let dst = xmm_idx(instr.op0_register());
				let b = if instr.op1_kind() == OpKind::Memory {
					mem.read_u32(self.linear_addr(instr))
				} else {
					self.xmm[xmm_idx(instr.op1_register())] as u32
				};
				let res = sse_f32_binop(self.xmm[dst] as u32, b, op, round);
				self.xmm[dst] = (self.xmm[dst] & !0xFFFF_FFFFu128) | u128::from(res);
			}
			Mnemonic::Addps
			| Mnemonic::Subps
			| Mnemonic::Mulps
			| Mnemonic::Divps
			| Mnemonic::Minps
			| Mnemonic::Maxps => {
				let op = match m {
					Mnemonic::Addps => FpOp::Add,
					Mnemonic::Subps => FpOp::Sub,
					Mnemonic::Mulps => FpOp::Mul,
					Mnemonic::Divps => FpOp::Div,
					Mnemonic::Minps => FpOp::Min,
					Mnemonic::Maxps => FpOp::Max,
					_ => unreachable!(),
				};
				let dst = xmm_idx(instr.op0_register());
				let al = lanes_u32(self.xmm[dst]);
				let bl = lanes_u32(self.read_xmm_op(instr, 1, mem));
				let mut out = [0u32; 4];
				for i in 0..4 {
					out[i] = sse_f32_binop(al[i], bl[i], op, round);
				}
				self.xmm[dst] = pack_u32(out);
			}
			Mnemonic::Addsd
			| Mnemonic::Subsd
			| Mnemonic::Mulsd
			| Mnemonic::Divsd
			| Mnemonic::Minsd
			| Mnemonic::Maxsd => {
				let op = match m {
					Mnemonic::Addsd => FpOp::Add,
					Mnemonic::Subsd => FpOp::Sub,
					Mnemonic::Mulsd => FpOp::Mul,
					Mnemonic::Divsd => FpOp::Div,
					Mnemonic::Minsd => FpOp::Min,
					Mnemonic::Maxsd => FpOp::Max,
					_ => unreachable!(),
				};
				let dst = xmm_idx(instr.op0_register());
				let b = if instr.op1_kind() == OpKind::Memory {
					mem.read_u64(self.linear_addr(instr))
				} else {
					self.xmm[xmm_idx(instr.op1_register())] as u64
				};
				let res = sse_f64_binop(self.xmm[dst] as u64, b, op, round);
				self.xmm[dst] = (self.xmm[dst] & !u128::from(u64::MAX)) | u128::from(res);
			}
			Mnemonic::Addpd
			| Mnemonic::Subpd
			| Mnemonic::Mulpd
			| Mnemonic::Divpd
			| Mnemonic::Minpd
			| Mnemonic::Maxpd => {
				let op = match m {
					Mnemonic::Addpd => FpOp::Add,
					Mnemonic::Subpd => FpOp::Sub,
					Mnemonic::Mulpd => FpOp::Mul,
					Mnemonic::Divpd => FpOp::Div,
					Mnemonic::Minpd => FpOp::Min,
					Mnemonic::Maxpd => FpOp::Max,
					_ => unreachable!(),
				};
				let dst = xmm_idx(instr.op0_register());
				let al = lanes_u64(self.xmm[dst]);
				let bl = lanes_u64(self.read_xmm_op(instr, 1, mem));
				let out = [
					sse_f64_binop(al[0], bl[0], op, round),
					sse_f64_binop(al[1], bl[1], op, round),
				];
				self.xmm[dst] = pack_u64(out);
			}
			Mnemonic::Sqrtss | Mnemonic::Rcpss | Mnemonic::Rsqrtss => {
				let dst = xmm_idx(instr.op0_register());
				let b_bits = if instr.op1_kind() == OpKind::Memory {
					mem.read_u32(self.linear_addr(instr))
				} else {
					self.xmm[xmm_idx(instr.op1_register())] as u32
				};
				let b = f32::from_bits(b_bits);
				let res = match m {
					Mnemonic::Sqrtss => libm::sqrtf(b),
					Mnemonic::Rcpss => 1.0f32 / b,
					Mnemonic::Rsqrtss => 1.0f32 / libm::sqrtf(b),
					_ => unreachable!(),
				};
				self.xmm[dst] = (self.xmm[dst] & !0xFFFF_FFFFu128) | u128::from(res.to_bits());
			}
			Mnemonic::Sqrtps | Mnemonic::Rcpps | Mnemonic::Rsqrtps => {
				let dst = xmm_idx(instr.op0_register());
				let bl = lanes_u32(self.read_xmm_op(instr, 1, mem));
				let mut out = [0u32; 4];
				for i in 0..4 {
					let b = f32::from_bits(bl[i]);
					let r = match m {
						Mnemonic::Sqrtps => libm::sqrtf(b),
						Mnemonic::Rcpps => 1.0f32 / b,
						Mnemonic::Rsqrtps => 1.0f32 / libm::sqrtf(b),
						_ => unreachable!(),
					};
					out[i] = r.to_bits();
				}
				self.xmm[dst] = pack_u32(out);
			}
			Mnemonic::Sqrtsd => {
				let dst = xmm_idx(instr.op0_register());
				let b_bits = if instr.op1_kind() == OpKind::Memory {
					mem.read_u64(self.linear_addr(instr))
				} else {
					self.xmm[xmm_idx(instr.op1_register())] as u64
				};
				let r = libm::sqrt(f64::from_bits(b_bits)).to_bits();
				self.xmm[dst] = (self.xmm[dst] & !u128::from(u64::MAX)) | u128::from(r);
			}
			Mnemonic::Sqrtpd => {
				let dst = xmm_idx(instr.op0_register());
				let bl = lanes_u64(self.read_xmm_op(instr, 1, mem));
				let out = [
					libm::sqrt(f64::from_bits(bl[0])).to_bits(),
					libm::sqrt(f64::from_bits(bl[1])).to_bits(),
				];
				self.xmm[dst] = pack_u64(out);
			}

			// SSE/SSE2 comparisons
			Mnemonic::Cmpss => {
				let dst = xmm_idx(instr.op0_register());
				let b = if instr.op1_kind() == OpKind::Memory {
					mem.read_u32(self.linear_addr(instr))
				} else {
					self.xmm[xmm_idx(instr.op1_register())] as u32
				};
				let mask = sse_cmp_f32(self.xmm[dst] as u32, b, instr.immediate8());
				self.xmm[dst] = (self.xmm[dst] & !0xFFFF_FFFFu128) | u128::from(mask);
			}
			Mnemonic::Cmpps => {
				let dst = xmm_idx(instr.op0_register());
				let al = lanes_u32(self.xmm[dst]);
				let bl = lanes_u32(self.read_xmm_op(instr, 1, mem));
				let imm = instr.immediate8();
				let mut out = [0u32; 4];
				for i in 0..4 {
					out[i] = sse_cmp_f32(al[i], bl[i], imm);
				}
				self.xmm[dst] = pack_u32(out);
			}
			Mnemonic::Cmpsd if instr.code() != Code::Cmpsd_m32_m32 => {
				let dst = xmm_idx(instr.op0_register());
				let b = if instr.op1_kind() == OpKind::Memory {
					mem.read_u64(self.linear_addr(instr))
				} else {
					self.xmm[xmm_idx(instr.op1_register())] as u64
				};
				let mask = sse_cmp_f64(self.xmm[dst] as u64, b, instr.immediate8());
				self.xmm[dst] = (self.xmm[dst] & !u128::from(u64::MAX)) | u128::from(mask);
			}
			Mnemonic::Cmppd => {
				let dst = xmm_idx(instr.op0_register());
				let al = lanes_u64(self.xmm[dst]);
				let bl = lanes_u64(self.read_xmm_op(instr, 1, mem));
				let imm = instr.immediate8();
				let out = [
					sse_cmp_f64(al[0], bl[0], imm),
					sse_cmp_f64(al[1], bl[1], imm),
				];
				self.xmm[dst] = pack_u64(out);
			}
			Mnemonic::Comiss | Mnemonic::Ucomiss => {
				let a = f32::from_bits(self.xmm[xmm_idx(instr.op0_register())] as u32);
				let b_bits = if instr.op1_kind() == OpKind::Memory {
					mem.read_u32(self.linear_addr(instr))
				} else {
					self.xmm[xmm_idx(instr.op1_register())] as u32
				};
				let b = f32::from_bits(b_bits);
				self.set_comi_flags(a.partial_cmp(&b));
			}
			Mnemonic::Comisd | Mnemonic::Ucomisd => {
				let a = f64::from_bits(self.xmm[xmm_idx(instr.op0_register())] as u64);
				let b_bits = if instr.op1_kind() == OpKind::Memory {
					mem.read_u64(self.linear_addr(instr))
				} else {
					self.xmm[xmm_idx(instr.op1_register())] as u64
				};
				let b = f64::from_bits(b_bits);
				self.set_comi_flags(a.partial_cmp(&b));
			}

			// Shuffles & unpacks (FP)
			Mnemonic::Shufps => {
				let dst = xmm_idx(instr.op0_register());
				let al = lanes_u32(self.xmm[dst]);
				let bl = lanes_u32(self.read_xmm_op(instr, 1, mem));
				let imm = instr.immediate8();
				let out = [
					al[(imm & 3) as usize],
					al[((imm >> 2) & 3) as usize],
					bl[((imm >> 4) & 3) as usize],
					bl[((imm >> 6) & 3) as usize],
				];
				self.xmm[dst] = pack_u32(out);
			}
			Mnemonic::Shufpd => {
				let dst = xmm_idx(instr.op0_register());
				let al = lanes_u64(self.xmm[dst]);
				let bl = lanes_u64(self.read_xmm_op(instr, 1, mem));
				let imm = instr.immediate8();
				let out = [al[(imm & 1) as usize], bl[((imm >> 1) & 1) as usize]];
				self.xmm[dst] = pack_u64(out);
			}
			Mnemonic::Unpcklps => {
				let dst = xmm_idx(instr.op0_register());
				let al = lanes_u32(self.xmm[dst]);
				let bl = lanes_u32(self.read_xmm_op(instr, 1, mem));
				self.xmm[dst] = pack_u32([al[0], bl[0], al[1], bl[1]]);
			}
			Mnemonic::Unpckhps => {
				let dst = xmm_idx(instr.op0_register());
				let al = lanes_u32(self.xmm[dst]);
				let bl = lanes_u32(self.read_xmm_op(instr, 1, mem));
				self.xmm[dst] = pack_u32([al[2], bl[2], al[3], bl[3]]);
			}
			Mnemonic::Unpcklpd => {
				let dst = xmm_idx(instr.op0_register());
				let al = lanes_u64(self.xmm[dst]);
				let bl = lanes_u64(self.read_xmm_op(instr, 1, mem));
				self.xmm[dst] = pack_u64([al[0], bl[0]]);
			}
			Mnemonic::Unpckhpd => {
				let dst = xmm_idx(instr.op0_register());
				let al = lanes_u64(self.xmm[dst]);
				let bl = lanes_u64(self.read_xmm_op(instr, 1, mem));
				self.xmm[dst] = pack_u64([al[1], bl[1]]);
			}

			// SSE/SSE2 conversions
			Mnemonic::Cvtsi2ss => {
				let dst = xmm_idx(instr.op0_register());
				let v = self.read_op(instr, 1, mem) as i32;
				let f = i32_to_f32_sse(v, round);
				self.xmm[dst] = (self.xmm[dst] & !0xFFFF_FFFFu128) | u128::from(f);
			}
			Mnemonic::Cvtsi2sd => {
				let dst = xmm_idx(instr.op0_register());
				let v = self.read_op(instr, 1, mem) as i32;
				let f = f64::from(v).to_bits();
				self.xmm[dst] = (self.xmm[dst] & !u128::from(u64::MAX)) | u128::from(f);
			}
			Mnemonic::Cvtss2si | Mnemonic::Cvttss2si => {
				let r = if m == Mnemonic::Cvttss2si {
					Round::TowardZero
				} else {
					round
				};
				let bits = if instr.op1_kind() == OpKind::Memory {
					mem.read_u32(self.linear_addr(instr))
				} else {
					self.xmm[xmm_idx(instr.op1_register())] as u32
				};
				self.write_op(instr, 0, f32_to_i32_sse(bits, r) as u32, mem);
			}
			Mnemonic::Cvtsd2si | Mnemonic::Cvttsd2si => {
				let r = if m == Mnemonic::Cvttsd2si {
					Round::TowardZero
				} else {
					round
				};
				let bits = if instr.op1_kind() == OpKind::Memory {
					mem.read_u64(self.linear_addr(instr))
				} else {
					self.xmm[xmm_idx(instr.op1_register())] as u64
				};
				self.write_op(instr, 0, f64_to_i32_sse(bits, r) as u32, mem);
			}
			Mnemonic::Cvtss2sd => {
				let dst = xmm_idx(instr.op0_register());
				let bits = if instr.op1_kind() == OpKind::Memory {
					mem.read_u32(self.linear_addr(instr))
				} else {
					self.xmm[xmm_idx(instr.op1_register())] as u32
				};
				let d = f32_to_f64_sse(bits);
				self.xmm[dst] = (self.xmm[dst] & !u128::from(u64::MAX)) | u128::from(d);
			}
			Mnemonic::Cvtsd2ss => {
				let dst = xmm_idx(instr.op0_register());
				let bits = if instr.op1_kind() == OpKind::Memory {
					mem.read_u64(self.linear_addr(instr))
				} else {
					self.xmm[xmm_idx(instr.op1_register())] as u64
				};
				let s = f64_to_f32_sse(bits, round);
				self.xmm[dst] = (self.xmm[dst] & !0xFFFF_FFFFu128) | u128::from(s);
			}
			Mnemonic::Cvtps2pd => {
				let dst = xmm_idx(instr.op0_register());
				let raw = if instr.op1_kind() == OpKind::Memory {
					u128::from(mem.read_u64(self.linear_addr(instr)))
				} else {
					self.xmm[xmm_idx(instr.op1_register())]
				};
				let l = lanes_u32(raw);
				self.xmm[dst] = pack_u64([f32_to_f64_sse(l[0]), f32_to_f64_sse(l[1])]);
			}
			Mnemonic::Cvtpd2ps => {
				let dst = xmm_idx(instr.op0_register());
				let l = lanes_u64(self.read_xmm_op(instr, 1, mem));
				self.xmm[dst] = pack_u32([
					f64_to_f32_sse(l[0], round),
					f64_to_f32_sse(l[1], round),
					0,
					0,
				]);
			}
			Mnemonic::Cvtdq2ps => {
				let dst = xmm_idx(instr.op0_register());
				let l = lanes_u32(self.read_xmm_op(instr, 1, mem));
				self.xmm[dst] = pack_u32([
					i32_to_f32_sse(l[0] as i32, round),
					i32_to_f32_sse(l[1] as i32, round),
					i32_to_f32_sse(l[2] as i32, round),
					i32_to_f32_sse(l[3] as i32, round),
				]);
			}
			Mnemonic::Cvtps2dq | Mnemonic::Cvttps2dq => {
				let r = if m == Mnemonic::Cvttps2dq {
					Round::TowardZero
				} else {
					round
				};
				let dst = xmm_idx(instr.op0_register());
				let l = lanes_u32(self.read_xmm_op(instr, 1, mem));
				self.xmm[dst] = pack_u32([
					f32_to_i32_sse(l[0], r) as u32,
					f32_to_i32_sse(l[1], r) as u32,
					f32_to_i32_sse(l[2], r) as u32,
					f32_to_i32_sse(l[3], r) as u32,
				]);
			}
			Mnemonic::Cvtdq2pd => {
				let dst = xmm_idx(instr.op0_register());
				let raw = if instr.op1_kind() == OpKind::Memory {
					u128::from(mem.read_u64(self.linear_addr(instr)))
				} else {
					self.xmm[xmm_idx(instr.op1_register())]
				};
				let l = lanes_u32(raw);
				self.xmm[dst] = pack_u64([
					f64::from(l[0] as i32).to_bits(),
					f64::from(l[1] as i32).to_bits(),
				]);
			}
			Mnemonic::Cvtpd2dq | Mnemonic::Cvttpd2dq => {
				let r = if m == Mnemonic::Cvttpd2dq {
					Round::TowardZero
				} else {
					round
				};
				let dst = xmm_idx(instr.op0_register());
				let l = lanes_u64(self.read_xmm_op(instr, 1, mem));
				self.xmm[dst] = pack_u32([
					f64_to_i32_sse(l[0], r) as u32,
					f64_to_i32_sse(l[1], r) as u32,
					0,
					0,
				]);
			}
			Mnemonic::Cvtpi2ps => {
				let dst = xmm_idx(instr.op0_register());
				let raw = self.read_mm_op(instr, 1, mem);
				let lo = i32_to_f32_sse(raw as i32, round);
				let hi = i32_to_f32_sse((raw >> 32) as i32, round);
				let low64 = u64::from(lo) | (u64::from(hi) << 32);
				self.xmm[dst] = (self.xmm[dst] & !u128::from(u64::MAX)) | u128::from(low64);
			}
			Mnemonic::Cvtps2pi | Mnemonic::Cvttps2pi => {
				let r = if m == Mnemonic::Cvttps2pi {
					Round::TowardZero
				} else {
					round
				};
				let raw = if instr.op1_kind() == OpKind::Memory {
					mem.read_u64(self.linear_addr(instr))
				} else {
					self.xmm[xmm_idx(instr.op1_register())] as u64
				};
				let lo = f32_to_i32_sse(raw as u32, r) as u32;
				let hi = f32_to_i32_sse((raw >> 32) as u32, r) as u32;
				self.fpu.write_mm(
					mm_idx(instr.op0_register()),
					u64::from(lo) | (u64::from(hi) << 32),
				);
			}
			Mnemonic::Cvtpi2pd => {
				let dst = xmm_idx(instr.op0_register());
				let raw = self.read_mm_op(instr, 1, mem);
				self.xmm[dst] = pack_u64([
					f64::from(raw as i32).to_bits(),
					f64::from((raw >> 32) as i32).to_bits(),
				]);
			}
			Mnemonic::Cvtpd2pi | Mnemonic::Cvttpd2pi => {
				let r = if m == Mnemonic::Cvttpd2pi {
					Round::TowardZero
				} else {
					round
				};
				let l = lanes_u64(self.read_xmm_op(instr, 1, mem));
				let lo = f64_to_i32_sse(l[0], r) as u32;
				let hi = f64_to_i32_sse(l[1], r) as u32;
				self.fpu.write_mm(
					mm_idx(instr.op0_register()),
					u64::from(lo) | (u64::from(hi) << 32),
				);
			}

			// Packed integer bitwise (MMX & SSE2)
			Mnemonic::Pand => {
				let (is_128, a, b) = self.read_vec_pair(instr, mem);
				self.write_vec_dst(instr, is_128, a & b);
			}
			Mnemonic::Pandn => {
				let (is_128, a, b) = self.read_vec_pair(instr, mem);
				self.write_vec_dst(instr, is_128, (!a) & b);
			}
			Mnemonic::Por => {
				let (is_128, a, b) = self.read_vec_pair(instr, mem);
				self.write_vec_dst(instr, is_128, a | b);
			}
			Mnemonic::Pxor => {
				let (is_128, a, b) = self.read_vec_pair(instr, mem);
				self.write_vec_dst(instr, is_128, a ^ b);
			}

			// Packed integer add/sub (MMX & SSE2)
			Mnemonic::Paddb => {
				let (is_128, a, b) = self.read_vec_pair(instr, mem);
				let r = map_u8(a, b, if is_128 { 16 } else { 8 }, u8::wrapping_add);
				self.write_vec_dst(instr, is_128, r);
			}
			Mnemonic::Paddw => {
				let (is_128, a, b) = self.read_vec_pair(instr, mem);
				let r = map_u16(a, b, if is_128 { 8 } else { 4 }, u16::wrapping_add);
				self.write_vec_dst(instr, is_128, r);
			}
			Mnemonic::Paddd => {
				let (is_128, a, b) = self.read_vec_pair(instr, mem);
				let r = map_u32(a, b, if is_128 { 4 } else { 2 }, u32::wrapping_add);
				self.write_vec_dst(instr, is_128, r);
			}
			Mnemonic::Paddq => {
				let (is_128, a, b) = self.read_vec_pair(instr, mem);
				let r = map_u64(a, b, if is_128 { 2 } else { 1 }, u64::wrapping_add);
				self.write_vec_dst(instr, is_128, r);
			}
			Mnemonic::Paddsb => {
				let (is_128, a, b) = self.read_vec_pair(instr, mem);
				let r = map_u8(a, b, if is_128 { 16 } else { 8 }, |x, y| {
					(x as i8).saturating_add(y as i8) as u8
				});
				self.write_vec_dst(instr, is_128, r);
			}
			Mnemonic::Paddsw => {
				let (is_128, a, b) = self.read_vec_pair(instr, mem);
				let r = map_u16(a, b, if is_128 { 8 } else { 4 }, |x, y| {
					(x as i16).saturating_add(y as i16) as u16
				});
				self.write_vec_dst(instr, is_128, r);
			}
			Mnemonic::Paddusb => {
				let (is_128, a, b) = self.read_vec_pair(instr, mem);
				let r = map_u8(a, b, if is_128 { 16 } else { 8 }, u8::saturating_add);
				self.write_vec_dst(instr, is_128, r);
			}
			Mnemonic::Paddusw => {
				let (is_128, a, b) = self.read_vec_pair(instr, mem);
				let r = map_u16(a, b, if is_128 { 8 } else { 4 }, u16::saturating_add);
				self.write_vec_dst(instr, is_128, r);
			}
			Mnemonic::Psubb => {
				let (is_128, a, b) = self.read_vec_pair(instr, mem);
				let r = map_u8(a, b, if is_128 { 16 } else { 8 }, u8::wrapping_sub);
				self.write_vec_dst(instr, is_128, r);
			}
			Mnemonic::Psubw => {
				let (is_128, a, b) = self.read_vec_pair(instr, mem);
				let r = map_u16(a, b, if is_128 { 8 } else { 4 }, u16::wrapping_sub);
				self.write_vec_dst(instr, is_128, r);
			}
			Mnemonic::Psubd => {
				let (is_128, a, b) = self.read_vec_pair(instr, mem);
				let r = map_u32(a, b, if is_128 { 4 } else { 2 }, u32::wrapping_sub);
				self.write_vec_dst(instr, is_128, r);
			}
			Mnemonic::Psubq => {
				let (is_128, a, b) = self.read_vec_pair(instr, mem);
				let r = map_u64(a, b, if is_128 { 2 } else { 1 }, u64::wrapping_sub);
				self.write_vec_dst(instr, is_128, r);
			}
			Mnemonic::Psubsb => {
				let (is_128, a, b) = self.read_vec_pair(instr, mem);
				let r = map_u8(a, b, if is_128 { 16 } else { 8 }, |x, y| {
					(x as i8).saturating_sub(y as i8) as u8
				});
				self.write_vec_dst(instr, is_128, r);
			}
			Mnemonic::Psubsw => {
				let (is_128, a, b) = self.read_vec_pair(instr, mem);
				let r = map_u16(a, b, if is_128 { 8 } else { 4 }, |x, y| {
					(x as i16).saturating_sub(y as i16) as u16
				});
				self.write_vec_dst(instr, is_128, r);
			}
			Mnemonic::Psubusb => {
				let (is_128, a, b) = self.read_vec_pair(instr, mem);
				let r = map_u8(a, b, if is_128 { 16 } else { 8 }, u8::saturating_sub);
				self.write_vec_dst(instr, is_128, r);
			}
			Mnemonic::Psubusw => {
				let (is_128, a, b) = self.read_vec_pair(instr, mem);
				let r = map_u16(a, b, if is_128 { 8 } else { 4 }, u16::saturating_sub);
				self.write_vec_dst(instr, is_128, r);
			}

			// Packed integer multiply / average / min / max / sad
			Mnemonic::Pmullw => {
				let (is_128, a, b) = self.read_vec_pair(instr, mem);
				let r = map_u16(a, b, if is_128 { 8 } else { 4 }, |x, y| {
					(i32::from(x as i16) * i32::from(y as i16)) as u16
				});
				self.write_vec_dst(instr, is_128, r);
			}
			Mnemonic::Pmulhw => {
				let (is_128, a, b) = self.read_vec_pair(instr, mem);
				let r = map_u16(a, b, if is_128 { 8 } else { 4 }, |x, y| {
					((i32::from(x as i16) * i32::from(y as i16)) >> 16) as u16
				});
				self.write_vec_dst(instr, is_128, r);
			}
			Mnemonic::Pmulhuw => {
				let (is_128, a, b) = self.read_vec_pair(instr, mem);
				let r = map_u16(a, b, if is_128 { 8 } else { 4 }, |x, y| {
					((u32::from(x) * u32::from(y)) >> 16) as u16
				});
				self.write_vec_dst(instr, is_128, r);
			}
			Mnemonic::Pmuludq => {
				let (is_128, a, b) = self.read_vec_pair(instr, mem);
				let r = map_u64(a, b, if is_128 { 2 } else { 1 }, |x, y| {
					u64::from(x as u32) * u64::from(y as u32)
				});
				self.write_vec_dst(instr, is_128, r);
			}
			Mnemonic::Pmaddwd => {
				let (is_128, a, b) = self.read_vec_pair(instr, mem);
				let ab = a.to_le_bytes();
				let bb = b.to_le_bytes();
				let n = if is_128 { 4 } else { 2 };
				let mut out = [0u32; 4];
				for i in 0..n {
					let a0 = i16::from_le_bytes([ab[4 * i], ab[4 * i + 1]]);
					let a1 = i16::from_le_bytes([ab[4 * i + 2], ab[4 * i + 3]]);
					let b0 = i16::from_le_bytes([bb[4 * i], bb[4 * i + 1]]);
					let b1 = i16::from_le_bytes([bb[4 * i + 2], bb[4 * i + 3]]);
					let sum =
						(i32::from(a0) * i32::from(b0)).wrapping_add(i32::from(a1) * i32::from(b1));
					out[i] = sum as u32;
				}
				self.write_vec_dst(instr, is_128, pack_u32(out));
			}
			Mnemonic::Pavgb => {
				let (is_128, a, b) = self.read_vec_pair(instr, mem);
				let r = map_u8(a, b, if is_128 { 16 } else { 8 }, |x, y| {
					((u16::from(x) + u16::from(y) + 1) >> 1) as u8
				});
				self.write_vec_dst(instr, is_128, r);
			}
			Mnemonic::Pavgw => {
				let (is_128, a, b) = self.read_vec_pair(instr, mem);
				let r = map_u16(a, b, if is_128 { 8 } else { 4 }, |x, y| {
					((u32::from(x) + u32::from(y) + 1) >> 1) as u16
				});
				self.write_vec_dst(instr, is_128, r);
			}
			Mnemonic::Pmaxub => {
				let (is_128, a, b) = self.read_vec_pair(instr, mem);
				let r = map_u8(a, b, if is_128 { 16 } else { 8 }, u8::max);
				self.write_vec_dst(instr, is_128, r);
			}
			Mnemonic::Pminub => {
				let (is_128, a, b) = self.read_vec_pair(instr, mem);
				let r = map_u8(a, b, if is_128 { 16 } else { 8 }, u8::min);
				self.write_vec_dst(instr, is_128, r);
			}
			Mnemonic::Pmaxsw => {
				let (is_128, a, b) = self.read_vec_pair(instr, mem);
				let r = map_u16(a, b, if is_128 { 8 } else { 4 }, |x, y| {
					(x as i16).max(y as i16) as u16
				});
				self.write_vec_dst(instr, is_128, r);
			}
			Mnemonic::Pminsw => {
				let (is_128, a, b) = self.read_vec_pair(instr, mem);
				let r = map_u16(a, b, if is_128 { 8 } else { 4 }, |x, y| {
					(x as i16).min(y as i16) as u16
				});
				self.write_vec_dst(instr, is_128, r);
			}
			Mnemonic::Psadbw => {
				let (is_128, a, b) = self.read_vec_pair(instr, mem);
				let ab = a.to_le_bytes();
				let bb = b.to_le_bytes();
				let mut lo = 0u64;
				for i in 0..8 {
					lo += u64::from(ab[i].abs_diff(bb[i]));
				}
				let mut hi = 0u64;
				if is_128 {
					for i in 8..16 {
						hi += u64::from(ab[i].abs_diff(bb[i]));
					}
				}
				self.write_vec_dst(instr, is_128, pack_u64([lo, hi]));
			}

			// Packed integer compare
			Mnemonic::Pcmpeqb => {
				let (is_128, a, b) = self.read_vec_pair(instr, mem);
				let r = map_u8(a, b, if is_128 { 16 } else { 8 }, |x, y| {
					if x == y { u8::MAX } else { 0 }
				});
				self.write_vec_dst(instr, is_128, r);
			}
			Mnemonic::Pcmpeqw => {
				let (is_128, a, b) = self.read_vec_pair(instr, mem);
				let r = map_u16(a, b, if is_128 { 8 } else { 4 }, |x, y| {
					if x == y { u16::MAX } else { 0 }
				});
				self.write_vec_dst(instr, is_128, r);
			}
			Mnemonic::Pcmpeqd => {
				let (is_128, a, b) = self.read_vec_pair(instr, mem);
				let r = map_u32(a, b, if is_128 { 4 } else { 2 }, |x, y| {
					if x == y { u32::MAX } else { 0 }
				});
				self.write_vec_dst(instr, is_128, r);
			}
			Mnemonic::Pcmpgtb => {
				let (is_128, a, b) = self.read_vec_pair(instr, mem);
				let r = map_u8(a, b, if is_128 { 16 } else { 8 }, |x, y| {
					if (x as i8) > (y as i8) { u8::MAX } else { 0 }
				});
				self.write_vec_dst(instr, is_128, r);
			}
			Mnemonic::Pcmpgtw => {
				let (is_128, a, b) = self.read_vec_pair(instr, mem);
				let r = map_u16(a, b, if is_128 { 8 } else { 4 }, |x, y| {
					if (x as i16) > (y as i16) { u16::MAX } else { 0 }
				});
				self.write_vec_dst(instr, is_128, r);
			}
			Mnemonic::Pcmpgtd => {
				let (is_128, a, b) = self.read_vec_pair(instr, mem);
				let r = map_u32(a, b, if is_128 { 4 } else { 2 }, |x, y| {
					if (x as i32) > (y as i32) { u32::MAX } else { 0 }
				});
				self.write_vec_dst(instr, is_128, r);
			}

			// Packed integer shifts
			Mnemonic::Psllw | Mnemonic::Psrlw | Mnemonic::Psraw => {
				let dst_reg = instr.op0_register();
				let is_128 = is_xmm(dst_reg);
				let a = if is_128 {
					self.xmm[xmm_idx(dst_reg)]
				} else {
					u128::from(self.fpu.read_mm(mm_idx(dst_reg)))
				};
				let cnt = self.read_shift_count(instr, is_128, mem);
				let r = map_u16(a, 0, if is_128 { 8 } else { 4 }, |x, _| match m {
					Mnemonic::Psllw => {
						if cnt >= 16 {
							0
						} else {
							x << (cnt as u32)
						}
					}
					Mnemonic::Psrlw => {
						if cnt >= 16 {
							0
						} else {
							x >> (cnt as u32)
						}
					}
					Mnemonic::Psraw => {
						let s = cnt.min(15) as u32;
						((x as i16) >> s) as u16
					}
					_ => unreachable!(),
				});
				self.write_vec_dst(instr, is_128, r);
			}
			Mnemonic::Pslld | Mnemonic::Psrld | Mnemonic::Psrad => {
				let dst_reg = instr.op0_register();
				let is_128 = is_xmm(dst_reg);
				let a = if is_128 {
					self.xmm[xmm_idx(dst_reg)]
				} else {
					u128::from(self.fpu.read_mm(mm_idx(dst_reg)))
				};
				let cnt = self.read_shift_count(instr, is_128, mem);
				let r = map_u32(a, 0, if is_128 { 4 } else { 2 }, |x, _| match m {
					Mnemonic::Pslld => {
						if cnt >= 32 {
							0
						} else {
							x << (cnt as u32)
						}
					}
					Mnemonic::Psrld => {
						if cnt >= 32 {
							0
						} else {
							x >> (cnt as u32)
						}
					}
					Mnemonic::Psrad => {
						let s = cnt.min(31) as u32;
						((x as i32) >> s) as u32
					}
					_ => unreachable!(),
				});
				self.write_vec_dst(instr, is_128, r);
			}
			Mnemonic::Psllq | Mnemonic::Psrlq => {
				let dst_reg = instr.op0_register();
				let is_128 = is_xmm(dst_reg);
				let a = if is_128 {
					self.xmm[xmm_idx(dst_reg)]
				} else {
					u128::from(self.fpu.read_mm(mm_idx(dst_reg)))
				};
				let cnt = self.read_shift_count(instr, is_128, mem);
				let r = map_u64(a, 0, if is_128 { 2 } else { 1 }, |x, _| {
					if cnt >= 64 {
						0
					} else if m == Mnemonic::Psllq {
						x << (cnt as u32)
					} else {
						x >> (cnt as u32)
					}
				});
				self.write_vec_dst(instr, is_128, r);
			}
			Mnemonic::Pslldq => {
				let dst = xmm_idx(instr.op0_register());
				let bytes = instr.immediate8();
				self.xmm[dst] = if bytes >= 16 {
					0
				} else {
					self.xmm[dst] << (u32::from(bytes) * 8)
				};
			}
			Mnemonic::Psrldq => {
				let dst = xmm_idx(instr.op0_register());
				let bytes = instr.immediate8();
				self.xmm[dst] = if bytes >= 16 {
					0
				} else {
					self.xmm[dst] >> (u32::from(bytes) * 8)
				};
			}

			// Pack, unpack, shuffle, insert, extract (integer)
			Mnemonic::Packsswb | Mnemonic::Packuswb => {
				let (is_128, a, b) = self.read_vec_pair(instr, mem);
				let ab = a.to_le_bytes();
				let bb = b.to_le_bytes();
				let half = if is_128 { 8 } else { 4 };
				let mut out = [0u8; 16];
				let sat = |v: i16| -> u8 {
					if m == Mnemonic::Packsswb {
						v.clamp(i16::from(i8::MIN), i16::from(i8::MAX)) as i8 as u8
					} else {
						v.clamp(0, 255) as u8
					}
				};
				for i in 0..half {
					let va = i16::from_le_bytes([ab[2 * i], ab[2 * i + 1]]);
					let vb = i16::from_le_bytes([bb[2 * i], bb[2 * i + 1]]);
					out[i] = sat(va);
					out[half + i] = sat(vb);
				}
				self.write_vec_dst(instr, is_128, u128::from_le_bytes(out));
			}
			Mnemonic::Packssdw => {
				let (is_128, a, b) = self.read_vec_pair(instr, mem);
				let al = lanes_u32(a);
				let bl = lanes_u32(b);
				let half = if is_128 { 4 } else { 2 };
				let mut out = [0u8; 16];
				let sat = |v: i32| -> [u8; 2] {
					(v.clamp(i32::from(i16::MIN), i32::from(i16::MAX)) as i16).to_le_bytes()
				};
				for i in 0..half {
					out[2 * i..2 * i + 2].copy_from_slice(&sat(al[i] as i32));
					out[2 * (half + i)..2 * (half + i) + 2].copy_from_slice(&sat(bl[i] as i32));
				}
				self.write_vec_dst(instr, is_128, u128::from_le_bytes(out));
			}
			Mnemonic::Punpcklbw | Mnemonic::Punpckhbw => {
				let (is_128, a, b) = self.read_vec_pair(instr, mem);
				let ab = a.to_le_bytes();
				let bb = b.to_le_bytes();
				let half = if is_128 { 8 } else { 4 };
				let start = if m == Mnemonic::Punpckhbw { half } else { 0 };
				let mut out = [0u8; 16];
				for i in 0..half {
					out[2 * i] = ab[start + i];
					out[2 * i + 1] = bb[start + i];
				}
				self.write_vec_dst(instr, is_128, u128::from_le_bytes(out));
			}
			Mnemonic::Punpcklwd | Mnemonic::Punpckhwd => {
				let (is_128, a, b) = self.read_vec_pair(instr, mem);
				let ab = a.to_le_bytes();
				let bb = b.to_le_bytes();
				let half = if is_128 { 4 } else { 2 };
				let start = if m == Mnemonic::Punpckhwd { half } else { 0 };
				let mut out = [0u8; 16];
				for i in 0..half {
					let s = (start + i) * 2;
					out[4 * i..4 * i + 2].copy_from_slice(&ab[s..s + 2]);
					out[4 * i + 2..4 * i + 4].copy_from_slice(&bb[s..s + 2]);
				}
				self.write_vec_dst(instr, is_128, u128::from_le_bytes(out));
			}
			Mnemonic::Punpckldq | Mnemonic::Punpckhdq => {
				let (is_128, a, b) = self.read_vec_pair(instr, mem);
				let al = lanes_u32(a);
				let bl = lanes_u32(b);
				let out = if is_128 {
					if m == Mnemonic::Punpckhdq {
						[al[2], bl[2], al[3], bl[3]]
					} else {
						[al[0], bl[0], al[1], bl[1]]
					}
				} else if m == Mnemonic::Punpckhdq {
					[al[1], bl[1], 0, 0]
				} else {
					[al[0], bl[0], 0, 0]
				};
				self.write_vec_dst(instr, is_128, pack_u32(out));
			}
			Mnemonic::Punpcklqdq | Mnemonic::Punpckhqdq => {
				let dst = xmm_idx(instr.op0_register());
				let al = lanes_u64(self.xmm[dst]);
				let bl = lanes_u64(self.read_xmm_op(instr, 1, mem));
				self.xmm[dst] = if m == Mnemonic::Punpckhqdq {
					pack_u64([al[1], bl[1]])
				} else {
					pack_u64([al[0], bl[0]])
				};
			}
			Mnemonic::Pshufw => {
				let src = self.read_mm_op(instr, 1, mem).to_le_bytes();
				let imm = instr.immediate8();
				let mut out = [0u8; 8];
				for i in 0..4 {
					let idx = usize::from((imm >> (2 * i)) & 3);
					out[2 * i..2 * i + 2].copy_from_slice(&src[2 * idx..2 * idx + 2]);
				}
				self.fpu
					.write_mm(mm_idx(instr.op0_register()), u64::from_le_bytes(out));
			}
			Mnemonic::Pshufd => {
				let dst = xmm_idx(instr.op0_register());
				let sl = lanes_u32(self.read_xmm_op(instr, 1, mem));
				let imm = instr.immediate8();
				self.xmm[dst] = pack_u32([
					sl[(imm & 3) as usize],
					sl[((imm >> 2) & 3) as usize],
					sl[((imm >> 4) & 3) as usize],
					sl[((imm >> 6) & 3) as usize],
				]);
			}
			Mnemonic::Pshuflw | Mnemonic::Pshufhw => {
				let dst = xmm_idx(instr.op0_register());
				let src = self.read_xmm_op(instr, 1, mem).to_le_bytes();
				let imm = instr.immediate8();
				let mut out = src;
				let base = if m == Mnemonic::Pshufhw { 8 } else { 0 };
				for i in 0..4 {
					let idx = usize::from((imm >> (2 * i)) & 3);
					out[base + 2 * i..base + 2 * i + 2]
						.copy_from_slice(&src[base + 2 * idx..base + 2 * idx + 2]);
				}
				self.xmm[dst] = u128::from_le_bytes(out);
			}
			Mnemonic::Pinsrw => {
				let dst_reg = instr.op0_register();
				let val = (self.read_op(instr, 1, mem) as u16).to_le_bytes();
				if is_xmm(dst_reg) {
					let lane = usize::from(instr.immediate8() & 7);
					let mut bytes = self.xmm[xmm_idx(dst_reg)].to_le_bytes();
					bytes[2 * lane..2 * lane + 2].copy_from_slice(&val);
					self.xmm[xmm_idx(dst_reg)] = u128::from_le_bytes(bytes);
				} else {
					let lane = usize::from(instr.immediate8() & 3);
					let mut bytes = self.fpu.read_mm(mm_idx(dst_reg)).to_le_bytes();
					bytes[2 * lane..2 * lane + 2].copy_from_slice(&val);
					self.fpu
						.write_mm(mm_idx(dst_reg), u64::from_le_bytes(bytes));
				}
			}
			Mnemonic::Pextrw => {
				let src_reg = instr.op1_register();
				let word = if is_xmm(src_reg) {
					let lane = usize::from(instr.immediate8() & 7);
					let bytes = self.xmm[xmm_idx(src_reg)].to_le_bytes();
					u16::from_le_bytes([bytes[2 * lane], bytes[2 * lane + 1]])
				} else {
					let lane = usize::from(instr.immediate8() & 3);
					let bytes = self.fpu.read_mm(mm_idx(src_reg)).to_le_bytes();
					u16::from_le_bytes([bytes[2 * lane], bytes[2 * lane + 1]])
				};
				self.write_op(instr, 0, u32::from(word), mem);
			}

			_ => return false,
		}

		self.eip = next_eip;
		true
	}

	fn set_comi_flags(&mut self, ord: Option<core::cmp::Ordering>) {
		self.eflags &= !(CF | PF | AF | ZF | SF | OF);
		match ord {
			None => self.eflags |= ZF | PF | CF,
			Some(core::cmp::Ordering::Less) => self.eflags |= CF,
			Some(core::cmp::Ordering::Equal) => self.eflags |= ZF,
			Some(core::cmp::Ordering::Greater) => {}
		}
	}
}
