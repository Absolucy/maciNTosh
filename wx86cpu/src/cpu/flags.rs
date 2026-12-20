// SPDX-License-Identifier: GPL-2.0-only

pub const CF: u32 = 1 << 0;
pub const RESERVED1: u32 = 1 << 1;
pub const PF: u32 = 1 << 2;
pub const AF: u32 = 1 << 4;
pub const ZF: u32 = 1 << 6;
pub const SF: u32 = 1 << 7;
pub const TF: u32 = 1 << 8;
pub const IF: u32 = 1 << 9;
pub const DF: u32 = 1 << 10;
pub const OF: u32 = 1 << 11;
pub const IOPL_MASK: u32 = 0b11 << 12;
pub const NT: u32 = 1 << 14;
pub const RF: u32 = 1 << 16;
pub const AC: u32 = 1 << 18;
pub const ID: u32 = 1 << 21;

pub const INITIAL_EFLAGS: u32 = RESERVED1 | IF | IOPL_MASK;
pub const ARITH_MASK: u32 = CF | PF | AF | ZF | SF | OF;
pub const SZP_MASK: u32 = PF | ZF | SF;

/// Mask of bits user-mode POPF / SetEfl can change.
pub const USER_WRITABLE_MASK: u32 = CF | PF | AF | ZF | SF | TF | DF | OF | NT | RF | AC | ID;

#[inline]
#[must_use]
pub const fn parity_flag(byte: u8) -> u32 {
	if byte.count_ones() & 1 == 0 { PF } else { 0 }
}

#[inline]
#[must_use]
pub const fn szp8(val: u8) -> u32 {
	let z = if val == 0 { ZF } else { 0 };
	let s = if (val & 0x80) != 0 { SF } else { 0 };
	z | s | parity_flag(val)
}

#[inline]
#[must_use]
pub const fn szp16(val: u16) -> u32 {
	let z = if val == 0 { ZF } else { 0 };
	let s = if (val & 0x8000) != 0 { SF } else { 0 };
	z | s | parity_flag(val as u8)
}

#[inline]
#[must_use]
pub const fn szp32(val: u32) -> u32 {
	let z = if val == 0 { ZF } else { 0 };
	let s = if (val & 0x8000_0000) != 0 { SF } else { 0 };
	z | s | parity_flag(val as u8)
}

/// Evaluates an x86 4-bit condition code (`0x0..=0xF`) against `eflags`.
#[inline]
#[must_use]
pub const fn eval_cc(eflags: u32, cc: u8) -> bool {
	let cf = (eflags & CF) != 0;
	let pf = (eflags & PF) != 0;
	let zf = (eflags & ZF) != 0;
	let sf = (eflags & SF) != 0;
	let of = (eflags & OF) != 0;
	match cc & 0xF {
		0x0 => of,
		0x1 => !of,
		0x2 => cf,
		0x3 => !cf,
		0x4 => zf,
		0x5 => !zf,
		0x6 => cf || zf,
		0x7 => !cf && !zf,
		0x8 => sf,
		0x9 => !sf,
		0xA => pf,
		0xB => !pf,
		0xC => sf != of,
		0xD => sf == of,
		0xE => zf || (sf != of),
		0xF => !zf && (sf == of),
		_ => unreachable!(),
	}
}
