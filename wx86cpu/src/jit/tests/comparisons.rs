// SPDX-License-Identifier: GPL-2.0-only

use super::{
	CODE_BASE, CompileOutcome, CpuState, JitHelpers, MockHost, PpcVm, STACK_TOP, TEB_ADDR, TestMem,
	VM_CODE_VA, VmStop, compile_block, compile_both, lazy,
};
use crate::{
	cpu::flags::CF,
	jit::{LAZY_SUB32, ppc::R_LAZY_OP},
};

#[test]
fn three_way_branches_share_a_comparison() {
	for cmp in [&[0x39, 0xc8][..], &[0x66, 0x39, 0xc8], &[0x38, 0xc8]] {
		for (first, second) in [(0x72, 0x77), (0x7c, 0x7f), (0x75, 0x7a)] {
			let code = [cmp, &[first, 8, second, 4]].concat();
			for block in compile_both(&code) {
				assert_eq!(block.end_eip, CODE_BASE + code.len() as u32);
				assert_eq!(block.chain_slots.len(), 3);
				if second != 0x7a {
					assert!(!block.code.contains(&0x4e80_0421)); // bctrl
				}
			}
			for (a, b) in [(0, 0), (0, 1), (1, 0), (u32::MAX, 1), (0x100, 0)] {
				lazy::check(&code, a, b, None);
			}
		}
	}
}

#[test]
fn branch_pair_stops_on_truncated_fallthrough() {
	let mut mem = TestMem::new();
	let end = mem.ram.len() as u32;
	mem.load(end - 3, &[0x72, 8, 0x77]);
	let CompileOutcome::Block(block) = compile_block(&mem, end - 3, JitHelpers::default()) else {
		panic!("expected a branch");
	};
	assert_eq!(block.end_eip, end - 1);
	assert_eq!(block.chain_slots.len(), 2);
}

#[test]
fn incoming_comparison_checks_tag_and_borrow() {
	for cc in [2, 3, 6, 7] {
		for prefix in [
			&[0x39, 0xc8][..],   // cmp eax,ecx
			&[0x19, 0xc8],       // sbb eax,ecx
			&[0x66, 0x39, 0xc8], // cmp ax,cx
			&[0x85, 0xc0],       // test eax,eax
			&[0x90],             // clean flags
		] {
			let jcc = [0x70 + cc, 8];
			let jump = [prefix, &[0xeb, 0]].concat();
			for (mut start, end) in compile_both(&jump).into_iter().zip(compile_both(&jcc)) {
				// Replace only the first block's direct jump with a
				// fallthrough. The next block sees the live lazy tuple.
				start.code.truncate(start.chain_slots[0].insn_offset);
				start.code.extend_from_slice(&end.code);
				for (a, b) in [(0, 0), (1, 0), (0, 1), (0x10000, 1), (u32::MAX, u32::MAX)] {
					let mut mem = TestMem::new();
					mem.load(CODE_BASE, &jcc);
					mem.load(CODE_BASE - prefix.len() as u32, prefix);
					let init = || {
						let mut cpu = CpuState::new(STACK_TOP, TEB_ADDR);
						cpu.eip = CODE_BASE - prefix.len() as u32;
						cpu.regs[0] = a;
						cpu.regs[1] = b;
						cpu.eflags |= CF;
						cpu
					};
					let mut reference = init();
					let mut cpu = init();
					let mut vm = PpcVm::default();
					reference.step(&mut mem, &mut MockHost::default());
					reference.step(&mut mem, &mut MockHost::default());
					let VmStop::Exit(_) = vm.run(VM_CODE_VA, &mut cpu, &mut mem, &start.code, &[])
					else {
						panic!("unexpected fault");
					};
					assert_eq!(cpu.eip, reference.eip, "{prefix:x?} {cc} {a:x} {b:x}");
					assert_eq!(cpu.regs, reference.regs);
					assert_eq!(cpu.eflags, reference.eflags);
					if prefix[0] == 0x39 {
						assert_eq!(vm.gpr[R_LAZY_OP as usize], LAZY_SUB32);
					}
				}
			}
		}
	}
}
