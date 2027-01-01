// SPDX-License-Identifier: GPL-2.0-only

//! The block ABI passes a predecoded operation and up to ten operand bytes
//! in volatile GPRs. No guest pointer is ever dereferenced by the helper.

use super::{is_x87_store, stack_operands};
use iced_x86::{Instruction, MemorySize, Mnemonic, OpKind};

pub(crate) fn reads_number(m: Mnemonic) -> bool {
	matches!(
		m,
		Mnemonic::Fld
			| Mnemonic::Fild
			| Mnemonic::Fadd
			| Mnemonic::Fsub
			| Mnemonic::Fsubr
			| Mnemonic::Fmul
			| Mnemonic::Fdiv
			| Mnemonic::Fdivr
			| Mnemonic::Fiadd
			| Mnemonic::Fisub
			| Mnemonic::Fisubr
			| Mnemonic::Fimul
			| Mnemonic::Fidiv
			| Mnemonic::Fidivr
			| Mnemonic::Fcom
			| Mnemonic::Fcomp
			| Mnemonic::Ficom
			| Mnemonic::Ficomp
	)
}

pub(crate) fn reads_flags(m: Mnemonic) -> bool {
	matches!(
		m,
		Mnemonic::Fcmovb
			| Mnemonic::Fcmove
			| Mnemonic::Fcmovbe
			| Mnemonic::Fcmovu
			| Mnemonic::Fcmovnb
			| Mnemonic::Fcmovne
			| Mnemonic::Fcmovnbe
			| Mnemonic::Fcmovnu
	)
}

pub(crate) fn writes_flags(m: Mnemonic) -> bool {
	matches!(
		m,
		Mnemonic::Fcomi | Mnemonic::Fcomip | Mnemonic::Fucomi | Mnemonic::Fucomip
	)
}

pub(crate) fn supported(m: Mnemonic) -> bool {
	reads_number(m)
		|| reads_flags(m)
		|| writes_flags(m)
		|| is_x87_store(m)
		|| matches!(
			m,
			Mnemonic::Fldcw
				| Mnemonic::Wait
				| Mnemonic::Fnop
				| Mnemonic::Fninit
				| Mnemonic::Fnclex
				| Mnemonic::Fincstp
				| Mnemonic::Fdecstp
				| Mnemonic::Ffree
				| Mnemonic::Ffreep
				| Mnemonic::Fld1
				| Mnemonic::Fldz
				| Mnemonic::Fldpi
				| Mnemonic::Fldl2t
				| Mnemonic::Fldl2e
				| Mnemonic::Fldlg2
				| Mnemonic::Fldln2
				| Mnemonic::Fxch
				| Mnemonic::Faddp
				| Mnemonic::Fsubp
				| Mnemonic::Fsubrp
				| Mnemonic::Fmulp
				| Mnemonic::Fdivp
				| Mnemonic::Fdivrp
				| Mnemonic::Fabs
				| Mnemonic::Fchs
				| Mnemonic::Fsqrt
				| Mnemonic::Frndint
				| Mnemonic::Fscale
				| Mnemonic::Fxtract
				| Mnemonic::Fprem
				| Mnemonic::Fprem1
				| Mnemonic::Fcompp
				| Mnemonic::Fucom
				| Mnemonic::Fucomp
				| Mnemonic::Fucompp
				| Mnemonic::Ftst
				| Mnemonic::Fxam
				| Mnemonic::Fsin
				| Mnemonic::Fcos
				| Mnemonic::Fsincos
				| Mnemonic::Fptan
				| Mnemonic::Fpatan
				| Mnemonic::F2xm1
				| Mnemonic::Fyl2x
				| Mnemonic::Fyl2xp1
		)
}

// v3 block sidecars use iced-x86 1.x mnemonic numbers in bits 0..8,
// ST(dst) in 9..11, ST(src) in 12..14. For a memory operand bit 15 is
// set and the source selects a format. One signed li loads the whole op.
const FORMATS: [MemorySize; 6] = [
	MemorySize::Float32,
	MemorySize::Float64,
	MemorySize::Float80,
	MemorySize::Int16,
	MemorySize::Int32,
	MemorySize::Int64,
];

pub(crate) fn encode(instr: &Instruction) -> i16 {
	let m = instr.mnemonic() as u16;
	debug_assert!(m < 512);
	let bits = if instr.op0_kind() == OpKind::Memory {
		let format = FORMATS
			.iter()
			.position(|&s| s == instr.memory_size())
			.expect("x87 numeric operand");
		0x8000 | (format as u16) << 12
	} else {
		let (dst, src) = stack_operands(instr);
		(u16::from(dst) << 9) | (u16::from(src) << 12)
	};
	(bits | m) as i16
}

/// Retire the first instruction of a fused pair on a later memory fault.
pub(crate) fn recover_load(cpu: &mut super::CpuState, integer: bool, ip: u32, addr: u32, bits: u32) {
	let (op, size) = if integer {
		(Mnemonic::Fild, MemorySize::Int32)
	} else {
		(Mnemonic::Fld, MemorySize::Float32)
	};
	let value = cpu.fpu.load_bits(op, size, u128::from(bits));
	cpu.fpu.push_bits(value);
	cpu.fpu.fip = ip;
	cpu.fpu.fcs = cpu.cs;
	cpu.fpu.fdp = addr;
	cpu.fpu.fds = cpu.ds;
	cpu.tsc = cpu.tsc.wrapping_add(1);
}

#[cfg(any(
	test,
	all(feature = "wowppc", target_arch = "powerpc", target_os = "windows")
))]
pub(crate) extern "C" fn execute(
	cpu: &mut super::CpuState,
	op: u32,
	addr_or_flags: u32,
	lo: u32,
	ip: u32,
	hi: u32,
	ext: u32,
) -> u32 {
	use super::{SW_DE, SW_IE, SW_OE, SW_PE, SW_SF, SW_UE, SW_ZE};

	// v2 only used FLD m32, FCOMP m32 and FNSTSW AX (arguments r3..r7).
	let op = match op {
		0 => 0x8000 | Mnemonic::Fld as u32,
		1 => 0x8000 | Mnemonic::Fcomp as u32,
		2 => {
			cpu.tsc = cpu.tsc.wrapping_add(1);
			return u32::from(cpu.fpu.status_word());
		}
		op => op,
	};
	let m = Mnemonic::try_from((op & 511) as usize).expect("9-bit mnemonic");
	let dst = (op >> 9) as u8 & 7;
	let src = (op >> 12) as u8 & 7;
	let input = if op & 0x8000 != 0 {
		let size = FORMATS[usize::from(src)];
		if is_x87_store(m) {
			// The block commits SW, TOP and the instruction/data pointers
			// only after the last faultable store.
			let (raw, sw) = cpu.fpu.store_bits(size, m == Mnemonic::Fisttp);
			cpu.jit_x87_store = [raw as u32, (raw >> 32) as u32, (raw >> 64) as u32];
			return u32::from(sw);
		}
		cpu.fpu.fdp = addr_or_flags;
		cpu.fpu.fds = cpu.ds;
		let raw = u128::from(lo) | u128::from(hi) << 32 | u128::from(ext) << 64;
		Some(cpu.fpu.load_bits(m, size, raw))
	} else {
		if reads_flags(m) || writes_flags(m) {
			cpu.eflags = addr_or_flags;
		}
		None
	};
	cpu.tsc = cpu.tsc.wrapping_add(1);
	match m {
		Mnemonic::Fninit => cpu.fpu.finit(),
		Mnemonic::Fnclex => {
			cpu.fpu.sw_flags &= !(SW_IE | SW_DE | SW_ZE | SW_OE | SW_UE | SW_PE | SW_SF)
		}
		_ => {
			if m != Mnemonic::Fnop {
				let handled = cpu.exec_x87_data::<true>(m, dst, src, input);
				debug_assert!(handled);
			}
			cpu.fpu.fip = ip;
			cpu.fpu.fcs = cpu.cs;
		}
	}
	cpu.eflags
}
