// SPDX-License-Identifier: GPL-2.0-only

use super::{
	BLOCK_BUDGET, CODE_BASE, CompileOutcome, CompiledBlockBuf, ContextPpc, CpuState, EXIT_CHAIN,
	JitHelpers, Memory, MockHost, PpcVm, STACK_TOP, TEB_ADDR, TestMem, VM_CODE_VA, VmStop,
	compile_for, offline_block, rollback_from_ppc_context,
};
use crate::{
	cpu::{
		REG_EAX, REG_ECX, REG_ESI,
		flags::{ARITH_MASK, DF},
	},
	jit::{EXIT_BUDGET, compile::Live, ppc::R_BUDGET},
};

// BYOND 506.1251, byondcore.dll+0xdc599. Equal sleep times stay FIFO.
const WALK: &[u8] = &[
	0x39, 0xb0, 0x88, 0, 0, 0, // cmp [eax+88h],esi
	0x7f, 0x10, // jg done
	0x8d, 0x88, 0x8c, 0, 0, 0, // lea ecx,[eax+8ch]
	0x8b, 0x80, 0x8c, 0, 0, 0, // mov eax,[eax+8ch]
	0x85, 0xc0, // test eax,eax
	0x75, 0xe8, // jne walk
];

fn live(mem: &TestMem, entry: u32) -> CompiledBlockBuf {
	let CompileOutcome::Block(block) =
		compile_for(mem, entry, JitHelpers::default(), &mut Live::<true>)
	else {
		panic!("expected a compiled loop header");
	};
	block
}

fn blocks(mem: &mut TestMem, code: &[u8]) -> [CompiledBlockBuf; 2] {
	let offline = offline_block(mem, code);
	let live = live(mem, CODE_BASE);
	for b in [&live, &offline] {
		assert_eq!(b.end_eip, CODE_BASE + code.len() as u32);
		assert!(b.faults.windows(2).all(|w| w[0].ppc_pc < w[1].ppc_pc));
	}
	[live, offline]
}

fn cpu(node: u32, key: u32) -> CpuState {
	let mut cpu = CpuState::new(STACK_TOP, TEB_ADDR);
	cpu.eip = CODE_BASE;
	cpu.regs[REG_EAX] = node;
	cpu.regs[REG_ECX] = 0x11223344;
	cpu.regs[REG_ESI] = key;
	cpu.eflags |= ARITH_MASK | DF;
	cpu
}

fn step(cpu: &mut CpuState, mem: &mut TestMem, count: usize) {
	for _ in 0..count {
		cpu.step(mem, &mut MockHost::default());
	}
}

#[test]
fn ordered_walk_matches_both_exits_and_unaligned_links() {
	let mut mem = TestMem::new();
	for opcode in [0x39, 0x3b] {
		for cc in [2, 3, 4, 5, 6, 7, 12, 13, 14, 15] {
			let mut code = WALK.to_vec();
			code[0] = opcode;
			code[6] = 0x70 + cc;
			code[7] += 4; // unequal exit destinations
			for block in blocks(&mut mem, &code) {
				for offset in 0..4 {
					let head = 0x2000 + offset;
					let next = 0x2200 + (offset + 1) % 4;
					mem.write_u32(head + 0x88, 0x8000_0000);
					mem.write_u32(head + 0x8c, next);
					mem.write_u32(next + 0x88, 1);
					mem.write_u32(next + 0x8c, 0);
					for key in [0, 1, 0x8000_0000, 0x7fff_ffff, u32::MAX] {
						let mut actual = cpu(head, key);
						let mut reference = cpu(head, key);
						let stop = PpcVm::default().run(
							VM_CODE_VA,
							&mut actual,
							&mut mem,
							&block.code,
							&[],
						);
						assert!(matches!(stop,VmStop::Exit(exit) if exit.reason == EXIT_CHAIN));
						for _ in 0..12 {
							step(&mut reference, &mut mem, 1);
							if reference.eip >= block.end_eip {
								break;
							}
						}
						assert_eq!(actual.eip, reference.eip);
						assert_eq!(actual.regs, reference.regs);
						assert_eq!(actual.get_eflags(), reference.get_eflags());
					}
				}
			}
		}
	}
}

#[test]
fn cyclic_walk_yields_with_test_flags_and_resumes() {
	let mut mem = TestMem::new();
	let node = 0x2000;
	mem.write_u32(node + 0x88, 3);
	mem.write_u32(node + 0x8c, node);
	for block in blocks(&mut mem, WALK) {
		let mut actual = cpu(node, 3);
		let mut reference = cpu(node, 3);
		let mut vm = PpcVm::default();
		let stop = vm.run(VM_CODE_VA, &mut actual, &mut mem, &block.code, &[]);
		assert!(matches!(stop,VmStop::Exit(exit) if exit.reason == EXIT_BUDGET));
		step(&mut reference, &mut mem, BLOCK_BUDGET as usize * 6);
		assert_eq!(actual.eip, CODE_BASE);
		assert_eq!(actual.regs, reference.regs);
		assert_eq!(actual.get_eflags(), reference.get_eflags());
		assert!(vm.insns_executed < 16 * u64::from(BLOCK_BUDGET));
		actual.regs[REG_ESI] = 2;
		let stop = vm.run(VM_CODE_VA, &mut actual, &mut mem, &block.code, &[]);
		assert!(matches!(stop,VmStop::Exit(exit) if exit.next_eip == block.end_eip));
		assert_eq!(vm.gpr[R_BUDGET as usize], BLOCK_BUDGET);
	}
}

#[test]
fn fault_at_each_load_preserves_the_last_completed_instruction() {
	let mut mem = TestMem::new();
	mem.ram.resize(0xf0000, 0);
	for block in blocks(&mut mem, WALK) {
		for (node, completed) in [
			(0xf0000 - 0x88, 0), // first comparison
			(0xf0000 - 0x8c, 3), // link after LEA
			(0xf0000 - 0x8d, 3), // second byte of link
			(0x2000, 6),         // next comparison sees the preceding TEST
		] {
			mem.write_u32(0x208c, 0xf0000);
			let mut actual = cpu(node, 1);
			let mut reference = cpu(node, 1);
			step(&mut reference, &mut mem, completed);
			let mut vm = PpcVm::default();
			let VmStop::Fault { iar } = vm.run(VM_CODE_VA, &mut actual, &mut mem, &block.code, &[])
			else {
				panic!("expected fault");
			};
			let ctx = ContextPpc {
				gpr: vm.gpr,
				iar: iar - VM_CODE_VA,
				// SAFETY: CONTEXT contains only numbers.
				..unsafe { core::mem::zeroed() }
			};
			assert!(rollback_from_ppc_context(&mut actual, &ctx, &block.faults));
			assert_eq!(actual.eip, reference.eip);
			assert_eq!(actual.regs, reference.regs);
			assert_eq!(actual.get_eflags(), reference.get_eflags());
		}
	}
}

#[test]
fn walk_without_predecessor_uses_other_registers_and_signed_offsets() {
	// cmp [edi-4],ebx / je done / mov edi,[edi] / test edi,edi / jne walk
	let code = [
		0x39, 0x5f, 0xfc, 0x74, 6, 0x8b, 0x3f, 0x85, 0xff, 0x75, 0xf5,
	];
	let mut mem = TestMem::new();
	mem.write_u32(0x2000, 0x2100);
	mem.write_u32(0x20fc, 42);
	for block in blocks(&mut mem, &code) {
		let mut actual = cpu(0, 0);
		actual.regs[crate::cpu::REG_EDI] = 0x2000;
		actual.regs[crate::cpu::REG_EBX] = 42;
		let stop = PpcVm::default().run(VM_CODE_VA, &mut actual, &mut mem, &block.code, &[]);
		assert!(matches!(stop,VmStop::Exit(exit) if exit.next_eip == block.end_eip));
		assert_eq!(actual.regs[crate::cpu::REG_EDI], 0x2100);
	}
}

#[test]
fn near_misses_and_page_boundaries_keep_the_original_branch() {
	let mut mem = TestMem::new();
	for (pos, byte) in [
		(9, 0xb0),
		(9, 0x80),
		(10, 0x88),
		(15, 0x90),
		(21, 0xc9),
		(22, 0x74),
		(23, 0xe9),
	] {
		let mut code = WALK.to_vec();
		code[pos] = byte;
		mem.load(CODE_BASE, &code);
		assert_eq!(live(&mem, CODE_BASE).end_eip, CODE_BASE + 8);
	}
	// The untaken path would fetch from an unmapped page.
	for len in 8..WALK.len() {
		let ip = (mem.ram.len() - len) as u32;
		mem.load(ip, &WALK[..len]);
		assert_eq!(live(&mem, ip).end_eip, ip + 8);
	}
}
