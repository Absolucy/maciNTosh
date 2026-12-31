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
	jit::{EXIT_DISPATCH, RETURN_SLOTS},
};

#[test]
fn memory_division_preserves_flags_and_operand_aliases() {
	for (modrm, lo, hi, divisor, fast) in [
		(0x30, 31, 0, 3, true),
		(0x38, 31, 0, (-3i32) as u32, true),
		(0x30, 31, 0, 0, false),
		(0x30, 31, 1, 3, false),
		(0x38, 31, 1, 3, false),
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
	let entry = cache.install_block(ret, |_, _| {}).unwrap();
	let a = 0x2000;
	let b = a + RETURN_SLOTS as u32;
	for address in [a, b] {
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
	let warm = run(&cache, &mut cpu, &mut mem, entry, a, EXIT_UNSIMULATE);
	assert!(warm < cold);
	assert_eq!(
		run(&cache, &mut cpu, &mut mem, entry, b, EXIT_UNSIMULATE),
		cold
	);
	run(&cache, &mut cpu, &mut mem, entry, 0, EXIT_DISPATCH);
	cache.flush_all();
	let ret = offline_block(&mut mem, &[0xc2, 8, 0]);
	let entry = cache.install_block(ret, |_, _| {}).unwrap();
	run(&cache, &mut cpu, &mut mem, entry, b, EXIT_DISPATCH);
}

#[test]
fn compact_links_share_the_budget_and_keep_the_second_slot_id() {
	use crate::jit::{
		BLOCK_BUDGET, EXIT_BUDGET, EXIT_CHAIN, compile::CHAIN_SLOT_INSNS, ppc::R_BUDGET,
	};
	let mut mem = TestMem::new();
	// cmp eax,1 / je self. The taken exit is slot 1.
	let block = offline_block(&mut mem, &[0x83, 0xf8, 1, 0x74, 0xfb]);
	assert_eq!(block.chain_slots.len(), 2);
	assert_eq!(
		block.chain_slots[1].insn_offset - block.chain_slots[0].insn_offset,
		CHAIN_SLOT_INSNS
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
