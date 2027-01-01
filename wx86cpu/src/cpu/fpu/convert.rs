// SPDX-License-Identifier: GPL-2.0-only

use super::{
	FpuState, SW_C1, SW_DE, SW_IE, SW_PE, SW_SF, X87_BIAS, X87_INDEFINITE_BITS, f32_to_x87_bits,
	f64_to_x87, i32_to_x87_bits, x87_bits_to_f32, x87_to_f64,
};
use iced_x86::{MemorySize, Mnemonic};
use rustc_apfloat::{Float, Round, Status, ieee::X87DoubleExtended};

const BIAS_DIFF: u32 = X87_BIAS - 1023;
const FRACTION: u64 = (1 << 52) - 1;

impl FpuState {
	// FCOM(P) reports invalid before a denormal memory operand when
	// ST(0) is NaN. Do not clear a sticky DE from an earlier instruction.
	fn denormal_operand(&mut self, op: Mnemonic) {
		if matches!(op, Mnemonic::Fcom | Mnemonic::Fcomp)
			&& (self.is_empty(0) || self.st(0).is_nan())
		{
			return;
		}
		self.sw_flags |= SW_DE;
	}

	pub(super) fn load_bits(&mut self, op: Mnemonic, size: MemorySize, raw: u128) -> u128 {
		let (bits, status) = match size {
			MemorySize::Int16 => return i32_to_x87_bits(i32::from(raw as i16)),
			MemorySize::Int32 => return i32_to_x87_bits(raw as i32),
			MemorySize::Int64 => {
				return X87DoubleExtended::from_i128(i128::from(raw as i64))
					.value
					.to_bits();
			}
			MemorySize::Float32 => {
				if (1..0x0080_0000).contains(&(raw as u32 & 0x7fff_ffff)) {
					self.denormal_operand(op);
				}
				f32_to_x87_bits(raw as u32)
			}
			MemorySize::Float64 => {
				let exp = (raw >> 52) as u32 & 0x7ff;
				let sign = (raw & (1 << 63)) << 16;
				if (1..0x7ff).contains(&exp) {
					let sig = (raw as u64) << 11 | (1 << 63);
					return sign | (u128::from(exp + BIAS_DIFF) << 64) | u128::from(sig);
				}
				if exp == 0 {
					if raw as u64 & FRACTION == 0 {
						return sign;
					}
					self.denormal_operand(op);
				}
				let (v, status) = f64_to_x87(raw as u64);
				(v.to_bits(), status)
			}
			_ => return raw,
		};
		self.record_status(status);
		bits
	}

	// Return the pending status separately. Even a store that rounds or
	// encounters an empty stack can still fault writing its last byte.
	pub(super) fn store_bits(&self, size: MemorySize, truncate: bool) -> (u128, u16) {
		let empty = self.is_empty(0);
		let raw = if empty {
			X87_INDEFINITE_BITS
		} else {
			self.st_bits(0)
		};
		let mut sw = self.sw_flags & !SW_C1;
		if empty {
			sw |= SW_IE | SW_SF;
		}
		let round = if truncate {
			Round::TowardZero
		} else {
			self.rounding_mode()
		};
		let (bits, status) = match size {
			MemorySize::Float80 => return (raw, sw),
			MemorySize::Float32 => {
				let (bits, st) = x87_bits_to_f32(raw, round);
				if st.contains(Status::INEXACT) && f32_to_x87_bits(bits).0 > raw {
					sw |= SW_C1;
				}
				(u128::from(bits), st)
			}
			MemorySize::Float64 => {
				let exp = (raw >> 64) as u32 & 0x7fff;
				let biased = exp.wrapping_sub(BIAS_DIFF);
				let sign = (raw >> 16) & (1 << 63);
				let sig = raw as u64;
				if (1..0x7ff).contains(&biased) && sig >> 63 != 0 && sig & 0x7ff == 0 {
					return (
						sign | u128::from(biased) << 52 | u128::from((sig >> 11) & FRACTION),
						sw,
					);
				}
				if exp == 0 && sig == 0 {
					return (sign, sw);
				}
				let (bits, st) = x87_to_f64(X87DoubleExtended::from_bits(raw), round);
				if st.contains(Status::INEXACT) && f64_to_x87(bits).0.to_bits() > raw {
					sw |= SW_C1;
				}
				(u128::from(bits), st)
			}
			_ => {
				let width = match size {
					MemorySize::Int16 => 16,
					MemorySize::Int32 => 32,
					_ => 64,
				};
				if let Some((value, flags)) = small_integer(raw, width, round) {
					return (value as u128, sw | flags);
				}
				let val = X87DoubleExtended::from_bits(raw);
				let indefinite = 1 << (width - 1);
				if !val.is_finite() {
					return (indefinite, sw | SW_IE);
				}
				let r = val.to_i128_r(width, round, &mut false);
				if r.status.contains(Status::INVALID_OP) {
					return (indefinite, sw | SW_IE);
				}
				if r.status.contains(Status::INEXACT)
					&& r.value != 0
					&& X87DoubleExtended::from_i128(r.value).value.to_bits() > raw
				{
					sw |= SW_C1;
				}
				(r.value as u128, r.status)
			}
		};
		(bits, sw | Self::status_bits(status))
	}
}

// For common FIST conversions the whole integer part and the rounding
// bit live in the high word. The low word only contributes a sticky bit.
fn small_integer(raw: u128, width: usize, round: Round) -> Option<(i32, u16)> {
	let exp = ((raw >> 64) as u32 & 0x7fff).wrapping_sub(X87_BIAS);
	let hi = (raw >> 32) as u32;
	if exp > 30 || hi >> 31 == 0 {
		return None;
	}
	let negative = raw >> 79 != 0;
	let mut magnitude = hi >> (31 - exp);
	let tail = hi << (1 + exp) | u32::from(raw as u32 != 0);
	let mut flags = 0;
	if tail != 0 {
		let increment = match round {
			Round::NearestTiesToEven => {
				tail > 0x8000_0000 || (tail == 0x8000_0000 && magnitude & 1 != 0)
			}
			Round::TowardNegative => negative,
			Round::TowardPositive => !negative,
			Round::TowardZero => false,
			_ => return None,
		};
		magnitude += u32::from(increment);
		flags = if increment { SW_PE | SW_C1 } else { SW_PE };
	}
	if magnitude > i32::MAX as u32 || (width == 16 && magnitude > i16::MAX as u32) {
		return None;
	}
	let value = magnitude as i32;
	Some((if negative { -value } else { value }, flags))
}

#[cfg(test)]
mod tests {
	use super::{FpuState, SW_C1, SW_PE, X87_BIAS, small_integer};
	use rustc_apfloat::{Float, ieee::X87DoubleExtended};

	#[test]
	fn rounded_integer_and_status_match_apfloat() {
		for rc in 0..4 {
			let mut fpu = FpuState::new();
			fpu.cw |= rc << 10;
			let round = fpu.rounding_mode();
			for exp in 0..31 {
				for sign in [0, 1 << 79] {
					let whole = sign | (u128::from(X87_BIAS + exp) << 64) | (1 << 63);
					let half = 1u128 << (62 - exp);
					for extra in [0, half - 1, half, half + 1, half * 3, (1 << 63) - 1] {
						let raw = whole | extra;
						if let Some((n, flags)) = small_integer(raw, 32, round) {
							let x = X87DoubleExtended::from_bits(raw);
							let expected = x.to_i128_r(32, round, &mut false);
							assert_eq!(i128::from(n), expected.value);
							assert_eq!(flags & SW_PE, FpuState::status_bits(expected.status));
							assert_eq!(
								flags & SW_C1 != 0,
								X87DoubleExtended::from_i128(expected.value).value.to_bits() > raw
							);
						}
					}
				}
			}
		}
	}
}
