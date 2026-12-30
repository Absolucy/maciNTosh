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

#[test]
fn displaced_transfers_keep_aliases_at_all_alignments() {
	use super::{Memory, compile_both};
	for op in [
		&[0x8b, 0x40, 8][..],      // mov eax,[eax+8]
		&[0x0f, 0xb7, 0x40, 6],    // movzx eax,word [eax+6]
		&[0x66, 0x8b, 0x40, 6],    // mov ax,[eax+6]
		&[0x89, 0x40, 0xfc],       // mov [eax-4],eax
		&[0x66, 0x89, 0x40, 0xfe], // mov [eax-2],ax
		&[0x8b, 0x40, 3],          // misaligned displacement
		&[0x8b, 0x04, 0x80],       // mov eax,[eax+eax*4]
	] {
		for block in compile_both(op) {
			assert!(block.faults.windows(2).all(|f| f[0].ppc_pc < f[1].ppc_pc));
			for addr in 0x100..0x108 {
				let mut mem = TestMem::new();
				let mut reference = TestMem::new();
				for m in [&mut mem, &mut reference] {
					m.load(CODE_BASE, op);
					m.write_u32(addr + 3, 0x1234_abcd);
					m.write_u32(addr + 8, 0x7654_3210);
					m.write_u32(addr * 5, 0xdead_beef);
				}
				let init = || {
					let mut cpu = CpuState::new(STACK_TOP, TEB_ADDR);
					cpu.eip = CODE_BASE;
					cpu.regs[0] = addr;
					cpu
				};
				let mut expected = init();
				expected.step(&mut reference, &mut MockHost::default());
				let mut cpu = init();
				let VmStop::Exit(_) =
					PpcVm::default().run(VM_CODE_VA, &mut cpu, &mut mem, &block.code, &[])
				else {
					panic!("unexpected fault");
				};
				assert_eq!(cpu.regs, expected.regs);
				assert_eq!(mem.ram, reference.ram);
			}
		}
	}
}

#[test]
fn last_byte_fault_preserves_the_load_base_and_pending_flags() {
	use super::{ContextPpc, compile_both, rollback_from_ppc_context};
	use crate::cpu::flags::{CF, ZF};
	for (op, width) in [
		(&[0x8b, 0x40, 8][..], 4),   // mov eax,[eax+8]
		(&[0x0f, 0xb7, 0x40, 8], 2), // movzx eax,word [eax+8]
	] {
		let code = [&[0x39, 0xc8][..], op, &[0x31, 0xc9]].concat();
		for block in compile_both(&code) {
			let mut mem = TestMem::new();
			mem.ram.resize(0xf0000, 0x55);
			let base = 0xf0000 - (width - 1) - 8;
			let mut cpu = CpuState::new(STACK_TOP, TEB_ADDR);
			cpu.regs[0] = base;
			cpu.regs[1] = base + 1;
			let mut vm = PpcVm::default();
			let VmStop::Fault { iar } = vm.run(VM_CODE_VA, &mut cpu, &mut mem, &block.code, &[])
			else {
				panic!("expected the final byte to fault");
			};
			let ctx = ContextPpc {
				gpr: vm.gpr,
				iar: iar - VM_CODE_VA,
				// SAFETY: the unused registers are integer or floating-point
				// values.
				..unsafe { core::mem::zeroed() }
			};
			assert!(rollback_from_ppc_context(&mut cpu, &ctx, &block.faults));
			assert_eq!(cpu.eip, CODE_BASE + 2);
			assert_eq!(cpu.regs[0], base);
			assert_eq!(cpu.eflags & (CF | ZF), CF);
		}
	}
}

#[test]
fn single_string_copies_follow_df_without_consuming_ecx() {
	use super::{Memory, compile_both};
	use crate::cpu::{REG_ECX, REG_EDI, REG_ESI};
	for code in [
		&[0xa4][..],
		&[0x66, 0xa5],
		&[0xa5],
		&[0xa5, 0xa5, 0x50, 0xa5], // movsd / movsd / push eax / movsd
	] {
		for block in compile_both(code) {
			assert_eq!(block.end_eip, CODE_BASE + code.len() as u32);
			for df in [0, DF] {
				for offset in 0..4 {
					let initial = || {
						let mut cpu = CpuState::new(STACK_TOP, TEB_ADDR);
						cpu.eip = CODE_BASE;
						cpu.eflags |= ARITH_MASK | df;
						cpu.regs[REG_ECX] = 51;
						cpu.regs[REG_ESI] = 0x2010 + offset;
						cpu.regs[REG_EDI] = 0x3013 - offset;
						let mut mem = TestMem::new();
						mem.load(CODE_BASE, code);
						for i in 0..32 {
							mem.write_u8(0x2000 + i, i as u8 + 1);
						}
						(cpu, mem)
					};
					let (mut expected, mut ram) = initial();
					while expected.eip < block.end_eip {
						expected.step(&mut ram, &mut MockHost::default());
					}
					let (mut cpu, mut mem) = initial();
					let VmStop::Exit(_) =
						PpcVm::default().run(VM_CODE_VA, &mut cpu, &mut mem, &block.code, &[])
					else {
						panic!("unexpected fault");
					};
					assert_eq!(cpu.regs, expected.regs);
					assert_eq!(cpu.eflags, expected.eflags);
					assert_eq!(mem.ram, ram.ram);
				}
			}
		}
	}
}

#[test]
fn single_movsd_keeps_both_pointers_and_flags_on_a_store_fault() {
	use super::lazy;
	// cmp eax,ecx / mov edi,ebx / mov esi,esp / movsd / xor eax,eax
	lazy::check(
		&[0x39, 0xc8, 0x89, 0xdf, 0x89, 0xe6, 0xa5, 0x31, 0xc0],
		1,
		2,
		Some(6),
	);
}
