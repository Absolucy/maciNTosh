// SPDX-License-Identifier: GPL-2.0-only

use super::{
	CODE_BASE, ContextPpc, CpuState, DISPATCH_TABLE_LEN, EXIT_INTERPRET, EXIT_UNSIMULATE, JitCache,
	JitHelpers, Memory, PpcVm, STACK_TOP, TEB_ADDR, TestMem, VM_CODE_VA, VM_LEAF_VA,
	VM_SYSCALL_END, VM_SYSCALL_VA, VmStop, compile_for,
};
use crate::{
	aot::{
		blocks::{BlockHelpers, BlockTable, encode::pack},
		compile_blocks::OfflineBlock,
	},
	cpu::{REG_EAX, REG_EBP, REG_EBX, REG_ECX, REG_EDI, REG_EDX, REG_ESI, REG_ESP},
	jit::{
		EXIT_DISPATCH,
		compile::{BlockTarget, CompileOutcome, Live},
		fast_exports::{
			FastDll, FastExport, FastExportTable, LeafAddresses, build_leaf_library,
			compile_fast_export,
		},
		intercepted_syscall_words, is_passthrough_syscall,
	},
	nt4::BOP_UNSIMULATE,
};

struct OfflineRecorder {
	helpers: Vec<u16>,
	rebases: Vec<u16>,
}

impl BlockTarget for OfflineRecorder {
	const WOWPPC: bool = true;
	const OFFLINE: bool = true;

	fn helper(&mut self, word: usize) {
		self.helpers.push(word as u16);
	}

	fn rebase(&mut self, word: usize) {
		self.rebases.push(word as u16);
	}
}

fn make_xp_syscall_stub(num: u16, pop_bytes: u16) -> Vec<u8> {
	let mut bytes = vec![
		0xB8,
		num as u8,
		(num >> 8) as u8,
		0x00,
		0x00,
		0xBA,
		0x00,
		0x03,
		0xFE,
		0x7F,
		0xFF,
		0xD2,
	];
	if pop_bytes == 0 {
		bytes.push(0xC3);
	} else {
		bytes.extend_from_slice(&[0xC2, pop_bytes as u8, (pop_bytes >> 8) as u8]);
	}
	bytes
}

struct ExportHarness {
	code_buf: Vec<u32>,
	cache: JitCache,
	leaf_code: Vec<u32>,
	leaves: LeafAddresses,
}

impl ExportHarness {
	fn new() -> Self {
		let lib = build_leaf_library();
		assert!(
			lib.code.len() * 4 <= 8192,
			"leaf library grew unexpectedly: {} bytes",
			lib.code.len() * 4
		);
		let leaves = lib.addresses(VM_LEAF_VA);
		let mut code_buf = vec![0u32; 16384];
		let cache = JitCache::new(code_buf.as_mut_ptr(), VM_CODE_VA, code_buf.len());
		Self {
			code_buf,
			cache,
			leaf_code: lib.code,
			leaves,
		}
	}

	fn call(
		&mut self,
		mem: &mut TestMem,
		kind: FastExport,
		args: &[u32],
		setup_cpu: impl FnOnce(&mut CpuState, &mut PpcVm),
	) -> (CpuState, VmStop) {
		const RETURN_EIP: u32 = CODE_BASE + 0x400;
		const EXPORT_EIP: u32 = CODE_BASE + 0x800;

		self.cache.flush_all();
		mem.load(RETURN_EIP, &[0xC4, 0xC4, BOP_UNSIMULATE, 0, 0, 0, 0, 0]);
		let CompileOutcome::Block(ret_block) =
			compile_for(mem, RETURN_EIP, JitHelpers::default(), &mut Live::<true>)
		else {
			panic!("expected return sentinel block");
		};
		let _ = self.cache.install_block(ret_block, |_, _| {}).unwrap();
		let stub = compile_fast_export(EXPORT_EIP, kind, &self.leaves);
		let entry = self.cache.install_block(stub, |_, _| {}).unwrap();

		let sp = STACK_TOP - 0x40;
		mem.write_u32(sp, RETURN_EIP);
		for (i, &arg) in args.iter().enumerate() {
			mem.write_u32(sp + 4 + (i as u32) * 4, arg);
		}
		let mut cpu = CpuState::new(sp, TEB_ADDR);
		cpu.eip = EXPORT_EIP;
		cpu.regs[REG_EBX] = 0x1111_2222;
		cpu.regs[REG_EBP] = 0x3333_4444;
		cpu.regs[REG_ESI] = 0x5555_6666;
		cpu.regs[REG_EDI] = 0x7777_8888;
		self.cache.prepare_returns(&mut cpu);

		let mut vm = PpcVm {
			leaf_code: self.leaf_code.clone(),
			..PpcVm::default()
		};
		setup_cpu(&mut cpu, &mut vm);
		let dispatch = unsafe {
			core::slice::from_raw_parts(self.cache.dispatch_table_ptr(), DISPATCH_TABLE_LEN)
		};
		let stop = vm.run(entry, &mut cpu, mem, self.cache.code_slice(), dispatch);
		let _ = &self.code_buf;
		(cpu, stop)
	}
}

#[test]
fn xp_syscall_stub_fusion_executes_and_matches_aot() {
	let helpers = JitHelpers {
		materialize_flags_code: super::VM_HELPER_MAT_FLAGS_VA,
		x87_code: super::VM_X87_VA,
		cmpxchg64_code: super::VM_CMPXCHG64_VA,
		syscall_code: VM_SYSCALL_VA,
	};
	let block_helpers = BlockHelpers {
		materialize_flags: helpers.materialize_flags_code,
		x87: helpers.x87_code,
		cmpxchg64: helpers.cmpxchg64_code,
		syscall: helpers.syscall_code,
	};

	for (num, arg_words) in [(0x0116u16, 0u16), (0x00A5, 2), (0x000A, 8), (0x1010, 12)] {
		assert!(is_passthrough_syscall(u32::from(num)));
		let pop_bytes = arg_words * 4;
		let stub_bytes = make_xp_syscall_stub(num, pop_bytes);
		let mut mem = TestMem::new();
		let stub_eip = CODE_BASE;
		let ret_eip = CODE_BASE + 0x100;
		mem.load(stub_eip, &stub_bytes);
		mem.load(ret_eip, &[0xC4, 0xC4, BOP_UNSIMULATE, 0, 0, 0, 0, 0]);

		let CompileOutcome::Block(live) = compile_for(&mem, stub_eip, helpers, &mut Live::<true>)
		else {
			panic!("expected fused syscall block");
		};
		let mut rec = OfflineRecorder {
			helpers: Vec::new(),
			rebases: Vec::new(),
		};
		let CompileOutcome::Block(off) =
			compile_for(&mem, stub_eip, JitHelpers::default(), &mut rec)
		else {
			panic!("expected offline syscall block");
		};
		let (packed, count) = pack(
			&[OfflineBlock {
				block: off,
				helpers: rec.helpers,
				rebases: rec.rebases,
			}],
			0,
		);
		assert_eq!(count, 1);
		let mut table = unsafe { BlockTable::new(&packed) }.unwrap();
		let decoded = table
			.lookup(stub_eip, 0, 0x8000, 0, block_helpers)
			.expect("decode packed syscall block");
		// Verify live and decoded AOT blocks agree on faults/dispatch and
		// produce identical execution (offline uses 2-word li32_fixed for
		// relocatable helper/guest addresses).
		assert_eq!(
			live.dispatch.map(|d| d.is_return),
			decoded.dispatch.map(|d| d.is_return)
		);
		assert_eq!(live.faults.len(), decoded.faults.len());

		let mut code_buf = vec![0u32; 4096];
		let mut cache = JitCache::new(code_buf.as_mut_ptr(), VM_CODE_VA, code_buf.len());
		let CompileOutcome::Block(ret_blk) = compile_for(&mem, ret_eip, helpers, &mut Live::<true>)
		else {
			panic!("expected ret block");
		};
		cache.install_block(ret_blk, |_, _| {}).unwrap();
		let entry = cache.install_block(live, |_, _| {}).unwrap();
		let mut aot_buf = vec![0u32; 4096];
		let mut aot_cache = JitCache::new(aot_buf.as_mut_ptr(), VM_CODE_VA, aot_buf.len());
		let CompileOutcome::Block(ret_blk2) =
			compile_for(&mem, ret_eip, helpers, &mut Live::<true>)
		else {
			panic!("expected ret block");
		};
		aot_cache.install_block(ret_blk2, |_, _| {}).unwrap();
		let aot_entry = aot_cache.install_block(decoded, |_, _| {}).unwrap();

		let sp0 = STACK_TOP - 0x80;
		mem.write_u32(sp0, ret_eip);
		let expected_args: Vec<u32> = (0..u32::from(arg_words))
			.map(|i| 0xA000_0000 | (i * 0x111))
			.collect();
		for (i, &w) in expected_args.iter().enumerate() {
			mem.write_u32(sp0 + 4 + (i as u32) * 4, w);
		}
		let dispatch =
			unsafe { core::slice::from_raw_parts(cache.dispatch_table_ptr(), DISPATCH_TABLE_LEN) };

		// 1. Normal fast-path execution returns directly to caller via RETN for
		//    both live JIT and decoded Block AOT code.
		for (label, run_entry, run_cache) in
			[("jit", entry, &cache), ("aot", aot_entry, &aot_cache)]
		{
			let mut run_cpu = CpuState::new(sp0, TEB_ADDR);
			run_cpu.eip = stub_eip;
			run_cpu.regs[REG_ECX] = 0xCAFE_1234;
			run_cpu.regs[REG_EBX] = 0x1234_5678;
			run_cpu.regs[REG_EBP] = 0x2345_6789;
			run_cpu.regs[REG_ESI] = 0x3456_789A;
			run_cpu.regs[REG_EDI] = 0x4567_89AB;
			run_cache.prepare_returns(&mut run_cpu);
			let run_dispatch = unsafe {
				core::slice::from_raw_parts(run_cache.dispatch_table_ptr(), DISPATCH_TABLE_LEN)
			};
			let mut vm = PpcVm {
				syscall_ret: 0x0000_0103,
				..PpcVm::default()
			};
			let VmStop::Exit(exit) = vm.run(
				run_entry,
				&mut run_cpu,
				&mut mem,
				run_cache.code_slice(),
				run_dispatch,
			) else {
				panic!("{label}: unexpected fault");
			};
			assert_eq!(exit.reason, EXIT_UNSIMULATE, "{label}");
			assert_eq!(
				vm.syscalls,
				vec![(u32::from(num), expected_args.clone())],
				"{label}"
			);
			assert_eq!(run_cpu.regs[REG_EAX], 0x0000_0103, "{label}");
			assert_eq!(run_cpu.regs[REG_EDX], sp0 + 4, "{label}");
			assert_eq!(
				run_cpu.regs[REG_ESP],
				sp0 + 4 + u32::from(pop_bytes),
				"{label}"
			);
			assert_eq!(run_cpu.regs[REG_ECX], 0xCAFE_1234, "{label}");
			assert_eq!(run_cpu.regs[REG_EBX], 0x1234_5678, "{label}");
			assert_eq!(run_cpu.regs[REG_EBP], 0x2345_6789, "{label}");
			assert_eq!(run_cpu.regs[REG_ESI], 0x3456_789A, "{label}");
			assert_eq!(run_cpu.regs[REG_EDI], 0x4567_89AB, "{label}");
		}

		// 2. Cache-flush bailout exits cleanly to dispatcher at popped ret_eip.
		let mut cpu_bail = CpuState::new(sp0, TEB_ADDR);
		cpu_bail.eip = stub_eip;
		let mut vm_bail = PpcVm {
			syscall_ret: 0xC000_0001,
			syscall_flush_bail: true,
			..PpcVm::default()
		};
		let VmStop::Exit(exit) =
			vm_bail.run(entry, &mut cpu_bail, &mut mem, cache.code_slice(), dispatch)
		else {
			panic!("unexpected fault on bail");
		};
		assert_eq!(exit.reason, EXIT_DISPATCH);
		assert_eq!(exit.next_eip, ret_eip);
		assert_eq!(cpu_bail.regs[REG_EAX], 0xC000_0001);
		assert_eq!(cpu_bail.regs[REG_ESP], sp0 + 4 + u32::from(pop_bytes));
	}

	// 3. Fault reading syscall arguments rolls back to stub_eip with intact
	//    regs.
	let mut mem = TestMem::new();
	let stub_eip = CODE_BASE;
	mem.load(stub_eip, &make_xp_syscall_stub(0x00A5, 8));
	let CompileOutcome::Block(blk) = compile_for(&mem, stub_eip, helpers, &mut Live::<true>) else {
		panic!("expected fused syscall block");
	};
	let mut code_buf = vec![0u32; 4096];
	let mut cache = JitCache::new(code_buf.as_mut_ptr(), VM_CODE_VA, code_buf.len());
	let entry = cache.install_block(blk, |_, _| {}).unwrap();
	let dispatch =
		unsafe { core::slice::from_raw_parts(cache.dispatch_table_ptr(), DISPATCH_TABLE_LEN) };

	// Unaligned ESP bails cleanly to Tier 0.
	let mut cpu_unaligned = CpuState::new(STACK_TOP - 1, TEB_ADDR);
	let mut vm = PpcVm::default();
	let VmStop::Exit(exit) = vm.run(
		entry,
		&mut cpu_unaligned,
		&mut mem,
		cache.code_slice(),
		dispatch,
	) else {
		panic!("expected cold interpret exit");
	};
	assert_eq!(exit.reason, EXIT_INTERPRET);
	assert_eq!(exit.next_eip, stub_eip);

	// Unmapped ESP faults inside VM_SYSCALL_VA and rolls back to stub_eip.
	let mut cpu_fault = CpuState::new(0x0010_0000, TEB_ADDR);
	cpu_fault.regs[REG_EAX] = 0xDEAD_BEEF;
	let mut vm = PpcVm::default();
	let VmStop::Fault { iar } = vm.run(
		entry,
		&mut cpu_fault,
		&mut mem,
		cache.code_slice(),
		dispatch,
	) else {
		panic!("expected stack-read fault");
	};
	let ctx = ContextPpc {
		gpr: vm.gpr,
		iar,
		lr: vm.lr,
		..unsafe { core::mem::zeroed() }
	};
	let sc_range = VM_SYSCALL_VA..VM_SYSCALL_END;
	assert!(cache.rollback_context(&mut cpu_fault, &ctx, core::slice::from_ref(&sc_range)));
	assert_eq!(cpu_fault.eip, stub_eip);
	assert_eq!(cpu_fault.regs[REG_EAX], 0xDEAD_BEEF);
	assert_eq!(cpu_fault.regs[REG_ESP], 0x0010_0000);

	// 4. Intercepted syscalls must NOT fuse into the pass-through helper.
	for (intercepted, want_words) in [
		(0x0019u16, 1u32),
		(0x0020, 2),
		(0x0025, 11),
		(0x0053, 4),
		(0x0101, 2),
		(0x11CC, 7),
	] {
		assert!(!is_passthrough_syscall(u32::from(intercepted)));
		assert_eq!(
			intercepted_syscall_words(u32::from(intercepted)),
			Some(want_words)
		);
		mem.load(CODE_BASE, &make_xp_syscall_stub(intercepted, 4));
		let CompileOutcome::Block(blk) = compile_for(&mem, CODE_BASE, helpers, &mut Live::<true>)
		else {
			panic!("expected normal block");
		};
		// Normal compilation stops at `call edx` (12 bytes), never absorbing
		// `ret 4`.
		assert_eq!(blk.end_eip, CODE_BASE + 12);
	}
}

#[test]
fn fast_exports_memcpy_memmove_memset_and_rtl_memory() {
	let mut h = ExportHarness::new();

	// memcpy / memmove: all lengths and relative alignments (0..4).
	for len in [0u32, 1, 3, 4, 7, 15, 16, 17, 31, 35, 67] {
		for (src_off, dst_off) in [(0u32, 0u32), (1, 1), (0, 1), (3, 1), (2, 2)] {
			let mut mem = TestMem::new();
			let src = 0x2000 + src_off;
			let dst = 0x2400 + dst_off;
			for i in 0..len {
				mem.write_u8(src + i, (i as u8).wrapping_mul(37).wrapping_add(13));
			}
			mem.write_u8(dst + len, 0xEE);
			let (cpu, stop) = h.call(&mut mem, FastExport::Memcpy, &[dst, src, len], |_, _| {});
			assert!(matches!(stop, VmStop::Exit(e) if e.reason == EXIT_UNSIMULATE));
			assert_eq!(cpu.regs[REG_EAX], dst);
			assert_eq!(cpu.regs[REG_ESP], STACK_TOP - 0x40 + 4);
			for i in 0..len {
				assert_eq!(mem.read_u8(dst + i), mem.read_u8(src + i));
			}
			assert_eq!(mem.read_u8(dst + len), 0xEE);
		}
	}

	// Overlapping memmove / RtlMoveMemory both forward and backward.
	for (src, dst, len, kind, pop) in [
		(0x2100u32, 0x2104u32, 64u32, FastExport::Memcpy, 4u32),
		(0x2100, 0x2101, 65, FastExport::Memcpy, 4),
		(0x2104, 0x2100, 64, FastExport::Memcpy, 4),
		(0x2103, 0x2100, 41, FastExport::RtlMoveMemory, 16),
		(0x2100, 0x2103, 41, FastExport::RtlMoveMemory, 16),
	] {
		let mut mem = TestMem::new();
		let mut expected = [0u8; 128];
		for (i, slot) in expected.iter_mut().enumerate() {
			let b = (i as u8).wrapping_mul(7).wrapping_add(1);
			*slot = b;
			mem.write_u8(0x2100 + i as u32, b);
		}
		let s0 = (src - 0x2100) as usize;
		let d0 = (dst - 0x2100) as usize;
		expected.copy_within(s0..s0 + len as usize, d0);

		let (cpu, stop) = h.call(&mut mem, kind, &[dst, src, len], |_, _| {});
		assert!(matches!(stop, VmStop::Exit(e) if e.reason == EXIT_UNSIMULATE));
		assert_eq!(cpu.regs[REG_ESP], STACK_TOP - 0x40 + pop);
		for (i, &want) in expected.iter().enumerate() {
			assert_eq!(mem.read_u8(0x2100 + i as u32), want, "byte {i}");
		}
	}

	// memset, RtlFillMemory (swapped len/byte!), RtlZeroMemory,
	// RtlFillMemoryUlong.
	for (dst, len) in [(0x2200u32, 0u32), (0x2201, 5), (0x2202, 37), (0x2200, 64)] {
		let mut mem = TestMem::new();
		mem.write_u8(dst + len, 0xAA);
		let (cpu, stop) = h.call(
			&mut mem,
			FastExport::Memset,
			&[dst, 0x1234_005A, len],
			|_, _| {},
		);
		assert!(matches!(stop, VmStop::Exit(e) if e.reason == EXIT_UNSIMULATE));
		assert_eq!(cpu.regs[REG_EAX], dst);
		for i in 0..len {
			assert_eq!(mem.read_u8(dst + i), 0x5A);
		}
		assert_eq!(mem.read_u8(dst + len), 0xAA);

		let (cpu, _) = h.call(
			&mut mem,
			FastExport::RtlFillMemory,
			&[dst, len, 0xC3],
			|_, _| {},
		);
		assert_eq!(cpu.regs[REG_ESP], STACK_TOP - 0x40 + 16);
		for i in 0..len {
			assert_eq!(mem.read_u8(dst + i), 0xC3);
		}

		let (cpu, _) = h.call(&mut mem, FastExport::RtlZeroMemory, &[dst, len], |_, _| {});
		assert_eq!(cpu.regs[REG_ESP], STACK_TOP - 0x40 + 12);
		for i in 0..len {
			assert_eq!(mem.read_u8(dst + i), 0);
		}
		assert_eq!(mem.read_u8(dst + len), 0xAA);
	}

	for dst in [0x2200u32, 0x2201u32] {
		let mut mem = TestMem::new();
		mem.write_u8(dst + 20, 0x77);
		let (cpu, stop) = h.call(
			&mut mem,
			FastExport::RtlFillMemoryUlong,
			&[dst, 23, 0xDEAD_BEEF],
			|_, _| {},
		);
		assert!(matches!(stop, VmStop::Exit(e) if e.reason == EXIT_UNSIMULATE));
		assert_eq!(cpu.regs[REG_ESP], STACK_TOP - 0x40 + 16);
		for i in 0..5u32 {
			assert_eq!(mem.read_u32(dst + i * 4), 0xDEAD_BEEF);
		}
		assert_eq!(mem.read_u8(dst + 20), 0x77, "trailing <4 bytes untouched");

		let (cpu, _) = h.call(
			&mut mem,
			FastExport::RtlCompareMemoryUlong,
			&[dst, 23, 0xDEAD_BEEF],
			|_, _| {},
		);
		assert_eq!(cpu.regs[REG_EAX], 20);
		mem.write_u32(dst + 12, 0x1122_3344);
		let (cpu, _) = h.call(
			&mut mem,
			FastExport::RtlCompareMemoryUlong,
			&[dst, 23, 0xDEAD_BEEF],
			|_, _| {},
		);
		assert_eq!(cpu.regs[REG_EAX], 12);
	}

	// memcmp & RtlCompareMemory (including unsigned > 0x7F and early byte
	// diff).
	let mut mem = TestMem::new();
	let a = 0x2300u32;
	let b = 0x2340u32;
	mem.load(a, b"abcdefgh\x80xyz");
	mem.load(b, b"abcdefgh\x7fxyz");
	let (cpu, _) = h.call(&mut mem, FastExport::Memcmp, &[a, b, 12], |_, _| {});
	assert_eq!(cpu.regs[REG_EAX] as i32, 1);
	let (cpu, _) = h.call(&mut mem, FastExport::Memcmp, &[b, a, 12], |_, _| {});
	assert_eq!(cpu.regs[REG_EAX] as i32, -1);
	let (cpu, _) = h.call(&mut mem, FastExport::Memcmp, &[a, b, 8], |_, _| {});
	assert_eq!(cpu.regs[REG_EAX], 0);
	let (cpu, _) = h.call(
		&mut mem,
		FastExport::RtlCompareMemory,
		&[a, b, 12],
		|_, _| {},
	);
	assert_eq!(cpu.regs[REG_EAX], 8);
	assert_eq!(cpu.regs[REG_ESP], STACK_TOP - 0x40 + 16);

	// memchr
	let (cpu, _) = h.call(
		&mut mem,
		FastExport::Memchr,
		&[a, u32::from(b'f'), 12],
		|_, _| {},
	);
	assert_eq!(cpu.regs[REG_EAX], a + 5);
	let (cpu, _) = h.call(
		&mut mem,
		FastExport::Memchr,
		&[a, u32::from(b'q'), 12],
		|_, _| {},
	);
	assert_eq!(cpu.regs[REG_EAX], 0);
}

#[test]
fn fast_exports_ascii_and_wide_strings() {
	let mut h = ExportHarness::new();

	// strlen across all 4 alignments and varying lengths.
	for off in 0..4u32 {
		for s in ["", "a", "abc", "abcd", "hello world 1234567890!"] {
			let mut mem = TestMem::new();
			let addr = 0x2000 + off;
			mem.load(addr, s.as_bytes());
			mem.write_u8(addr + s.len() as u32, 0);
			let (cpu, stop) = h.call(&mut mem, FastExport::Strlen, &[addr], |_, _| {});
			assert!(matches!(stop, VmStop::Exit(e) if e.reason == EXIT_UNSIMULATE));
			assert_eq!(cpu.regs[REG_EAX], s.len() as u32);
		}
	}

	// strcmp & strncmp (aligned word path + unaligned + unsigned 0x80 > 0x7F).
	for (a_off, b_off) in [(0u32, 0u32), (1, 0), (0, 3)] {
		let mut mem = TestMem::new();
		let pa = 0x2100 + a_off;
		let pb = 0x2140 + b_off;
		mem.load(pa, b"prefix_same\x80\0");
		mem.load(pb, b"prefix_same\x7f\0");
		let (cpu, _) = h.call(&mut mem, FastExport::Strcmp, &[pa, pb], |_, _| {});
		assert_eq!(cpu.regs[REG_EAX] as i32, 1);
		let (cpu, _) = h.call(&mut mem, FastExport::Strcmp, &[pb, pa], |_, _| {});
		assert_eq!(cpu.regs[REG_EAX] as i32, -1);
		let (cpu, _) = h.call(&mut mem, FastExport::Strcmp, &[pa, pa], |_, _| {});
		assert_eq!(cpu.regs[REG_EAX], 0);
		let (cpu, _) = h.call(&mut mem, FastExport::Strncmp, &[pa, pb, 11], |_, _| {});
		assert_eq!(cpu.regs[REG_EAX], 0);
		let (cpu, _) = h.call(&mut mem, FastExport::Strncmp, &[pa, pb, 12], |_, _| {});
		assert_eq!(cpu.regs[REG_EAX] as i32, 1);
		let (cpu, _) = h.call(&mut mem, FastExport::Strncmp, &[pa, pb, 0], |_, _| {});
		assert_eq!(cpu.regs[REG_EAX], 0);
	}

	// strcpy (must not overwrite past NUL), strchr, strrchr (including ch ==
	// 0).
	for off in [0u32, 1u32] {
		let mut mem = TestMem::new();
		let src = 0x2200 + off;
		let dst = 0x2240 + off;
		mem.load(src, b"bananas\0");
		mem.write_u8(dst + 8, 0xCC);
		let (cpu, _) = h.call(&mut mem, FastExport::Strcpy, &[dst, src], |_, _| {});
		assert_eq!(cpu.regs[REG_EAX], dst);
		assert_eq!(mem.read_u8(dst + 7), 0);
		assert_eq!(mem.read_u8(dst + 8), 0xCC);

		let (cpu, _) = h.call(
			&mut mem,
			FastExport::Strchr,
			&[dst, u32::from(b'a')],
			|_, _| {},
		);
		assert_eq!(cpu.regs[REG_EAX], dst + 1);
		let (cpu, _) = h.call(
			&mut mem,
			FastExport::Strrchr,
			&[dst, u32::from(b'a')],
			|_, _| {},
		);
		assert_eq!(cpu.regs[REG_EAX], dst + 5);
		let (cpu, _) = h.call(&mut mem, FastExport::Strchr, &[dst, 0], |_, _| {});
		assert_eq!(cpu.regs[REG_EAX], dst + 7);
		let (cpu, _) = h.call(&mut mem, FastExport::Strrchr, &[dst, 0], |_, _| {});
		assert_eq!(cpu.regs[REG_EAX], dst + 7);
		let (cpu, _) = h.call(
			&mut mem,
			FastExport::Strchr,
			&[dst, u32::from(b'z')],
			|_, _| {},
		);
		assert_eq!(cpu.regs[REG_EAX], 0);
	}

	// Wide strings: aligned and odd-aligned UTF-16.
	for off in [0u32, 1u32] {
		let mut mem = TestMem::new();
		let pa = 0x2300 + off;
		let pb = 0x2340 + off;
		let pd = 0x2380 + off;
		for (i, ch) in [0x0041u16, 0x0042, 0x3042, 0x0000].into_iter().enumerate() {
			mem.write_u16(pa + (i as u32) * 2, ch);
		}
		for (i, ch) in [0x0041u16, 0x0042, 0x0043, 0x0000].into_iter().enumerate() {
			mem.write_u16(pb + (i as u32) * 2, ch);
		}
		let (cpu, _) = h.call(&mut mem, FastExport::Wcslen, &[pa], |_, _| {});
		assert_eq!(cpu.regs[REG_EAX], 3);
		let (cpu, _) = h.call(&mut mem, FastExport::Wcscmp, &[pa, pb], |_, _| {});
		assert_eq!(cpu.regs[REG_EAX] as i32, 0x3042 - 0x0043);
		let (cpu, _) = h.call(&mut mem, FastExport::Wcsncmp, &[pa, pb, 2], |_, _| {});
		assert_eq!(cpu.regs[REG_EAX], 0);
		let (cpu, _) = h.call(&mut mem, FastExport::Wcscpy, &[pd, pa], |_, _| {});
		assert_eq!(cpu.regs[REG_EAX], pd);
		assert_eq!(mem.read_u16(pd + 4), 0x3042);
		assert_eq!(mem.read_u16(pd + 6), 0);
		let (cpu, _) = h.call(&mut mem, FastExport::Wcschr, &[pd, 0x3042], |_, _| {});
		assert_eq!(cpu.regs[REG_EAX], pd + 4);
		let (cpu, _) = h.call(&mut mem, FastExport::Wcschr, &[pd, 0], |_, _| {});
		assert_eq!(cpu.regs[REG_EAX], pd + 6);
	}
}

#[test]
fn fast_exports_teb_tick_count_and_interlocked() {
	let mut h = ExportHarness::new();
	let mut mem = TestMem::new();
	mem.write_u32(TEB_ADDR + 0x20, 0x0000_0444); // PID
	mem.write_u32(TEB_ADDR + 0x24, 0x0000_0888); // TID
	mem.write_u32(TEB_ADDR + 0x34, 0x0000_0005); // LastError

	let (cpu, _) = h.call(&mut mem, FastExport::GetCurrentProcessId, &[], |_, _| {});
	assert_eq!(cpu.regs[REG_EAX], 0x444);
	let (cpu, _) = h.call(&mut mem, FastExport::GetCurrentThreadId, &[], |_, _| {});
	assert_eq!(cpu.regs[REG_EAX], 0x888);
	let (cpu, _) = h.call(&mut mem, FastExport::RtlGetLastWin32Error, &[], |_, _| {});
	assert_eq!(cpu.regs[REG_EAX], 5);

	let (cpu, _) = h.call(&mut mem, FastExport::RtlSetLastWin32Error, &[99], |_, _| {});
	assert_eq!(cpu.regs[REG_ESP], STACK_TOP - 0x40 + 8);
	assert_eq!(mem.read_u32(TEB_ADDR + 0x34), 99);

	// GetTickCount: ((low * mult) >> 24) as u32, including >32-bit products.
	for (low, mult) in [
		(0x0012_3456u32, 0x0FA0_0000u32),
		(0xFFFF_FFFF, 0x0FA0_1234),
		(0, 0x0FA0_0000),
	] {
		let want = ((u64::from(low) * u64::from(mult)) >> 24) as u32;
		let (cpu, stop) = h.call(&mut mem, FastExport::GetTickCount, &[], |_, vm| {
			vm.tick_low = low;
			vm.tick_mult = mult;
		});
		assert!(matches!(stop, VmStop::Exit(e) if e.reason == EXIT_UNSIMULATE));
		assert_eq!(cpu.regs[REG_EAX], want);
	}

	// TlsSetValue / TlsGetValue: slots 0..63 native, >= 64 fall back to x86.
	let (cpu, _) = h.call(
		&mut mem,
		FastExport::TlsSetValue,
		&[63, 0xBEEF_CAFE],
		|_, _| {},
	);
	assert_eq!(cpu.regs[REG_EAX], 1);
	assert_eq!(cpu.regs[REG_ESP], STACK_TOP - 0x40 + 12);
	mem.write_u32(TEB_ADDR + 0x34, 77);
	let (cpu, _) = h.call(&mut mem, FastExport::TlsGetValue, &[63], |_, _| {});
	assert_eq!(cpu.regs[REG_EAX], 0xBEEF_CAFE);
	assert_eq!(
		mem.read_u32(TEB_ADDR + 0x34),
		0,
		"TlsGetValue clears LastError"
	);

	mem.write_u32(TEB_ADDR + 0x34, 77);
	let (_, stop) = h.call(&mut mem, FastExport::TlsGetValue, &[64], |_, _| {});
	assert!(matches!(stop, VmStop::Exit(e) if e.reason == EXIT_INTERPRET));
	assert_eq!(
		mem.read_u32(TEB_ADDR + 0x34),
		77,
		"fallback preserves LastError"
	);
	let (_, stop) = h.call(&mut mem, FastExport::TlsSetValue, &[64, 1], |_, _| {});
	assert!(matches!(stop, VmStop::Exit(e) if e.reason == EXIT_INTERPRET));

	// Interlocked* + RtlFirstEntrySList.
	let cell = 0x2500u32;
	mem.write_u32(cell, 10);
	let (cpu, _) = h.call(
		&mut mem,
		FastExport::InterlockedIncrement,
		&[cell],
		|_, _| {},
	);
	assert_eq!(cpu.regs[REG_EAX], 11);
	assert_eq!(mem.read_u32(cell), 11);

	let (cpu, _) = h.call(
		&mut mem,
		FastExport::InterlockedDecrement,
		&[cell],
		|_, _| {},
	);
	assert_eq!(cpu.regs[REG_EAX], 10);
	assert_eq!(mem.read_u32(cell), 10);

	let (cpu, _) = h.call(
		&mut mem,
		FastExport::InterlockedExchange,
		&[cell, 42],
		|_, _| {},
	);
	assert_eq!(cpu.regs[REG_EAX], 10);
	assert_eq!(mem.read_u32(cell), 42);

	let (cpu, _) = h.call(
		&mut mem,
		FastExport::InterlockedExchangeAdd,
		&[cell, 8],
		|_, _| {},
	);
	assert_eq!(cpu.regs[REG_EAX], 42);
	assert_eq!(mem.read_u32(cell), 50);

	// InterlockedCompareExchange(dst, exchange, comperand)
	let (cpu, _) = h.call(
		&mut mem,
		FastExport::InterlockedCompareExchange,
		&[cell, 99, 50],
		|_, _| {},
	);
	assert_eq!(cpu.regs[REG_EAX], 50);
	assert_eq!(mem.read_u32(cell), 99);
	assert_eq!(cpu.regs[REG_ESP], STACK_TOP - 0x40 + 16);

	let (cpu, _) = h.call(
		&mut mem,
		FastExport::InterlockedCompareExchange,
		&[cell, 123, 50],
		|_, _| {},
	);
	assert_eq!(cpu.regs[REG_EAX], 99);
	assert_eq!(mem.read_u32(cell), 99);

	let (cpu, _) = h.call(&mut mem, FastExport::RtlFirstEntrySList, &[cell], |_, _| {});
	assert_eq!(cpu.regs[REG_EAX], 99);

	// Misaligned interlocked target bails to Tier 0.
	let (_, stop) = h.call(
		&mut mem,
		FastExport::InterlockedIncrement,
		&[cell + 1],
		|_, _| {},
	);
	assert!(matches!(stop, VmStop::Exit(e) if e.reason == EXIT_INTERPRET));
}

#[test]
fn fast_exports_critical_sections() {
	let mut h = ExportHarness::new();
	let mut mem = TestMem::new();
	let cs = 0x2600u32;
	mem.write_u32(TEB_ADDR + 0x24, 0x101); // UniqueThread = 0x101
	mem.write_u32(cs + 4, u32::MAX); // LockCount = -1 (free)
	mem.write_u32(cs + 8, 0); // RecursionCount = 0
	mem.write_u32(cs + 12, 0); // OwningThread = 0

	// Uncontended enter -> LockCount=0, Rec=1, Owner=0x101.
	let (cpu, stop) = h.call(
		&mut mem,
		FastExport::RtlEnterCriticalSection,
		&[cs],
		|_, _| {},
	);
	assert!(matches!(stop, VmStop::Exit(e) if e.reason == EXIT_UNSIMULATE));
	assert_eq!(cpu.regs[REG_EAX], 0);
	assert_eq!(mem.read_u32(cs + 4), 0);
	assert_eq!(mem.read_u32(cs + 8), 1);
	assert_eq!(mem.read_u32(cs + 12), 0x101);

	// Recursive enter -> LockCount=1, Rec=2.
	let (cpu, _) = h.call(
		&mut mem,
		FastExport::RtlEnterCriticalSection,
		&[cs],
		|_, _| {},
	);
	assert_eq!(cpu.regs[REG_EAX], 0);
	assert_eq!(mem.read_u32(cs + 4), 1);
	assert_eq!(mem.read_u32(cs + 8), 2);

	// TryEnter recursive -> returns 1, LockCount=2, Rec=3.
	let (cpu, _) = h.call(
		&mut mem,
		FastExport::RtlTryEnterCriticalSection,
		&[cs],
		|_, _| {},
	);
	assert_eq!(cpu.regs[REG_EAX], 1);
	assert_eq!(mem.read_u32(cs + 4), 2);
	assert_eq!(mem.read_u32(cs + 8), 3);

	// Recursive leaves bring it back to 1.
	for want_rec in [2u32, 1] {
		let (cpu, _) = h.call(
			&mut mem,
			FastExport::RtlLeaveCriticalSection,
			&[cs],
			|_, _| {},
		);
		assert_eq!(cpu.regs[REG_EAX], 0);
		assert_eq!(mem.read_u32(cs + 8), want_rec);
		assert_eq!(mem.read_u32(cs + 12), 0x101);
	}
	assert_eq!(mem.read_u32(cs + 4), 0);

	// Contended final leave (LockCount=1, Rec=1) falls back untouched.
	mem.write_u32(cs + 4, 1);
	let (_, stop) = h.call(
		&mut mem,
		FastExport::RtlLeaveCriticalSection,
		&[cs],
		|_, _| {},
	);
	assert!(matches!(stop, VmStop::Exit(e) if e.reason == EXIT_INTERPRET));
	assert_eq!(mem.read_u32(cs + 4), 1);
	assert_eq!(mem.read_u32(cs + 8), 1);
	assert_eq!(mem.read_u32(cs + 12), 0x101);

	// Uncontended final leave releases completely.
	mem.write_u32(cs + 4, 0);
	let (cpu, stop) = h.call(
		&mut mem,
		FastExport::RtlLeaveCriticalSection,
		&[cs],
		|_, _| {},
	);
	assert!(matches!(stop, VmStop::Exit(e) if e.reason == EXIT_UNSIMULATE));
	assert_eq!(cpu.regs[REG_EAX], 0);
	assert_eq!(mem.read_u32(cs + 4), u32::MAX);
	assert_eq!(mem.read_u32(cs + 8), 0);
	assert_eq!(mem.read_u32(cs + 12), 0);

	// Leave on unowned lock (Rec=0) falls back untouched.
	let (_, stop) = h.call(
		&mut mem,
		FastExport::RtlLeaveCriticalSection,
		&[cs],
		|_, _| {},
	);
	assert!(matches!(stop, VmStop::Exit(e) if e.reason == EXIT_INTERPRET));

	// Owned by another thread: Enter falls back untouched, TryEnter returns 0.
	mem.write_u32(cs + 4, 0);
	mem.write_u32(cs + 8, 1);
	mem.write_u32(cs + 12, 0x202);
	let (_, stop) = h.call(
		&mut mem,
		FastExport::RtlEnterCriticalSection,
		&[cs],
		|_, _| {},
	);
	assert!(matches!(stop, VmStop::Exit(e) if e.reason == EXIT_INTERPRET));
	assert_eq!(mem.read_u32(cs + 4), 0);
	assert_eq!(mem.read_u32(cs + 12), 0x202);

	let (cpu, stop) = h.call(
		&mut mem,
		FastExport::RtlTryEnterCriticalSection,
		&[cs],
		|_, _| {},
	);
	assert!(matches!(stop, VmStop::Exit(e) if e.reason == EXIT_UNSIMULATE));
	assert_eq!(cpu.regs[REG_EAX], 0);
}

#[test]
fn fast_exports_leaf_fault_rolls_back_and_table_tracks_lifecycle() {
	let mut h = ExportHarness::new();
	let mut mem = TestMem::new();
	// Strlen on unmapped pointer faults inside the leaf library and rolls back.
	let (_, stop) = h.call(&mut mem, FastExport::Strlen, &[0x0010_0000], |_, _| {});
	let VmStop::Fault { iar } = stop else {
		panic!("expected fault inside leaf strlen");
	};
	assert!(
		h.leaves.range.contains(&iar),
		"iar={iar:#x} not in leaf range"
	);
	// Build ContextPpc from a fresh VM run to verify exact rollback.
	const EXPORT_EIP: u32 = CODE_BASE + 0x800;
	let sp = STACK_TOP - 0x40;
	let stub = compile_fast_export(EXPORT_EIP, FastExport::Strlen, &h.leaves);
	h.cache.flush_all();
	let entry = h.cache.install_block(stub, |_, _| {}).unwrap();
	let dispatch =
		unsafe { core::slice::from_raw_parts(h.cache.dispatch_table_ptr(), DISPATCH_TABLE_LEN) };
	let mut vm = PpcVm {
		leaf_code: h.leaf_code.clone(),
		..PpcVm::default()
	};
	let mut cpu = CpuState::new(sp, TEB_ADDR);
	cpu.regs[REG_EBX] = 0x1111_2222;
	let VmStop::Fault { iar } = vm.run(entry, &mut cpu, &mut mem, h.cache.code_slice(), dispatch)
	else {
		panic!("expected fault");
	};
	let ctx = ContextPpc {
		gpr: vm.gpr,
		iar,
		lr: vm.lr,
		..unsafe { core::mem::zeroed() }
	};
	assert!(
		h.cache
			.rollback_context(&mut cpu, &ctx, &[h.leaves.range.clone()])
	);
	assert_eq!(cpu.eip, EXPORT_EIP);
	assert_eq!(cpu.regs[REG_ESP], sp);
	assert_eq!(cpu.regs[REG_EBX], 0x1111_2222);

	// FastDll basename matching and FastExportTable invalidation rules.
	let utf16 = |s: &str| s.encode_utf16().collect::<Vec<_>>();
	assert_eq!(
		FastDll::from_utf16_basename(&utf16("NTDLL.DLL")),
		Some(FastDll::Ntdll)
	);
	assert_eq!(
		FastDll::from_utf16_basename(&utf16("Kernel32.dll")),
		Some(FastDll::Kernel32)
	);
	assert_eq!(
		FastDll::from_utf16_basename(&utf16("msvcrt.dll")),
		Some(FastDll::Msvcrt)
	);
	assert_eq!(FastDll::from_utf16_basename(&utf16("user32.dll")), None);

	let mut tbl = FastExportTable::new();
	assert!(tbl.is_empty());
	tbl.insert(0x77F5_1000, FastExport::Strlen);
	let mut extra = FastExportTable::new();
	extra.insert(0x77C1_2000, FastExport::Memcpy);
	tbl.extend(extra);
	assert!(!tbl.is_empty());
	assert_eq!(tbl.lookup(0x77F5_1000), Some(FastExport::Strlen));
	assert_eq!(tbl.lookup(0x77C1_2000), Some(FastExport::Memcpy));

	// Full-cache flush sentinels must NOT wipe registered DLL exports.
	tbl.remove_range(0, 0);
	tbl.remove_range(0, u32::MAX);
	assert_eq!(tbl.len(), 2);

	// Explicit DLL unmap range drops only that DLL.
	tbl.remove_range(0x77C1_0000, 0x0005_0000);
	assert_eq!(tbl.lookup(0x77C1_2000), None);
	assert_eq!(tbl.lookup(0x77F5_1000), Some(FastExport::Strlen));
}

#[test]
fn fast_export_table_parses_pe32_exports_and_skips_forwarders() {
	let mut mem = TestMem::new();
	let base = 0x10000u32;
	mem.ram.resize(0x14000, 0);
	// Minimal PE32 header at base: MZ, e_lfanew = 0x40, PE\0\0, magic = 0x10B,
	// NumberOfRvaAndSizes = 16, ExportDir at RVA 0x200 (size 0x100).
	mem.write_u16(base, 0x5A4D);
	mem.write_u32(base + 0x3C, 0x40);
	mem.write_u32(base + 0x40, 0x0000_4550);
	let opt = base + 0x40 + 24;
	mem.write_u16(opt, 0x010B);
	mem.write_u32(opt + 92, 16);
	mem.write_u32(opt + 96, 0x200);
	mem.write_u32(opt + 100, 0x100);

	// Export directory at RVA 0x200: 2 named exports:
	//   [0] "GetTickCount" -> RVA 0x1000 (real code -> registered!)
	//   [1] "EnterCriticalSection" -> RVA 0x280 (inside export dir ->
	// forwarder, skipped!)
	let exp = base + 0x200;
	mem.write_u32(exp + 24, 2); // NumberOfNames
	mem.write_u32(exp + 28, 0x230); // AddressOfFunctions
	mem.write_u32(exp + 32, 0x240); // AddressOfNames
	mem.write_u32(exp + 36, 0x250); // AddressOfNameOrdinals
	mem.write_u32(base + 0x230, 0x1000);
	mem.write_u32(base + 0x234, 0x280);
	mem.write_u32(base + 0x240, 0x260);
	mem.write_u32(base + 0x244, 0x270);
	mem.write_u16(base + 0x250, 0);
	mem.write_u16(base + 0x252, 1);
	mem.load(base + 0x260, b"GetTickCount\0");
	mem.load(base + 0x270, b"EnterCriticalSection\0");
	mem.load(base + 0x280, b"NTDLL.RtlEnterCriticalSection\0");

	let mut tbl = FastExportTable::new();
	assert_eq!(tbl.register_pe_exports(&mem, base, FastDll::Kernel32), 1);
	assert_eq!(tbl.lookup(base + 0x1000), Some(FastExport::GetTickCount));
	assert_eq!(tbl.lookup(base + 0x280), None);
}
