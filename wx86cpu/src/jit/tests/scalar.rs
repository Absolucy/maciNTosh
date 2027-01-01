// SPDX-License-Identifier: GPL-2.0-only

use super::{
	BlockTarget, CODE_BASE, CompileOutcome, ContextPpc, CpuState, JitHelpers, Memory, PpcVm,
	STACK_TOP, TEB_ADDR, TestMem, VM_CODE_VA, VM_HELPER_MAT_FLAGS_VA, VmStop, compile_both,
	compile_for, lazy::check, rollback_from_ppc_context,
};
use crate::{
	cpu::flags::{CF, ZF},
	jit::ppc::{PpcEmitter, R_ECX, R_EDX, R_ESI},
};
use iced_x86::OpKind;

#[test]
fn byond_dispatch_mask_and_zero_use_four_words_including_flags() {
	let code = [
		0x8b, 0xd6, // mov edx,esi
		0x33, 0xc9, // xor ecx,ecx
		0x81, 0xe2, 0xff, 0xff, 0, 0, // and edx,0xffff
	];
	let mut expected = PpcEmitter::new();
	expected.rlwinm(R_EDX, R_ESI, 0, 16, 31);
	expected.li(R_ECX, 0);
	for (block, empty) in compile_both(&code).iter().zip(compile_both(&[0x90])) {
		assert_eq!(block.code.len() - empty.code.len(), 4);
		assert_eq!(block.code[..2], expected.code);
	}
	for xor in [0xc9, 0xf6, 0xd2] {
		let mut variant = code;
		variant[3] = xor; // zero an independent register, the source, or the destination
		check(&variant, 0xdead_beef, 0xff00_ffff, None);
	}
	// The next load can fault before it consumes the masked index.
	check(
		&[code.as_slice(), &[0x8b, 0x0b]].concat(),
		u32::MAX,
		1,
		Some(code.len()),
	);
}

#[test]
fn byte_mask_branches_preserve_both_results_and_flags() {
	for reg in 0..8 {
		for mask in [0, 1, 0x40, 0x41, 0x55, 0x80, 0xfe, 0xff] {
			for jump in [0x74, 0x75] {
				let code = [0xf6, 0xc0 + reg, mask, jump, 2];
				for value in [0, 0x01ff, 0x8040, 0xff55, 0x00ff_f000] {
					check(&code, value, !value, None);
				}
			}
		}
	}
}

#[test]
fn scalar_masks_cover_wrapping_masks_and_split_literals() {
	for mask in [
		0u32,
		1,
		0xff,
		0xffff,
		0x00ff_0000,
		0xffff_fffc,
		0x8000_00ff,
		0x8102,
		0x5432_0000,
		0x0123_4567,
		u32::MAX,
	] {
		for prefix in [&[0x25][..], &[0x8b, 0xc1, 0x25], &[0x35], &[0x0d], &[0xa9]] {
			let code = [prefix, &mask.to_le_bytes()].concat();
			for n in [0, 1, 0xabcd_1234, 0x8000_0000, u32::MAX] {
				check(&code, n, !n, None);
			}
		}
	}
	for n in 0..=255 {
		check(&[0x83, 0xe0, n], 0x1234_5678, 0, None);
	}
}

#[test]
fn a_relocated_immediate_that_looks_like_a_mask_keeps_its_fixup() {
	#[derive(Default)]
	struct Target(Vec<usize>);
	impl BlockTarget for Target {
		const WOWPPC: bool = true;
		const OFFLINE: bool = true;
		fn relocated(&self, ip: u32, kind: OpKind) -> bool {
			ip == CODE_BASE + 2 && kind == OpKind::Immediate32
		}
		fn rebase(&mut self, word: usize) {
			self.0.push(word);
		}
	}
	let mut mem = TestMem::new();
	mem.load(CODE_BASE, &[0x89, 0xc8, 0x25, 0xff, 0xff, 0, 0, 0xcc]);
	let mut target = Target::default();
	let CompileOutcome::Block(mut block) =
		compile_for(&mem, CODE_BASE, JitHelpers::default(), &mut target)
	else {
		panic!()
	};
	let word = &mut block.code[target.0[0]];
	assert_eq!(*word >> 26, 15);
	*word += 1; // rebase the literal from 0xffff to 0x1ffff
	let mut cpu = CpuState::new(STACK_TOP, TEB_ADDR);
	cpu.regs[1] = u32::MAX;
	let VmStop::Exit(_) = PpcVm::default().run(VM_CODE_VA, &mut cpu, &mut mem, &block.code, &[])
	else {
		panic!()
	};
	assert_eq!(cpu.regs[0], 0x1ffff);
}

#[test]
fn carry_pairs_and_chained_overflow_match_x86() {
	for pair in [
		&[0x01, 0xc8, 0x11, 0xca][..],         // add eax,ecx / adc edx,ecx
		&[0x29, 0xc8, 0x19, 0xc8],             // sub eax,ecx / sbb eax,ecx
		&[0x39, 0xc8, 0x19, 0xc0],             // cmp eax,ecx / sbb eax,eax
		&[0xf7, 0xd8, 0x19, 0xd2],             // neg eax / sbb edx,edx
		&[0xf7, 0xd8, 0x19, 0xc0],             // neg eax / sbb eax,eax
		&[0x83, 0xc0, 1, 0x83, 0xd1, 0xff],    // add eax,1 / adc ecx,-1
		&[0x83, 0xe8, 1, 0x83, 0xd9, 0xff],    // sub eax,1 / sbb ecx,-1
		&[0x01, 0xc8, 0x11, 0xc1, 0x11, 0xc2], // consume the high carry
		&[0x29, 0xc8, 0x19, 0xc1, 0x19, 0xc2],
		&[0x01, 0xc8, 0x90, 0x11, 0xc1],       // non-adjacent
		&[0x39, 0xc8, 0x19, 0x03],             // memory source
		&[0x66, 0x01, 0xc8, 0x66, 0x11, 0xc1], // partial registers
	] {
		for lhs in [0, 1, 0x7fff_ffff, 0x8000_0000, u32::MAX] {
			for rhs in [0, 1, 0x7fff_ffff, 0x8000_0000, u32::MAX] {
				check(pair, lhs, rhs, None);
				for cc in [0, 2, 4, 6, 8, 12, 14] {
					check(&[pair, &[0x70 + cc, 2]].concat(), lhs, rhs, None);
				}
			}
		}
	}
}

#[test]
fn deferred_conditions_reuse_compare_fields_across_guards() {
	// Two signed and two unsigned conditions, with changed input registers
	// and CR0 clobbered between. No materialization helper is necessary.
	let code = [
		0x39, 0xc8, // cmp eax,ecx
		0x0f, 0x92, 0xc0, // setb al
		0x0f, 0x9c, 0xc1, // setl cl
		0x8b, 0x13, // mov edx,[ebx]
		0x0f, 0x97, 0xc6, // seta dh
		0x7e, 2, // jle
	];
	for block in compile_both(&code) {
		assert!(!block.code.contains(&0x4e800421)); // bctrl
		let compares = block
			.code
			.iter()
			.filter(|&&word| word >> 26 == 31 && matches!(word >> 1 & 1023, 0 | 32))
			.count();
		assert_eq!(compares, 2);
	}
	for (a, b) in [
		(0, 0),
		(0, 1),
		(1, 0),
		(u32::MAX, 0),
		(0x7fff_ffff, 0x8000_0000),
	] {
		check(&code, a, b, None);
	}
}

#[test]
fn failed_rmw_store_rolls_back_flags_before_the_bit_or_atomic_op() {
	for op in [
		&[0x0f, 0xba, 0x2b, 0][..], // bts [ebx],0
		&[0x0f, 0xba, 0x33, 0],     // btr [ebx],0
		&[0x0f, 0xba, 0x3b, 0],     // btc [ebx],0
		&[0xf0, 0xff, 0x03],        // lock inc [ebx]
		&[0xf0, 0x01, 0x03],        // lock add [ebx],eax
	] {
		let code = [&[0x39, 0xc8][..], op].concat(); // cmp eax,ecx
		for mut block in compile_both(&code) {
			let mut mem = TestMem::new();
			let addr = 0x3000;
			mem.write_u32(addr, 0);
			let mut cpu = CpuState::new(STACK_TOP, TEB_ADDR);
			cpu.regs[1] = 1;
			cpu.regs[3] = addr;
			let mut vm = PpcVm {
				read_only: Some(addr),
				..PpcVm::default()
			};
			let VmStop::Fault { iar } = vm.run(VM_CODE_VA, &mut cpu, &mut mem, &block.code, &[])
			else {
				panic!("expected store fault")
			};
			for f in &mut block.faults {
				f.ppc_pc += VM_CODE_VA;
			}
			let ctx = ContextPpc {
				gpr: vm.gpr,
				iar,
				..unsafe { core::mem::zeroed() }
			};
			assert!(rollback_from_ppc_context(&mut cpu, &ctx, &block.faults));
			assert_eq!(cpu.eip, CODE_BASE + 2);
			assert_eq!(cpu.eflags & (CF | ZF), CF);
		}
	}
}

#[test]
fn carry_chain_rebases_both_immediates_without_clobbering_xer() {
	#[derive(Default)]
	struct Fixups(Vec<usize>, Vec<usize>);
	impl BlockTarget for Fixups {
		const WOWPPC: bool = true;
		const OFFLINE: bool = true;
		fn helper(&mut self, pos: usize) {
			self.1.push(pos);
		}
		fn relocated(&self, _: u32, kind: OpKind) -> bool {
			kind == OpKind::Immediate32
		}
		fn rebase(&mut self, word: usize) {
			self.0.push(word);
		}
	}

	let mut mem = TestMem::new();
	mem.load(CODE_BASE, &[
		0x05, 0x00, 0x80, 0x00, 0x15, // add eax,0x15008000
		0x81, 0xd1, 0xff, 0xff, 0xff, 0x15, // adc ecx,0x15ffffff
		0x72, 0x02, // jb +2
	]);
	let mut fixups = Fixups::default();
	let CompileOutcome::Block(mut block) =
		compile_for(&mem, CODE_BASE, JitHelpers::default(), &mut fixups)
	else {
		panic!()
	};
	// An ADC with an input carry needs the full flag helper. Resolve its
	// placeholder just as BlockTable does when loading the packed block.
	for slot in fixups.1 {
		block.code[slot] |= VM_HELPER_MAT_FLAGS_VA >> 16;
	}
	assert_eq!(fixups.0.len(), 4); // two immediates and two chain exits
	for pos in fixups.0 {
		let w = &mut block.code[pos];
		*w = (*w & !0xffff) | u32::from((*w as u16).wrapping_add(0xeb00));
	}
	let mut cpu = CpuState::new(STACK_TOP, TEB_ADDR);
	cpu.regs[0] = 0xffff_8000;
	cpu.regs[1] = 0xff00_0000;
	let VmStop::Exit(exit) = PpcVm::default().run(VM_CODE_VA, &mut cpu, &mut mem, &block.code, &[])
	else {
		panic!()
	};
	assert_eq!(cpu.regs[..2], [0, 0]);
	assert_eq!(cpu.eflags & (CF | ZF), CF | ZF);
	assert_eq!(exit.next_eip, CODE_BASE + 15 + 0xeb00_0000);
}
