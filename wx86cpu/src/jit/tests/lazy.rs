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

#[test]
fn shifts_and_multiplies_avoid_materialize_helper() {
	// Dirty ADD sets AF; a trailing memory load keeps flags live for fault
	// rollback. Shifts and multiplies must still avoid jit_materialize_flags.
	let ops: &[&[u8]] = &[
		&[0xC1, 0xE0, 0x05],             // shl eax, 5
		&[0xC1, 0xE8, 0x05],             // shr eax, 5
		&[0xC1, 0xF8, 0x05],             // sar eax, 5
		&[0xD3, 0xE0],                   // shl eax, cl
		&[0xD3, 0xE8],                   // shr eax, cl
		&[0xD3, 0xF8],                   // sar eax, cl
		&[0xF7, 0xE1],                   // mul ecx
		&[0xF7, 0xE9],                   // imul ecx
		&[0x0F, 0xAF, 0xC1],             // imul eax, ecx
		&[0x69, 0xC1, 0x10, 0x4D, 0, 0], // imul eax, ecx, 0x4d10
	];
	for &op in ops {
		let code = [&[0x01, 0xC8][..], op, &[0x8B, 0x13]].concat();
		for block in compile_both(&code) {
			assert!(!block.code.contains(&0x4e80_0421), "{op:x?}");
		}
		for (a, b) in [
			(0x0F, 0),
			(0x0F, 1),
			(0x8000_000F, 5),
			(0x7FFF_FFFF, 31),
			(0x8000_0000, 32),
			(u32::MAX, 0x10001),
		] {
			check(&code, a, b, None);
			check(&code, a, b, Some(2 + op.len()));
		}
	}
}

#[test]
fn inc_and_dec_signed_branches_avoid_materialize_helper() {
	// Leading XOR clears lazy carry so ensure_carry stays inline; every signed
	// Jcc after INC/DEC (including RtlLeaveCriticalSection's LOCK DEC; JGE)
	// must emit direct CR6 compares without calling jit_materialize_flags.
	let ops: &[&[u8]] = &[
		&[0x40],             // inc eax
		&[0x48],             // dec eax
		&[0x66, 0x40],       // inc ax
		&[0x66, 0x48],       // dec ax
		&[0xFE, 0xC0],       // inc al
		&[0xFE, 0xC8],       // dec al
		&[0xF0, 0xFF, 0x0B], // lock dec dword ptr [ebx]
	];
	let values = [
		0,
		1,
		2,
		0x7F,
		0x80,
		0xFF,
		0x7FFF,
		0x8000,
		0xFFFF,
		0x7FFF_FFFF,
		0x8000_0000,
		u32::MAX - 1,
		u32::MAX,
	];
	for &op in ops {
		for cc in 12..=15 {
			let code = [&[0x31, 0xD2][..], op, &[0x70 + cc, 2]].concat();
			for block in compile_both(&code) {
				assert!(!block.code.contains(&0x4e80_0421), "{op:x?} cc={cc}");
			}
			for &v in &values {
				if op[0] == 0xF0 {
					let mut mem = TestMem::new();
					mem.load(CODE_BASE, &code);
					mem.load(CODE_BASE + code.len() as u32, &[0xCC]);
					mem.write_u32(0x3000, v);
					let init = || {
						let mut cpu = CpuState::new(STACK_TOP, TEB_ADDR);
						cpu.eip = CODE_BASE;
						cpu.regs[3] = 0x3000;
						cpu
					};
					let mut reference = init();
					let mut ref_mem = TestMem {
						ram: mem.ram.clone(),
					};
					while reference.eip < CODE_BASE + code.len() as u32 {
						reference.step(&mut ref_mem, &mut MockHost::default());
					}
					for block in compile_both(&code) {
						let mut cpu = init();
						let mut jit_mem = TestMem {
							ram: mem.ram.clone(),
						};
						let mut vm = PpcVm::default();
						let VmStop::Exit(_) =
							vm.run(VM_CODE_VA, &mut cpu, &mut jit_mem, &block.code, &[])
						else {
							panic!("unexpected fault");
						};
						assert_eq!(vm.mat_flags_calls, 0);
						assert_eq!(cpu.eip, reference.eip, "v={v:#x} cc={cc}");
						assert_eq!(cpu.get_eflags(), reference.get_eflags(), "v={v:#x} cc={cc}");
						assert_eq!(jit_mem.read_u32(0x3000), ref_mem.read_u32(0x3000));
					}
				} else {
					check(&code, v, 0, None);
				}
			}
		}
	}
}

#[test]
fn carry_sync_fast_paths_skip_helper_and_keep_fault_rollback() {
	// Chain every hot incoming lazy tag directly into a second block whose
	// first carry-sensitive instruction runs under LazyState::Unknown.
	let prefixes: &[&[u8]] = &[
		&[0x90],       // LAZY_NONE
		&[0x39, 0xC8], // LAZY_SUB32 (cmp)
		&[0x19, 0xC8], // LAZY_SUB32 (sbb with borrow!)
		&[0x01, 0xC8], // LAZY_ADD32 (add)
		&[0x11, 0xC8], // LAZY_ADD32 (adc with carry!)
		&[0x40],       // LAZY_INC32
		&[0x48],       // LAZY_DEC32
		&[0x85, 0xC0], // LAZY_LOGIC32
		&[0xD3, 0xE0], // LAZY_SHL32 (or prior tag when cl & 31 == 0)
	];
	let tails: &[(&[u8], bool)] = &[
		// byondcore+0x12c2ad sort-loop pattern: inc before a memory store
		(&[0x42, 0x89, 0x13, 0x81, 0xE2, 0xFF, 0xFF, 0, 0], true),
		// byondcore+0x1425e7 chained SBB (Unknown then Dirty carry_in)
		(&[0x19, 0xD2, 0x83, 0xDA, 0xFF], false),
		// ntdll+0x255ef critical-section lock inc
		(&[0xF0, 0xFF, 0x03], true),
	];
	for &prefix in prefixes {
		let first_code = [prefix, &[0xEB, 0]].concat();
		for &(tail, can_fault) in tails {
			for (mut start, end) in compile_both(&first_code)
				.into_iter()
				.zip(compile_both(tail))
			{
				start.code.truncate(start.chain_slots[0].insn_offset);
				let tail_base = start.code.len() as u32 * 4;
				start.code.extend_from_slice(&end.code);
				let mut faults = start.faults;
				for f in end.faults {
					faults.push(crate::jit::FaultEntry {
						ppc_pc: tail_base + f.ppc_pc,
						x86_eip: f.x86_eip,
					});
				}
				for (a, b, cf) in [
					(0, 0, 0u32),
					(0, 1, 1),
					(1, 0, 1),
					(0, u32::MAX, 1),
					(u32::MAX, u32::MAX, 1),
					(0x8000_0000, 1, 0),
					(0x7FFF_FFFF, 31, 1),
				] {
					for fault in if can_fault {
						&[false, true][..]
					} else {
						&[false]
					} {
						let addr = 0x3000;
						let mut mem = TestMem::new();
						mem.load(CODE_BASE - prefix.len() as u32, prefix);
						mem.load(CODE_BASE, tail);
						mem.load(CODE_BASE + tail.len() as u32, &[0xCC]);
						mem.write_u32(addr, 0x1234_5678);
						let init = || {
							let mut cpu = CpuState::new(STACK_TOP, TEB_ADDR);
							cpu.eip = CODE_BASE - prefix.len() as u32;
							cpu.regs = [a, b, 0x42, addr, STACK_TOP, 0, 0, 0];
							cpu.eflags = (cpu.eflags & !1) | cf;
							cpu
						};
						let mut reference = init();
						let mut ref_mem = TestMem {
							ram: mem.ram.clone(),
						};
						let stop_at = if *fault {
							// Fault hits at the first memory insn in `tail`.
							CODE_BASE + u32::from(tail[0] == 0x42)
						} else {
							CODE_BASE + tail.len() as u32
						};
						while reference.eip < stop_at {
							reference.step(&mut ref_mem, &mut MockHost::default());
						}

						let mut cpu = init();
						let mut vm = PpcVm {
							read_only: fault.then_some(addr),
							..PpcVm::default()
						};
						match vm.run(VM_CODE_VA, &mut cpu, &mut mem, &start.code, &[]) {
							VmStop::Exit(_) => assert!(!fault),
							VmStop::Fault { iar } => {
								assert!(*fault);
								let ctx = ContextPpc {
									gpr: vm.gpr,
									iar: iar - VM_CODE_VA,
									..unsafe { core::mem::zeroed() }
								};
								assert!(rollback_from_ppc_context(&mut cpu, &ctx, &faults));
							}
						}
						assert_eq!(vm.mat_flags_calls, 0, "{prefix:x?} -> {tail:x?}");
						assert_eq!(cpu.eip, reference.eip, "{prefix:x?} -> {tail:x?}");
						assert_eq!(cpu.regs, reference.regs, "{prefix:x?} -> {tail:x?}");
						assert_eq!(
							cpu.get_eflags(),
							reference.get_eflags(),
							"{prefix:x?} -> {tail:x?} ({a:#x}, {b:#x}, cf={cf}, fault={fault})"
						);
						assert_eq!(mem.read_u32(addr), ref_mem.read_u32(addr));
					}
				}
			}
		}
	}
}

#[test]
fn shared_carry_stub_handles_all_25_lazy_tags_without_rust_helper() {
	// Exercise every remaining narrow arithmetic and shift lazy tag via the
	// WOWPPC offline emitter's shared `bl ensure_carry` stub, verifying exact
	// CF and full rollback on a faulting memory INC.
	let prefixes: &[&[u8]] = &[
		&[0x00, 0xC8],       // LAZY_ADD8 (add al, cl)
		&[0x10, 0xC8],       // LAZY_ADD8 with carry_in (adc al, cl)
		&[0x66, 0x01, 0xC8], // LAZY_ADD16 (add ax, cx)
		&[0x66, 0x11, 0xC8], // LAZY_ADD16 with carry_in (adc ax, cx)
		&[0x28, 0xC8],       // LAZY_SUB8 (sub al, cl)
		&[0x18, 0xC8],       // LAZY_SUB8 with borrow_in (sbb al, cl)
		&[0x66, 0x29, 0xC8], // LAZY_SUB16 (sub ax, cx)
		&[0x66, 0x19, 0xC8], // LAZY_SUB16 with borrow_in (sbb ax, cx)
		&[0xFE, 0xC0],       // LAZY_INC8
		&[0x66, 0x40],       // LAZY_INC16
		&[0xFE, 0xC8],       // LAZY_DEC8
		&[0x66, 0x48],       // LAZY_DEC16
		&[0x84, 0xC0],       // LAZY_LOGIC8
		&[0x66, 0x85, 0xC0], // LAZY_LOGIC16
		&[0xD2, 0xE0],       // LAZY_SHL8 (shl al, cl)
		&[0x66, 0xD3, 0xE0], // LAZY_SHL16 (shl ax, cl)
		&[0xD2, 0xE8],       // LAZY_SHR8 (shr al, cl)
		&[0x66, 0xD3, 0xE8], // LAZY_SHR16 (shr ax, cl)
		&[0xD3, 0xE8],       // LAZY_SHR32 (shr eax, cl)
		&[0xD2, 0xF8],       // LAZY_SAR8 (sar al, cl)
		&[0x66, 0xD3, 0xF8], // LAZY_SAR16 (sar ax, cl)
		&[0xD3, 0xF8],       // LAZY_SAR32 (sar eax, cl)
	];
	let tails: &[(&[u8], bool)] = &[
		(&[0xFF, 0x03], true),  // inc dword ptr [ebx] (preserves CF, faults if RO)
		(&[0x19, 0xD2], false), // sbb edx, edx (consumes CF directly)
	];
	for &prefix in prefixes {
		let first_code = [prefix, &[0xEB, 0]].concat();
		for &(tail, can_fault) in tails {
			let mut mem_a = TestMem::new();
			let mut start = super::offline_block(&mut mem_a, &first_code);
			let end = super::offline_block(&mut mem_a, tail);
			assert!(!end.carry_fixups.is_empty());
			start.code.truncate(start.chain_slots[0].insn_offset);
			let tail_base = start.code.len() as u32 * 4;
			start.code.extend_from_slice(&end.code);
			let mut faults = start.faults;
			for f in end.faults {
				faults.push(crate::jit::FaultEntry {
					ppc_pc: tail_base + f.ppc_pc,
					x86_eip: f.x86_eip,
				});
			}
			for (a, b, cf) in [
				(0x00, 0x00, 0u32),
				(0x00, 0x01, 1),
				(0x7F, 0x01, 0),
				(0x80, 0x08, 1),
				(0x80, 0x09, 0),
				(0xFF, 0x00, 1),
				(0xFF, 0xFF, 1),
				(0x7FFF, 0x10, 0),
				(0x8000, 0x11, 1),
				(0xFFFF, 0x01, 0),
				(0x8000_0001, 0x1F, 1),
				(0x7FFF_FFFF, 0x20, 1),
			] {
				for &fault in if can_fault { &[false, true][..] } else { &[false] } {
					let addr = 0x3000;
					let mut mem = TestMem::new();
					mem.load(CODE_BASE - prefix.len() as u32, prefix);
					mem.load(CODE_BASE, tail);
					mem.load(CODE_BASE + tail.len() as u32, &[0xCC]);
					mem.write_u32(addr, 0x1234_5678);
					let init = || {
						let mut cpu = CpuState::new(STACK_TOP, TEB_ADDR);
						cpu.eip = CODE_BASE - prefix.len() as u32;
						cpu.regs = [a, b, 0x42, addr, STACK_TOP, 0, 0, 0];
						cpu.eflags = (cpu.eflags & !1) | cf;
						cpu
					};
					let mut reference = init();
					let mut ref_mem = TestMem {
						ram: mem.ram.clone(),
					};
					let stop_at = if fault {
						CODE_BASE
					} else {
						CODE_BASE + tail.len() as u32
					};
					while reference.eip < stop_at {
						reference.step(&mut ref_mem, &mut MockHost::default());
					}

					let mut cpu = init();
					let mut vm = PpcVm {
						read_only: fault.then_some(addr),
						..PpcVm::default()
					};
					match vm.run(VM_CODE_VA, &mut cpu, &mut mem, &start.code, &[]) {
						VmStop::Exit(_) => assert!(!fault),
						VmStop::Fault { iar } => {
							assert!(fault);
							let ctx = ContextPpc {
								gpr: vm.gpr,
								iar: iar - VM_CODE_VA,
								..unsafe { core::mem::zeroed() }
							};
							assert!(rollback_from_ppc_context(&mut cpu, &ctx, &faults));
						}
					}
					assert_eq!(vm.mat_flags_calls, 0, "{prefix:x?} -> {tail:x?}");
					assert_eq!(cpu.eip, reference.eip, "{prefix:x?} -> {tail:x?}");
					assert_eq!(cpu.regs, reference.regs, "{prefix:x?} -> {tail:x?}");
					assert_eq!(
						cpu.get_eflags(),
						reference.get_eflags(),
						"{prefix:x?} -> {tail:x?} ({a:#x}, {b:#x}, cf={cf}, fault={fault})"
					);
				}
			}
		}
	}
}
