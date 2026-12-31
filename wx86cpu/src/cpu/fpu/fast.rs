// SPDX-License-Identifier: GPL-2.0-only

//! Finite x87 arithmetic for compiled blocks. Keep the exponent separate so
//! even double precision retains the full x87 range. Each operation returns
//! the normalized significand, the discarded fraction and an exponent
//! adjustment. For rounding, the fraction need only distinguish zero, below
//! half, exactly half and above half.

use super::{FpuBinOp, SW_C1, SW_PE, X87_BIAS};

const SIGN: u128 = 1 << 79;
const INT: u64 = 1 << 63;

fn exponent(bits: u128) -> Option<i32> {
	let exp = (bits >> 64) as i32 & 0x7fff;
	match (exp, bits as u64) {
		(0, 0) => Some(0),
		(1..=0x7ffe, INT..) => Some(exp),
		_ => None,
	}
}

// The larger magnitude comes first. Shift two 64-bit halves separately
// to avoid LLVM lowering variable 128-bit shifts via stack temporaries.
fn add(a: u64, b: u64, distance: i32, subtract: bool) -> (u64, u64, i32) {
	let (aligned, tail) = match distance {
		0 => (b, 0),
		1..=63 => (b >> distance, b << (64 - distance)),
		64 => (0, b),
		65 => (0, (b >> 1) | (b & 1)),
		_ => (0, u64::from(b != 0)),
	};
	if !subtract {
		let (sum, carry) = a.overflowing_add(aligned);
		return if carry {
			(INT | (sum >> 1), (sum << 63) | u64::from(tail != 0), 1)
		} else {
			(sum, tail, 0)
		};
	}

	let diff = a - aligned - u64::from(tail != 0);
	let tail = tail.wrapping_neg();
	if diff >= INT {
		return (diff, tail, 0);
	}
	// Cancellation by more than one bit is possible only for distances 0
	// and 1, so all remaining tail bits are zero in that case.
	let diff = (diff << 1) | (tail >> 63);
	let shift = diff.leading_zeros();
	(diff << shift, tail << 1, -1 - shift as i32)
}

fn mul(a: u64, b: u64) -> (u64, u64, i32) {
	// Both f32 and i32 place the entire significand in the high word.
	let (lo, hi) = if (a | b) as u32 == 0 {
		(0, (a >> 32) * (b >> 32))
	} else {
		a.carrying_mul(b, 0)
	};
	if hi < INT {
		((hi << 1) | (lo >> 63), lo << 1, 0)
	} else {
		(hi, lo, 1)
	}
}

// Keep the wide remainder temporaries out of the add/multiply spill set.
#[inline(never)]
fn div(a: u64, b: u64) -> Option<(u64, u64, i32)> {
	if b == INT {
		return Some((a, 0, 0));
	}
	// Scale to [1, 2) and use one hardware fdiv for the leading bits.
	// Truncating the inputs to 53 bits leaves only a small correction.
	let shift = i32::from(a < b);
	let normalized = |sig: u64| f64::from_bits(1.0_f64.to_bits() | (sig >> 11));
	let estimate = normalized(a) / normalized(b);
	let mut q = estimate.to_bits() << 11 | INT;
	let numerator = if a < b {
		u128::from(a) << 64
	} else {
		u128::from(a) << 63
	};
	let denominator = u128::from(b);
	let remainder = |q| numerator.wrapping_sub(u128::from(q) * denominator);

	// The upper bits of the residual give a correction via PPC divw.
	// Verify the exact remainder so a bad estimate only causes a fallback.
	let correction = (remainder(q) >> 48) as i32 / (b >> 48) as i32;
	q = q.wrapping_add_signed(i64::from(correction));
	let mut rem = remainder(q);
	if (rem as i128) < 0 {
		q = q.wrapping_sub(1);
		rem = rem.wrapping_add(denominator);
	} else if rem >= denominator {
		q = q.wrapping_add(1);
		rem -= denominator;
	}
	if rem >= denominator || q < INT {
		return None;
	}
	// rem == denominator/2 is impossible for a 64-bit dividend shifted
	// left by at least 63 places and a 64-bit divisor.
	let tail = if rem as u64 > b / 2 {
		u64::MAX
	} else {
		u64::from(rem != 0)
	};
	Some((q, tail, -shift))
}

fn round(sig: u64, tail: u64, unit: u64, sign: u128, cw: u16, exp: &mut i32) -> (u64, bool) {
	let up = match (cw >> 10) & 3 {
		0 => tail > INT || (tail == INT && sig & unit != 0),
		1 => sign != 0,
		2 => sign == 0,
		_ => false,
	};
	if !up {
		return (sig, false);
	}
	let (result, carry) = sig.overflowing_add(unit);
	if carry {
		*exp += 1;
		(INT, true)
	} else {
		(result, true)
	}
}

pub(super) fn binary(lhs: u128, rhs: u128, op: FpuBinOp, cw: u16) -> Option<(u128, u16)> {
	let (a, b) = match op {
		FpuBinOp::SubR | FpuBinOp::DivR => (rhs, lhs),
		_ => (lhs, rhs),
	};
	let ea = exponent(a)?;
	let eb = exponent(b)?;
	let (sign, exp, (mut sig, tail, adj)) = match op {
		FpuBinOp::Add | FpuBinOp::Sub | FpuBinOp::SubR => {
			let b = if matches!(op, FpuBinOp::Add) {
				b
			} else {
				b ^ SIGN
			};
			let subtract = (a ^ b) & SIGN != 0;
			if subtract && ea == eb && a as u64 == b as u64 {
				let zero = if cw & 0xc00 == 0x400 { SIGN } else { 0 };
				return Some((zero, 0));
			}
			let (a, b, ea, eb) = if ea < eb || (ea == eb && (a as u64) < b as u64) {
				(b, a, eb, ea)
			} else {
				(a, b, ea, eb)
			};
			(a & SIGN, ea, add(a as u64, b as u64, ea - eb, subtract))
		}
		FpuBinOp::Mul | FpuBinOp::Div | FpuBinOp::DivR => {
			let sign = (a ^ b) & SIGN;
			let bias = X87_BIAS as i32;
			if matches!(op, FpuBinOp::Mul) {
				(sign, ea + eb - bias, mul(a as u64, b as u64))
			} else {
				if eb == 0 {
					return None;
				}
				if ea == 0 {
					return Some((sign, 0));
				}
				(sign, ea - eb + bias, div(a as u64, b as u64)?)
			}
		}
	};
	let mut exp = exp + adj;
	if sig == 0 {
		return Some((sign, 0));
	}
	if exp <= 0 {
		return None;
	}
	// Round once to PC. When narrowing, fold every bit below the 64-bit
	// significand into the sticky bit to distinguish a tie from just above.
	let (unit, tail) = match (cw >> 8) & 3 {
		0 => (1 << 40, (sig << 24) | u64::from(tail != 0)),
		2 => (1 << 11, (sig << 53) | u64::from(tail != 0)),
		_ => (1, tail),
	};
	let mut status = 0;
	if tail != 0 {
		let up;
		(sig, up) = round(sig & !(unit - 1), tail, unit, sign, cw, &mut exp);
		status = if up { SW_PE | SW_C1 } else { SW_PE };
	}
	if exp >= 0x7fff {
		return None;
	}
	Some((sign | (exp as u128) << 64 | u128::from(sig), status))
}

#[cfg(test)]
mod tests {
	use super::{FpuBinOp, INT, SIGN, binary};
	use crate::cpu::fpu::{FpuState, SW_PE, X87_ONE_BITS};
	use rustc_apfloat::{Float, Round, Status, ieee::X87DoubleExtended};

	fn check(a: u128, b: u128, cw: u16) {
		let mut fpu = FpuState::new();
		fpu.cw = cw;
		let rounding = fpu.rounding_mode();
		// Use round-to-odd as an independent oracle. A truncated, inexact
		// extended result must not become a false tie when applying PC.
		let odd = rounding == Round::NearestTiesToEven && matches!(fpu.precision_control(), 0 | 2);
		let round = if odd { Round::TowardZero } else { rounding };
		let x = X87DoubleExtended::from_bits(a);
		let y = X87DoubleExtended::from_bits(b);
		for (op, expected) in [
			(FpuBinOp::Add, x.add_r(y, round)),
			(FpuBinOp::Sub, x.sub_r(y, round)),
			(FpuBinOp::SubR, y.sub_r(x, round)),
			(FpuBinOp::Mul, x.mul_r(y, round)),
			(FpuBinOp::Div, x.div_r(y, round)),
			(FpuBinOp::DivR, y.div_r(x, round)),
		] {
			let Some(got) = binary(a, b, op, cw) else {
				// These fixtures stay in range. Division alone can decline
				// a zero divisor or an uncertain estimate.
				assert!(matches!(op, FpuBinOp::Div | FpuBinOp::DivR));
				continue;
			};
			fpu.sw_flags = 0;
			let intermediate = if odd && expected.status.contains(Status::INEXACT) {
				X87DoubleExtended::from_bits(expected.value.to_bits() | 1)
			} else {
				expected.value
			};
			let result = fpu.apply_pc(intermediate, rounding);
			let mut status = expected.status;
			if fpu.sw_flags & SW_PE != 0 {
				status |= Status::INEXACT;
			}
			assert_eq!(
				(got.0, got.1 & !super::SW_C1),
				(result.to_bits(), FpuState::status_bits(status)),
				"{a:020x} {b:020x} op={} cw={cw:04x}",
				op as u8
			);
		}
	}

	#[test]
	fn exceptional_inputs_and_exponents_use_the_slow_path() {
		let max = 0x7ffe_ffff_ffff_ffff_ffff;
		let min = 0x0001_8000_0000_0000_0000;
		let inf = 0x7fff_8000_0000_0000_0000;
		for bits in [1, u128::from(INT), min - 1, inf, inf + 1, inf + (1 << 62)] {
			assert_eq!(binary(bits, X87_ONE_BITS, FpuBinOp::Add, 0x027f), None);
		}
		assert_eq!(binary(max, max, FpuBinOp::Mul, 0x027f), None);
		assert_eq!(binary(min, min, FpuBinOp::Mul, 0x027f), None);
		assert_eq!(binary(X87_ONE_BITS, 0, FpuBinOp::Div, 0x027f), None);
		assert!(
			binary(
				X87_ONE_BITS,
				X87_ONE_BITS + (1 << 62),
				FpuBinOp::Div,
				0x027f
			)
			.is_some()
		);
	}

	#[test]
	fn nearest_does_not_round_twice() {
		for (cw, b, result) in [
			(0x007f, 0x3fe7_8000_0000_0001_0000, X87_ONE_BITS + (1 << 40)),
			(0x027f, 0x3fca_8008_0000_0000_0000, X87_ONE_BITS + (1 << 11)),
		] {
			assert_eq!(
				binary(X87_ONE_BITS, b, FpuBinOp::Add, cw),
				Some((result, SW_PE | super::SW_C1))
			);
		}
	}

	#[test]
	fn arithmetic_matches_apfloat() {
		let mut seed = 1u64;
		let mut next = || {
			seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1);
			seed
		};
		for mode in 0..16 {
			let cw = 0x7f | (mode << 8);
			for d in [0, 1, 2, 11, 24, 52, 53, 54, 63, 64, 65, 66, 1000] {
				for sig in [INT, INT + 1, INT + 2, u64::MAX] {
					let b = (X87_ONE_BITS - (d << 64)) | u128::from(sig);
					check(X87_ONE_BITS, b, cw);
					check(X87_ONE_BITS, b | SIGN, cw);
				}
			}
			for a in [0, SIGN, X87_ONE_BITS, X87_ONE_BITS | SIGN] {
				for b in [0, SIGN, X87_ONE_BITS, X87_ONE_BITS | SIGN] {
					check(a, b, cw);
				}
			}
			for i in 0..512 {
				let mut operand = || {
					let sign = u128::from(next() >> 63) << 79;
					let exp = u128::from((next() >> 57) + 0x3fc0) << 64;
					let clear = [0, 11, 32, 40][i % 4];
					sign | exp | u128::from(INT | ((next() >> clear) << clear))
				};
				check(operand(), operand(), cw);
			}
		}
	}
}
