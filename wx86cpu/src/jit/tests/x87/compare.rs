// SPDX-License-Identifier: GPL-2.0-only

use super::{
	CpuState, DATA, Memory, ONE, PpcVm, STACK_TOP, TEB_ADDR, TestMem, VM_CODE_VA, VmStop, check,
	offline_block,
};
use crate::cpu::{
	REG_EBX, REG_EDX,
	fpu::{SW_C0, SW_C1, SW_C2, SW_C3, SW_DE, SW_IE, SW_PE},
};

const DIRECT: &[u8] = &[
	0xd9, 0x44, 0x24, 8, // fld dword [esp+8]
	0xd8, 0x1d, 0, 0x30, 0, 0, // fcomp dword [DATA]
];
const INDEXED: &[u8] = &[
	0xd9, 0x03, // fld dword [ebx]
	0x8d, 0x04, 0x53, // lea eax,[ebx+edx*2]
	0xd8, 0x18, // fcomp dword [eax]
];
const MOVED: &[u8] = &[
	0xd9, 0x03, // fld dword [ebx]
	0x89, 0xd3, // mov ebx,edx
	0xd8, 0x1b, // fcomp dword [ebx]
];

#[test]
fn classified_comparisons_preserve_status_ax_and_both_branches() {
	for (mask, jump) in [(0x40, 0x75), (1, 0x74), (0x41, 0x75), (0x80, 0x74)] {
		let tail = [0xdf, 0xe0, 0xf6, 0xc4, mask, jump, 7]; // fnstsw ax; test ah,mask; jcc +7
		for (lhs, rhs) in [
			(0.0f32, -0.0f32),
			(-0.0, 0.0),
			(-0.0, f32::MIN_POSITIVE),
			(-f32::MIN_POSITIVE, 0.0),
			(-1.0, -1.0),
			(-1.0, -1.5),
			(-1.5, -1.0),
			(f32::MAX, -f32::MAX),
			(f32::from_bits(1), -0.0),
			(0.0, f32::from_bits(0x807f_ffff)),
			(f32::NEG_INFINITY, f32::INFINITY),
			(f32::NAN, 0.0),
			(1.0, f32::from_bits(0x7f80_0001)),
		] {
			let fpu = check(&[DIRECT, &tail].concat(), None, |_, mem| {
				mem.write_u32(STACK_TOP + 8, lhs.to_bits());
				mem.write_u32(DATA, rhs.to_bits());
			});
			if lhs.is_nan() || rhs.is_nan() {
				let unordered = SW_IE | SW_C0 | SW_C2 | SW_C3;
				assert_eq!(fpu.sw_flags & unordered, unordered);
			}
			for pair in [INDEXED, MOVED] {
				check(&[pair, &tail].concat(), None, |cpu, mem| {
					// Both reads are unaligned and the second depends on
					// LEA/MOV.
					cpu.regs[REG_EBX] = DATA + 1;
					cpu.regs[REG_EDX] = if pair == INDEXED { 3 } else { DATA + 7 };
					cpu.fpu.push_bits(ONE);
					cpu.fpu.sw_flags |= SW_C0 | SW_C1 | SW_C2 | SW_PE;
					cpu.fpu.cw &= !SW_PE;
					mem.write_u32(DATA + 1, lhs.to_bits());
					mem.write_u32(DATA + 7, rhs.to_bits());
				});
			}
		}
	}
}

#[test]
fn unordered_compare_does_not_raise_or_clear_denormal_operand() {
	for op in [0xd8, 0xdc] {
		// fcomp m32 / m64
		let code = [0xd9, 0x03, op, 0x5b, 4, 0xdf, 0xe0];
		for sticky in [0, SW_DE] {
			let fpu = check(&code, None, |cpu, mem| {
				cpu.fpu.sw_flags |= sticky;
				mem.write_u32(DATA, f32::NAN.to_bits());
				mem.write_u64(DATA + 4, 1); // smallest subnormal in either format
			});
			assert_eq!(fpu.sw_flags & (SW_IE | SW_DE), SW_IE | sticky);
		}
	}
}

#[test]
fn fused_status_write_invalidates_eax_alignment() {
	// Greater-than leaves all four C bits clear. With sticky IE, AX becomes
	// 1 and the last byte of the load crosses into an unmapped page.
	let code = [
		&[0x31, 0xc0][..], // xor eax,eax
		DIRECT,
		&[0xdf, 0xe0, 0xf6, 0xc4, 0x40],    // fnstsw ax; test ah,40h
		&[0x8b, 0x88, 0xfc, 0xff, 0x0e, 0], // mov ecx,[eax+0xefffc]
	]
	.concat();
	check(&code, Some(17), |cpu, mem| {
		mem.ram.resize(0xf0004, 0);
		cpu.fpu.sw_flags |= SW_IE;
		mem.write_u32(STACK_TOP + 8, 1.0f32.to_bits());
	});
}

#[test]
fn fault_at_either_load_keeps_completed_instructions_and_lazy_flags() {
	let code = [
		&[0x39, 0xca][..], // cmp edx,ecx
		INDEXED,
		&[0xdf, 0xe0, 0xf6, 0xc4, 0x40, 0x75, 7],
	]
	.concat();
	for base in [0xf0000, 0xefffe, 0xf0000 - 8, 0xefffe - 8] {
		let first = base >= 0xefffe;
		for value in [1.25f32, f32::NAN] {
			check(&code, Some(if first { 2 } else { 7 }), |cpu, mem| {
				mem.ram.resize(0xf0000, 0);
				cpu.regs[REG_EBX] = base;
				cpu.regs[REG_EDX] = 4;
				if !first {
					mem.write_u32(base, value.to_bits());
				}
			});
		}
	}
}

#[test]
fn compare_with_and_without_status_read_handles_stack_wrap_and_overflow() {
	for tail in [&[][..], &[0xdf, 0xe0], &[0xdd, 0x7b, 16]] {
		for depth in 0..=8 {
			check(&[INDEXED, tail].concat(), None, |cpu, mem| {
				cpu.fpu.top = 1;
				for i in 0..depth {
					cpu.fpu.push_bits(ONE + i);
				}
				cpu.regs[REG_EDX] = 2;
				mem.write_u32(DATA, (-3.0f32).to_bits());
				mem.write_u32(DATA + 4, (-1.0f32).to_bits());
			});
		}
	}
}

#[test]
fn normal_comparisons_use_integer_code_and_tick_once_per_x87_instruction() {
	let mut mem = TestMem::new();
	for pair in [DIRECT, INDEXED, MOVED] {
		let code = [pair, &[0xdf, 0xe0, 0xf6, 0xc4, 0x40, 0x75, 7]].concat();
		let block = offline_block(&mut mem, &code);
		// PPC floating-point loads, stores and arithmetic.
		for word in &block.code[..block.cold_offset] {
			assert!(!matches!(word >> 26, 48..=55 | 59 | 63), "{word:#x}");
		}
		for (a, b) in [(0.0f32, -0.0f32), (-2.0, 0.0), (-1.0, -2.0), (1.0, 1.5)] {
			for start in [u64::MAX, u64::MAX - 1, u64::MAX - 2, 0xffff_ffff] {
				let mut cpu = CpuState::new(STACK_TOP, TEB_ADDR);
				cpu.tsc = start;
				cpu.regs[REG_EBX] = STACK_TOP + 8;
				cpu.regs[REG_EDX] = if pair == MOVED { STACK_TOP + 12 } else { 2 };
				mem.write_u32(STACK_TOP + 8, a.to_bits());
				mem.write_u32(STACK_TOP + 12, b.to_bits());
				mem.write_u32(DATA, b.to_bits());
				let mut vm = PpcVm::default();
				let stop = vm.run(VM_CODE_VA, &mut cpu, &mut mem, &block.code, &[]);
				assert!(matches!(stop, VmStop::Exit(_)));
				assert_eq!(vm.x87_calls, 0);
				assert_eq!(cpu.tsc, start.wrapping_add(3));
			}
		}
	}
}
