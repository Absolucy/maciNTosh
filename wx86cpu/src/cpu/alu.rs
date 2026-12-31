// SPDX-License-Identifier: GPL-2.0-only

use crate::cpu::flags::{AF, ARITH_MASK, CF, OF, PF, SF, SZP_MASK, ZF, szp8, szp16, szp32};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Width {
	B8,
	B16,
	B32,
}

impl Width {
	#[inline]
	#[must_use]
	pub const fn bytes(self) -> u32 {
		match self {
			Self::B8 => 1,
			Self::B16 => 2,
			Self::B32 => 4,
		}
	}

	#[inline]
	#[must_use]
	pub const fn bits(self) -> u32 {
		self.bytes() * 8
	}

	#[inline]
	#[must_use]
	pub const fn mask(self) -> u32 {
		match self {
			Self::B8 => 0xFF,
			Self::B16 => 0xFFFF,
			Self::B32 => 0xFFFF_FFFF,
		}
	}

	#[inline]
	#[must_use]
	pub const fn sign_bit(self) -> u32 {
		match self {
			Self::B8 => 0x80,
			Self::B16 => 0x8000,
			Self::B32 => 0x8000_0000,
		}
	}

	#[inline]
	#[must_use]
	pub const fn sign_extend_i32(self, val: u32) -> i32 {
		match self {
			Self::B8 => (val as u8) as i8 as i32,
			Self::B16 => (val as u16) as i16 as i32,
			Self::B32 => val as i32,
		}
	}

	#[inline]
	#[must_use]
	pub const fn szp(self, val: u32) -> u32 {
		match self {
			Self::B8 => szp8(val as u8),
			Self::B16 => szp16(val as u16),
			Self::B32 => szp32(val),
		}
	}
}

#[inline]
pub fn add(w: Width, a: u32, b: u32, carry_in: bool, eflags: &mut u32) -> u32 {
	let mask = w.mask();
	let sign = w.sign_bit();
	let a = a & mask;
	let b = b & mask;
	let cin = u64::from(carry_in);
	let full = u64::from(a) + u64::from(b) + cin;
	let res = (full as u32) & mask;

	let cf = if full > u64::from(mask) { CF } else { 0 };
	let af = if ((a ^ b ^ res) & 0x10) != 0 { AF } else { 0 };
	let of = if ((!(a ^ b) & (a ^ res)) & sign) != 0 {
		OF
	} else {
		0
	};

	*eflags = (*eflags & !ARITH_MASK) | w.szp(res) | cf | af | of;
	res
}

#[inline]
pub fn sub(w: Width, a: u32, b: u32, borrow_in: bool, eflags: &mut u32) -> u32 {
	let mask = w.mask();
	let sign = w.sign_bit();
	let a = a & mask;
	let b = b & mask;
	let bin = u64::from(borrow_in);
	let full = u64::from(a).wrapping_sub(u64::from(b)).wrapping_sub(bin);
	let res = (full as u32) & mask;

	let cf = if u64::from(a) < u64::from(b) + bin {
		CF
	} else {
		0
	};
	let af = if ((a ^ b ^ res) & 0x10) != 0 { AF } else { 0 };
	let of = if (((a ^ b) & (a ^ res)) & sign) != 0 {
		OF
	} else {
		0
	};

	*eflags = (*eflags & !ARITH_MASK) | w.szp(res) | cf | af | of;
	res
}

#[inline]
pub fn inc(w: Width, a: u32, eflags: &mut u32) -> u32 {
	let saved_cf = *eflags & CF;
	let res = add(w, a, 1, false, eflags);
	*eflags = (*eflags & !CF) | saved_cf;
	res
}

#[inline]
pub fn dec(w: Width, a: u32, eflags: &mut u32) -> u32 {
	let saved_cf = *eflags & CF;
	let res = sub(w, a, 1, false, eflags);
	*eflags = (*eflags & !CF) | saved_cf;
	res
}

#[inline]
pub fn logic(w: Width, res: u32, eflags: &mut u32) -> u32 {
	let res = res & w.mask();
	*eflags = (*eflags & !ARITH_MASK) | w.szp(res);
	res
}

#[inline]
pub fn neg(w: Width, a: u32, eflags: &mut u32) -> u32 {
	sub(w, 0, a, false, eflags)
}

#[inline]
pub fn shl(w: Width, val: u32, raw_count: u8, eflags: &mut u32) -> u32 {
	let count = u32::from(raw_count & 0x1F);
	if count == 0 {
		return val & w.mask();
	}
	let bits = w.bits();
	let mask = w.mask();
	let v = val & mask;
	let (res, cf_bit) = if count < bits {
		let res = (v << count) & mask;
		let cf = (v >> (bits - count)) & 1;
		(res, cf)
	} else if count == bits {
		(0, v & 1)
	} else {
		(0, 0)
	};
	let cf = if cf_bit != 0 { CF } else { 0 };
	let msb = u32::from((res & w.sign_bit()) != 0);
	let of = if (msb ^ cf_bit) != 0 { OF } else { 0 };
	// AF is architecturally undefined after non-zero shifts; clearing it
	// lets the JIT skip materializing prior flags before a shift.
	*eflags = (*eflags & !ARITH_MASK) | w.szp(res) | cf | of;
	res
}

#[inline]
pub fn shr(w: Width, val: u32, raw_count: u8, eflags: &mut u32) -> u32 {
	let count = u32::from(raw_count & 0x1F);
	if count == 0 {
		return val & w.mask();
	}
	let bits = w.bits();
	let v = val & w.mask();
	let (res, cf_bit) = if count < bits {
		(v >> count, (v >> (count - 1)) & 1)
	} else if count == bits {
		(0, (v >> (bits - 1)) & 1)
	} else {
		(0, 0)
	};
	let cf = if cf_bit != 0 { CF } else { 0 };
	let of = if count == 1 && (v & w.sign_bit()) != 0 {
		OF
	} else {
		0
	};
	*eflags = (*eflags & !ARITH_MASK) | w.szp(res) | cf | of;
	res
}

#[inline]
pub fn sar(w: Width, val: u32, raw_count: u8, eflags: &mut u32) -> u32 {
	let count = u32::from(raw_count & 0x1F);
	if count == 0 {
		return val & w.mask();
	}
	let bits = w.bits();
	let sv = w.sign_extend_i32(val);
	let (res, cf_bit) = if count < bits {
		let res = (sv >> count) as u32 & w.mask();
		let cf = ((sv >> (count - 1)) as u32) & 1;
		(res, cf)
	} else {
		let fill = if sv < 0 { w.mask() } else { 0 };
		let cf = u32::from(sv < 0);
		(fill, cf)
	};
	let cf = if cf_bit != 0 { CF } else { 0 };
	// SAR clears OF for count == 1; other counts leave OF undefined (cleared
	// here).
	*eflags = (*eflags & !ARITH_MASK) | w.szp(res) | cf;
	res
}

#[inline]
pub fn rol(w: Width, val: u32, raw_count: u8, eflags: &mut u32) -> u32 {
	let count = u32::from(raw_count & 0x1F);
	if count == 0 {
		return val & w.mask();
	}
	let bits = w.bits();
	let shift = count % bits;
	let v = val & w.mask();
	let res = if shift == 0 {
		v
	} else {
		((v << shift) | (v >> (bits - shift))) & w.mask()
	};
	let cf_bit = res & 1;
	let msb = u32::from((res & w.sign_bit()) != 0);
	let cf = if cf_bit != 0 { CF } else { 0 };
	let of = if (msb ^ cf_bit) != 0 { OF } else { 0 };
	*eflags = (*eflags & !(CF | OF)) | cf | of;
	res
}

#[inline]
pub fn ror(w: Width, val: u32, raw_count: u8, eflags: &mut u32) -> u32 {
	let count = u32::from(raw_count & 0x1F);
	if count == 0 {
		return val & w.mask();
	}
	let bits = w.bits();
	let shift = count % bits;
	let v = val & w.mask();
	let res = if shift == 0 {
		v
	} else {
		((v >> shift) | (v << (bits - shift))) & w.mask()
	};
	let msb = u32::from((res & w.sign_bit()) != 0);
	let msb2 = u32::from((res & (w.sign_bit() >> 1)) != 0);
	let cf = if msb != 0 { CF } else { 0 };
	let of = if (msb ^ msb2) != 0 { OF } else { 0 };
	*eflags = (*eflags & !(CF | OF)) | cf | of;
	res
}

#[inline]
pub fn rcl(w: Width, val: u32, raw_count: u8, eflags: &mut u32) -> u32 {
	let count = u32::from(raw_count & 0x1F);
	if count == 0 {
		return val & w.mask();
	}
	let bits = w.bits();
	let shift = count % (bits + 1);
	let mut res = val & w.mask();
	let mut cf_bit = u32::from((*eflags & CF) != 0);
	for _ in 0..shift {
		let next_cf = u32::from((res & w.sign_bit()) != 0);
		res = ((res << 1) | cf_bit) & w.mask();
		cf_bit = next_cf;
	}
	let msb = u32::from((res & w.sign_bit()) != 0);
	let cf = if cf_bit != 0 { CF } else { 0 };
	let of = if (msb ^ cf_bit) != 0 { OF } else { 0 };
	*eflags = (*eflags & !(CF | OF)) | cf | of;
	res
}

#[inline]
pub fn rcr(w: Width, val: u32, raw_count: u8, eflags: &mut u32) -> u32 {
	let count = u32::from(raw_count & 0x1F);
	if count == 0 {
		return val & w.mask();
	}
	let bits = w.bits();
	let shift = count % (bits + 1);
	let mut res = val & w.mask();
	let mut cf_bit = u32::from((*eflags & CF) != 0);
	for _ in 0..shift {
		let next_cf = res & 1;
		res = (res >> 1) | (cf_bit << (bits - 1));
		cf_bit = next_cf;
	}
	let msb = u32::from((res & w.sign_bit()) != 0);
	let msb2 = u32::from((res & (w.sign_bit() >> 1)) != 0);
	let cf = if cf_bit != 0 { CF } else { 0 };
	let of = if (msb ^ msb2) != 0 { OF } else { 0 };
	*eflags = (*eflags & !(CF | OF)) | cf | of;
	res
}

#[inline]
pub fn shld(w: Width, dst: u32, src: u32, raw_count: u8, eflags: &mut u32) -> u32 {
	let count = u32::from(raw_count & 0x1F);
	if count == 0 {
		return dst & w.mask();
	}
	let bits = w.bits();
	let mask = w.mask();
	let d = u64::from(dst & mask);
	let s = u64::from(src & mask);
	let (res, cf_bit) = if count <= bits {
		let combined = (d << bits) | s;
		let shifted = combined << count;
		let res = ((shifted >> bits) as u32) & mask;
		let cf = ((combined >> (2 * bits - count)) & 1) as u32;
		(res, cf)
	} else {
		// 16-bit operand with count in 17..=31
		let extra = count - bits;
		let res = ((s << extra) as u32) & mask;
		let cf = ((s >> (bits - extra)) & 1) as u32;
		(res, cf)
	};
	let cf = if cf_bit != 0 { CF } else { 0 };
	let of = if (((dst ^ res) & w.sign_bit()) != 0) && count == 1 {
		OF
	} else {
		0
	};
	*eflags = (*eflags & !(CF | OF | SZP_MASK)) | w.szp(res) | cf | of;
	res
}

#[inline]
pub fn shrd(w: Width, dst: u32, src: u32, raw_count: u8, eflags: &mut u32) -> u32 {
	let count = u32::from(raw_count & 0x1F);
	if count == 0 {
		return dst & w.mask();
	}
	let bits = w.bits();
	let mask = w.mask();
	let d = u64::from(dst & mask);
	let s = u64::from(src & mask);
	let (res, cf_bit) = if count <= bits {
		let combined = (s << bits) | d;
		let res = ((combined >> count) as u32) & mask;
		let cf = ((combined >> (count - 1)) & 1) as u32;
		(res, cf)
	} else {
		let extra = count - bits;
		let res = ((s >> extra) as u32) & mask;
		let cf = ((s >> (extra - 1)) & 1) as u32;
		(res, cf)
	};
	let cf = if cf_bit != 0 { CF } else { 0 };
	let of = if (((dst ^ res) & w.sign_bit()) != 0) && count == 1 {
		OF
	} else {
		0
	};
	*eflags = (*eflags & !(CF | OF | SZP_MASK)) | w.szp(res) | cf | of;
	res
}

/// Signed multiply for 2-op / 3-op `IMUL` (sets CF/OF when truncated;
/// clears architecturally undefined SF/ZF/AF/PF).
#[inline]
pub fn imul_trunc(w: Width, a: u32, b: u32, eflags: &mut u32) -> u32 {
	let full = i64::from(w.sign_extend_i32(a)) * i64::from(w.sign_extend_i32(b));
	let res = (full as u32) & w.mask();
	let overflow = i64::from(w.sign_extend_i32(res)) != full;
	let co = if overflow { CF | OF } else { 0 };
	*eflags = (*eflags & !ARITH_MASK) | co;
	res
}

/// Exact 64-by-32 unsigned division without a 64-bit runtime libcall
/// (`__u64div`). Returns `None` on divide-by-zero or if the quotient does not
/// fit in `u32`.
#[inline]
fn divmod_u64_u32(hi: u32, lo: u32, d: u32) -> Option<(u32, u32)> {
	if d == 0 || hi >= d {
		return None;
	}
	let mut rem = u64::from(hi);
	let mut q = 0u32;
	let d64 = u64::from(d);
	for i in (0..32).rev() {
		rem = (rem << 1) | u64::from((lo >> i) & 1);
		if rem >= d64 {
			rem -= d64;
			q |= 1u32 << i;
		}
	}
	Some((q, rem as u32))
}

/// Unsigned divide: returns `Some((quot, rem))` or `None` on `#DE`.
#[inline]
#[must_use]
pub fn div_unsigned(
	w: Width,
	dividend_lo: u32,
	dividend_hi: u32,
	divisor: u32,
) -> Option<(u32, u32)> {
	let d = divisor & w.mask();
	if d == 0 {
		return None;
	}
	match w {
		Width::B8 => {
			let dividend = dividend_lo & 0xFFFF;
			let q = dividend / d;
			let r = dividend % d;
			(q <= 0xFF).then_some((q, r))
		}
		Width::B16 => {
			let dividend = ((dividend_hi & 0xFFFF) << 16) | (dividend_lo & 0xFFFF);
			let q = dividend / d;
			let r = dividend % d;
			(q <= 0xFFFF).then_some((q, r))
		}
		Width::B32 => divmod_u64_u32(dividend_hi, dividend_lo, d),
	}
}

/// Signed divide: returns `Some((quot, rem))` or `None` on `#DE`.
#[inline]
#[must_use]
pub fn div_signed(
	w: Width,
	dividend_lo: u32,
	dividend_hi: u32,
	divisor: u32,
) -> Option<(u32, u32)> {
	let d = w.sign_extend_i32(divisor);
	if d == 0 {
		return None;
	}
	match w {
		Width::B8 => {
			let dividend = i32::from((dividend_lo as u16) as i16);
			let q = dividend / d;
			let r = dividend % d;
			(i32::from(i8::MIN)..=i32::from(i8::MAX))
				.contains(&q)
				.then_some(((q as u32) & 0xFF, (r as u32) & 0xFF))
		}
		Width::B16 => {
			let dividend = (((dividend_hi & 0xFFFF) << 16) | (dividend_lo & 0xFFFF)) as i32;
			if dividend == i32::MIN && d == -1 {
				return None;
			}
			let q = dividend / d;
			let r = dividend % d;
			(i32::from(i16::MIN)..=i32::from(i16::MAX))
				.contains(&q)
				.then_some(((q as u32) & 0xFFFF, (r as u32) & 0xFFFF))
		}
		Width::B32 => {
			let neg_div = (dividend_hi & 0x8000_0000) != 0;
			let neg_d = d < 0;
			let raw = (u64::from(dividend_hi) << 32) | u64::from(dividend_lo);
			let abs_num = if neg_div { raw.wrapping_neg() } else { raw };
			let abs_d = d.unsigned_abs();
			let (q, r) = divmod_u64_u32((abs_num >> 32) as u32, abs_num as u32, abs_d)?;
			let neg_q = neg_div != neg_d;
			let signed_q = if neg_q {
				if q > 0x8000_0000 {
					return None;
				}
				q.wrapping_neg()
			} else {
				if q > 0x7FFF_FFFF {
					return None;
				}
				q
			};
			let signed_r = if neg_div { r.wrapping_neg() } else { r };
			Some((signed_q, signed_r))
		}
	}
}

#[inline]
pub fn bsf(w: Width, src: u32, eflags: &mut u32) -> Option<u32> {
	let v = src & w.mask();
	if v == 0 {
		*eflags |= ZF;
		None
	} else {
		*eflags &= !ZF;
		Some(v.trailing_zeros())
	}
}

#[inline]
pub fn bsr(w: Width, src: u32, eflags: &mut u32) -> Option<u32> {
	let v = src & w.mask();
	if v == 0 {
		*eflags |= ZF;
		None
	} else {
		*eflags &= !ZF;
		Some(31 - v.leading_zeros())
	}
}

/// Signed/unsigned `DA` / `AA` BCD helpers kept compact so legacy CRT/DOS math
/// never traps.
#[inline]
pub fn daa(al: u8, eflags: &mut u32) -> u8 {
	let old_al = al;
	let old_cf = (*eflags & CF) != 0;
	let old_af = (*eflags & AF) != 0;
	let mut res = al;
	let mut cf = false;
	let af = (res & 0x0F) > 9 || old_af;
	if af {
		let (v, carry) = res.overflowing_add(6);
		res = v;
		cf = old_cf || carry;
	}
	if old_al > 0x99 || old_cf {
		res = res.wrapping_add(0x60);
		cf = true;
	}
	let cf_bit = if cf { CF } else { 0 };
	let af_bit = if af { AF } else { 0 };
	*eflags = (*eflags & !(CF | AF | SF | ZF | PF)) | szp8(res) | cf_bit | af_bit;
	res
}

#[inline]
pub fn das(al: u8, eflags: &mut u32) -> u8 {
	let old_al = al;
	let old_cf = (*eflags & CF) != 0;
	let old_af = (*eflags & AF) != 0;
	let mut res = al;
	let mut cf = false;
	let af = (res & 0x0F) > 9 || old_af;
	if af {
		let (v, borrow) = res.overflowing_sub(6);
		res = v;
		cf = old_cf || borrow;
	}
	if old_al > 0x99 || old_cf {
		res = res.wrapping_sub(0x60);
		cf = true;
	}
	let cf_bit = if cf { CF } else { 0 };
	let af_bit = if af { AF } else { 0 };
	*eflags = (*eflags & !(CF | AF | SF | ZF | PF)) | szp8(res) | cf_bit | af_bit;
	res
}

#[inline]
pub fn aaa(ax: u16, eflags: &mut u32) -> u16 {
	let mut al = ax as u8;
	let mut ah = (ax >> 8) as u8;
	let adjust = (al & 0x0F) > 9 || (*eflags & AF) != 0;
	if adjust {
		let sum = u16::from(al) + 6;
		al = (sum as u8) & 0x0F;
		ah = ah.wrapping_add(1).wrapping_add((sum >> 8) as u8);
		*eflags |= CF | AF;
	} else {
		al &= 0x0F;
		*eflags &= !(CF | AF);
	}
	(u16::from(ah) << 8) | u16::from(al)
}

#[inline]
pub fn aas(ax: u16, eflags: &mut u32) -> u16 {
	let mut al = ax as u8;
	let mut ah = (ax >> 8) as u8;
	let adjust = (al & 0x0F) > 9 || (*eflags & AF) != 0;
	if adjust {
		let (v, borrow) = al.overflowing_sub(6);
		al = v & 0x0F;
		ah = ah.wrapping_sub(1).wrapping_sub(u8::from(borrow));
		*eflags |= CF | AF;
	} else {
		al &= 0x0F;
		*eflags &= !(CF | AF);
	}
	(u16::from(ah) << 8) | u16::from(al)
}
