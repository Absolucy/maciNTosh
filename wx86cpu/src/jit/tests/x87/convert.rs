// SPDX-License-Identifier: GPL-2.0-only

use super::{
	CpuState, DATA, Memory, ONE, PpcVm, REG_EBX, STACK_TOP, TEB_ADDR, TestMem, VM_CODE_VA, VmStop,
	check, offline_block,
};
use crate::cpu::{REG_ECX, REG_ESP};

const PAIR: &[u8] = &[
	0xdb, 0x03, // fild dword [ebx]
	0xd9, 0x5b, 4, // fstp dword [ebx+4]
];

#[test]
fn integer_to_single_rounds_once_in_both_tiers() {
	for n in [
		0i32,
		1,
		-1,
		65535,
		-65535,
		16_777_216,
		16_777_217,
		-16_777_217,
		16_777_219,
		-16_777_219,
		33_554_431,
		123_456_789,
		-123_456_789,
		i32::MIN,
		i32::MAX,
	] {
		for rc in 0..4 {
			check(PAIR, None, |cpu, mem| {
				cpu.fpu.cw = 0x27f | rc << 10;
				cpu.fpu.top = rc as u8;
				cpu.fpu.push_bits(ONE);
				cpu.regs[REG_EBX] += u32::from(rc);
				mem.write_u32(cpu.regs[REG_EBX], n as u32);
			});
		}
	}
}

#[test]
fn forwarded_integer_is_smaller_and_stays_inline() {
	let mut mem = TestMem::new();
	let block = offline_block(&mut mem, PAIR);
	let separate = offline_block(&mut mem, &[0xdb, 0x03, 0x90, 0xd9, 0x5b, 4]);
	assert!(block.cold_offset < separate.cold_offset);
	for (n, cw) in [
		(0i32, 0x77f),
		(1, 0xb7f),
		(-65535, 0xf7f),
		(i32::MAX, 0x37f),
	] {
		let mut cpu = CpuState::new(STACK_TOP, TEB_ADDR);
		cpu.fpu.cw = cw;
		cpu.regs[REG_EBX] = DATA;
		cpu.tsc = u64::MAX;
		mem.write_u32(DATA, n as u32);
		let mut vm = PpcVm::default();
		let stop = vm.run(VM_CODE_VA, &mut cpu, &mut mem, &block.code, &[]);
		assert!(matches!(stop, VmStop::Exit(_)));
		assert_eq!(vm.x87_calls, 0);
		assert_eq!(cpu.tsc, 1);
		assert_eq!(mem.read_u32(DATA + 4), (n as f32).to_bits());
	}
}

#[test]
fn single_copy_preserves_bits_tags_and_signed_zero() {
	for push in [&[][..], &[0x52]] {
		let code = [&[0xd9, 0x03], push, &[0xd9, 0x19, 0xdf, 0xe0]].concat();
		for x in [
			0.0f32,
			-0.0,
			1.5,
			-3.125,
			f32::MIN_POSITIVE,
			f32::MAX,
			f32::from_bits(1),
			f32::from_bits(0x7f80_0001),
			f32::INFINITY,
		] {
			for depth in [0, 7, 8] {
				check(&code, None, |cpu, mem| {
					for _ in 0..depth {
						cpu.fpu.push_bits(ONE);
					}
					cpu.regs[REG_EBX] = DATA + 1;
					cpu.regs[REG_ECX] = DATA + 3; // overlap the source
					mem.write_u32(DATA + 1, x.to_bits());
				});
			}
		}
	}
}

#[test]
fn faulting_store_recovers_input_overwritten_by_push() {
	for load in [0xdb, 0xd9] {
		let code = [
			0x39, 0xca, // cmp edx,ecx
			load, 0x44, 0x24, 0xfc, // fild/fld dword [esp-4]
			0x54, // push esp
			0xd9, 0x19, // fstp dword [ecx]
		];
		check(&code, Some(7), |cpu, mem| {
			cpu.regs[REG_ECX] = 0xf0000;
			mem.write_u32(STACK_TOP - 4, (-3.25f32).to_bits());
		});
	}
}

#[test]
fn push_between_load_and_store_can_alias_both() {
	let code = [
		0xdb, 0x44, 0x24, 0xfc, // fild dword [esp-4]
		0x54, // push esp
		0xd9, 0x1c, 0x24, // fstp dword [esp]
	];
	for depth in [0, 7, 8] {
		check(&code, None, |cpu, mem| {
			for _ in 0..depth {
				cpu.fpu.push_bits(ONE);
			}
			mem.write_u32(STACK_TOP - 4, 1);
		});
	}
}

#[test]
fn conversion_faults_leave_all_completed_instructions_visible() {
	let code = [
		0xdb, 0x03, // fild dword [ebx]
		0x52, // push edx
		0xd9, 0x19, // fstp dword [ecx]
	];
	for (reg, offset) in [(REG_EBX, 0), (REG_ESP, 2), (REG_ECX, 3)] {
		for cw in [0x37f, 0x77f] {
			check(&code, Some(offset), |cpu, mem| {
				cpu.regs[reg] = 0xf0004;
				cpu.fpu.cw = cw;
				mem.write_u32(DATA, i32::MAX as u32);
			});
		}
	}
}

#[test]
fn cold_store_cannot_borrow_later_alignment_proof() {
	let code = [
		0xdb, 0x03, // fild dword [ebx]
		0xd9, 0x19, // fstp dword [ecx]
		0x83, 0xe1, 0xfc, // and ecx,-4
	];
	check(&code, None, |cpu, mem| {
		cpu.regs[REG_ECX] = DATA + 5;
		cpu.fpu.cw = 0xf7f;
		mem.write_u32(DATA, i32::MAX as u32);
	});
}
