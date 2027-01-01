// SPDX-License-Identifier: GPL-2.0-only

mod compare;
mod convert;

use super::{
	CODE_BASE, CompileOutcome, ContextPpc, CpuState, JitHelpers, Memory, MockHost, PpcVm,
	STACK_TOP, TEB_ADDR, TestMem, VM_CODE_VA, VM_EXIT_VA, VM_HELPER_MAT_FLAGS_VA, VM_X87_VA,
	VmStop, compile_for, offline_block, rollback_from_ppc_context,
};
use crate::{
	cpu::{
		REG_EBX,
		flags::{ARITH_MASK, DF},
		fpu::{FpuState, SW_C1, SW_C3},
	},
	jit::compile::Live,
};

const DATA: u32 = 0x3000;
const ONE: u128 = 0x3FFF_8000_0000_0000_0000;
const NEG_3_5: u128 = 0xC000_E000_0000_0000_0000;

// Require a single block all the way to INT3. A dispatcher fallback could
// otherwise hide a missing translation behind the interpreter's result.
fn check(code: &[u8], fault: Option<u32>, setup: impl Fn(&mut CpuState, &mut TestMem)) -> FpuState {
	let initial = || {
		let mut mem = TestMem::new();
		mem.load(CODE_BASE, code);
		mem.write_u8(CODE_BASE + code.len() as u32, 0xCC);
		let mut cpu = CpuState::new(STACK_TOP, TEB_ADDR);
		cpu.eip = CODE_BASE;
		cpu.eflags |= ARITH_MASK | DF;
		cpu.regs = [0x5A5A_1234, 3, 7, DATA, STACK_TOP, 0, 0, 0];
		cpu.fpu.sw_flags = SW_C1 | SW_C3;
		cpu.fpu.fip = 0x1234;
		cpu.fpu.fdp = 0x5678;
		setup(&mut cpu, &mut mem);
		(cpu, mem)
	};
	let (mut reference, mut ram) = initial();
	let helpers = JitHelpers {
		materialize_flags_code: VM_HELPER_MAT_FLAGS_VA,
		x87_code: VM_X87_VA,
		cmpxchg64_code: super::VM_CMPXCHG64_VA,
		syscall_code: 0,
		div64_code: 0,
	};
	let CompileOutcome::Block(live) = compile_for(&ram, CODE_BASE, helpers, &mut Live::<true>)
	else {
		panic!("no live block for {code:x?}");
	};
	let offline = offline_block(&mut ram, code);
	let end = CODE_BASE + code.len() as u32;
	let mut host = MockHost::default();
	while reference.eip < fault.map_or(end, |offset| CODE_BASE + offset) {
		reference.step(&mut ram, &mut host);
		assert!(host.interrupts.is_empty(), "{code:x?}");
	}
	for (kind, block) in [("jit", live), ("aot", offline)] {
		let case = (kind, code);
		assert_eq!(block.end_eip, end, "{case:x?}");
		let (mut cpu, mut mem) = initial();
		let mut vm = PpcVm::default();
		match vm.run(VM_CODE_VA, &mut cpu, &mut mem, &block.code, &[]) {
			VmStop::Exit(_) => assert!(fault.is_none(), "{case:x?}"),
			VmStop::Fault { iar } => {
				assert!(fault.is_some(), "{case:x?}");
				assert_eq!(vm.lr, VM_EXIT_VA, "{case:x?}");
				let ctx = ContextPpc {
					gpr: vm.gpr,
					iar: iar - VM_CODE_VA,
					// SAFETY: CONTEXT contains only numbers.
					..unsafe { core::mem::zeroed() }
				};
				assert!(rollback_from_ppc_context(&mut cpu, &ctx, &block.faults));
			}
		}
		assert_eq!(cpu.eip, reference.eip, "{case:x?}");
		assert_eq!(cpu.regs, reference.regs, "{case:x?}");
		assert_eq!(cpu.get_eflags(), reference.get_eflags(), "{case:x?}");
		let (a, b) = (&cpu.fpu, &reference.fpu);
		assert_eq!(a.regs, b.regs, "{case:x?}");
		assert_eq!(a.tags, b.tags, "{case:x?}");
		assert_eq!(
			(a.top, a.cw, a.sw_flags),
			(b.top, b.cw, b.sw_flags),
			"{case:x?}"
		);
		assert_eq!(
			(a.fip, a.fcs, a.fop, a.fdp, a.fds, a.cr0_npx_state),
			(b.fip, b.fcs, b.fop, b.fdp, b.fds, b.cr0_npx_state),
			"{case:x?}",
		);
		assert!(mem.ram == ram.ram, "guest memory mismatch {case:x?}");
	}
	reference.fpu
}

#[test]
fn arithmetic_precision_rounding_and_control_words() {
	let code = [
		0xD9, 0x2B, // fldcw [ebx]
		0xDD, 0x43, 8, // fld qword [ebx+8]
		0xD8, 0x43, 16, // fadd dword [ebx+16]
		0xD9, 0x53, 20, // fst dword [ebx+20]
		0xDC, 0x63, 8, // fsub qword [ebx+8]
		0xDB, 0x7B, 24, // fstp tbyte [ebx+24]
		0xD9, 0x7B, 36, // fnstcw [ebx+36]
		0xDD, 0x7B, 38, // fnstsw [ebx+38]
	];
	for pc in [0, 2, 3] {
		for rc in 0..4 {
			for n in [16_777_216.0f64, 9_007_199_254_740_992.0, f64::MAX] {
				check(&code, None, |cpu, mem| {
					cpu.regs[REG_EBX] += 1;
					mem.write_u16(DATA + 1, 0x7F | pc << 8 | rc << 10);
					mem.write_u64(DATA + 9, n.to_bits());
					mem.write_u32(DATA + 17, 1.0f32.to_bits());
				});
			}
		}
	}
}

#[test]
fn arithmetic_compare_and_pop_operand_order() {
	for group in 0..8 {
		// Same ModRM group, four different source formats (m32real,
		// m64real, m32int, m16int), including FICOM/P and reverse ops.
		for (op, bits) in [
			(0xD8, u64::from(1.25f32.to_bits())),
			(0xDC, 1.25f64.to_bits()),
			(0xDA, (-100_003i32) as u64),
			(0xDE, (-5i16) as u64),
		] {
			check(&[op, 3 | group << 3], None, |cpu, mem| {
				cpu.fpu.push_bits(NEG_3_5);
				mem.write_u64(DATA, bits);
			});
		}
		if matches!(group, 2 | 3) {
			continue;
		}
		// ST(0), ST(2) vs ST(2), ST(0) and the popping variant.
		for op in [0xD8, 0xDC, 0xDE] {
			check(&[op, 0xC2 | group << 3], None, |cpu, _| {
				cpu.fpu.top = 1;
				cpu.fpu.push_bits(NEG_3_5);
				cpu.fpu.push_bits(0);
				cpu.fpu.push_bits(ONE);
			});
		}
	}
}

#[test]
fn square_root_and_signed_zero_use_extended_state() {
	// The 80-bit input may differ from 1 below the precision of f64,
	// exceed its exponent range, or require the exceptional path.
	for bits in [ONE + 3, 0x5000_C000_0000_0000_0000, 1 << 79, 1, NEG_3_5] {
		for rc in 0..4 {
			check(&[0xD9, 0xFA], None, |cpu, _| {
				cpu.fpu.cw = 0x037F | rc << 10;
				cpu.fpu.push_bits(bits);
			});
		}
	}
}

#[test]
fn square_root_rounds_once_at_the_requested_precision() {
	// Both exact roots sit just above a halfway point. Rounding to 64
	// significand bits first would turn each into a tie and round down.
	for (cw, input, expected) in [
		(
			0x007F,
			0x3FFF_8000_0100_0000_8001,
			0x3FFF_8000_0100_0000_0000,
		),
		(
			0x027F,
			0x3FFF_8000_0000_0000_0801,
			0x3FFF_8000_0000_0000_0800,
		),
	] {
		let fpu = check(&[0xD9, 0xFA], None, |cpu, _| {
			cpu.fpu.cw = cw;
			cpu.fpu.push_bits(input);
		});
		assert_eq!(fpu.st_bits(0), expected);
		assert_ne!(fpu.sw_flags & SW_C1, 0);
	}
}

#[test]
fn exact_extended_and_integer_conversions() {
	for offset in [0, 1, 4] {
		for value in [0i64, -127, i64::MIN, i64::MAX, (1 << 53) + 1] {
			for (load, src, store, dst) in [
				(0xDF, 0x03, 0xDF, 0x5B), // fild / fistp word
				(0xDB, 0x03, 0xDB, 0x5B), // fild / fistp dword
				(0xDF, 0x2B, 0xDF, 0x7B), // fild / fistp qword
			] {
				check(&[load, src, store, dst, 16], None, |cpu, mem| {
					cpu.regs[REG_EBX] += offset;
					mem.write_u64(DATA + offset, value as u64);
				});
			}
		}
	}
	for bits in [
		ONE + 1,
		NEG_3_5,
		1 << 79,
		1,
		0x5000_8000_0000_0000_0000,
		0x7FFF_8000_0000_0000_0000,
		0x7FFF_8000_0000_0000_0001,
		0x7FFF_C000_0000_0000_2345,
	] {
		for op in [0xDF, 0xDB, 0xDD] {
			let code = [
				0xDB, 0x6B, 1, // fld tbyte [ebx+1]
				0xDD, 0x53, 15, // fst qword [ebx+15]
				0xDF, 0x53, 24, // fist word [ebx+24]
				0xDB, 0x53, 27, // fist dword [ebx+27]
				op, 0x4B, 33, // fisttp word/dword/qword [ebx+33]
			];
			check(&code, None, |_, mem| mem.write_u128(DATA + 1, bits));
		}
	}
}

#[test]
fn compares_and_conditional_moves_interact_with_lazy_flags() {
	for value in [0.0f64, 1.0, 2.0, f64::NAN] {
		for op in [0xDA, 0xDB] {
			for cc in [0xC1, 0xC9, 0xD1, 0xD9] {
				let code = [
					0xD9, 0xE8, // fld1
					0xDD, 0x03, // fld qword [ebx]
					0x39, 0xCA, // cmp edx,ecx
					op, cc, // fcmovcc st(0),st(1)
					0xDB, 0xE9, // fucomi st(0),st(1)
					0x0F, 0x92, 0xC1, // setb cl
					op, cc, // fcmovcc st(0),st(1)
					0xDF, 0xF1, // fcomip st(0),st(1)
					0x0F, 0x9A, 0xC2, // setp dl
				];
				check(&code, None, |_, mem| mem.write_u64(DATA, value.to_bits()));
			}
		}
	}
}

#[test]
fn stack_aliases_overflow_underflow_and_status() {
	let code = [
		0xD9, 0xEB, // fldpi
		0xD9, 0xEE, // fldz
		0xD9, 0xC1, // fld st(1)
		0xD9, 0xE0, // fchs
		0xD9, 0xCA, // fxch st(2)
		0xD9, 0xE1, // fabs
		0xDD, 0xD3, // fst st(3)
		0xDD, 0xDA, // fstp st(2)
		0xDA, 0xE9, // fucompp
		0xDE, 0xD9, // fcompp
		0xDF, 0xE0, // fnstsw ax
		0x9E, // sahf
	];
	for depth in 0..=8 {
		check(&code, None, |cpu, _| {
			for i in 0..depth {
				cpu.fpu.push_bits(ONE + i);
			}
		});
	}
}

#[test]
fn faulting_access_preserves_stack_and_pending_exception_flags() {
	for addr in [0xF0000, 0xF0001] {
		for op in [
			[0xDD, 0x03], // fld qword [ebx]
			[0xD8, 0x1B], // fcomp dword [ebx]
			[0xD9, 0x1B], // fstp dword [ebx]
			[0xDB, 0x1B], // fistp dword [ebx]
			[0xDB, 0x3B], // fstp tbyte [ebx]
		] {
			// FLDPI rounds in both narrow stores. Neither the pop nor the
			// inexact flag may be committed if the guest write faults.
			let code = [0x39, 0xCA, 0xD9, 0xEB, op[0], op[1]];
			check(&code, Some(4), |cpu, _| cpu.regs[REG_EBX] = addr);
		}
	}
	// Only the final two bytes of this m80 operand are unmapped.
	check(&[0xDB, 0x2B], Some(0), |cpu, mem| {
		mem.ram.resize(0xF0000, 0xFF);
		cpu.regs[REG_EBX] = 0xEFFF8;
	});
}

#[test]
fn binary32_pairs_stay_exact_or_take_the_general_path() {
	for group in [0, 1, 2, 3, 4, 5] {
		let code = [0xd9, 0x03, 0xd8, (group << 3) | 0x43, 5, 0xdf, 0xe0];
		for (a, b) in [
			(1.5f32, 1.5f32),
			(-3.125, 3.5),
			(-0.0, 0.0),
			(-0.0, -0.5),
			(f32::MIN_POSITIVE, -f32::MIN_POSITIVE),
			(f32::MAX, f32::MAX),
			(f32::from_bits(1), 0.0),
			(1.0, f32::from_bits(1)),
			(1.0, f32::INFINITY),
			(f32::NAN, -0.0),
			(f32::from_bits(0x3f80_0123), f32::from_bits(0x3180_0123)),
			(f32::from_bits(0x3f80_0123), f32::from_bits(0x3100_0123)),
		] {
			for cw in [0x7f, 0x27f, 0x77f, 0xa7f, 0xf7f] {
				check(&code, None, |cpu, mem| {
					cpu.fpu.cw = cw;
					cpu.tsc = 0xffff_ffff;
					mem.write_u32(DATA, a.to_bits());
					mem.write_u32(DATA + 5, b.to_bits());
				});
			}
		}
		check(&code, None, |cpu, mem| {
			for _ in 0..8 {
				cpu.fpu.push_bits(ONE);
			}
			mem.write_u32(DATA, 1.0f32.to_bits());
		});
	}
}

#[test]
fn normal_binary32_pairs_run_without_a_helper() {
	for group in [0, 1, 2, 3, 4, 5] {
		let mut mem = TestMem::new();
		let block = offline_block(&mut mem, &[
			0xd9,
			3,
			0xd8,
			(group << 3) | 0x43,
			4,
			0xdf,
			0xe0,
		]);
		let mut cpu = CpuState::new(STACK_TOP, TEB_ADDR);
		cpu.regs[REG_EBX] = DATA;
		cpu.tsc = u64::MAX;
		mem.write_u32(DATA, 1.25f32.to_bits());
		mem.write_u32(DATA + 4, 1.5f32.to_bits());
		let mut vm = PpcVm::default();
		let VmStop::Exit(_) = vm.run(VM_CODE_VA, &mut cpu, &mut mem, &block.code, &[]) else {
			panic!("unexpected fault");
		};
		assert_eq!(vm.x87_calls, 0);
		assert_eq!(cpu.tsc, 2);
	}
}

#[test]
fn inline_fld_fild_fst_and_fstp_run_without_helper_and_match_tier0() {
	// Normal/zero standalone FLD m32/m64, FILD m32, FST/FSTP m32 (exact &
	// rounded nearest-even, positive & negative, ties, carry into exponent),
	// and exact FST/FSTP m64 must all execute with zero x87_calls and match
	// Tier 0 bit-for-bit.
	let code = [
		0xD9, 0x03, // fld dword [ebx]
		0xDB, 0x43, 4, // fild dword [ebx+4]
		0xDD, 0x43, 8, // fld qword [ebx+8]
		0xDD, 0x53, 16, // fst qword [ebx+16]
		0xD9, 0x5B, 24, // fstp dword [ebx+24]
		0xD9, 0x5B, 28, // fstp dword [ebx+28]
		0xD9, 0x53, 32, // fst dword [ebx+32]
		0xDD, 0x5B, 40, // fstp qword [ebx+40]
	];
	for &(f32_in, i32_in, f64_in) in &[
		(1.25f32, 0i32, -0.0f64),
		(-0.0f32, -1i32, core::f64::consts::PI),
		(f32::MAX, i32::MIN, -1.5000001192092896f64), // tie-to-even + i32::MIN
		(f32::MIN_POSITIVE, i32::MAX, 1.9999999403953552f64), // round-up carry into exp
		(42.5f32, -123456789i32, -1.9999999403953552f64),
	] {
		check(&code, None, |_, mem| {
			mem.write_u32(DATA, f32_in.to_bits());
			mem.write_u32(DATA + 4, i32_in as u32);
			mem.write_u64(DATA + 8, f64_in.to_bits());
		});

		let mut mem = TestMem::new();
		let block = offline_block(&mut mem, &code);
		mem.write_u32(DATA, f32_in.to_bits());
		mem.write_u32(DATA + 4, i32_in as u32);
		mem.write_u64(DATA + 8, f64_in.to_bits());
		let mut cpu = CpuState::new(STACK_TOP, TEB_ADDR);
		cpu.regs[REG_EBX] = DATA;
		let mut vm = PpcVm::default();
		let VmStop::Exit(_) = vm.run(VM_CODE_VA, &mut cpu, &mut mem, &block.code, &[]) else {
			panic!("unexpected fault");
		};
		assert_eq!(
			vm.x87_calls, 0,
			"expected inline x87 for ({f32_in}, {i32_in}, {f64_in})"
		);
	}

	// Verify exact tie-to-even / sticky bit / overflow-to-Inf cases for fstp
	// m32.
	for &bits in &[
		// exact tie, LSB even -> round down (SW_PE, !SW_C1)
		0x3FFF_8000_0080_0000_0000u128,
		// exact tie, LSB odd -> round up (SW_PE | SW_C1)
		0x3FFF_8000_0180_0000_0000u128,
		// tie + 1 in sig_lo, LSB even -> round up (SW_PE | SW_C1)
		0x3FFF_8000_0080_0000_0001u128,
		// negative tie + 1 -> round away from zero (SW_PE | SW_C1)
		0xBFFF_8000_0080_0000_0001u128,
		// negative < tie -> round toward zero (SW_PE, !SW_C1)
		0xBFFF_8000_007F_FFFF_FFFFu128,
		// max f32 + half ulp -> overflows to Inf (must bail to slow path)
		0x407E_FFFF_FF80_0000_0000u128,
		// negative zero
		0x8000_0000_0000_0000_0000u128,
	] {
		for cw in [0x027Fu16, 0x067F, 0x0A7F, 0x0E7F] {
			check(&[0xD9, 0x1B], None, |cpu, _| {
				cpu.fpu.cw = cw;
				cpu.fpu.push_bits(bits);
			});
		}
	}
}

#[test]
fn denormals_and_invalid_operations_keep_x87_status() {
	use crate::cpu::fpu::{SW_DE, SW_IE, SW_OE, SW_PE, SW_UE};
	let status = SW_DE | SW_IE | SW_PE | SW_OE | SW_UE | SW_C1;
	for (op, result, flags) in [
		(0xc9, 1 << 79, SW_DE | SW_PE | SW_UE), // -3.5 * minimum subnormal
		(
			0xf1,
			0xffff_8000_0000_0000_0000,
			SW_DE | SW_PE | SW_OE | SW_C1,
		),
	] {
		let fpu = check(&[0xd8, op], None, |cpu, _| {
			cpu.fpu.push_bits(1);
			cpu.fpu.push_bits(NEG_3_5);
		});
		assert_eq!(fpu.st_bits(0), result);
		assert_eq!(fpu.sw_flags & status, flags);
	}
	let fpu = check(&[0xd9, 0xee, 0xd8, 0xf0], None, |_, _| {});
	assert_eq!(fpu.st_bits(0), 0xffff_c000_0000_0000_0000);
	assert_eq!(fpu.sw_flags & status, SW_IE);
}

#[test]
fn legacy_v2_compare_calls_ignore_unused_registers() {
	use crate::cpu::fpu::block::execute;
	let mut cpu = CpuState::new(STACK_TOP, TEB_ADDR);
	execute(&mut cpu, 0, DATA, 1f32.to_bits(), CODE_BASE, !0, !0);
	execute(&mut cpu, 1, DATA + 4, 2f32.to_bits(), CODE_BASE + 2, !0, !0);
	assert_eq!(execute(&mut cpu, 2, !0, !0, !0, !0, !0), 0x0100);
	assert_eq!(cpu.fpu.fip, CODE_BASE + 2);
	assert_eq!(cpu.fpu.fdp, DATA + 4);
	assert_eq!(cpu.fpu.tag_word(), 0xffff);
	assert_eq!(cpu.tsc, 3);
}

#[test]
fn decoded_stack_and_memory_operands_match_both_tiers() {
	use crate::jit::compile::supports_x87;
	use iced_x86::{Decoder, DecoderOptions};
	// All register encodings and each memory group using [ebx]. Rotate the
	// physical stack, depth, precision and memory alignment independently
	// of the encoded ST(i) to catch operand packing errors.
	let mut forms = 0;
	for op in 0xD8..=0xDFu8 {
		for modrm in (0xC0..=0xFF).chain((0..8).map(|i| (i << 3) | 3)) {
			let code = [op, modrm];
			let instr = Decoder::new(32, &code, DecoderOptions::NONE).decode();
			if instr.is_invalid() || !supports_x87(&instr) {
				continue;
			}
			forms += 1;
			let values = [
				ONE,
				ONE + 1,
				NEG_3_5,
				0,
				1 << 79,
				1,
				0x7FFF_8000_0000_0000_0000,
				0x7FFF_8000_0000_0000_0001,
				0x7FFF_C000_0000_0000_2345,
				0x4020_A000_0000_0000_0000,
				0xDFC0_FF00_00FF_DEAD_0000,
				0x4012_81A0_8BB0_06AA_0000,
			];
			for seed in 0..values.len() {
				for rc in 0..4 {
					check(&code, None, |cpu, mem| {
						cpu.fpu.cw = 0x7f | (((seed & 3) as u16) << 8) | (rc << 10);
						cpu.fpu.top = (seed as u8) & 7;
						cpu.regs[REG_EBX] += u32::from(rc);
						if rc == 0 {
							cpu.eflags &= !ARITH_MASK;
						}
						let depth = [8, 0, 2, 5][rc as usize];
						for i in 0..depth {
							cpu.fpu
								.push_bits(values[(seed + depth - i - 1) % values.len()]);
						}
						mem.write_u128(
							DATA + u32::from(rc),
							values[(seed + rc as usize) % values.len()],
						);
					});
				}
			}
		}
	}
	assert!(forms >= 471, "only {forms} x87 encodings compiled");
}
