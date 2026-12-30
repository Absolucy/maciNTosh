// SPDX-License-Identifier: GPL-2.0-only

use super::{
	CODE_BASE, ContextPpc, CpuState, Memory, MockHost, PpcVm, STACK_TOP, TEB_ADDR, TestMem,
	VM_CODE_VA, VmStop, compile_both, rollback_from_ppc_context,
};
use crate::cpu::flags::{ARITH_MASK, DF};

// Clobber both input registers, then CR0 via stack and load alignment checks.
const PRESERVE: &[u8] = &[
	0x89, 0xF0, // mov eax, esi
	0x8D, 0x4B, 4, // lea ecx, [ebx+4]
	0x51, 0x5D, // push ecx / pop ebp
	0x8B, 0x13, // mov edx, [ebx]
];

// Stop at the first transfer, or just before the faulting guest load.
pub(super) fn check(code: &[u8], lhs: u32, rhs: u32, fault: Option<usize>) {
	let addr = if fault.is_some() {
		0x000F_0000
	} else {
		0x3000 + (lhs & 3)
	};
	let initial = || {
		let mut cpu = CpuState::new(STACK_TOP, TEB_ADDR);
		cpu.eip = CODE_BASE;
		cpu.eflags |= ARITH_MASK | DF;
		cpu.regs = [lhs, rhs, 0xDEAD_BEEF, addr, STACK_TOP, 0, 0x1234, 0];
		let mut mem = TestMem::new();
		mem.load(CODE_BASE, code);
		mem.load(CODE_BASE + code.len() as u32, &[0xCC]);
		if fault.is_none() {
			mem.write_u32(addr, 0x5678_9ABC);
		}
		(cpu, mem)
	};
	let (mut reference, mut ram) = initial();
	while reference.eip < CODE_BASE + fault.unwrap_or(code.len()) as u32 {
		reference.step(&mut ram, &mut MockHost::default());
	}
	for (kind, block) in ["live", "offline"].into_iter().zip(compile_both(code)) {
		let (mut cpu, mut mem) = initial();
		let mut vm = PpcVm::default();
		match vm.run(VM_CODE_VA, &mut cpu, &mut mem, &block.code, &[]) {
			VmStop::Exit(_) => assert!(fault.is_none()),
			VmStop::Fault { iar } => {
				assert!(fault.is_some());
				let ctx = ContextPpc {
					gpr: vm.gpr,
					iar: iar - VM_CODE_VA, // uninstalled block uses relative fault PCs
					// SAFETY: remaining CONTEXT fields are integers or floats.
					..unsafe { core::mem::zeroed() }
				};
				assert!(rollback_from_ppc_context(&mut cpu, &ctx, &block.faults));
			}
		}
		let case = (code, lhs, rhs, kind);
		assert_eq!(cpu.eip, reference.eip, "{case:x?}");
		assert_eq!(cpu.regs, reference.regs, "{case:x?}");
		assert_eq!(cpu.get_eflags(), reference.get_eflags(), "{case:x?}");
		assert_eq!(mem.read_u32(STACK_TOP - 4), ram.read_u32(STACK_TOP - 4));
	}
}

#[test]
fn compare_and_test_survive_register_changes_and_guards() {
	for op in [
		&[0x39, 0xC8][..],
		&[0x85, 0xC8], // cmp / test eax, ecx
		&[0x85, 0xC0], // test eax, eax
		&[0x38, 0xC8],
		&[0x84, 0xC8], // al, cl
		&[0x66, 0x39, 0xC8],
		&[0x66, 0x85, 0xC8], // ax, cx
	] {
		for cc in 0..16 {
			for end in [
				&[0x70 + cc, 2][..],      // jcc +2
				&[0x0F, 0x40 + cc, 0x33], // cmovcc esi, [ebx]
				&[0x0F, 0x90 + cc, 0xC2], // setcc dl
			] {
				let code = [op, PRESERVE, end].concat();
				for (a, b) in [
					(0, 0),
					(0, 1),
					(1, 0),
					(0x8000_8080, 1),
					(0x7FFF_7F7F, u32::MAX),
					(0x8000_0000, 1),
					(0x7FFF_FFFF, u32::MAX),
					(u32::MAX, u32::MAX),
				] {
					check(&code, a, b, None);
				}
			}
		}
	}
}

#[test]
fn inc_and_dec_preserve_pending_carry_and_replace_sign_and_zero() {
	for op in [0x40, 0x48] {
		// inc / dec eax
		for cc in [2, 4, 5, 8, 9, 12, 15] {
			// cmp eax,ecx / inc or dec / mov esi,eax / jcc
			let code = [0x39, 0xC8, op, 0x89, 0xC6, 0x70 + cc, 2];
			for a in [0, 1, 0x7FFF_FFFF, 0x8000_0000, u32::MAX] {
				for b in [0, u32::MAX] {
					check(&code, a, b, None);
				}
			}
		}
	}
}

#[test]
fn load_fault_recovers_comparison_even_when_following_xor_kills_flags() {
	for op in [0x39, 0x85] {
		for load in [&[0x8B, 0x13][..], &[0x0F, 0x45, 0x33]] {
			// mov edx,[ebx] / cmovne esi,[ebx]
			let prefix = [&[op, 0xC8][..], &PRESERVE[..PRESERVE.len() - 2]].concat();
			let code = [prefix.as_slice(), load, &[0x31, 0xC0]].concat();
			for (a, b) in [(0, 0), (0, 1), (0x8000_0000, 1), (u32::MAX, u32::MAX)] {
				check(&code, a, b, Some(prefix.len()));
			}
		}
	}
}

#[test]
fn deferred_results_match_through_repeated_partial_flag_writes() {
	// Include zero-count shifts, which must preserve the entire prior
	// tuple, and parity checks that force a helper between CR reads.
	let producers: &[&[u8]] = &[
		&[0x39, 0xc8],
		&[0x84, 0xe0],
		&[0x01, 0xc8],
		&[0x66, 0x29, 0xc8],
		&[0x11, 0xc8],
		&[0x19, 0xc8],
		&[0x48],
		&[0x66, 0x40],
		&[0xf7, 0xd8],
	];
	let updates: &[&[u8]] = &[
		&[0x11, 0xca],
		&[0x19, 0xc2],
		&[0x0f, 0x92, 0xc2, 0x0f, 0x9a, 0xc6],
		&[0x42, 0x4a],
		&[0xd3, 0xe2],
		&[0xd3, 0xfa],
		&[0xd3, 0xc2],
		&[0x9f, 0x9e],
		&[0xf8],
		&[0xf9],
	];
	for &producer in producers {
		for &update in updates {
			for cc in 0..16 {
				let code = [producer, update, &[0x70 + cc, 2]].concat();
				for (a, b) in [(0, 0), (1, 32), (0x8000_0000, 1), (u32::MAX, u32::MAX)] {
					check(&code, a, b, None);
				}
			}
		}
	}
}
