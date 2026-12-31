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

#[test]
fn aligned_gprs_eliminate_frame_and_lea_guards_and_invalidate_on_unaligned_writes() {
	use super::{Memory, compile_both};

	// Classic MSVC prologue + frame + LEA + RMW + LEAVE:
	//   push ebp             (guards ESP -> ESP aligned)
	//   mov ebp, esp         (EBP aligned)
	//   sub esp, 16          (ESP stays aligned)
	//   mov [ebp-4], eax     (direct stw, no alignment check)
	//   lea edx, [ebp-12]    (EDX aligned)
	//   mov [edx], ecx       (direct stw, no alignment check)
	//   inc dword ptr [ebp-4] (direct lwz + addi + stw)
	//   mov eax, [ebp-4]     (direct lwz)
	//   leave                (EBP already aligned -> no second guard!)
	#[rustfmt::skip]
	let frame_code: &[u8] = &[
		0x55,                   // push ebp
		0x89, 0xE5,             // mov ebp, esp
		0x83, 0xEC, 0x10,       // sub esp, 16
		0x89, 0x45, 0xFC,       // mov [ebp-4], eax
		0x8D, 0x55, 0xF4,       // lea edx, [ebp-12]
		0x89, 0x0A,             // mov [edx], ecx
		0xFF, 0x45, 0xFC,       // inc dword ptr [ebp-4]
		0x8B, 0x45, 0xFC,       // mov eax, [ebp-4]
		0xC9,                   // leave
	];
	for block in compile_both(frame_code) {
		// Only one andi. (on push ebp), and zero unaligned byte loads/stores.
		let hot = &block.code[..block.cold_offset];
		assert_eq!(hot.iter().filter(|&&w| w >> 26 == 28).count(), 1);
		assert!(
			block.code[block.cold_offset..]
				.iter()
				.all(|&w| !matches!(w >> 26, 34 | 38)),
			"frame accesses must not emit unaligned lbz/stb stubs"
		);

		let mut mem = TestMem::new();
		mem.load(CODE_BASE, frame_code);
		let mut expected = CpuState::new(STACK_TOP, TEB_ADDR);
		expected.eip = CODE_BASE;
		expected.regs[0] = 41;
		expected.regs[1] = 0x1234_5678;
		expected.regs[5] = 0xABCD_EF00;
		let mut ref_mem = TestMem::new();
		ref_mem.load(CODE_BASE, frame_code);
		while expected.eip < block.end_eip {
			expected.step(&mut ref_mem, &mut MockHost::default());
		}

		let mut cpu = CpuState::new(STACK_TOP, TEB_ADDR);
		cpu.eip = CODE_BASE;
		cpu.regs[0] = 41;
		cpu.regs[1] = 0x1234_5678;
		cpu.regs[5] = 0xABCD_EF00;
		let VmStop::Exit(_) =
			PpcVm::default().run(VM_CODE_VA, &mut cpu, &mut mem, &block.code, &[])
		else {
			panic!("unexpected fault");
		};
		assert_eq!(cpu.regs, expected.regs);
		assert_eq!(cpu.get_eflags(), expected.get_eflags());
		assert_eq!(mem.ram, ref_mem.ram);
	}

	// Unaligned mutations must clear alignment tracking so subsequent loads
	// still take the byte path without trapping in PpcVm's alignment check.
	for bad_write in [
		&[0x83, 0xC5, 0x01][..],   // add ebp, 1
		&[0x66, 0xBD, 0x01, 0x20], // mov bp, 0x2001
		&[0x8B, 0x6D, 0x00],       // mov ebp, [ebp] (loads 0x2001)
		&[0x8D, 0x6D, 0x01],       // lea ebp, [ebp+1]
	] {
		let mut code = vec![0x55, 0x89, 0xE5]; // push ebp; mov ebp, esp
		code.extend_from_slice(bad_write);
		code.extend_from_slice(&[0x8B, 0x45, 0x04]); // mov eax, [ebp+4]
		for block in compile_both(&code) {
			let mut mem = TestMem::new();
			let mut ref_mem = TestMem::new();
			for m in [&mut mem, &mut ref_mem] {
				m.load(CODE_BASE, &code);
				m.write_u32(STACK_TOP - 4 + 5, 0x1357_9BDF);
				m.write_u32(0x2005, 0x2468_ACE0);
			}
			let init = || {
				let mut cpu = CpuState::new(STACK_TOP, TEB_ADDR);
				cpu.eip = CODE_BASE;
				cpu.regs[5] = 0x2001; // pushed to [STACK_TOP - 4]
				cpu
			};
			let mut expected = init();
			while expected.eip < block.end_eip {
				expected.step(&mut ref_mem, &mut MockHost::default());
			}
			let mut cpu = init();
			let VmStop::Exit(_) =
				PpcVm::default().run(VM_CODE_VA, &mut cpu, &mut mem, &block.code, &[])
			else {
				panic!("unexpected fault");
			};
			assert_eq!(cpu.regs, expected.regs);
		}
	}
}

#[test]
fn fs_teb_and_aligned_globals_fold_without_alignment_guards() {
	use super::{Memory, compile_both};

	// Aligned TEB + small global (R_ZERO) + high global (lis + lwz):
	//   mov eax, fs:[0x18]    (1 word: lwz r14, 0x18(r24))
	//   mov fs:[0], eax       (1 word: stw r14, 0(r24))
	//   mov ecx, [0x2004]     (1 word: lwz r15, 0x2004(0))
	//   mov [0x2008], ecx     (1 word: stw r15, 0x2008(0))
	//   mov edx, [0x00010004] (2 words: lis + lwz)
	//   mov [0x00010008], edx (2 words: lis + stw)
	#[rustfmt::skip]
	let aligned_code: &[u8] = &[
		0x64, 0xA1, 0x18, 0x00, 0x00, 0x00,
		0x64, 0xA3, 0x00, 0x00, 0x00, 0x00,
		0x8B, 0x0D, 0x04, 0x20, 0x00, 0x00,
		0x89, 0x0D, 0x08, 0x20, 0x00, 0x00,
		0x8B, 0x15, 0x04, 0x00, 0x01, 0x00,
		0x89, 0x15, 0x08, 0x00, 0x01, 0x00,
	];
	for block in compile_both(aligned_code) {
		assert_eq!(block.cold_offset, block.code.len(), "no cold stubs needed");
		assert_eq!(
			block.code.iter().filter(|&&w| w >> 26 == 28).count(),
			0,
			"no andi. alignment checks needed"
		);
		let mut mem = TestMem::new();
		mem.ram.resize(0x20000, 0);
		mem.write_u32(TEB_ADDR + 0x18, TEB_ADDR);
		mem.write_u32(0x2004, 0xAABB_CCDD);
		mem.write_u32(0x0001_0004, 0x1122_3344);
		let mut cpu = CpuState::new(STACK_TOP, TEB_ADDR);
		let VmStop::Exit(_) =
			PpcVm::default().run(VM_CODE_VA, &mut cpu, &mut mem, &block.code, &[])
		else {
			panic!("unexpected fault");
		};
		assert_eq!(cpu.regs[0], TEB_ADDR);
		assert_eq!(mem.read_u32(TEB_ADDR), TEB_ADDR);
		assert_eq!(cpu.regs[1], 0xAABB_CCDD);
		assert_eq!(mem.read_u32(0x2008), 0xAABB_CCDD);
		assert_eq!(cpu.regs[2], 0x1122_3344);
		assert_eq!(mem.read_u32(0x0001_0008), 0x1122_3344);
	}

	// Unaligned FS and global accesses still take the byte path safely.
	#[rustfmt::skip]
	let unaligned_code: &[u8] = &[
		0x64, 0xA1, 0x01, 0x00, 0x00, 0x00, // mov eax, fs:[1]
		0x8B, 0x0D, 0x01, 0x20, 0x00, 0x00, // mov ecx, [0x2001]
	];
	for block in compile_both(unaligned_code) {
		assert!(block.cold_offset < block.code.len());
		let mut mem = TestMem::new();
		mem.write_u32(TEB_ADDR + 1, 0xDEAD_C0DE);
		mem.write_u32(0x2001, 0xFACE_B00C);
		let mut cpu = CpuState::new(STACK_TOP, TEB_ADDR);
		let VmStop::Exit(_) =
			PpcVm::default().run(VM_CODE_VA, &mut cpu, &mut mem, &block.code, &[])
		else {
			panic!("unexpected fault");
		};
		assert_eq!(cpu.regs[0], 0xDEAD_C0DE);
		assert_eq!(cpu.regs[1], 0xFACE_B00C);
	}
}
