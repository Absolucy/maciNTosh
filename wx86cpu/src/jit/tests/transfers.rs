// SPDX-License-Identifier: GPL-2.0-only

use super::{
	CODE_BASE, CompileOutcome, CpuState, EXIT_INTERPRET, JitHelpers, MockHost, PpcVm, STACK_TOP,
	TEB_ADDR, TestMem, VM_CODE_VA, VmStop, compile_block, offline_block,
};
use crate::cpu::flags::{ARITH_MASK, DF};

fn check_move(code: &[u8]) {
	let mut mem = TestMem::new();
	let offline = offline_block(&mut mem, code);
	let CompileOutcome::Block(live) = compile_block(&mem, CODE_BASE, JitHelpers::default()) else {
		panic!("expected a compiled register move");
	};
	// The low and high bytes of each source have different values and
	// opposite signs. All upper halves are nonzero and distinct.
	let initial = || {
		let mut cpu = CpuState::new(STACK_TOP, TEB_ADDR);
		cpu.eip = CODE_BASE;
		cpu.eflags |= ARITH_MASK | DF;
		cpu.regs = [
			0x1234_807F,
			0x2345_7F80,
			0x3456_FF00,
			0x4567_01FE,
			0x5678_F531,
			0x6789_0CA2,
			0x789A_DD17,
			0x89AB_3CC9,
		];
		cpu
	};
	let mut reference = initial();
	reference.step(&mut mem, &mut MockHost::default());
	assert_eq!(reference.eip, CODE_BASE + code.len() as u32);
	for block in [live, offline] {
		let mut cpu = initial();
		let VmStop::Exit(exit) =
			PpcVm::default().run(VM_CODE_VA, &mut cpu, &mut mem, &block.code, &[])
		else {
			panic!("unexpected fault");
		};
		assert_eq!(exit.reason, EXIT_INTERPRET);
		assert_eq!(cpu.eip, reference.eip);
		assert_eq!(cpu.regs, reference.regs, "instruction {code:02x?}");
		assert_eq!(cpu.get_eflags(), reference.get_eflags());
	}
}

#[test]
fn register_moves_match_the_interpreter_for_all_aliases() {
	for modrm in 0xC0..=0xFF {
		check_move(&[0x88, modrm]); // mov r8,r8
		check_move(&[0x66, 0x89, modrm]); // mov r16,r16
		check_move(&[0x89, modrm]); // mov r32,r32
		for op in [0xB6, 0xBE] {
			check_move(&[0x66, 0x0F, op, modrm]); // movzx/sx r16,r8
			check_move(&[0x0F, op, modrm]); // movzx/sx r32,r8
			check_move(&[0x0F, op + 1, modrm]); // movzx/sx r32,r16
		}
	}
}

#[test]
fn register_moves_use_one_ppc_instruction_when_possible() {
	let mut mem = TestMem::new();
	let overhead = offline_block(&mut mem, &[0x90]).code.len();
	for (code, words) in [
		(&[0x88, 0xDC][..], 1),   // mov ah,bl
		(&[0x88, 0xE0], 1),       // mov al,ah
		(&[0x66, 0x89, 0xF0], 1), // mov ax,si
		(&[0x89, 0xC0], 0),       // mov eax,eax
		(&[0x89, 0xF2], 1),       // mov edx,esi
		(&[0x0F, 0xB6, 0xC4], 1), // movzx eax,ah
		(&[0x0F, 0xBE, 0xC1], 1), // movsx eax,cl
		(&[0x0F, 0xBF, 0xF6], 1), // movsx esi,si
		(&[0x0F, 0xBE, 0xC4], 2), // movsx eax,ah
	] {
		assert_eq!(offline_block(&mut mem, code).code.len(), overhead + words);
	}
}
