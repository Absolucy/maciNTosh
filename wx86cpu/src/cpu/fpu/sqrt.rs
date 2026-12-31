// SPDX-License-Identifier: GPL-2.0-only

//! Exact floor(sqrt(rad)) for the normalized 126/127-bit shift used by FSQRT.
//! The G3 and G4 implement frsqrte, but neither implements fsqrt.

#[cfg(target_arch = "powerpc")]
fn estimate(x: f64) -> f64 {
	let mut y: f64;
	let half_x = x * 0.5;
	// y <- y + y * (0.5 - (x/2) * y²). The input is always in [1, 4).
	// No zero/NaN handling or host rounding-mode changes in this sequence.
	unsafe {
		core::arch::asm!(
			"frsqrte {y}, {x}",
			"fmul {t}, {y}, {y}",
			"fnmsub {t}, {hx}, {t}, {half}",
			"fmadd {y}, {y}, {t}, {y}",
			"fmul {t}, {y}, {y}",
			"fnmsub {t}, {hx}, {t}, {half}",
			"fmadd {y}, {y}, {t}, {y}",
			"fmul {t}, {y}, {y}",
			"fnmsub {t}, {hx}, {t}, {half}",
			"fmadd {y}, {y}, {t}, {y}",
			y = out(freg) y, t = out(freg) _, x = in(freg) x,
			hx = in(freg) half_x, half = in(freg) 0.5f64,
			options(nomem, nostack),
		);
	}
	x * y
}

#[cfg(not(target_arch = "powerpc"))]
fn estimate(x: f64) -> f64 {
	x.sqrt()
}

pub(super) fn root(rad: u128) -> u64 {
	let odd = (rad >> 127) as u32;
	let mantissa = (rad >> (74 + odd)) as u64 & ((1 << 52) - 1);
	let x = f64::from_bits((u64::from(1023 + odd) << 52) | mantissa);
	let seed = estimate(x).to_bits();
	let q = match seed >> 52 {
		0..=1022 => 1 << 63,
		1023 => (seed << 11) | (1 << 63),
		_ => u64::MAX,
	};
	correct(rad, q).unwrap_or_else(|| rad.isqrt() as u64)
}

fn correct(rad: u128, q: u64) -> Option<u64> {
	// One integer Newton step q += (rad - q²)/(2q). Only the bottom
	// ~12 bits need correction, so the division fits in one PPC divw.
	let square = |v| u128::from(v) * u128::from(v);
	let delta = rad.wrapping_sub(square(q));
	let step = (delta >> 48) as i32 / (q >> 47) as i32;
	let mut next = q.saturating_add_signed(i64::from(step));
	let mut sq = square(next);
	if sq > rad {
		sq -= 2 * u128::from(next) - 1;
		next -= 1;
	} else if rad - sq > 2 * u128::from(next) {
		sq += 2 * u128::from(next) + 1;
		next += 1;
	}
	// The estimate is implementation dependent. Prove the exact floor
	// before the caller uses the remainder to decide rounding and PE.
	(sq <= rad && rad - sq <= 2 * u128::from(next)).then_some(next)
}

#[cfg(test)]
mod tests {
	use super::{correct, root};

	#[test]
	fn roots_and_perturbed_seeds() {
		let mut v = 1u64;
		for _ in 0..4096 {
			v = v.wrapping_mul(6364136223846793005).wrapping_add(1);
			for rad in [
				1 << 126,
				u128::MAX,
				u128::from(v | (1 << 63)) << 63,
				u128::from(v | (1 << 63)) << 64,
			] {
				let q = rad.isqrt() as u64;
				assert_eq!(root(rad), q);
				for delta in [-4096, -1, 0, 1, 4096] {
					assert_eq!(correct(rad, q.saturating_add_signed(delta)), Some(q));
				}
			}
		}
	}
}
