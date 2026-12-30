// SPDX-License-Identifier: GPL-2.0-only

use crate::{
	cpu::{
		CpuState, Memory,
		flags::{CF, PF, ZF},
	},
	nt4::FloatingSaveArea,
};
use iced_x86::{Instruction, MemorySize, Mnemonic, OpKind, Register};
use rustc_apfloat::{
	Category, Float, FloatConvert, IEK_INF, IEK_NAN, IEK_ZERO, Round, Status,
	ieee::{Double, Single, X87DoubleExtended},
};

pub const TAG_VALID: u8 = 0;
pub const TAG_ZERO: u8 = 1;
pub const TAG_SPECIAL: u8 = 2;
pub const TAG_EMPTY: u8 = 3;

pub const CW_NT4_DEFAULT: u16 = 0x027F;
pub const CW_FINIT: u16 = 0x037F;

pub const SW_IE: u16 = 1 << 0;
pub const SW_DE: u16 = 1 << 1;
pub const SW_ZE: u16 = 1 << 2;
pub const SW_OE: u16 = 1 << 3;
pub const SW_UE: u16 = 1 << 4;
pub const SW_PE: u16 = 1 << 5;
pub const SW_SF: u16 = 1 << 6;
pub const SW_ES: u16 = 1 << 7;
pub const SW_C0: u16 = 1 << 8;
pub const SW_C1: u16 = 1 << 9;
pub const SW_C2: u16 = 1 << 10;
pub const SW_C3: u16 = 1 << 14;
pub const SW_B: u16 = 1 << 15;

const X87_INDEFINITE_BITS: u128 = 0xFFFF_C000_0000_0000_0000;
const X87_ONE_BITS: u128 = 0x3FFF_8000_0000_0000_0000;
const X87_PI_BITS: u128 = 0x4000_C90F_DAA2_2168_C235;
const X87_L2T_BITS: u128 = 0x4000_D49A_784B_CD1B_8AFE;
const X87_L2E_BITS: u128 = 0x3FFF_B8AA_3B29_5C17_F0BC;
const X87_LG2_BITS: u128 = 0x3FFD_9A20_9A84_FBCF_F799;
const X87_LN2_BITS: u128 = 0x3FFE_B172_17F7_D1CF_79AC;

/// Exact 80-bit x87 FPU state. Physical slots `regs[0..8]` store raw 80-bit
/// patterns in their low 80 bits so MMX registers (`mm0..mm7`) alias the low 64
/// bits directly.
#[derive(Clone, Copy)]
pub struct FpuState {
	pub regs: [u128; 8],
	pub tags: [u8; 8],
	pub cw: u16,
	pub sw_flags: u16,
	pub top: u8,
	pub fip: u32,
	pub fcs: u16,
	pub fop: u16,
	pub fdp: u32,
	pub fds: u16,
	pub cr0_npx_state: u32,
}

impl FpuState {
	#[must_use]
	pub const fn new() -> Self {
		Self {
			regs: [0; 8],
			tags: [TAG_EMPTY; 8],
			cw: CW_NT4_DEFAULT,
			sw_flags: 0,
			top: 0,
			fip: 0,
			fcs: 0,
			fop: 0,
			fdp: 0,
			fds: 0,
			cr0_npx_state: 0,
		}
	}

	pub fn finit(&mut self) {
		self.cw = CW_FINIT;
		self.sw_flags = 0;
		self.top = 0;
		self.tags = [TAG_EMPTY; 8];
		self.fip = 0;
		self.fcs = 0;
		self.fop = 0;
		self.fdp = 0;
		self.fds = 0;
	}

	#[inline]
	#[must_use]
	pub const fn status_word(&self) -> u16 {
		let exc = self.sw_flags & 0x3F;
		let unmasked = exc & !(self.cw & 0x3F);
		let es_b = if unmasked != 0 { SW_ES | SW_B } else { 0 };
		(self.sw_flags & !(0x3800 | SW_ES | SW_B)) | (((self.top & 7) as u16) << 11) | es_b
	}

	#[inline]
	pub fn set_status_word(&mut self, sw: u16) {
		self.top = ((sw >> 11) & 7) as u8;
		self.sw_flags = sw & !0x3800;
	}

	#[inline]
	#[must_use]
	pub const fn tag_word(&self) -> u16 {
		let mut tw = 0u16;
		let mut i = 0;
		while i < 8 {
			tw |= ((self.tags[i] & 3) as u16) << (i * 2);
			i += 1;
		}
		tw
	}

	#[inline]
	pub fn set_tag_word(&mut self, tw: u16) {
		for (i, slot) in self.tags.iter_mut().enumerate() {
			*slot = ((tw >> (i * 2)) & 3) as u8;
		}
	}

	#[inline]
	#[must_use]
	pub const fn abridged_tag_word(&self) -> u8 {
		let mut ftw = 0u8;
		let mut i = 0;
		while i < 8 {
			if self.tags[i] != TAG_EMPTY {
				ftw |= 1 << i;
			}
			i += 1;
		}
		ftw
	}

	#[inline]
	pub fn set_abridged_tag_word(&mut self, ftw: u8) {
		for i in 0..8 {
			if (ftw & (1 << i)) == 0 {
				self.tags[i] = TAG_EMPTY;
			} else {
				self.tags[i] = classify_bits(self.regs[i]);
			}
		}
	}

	#[inline]
	#[must_use]
	pub const fn phys(&self, st: u8) -> usize {
		((self.top.wrapping_add(st)) & 7) as usize
	}

	#[inline]
	#[must_use]
	pub fn st_bits(&self, st: u8) -> u128 {
		self.regs[self.phys(st)]
	}

	#[inline]
	pub fn st(&self, st: u8) -> X87DoubleExtended {
		X87DoubleExtended::from_bits(self.regs[self.phys(st)])
	}

	#[inline]
	#[must_use]
	pub fn is_empty(&self, st: u8) -> bool {
		self.tags[self.phys(st)] == TAG_EMPTY
	}

	#[inline]
	pub fn set_st_bits(&mut self, st: u8, bits: u128) {
		let p = self.phys(st);
		self.regs[p] = bits & ((1u128 << 80) - 1);
		self.tags[p] = classify_bits(self.regs[p]);
	}

	#[inline]
	pub fn set_st(&mut self, st: u8, val: X87DoubleExtended) {
		self.set_st_bits(st, val.to_bits());
	}

	#[inline]
	pub fn push_bits(&mut self, bits: u128) {
		self.top = self.top.wrapping_sub(1) & 7;
		let p = self.top as usize;
		if self.tags[p] != TAG_EMPTY {
			self.sw_flags |= SW_IE | SW_SF | SW_C1;
			self.regs[p] = X87_INDEFINITE_BITS;
			self.tags[p] = TAG_SPECIAL;
		} else {
			self.sw_flags &= !SW_C1;
			self.regs[p] = bits & ((1u128 << 80) - 1);
			self.tags[p] = classify_bits(self.regs[p]);
		}
	}

	#[inline]
	pub fn push(&mut self, val: X87DoubleExtended) {
		self.push_bits(val.to_bits());
	}

	#[inline]
	pub fn pop(&mut self) {
		let p = self.top as usize;
		self.tags[p] = TAG_EMPTY;
		self.top = self.top.wrapping_add(1) & 7;
	}

	#[inline]
	#[must_use]
	pub fn read_mm(&self, idx: usize) -> u64 {
		self.regs[idx & 7] as u64
	}

	/// MMX writes transition the x87 register file to MMX state (Intel SDM):
	/// `TOP = 0`, all tags marked valid, and exponent/sign bits set to all 1s.
	#[inline]
	pub fn write_mm(&mut self, idx: usize, val: u64) {
		self.top = 0;
		self.tags = [TAG_VALID; 8];
		self.regs[idx & 7] = (0xFFFFu128 << 64) | u128::from(val);
	}

	#[inline]
	pub fn emms(&mut self) {
		self.tags = [TAG_EMPTY; 8];
	}

	#[inline]
	#[must_use]
	pub const fn rounding_mode(&self) -> Round {
		match (self.cw >> 10) & 3 {
			0 => Round::NearestTiesToEven,
			1 => Round::TowardNegative,
			2 => Round::TowardPositive,
			_ => Round::TowardZero,
		}
	}

	#[inline]
	#[must_use]
	pub const fn precision_control(&self) -> u8 {
		((self.cw >> 8) & 3) as u8
	}

	#[inline]
	fn record_status(&mut self, status: Status) {
		if status.contains(Status::INVALID_OP) {
			self.sw_flags |= SW_IE;
		}
		if status.contains(Status::DIV_BY_ZERO) {
			self.sw_flags |= SW_ZE;
		}
		if status.contains(Status::OVERFLOW) {
			self.sw_flags |= SW_OE;
		}
		if status.contains(Status::UNDERFLOW) {
			self.sw_flags |= SW_UE;
		}
		if status.contains(Status::INEXACT) {
			self.sw_flags |= SW_PE;
		}
	}

	fn apply_pc(&mut self, val: X87DoubleExtended, round: Round) -> X87DoubleExtended {
		let pc = self.precision_control();
		if pc == 3 || pc == 1 || !val.is_finite_non_zero() {
			return val;
		}
		// Scale to [1, 2) before rounding to Single/Double so x87's 15-bit
		// exponent range stays intact even under 24-bit or 53-bit precision
		// control.
		let exp = val.ilogb();
		let scaled = val.scalbn(-exp);
		let mut loses = false;
		let rounded = if pc == 0 {
			let s = scaled.convert_r(round, &mut loses);
			self.record_status(s.status);
			let back: rustc_apfloat::StatusAnd<X87DoubleExtended> =
				Single::convert_r(s.value, round, &mut false);
			back.value
		} else {
			let d = scaled.convert_r(round, &mut loses);
			self.record_status(d.status);
			let back: rustc_apfloat::StatusAnd<X87DoubleExtended> =
				Double::convert_r(d.value, round, &mut false);
			back.value
		};
		rounded.scalbn_r(exp, round)
	}

	fn check_non_empty(&mut self, st: u8) -> bool {
		if self.is_empty(st) {
			self.sw_flags |= SW_IE | SW_SF;
			self.sw_flags &= !SW_C1;
			false
		} else {
			true
		}
	}

	fn set_cc(&mut self, c3: bool, c2: bool, c1: bool, c0: bool) {
		self.sw_flags &= !(SW_C0 | SW_C1 | SW_C2 | SW_C3);
		if c0 {
			self.sw_flags |= SW_C0;
		}
		if c1 {
			self.sw_flags |= SW_C1;
		}
		if c2 {
			self.sw_flags |= SW_C2;
		}
		if c3 {
			self.sw_flags |= SW_C3;
		}
	}

	pub fn to_floating_save_area(&self) -> FloatingSaveArea {
		let mut register_area = [0u8; 80];
		for st in 0..8u8 {
			let bytes = self.st_bits(st).to_le_bytes();
			register_area[usize::from(st) * 10..usize::from(st) * 10 + 10]
				.copy_from_slice(&bytes[..10]);
		}
		FloatingSaveArea {
			control_word: 0xFFFF_0000 | u32::from(self.cw),
			status_word: 0xFFFF_0000 | u32::from(self.status_word()),
			tag_word: 0xFFFF_0000 | u32::from(self.tag_word()),
			error_offset: self.fip,
			error_selector: (u32::from(self.fop & 0x07FF) << 16) | u32::from(self.fcs),
			data_offset: self.fdp,
			data_selector: 0xFFFF_0000 | u32::from(self.fds),
			register_area,
			cr0_npx_state: self.cr0_npx_state,
		}
	}

	pub fn load_floating_save_area(&mut self, area: &FloatingSaveArea) {
		self.cw = area.control_word as u16;
		self.set_status_word(area.status_word as u16);
		self.set_tag_word(area.tag_word as u16);
		self.fip = area.error_offset;
		self.fcs = area.error_selector as u16;
		self.fop = ((area.error_selector >> 16) & 0x07FF) as u16;
		self.fdp = area.data_offset;
		self.fds = area.data_selector as u16;
		self.cr0_npx_state = area.cr0_npx_state;
		for st in 0..8u8 {
			let mut buf = [0u8; 16];
			buf[..10].copy_from_slice(
				&area.register_area[usize::from(st) * 10..usize::from(st) * 10 + 10],
			);
			let p = self.phys(st);
			self.regs[p] = u128::from_le_bytes(buf);
		}
	}
}

impl Default for FpuState {
	fn default() -> Self {
		Self::new()
	}
}

#[inline]
fn classify_bits(bits: u128) -> u8 {
	let exp = ((bits >> 64) & 0x7FFF) as u16;
	let sig = bits as u64;
	if exp == 0 {
		if sig == 0 { TAG_ZERO } else { TAG_SPECIAL }
	} else if exp == 0x7FFF || (sig >> 63) == 0 {
		TAG_SPECIAL
	} else {
		TAG_VALID
	}
}

#[inline]
fn st_index(reg: Register) -> u8 {
	(reg as u32 - Register::ST0 as u32) as u8
}

const X87_BIAS: u32 = 16383;
const X87_F32_BIAS_DIFF: u32 = X87_BIAS - 127;
const X87_F32_SHIFT: u32 = 64 - f32::MANTISSA_DIGITS;

// Every i32 fits exactly. Normalize in a single 32-bit register on the G3.
#[inline]
fn i32_to_x87_bits(value: i32) -> u128 {
	if value == 0 {
		return 0;
	}
	let magnitude = value.unsigned_abs();
	let shift = magnitude.leading_zeros();
	let exp = X87_BIAS + 31 - shift;
	let sign = u128::from(value < 0) << 79;
	sign | (u128::from(exp) << 64) | (u128::from(magnitude << shift) << 32)
}

#[inline]
fn f32_to_x87_bits(bits: u32) -> (u128, Status) {
	let sign = u128::from(bits >> 31) << 79;
	let exp = (bits >> 23) & 0xFF;
	let fraction = bits & 0x007F_FFFF;
	if (1..=254).contains(&exp) {
		let biased = u128::from(exp + X87_F32_BIAS_DIFF) << 64;
		let sig = u128::from(fraction | 0x0080_0000) << X87_F32_SHIFT;
		return (sign | biased | sig, Status::OK);
	}
	if exp == 0 && fraction == 0 {
		return (sign, Status::OK);
	}
	let s = Single::from_bits(u128::from(bits));
	let mut loses = false;
	let res: rustc_apfloat::StatusAnd<X87DoubleExtended> = s.convert(&mut loses);
	(res.value.to_bits(), res.status)
}

#[inline]
fn f64_to_x87(bits: u64) -> (X87DoubleExtended, Status) {
	let d = Double::from_bits(u128::from(bits));
	let mut loses = false;
	let res = d.convert(&mut loses);
	(res.value, res.status)
}

#[inline]
fn x87_to_f64_lossy(v: X87DoubleExtended) -> f64 {
	let mut loses = false;
	let d: rustc_apfloat::StatusAnd<Double> = v.convert(&mut loses);
	f64::from_bits(d.value.to_bits() as u64)
}

#[inline]
fn f64_to_x87_exact(v: f64) -> X87DoubleExtended {
	f64_to_x87(v.to_bits()).0
}

#[inline]
fn x87_bits_to_f32(bits: u128, round: Round) -> (u32, Status) {
	let sign = ((bits >> 79) as u32) << 31;
	let exp = (bits >> 64) as u32 & 0x7FFF;
	let sig = bits as u64;
	// Only bypass rounding for canonical normals with no discarded bits.
	// x87 stores the leading one explicitly, even after an FLD from f32.
	let biased = exp.wrapping_sub(X87_F32_BIAS_DIFF);
	if (1..=254).contains(&biased) && sig >> 63 != 0 && sig & ((1 << X87_F32_SHIFT) - 1) == 0 {
		let fraction = (sig >> X87_F32_SHIFT) as u32 & 0x007F_FFFF;
		return (sign | (biased << 23) | fraction, Status::OK);
	}
	if exp == 0 && sig == 0 {
		return (sign, Status::OK);
	}
	let v = X87DoubleExtended::from_bits(bits);
	let mut loses = false;
	let res: rustc_apfloat::StatusAnd<Single> = v.convert_r(round, &mut loses);
	(res.value.to_bits() as u32, res.status)
}

#[inline]
fn x87_to_f64(v: X87DoubleExtended, round: Round) -> (u64, Status) {
	let mut loses = false;
	let res: rustc_apfloat::StatusAnd<Double> = v.convert_r(round, &mut loses);
	(res.value.to_bits() as u64, res.status)
}

/// Bit-exact IEEE-754 80-bit extended square root for all 4 rounding modes.
fn x87_sqrt(x: X87DoubleExtended, round: Round) -> (X87DoubleExtended, Status) {
	match x.category() {
		Category::NaN => {
			let status = if x.is_signaling() {
				Status::INVALID_OP
			} else {
				Status::OK
			};
			let bits = x.to_bits() | (1u128 << 62);
			(X87DoubleExtended::from_bits(bits), status)
		}
		Category::Zero => (x, Status::OK),
		Category::Infinity => {
			if x.is_negative() {
				(
					X87DoubleExtended::from_bits(X87_INDEFINITE_BITS),
					Status::INVALID_OP,
				)
			} else {
				(x, Status::OK)
			}
		}
		Category::Normal => {
			if x.is_negative() {
				return (
					X87DoubleExtended::from_bits(X87_INDEFINITE_BITS),
					Status::INVALID_OP,
				);
			}
			let exp = x.ilogb();
			// Normalize subnormals so bit 63 is 1.
			let norm = x.scalbn(-exp);
			let sig = norm.to_bits() as u64;
			let (mut out_exp, rad) = if (exp & 1) == 0 {
				(exp >> 1, u128::from(sig) << 63)
			} else {
				((exp - 1) >> 1, u128::from(sig) << 64)
			};

			// `rad` is in [2^126, 2^128), so `q = isqrt(rad)` is in [2^63,
			// 2^64). Since `(q + 1/2)^2 = q^2 + q + 1/4` is never an integer,
			// there is no exact tie: `rem > q` iff the true root exceeds `q +
			// 1/2`.
			let mut q = rad.isqrt() as u64;
			let rem = rad - u128::from(q) * u128::from(q);
			let status = if rem == 0 {
				Status::OK
			} else {
				let round_up = match round {
					Round::NearestTiesToEven | Round::NearestTiesToAway => rem > u128::from(q),
					Round::TowardPositive => true,
					Round::TowardNegative | Round::TowardZero => false,
				};
				if round_up {
					if q == u64::MAX {
						q = 1u64 << 63;
						out_exp += 1;
					} else {
						q += 1;
					}
				}
				Status::INEXACT
			};

			let biased = (out_exp + 16383) as u128;
			let bits = (biased << 64) | u128::from(q);
			(X87DoubleExtended::from_bits(bits), status)
		}
	}
}

fn read_tbyte<M: Memory>(mem: &M, addr: u32) -> u128 {
	let mut buf = [0u8; 16];
	mem.read_bytes(addr, &mut buf[..10]);
	u128::from_le_bytes(buf)
}

fn write_tbyte<M: Memory>(mem: &mut M, addr: u32, bits: u128) {
	let bytes = bits.to_le_bytes();
	mem.write_bytes(addr, &bytes[..10]);
}

// Block helper ABI. Memory operations are emitted at their original fault
// sites, so the helper only touches the CPU. Pinned GPRs remain live.
pub(crate) const FLD32: u32 = 0;
pub(crate) const FCOMP32: u32 = 1;
pub(crate) const FNSTSW_AX: u32 = 2;

#[cfg(any(
	test,
	all(feature = "wowppc", target_arch = "powerpc", target_os = "windows")
))]
pub(crate) extern "C" fn block_x87(
	cpu: &mut CpuState,
	op: u32,
	addr: u32,
	bits: u32,
	ip: u32,
) -> u32 {
	cpu.tsc = cpu.tsc.wrapping_add(1);
	if op == FNSTSW_AX {
		return u32::from(cpu.fpu.status_word());
	}
	let (bits, status) = f32_to_x87_bits(bits);
	cpu.fpu.record_status(status);
	if op == FLD32 {
		cpu.fpu.push_bits(bits);
	} else {
		if cpu.fpu.check_non_empty(0) {
			cpu.set_cmp_cc(cpu.fpu.st(0), X87DoubleExtended::from_bits(bits), false);
		} else {
			cpu.fpu.set_cc(true, true, false, true);
		}
		cpu.fpu.pop();
	}
	cpu.fpu.fip = ip;
	cpu.fpu.fcs = cpu.cs;
	cpu.fpu.fdp = addr;
	cpu.fpu.fds = cpu.ds;
	0
}

impl CpuState {
	pub(crate) fn exec_x87<M: Memory>(&mut self, instr: &Instruction, mem: &mut M) -> bool {
		let m = instr.mnemonic();
		let next_eip = instr.next_ip32();

		match m {
			Mnemonic::Wait | Mnemonic::Fnop => {}

			Mnemonic::Finit | Mnemonic::Fninit => {
				self.fpu.finit();
			}
			Mnemonic::Fclex | Mnemonic::Fnclex => {
				self.fpu.sw_flags &= !(SW_IE | SW_DE | SW_ZE | SW_OE | SW_UE | SW_PE | SW_SF);
			}
			Mnemonic::Fldcw => {
				let addr = self.linear_addr(instr);
				self.fpu.cw = mem.read_u16(addr);
			}
			Mnemonic::Fstcw | Mnemonic::Fnstcw => {
				let addr = self.linear_addr(instr);
				mem.write_u16(addr, self.fpu.cw);
			}
			Mnemonic::Fstsw | Mnemonic::Fnstsw => {
				let sw = self.fpu.status_word();
				if instr.op0_kind() == OpKind::Register {
					self.write_reg(Register::AX, u32::from(sw));
				} else {
					let addr = self.linear_addr(instr);
					mem.write_u16(addr, sw);
				}
			}
			Mnemonic::Fincstp => {
				self.fpu.top = self.fpu.top.wrapping_add(1) & 7;
				self.fpu.sw_flags &= !SW_C1;
			}
			Mnemonic::Fdecstp => {
				self.fpu.top = self.fpu.top.wrapping_sub(1) & 7;
				self.fpu.sw_flags &= !SW_C1;
			}
			Mnemonic::Ffree => {
				let i = st_index(instr.op0_register());
				let p = self.fpu.phys(i);
				self.fpu.tags[p] = TAG_EMPTY;
			}
			Mnemonic::Ffreep => {
				let i = st_index(instr.op0_register());
				let p = self.fpu.phys(i);
				self.fpu.tags[p] = TAG_EMPTY;
				self.fpu.pop();
			}

			// Environment / state save & restore
			Mnemonic::Fstenv | Mnemonic::Fnstenv => {
				let addr = self.linear_addr(instr);
				self.store_fpu_env(mem, addr, instr.memory_size() == MemorySize::FpuEnv14);
				// Intel SDM: FSTENV masks all exceptions after saving.
				self.fpu.cw |= 0x3F;
			}
			Mnemonic::Fldenv => {
				let addr = self.linear_addr(instr);
				self.load_fpu_env(mem, addr, instr.memory_size() == MemorySize::FpuEnv14);
			}
			Mnemonic::Fsave | Mnemonic::Fnsave => {
				let addr = self.linear_addr(instr);
				let is16 = instr.memory_size() == MemorySize::FpuState94;
				self.store_fpu_env(mem, addr, is16);
				let reg_off = if is16 { 14 } else { 28 };
				for st in 0..8u8 {
					write_tbyte(
						mem,
						addr.wrapping_add(reg_off + u32::from(st) * 10),
						self.fpu.st_bits(st),
					);
				}
				self.fpu.finit();
			}
			Mnemonic::Frstor => {
				let addr = self.linear_addr(instr);
				let is16 = instr.memory_size() == MemorySize::FpuState94;
				self.load_fpu_env(mem, addr, is16);
				let reg_off = if is16 { 14 } else { 28 };
				for st in 0..8u8 {
					let bits = read_tbyte(mem, addr.wrapping_add(reg_off + u32::from(st) * 10));
					let p = self.fpu.phys(st);
					self.fpu.regs[p] = bits;
				}
			}
			Mnemonic::Fxsave => {
				let addr = self.linear_addr(instr);
				self.exec_fxsave(mem, addr);
			}
			Mnemonic::Fxrstor => {
				let addr = self.linear_addr(instr);
				self.exec_fxrstor(mem, addr);
			}

			// Loads
			Mnemonic::Fld => {
				if instr.op0_kind() == OpKind::Register {
					let i = st_index(instr.op0_register());
					if !self.fpu.check_non_empty(i) {
						self.fpu.push_bits(X87_INDEFINITE_BITS);
					} else {
						let bits = self.fpu.st_bits(i);
						self.fpu.push_bits(bits);
					}
				} else {
					let addr = self.linear_addr(instr);
					match instr.memory_size() {
						MemorySize::Float32 => {
							let (bits, st) = f32_to_x87_bits(mem.read_u32(addr));
							self.fpu.record_status(st);
							self.fpu.push_bits(bits);
						}
						MemorySize::Float64 => {
							let (v, st) = f64_to_x87(mem.read_u64(addr));
							self.fpu.record_status(st);
							self.fpu.push(v);
						}
						_ => {
							let bits = read_tbyte(mem, addr);
							self.fpu.push_bits(bits);
						}
					}
				}
			}
			Mnemonic::Fild => {
				let addr = self.linear_addr(instr);
				let bits = match instr.memory_size() {
					MemorySize::Int16 => i32_to_x87_bits(i32::from(mem.read_u16(addr) as i16)),
					MemorySize::Int32 => i32_to_x87_bits(mem.read_u32(addr) as i32),
					_ => X87DoubleExtended::from_i128(i128::from(mem.read_u64(addr) as i64))
						.value
						.to_bits(),
				};
				self.fpu.push_bits(bits);
			}
			Mnemonic::Fbld => {
				let addr = self.linear_addr(instr);
				let mut bytes = [0u8; 10];
				mem.read_bytes(addr, &mut bytes);
				let mut acc = 0i128;
				for &b in bytes[..9].iter().rev() {
					acc = acc * 10 + i128::from((b >> 4) & 0xF);
					acc = acc * 10 + i128::from(b & 0xF);
				}
				let mut v = X87DoubleExtended::from_i128(acc).value;
				if (bytes[9] & 0x80) != 0 {
					v = -v;
				}
				self.fpu.push(v);
			}

			// Constants
			Mnemonic::Fld1 => self.fpu.push_bits(X87_ONE_BITS),
			Mnemonic::Fldz => self.fpu.push_bits(0),
			Mnemonic::Fldpi => self.fpu.push_bits(X87_PI_BITS),
			Mnemonic::Fldl2t => self.fpu.push_bits(X87_L2T_BITS),
			Mnemonic::Fldl2e => self.fpu.push_bits(X87_L2E_BITS),
			Mnemonic::Fldlg2 => self.fpu.push_bits(X87_LG2_BITS),
			Mnemonic::Fldln2 => self.fpu.push_bits(X87_LN2_BITS),

			// Stores
			Mnemonic::Fst | Mnemonic::Fstp | Mnemonic::Fstpnce => {
				let pop = m != Mnemonic::Fst;
				let round = self.fpu.rounding_mode();
				if instr.op0_kind() == OpKind::Register {
					let i = st_index(instr.op0_register());
					let bits = if self.fpu.check_non_empty(0) {
						self.fpu.st_bits(0)
					} else {
						X87_INDEFINITE_BITS
					};
					self.fpu.set_st_bits(i, bits);
				} else {
					let addr = self.linear_addr(instr);
					let raw = if self.fpu.check_non_empty(0) {
						self.fpu.st_bits(0)
					} else {
						X87_INDEFINITE_BITS
					};
					match instr.memory_size() {
						MemorySize::Float32 => {
							let (bits, st) = x87_bits_to_f32(raw, round);
							self.fpu.record_status(st);
							mem.write_u32(addr, bits);
						}
						MemorySize::Float64 => {
							let (bits, st) = x87_to_f64(X87DoubleExtended::from_bits(raw), round);
							self.fpu.record_status(st);
							mem.write_u64(addr, bits);
						}
						_ => write_tbyte(mem, addr, raw),
					}
				}
				if pop {
					self.fpu.pop();
				}
			}
			Mnemonic::Fist | Mnemonic::Fistp | Mnemonic::Fisttp => {
				let pop = m != Mnemonic::Fist;
				let round = if m == Mnemonic::Fisttp {
					Round::TowardZero
				} else {
					self.fpu.rounding_mode()
				};
				let addr = self.linear_addr(instr);
				let empty = !self.fpu.check_non_empty(0);
				let val = self.fpu.st(0);
				match instr.memory_size() {
					MemorySize::Int16 => {
						let out = if empty || !val.is_finite() {
							self.fpu.sw_flags |= SW_IE;
							i16::MIN as u16
						} else {
							let mut exact = true;
							let r = val.to_i128_r(16, round, &mut exact);
							if r.status.contains(Status::INVALID_OP) {
								self.fpu.sw_flags |= SW_IE;
								i16::MIN as u16
							} else {
								self.fpu.record_status(r.status);
								r.value as i16 as u16
							}
						};
						mem.write_u16(addr, out);
					}
					MemorySize::Int32 => {
						let out = if empty || !val.is_finite() {
							self.fpu.sw_flags |= SW_IE;
							i32::MIN as u32
						} else {
							let mut exact = true;
							let r = val.to_i128_r(32, round, &mut exact);
							if r.status.contains(Status::INVALID_OP) {
								self.fpu.sw_flags |= SW_IE;
								i32::MIN as u32
							} else {
								self.fpu.record_status(r.status);
								r.value as i32 as u32
							}
						};
						mem.write_u32(addr, out);
					}
					_ => {
						let out = if empty || !val.is_finite() {
							self.fpu.sw_flags |= SW_IE;
							i64::MIN as u64
						} else {
							let mut exact = true;
							let r = val.to_i128_r(64, round, &mut exact);
							if r.status.contains(Status::INVALID_OP) {
								self.fpu.sw_flags |= SW_IE;
								i64::MIN as u64
							} else {
								self.fpu.record_status(r.status);
								r.value as i64 as u64
							}
						};
						mem.write_u64(addr, out);
					}
				}
				if pop {
					self.fpu.pop();
				}
			}
			Mnemonic::Fbstp => {
				let addr = self.linear_addr(instr);
				let round = self.fpu.rounding_mode();
				let empty = !self.fpu.check_non_empty(0);
				let val = self.fpu.st(0);
				let mut out = [0u8; 10];
				let mut indef = empty || !val.is_finite();
				if !indef {
					let mut exact = true;
					let r = val.to_i128_r(64, round, &mut exact);
					let mag = r.value.unsigned_abs();
					if r.status.contains(Status::INVALID_OP) || mag > 999_999_999_999_999_999 {
						indef = true;
					} else {
						self.fpu.record_status(r.status);
						let mut n = mag;
						for slot in &mut out[..9] {
							let lo = (n % 10) as u8;
							n /= 10;
							let hi = (n % 10) as u8;
							n /= 10;
							*slot = (hi << 4) | lo;
						}
						if val.is_negative() {
							out[9] = 0x80;
						}
					}
				}
				if indef {
					self.fpu.sw_flags |= SW_IE;
					out = [0, 0, 0, 0, 0, 0, 0, 0, 0xC0, 0xFF];
				}
				mem.write_bytes(addr, &out);
				self.fpu.pop();
			}

			// Exchange & conditional move
			Mnemonic::Fxch => {
				let i = if instr.op_count() >= 2 {
					st_index(instr.op1_register())
				} else {
					1
				};
				let p0 = self.fpu.phys(0);
				let pi = self.fpu.phys(i);
				self.fpu.regs.swap(p0, pi);
				self.fpu.tags.swap(p0, pi);
				self.fpu.sw_flags &= !SW_C1;
			}
			Mnemonic::Fcmovb
			| Mnemonic::Fcmove
			| Mnemonic::Fcmovbe
			| Mnemonic::Fcmovu
			| Mnemonic::Fcmovnb
			| Mnemonic::Fcmovne
			| Mnemonic::Fcmovnbe
			| Mnemonic::Fcmovnu => {
				let cond = match m {
					Mnemonic::Fcmovb => (self.eflags & CF) != 0,
					Mnemonic::Fcmove => (self.eflags & ZF) != 0,
					Mnemonic::Fcmovbe => (self.eflags & (CF | ZF)) != 0,
					Mnemonic::Fcmovu => (self.eflags & PF) != 0,
					Mnemonic::Fcmovnb => (self.eflags & CF) == 0,
					Mnemonic::Fcmovne => (self.eflags & ZF) == 0,
					Mnemonic::Fcmovnbe => (self.eflags & (CF | ZF)) == 0,
					Mnemonic::Fcmovnu => (self.eflags & PF) == 0,
					_ => unreachable!(),
				};
				if cond {
					let i = st_index(instr.op1_register());
					if self.fpu.check_non_empty(i) {
						let bits = self.fpu.st_bits(i);
						self.fpu.set_st_bits(0, bits);
					} else {
						self.fpu.set_st_bits(0, X87_INDEFINITE_BITS);
					}
				}
			}

			// Binary arithmetic
			Mnemonic::Fadd | Mnemonic::Faddp | Mnemonic::Fiadd => {
				self.exec_fpu_binop(instr, mem, FpuBinOp::Add, m == Mnemonic::Faddp);
			}
			Mnemonic::Fsub | Mnemonic::Fsubp | Mnemonic::Fisub => {
				self.exec_fpu_binop(instr, mem, FpuBinOp::Sub, m == Mnemonic::Fsubp);
			}
			Mnemonic::Fsubr | Mnemonic::Fsubrp | Mnemonic::Fisubr => {
				self.exec_fpu_binop(instr, mem, FpuBinOp::SubR, m == Mnemonic::Fsubrp);
			}
			Mnemonic::Fmul | Mnemonic::Fmulp | Mnemonic::Fimul => {
				self.exec_fpu_binop(instr, mem, FpuBinOp::Mul, m == Mnemonic::Fmulp);
			}
			Mnemonic::Fdiv | Mnemonic::Fdivp | Mnemonic::Fidiv => {
				self.exec_fpu_binop(instr, mem, FpuBinOp::Div, m == Mnemonic::Fdivp);
			}
			Mnemonic::Fdivr | Mnemonic::Fdivrp | Mnemonic::Fidivr => {
				self.exec_fpu_binop(instr, mem, FpuBinOp::DivR, m == Mnemonic::Fdivrp);
			}

			// Unary & special arithmetic
			Mnemonic::Fabs => {
				if self.fpu.check_non_empty(0) {
					let bits = self.fpu.st_bits(0) & !(1u128 << 79);
					self.fpu.set_st_bits(0, bits);
				}
				self.fpu.sw_flags &= !SW_C1;
			}
			Mnemonic::Fchs => {
				if self.fpu.check_non_empty(0) {
					let bits = self.fpu.st_bits(0) ^ (1u128 << 79);
					self.fpu.set_st_bits(0, bits);
				}
				self.fpu.sw_flags &= !SW_C1;
			}
			Mnemonic::Fsqrt => {
				if self.fpu.check_non_empty(0) {
					let round = self.fpu.rounding_mode();
					let (val, st) = x87_sqrt(self.fpu.st(0), round);
					self.fpu.record_status(st);
					let val = self.fpu.apply_pc(val, round);
					self.fpu.set_st(0, val);
				} else {
					self.fpu.set_st_bits(0, X87_INDEFINITE_BITS);
				}
			}
			Mnemonic::Frndint => {
				if self.fpu.check_non_empty(0) {
					let round = self.fpu.rounding_mode();
					let res = self.fpu.st(0).round_to_integral(round);
					self.fpu.record_status(res.status);
					self.fpu.set_st(0, res.value);
				} else {
					self.fpu.set_st_bits(0, X87_INDEFINITE_BITS);
				}
			}
			Mnemonic::Fscale => {
				self.exec_fscale();
			}
			Mnemonic::Fxtract => {
				self.exec_fxtract();
			}
			Mnemonic::Fprem => {
				self.exec_fprem(false);
			}
			Mnemonic::Fprem1 => {
				self.exec_fprem(true);
			}

			// Comparisons
			Mnemonic::Fcom
			| Mnemonic::Fcomp
			| Mnemonic::Fcompp
			| Mnemonic::Fucom
			| Mnemonic::Fucomp
			| Mnemonic::Fucompp
			| Mnemonic::Ficom
			| Mnemonic::Ficomp => {
				self.exec_fcom(instr, mem);
			}
			Mnemonic::Fcomi | Mnemonic::Fcomip | Mnemonic::Fucomi | Mnemonic::Fucomip => {
				let i = st_index(instr.op1_register());
				let quiet = matches!(m, Mnemonic::Fucomi | Mnemonic::Fucomip);
				self.exec_fcomi(i, quiet);
				if matches!(m, Mnemonic::Fcomip | Mnemonic::Fucomip) {
					self.fpu.pop();
				}
			}
			Mnemonic::Ftst => {
				if self.fpu.check_non_empty(0) {
					let a = self.fpu.st(0);
					self.set_cmp_cc(a, X87DoubleExtended::ZERO, false);
				} else {
					self.fpu.set_cc(true, true, false, true);
				}
			}
			Mnemonic::Fxam => {
				let bits = self.fpu.st_bits(0);
				let neg = (bits & (1u128 << 79)) != 0;
				if self.fpu.is_empty(0) {
					self.fpu.set_cc(true, false, neg, true);
				} else {
					let v = X87DoubleExtended::from_bits(bits);
					match v.category() {
						Category::NaN => self.fpu.set_cc(false, false, neg, true),
						Category::Infinity => self.fpu.set_cc(false, true, neg, true),
						Category::Zero => self.fpu.set_cc(true, false, neg, false),
						Category::Normal => {
							if v.is_denormal() {
								self.fpu.set_cc(true, true, neg, false);
							} else {
								self.fpu.set_cc(false, true, neg, false);
							}
						}
					}
				}
			}

			// Transcendentals
			Mnemonic::Fsin => self.exec_trig(TrigOp::Sin),
			Mnemonic::Fcos => self.exec_trig(TrigOp::Cos),
			Mnemonic::Fsincos => self.exec_trig(TrigOp::SinCos),
			Mnemonic::Fptan => self.exec_trig(TrigOp::Tan),
			Mnemonic::Fpatan => {
				if self.fpu.check_non_empty(0) && self.fpu.check_non_empty(1) {
					let x = x87_to_f64_lossy(self.fpu.st(0));
					let y = x87_to_f64_lossy(self.fpu.st(1));
					let res = libm::atan2(y, x);
					self.fpu.set_st(1, f64_to_x87_exact(res));
					self.fpu.pop();
				}
			}
			Mnemonic::F2xm1 => {
				if self.fpu.check_non_empty(0) {
					let v = self.fpu.st(0);
					let res = if v.is_zero() {
						v
					} else {
						let x = x87_to_f64_lossy(v);
						f64_to_x87_exact(libm::expm1(x * core::f64::consts::LN_2))
					};
					self.fpu.set_st(0, res);
				}
			}
			Mnemonic::Fyl2x => {
				if self.fpu.check_non_empty(0) && self.fpu.check_non_empty(1) {
					let x = x87_to_f64_lossy(self.fpu.st(0));
					let y = x87_to_f64_lossy(self.fpu.st(1));
					let res = y * libm::log2(x);
					self.fpu.set_st(1, f64_to_x87_exact(res));
					self.fpu.pop();
				}
			}
			Mnemonic::Fyl2xp1 => {
				if self.fpu.check_non_empty(0) && self.fpu.check_non_empty(1) {
					let x = x87_to_f64_lossy(self.fpu.st(0));
					let y = x87_to_f64_lossy(self.fpu.st(1));
					let res = y * (libm::log1p(x) * core::f64::consts::LOG2_E);
					self.fpu.set_st(1, f64_to_x87_exact(res));
					self.fpu.pop();
				}
			}

			_ => return false,
		}

		// Record last FPU instruction/data pointers for non-control FPU ops.
		if !matches!(
			m,
			Mnemonic::Wait
				| Mnemonic::Finit
				| Mnemonic::Fninit
				| Mnemonic::Fclex
				| Mnemonic::Fnclex
				| Mnemonic::Fldcw
				| Mnemonic::Fstcw
				| Mnemonic::Fnstcw
				| Mnemonic::Fstsw
				| Mnemonic::Fnstsw
				| Mnemonic::Fstenv
				| Mnemonic::Fnstenv
				| Mnemonic::Fldenv
				| Mnemonic::Fsave
				| Mnemonic::Fnsave
				| Mnemonic::Frstor
				| Mnemonic::Fxsave
				| Mnemonic::Fxrstor
		) {
			self.fpu.fip = self.eip;
			self.fpu.fcs = self.cs;
			if instr.op_count() > 0 && instr.op0_kind() == OpKind::Memory {
				self.fpu.fdp = self.linear_addr(instr);
				self.fpu.fds = self.ds;
			}
		}

		self.eip = next_eip;
		true
	}

	fn read_fpu_mem_src<M: Memory>(&mut self, instr: &Instruction, mem: &M) -> X87DoubleExtended {
		let addr = self.linear_addr(instr);
		match instr.memory_size() {
			MemorySize::Float32 => {
				let (bits, st) = f32_to_x87_bits(mem.read_u32(addr));
				self.fpu.record_status(st);
				X87DoubleExtended::from_bits(bits)
			}
			MemorySize::Float64 => {
				let (v, st) = f64_to_x87(mem.read_u64(addr));
				self.fpu.record_status(st);
				v
			}
			MemorySize::Int16 => {
				X87DoubleExtended::from_i128(i128::from(mem.read_u16(addr) as i16)).value
			}
			MemorySize::Int32 => {
				X87DoubleExtended::from_i128(i128::from(mem.read_u32(addr) as i32)).value
			}
			_ => X87DoubleExtended::from_bits(read_tbyte(mem, addr)),
		}
	}

	fn exec_fpu_binop<M: Memory>(&mut self, instr: &Instruction, mem: &M, op: FpuBinOp, pop: bool) {
		let round = self.fpu.rounding_mode();
		let (dst_idx, lhs, rhs) = if instr.op_count() == 1 {
			let rhs = self.read_fpu_mem_src(instr, mem);
			let ok = self.fpu.check_non_empty(0);
			let lhs = if ok {
				self.fpu.st(0)
			} else {
				X87DoubleExtended::from_bits(X87_INDEFINITE_BITS)
			};
			(0u8, lhs, rhs)
		} else {
			let dst = st_index(instr.op0_register());
			let src = st_index(instr.op1_register());
			let ok0 = self.fpu.check_non_empty(dst);
			let ok1 = self.fpu.check_non_empty(src);
			let lhs = if ok0 {
				self.fpu.st(dst)
			} else {
				X87DoubleExtended::from_bits(X87_INDEFINITE_BITS)
			};
			let rhs = if ok1 {
				self.fpu.st(src)
			} else {
				X87DoubleExtended::from_bits(X87_INDEFINITE_BITS)
			};
			(dst, lhs, rhs)
		};

		let res = match op {
			FpuBinOp::Add => lhs.add_r(rhs, round),
			FpuBinOp::Sub => lhs.sub_r(rhs, round),
			FpuBinOp::SubR => rhs.sub_r(lhs, round),
			FpuBinOp::Mul => lhs.mul_r(rhs, round),
			FpuBinOp::Div => lhs.div_r(rhs, round),
			FpuBinOp::DivR => rhs.div_r(lhs, round),
		};
		self.fpu.record_status(res.status);
		let out = self.fpu.apply_pc(res.value, round);
		self.fpu.set_st(dst_idx, out);
		if pop {
			self.fpu.pop();
		}
	}

	fn set_cmp_cc(&mut self, a: X87DoubleExtended, b: X87DoubleExtended, unordered_quiet: bool) {
		if a.is_nan() || b.is_nan() {
			if !unordered_quiet || a.is_signaling() || b.is_signaling() {
				self.fpu.sw_flags |= SW_IE;
			}
			self.fpu.set_cc(true, true, false, true);
			return;
		}
		match a.partial_cmp(&b) {
			Some(core::cmp::Ordering::Greater) => self.fpu.set_cc(false, false, false, false),
			Some(core::cmp::Ordering::Less) => self.fpu.set_cc(false, false, false, true),
			Some(core::cmp::Ordering::Equal) => self.fpu.set_cc(true, false, false, false),
			None => self.fpu.set_cc(true, true, false, true),
		}
	}

	fn exec_fcom<M: Memory>(&mut self, instr: &Instruction, mem: &M) {
		let m = instr.mnemonic();
		let quiet = matches!(m, Mnemonic::Fucom | Mnemonic::Fucomp | Mnemonic::Fucompp);
		let pops = match m {
			Mnemonic::Fcompp | Mnemonic::Fucompp => 2,
			Mnemonic::Fcomp | Mnemonic::Fucomp | Mnemonic::Ficomp => 1,
			_ => 0,
		};

		let b_opt = if instr.op_count() == 0 {
			if self.fpu.check_non_empty(1) {
				Some(self.fpu.st(1))
			} else {
				None
			}
		} else if instr.op0_kind() == OpKind::Memory {
			Some(self.read_fpu_mem_src(instr, mem))
		} else {
			let idx = if instr.op_count() >= 2 {
				st_index(instr.op1_register())
			} else {
				st_index(instr.op0_register())
			};
			if self.fpu.check_non_empty(idx) {
				Some(self.fpu.st(idx))
			} else {
				None
			}
		};

		let a_ok = self.fpu.check_non_empty(0);
		if let (true, Some(b)) = (a_ok, b_opt) {
			let a = self.fpu.st(0);
			self.set_cmp_cc(a, b, quiet);
		} else {
			self.fpu.set_cc(true, true, false, true);
		}

		for _ in 0..pops {
			self.fpu.pop();
		}
	}

	fn exec_fcomi(&mut self, i: u8, quiet: bool) {
		self.eflags &= !(CF | PF | ZF);
		self.fpu.sw_flags &= !SW_C1;
		if !self.fpu.check_non_empty(0) || !self.fpu.check_non_empty(i) {
			self.eflags |= CF | PF | ZF;
			return;
		}
		let a = self.fpu.st(0);
		let b = self.fpu.st(i);
		if a.is_nan() || b.is_nan() {
			if !quiet || a.is_signaling() || b.is_signaling() {
				self.fpu.sw_flags |= SW_IE;
			}
			self.eflags |= CF | PF | ZF;
			return;
		}
		match a.partial_cmp(&b) {
			Some(core::cmp::Ordering::Greater) => {}
			Some(core::cmp::Ordering::Less) => self.eflags |= CF,
			Some(core::cmp::Ordering::Equal) => self.eflags |= ZF,
			None => self.eflags |= CF | PF | ZF,
		}
	}

	fn exec_fscale(&mut self) {
		if !self.fpu.check_non_empty(0) || !self.fpu.check_non_empty(1) {
			self.fpu.set_st_bits(0, X87_INDEFINITE_BITS);
			return;
		}
		let round = self.fpu.rounding_mode();
		let a = self.fpu.st(0);
		let b = self.fpu.st(1);
		if a.is_nan() || b.is_nan() {
			let nan = if a.is_nan() { a } else { b };
			self.fpu.set_st(0, nan);
			return;
		}
		if b.is_infinite() {
			if b.is_negative() {
				if a.is_infinite() {
					self.fpu.sw_flags |= SW_IE;
					self.fpu.set_st_bits(0, X87_INDEFINITE_BITS);
				} else {
					self.fpu.set_st(0, X87DoubleExtended::ZERO.copy_sign(a));
				}
			} else if a.is_zero() {
				self.fpu.sw_flags |= SW_IE;
				self.fpu.set_st_bits(0, X87_INDEFINITE_BITS);
			} else {
				self.fpu.set_st(0, X87DoubleExtended::INFINITY.copy_sign(a));
			}
			return;
		}
		let mut exact = true;
		let exp_r = b.to_i128_r(32, Round::TowardZero, &mut exact);
		let shift = if exp_r.status.contains(Status::INVALID_OP) {
			if b.is_negative() { -32768 } else { 32768 }
		} else {
			(exp_r.value as i32).clamp(-32768, 32768)
		};
		let out = a.scalbn_r(shift, round);
		self.fpu.set_st(0, out);
	}

	fn exec_fxtract(&mut self) {
		if !self.fpu.check_non_empty(0) {
			self.fpu.set_st_bits(0, X87_INDEFINITE_BITS);
			self.fpu.push_bits(X87_INDEFINITE_BITS);
			return;
		}
		let v = self.fpu.st(0);
		match v.ilogb() {
			IEK_NAN => {
				self.fpu.push(v);
			}
			IEK_ZERO => {
				self.fpu.sw_flags |= SW_ZE;
				self.fpu.set_st(0, -X87DoubleExtended::INFINITY);
				self.fpu.push(v);
			}
			IEK_INF => {
				self.fpu.set_st(0, X87DoubleExtended::INFINITY);
				self.fpu.push(v);
			}
			exp => {
				let sig = v.scalbn(-exp);
				self.fpu
					.set_st(0, X87DoubleExtended::from_i128(i128::from(exp)).value);
				self.fpu.push(sig);
			}
		}
	}

	fn exec_fprem(&mut self, ieee_nearest: bool) {
		if !self.fpu.check_non_empty(0) || !self.fpu.check_non_empty(1) {
			self.fpu.set_st_bits(0, X87_INDEFINITE_BITS);
			return;
		}
		let a = self.fpu.st(0);
		let b = self.fpu.st(1);
		if a.is_nan() || b.is_nan() || a.is_infinite() || b.is_zero() {
			self.fpu.sw_flags |= SW_IE;
			let res = if ieee_nearest {
				a.ieee_rem(b)
			} else {
				a.c_fmod(b)
			};
			self.fpu.set_st(0, res.value);
			self.fpu.sw_flags &= !SW_C2;
			return;
		}
		if a.is_zero() || b.is_infinite() {
			self.fpu.set_cc(false, false, false, false);
			return;
		}
		// Reduce modulo 8*|b| first so the final quotient fits in 0..=8 and
		// yields exact low 3 quotient bits (C0=Q2, C3=Q1, C1=Q0) regardless of
		// exponent difference.
		let b8 = b.scalbn(3);
		let a_red = if b8.is_finite() {
			a.c_fmod(b8).value
		} else {
			a
		};
		let rem = if ieee_nearest {
			a_red.ieee_rem(b)
		} else {
			a_red.c_fmod(b)
		};
		self.fpu.record_status(rem.status);
		let q_val = a_red
			.sub_r(rem.value, Round::NearestTiesToEven)
			.value
			.div_r(b, Round::NearestTiesToEven)
			.value;
		let mut exact = true;
		let q_int = q_val
			.to_i128_r(32, Round::NearestTiesToEven, &mut exact)
			.value
			.unsigned_abs() as u32;
		self.fpu.set_st(0, rem.value);
		self.fpu
			.set_cc((q_int & 2) != 0, false, (q_int & 1) != 0, (q_int & 4) != 0);
	}

	fn exec_trig(&mut self, op: TrigOp) {
		if !self.fpu.check_non_empty(0) {
			self.fpu.set_st_bits(0, X87_INDEFINITE_BITS);
			return;
		}
		let v = self.fpu.st(0);
		if v.is_nan() {
			self.fpu.sw_flags &= !SW_C2;
			return;
		}
		if v.is_infinite() {
			self.fpu.sw_flags |= SW_IE;
			self.fpu.sw_flags &= !SW_C2;
			self.fpu.set_st_bits(0, X87_INDEFINITE_BITS);
			return;
		}
		// Intel SDM: |ST(0)| >= 2^63 sets C2=1 and leaves ST(0) untouched.
		if !v.is_zero() && v.ilogb() >= 63 {
			self.fpu.sw_flags |= SW_C2;
			return;
		}
		self.fpu.sw_flags &= !SW_C2;
		let x = x87_to_f64_lossy(v);
		match op {
			TrigOp::Sin => self.fpu.set_st(0, f64_to_x87_exact(libm::sin(x))),
			TrigOp::Cos => self.fpu.set_st(0, f64_to_x87_exact(libm::cos(x))),
			TrigOp::SinCos => {
				let (s, c) = libm::sincos(x);
				self.fpu.set_st(0, f64_to_x87_exact(s));
				self.fpu.push(f64_to_x87_exact(c));
			}
			TrigOp::Tan => {
				self.fpu.set_st(0, f64_to_x87_exact(libm::tan(x)));
				self.fpu.push_bits(X87_ONE_BITS);
			}
		}
	}

	fn store_fpu_env<M: Memory>(&self, mem: &mut M, addr: u32, is16: bool) {
		let cw = self.fpu.cw;
		let sw = self.fpu.status_word();
		let tw = self.fpu.tag_word();
		if is16 {
			mem.write_u16(addr, cw);
			mem.write_u16(addr.wrapping_add(2), sw);
			mem.write_u16(addr.wrapping_add(4), tw);
			mem.write_u16(addr.wrapping_add(6), self.fpu.fip as u16);
			mem.write_u16(addr.wrapping_add(8), self.fpu.fcs);
			mem.write_u16(addr.wrapping_add(10), self.fpu.fdp as u16);
			mem.write_u16(addr.wrapping_add(12), self.fpu.fds);
		} else {
			mem.write_u32(addr, 0xFFFF_0000 | u32::from(cw));
			mem.write_u32(addr.wrapping_add(4), 0xFFFF_0000 | u32::from(sw));
			mem.write_u32(addr.wrapping_add(8), 0xFFFF_0000 | u32::from(tw));
			mem.write_u32(addr.wrapping_add(12), self.fpu.fip);
			mem.write_u32(
				addr.wrapping_add(16),
				(u32::from(self.fpu.fop & 0x07FF) << 16) | u32::from(self.fpu.fcs),
			);
			mem.write_u32(addr.wrapping_add(20), self.fpu.fdp);
			mem.write_u32(addr.wrapping_add(24), 0xFFFF_0000 | u32::from(self.fpu.fds));
		}
	}

	fn load_fpu_env<M: Memory>(&mut self, mem: &M, addr: u32, is16: bool) {
		if is16 {
			self.fpu.cw = mem.read_u16(addr);
			self.fpu.set_status_word(mem.read_u16(addr.wrapping_add(2)));
			self.fpu.set_tag_word(mem.read_u16(addr.wrapping_add(4)));
			self.fpu.fip = u32::from(mem.read_u16(addr.wrapping_add(6)));
			self.fpu.fcs = mem.read_u16(addr.wrapping_add(8));
			self.fpu.fdp = u32::from(mem.read_u16(addr.wrapping_add(10)));
			self.fpu.fds = mem.read_u16(addr.wrapping_add(12));
		} else {
			self.fpu.cw = mem.read_u32(addr) as u16;
			self.fpu
				.set_status_word(mem.read_u32(addr.wrapping_add(4)) as u16);
			self.fpu
				.set_tag_word(mem.read_u32(addr.wrapping_add(8)) as u16);
			self.fpu.fip = mem.read_u32(addr.wrapping_add(12));
			let cs_op = mem.read_u32(addr.wrapping_add(16));
			self.fpu.fcs = cs_op as u16;
			self.fpu.fop = ((cs_op >> 16) & 0x07FF) as u16;
			self.fpu.fdp = mem.read_u32(addr.wrapping_add(20));
			self.fpu.fds = mem.read_u32(addr.wrapping_add(24)) as u16;
		}
	}

	fn exec_fxsave<M: Memory>(&self, mem: &mut M, addr: u32) {
		mem.write_u16(addr, self.fpu.cw);
		mem.write_u16(addr.wrapping_add(2), self.fpu.status_word());
		mem.write_u8(addr.wrapping_add(4), self.fpu.abridged_tag_word());
		mem.write_u8(addr.wrapping_add(5), 0);
		mem.write_u16(addr.wrapping_add(6), self.fpu.fop);
		mem.write_u32(addr.wrapping_add(8), self.fpu.fip);
		mem.write_u16(addr.wrapping_add(12), self.fpu.fcs);
		mem.write_u16(addr.wrapping_add(14), 0);
		mem.write_u32(addr.wrapping_add(16), self.fpu.fdp);
		mem.write_u16(addr.wrapping_add(20), self.fpu.fds);
		mem.write_u16(addr.wrapping_add(22), 0);
		mem.write_u32(addr.wrapping_add(24), self.mxcsr);
		mem.write_u32(addr.wrapping_add(28), 0x0000_FFFF);
		for st in 0..8u8 {
			let off = 32 + u32::from(st) * 16;
			write_tbyte(mem, addr.wrapping_add(off), self.fpu.st_bits(st));
		}
		for (i, &val) in self.xmm.iter().enumerate() {
			let off = 160 + (i as u32) * 16;
			mem.write_u128(addr.wrapping_add(off), val);
		}
	}

	fn exec_fxrstor<M: Memory>(&mut self, mem: &M, addr: u32) {
		self.fpu.cw = mem.read_u16(addr);
		self.fpu.set_status_word(mem.read_u16(addr.wrapping_add(2)));
		let ftw = mem.read_u8(addr.wrapping_add(4));
		self.fpu.fop = mem.read_u16(addr.wrapping_add(6));
		self.fpu.fip = mem.read_u32(addr.wrapping_add(8));
		self.fpu.fcs = mem.read_u16(addr.wrapping_add(12));
		self.fpu.fdp = mem.read_u32(addr.wrapping_add(16));
		self.fpu.fds = mem.read_u16(addr.wrapping_add(20));
		self.mxcsr = mem.read_u32(addr.wrapping_add(24)) & 0xFFFF;
		for st in 0..8u8 {
			let off = 32 + u32::from(st) * 16;
			let bits = read_tbyte(mem, addr.wrapping_add(off));
			let p = self.fpu.phys(st);
			self.fpu.regs[p] = bits;
		}
		self.fpu.set_abridged_tag_word(ftw);
		for (i, slot) in self.xmm.iter_mut().enumerate() {
			let off = 160 + (i as u32) * 16;
			*slot = mem.read_u128(addr.wrapping_add(off));
		}
	}
}

#[derive(Clone, Copy)]
enum FpuBinOp {
	Add,
	Sub,
	SubR,
	Mul,
	Div,
	DivR,
}

#[derive(Clone, Copy)]
enum TrigOp {
	Sin,
	Cos,
	SinCos,
	Tan,
}

#[cfg(test)]
mod tests {
	use super::{X87_ONE_BITS, f32_to_x87_bits, i32_to_x87_bits, x87_bits_to_f32};
	use rustc_apfloat::{
		Float, FloatConvert, Round, StatusAnd,
		ieee::{Single, X87DoubleExtended},
	};

	fn check_store(raw: u128) {
		for round in [
			Round::NearestTiesToEven,
			Round::TowardNegative,
			Round::TowardPositive,
			Round::TowardZero,
		] {
			let expected: StatusAnd<Single> =
				X87DoubleExtended::from_bits(raw).convert_r(round, &mut false);
			assert_eq!(
				x87_bits_to_f32(raw, round),
				(expected.value.to_bits() as u32, expected.status),
				"{raw:020x} {round:?}"
			);
		}
	}

	#[test]
	fn fld_and_fstp_single_match_apfloat() {
		for sign in [0, 1 << 31] {
			for exp in 0..=255 {
				for fraction in [0, 1, 0x35_4321, 0x40_0000, 0x7F_FFFF] {
					let bits = sign | (exp << 23) | fraction;
					let expected: StatusAnd<X87DoubleExtended> =
						Single::from_bits(u128::from(bits)).convert(&mut false);
					let (raw, status) = f32_to_x87_bits(bits);
					assert_eq!(
						(raw, status),
						(expected.value.to_bits(), expected.status),
						"{bits:08x}"
					);
					check_store(raw);
				}
			}
		}
	}

	#[test]
	fn fild_signed_dword_matches_apfloat() {
		for shift in 0..32 {
			let n = 1_i32 << shift;
			for value in [n.wrapping_sub(1), n, n.wrapping_add(1), n.wrapping_neg()] {
				let expected = X87DoubleExtended::from_i128(i128::from(value));
				let raw = i32_to_x87_bits(value);
				assert_eq!(raw, expected.value.to_bits(), "{value}");
				check_store(raw);
			}
		}
	}

	#[test]
	fn fstp_single_rounded_and_noncanonical_values_match_apfloat() {
		for raw in [
			X87_ONE_BITS + 1,
			X87_ONE_BITS + (1 << 39),   // halfway between adjacent f32s
			0x3F80_8000_0000_0000_0001, // below the f32 normal range
			0x407F_8000_0000_0000_0000, // above the f32 finite range
			0x3FFF_4000_0000_0000_0000, // missing explicit integer bit
			0x0000_8000_0000_0000_0000, // pseudo-denormal
			0x7FFF_8000_0000_0000_0001, // signaling NaN
		] {
			check_store(raw);
			check_store(raw | (1 << 79));
		}
	}
}
