// SPDX-License-Identifier: GPL-2.0-only

use super::{
	CODE_BASE, ContextPpc, CpuState, DISPATCH_TABLE_LEN, EXIT_INTERPRET, EXIT_UNSIMULATE, JitCache,
	Memory, MockHost, PpcVm, REG_EAX, REG_ESP, STACK_TOP, TEB_ADDR, TestMem, VM_CODE_VA, VmStop,
	compile_both, offline_block, rollback_from_ppc_context,
};
use crate::{
	cpu::{
		REG_EDX,
		flags::{CF, DF},
	},
	jit::{EXIT_DISPATCH, INDIRECT_SLOTS, RETURN_SETS},
};

#[test]
fn memory_division_preserves_flags_and_operand_aliases() {
	for (modrm, lo, hi, divisor, fast) in [
		(0x30, 31, 0, 3, true),
		(0x38, 31, 0, (-3i32) as u32, true),
		(0x30, 31, 0, 0, false),
		(0x30, 31, 1, 3, true),
		(0x38, 31, 1, 3, true),
		(0x38, (-31i32) as u32, (-2i32) as u32, (-7i32) as u32, true),
		(0x30, 31, 3, 3, false), // wide unsigned quotient overflow -> #DE
		(0x38, 0, 0x4000_0000, 1, false), // wide signed quotient overflow -> #DE
		(0x38, i32::MIN as u32, u32::MAX, u32::MAX, false),
	] {
		for addr in 0x2100u32..0x2104 {
			// cmp ebx,1 / div or idiv [eax+disp32] / unsimulate
			let mut code = vec![0x83, 0xfb, 1, 0xf7, modrm | 0x80];
			code.extend_from_slice(&addr.wrapping_sub(lo).to_le_bytes());
			code.extend_from_slice(&[0xc4, 0xc4, 0xfe, 0, 0, 0, 0, 0]);
			let mut mem = TestMem::new();
			mem.load(CODE_BASE, &code);
			mem.write_u32(addr, divisor);
			let initial = || {
				let mut cpu = CpuState::new(STACK_TOP, TEB_ADDR);
				cpu.eip = CODE_BASE;
				cpu.regs[REG_EAX] = lo;
				cpu.regs[REG_EDX] = hi;
				cpu.eflags |= DF;
				cpu
			};
			let mut reference = initial();
			let mut host = MockHost::default();
			reference.step(&mut mem, &mut host);
			if fast {
				reference.step(&mut mem, &mut host);
				reference.step(&mut mem, &mut host);
			}
			for block in compile_both(&code) {
				let mut cpu = initial();
				let VmStop::Exit(exit) =
					PpcVm::default().run(VM_CODE_VA, &mut cpu, &mut mem, &block.code, &[])
				else {
					panic!("unexpected fault")
				};
				assert_eq!(
					exit.reason,
					if fast {
						EXIT_UNSIMULATE
					} else {
						EXIT_INTERPRET
					}
				);
				assert_eq!(cpu.eip, reference.eip);
				assert_eq!(cpu.regs, reference.regs);
				assert_eq!(cpu.get_eflags(), reference.get_eflags());
			}
		}
	}
}

#[test]
fn inaccessible_divisor_keeps_lazy_flags_and_fault_pc() {
	for block in compile_both(&[0x83, 0xfb, 1, 0xf7, 0x3a, 0x31, 0xc0]) {
		let mut mem = TestMem::new();
		let mut cpu = CpuState::new(STACK_TOP, TEB_ADDR);
		cpu.regs[REG_EDX] = 0xf0001;
		let before = cpu.regs;
		let mut vm = PpcVm::default();
		let VmStop::Fault { iar } = vm.run(VM_CODE_VA, &mut cpu, &mut mem, &block.code, &[]) else {
			panic!("expected memory fault")
		};
		let ctx = ContextPpc {
			gpr: vm.gpr,
			iar: iar - VM_CODE_VA,
			// SAFETY: CONTEXT contains only numbers.
			..unsafe { core::mem::zeroed() }
		};
		assert!(rollback_from_ppc_context(&mut cpu, &ctx, &block.faults));
		assert_eq!(cpu.eip, CODE_BASE + 3);
		assert_eq!(cpu.regs, before);
		assert_ne!(cpu.get_eflags() & CF, 0);
	}
}

#[test]
fn predicted_returns_validate_real_stack_values_and_flushes() {
	let mut code = vec![0; 512];
	let mut cache = JitCache::new(code.as_mut_ptr(), VM_CODE_VA, code.len());
	let mut mem = TestMem::new();
	let mut cpu = CpuState::new(STACK_TOP, TEB_ADDR);
	let ret = offline_block(&mut mem, &[0xc2, 8, 0]);
	assert!(ret.dispatch.is_some_and(|d| d.is_return));
	let entry = cache.install_block(ret, |_, _| {}).unwrap();
	let a = 0x2000;
	let non_alias = a + 1;
	let alias1 = a + RETURN_SETS as u32;
	let alias2 = a + 2 * RETURN_SETS as u32;
	for address in [a, non_alias, alias1, alias2] {
		let mut target = offline_block(&mut mem, &[0xc4, 0xc4, 0xfe, 0, 0, 0, 0, 0]);
		target.entry_eip = address;
		target.end_eip = address + 8;
		cache.install_block(target, |_, _| {}).unwrap();
	}
	let run = |cache: &JitCache, cpu: &mut CpuState, mem: &mut TestMem, entry, target, reason| {
		cache.prepare_returns(cpu);
		cpu.regs[REG_ESP] = STACK_TOP;
		mem.write_u32(STACK_TOP, target);
		let table =
			unsafe { core::slice::from_raw_parts(cache.dispatch_table_ptr(), DISPATCH_TABLE_LEN) };
		let mut vm = PpcVm::default();
		let VmStop::Exit(exit) = vm.run(entry, cpu, mem, cache.code_slice(), table) else {
			panic!("unexpected fault")
		};
		assert_eq!(exit.reason, reason);
		assert_eq!(cpu.regs[REG_ESP], STACK_TOP + 12);
		if reason == EXIT_DISPATCH {
			assert_eq!(cpu.eip, target);
		}
		vm.insns_executed
	};

	let cold = run(&cache, &mut cpu, &mut mem, entry, a, EXIT_UNSIMULATE);
	let warm0 = run(&cache, &mut cpu, &mut mem, entry, a, EXIT_UNSIMULATE);
	assert!(warm0 < cold);
	assert_eq!(cpu.returns[0].0[0][0], a);
	assert_eq!(
		run(&cache, &mut cpu, &mut mem, entry, non_alias, EXIT_UNSIMULATE),
		cold
	);
	// `a` must still be hot in way 0 after installing `non_alias`.
	assert_eq!(
		run(&cache, &mut cpu, &mut mem, entry, a, EXIT_UNSIMULATE),
		warm0
	);
	// Installing `alias1` in the same set demotes `a` to way 1: BOTH stay hot!
	assert_eq!(
		run(&cache, &mut cpu, &mut mem, entry, alias1, EXIT_UNSIMULATE),
		cold
	);
	assert_eq!(cpu.returns[0].0[0][0], alias1);
	assert_eq!(cpu.returns[0].0[1][0], a);
	assert_eq!(
		run(&cache, &mut cpu, &mut mem, entry, alias1, EXIT_UNSIMULATE),
		warm0
	);
	let warm1 = run(&cache, &mut cpu, &mut mem, entry, a, EXIT_UNSIMULATE);
	assert!(warm1 < cold && warm1 > warm0);
	// A third colliding key (`alias2`) evicts way 1 (`a`) and keeps `alias1` in way 1.
	assert_eq!(
		run(&cache, &mut cpu, &mut mem, entry, alias2, EXIT_UNSIMULATE),
		cold
	);
	assert_eq!(cpu.returns[0].0[0][0], alias2);
	assert_eq!(cpu.returns[0].0[1][0], alias1);
	assert_eq!(
		run(&cache, &mut cpu, &mut mem, entry, alias1, EXIT_UNSIMULATE),
		warm1
	);
	assert_eq!(
		run(&cache, &mut cpu, &mut mem, entry, a, EXIT_UNSIMULATE),
		cold
	);
	run(&cache, &mut cpu, &mut mem, entry, 0, EXIT_DISPATCH);
	cache.flush_all();
	let ret = offline_block(&mut mem, &[0xc2, 8, 0]);
	let entry = cache.install_block(ret, |_, _| {}).unwrap();
	run(&cache, &mut cpu, &mut mem, entry, alias1, EXIT_DISPATCH);
}

#[test]
fn indirect_jumps_use_l1_cache_and_reset_on_flush() {
	use crate::jit::{EXIT_CHAIN, compile::IC_SLOT_FLAG};
	let mut code = vec![0; 512];
	let mut cache = JitCache::new(code.as_mut_ptr(), VM_CODE_VA, code.len());
	let mut mem = TestMem::new();
	let mut cpu = CpuState::new(STACK_TOP, TEB_ADDR);
	// jmp eax
	let jmp = offline_block(&mut mem, &[0xff, 0xe0]);
	assert!(jmp.ic_slot.is_some());
	let entry = cache.install_block(jmp, |_, _| {}).unwrap();
	let ic_target = 0x2800;
	let a = 0x3000;
	let alias = a + INDIRECT_SLOTS as u32;
	let mut ppc_ic = 0;
	for address in [ic_target, a, alias] {
		let mut target = offline_block(&mut mem, &[0xc4, 0xc4, 0xfe, 0, 0, 0, 0, 0]);
		target.entry_eip = address;
		target.end_eip = address + 8;
		let ppc = cache.install_block(target, |_, _| {}).unwrap();
		if address == ic_target {
			ppc_ic = ppc;
		}
	}
	let run = |cache: &JitCache, cpu: &mut CpuState, mem: &mut TestMem, entry, target, reason| {
		cache.prepare_returns(cpu);
		cpu.regs[REG_EAX] = target;
		let table =
			unsafe { core::slice::from_raw_parts(cache.dispatch_table_ptr(), DISPATCH_TABLE_LEN) };
		let mut vm = PpcVm::default();
		let VmStop::Exit(exit) = vm.run(entry, cpu, mem, cache.code_slice(), table) else {
			panic!("unexpected fault")
		};
		assert_eq!(exit.reason, reason);
		if reason == EXIT_DISPATCH {
			assert_eq!(cpu.eip, target);
		}
		(exit, vm.insns_executed)
	};
	let (ex_init, _) = run(&cache, &mut cpu, &mut mem, entry, ic_target, EXIT_CHAIN);
	assert_ne!(ex_init.payload & IC_SLOT_FLAG, 0);
	cache.patch_chain_slot(
		cache.generation(),
		ex_init.payload as usize,
		ic_target,
		ppc_ic,
		|_, _| {},
	);
	for _ in 0..2 {
		cache.patch_chain_slot(
			cache.generation(),
			ex_init.payload as usize,
			a,
			ppc_ic,
			|_, _| {},
		);
	}
	let (_, ic_hit) = run(&cache, &mut cpu, &mut mem, entry, ic_target, EXIT_UNSIMULATE);

	let (_, cold) = run(&cache, &mut cpu, &mut mem, entry, a, EXIT_UNSIMULATE);
	let (_, warm) = run(&cache, &mut cpu, &mut mem, entry, a, EXIT_UNSIMULATE);
	assert!(ic_hit < warm);
	assert!(warm < cold);
	assert_eq!(cpu.indirects[0][0], a);
	assert_eq!(
		run(&cache, &mut cpu, &mut mem, entry, alias, EXIT_UNSIMULATE).1,
		cold
	);
	assert_eq!(cpu.indirects[0][0], alias);
	assert_eq!(
		run(&cache, &mut cpu, &mut mem, entry, alias, EXIT_UNSIMULATE).1,
		warm
	);
	run(&cache, &mut cpu, &mut mem, entry, 0, EXIT_DISPATCH);
	cache.flush_all();
	let jmp = offline_block(&mut mem, &[0xff, 0xe0]);
	let entry = cache.install_block(jmp, |_, _| {}).unwrap();
	let (ex_flushed, _) = run(&cache, &mut cpu, &mut mem, entry, alias, EXIT_CHAIN);
	assert_eq!(ex_flushed.next_eip, alias);
}

#[test]
fn shared_probes_expire_the_budget_before_a_warm_hit() {
	use crate::jit::{BLOCK_BUDGET, EXIT_BUDGET, EXIT_CHAIN, ppc::R_BUDGET};
	// 1. Direct RETN (`ret`) expires BLOCK_BUDGET cleanly.
	{
		let mut code = [0; 256];
		let mut cache = JitCache::new(code.as_mut_ptr(), VM_CODE_VA, code.len());
		let mut mem = TestMem::new();
		let mut cpu = CpuState::new(STACK_TOP, TEB_ADDR);
		let block = offline_block(&mut mem, &[0xc3]);
		assert!(block.dispatch.is_some_and(|d| d.is_return));
		let entry = cache.install_block(block, |_, _| {}).unwrap();
		cache.prepare_returns(&mut cpu);
		for i in 0..BLOCK_BUDGET {
			mem.write_u32(STACK_TOP + i * 4, CODE_BASE);
		}
		let table =
			unsafe { core::slice::from_raw_parts(cache.dispatch_table_ptr(), DISPATCH_TABLE_LEN) };
		let mut vm = PpcVm::default();
		let VmStop::Exit(exit) = vm.run(entry, &mut cpu, &mut mem, cache.code_slice(), table)
		else {
			panic!("unexpected fault")
		};
		assert_eq!((exit.reason, exit.next_eip), (EXIT_BUDGET, CODE_BASE));
		assert_eq!(vm.gpr[R_BUDGET as usize], 0);
		assert_eq!(cpu.regs[REG_ESP], STACK_TOP + 4 * BLOCK_BUDGET);
	}
	// 2. Indirect `jmp eax` expires BLOCK_BUDGET on both hot IC self-loop and
	//    frozen cold_miss -> INDR.
	for patch_to_self in [true, false] {
		let mut code = [0; 256];
		let mut cache = JitCache::new(code.as_mut_ptr(), VM_CODE_VA, code.len());
		let mut mem = TestMem::new();
		let mut cpu = CpuState::new(STACK_TOP, TEB_ADDR);
		let block = offline_block(&mut mem, &[0xff, 0xe0]);
		let entry = cache.install_block(block, |_, _| {}).unwrap();
		let dummy = CODE_BASE + 0x100;
		let mut dummy_blk = offline_block(&mut mem, &[0xc4, 0xc4, 0xfe, 0, 0, 0, 0, 0]);
		dummy_blk.entry_eip = dummy;
		dummy_blk.end_eip = dummy + 8;
		let dummy_ppc = cache.install_block(dummy_blk, |_, _| {}).unwrap();
		cache.prepare_returns(&mut cpu);
		let first_target = if patch_to_self { CODE_BASE } else { dummy };
		let first_ppc = if patch_to_self { entry } else { dummy_ppc };
		cpu.regs[REG_EAX] = first_target;
		let table =
			unsafe { core::slice::from_raw_parts(cache.dispatch_table_ptr(), DISPATCH_TABLE_LEN) };
		let VmStop::Exit(ex_ic) =
			PpcVm::default().run(entry, &mut cpu, &mut mem, cache.code_slice(), table)
		else {
			panic!("unexpected fault");
		};
		assert_eq!(ex_ic.reason, EXIT_CHAIN);
		cache.patch_chain_slot(
			cache.generation(),
			ex_ic.payload as usize,
			first_target,
			first_ppc,
			|_, _| {},
		);
		for _ in 0..2 {
			cache.patch_chain_slot(
				cache.generation(),
				ex_ic.payload as usize,
				first_target ^ 0x10,
				first_ppc,
				|_, _| {},
			);
		}
		cpu.regs[REG_EAX] = CODE_BASE;
		let mut vm = PpcVm::default();
		let VmStop::Exit(exit) = vm.run(entry, &mut cpu, &mut mem, cache.code_slice(), table)
		else {
			panic!("unexpected fault")
		};
		assert_eq!((exit.reason, exit.next_eip), (EXIT_BUDGET, CODE_BASE));
		assert_eq!(vm.gpr[R_BUDGET as usize], 0);
	}
}

#[test]
fn compact_links_share_the_budget_and_keep_the_second_slot_id() {
	use crate::jit::{
		BLOCK_BUDGET, EXIT_BUDGET, EXIT_CHAIN, compile::COMPACT_CHAIN_INSNS, ppc::R_BUDGET,
	};
	let mut mem = TestMem::new();
	// cmp eax,1 / je self. The taken exit is slot 1.
	let block = offline_block(&mut mem, &[0x83, 0xf8, 1, 0x74, 0xfb]);
	assert_eq!(block.chain_slots.len(), 2);
	assert_eq!(
		block.chain_slots[1].insn_offset - block.chain_slots[0].insn_offset,
		COMPACT_CHAIN_INSNS
	);
	let mut buf = vec![0; 128];
	let mut cache = JitCache::new(buf.as_mut_ptr(), VM_CODE_VA, buf.len());
	let entry = cache.install_block(block, |_, _| {}).unwrap();
	let mut cpu = CpuState::new(STACK_TOP, TEB_ADDR);
	cpu.regs[REG_EAX] = 1;
	let mut vm = PpcVm::default();
	let VmStop::Exit(exit) = vm.run(entry, &mut cpu, &mut mem, cache.code_slice(), &[]) else {
		panic!()
	};
	assert_eq!((exit.reason, exit.payload), (EXIT_CHAIN, 1));
	cache.patch_chain_slot(cache.generation(), 1, CODE_BASE, entry, |_, _| {});
	let VmStop::Exit(exit) = vm.run(entry, &mut cpu, &mut mem, cache.code_slice(), &[]) else {
		panic!()
	};
	assert_eq!((exit.reason, exit.next_eip), (EXIT_BUDGET, CODE_BASE));
	assert_eq!(vm.gpr[R_BUDGET as usize], 0);
	assert!(vm.insns_executed > u64::from(BLOCK_BUDGET));
	cpu.regs[REG_EAX] = 0;
	let VmStop::Exit(exit) = vm.run(entry, &mut cpu, &mut mem, cache.code_slice(), &[]) else {
		panic!()
	};
	assert_eq!(
		(exit.reason, exit.next_eip, exit.payload),
		(EXIT_CHAIN, CODE_BASE + 5, 0)
	);
}

#[test]
fn compact_far_links_and_dual_stubs_work_across_split_chunks() {
	use crate::jit::{
		BLOCK_BUDGET, EXIT_BUDGET, EXIT_CHAIN,
		cache::{CHUNK_WORDS, HOT_WORDS},
		compile::CompiledBlockBuf,
		ppc::R_BUDGET,
	};
	// Chunk 0 holds block A (jmp target_b) and a block needing BOTH RETN and CARRY.
	// Chunk 2 (> 32 KiB away) holds block B (jmp target_a), forcing far compact links.
	let mut buf = vec![0u32; CHUNK_WORDS * 3];
	let mut cache = JitCache::new(buf.as_mut_ptr(), VM_CODE_VA, buf.len());
	let mut mem = TestMem::new();

	// Block needing both RETN and CARRY stubs on a brand-new cache: inc eax; ret
	let inc_ret = offline_block(&mut mem, &[0x40, 0xc3]);
	assert!(inc_ret.dispatch.is_some_and(|d| d.is_return));
	assert_eq!(inc_ret.carry_fixups.len(), 1);
	let inc_ret_entry = cache.install_block(inc_ret, |_, _| {}).unwrap();
	let ret_target_eip = CODE_BASE + 0x200;
	let mut ret_target = offline_block(&mut mem, &[0xc4, 0xc4, 0xfe, 0, 0, 0, 0, 0]);
	ret_target.entry_eip = ret_target_eip;
	ret_target.end_eip = ret_target_eip + 8;
	cache.install_block(ret_target, |_, _| {}).unwrap();
	let mut cpu = CpuState::new(STACK_TOP, TEB_ADDR);
	cache.prepare_returns(&mut cpu);
	cpu.regs[REG_EAX] = 41;
	cpu.eflags |= CF;
	mem.write_u32(STACK_TOP, ret_target_eip);
	let table =
		unsafe { core::slice::from_raw_parts(cache.dispatch_table_ptr(), DISPATCH_TABLE_LEN) };
	let mut vm = PpcVm::default();
	let VmStop::Exit(exit) = vm.run(inc_ret_entry, &mut cpu, &mut mem, cache.code_slice(), table)
	else {
		panic!("unexpected fault")
	};
	assert_eq!(exit.reason, EXIT_UNSIMULATE);
	assert_eq!(cpu.regs[REG_EAX], 42);
	assert_ne!(cpu.get_eflags() & CF, 0);

	// Now build a far compact ping-pong loop across chunks 0 and 2 (> 64 KiB apart).
	let eip_a = CODE_BASE + 0x400;
	let eip_b = CODE_BASE + 0x500;
	let mut blk_a = offline_block(&mut mem, &[0xe9, 0xfb, 0x00, 0x00, 0x00]); // jmp +0x100
	blk_a.entry_eip = eip_a;
	blk_a.end_eip = eip_a + 5;
	blk_a.chain_slots[0].target_eip = eip_b;
	// Re-compile directly at eip_a / eip_b so cold target_eip matches.
	mem.load(eip_a, &[0xe9, 0xfb, 0x00, 0x00, 0x00]);
	mem.load(eip_b, &[0xe9, 0xfb, 0xfe, 0xff, 0xff]); // jmp -0x100 -> eip_a
	let crate::jit::compile::CompileOutcome::Block(blk_a) = crate::jit::compile::compile_for(
		&mem,
		eip_a,
		crate::jit::JitHelpers::default(),
		&mut crate::jit::compile::Live::<true>,
	) else {
		panic!()
	};
	let crate::jit::compile::CompileOutcome::Block(blk_b) = crate::jit::compile::compile_for(
		&mem,
		eip_b,
		crate::jit::JitHelpers::default(),
		&mut crate::jit::compile::Live::<true>,
	) else {
		panic!()
	};
	let entry_a = cache.install_block(blk_a, |_, _| {}).unwrap();
	// Fill remainder of chunks 0 and 1 so blk_b lands in chunk 2 (> 32 KiB away).
	for i in 0..2u32 {
		let filler = CompiledBlockBuf {
			entry_eip: 0x9000 + i * 0x10,
			end_eip: 0x9004 + i * 0x10,
			cold_offset: HOT_WORDS - 64,
			code: vec![0x6000_0000; HOT_WORDS - 64],
			faults: Vec::new(),
			chain_slots: Vec::new(),
			dispatch: None,
			ic_slot: None,
			carry_fixups: Vec::new(),
		};
		assert!(cache.install_block(filler, |_, _| {}).is_some());
	}
	let entry_b = cache.install_block(blk_b, |_, _| {}).unwrap();
	assert!(entry_b - entry_a > 0x8000, "must exercise far branch");

	// Patch both compact far links and run until budget exhaustion.
	let mut cpu = CpuState::new(STACK_TOP, TEB_ADDR);
	let mut vm = PpcVm::default();
	let VmStop::Exit(ex1) = vm.run(entry_a, &mut cpu, &mut mem, cache.code_slice(), &[]) else {
		panic!()
	};
	assert_eq!((ex1.reason, ex1.next_eip), (EXIT_CHAIN, eip_b));
	cache.patch_chain_slot(
		cache.generation(),
		ex1.payload as usize,
		eip_b,
		entry_b,
		|_, _| {},
	);
	let VmStop::Exit(ex2) = vm.run(entry_b, &mut cpu, &mut mem, cache.code_slice(), &[]) else {
		panic!()
	};
	assert_eq!((ex2.reason, ex2.next_eip), (EXIT_CHAIN, eip_a));
	cache.patch_chain_slot(
		cache.generation(),
		ex2.payload as usize,
		eip_a,
		entry_a,
		|_, _| {},
	);

	let mut vm = PpcVm::default();
	let VmStop::Exit(ex3) = vm.run(entry_a, &mut cpu, &mut mem, cache.code_slice(), &[]) else {
		panic!()
	};
	assert_eq!(ex3.reason, EXIT_BUDGET);
	assert!(ex3.next_eip == eip_a || ex3.next_eip == eip_b);
	assert_eq!(vm.gpr[R_BUDGET as usize], 0);
	assert!(vm.insns_executed > u64::from(BLOCK_BUDGET));
}

#[test]
fn abs32_indirect_call_and_jmp_use_monomorphic_ic_and_fallback_to_indr() {
	use crate::jit::{
		EXIT_CHAIN,
		cache::CHUNK_WORDS,
		compile::IC_SLOT_FLAG,
	};
	const PTR_ADDR: u32 = 0x3100;
	const TARGET_A: u32 = 0x2200;
	const TARGET_B: u32 = 0x2300;
	const TARGET_MISS: u32 = 0x2400;

	// Test both CALL [PTR_ADDR] (`ff 15 ...`) and JMP [PTR_ADDR] (`ff 25 ...`)
	// in a split-chunk cache so hot->cold branches and cold_miss->INDR are both exercised.
	for (opcode, is_call) in [(0x15u8, true), (0x25u8, false)] {
		let mut buf = vec![0u32; CHUNK_WORDS * 2];
		let mut cache = JitCache::new(buf.as_mut_ptr(), VM_CODE_VA, buf.len());
		let mut mem = TestMem::new();
		let mut insn = vec![0xFF, opcode];
		insn.extend_from_slice(&PTR_ADDR.to_le_bytes());
		let block = offline_block(&mut mem, &insn);
		assert!(block.ic_slot.is_some());
		assert!(block.dispatch.is_none());
		let entry = cache.install_block(block, |_, _| {}).unwrap();

		let mut ppc_a = 0u32;
		for addr in [TARGET_A, TARGET_B] {
			let mut target = offline_block(&mut mem, &[0xC4, 0xC4, 0xFE, 0, 0, 0, 0, 0]);
			target.entry_eip = addr;
			target.end_eip = addr + 8;
			let ppc = cache.install_block(target, |_, _| {}).unwrap();
			if addr == TARGET_A {
				ppc_a = ppc;
			}
		}

		let run = |cache: &JitCache, cpu: &mut CpuState, mem: &mut TestMem, ptr_val: u32| {
			cache.prepare_returns(cpu);
			cpu.regs[REG_ESP] = STACK_TOP;
			mem.write_u32(PTR_ADDR, ptr_val);
			let table = unsafe {
				core::slice::from_raw_parts(cache.dispatch_table_ptr(), DISPATCH_TABLE_LEN)
			};
			let mut vm = PpcVm::default();
			let VmStop::Exit(exit) = vm.run(entry, cpu, mem, cache.code_slice(), table) else {
				panic!("unexpected fault");
			};
			(exit, vm.insns_executed)
		};

		let mut cpu = CpuState::new(STACK_TOP, TEB_ADDR);
		// 1. First execution misses the unpatched IC and requests IC patching.
		let (exit1, _) = run(&cache, &mut cpu, &mut mem, TARGET_A);
		assert_eq!(exit1.reason, EXIT_CHAIN);
		assert_eq!(exit1.next_eip, TARGET_A);
		assert_ne!(exit1.payload & IC_SLOT_FLAG, 0);
		if is_call {
			assert_eq!(cpu.regs[REG_ESP], STACK_TOP - 4);
			assert_eq!(mem.read_u32(STACK_TOP - 4), CODE_BASE + 6);
		}

		// 2. First miss latches TARGET_A; direct hot hit runs in minimal insns.
		cache.patch_chain_slot(
			cache.generation(),
			exit1.payload as usize,
			TARGET_A,
			ppc_a,
			|_, _| {},
		);
		let (exit2, hit_insns) = run(&cache, &mut cpu, &mut mem, TARGET_A);
		assert_eq!(exit2.reason, EXIT_UNSIMULATE);

		// 3. A repeated miss to TARGET_B keeps TARGET_A latched (never evicting
		//    a dominant target on rare misses) and freezes cold_miss -> INDR.
		let ppc_b = cache.lookup(TARGET_B).unwrap();
		for _ in 0..2 {
			let (ex_m, _) = run(&cache, &mut cpu, &mut mem, TARGET_B);
			assert_eq!(ex_m.reason, EXIT_CHAIN);
			cache.patch_chain_slot(
				cache.generation(),
				ex_m.payload as usize,
				TARGET_B,
				ppc_b,
				|_, _| {},
			);
		}
		let (exit_a_still_hot, a_hit_insns) = run(&cache, &mut cpu, &mut mem, TARGET_A);
		assert_eq!(exit_a_still_hot.reason, EXIT_UNSIMULATE);
		assert_eq!(a_hit_insns, hit_insns);
		let (exit3, poly_cold_insns) = run(&cache, &mut cpu, &mut mem, TARGET_B);
		assert_eq!(exit3.reason, EXIT_UNSIMULATE);
		let (exit4, poly_warm_insns) = run(&cache, &mut cpu, &mut mem, TARGET_B);
		assert_eq!(exit4.reason, EXIT_UNSIMULATE);
		assert!(hit_insns < poly_warm_insns);
		assert!(poly_warm_insns < poly_cold_insns);

		// 4. Uninstalled target falls through INDR to EXIT_DISPATCH.
		let (exit5, _) = run(&cache, &mut cpu, &mut mem, TARGET_MISS);
		assert_eq!(exit5.reason, EXIT_DISPATCH);
		assert_eq!(exit5.next_eip, TARGET_MISS);
	}
}

#[test]
fn unaligned_rep_movsd_bare_stos_and_repne_scasw_match_tier0() {
	use crate::cpu::{REG_ECX, REG_EDI, REG_ESI};

	// 1. Unaligned REP MOVSD (non-overlapping and forward-overlapping, plus fault rollback).
	let movsd_code = [0xF3, 0xA5, 0xC4, 0xC4, 0xFE, 0, 0, 0, 0, 0];
	for &(src, dst, count) in &[
		(0x2001u32, 0x2202u32, 7u32),
		(0x2003, 0x2200, 5),
		(0x2000, 0x2201, 6),
		(0x2001, 0x2003, 4), // overlapping forward copy
		(0x2001, 0x2202, 0), // zero count
	] {
		let init = || {
			let mut mem = TestMem::new();
			mem.load(CODE_BASE, &movsd_code);
			for i in 0..64u32 {
				mem.write_u8(0x2000 + i, (i as u8).wrapping_mul(17).wrapping_add(3));
			}
			let mut cpu = CpuState::new(STACK_TOP, TEB_ADDR);
			cpu.eip = CODE_BASE;
			cpu.regs[REG_ESI] = src;
			cpu.regs[REG_EDI] = dst;
			cpu.regs[REG_ECX] = count;
			(cpu, mem)
		};
		let (mut ref_cpu, mut ref_mem) = init();
		let mut host = MockHost::default();
		ref_cpu.step(&mut ref_mem, &mut host);
		ref_cpu.step(&mut ref_mem, &mut host);
		for block in compile_both(&movsd_code) {
			let (mut cpu, mut mem) = init();
			let VmStop::Exit(exit) =
				PpcVm::default().run(VM_CODE_VA, &mut cpu, &mut mem, &block.code, &[])
			else {
				panic!("unexpected fault");
			};
			assert_eq!(exit.reason, EXIT_UNSIMULATE);
			assert_eq!(cpu.regs, ref_cpu.regs);
			assert_eq!(mem.ram, ref_mem.ram);
		}
	}

	// Fault on 3rd unaligned dword must commit the first 2 dwords and roll back to IP.
	for block in compile_both(&movsd_code) {
		let mut mem = TestMem::new();
		let mut cpu = CpuState::new(STACK_TOP, TEB_ADDR);
		cpu.eip = CODE_BASE;
		cpu.regs[REG_ESI] = 0x2001;
		cpu.regs[REG_EDI] = 0x000F_0000 - 7; // 1st dword ok (0xEFFF9..EFFFF), 2nd faults at 0xF0000
		mem.ram.resize(0xF0000, 0);
		mem.write_u32(0x2001, 0x1122_3344);
		cpu.regs[REG_ECX] = 3;
		let mut vm = PpcVm::default();
		let VmStop::Fault { iar } = vm.run(VM_CODE_VA, &mut cpu, &mut mem, &block.code, &[]) else {
			panic!("expected fault in cold unaligned rep movsd");
		};
		let ctx = ContextPpc {
			gpr: vm.gpr,
			iar: iar - VM_CODE_VA,
			..unsafe { core::mem::zeroed() }
		};
		assert!(rollback_from_ppc_context(&mut cpu, &ctx, &block.faults));
		assert_eq!(cpu.eip, CODE_BASE);
		assert_eq!(cpu.regs[REG_ECX], 2);
		assert_eq!(cpu.regs[REG_ESI], 0x2005);
		assert_eq!(cpu.regs[REG_EDI], 0x000F_0000 - 3);
	}

	// 2. Bare STOSB / STOSW / STOSD (DF=0 and DF=1, aligned and unaligned).
	for &(bytes, df, dst) in &[
		(&[0xAAu8][..], false, 0x2101u32),
		(&[0xAA][..], true, 0x2105),
		(&[0x66, 0xAB][..], false, 0x2101),
		(&[0x66, 0xAB][..], true, 0x2106),
		(&[0xAB][..], false, 0x2101),
		(&[0xAB][..], true, 0x2108),
	] {
		let mut code = bytes.to_vec();
		code.extend_from_slice(&[0xC4, 0xC4, 0xFE, 0, 0, 0, 0, 0]);
		let init = || {
			let mut mem = TestMem::new();
			mem.load(CODE_BASE, &code);
			let mut cpu = CpuState::new(STACK_TOP, TEB_ADDR);
			cpu.eip = CODE_BASE;
			cpu.regs[REG_EAX] = 0xDEAD_BEEF;
			cpu.regs[REG_EDI] = dst;
			if df {
				cpu.eflags |= DF;
			}
			(cpu, mem)
		};
		let (mut ref_cpu, mut ref_mem) = init();
		let mut host = MockHost::default();
		ref_cpu.step(&mut ref_mem, &mut host);
		ref_cpu.step(&mut ref_mem, &mut host);
		for block in compile_both(&code) {
			let (mut cpu, mut mem) = init();
			let VmStop::Exit(exit) =
				PpcVm::default().run(VM_CODE_VA, &mut cpu, &mut mem, &block.code, &[])
			else {
				panic!("unexpected fault");
			};
			assert_eq!(exit.reason, EXIT_UNSIMULATE);
			assert_eq!(cpu.regs, ref_cpu.regs);
			assert_eq!(cpu.get_eflags(), ref_cpu.get_eflags());
			assert_eq!(mem.ram, ref_mem.ram);
		}
	}

	// 3. REPNE SCASW (RtlInitUnicodeString pattern: find UTF-16 NUL, not found, ECX=0).
	let scasw_code = [0xF2, 0x66, 0xAF, 0xC4, 0xC4, 0xFE, 0, 0, 0, 0, 0];
	for &(ecx, needle) in &[(0xFFFF_FFFFu32, 0u32), (3, 0), (0, 0), (10, 0x0063)] {
		let init = || {
			let mut mem = TestMem::new();
			mem.load(CODE_BASE, &scasw_code);
			for (i, &w) in [0x0061u16, 0x0062, 0x0063, 0x0064, 0x0000].iter().enumerate() {
				mem.write_u16(0x2300 + (i as u32) * 2, w);
			}
			let mut cpu = CpuState::new(STACK_TOP, TEB_ADDR);
			cpu.eip = CODE_BASE;
			cpu.regs[REG_EAX] = 0x1234_0000 | needle;
			cpu.regs[REG_EDI] = 0x2300;
			cpu.regs[REG_ECX] = ecx;
			(cpu, mem)
		};
		let (mut ref_cpu, mut ref_mem) = init();
		let mut host = MockHost::default();
		ref_cpu.step(&mut ref_mem, &mut host);
		ref_cpu.step(&mut ref_mem, &mut host);
		for block in compile_both(&scasw_code) {
			let (mut cpu, mut mem) = init();
			let VmStop::Exit(exit) =
				PpcVm::default().run(VM_CODE_VA, &mut cpu, &mut mem, &block.code, &[])
			else {
				panic!("unexpected fault");
			};
			assert_eq!(exit.reason, EXIT_UNSIMULATE);
			assert_eq!(cpu.regs, ref_cpu.regs);
			assert_eq!(cpu.get_eflags(), ref_cpu.get_eflags());
		}
	}
}

#[test]
fn jump_table_and_vtable_use_monomorphic_ic_and_self_deopt_when_megamorphic() {
	use crate::jit::{EXIT_CHAIN, cache::CHUNK_WORDS, compile::IC_SLOT_FLAG};
	const TABLE_ADDR: u32 = 0x3100;
	const TARGET_A: u32 = 0x2200;
	const TARGET_B: u32 = 0x2300;
	const TARGET_MISS: u32 = 0x2400;

	// VC6 jump table: jmp [edx*4 + TABLE_ADDR] (`ff 24 95 <TABLE_ADDR>`),
	// and C++ vtable call: call [edx + 0x10] (`ff 52 10`).
	let mut jtbl = vec![0xFFu8, 0x24, 0x95];
	jtbl.extend_from_slice(&TABLE_ADDR.to_le_bytes());
	for (bytes, is_call) in [(&jtbl[..], false), (&[0xFFu8, 0x52, 0x10][..], true)] {
		let mut buf = vec![0u32; CHUNK_WORDS * 2];
		let mut cache = JitCache::new(buf.as_mut_ptr(), VM_CODE_VA, buf.len());
		let mut mem = TestMem::new();
		let block = offline_block(&mut mem, bytes);
		assert!(block.ic_slot.is_some());
		let entry = cache.install_block(block, |_, _| {}).unwrap();
		let mut ppc_a = 0u32;
		for addr in [TARGET_A, TARGET_B] {
			let mut target = offline_block(&mut mem, &[0xC4, 0xC4, 0xFE, 0, 0, 0, 0, 0]);
			target.entry_eip = addr;
			target.end_eip = addr + 8;
			let ppc = cache.install_block(target, |_, _| {}).unwrap();
			if addr == TARGET_A {
				ppc_a = ppc;
			}
		}

		let run = |cache: &JitCache, cpu: &mut CpuState, mem: &mut TestMem, val: u32| {
			cache.prepare_returns(cpu);
			cpu.regs[REG_ESP] = STACK_TOP;
			if is_call {
				cpu.regs[REG_EDX] = TABLE_ADDR;
				mem.write_u32(TABLE_ADDR + 0x10, val);
			} else {
				cpu.regs[REG_EDX] = 2;
				mem.write_u32(TABLE_ADDR + 8, val);
			}
			let table = unsafe {
				core::slice::from_raw_parts(cache.dispatch_table_ptr(), DISPATCH_TABLE_LEN)
			};
			let mut vm = PpcVm::default();
			let VmStop::Exit(exit) = vm.run(entry, cpu, mem, cache.code_slice(), table) else {
				panic!("unexpected fault");
			};
			(exit, vm.insns_executed)
		};

		let mut cpu = CpuState::new(STACK_TOP, TEB_ADDR);
		let (ex1, _) = run(&cache, &mut cpu, &mut mem, TARGET_A);
		assert_eq!(ex1.reason, EXIT_CHAIN);
		assert_ne!(ex1.payload & IC_SLOT_FLAG, 0);
		if is_call {
			assert_eq!(cpu.regs[REG_ESP], STACK_TOP - 4);
			assert_eq!(mem.read_u32(STACK_TOP - 4), CODE_BASE + bytes.len() as u32);
		}
		cache.patch_chain_slot(
			cache.generation(),
			ex1.payload as usize,
			TARGET_A,
			ppc_a,
			|_, _| {},
		);
		for _ in 0..2 {
			cache.patch_chain_slot(
				cache.generation(),
				ex1.payload as usize,
				TARGET_B,
				ppc_a,
				|_, _| {},
			);
		}
		let (ex2, hit_insns) = run(&cache, &mut cpu, &mut mem, TARGET_A);
		assert_eq!(ex2.reason, EXIT_UNSIMULATE);
		let (ex3, poly_cold) = run(&cache, &mut cpu, &mut mem, TARGET_B);
		assert_eq!(ex3.reason, EXIT_UNSIMULATE);
		let (ex4, poly_warm) = run(&cache, &mut cpu, &mut mem, TARGET_B);
		assert_eq!(ex4.reason, EXIT_UNSIMULATE);
		assert!(hit_insns < poly_warm && poly_warm < poly_cold);
		let (ex5, _) = run(&cache, &mut cpu, &mut mem, TARGET_MISS);
		assert_eq!((ex5.reason, ex5.next_eip), (EXIT_DISPATCH, TARGET_MISS));
	}

	// Verify megamorphic self-deoptimization: 4 distinct targets overwrite
	// hot[0] directly with `b INDR` (eliminating cold-page hops on wide switches).
	let mut buf = vec![0u32; CHUNK_WORDS * 2];
	let mut cache = JitCache::new(buf.as_mut_ptr(), VM_CODE_VA, buf.len());
	let mut mem = TestMem::new();
	let jmp_entry = cache
		.install_block(offline_block(&mut mem, &[0xFF, 0xE0]), |_, _| {})
		.unwrap();
	let mut ppcs = Vec::new();
	for i in 0..4u32 {
		let addr = 0x2200 + i * 0x10;
		let mut t = offline_block(&mut mem, &[0xC4, 0xC4, 0xFE, 0, 0, 0, 0, 0]);
		t.entry_eip = addr;
		t.end_eip = addr + 8;
		ppcs.push((addr, cache.install_block(t, |_, _| {}).unwrap()));
	}
	let mut cpu = CpuState::new(STACK_TOP, TEB_ADDR);
	cache.prepare_returns(&mut cpu);
	for &(addr, ppc) in &ppcs {
		cpu.regs[REG_EAX] = addr;
		let table =
			unsafe { core::slice::from_raw_parts(cache.dispatch_table_ptr(), DISPATCH_TABLE_LEN) };
		let VmStop::Exit(ex) =
			PpcVm::default().run(jmp_entry, &mut cpu, &mut mem, cache.code_slice(), table)
		else {
			panic!("unexpected fault");
		};
		assert_eq!(ex.reason, EXIT_CHAIN);
		cache.patch_chain_slot(cache.generation(), ex.payload as usize, addr, ppc, |_, _| {});
	}
	let table =
		unsafe { core::slice::from_raw_parts(cache.dispatch_table_ptr(), DISPATCH_TABLE_LEN) };
	cpu.indirects = crate::jit::EMPTY_INDIRECTS;
	cpu.regs[REG_EAX] = ppcs[0].0;
	let VmStop::Exit(ex_deopt) =
		PpcVm::default().run(jmp_entry, &mut cpu, &mut mem, cache.code_slice(), table)
	else {
		panic!("unexpected fault");
	};
	assert_eq!(ex_deopt.reason, EXIT_UNSIMULATE);
	assert_ne!(
		cpu.indirects,
		crate::jit::EMPTY_INDIRECTS,
		"megamorphic site must bypass IC and go straight through INDR"
	);
}

#[cfg(feature = "hw-profile")]
#[test]
fn edge_profiling_samples_retn_indr_and_ic_misses_end_to_end() {
	use super::VM_EDGE_HELPER_VA;
	use crate::{
		jit::{
			EDGE_SAMPLE_PERIOD, JitHelpers,
			cache::CHUNK_WORDS,
			compile::{CompileOutcome, Live, compile_for},
		},
		wowppc::profile::Recording,
	};

	let mut buf = vec![0u32; CHUNK_WORDS * 2];
	let mut cache = JitCache::new(buf.as_mut_ptr(), VM_CODE_VA, buf.len());
	let mut rec = Recording::default();
	rec.code_base_va = VM_CODE_VA;
	cache.profile = Some(rec);
	cache.set_edge_helper(VM_EDGE_HELPER_VA);
	let mut mem = TestMem::new();
	let compile_at = |mem: &TestMem, eip: u32| {
		let CompileOutcome::Block(b) = compile_for(mem, eip, JitHelpers::default(), &mut Live::<true>)
		else {
			panic!("expected block at {eip:#x}");
		};
		b
	};

	// Two colliding RET targets (a and a + RETURN_SETS) test way0 + way1 + global.
	let target_ic = 0x2000u32;
	let target_a = 0x2100u32;
	let target_b = target_a + RETURN_SETS as u32;
	let target_c = 0x2500u32;
	let target_d = 0x2600u32;
	let ret_site = 0x1000u32;
	let indr_ic_site = 0x1100u32;
	let indr_mega_site = 0x1200u32;

	for addr in [target_ic, target_a, target_b, target_c, target_d] {
		mem.load(addr, &[0xC4, 0xC4, 0xFE, 0, 0, 0, 0, 0]);
	}
	mem.load(ret_site, &[0xC3]);
	mem.load(indr_ic_site, &[0xFF, 0xE0]);
	mem.load(indr_mega_site, &[0xFF, 0xE0]);

	let ppc_ic = cache.install_block(compile_at(&mem, target_ic), |_, _| {}).unwrap();
	let ppc_a = cache.install_block(compile_at(&mem, target_a), |_, _| {}).unwrap();
	let ppc_b = cache.install_block(compile_at(&mem, target_b), |_, _| {}).unwrap();
	let ppc_c = cache.install_block(compile_at(&mem, target_c), |_, _| {}).unwrap();
	let ppc_d = cache.install_block(compile_at(&mem, target_d), |_, _| {}).unwrap();
	let ppc_ret = cache.install_block(compile_at(&mem, ret_site), |_, _| {}).unwrap();
	let ppc_indr_ic = cache.install_block(compile_at(&mem, indr_ic_site), |_, _| {}).unwrap();
	let ppc_indr_mega = cache.install_block(compile_at(&mem, indr_mega_site), |_, _| {}).unwrap();

	let run_once = |cache: &JitCache, cpu: &mut CpuState, mem: &mut TestMem, entry: u32| {
		cache.prepare_returns(cpu);
		let table = unsafe {
			core::slice::from_raw_parts(cache.dispatch_table_ptr(), DISPATCH_TABLE_LEN)
		};
		let VmStop::Exit(exit) =
			PpcVm::default().run(entry, cpu, mem, cache.code_slice(), table)
		else {
			panic!("unexpected fault");
		};
		exit
	};

	let mut cpu = CpuState::new(STACK_TOP, TEB_ADDR);

	// Exercise RETN global (target_a), way0 (target_a), global (target_b demoting
	// a -> way1), and way1 (target_a).
	for target in [target_a, target_a, target_b, target_a] {
		cpu.regs[REG_ESP] = STACK_TOP;
		mem.write_u32(STACK_TOP, target);
		cpu.edge_ctr = 1;
		assert_eq!(run_once(&cache, &mut cpu, &mut mem, ppc_ret).reason, EXIT_UNSIMULATE);
		assert_eq!(cpu.edge_ctr, i32::from(EDGE_SAMPLE_PERIOD));
	}

	// Freeze bimodal INDR IC on target_ic -> cold misses to target_a record EDGC + EICM!
	cpu.regs[REG_EAX] = target_ic;
	let ex = run_once(&cache, &mut cpu, &mut mem, ppc_indr_ic);
	assert_eq!(ex.reason, crate::jit::EXIT_CHAIN);
	cache.patch_chain_slot(cache.generation(), ex.payload as usize, target_ic, ppc_ic, |_, _| {});
	for _ in 0..2 {
		cache.patch_chain_slot(cache.generation(), ex.payload as usize, target_a, ppc_a, |_, _| {});
	}
	for _ in 0..2 {
		cpu.regs[REG_EAX] = target_a;
		cpu.edge_ctr = 1;
		assert_eq!(run_once(&cache, &mut cpu, &mut mem, ppc_indr_ic).reason, EXIT_UNSIMULATE);
	}

	// Deoptimize megamorphic INDR IC via 4 distinct targets -> hot[0] `bl INDR` records EDGI!
	for (addr, ppc) in [
		(target_a, ppc_a),
		(target_b, ppc_b),
		(target_c, ppc_c),
		(target_d, ppc_d),
	] {
		cpu.regs[REG_EAX] = addr;
		let ex = run_once(&cache, &mut cpu, &mut mem, ppc_indr_mega);
		assert_eq!(ex.reason, crate::jit::EXIT_CHAIN);
		cache.patch_chain_slot(cache.generation(), ex.payload as usize, addr, ppc, |_, _| {});
	}
	cpu.regs[REG_EAX] = target_a;
	cpu.edge_ctr = 1;
	assert_eq!(run_once(&cache, &mut cpu, &mut mem, ppc_indr_mega).reason, EXIT_UNSIMULATE);

	let rows = cache.profile.as_mut().unwrap().snapshot(1, None, None, false);
	let tag = |b: &[u8; 4]| u32::from_le_bytes(*b);
	assert!(rows.contains(&[tag(b"EDGR"), ret_site, target_a, 3]));
	assert!(rows.contains(&[tag(b"EDGR"), ret_site, target_b, 1]));
	assert!(rows.contains(&[tag(b"EDGC"), indr_ic_site, target_a, 2]));
	assert!(rows.contains(&[tag(b"EDGI"), indr_mega_site, target_a, 1]));
	for name in [b"ERL1", b"ER2H", b"ERGL", b"EIL1", b"EIGL", b"EICM"] {
		assert!(
			rows.iter().any(|r| r[0] == tag(name) && r[3] >= 1),
			"missing counter {}",
			core::str::from_utf8(name).unwrap()
		);
	}
}
