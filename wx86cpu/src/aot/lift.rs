// SPDX-License-Identifier: GPL-2.0-only

use crate::{
	aot::{
		AOT_EXIT_BOP, AOT_EXIT_BUDGET, AOT_EXIT_INTERPRET, AOT_EXIT_RETURN, AOT_FLAG_RELOCATABLE,
		AOT_FLAG_WOWPPC, AOT_LOOP_BUDGET, AOT_MAGIC, AOT_OFF_EFLAGS, AOT_OFF_EIP, AOT_OFF_FS_BASE,
		AOT_OFF_MXCSR, AOT_OFF_REGS, AOT_OFF_XMM, AOT_VERSION, PeFingerprint,
		cfg::{CfgBlock, CfgFunction, CfgStep, DiscoveredProgram},
	},
	cpu::{
		REG_EAX, REG_EBP, REG_EBX, REG_ECX, REG_EDI, REG_EDX, REG_ESI, REG_ESP,
		alu::Width,
		flags::{AF, CF, DF, OF, PF, RESERVED1, SF, TF, USER_WRITABLE_MASK, ZF},
	},
	nt4::BOP_UNSIMULATE,
};
use iced_x86::{Instruction, MemorySize, Mnemonic, OpKind, Register};
use std::{
	collections::{BTreeMap, BTreeSet},
	fmt::Write,
	string::String,
	vec::Vec,
};

const AOT_INTERNAL_MISS: u32 = 4;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TargetMode {
	/// 32-bit NT 4.0 PowerPC DLL (`inttoptr i32`, `dllexport @Wx86AotHeader`).
	Ppc32Nt,
	/// PowerXP PowerPC DLL. The runtime supplies a KUSER_SHARED_DATA reader
	/// in `%mem` for the guest page at 0x7FFE0000.
	WowPpc,
	/// 64-bit host shared library for `cargo nextest` lockstep tests
	/// (`gep i8, ptr %mem, zext i32`).
	Host64Test,
}

#[derive(Debug)]
pub struct LiftOutput {
	pub ir: String,
	pub function_count: usize,
	pub entry_count: usize,
}

#[derive(Debug)]
pub struct ShardedLiftOutput {
	/// Independent LLVM IR compilation units to compile to `.obj` and link
	/// together into one `.aot.dll`.
	pub modules: Vec<String>,
	pub function_count: usize,
	pub entry_count: usize,
}

/// Lifts a discovered x86 program into a single self-contained LLVM IR module
/// exporting `Wx86AotHeader` (zero external runtime dependencies).
#[must_use]
pub fn lift_program(prog: &DiscoveredProgram, fp: PeFingerprint, mode: TargetMode) -> LiftOutput {
	let mut sharded = lift_program_sharded(prog, fp, mode, usize::MAX);
	LiftOutput {
		ir: sharded.modules.pop().unwrap_or_default(),
		function_count: sharded.function_count,
		entry_count: sharded.entry_count,
	}
}

/// Lifts a discovered x86 program into one or more LLVM IR modules of at most
/// `funcs_per_shard` functions each so large PEs compile fast with low peak
/// RAM.
#[must_use]
pub fn lift_program_sharded(
	prog: &DiscoveredProgram,
	fp: PeFingerprint,
	mode: TargetMode,
	funcs_per_shard: usize,
) -> ShardedLiftOutput {
	// Deduplicate sorted `(x86_eip -> owner_func_entry)` table, preferring a
	// function's own primary entry point over any shared resume point.
	let mut entry_map: BTreeMap<u32, u32> = BTreeMap::new();
	for (&func_eip, func) in &prog.functions {
		for &res_eip in &func.resume_eips {
			entry_map.entry(res_eip).or_insert(func_eip);
		}
	}
	for (&func_eip, func) in &prog.functions {
		if func.resume_eips.contains(&func_eip) {
			entry_map.insert(func_eip, func_eip);
		}
	}

	let known_funcs: BTreeSet<u32> = prog.functions.keys().copied().collect();
	let entry_list: Vec<(u32, u32)> = entry_map.into_iter().collect();
	let relocatable = !prog.highlow_relocs.is_empty();
	let funcs: Vec<&CfgFunction> = prog.functions.values().collect();

	if funcs.len() <= funcs_per_shard {
		let mut ir = String::with_capacity(64 * 1024);
		emit_common_types_and_intrinsics(&mut ir);
		emit_header_and_dispatch(
			&mut ir,
			fp,
			&entry_list,
			&known_funcs,
			relocatable,
			mode,
			false,
		);
		emit_guest_mem_helpers(&mut ir, mode);
		for func in &funcs {
			let mut fe = FuncEmitter::new(
				&mut ir,
				func,
				&known_funcs,
				&prog.highlow_relocs,
				mode,
				false,
			);
			fe.emit_function();
		}
		return ShardedLiftOutput {
			modules: vec![ir],
			function_count: funcs.len(),
			entry_count: entry_list.len(),
		};
	}

	let mut modules = Vec::with_capacity(1 + funcs.len().div_ceil(funcs_per_shard));

	// Shard 0: header, sorted RVA entry table, and cross-module indirect
	// dispatcher.
	let mut hdr_ir = String::with_capacity(32 * 1024);
	emit_common_types_and_intrinsics(&mut hdr_ir);
	for &f_eip in &known_funcs {
		writeln!(
			hdr_ir,
			"declare i32 @fn_{f_eip:08x}(ptr noalias, ptr, i32, i32)"
		)
		.unwrap();
	}
	writeln!(hdr_ir).unwrap();
	emit_header_and_dispatch(
		&mut hdr_ir,
		fp,
		&entry_list,
		&known_funcs,
		relocatable,
		mode,
		true,
	);
	modules.push(hdr_ir);

	// Function shards: contiguous slices in ascending EIP order keep sibling
	// functions from the same original translation unit together for inlining.
	for chunk in funcs.chunks(funcs_per_shard) {
		let local_set: BTreeSet<u32> = chunk.iter().map(|f| f.entry_eip).collect();
		let mut extern_calls: BTreeSet<u32> = BTreeSet::new();
		for func in chunk {
			for bb in func.blocks.values() {
				for step in &bb.steps {
					if let CfgStep::Insn(instr) = step
						&& instr.mnemonic() == Mnemonic::Call
						&& instr.op0_kind() == OpKind::NearBranch32
					{
						let t = instr.near_branch32();
						if known_funcs.contains(&t) && !local_set.contains(&t) {
							extern_calls.insert(t);
						}
					}
				}
			}
		}

		let mut ir = String::with_capacity(128 * 1024);
		emit_common_types_and_intrinsics(&mut ir);
		writeln!(
			ir,
			"declare i32 @wx86_aot_indirect_call(ptr noalias, ptr, i32, i32, i32)"
		)
		.unwrap();
		for &ext in &extern_calls {
			writeln!(ir, "declare i32 @fn_{ext:08x}(ptr noalias, ptr, i32, i32)").unwrap();
		}
		writeln!(ir).unwrap();
		emit_guest_mem_helpers(&mut ir, mode);
		for func in chunk {
			let mut fe = FuncEmitter::new(
				&mut ir,
				func,
				&known_funcs,
				&prog.highlow_relocs,
				mode,
				true,
			);
			fe.emit_function();
		}
		modules.push(ir);
	}

	ShardedLiftOutput {
		modules,
		function_count: funcs.len(),
		entry_count: entry_list.len(),
	}
}

fn emit_common_types_and_intrinsics(ir: &mut String) {
	writeln!(ir, "; Generated by wx86-aot").unwrap();
	writeln!(ir, "%AotEntry = type {{ i32, ptr }}").unwrap();
	writeln!(
		ir,
		"%AotHeader = type {{ i32, i32, i32, i32, i32, i32, i32, i32, i32, i32, ptr }}"
	)
	.unwrap();
	writeln!(ir).unwrap();

	// Intrinsics guaranteed to lower inline with zero CRT libcalls on PPC32.
	for w in [8u32, 16, 32] {
		writeln!(
			ir,
			"declare {{ i{w}, i1 }} @llvm.sadd.with.overflow.i{w}(i{w}, i{w})"
		)
		.unwrap();
		writeln!(ir, "declare i{w} @llvm.fshl.i{w}(i{w}, i{w}, i{w})").unwrap();
		writeln!(ir, "declare i{w} @llvm.fshr.i{w}(i{w}, i{w}, i{w})").unwrap();
	}
	writeln!(ir, "declare i32 @llvm.bswap.i32(i32)").unwrap();
	writeln!(ir, "declare i16 @llvm.ctlz.i16(i16, i1)").unwrap();
	writeln!(ir, "declare i16 @llvm.cttz.i16(i16, i1)").unwrap();
	writeln!(ir, "declare i32 @llvm.ctlz.i32(i32, i1)").unwrap();
	writeln!(ir, "declare i32 @llvm.cttz.i32(i32, i1)").unwrap();
	writeln!(ir).unwrap();
}

fn emit_header_and_dispatch(
	ir: &mut String,
	fp: PeFingerprint,
	entries: &[(u32, u32)],
	known_funcs: &BTreeSet<u32>,
	relocatable: bool,
	mode: TargetMode,
	sharded: bool,
) {
	// Sorted `AotEntry` lookup table (keyed by RVA from module base so rebased
	// DLLs resolve cleanly) and exported `Wx86AotHeader`.
	let count = entries.len();
	write!(
		ir,
		"@wx86_aot_entries = internal constant [{count} x %AotEntry] ["
	)
	.unwrap();
	for (idx, &(eip, fn_eip)) in entries.iter().enumerate() {
		if idx > 0 {
			ir.push_str(", ");
		}
		let rva = eip.wrapping_sub(fp.image_base);
		write!(ir, "%AotEntry {{ i32 {rva}, ptr @fn_{fn_eip:08x} }}").unwrap();
	}
	writeln!(ir, "]").unwrap();

	let export_attr = match mode {
		TargetMode::Ppc32Nt | TargetMode::WowPpc => "dllexport constant",
		TargetMode::Host64Test => "constant",
	};
	let entries_ptr = if count == 0 {
		"null"
	} else {
		"@wx86_aot_entries"
	};
	let mut hdr_flags = if relocatable { AOT_FLAG_RELOCATABLE } else { 0 };
	if mode == TargetMode::WowPpc {
		hdr_flags |= AOT_FLAG_WOWPPC;
	}
	writeln!(
		ir,
		"@Wx86AotHeader = {export_attr} %AotHeader {{ i32 {magic}, i32 {ver}, i32 {base}, i32 \
		 {sz}, i32 {ts}, i32 {ep}, i32 {hlo}, i32 {hhi}, i32 {count}, i32 {hdr_flags}, ptr \
		 {entries_ptr} }}",
		magic = AOT_MAGIC,
		ver = AOT_VERSION,
		base = fp.image_base,
		sz = fp.size_of_image,
		ts = fp.time_date_stamp,
		ep = fp.entry_point_rva,
		hlo = fp.code_hash as u32,
		hhi = (fp.code_hash >> 32) as u32,
	)
	.unwrap();
	writeln!(ir).unwrap();

	// Intra-module dispatcher for indirect `CALL`s so vtable/function-pointer
	// loops stay inside native LLVM code without bouncing to wx86cpu.dll.
	// For smaller single-module PEs (<= 128 functions), emit a direct `switch`
	// so LLVM `-O2` can inline hot leaf targets; larger modules use O(log N)
	// binary search over `@wx86_aot_entries`.
	let linkage = if sharded { "" } else { "internal " };
	let icall_attr = if !sharded && !known_funcs.is_empty() && known_funcs.len() <= 128 {
		"inlinehint"
	} else {
		""
	};
	writeln!(
		ir,
		"define {linkage}i32 @wx86_aot_indirect_call(ptr noalias %cpu, ptr %mem, i32 %depth, i32 \
		 %delta, i32 %target) {icall_attr} {{"
	)
	.unwrap();
	writeln!(ir, "entry:").unwrap();
	if count == 0 {
		writeln!(ir, "  ret i32 {AOT_INTERNAL_MISS}").unwrap();
		writeln!(ir, "}}").unwrap();
		writeln!(ir).unwrap();
		return;
	}
	writeln!(ir, "  %ok_depth = icmp ne i32 %depth, 0").unwrap();
	if !sharded && known_funcs.len() <= 128 {
		writeln!(ir, "  br i1 %ok_depth, label %dispatch, label %miss").unwrap();
		writeln!(ir, "dispatch:").unwrap();
		writeln!(ir, "  %d1 = sub i32 %depth, 1").unwrap();
		writeln!(
			ir,
			"  %eip_p = getelementptr i8, ptr %cpu, i32 {AOT_OFF_EIP}"
		)
		.unwrap();
		writeln!(ir, "  %target_pref = sub i32 %target, %delta").unwrap();
		writeln!(ir, "  switch i32 %target_pref, label %miss [").unwrap();
		for &f_eip in known_funcs {
			writeln!(ir, "    i32 {f_eip}, label %c_{f_eip:08x}").unwrap();
		}
		writeln!(ir, "  ]").unwrap();
		for &f_eip in known_funcs {
			writeln!(ir, "c_{f_eip:08x}:").unwrap();
			writeln!(ir, "  store i32 %target, ptr %eip_p, align 4").unwrap();
			writeln!(
				ir,
				"  %rc_{f_eip:08x} = call i32 @fn_{f_eip:08x}(ptr noalias %cpu, ptr %mem, i32 \
				 %d1, i32 %delta)"
			)
			.unwrap();
			writeln!(ir, "  ret i32 %rc_{f_eip:08x}").unwrap();
		}
		writeln!(ir, "miss:").unwrap();
		writeln!(ir, "  ret i32 {AOT_INTERNAL_MISS}").unwrap();
		writeln!(ir, "}}").unwrap();
		writeln!(ir).unwrap();
		return;
	}
	writeln!(ir, "  br i1 %ok_depth, label %search_init, label %miss").unwrap();
	writeln!(ir, "search_init:").unwrap();
	writeln!(ir, "  %target_pref = sub i32 %target, %delta").unwrap();
	writeln!(
		ir,
		"  %target_rva = sub i32 %target_pref, {}",
		fp.image_base
	)
	.unwrap();
	// An import or external callback cannot possibly be in this RVA table.
	writeln!(
		ir,
		"  %local = icmp ult i32 %target_rva, {}",
		fp.size_of_image
	)
	.unwrap();
	writeln!(ir, "  br i1 %local, label %loop, label %miss").unwrap();
	writeln!(ir, "loop:").unwrap();
	writeln!(
		ir,
		"  %lo = phi i32 [ 0, %search_init ], [ %next_lo, %go_right ], [ %lo, %go_left ]"
	)
	.unwrap();
	writeln!(
		ir,
		"  %hi = phi i32 [ {count}, %search_init ], [ %hi, %go_right ], [ %mid, %go_left ]"
	)
	.unwrap();
	writeln!(ir, "  %cond = icmp ult i32 %lo, %hi").unwrap();
	writeln!(ir, "  br i1 %cond, label %probe, label %miss").unwrap();
	writeln!(ir, "probe:").unwrap();
	writeln!(ir, "  %diff = sub i32 %hi, %lo").unwrap();
	writeln!(ir, "  %half = lshr i32 %diff, 1").unwrap();
	writeln!(ir, "  %mid = add i32 %lo, %half").unwrap();
	writeln!(
		ir,
		"  %ep = getelementptr inbounds [{count} x %AotEntry], ptr @wx86_aot_entries, i32 0, i32 \
		 %mid, i32 0"
	)
	.unwrap();
	writeln!(ir, "  %key = load i32, ptr %ep, align 4").unwrap();
	writeln!(ir, "  %eq = icmp eq i32 %key, %target_rva").unwrap();
	writeln!(ir, "  br i1 %eq, label %hit, label %cmp_dir").unwrap();
	writeln!(ir, "cmp_dir:").unwrap();
	writeln!(ir, "  %lt = icmp ult i32 %key, %target_rva").unwrap();
	writeln!(ir, "  br i1 %lt, label %go_right, label %go_left").unwrap();
	writeln!(ir, "go_right:").unwrap();
	writeln!(ir, "  %next_lo = add i32 %mid, 1").unwrap();
	writeln!(ir, "  br label %loop").unwrap();
	writeln!(ir, "go_left:").unwrap();
	writeln!(ir, "  br label %loop").unwrap();
	writeln!(ir, "hit:").unwrap();
	writeln!(
		ir,
		"  %fp = getelementptr inbounds [{count} x %AotEntry], ptr @wx86_aot_entries, i32 0, i32 \
		 %mid, i32 1"
	)
	.unwrap();
	writeln!(ir, "  %callee = load ptr, ptr %fp").unwrap();
	writeln!(
		ir,
		"  %eip_p = getelementptr i8, ptr %cpu, i32 {AOT_OFF_EIP}"
	)
	.unwrap();
	writeln!(ir, "  store i32 %target, ptr %eip_p, align 4").unwrap();
	writeln!(ir, "  %d1 = sub i32 %depth, 1").unwrap();
	writeln!(
		ir,
		"  %rc = call i32 %callee(ptr noalias %cpu, ptr %mem, i32 %d1, i32 %delta)"
	)
	.unwrap();
	writeln!(ir, "  ret i32 %rc").unwrap();
	writeln!(ir, "miss:").unwrap();
	writeln!(ir, "  ret i32 {AOT_INTERNAL_MISS}").unwrap();
	writeln!(ir, "}}").unwrap();
	writeln!(ir).unwrap();
}

fn emit_load_start(ir: &mut String, mode: TargetMode, bits: u32) {
	writeln!(
		ir,
		"define internal i{bits} @g_ld{bits}(ptr %mem, i32 %addr) alwaysinline {{"
	)
	.unwrap();
	if mode != TargetMode::WowPpc {
		return;
	}

	// XP's x86 DLLs also pass pointers into this page through registers.
	// Route reads before splitting unaligned accesses, so WOWPPC can supply
	// the guest machine type and syscall gate over the live PPC data.
	writeln!(ir, "  %page = and i32 %addr, -4096").unwrap();
	writeln!(ir, "  %shared = icmp eq i32 %page, {}", 0x7FFE_0000u32).unwrap();
	writeln!(ir, "  br i1 %shared, label %kuser, label %normal").unwrap();
	writeln!(ir, "kuser:").unwrap();
	writeln!(
		ir,
		"  %data = call i64 @g_shared(ptr %mem, i32 %addr, i32 {})",
		bits / 8
	)
	.unwrap();
	if bits == 64 {
		writeln!(ir, "  ret i64 %data").unwrap();
	} else {
		writeln!(ir, "  %low = trunc i64 %data to i{bits}").unwrap();
		writeln!(ir, "  ret i{bits} %low").unwrap();
	}
	writeln!(ir, "normal:").unwrap();
}

fn emit_guest_mem_helpers(ir: &mut String, mode: TargetMode) {
	if mode == TargetMode::WowPpc {
		// Keep the indirect PowerPC function descriptor call out of line.
		writeln!(
			ir,
			"define internal i64 @g_shared(ptr %mem, i32 %addr, i32 %bytes) noinline cold {{"
		)
		.unwrap();
		writeln!(ir, "  %v = call i64 %mem(i32 %addr, i32 %bytes)").unwrap();
		writeln!(ir, "  ret i64 %v").unwrap();
		writeln!(ir, "}}").unwrap();
	}

	// Guest pointer materialization: `inttoptr` on 32-bit NT PPC, `gep` on
	// 64-bit Linux test host.
	writeln!(
		ir,
		"define internal ptr @g_ptr(ptr %mem, i32 %addr) alwaysinline {{"
	)
	.unwrap();
	match mode {
		TargetMode::Ppc32Nt | TargetMode::WowPpc => {
			writeln!(ir, "  %p = inttoptr i32 %addr to ptr").unwrap();
			writeln!(ir, "  ret ptr %p").unwrap();
		}
		TargetMode::Host64Test => {
			writeln!(ir, "  %z = zext i32 %addr to i64").unwrap();
			writeln!(ir, "  %p = getelementptr i8, ptr %mem, i64 %z").unwrap();
			writeln!(ir, "  ret ptr %p").unwrap();
		}
	}
	writeln!(ir, "}}").unwrap();

	// Guest reads and writes are observable even when their values are dead.
	// In particular, MSVC _chkstk uses TEST for its guard-page faults and
	// overwrites the flags immediately. Keep CpuState and locals optimizable.
	// Keep the unaligned byte fallback out of line so the common aligned
	// path stays small on G3/G4. Byte accesses avoid KiEmulateReference traps.
	emit_load_start(ir, mode, 8);
	writeln!(ir, "  %p = call ptr @g_ptr(ptr %mem, i32 %addr)").unwrap();
	writeln!(ir, "  %v = load volatile i8, ptr %p, align 1").unwrap();
	writeln!(ir, "  ret i8 %v").unwrap();
	writeln!(ir, "}}").unwrap();

	writeln!(
		ir,
		"define internal void @g_st8(ptr %mem, i32 %addr, i8 %val) alwaysinline {{"
	)
	.unwrap();
	writeln!(ir, "  %p = call ptr @g_ptr(ptr %mem, i32 %addr)").unwrap();
	writeln!(ir, "  store volatile i8 %val, ptr %p, align 1").unwrap();
	writeln!(ir, "  ret void").unwrap();
	writeln!(ir, "}}").unwrap();

	writeln!(
		ir,
		"define internal i16 @g_ld16_slow(ptr %mem, i32 %addr) noinline cold {{"
	)
	.unwrap();
	writeln!(ir, "  %p = call ptr @g_ptr(ptr %mem, i32 %addr)").unwrap();
	writeln!(ir, "  %vs = load volatile i16, ptr %p, align 1").unwrap();
	writeln!(ir, "  ret i16 %vs").unwrap();
	writeln!(ir, "}}").unwrap();

	emit_load_start(ir, mode, 16);
	writeln!(ir, "  %m = and i32 %addr, 1").unwrap();
	writeln!(ir, "  %al = icmp eq i32 %m, 0").unwrap();
	writeln!(ir, "  br i1 %al, label %fast, label %slow").unwrap();
	writeln!(ir, "fast:").unwrap();
	writeln!(ir, "  %p = call ptr @g_ptr(ptr %mem, i32 %addr)").unwrap();
	writeln!(ir, "  %vf = load volatile i16, ptr %p, align 2").unwrap();
	writeln!(ir, "  ret i16 %vf").unwrap();
	writeln!(ir, "slow:").unwrap();
	writeln!(ir, "  %vs = call i16 @g_ld16_slow(ptr %mem, i32 %addr)").unwrap();
	writeln!(ir, "  ret i16 %vs").unwrap();
	writeln!(ir, "}}").unwrap();

	writeln!(
		ir,
		"define internal void @g_st16_slow(ptr %mem, i32 %addr, i16 %val) noinline cold {{"
	)
	.unwrap();
	writeln!(ir, "  %p = call ptr @g_ptr(ptr %mem, i32 %addr)").unwrap();
	writeln!(ir, "  store volatile i16 %val, ptr %p, align 1").unwrap();
	writeln!(ir, "  ret void").unwrap();
	writeln!(ir, "}}").unwrap();

	writeln!(
		ir,
		"define internal void @g_st16(ptr %mem, i32 %addr, i16 %val) alwaysinline {{"
	)
	.unwrap();
	writeln!(ir, "  %m = and i32 %addr, 1").unwrap();
	writeln!(ir, "  %al = icmp eq i32 %m, 0").unwrap();
	writeln!(ir, "  br i1 %al, label %fast, label %slow").unwrap();
	writeln!(ir, "fast:").unwrap();
	writeln!(ir, "  %p = call ptr @g_ptr(ptr %mem, i32 %addr)").unwrap();
	writeln!(ir, "  store volatile i16 %val, ptr %p, align 2").unwrap();
	writeln!(ir, "  ret void").unwrap();
	writeln!(ir, "slow:").unwrap();
	writeln!(
		ir,
		"  call void @g_st16_slow(ptr %mem, i32 %addr, i16 %val)"
	)
	.unwrap();
	writeln!(ir, "  ret void").unwrap();
	writeln!(ir, "}}").unwrap();

	writeln!(
		ir,
		"define internal i32 @g_ld32_slow(ptr %mem, i32 %addr) noinline cold {{"
	)
	.unwrap();
	writeln!(ir, "  %p = call ptr @g_ptr(ptr %mem, i32 %addr)").unwrap();
	writeln!(ir, "  %vs = load volatile i32, ptr %p, align 1").unwrap();
	writeln!(ir, "  ret i32 %vs").unwrap();
	writeln!(ir, "}}").unwrap();

	emit_load_start(ir, mode, 32);
	writeln!(ir, "  %m = and i32 %addr, 3").unwrap();
	writeln!(ir, "  %al = icmp eq i32 %m, 0").unwrap();
	writeln!(ir, "  br i1 %al, label %fast, label %slow").unwrap();
	writeln!(ir, "fast:").unwrap();
	writeln!(ir, "  %p = call ptr @g_ptr(ptr %mem, i32 %addr)").unwrap();
	writeln!(ir, "  %vf = load volatile i32, ptr %p, align 4").unwrap();
	writeln!(ir, "  ret i32 %vf").unwrap();
	writeln!(ir, "slow:").unwrap();
	writeln!(ir, "  %vs = call i32 @g_ld32_slow(ptr %mem, i32 %addr)").unwrap();
	writeln!(ir, "  ret i32 %vs").unwrap();
	writeln!(ir, "}}").unwrap();

	writeln!(
		ir,
		"define internal void @g_st32_slow(ptr %mem, i32 %addr, i32 %val) noinline cold {{"
	)
	.unwrap();
	writeln!(ir, "  %p = call ptr @g_ptr(ptr %mem, i32 %addr)").unwrap();
	writeln!(ir, "  store volatile i32 %val, ptr %p, align 1").unwrap();
	writeln!(ir, "  ret void").unwrap();
	writeln!(ir, "}}").unwrap();

	writeln!(
		ir,
		"define internal void @g_st32(ptr %mem, i32 %addr, i32 %val) alwaysinline {{"
	)
	.unwrap();
	writeln!(ir, "  %m = and i32 %addr, 3").unwrap();
	writeln!(ir, "  %al = icmp eq i32 %m, 0").unwrap();
	writeln!(ir, "  br i1 %al, label %fast, label %slow").unwrap();
	writeln!(ir, "fast:").unwrap();
	writeln!(ir, "  %p = call ptr @g_ptr(ptr %mem, i32 %addr)").unwrap();
	writeln!(ir, "  store volatile i32 %val, ptr %p, align 4").unwrap();
	writeln!(ir, "  ret void").unwrap();
	writeln!(ir, "slow:").unwrap();
	writeln!(
		ir,
		"  call void @g_st32_slow(ptr %mem, i32 %addr, i32 %val)"
	)
	.unwrap();
	writeln!(ir, "  ret void").unwrap();
	writeln!(ir, "}}").unwrap();

	writeln!(
		ir,
		"define internal i64 @g_ld64_slow(ptr %mem, i32 %addr) noinline cold {{"
	)
	.unwrap();
	writeln!(ir, "  %lo = call i32 @g_ld32(ptr %mem, i32 %addr)").unwrap();
	writeln!(ir, "  %a4 = add i32 %addr, 4").unwrap();
	writeln!(ir, "  %hi = call i32 @g_ld32(ptr %mem, i32 %a4)").unwrap();
	writeln!(ir, "  %lo64 = zext i32 %lo to i64").unwrap();
	writeln!(ir, "  %hi64 = zext i32 %hi to i64").unwrap();
	writeln!(ir, "  %hs = shl i64 %hi64, 32").unwrap();
	writeln!(ir, "  %v = or i64 %lo64, %hs").unwrap();
	writeln!(ir, "  ret i64 %v").unwrap();
	writeln!(ir, "}}").unwrap();

	emit_load_start(ir, mode, 64);
	writeln!(ir, "  %m = and i32 %addr, 7").unwrap();
	writeln!(ir, "  %al = icmp eq i32 %m, 0").unwrap();
	writeln!(ir, "  br i1 %al, label %fast, label %slow").unwrap();
	writeln!(ir, "fast:").unwrap();
	writeln!(ir, "  %p = call ptr @g_ptr(ptr %mem, i32 %addr)").unwrap();
	writeln!(ir, "  %vf = load volatile i64, ptr %p, align 8").unwrap();
	writeln!(ir, "  ret i64 %vf").unwrap();
	writeln!(ir, "slow:").unwrap();
	writeln!(ir, "  %vs = call i64 @g_ld64_slow(ptr %mem, i32 %addr)").unwrap();
	writeln!(ir, "  ret i64 %vs").unwrap();
	writeln!(ir, "}}").unwrap();

	writeln!(
		ir,
		"define internal void @g_st64_slow(ptr %mem, i32 %addr, i64 %val) noinline cold {{"
	)
	.unwrap();
	writeln!(ir, "  %lo = trunc i64 %val to i32").unwrap();
	writeln!(ir, "  %hs = lshr i64 %val, 32").unwrap();
	writeln!(ir, "  %hi = trunc i64 %hs to i32").unwrap();
	writeln!(ir, "  call void @g_st32(ptr %mem, i32 %addr, i32 %lo)").unwrap();
	writeln!(ir, "  %a4 = add i32 %addr, 4").unwrap();
	writeln!(ir, "  call void @g_st32(ptr %mem, i32 %a4, i32 %hi)").unwrap();
	writeln!(ir, "  ret void").unwrap();
	writeln!(ir, "}}").unwrap();

	writeln!(
		ir,
		"define internal void @g_st64(ptr %mem, i32 %addr, i64 %val) alwaysinline {{"
	)
	.unwrap();
	writeln!(ir, "  %m = and i32 %addr, 7").unwrap();
	writeln!(ir, "  %al = icmp eq i32 %m, 0").unwrap();
	writeln!(ir, "  br i1 %al, label %fast, label %slow").unwrap();
	writeln!(ir, "fast:").unwrap();
	writeln!(ir, "  %p = call ptr @g_ptr(ptr %mem, i32 %addr)").unwrap();
	writeln!(ir, "  store volatile i64 %val, ptr %p, align 8").unwrap();
	writeln!(ir, "  ret void").unwrap();
	writeln!(ir, "slow:").unwrap();
	writeln!(
		ir,
		"  call void @g_st64_slow(ptr %mem, i32 %addr, i64 %val)"
	)
	.unwrap();
	writeln!(ir, "  ret void").unwrap();
	writeln!(ir, "}}").unwrap();

	// x86 even-parity of low byte (zero libcalls, trivially dead-eliminated).
	writeln!(ir, "define internal i1 @calc_pf(i8 %v) alwaysinline {{").unwrap();
	writeln!(ir, "  %t1 = lshr i8 %v, 4").unwrap();
	writeln!(ir, "  %x1 = xor i8 %v, %t1").unwrap();
	writeln!(ir, "  %t2 = lshr i8 %x1, 2").unwrap();
	writeln!(ir, "  %x2 = xor i8 %x1, %t2").unwrap();
	writeln!(ir, "  %t3 = lshr i8 %x2, 1").unwrap();
	writeln!(ir, "  %x3 = xor i8 %x2, %t3").unwrap();
	writeln!(ir, "  %odd = trunc i8 %x3 to i1").unwrap();
	writeln!(ir, "  %pf = xor i1 %odd, true").unwrap();
	writeln!(ir, "  ret i1 %pf").unwrap();
	writeln!(ir, "}}").unwrap();
	writeln!(ir).unwrap();
}

struct FuncEmitter<'a> {
	ir: &'a mut String,
	func: &'a CfgFunction,
	known_funcs: &'a BTreeSet<u32>,
	relocs: &'a BTreeSet<u32>,
	relocatable: bool,
	mode: TargetMode,
	sharded: bool,
	tmp: u32,
	lbl: u32,
}

impl<'a> FuncEmitter<'a> {
	fn new(
		ir: &'a mut String,
		func: &'a CfgFunction,
		known_funcs: &'a BTreeSet<u32>,
		relocs: &'a BTreeSet<u32>,
		mode: TargetMode,
		sharded: bool,
	) -> Self {
		Self {
			ir,
			func,
			known_funcs,
			relocs,
			relocatable: !relocs.is_empty(),
			mode,
			sharded,
			tmp: 0,
			lbl: 0,
		}
	}

	/// Materializes a preferred module VA adjusted by `%delta` when
	/// relocatable.
	fn relocate_va(&mut self, pref_va: u32) -> String {
		if !self.relocatable {
			return format!("{pref_va}");
		}
		let v = self.next_tmp();
		writeln!(self.ir, "  {v} = add i32 {pref_va}, %delta").unwrap();
		v
	}

	#[inline]
	fn next_tmp(&mut self) -> String {
		let id = self.tmp;
		self.tmp += 1;
		format!("%t{id}")
	}

	#[inline]
	fn next_lbl(&mut self, prefix: &str) -> String {
		let id = self.lbl;
		self.lbl += 1;
		format!("{prefix}_{id}")
	}

	fn emit_function(&mut self) {
		let linkage = if self.sharded { "" } else { "internal " };
		writeln!(
			self.ir,
			"define {linkage}i32 @fn_{:08x}(ptr noalias %cpu, ptr %mem, i32 %depth, i32 %delta) {{",
			self.func.entry_eip
		)
		.unwrap();
		writeln!(self.ir, "entry:").unwrap();
		for r in 0..8 {
			writeln!(self.ir, "  %r{r} = alloca i32, align 4").unwrap();
		}
		for f in ["cf", "pf", "af", "zf", "sf", "of", "df"] {
			writeln!(self.ir, "  %{f} = alloca i1, align 1").unwrap();
		}
		writeln!(self.ir, "  %efl_rest = alloca i32, align 4").unwrap();
		writeln!(self.ir, "  %fs_base = alloca i32, align 4").unwrap();
		writeln!(self.ir, "  %budget = alloca i32, align 4").unwrap();
		writeln!(
			self.ir,
			"  store i32 {AOT_LOOP_BUDGET}, ptr %budget, align 4"
		)
		.unwrap();

		if self.func.needs_mxcsr_guard {
			let mp = self.cpu_field_ptr(AOT_OFF_MXCSR);
			let mv = self.next_tmp();
			let masked = self.next_tmp();
			let ok = self.next_tmp();
			let cont = self.next_lbl("mxcsr_ok");
			let bail = self.next_lbl("mxcsr_bail");
			writeln!(self.ir, "  {mv} = load i32, ptr {mp}, align 4").unwrap();
			writeln!(self.ir, "  {masked} = and i32 {mv}, 57408").unwrap(); // 0xE040
			writeln!(self.ir, "  {ok} = icmp eq i32 {masked}, 0").unwrap();
			writeln!(self.ir, "  br i1 {ok}, label %{cont}, label %{bail}").unwrap();
			writeln!(self.ir, "{bail}:").unwrap();
			writeln!(self.ir, "  ret i32 {AOT_EXIT_INTERPRET}").unwrap();
			writeln!(self.ir, "{cont}:").unwrap();
		}

		self.emit_load_state();

		if self.func.resume_eips.is_empty()
			|| (self.func.resume_eips.len() == 1
				&& self.func.resume_eips.contains(&self.func.entry_eip))
		{
			writeln!(self.ir, "  br label %bb_{:08x}", self.func.entry_eip).unwrap();
		} else {
			let eip_p = self.cpu_field_ptr(AOT_OFF_EIP);
			let start_raw = self.next_tmp();
			writeln!(self.ir, "  {start_raw} = load i32, ptr {eip_p}, align 4").unwrap();
			let start = if self.relocatable {
				let pref = self.next_tmp();
				writeln!(self.ir, "  {pref} = sub i32 {start_raw}, %delta").unwrap();
				pref
			} else {
				start_raw
			};
			writeln!(
				self.ir,
				"  switch i32 {start}, label %bb_{:08x} [",
				self.func.entry_eip
			)
			.unwrap();
			for &eip in &self.func.resume_eips {
				if eip != self.func.entry_eip {
					writeln!(self.ir, "    i32 {eip}, label %bb_{eip:08x}").unwrap();
				}
			}
			writeln!(self.ir, "  ]").unwrap();
		}

		for bb in self.func.blocks.values() {
			self.emit_block(bb);
		}

		writeln!(self.ir, "}}").unwrap();
		writeln!(self.ir).unwrap();
	}

	fn cpu_field_ptr(&mut self, byte_off: usize) -> String {
		let p = self.next_tmp();
		writeln!(
			self.ir,
			"  {p} = getelementptr i8, ptr %cpu, i32 {byte_off}"
		)
		.unwrap();
		p
	}

	fn emit_load_state(&mut self) {
		for r in 0..8 {
			let p = self.cpu_field_ptr(AOT_OFF_REGS + r * 4);
			let v = self.next_tmp();
			writeln!(self.ir, "  {v} = load i32, ptr {p}, align 4").unwrap();
			writeln!(self.ir, "  store i32 {v}, ptr %r{r}, align 4").unwrap();
		}
		let ep = self.cpu_field_ptr(AOT_OFF_EFLAGS);
		let efl = self.next_tmp();
		writeln!(self.ir, "  {efl} = load i32, ptr {ep}, align 4").unwrap();
		self.emit_unpack_eflags(&efl);
		let fp = self.cpu_field_ptr(AOT_OFF_FS_BASE);
		let fs = self.next_tmp();
		writeln!(self.ir, "  {fs} = load i32, ptr {fp}, align 4").unwrap();
		writeln!(self.ir, "  store i32 {fs}, ptr %fs_base, align 4").unwrap();
	}

	fn emit_unpack_eflags(&mut self, efl: &str) {
		for (name, mask) in [
			("cf", CF),
			("pf", PF),
			("af", AF),
			("zf", ZF),
			("sf", SF),
			("of", OF),
			("df", DF),
		] {
			let m = self.next_tmp();
			let b = self.next_tmp();
			writeln!(self.ir, "  {m} = and i32 {efl}, {mask}").unwrap();
			writeln!(self.ir, "  {b} = icmp ne i32 {m}, 0").unwrap();
			writeln!(self.ir, "  store i1 {b}, ptr %{name}, align 1").unwrap();
		}
		let tracked = CF | PF | AF | ZF | SF | OF | DF;
		let rest = self.next_tmp();
		let rest_res = self.next_tmp();
		writeln!(self.ir, "  {rest} = and i32 {efl}, {}", !tracked).unwrap();
		writeln!(self.ir, "  {rest_res} = or i32 {rest}, {RESERVED1}").unwrap();
		writeln!(self.ir, "  store i32 {rest_res}, ptr %efl_rest, align 4").unwrap();
	}

	fn emit_pack_eflags(&mut self) -> String {
		let mut acc = self.next_tmp();
		writeln!(self.ir, "  {acc} = load i32, ptr %efl_rest, align 4").unwrap();
		for (name, mask) in [
			("cf", CF),
			("pf", PF),
			("af", AF),
			("zf", ZF),
			("sf", SF),
			("of", OF),
			("df", DF),
		] {
			let b = self.next_tmp();
			let bit = self.next_tmp();
			let next = self.next_tmp();
			writeln!(self.ir, "  {b} = load i1, ptr %{name}, align 1").unwrap();
			writeln!(self.ir, "  {bit} = select i1 {b}, i32 {mask}, i32 0").unwrap();
			writeln!(self.ir, "  {next} = or i32 {acc}, {bit}").unwrap();
			acc = next;
		}
		let final_v = self.next_tmp();
		writeln!(self.ir, "  {final_v} = or i32 {acc}, {RESERVED1}").unwrap();
		final_v
	}

	fn emit_store_state(&mut self) {
		for r in 0..8 {
			let v = self.next_tmp();
			let p = self.cpu_field_ptr(AOT_OFF_REGS + r * 4);
			writeln!(self.ir, "  {v} = load i32, ptr %r{r}, align 4").unwrap();
			writeln!(self.ir, "  store i32 {v}, ptr {p}, align 4").unwrap();
		}
		let efl = self.emit_pack_eflags();
		let ep = self.cpu_field_ptr(AOT_OFF_EFLAGS);
		writeln!(self.ir, "  store i32 {efl}, ptr {ep}, align 4").unwrap();
	}

	fn emit_sync_and_ret_const(&mut self, next_eip: u32, reason: u32) {
		self.emit_store_state();
		let rel = self.relocate_va(next_eip);
		let ep = self.cpu_field_ptr(AOT_OFF_EIP);
		writeln!(self.ir, "  store i32 {rel}, ptr {ep}, align 4").unwrap();
		writeln!(self.ir, "  ret i32 {reason}").unwrap();
	}

	fn emit_sync_and_ret_val(&mut self, next_eip: &str, reason: u32) {
		self.emit_store_state();
		let ep = self.cpu_field_ptr(AOT_OFF_EIP);
		writeln!(self.ir, "  store i32 {next_eip}, ptr {ep}, align 4").unwrap();
		writeln!(self.ir, "  ret i32 {reason}").unwrap();
	}

	fn emit_branch_to(&mut self, cur_ip: u32, target_eip: u32) {
		if self.func.blocks.contains_key(&target_eip) {
			if target_eip <= cur_ip {
				// Back-edge: poll local loop budget so `CpuSuspendThread` stays
				// responsive without memory aliasing inside tight loops.
				let b0 = self.next_tmp();
				let b1 = self.next_tmp();
				let expired = self.next_tmp();
				let y_lbl = self.next_lbl("budget_yield");
				writeln!(self.ir, "  {b0} = load i32, ptr %budget, align 4").unwrap();
				writeln!(self.ir, "  {b1} = sub i32 {b0}, 1").unwrap();
				writeln!(self.ir, "  store i32 {b1}, ptr %budget, align 4").unwrap();
				writeln!(self.ir, "  {expired} = icmp eq i32 {b1}, 0").unwrap();
				writeln!(
					self.ir,
					"  br i1 {expired}, label %{y_lbl}, label %bb_{target_eip:08x}"
				)
				.unwrap();
				writeln!(self.ir, "{y_lbl}:").unwrap();
				self.emit_sync_and_ret_const(target_eip, AOT_EXIT_BUDGET);
			} else {
				writeln!(self.ir, "  br label %bb_{target_eip:08x}").unwrap();
			}
		} else {
			self.emit_sync_and_ret_const(target_eip, AOT_EXIT_RETURN);
		}
	}

	fn emit_block(&mut self, bb: &CfgBlock) {
		writeln!(self.ir, "bb_{:08x}:", bb.start_eip).unwrap();
		let mut terminated = false;
		let mut last_ip = bb.start_eip;
		let mut last_next_ip = bb.start_eip;
		for &step in &bb.steps {
			match step {
				CfgStep::Bop { addr, bop_num, .. } => {
					// Pass `bop_addr` in `cpu.eip` so `wx86cpu.dll` handles
					// both `BOP_UNSIMULATE` and `dispatch_bop_fast` uniformly.
					let _ = bop_num == BOP_UNSIMULATE;
					self.emit_sync_and_ret_const(addr, AOT_EXIT_BOP);
					terminated = true;
					break;
				}
				CfgStep::Unsupported { ip, .. } => {
					self.emit_sync_and_ret_const(ip, AOT_EXIT_INTERPRET);
					terminated = true;
					break;
				}
				CfgStep::Insn(ref instr) => {
					last_ip = instr.ip32();
					last_next_ip = instr.next_ip32();
					if self.emit_insn(instr) {
						terminated = true;
						break;
					}
				}
			}
		}
		if !terminated {
			let next = bb.fallthrough.unwrap_or(last_next_ip);
			self.emit_branch_to(last_ip, next);
		}
	}

	// --- Operand helpers ---

	fn load_gpr32(&mut self, idx: usize) -> String {
		let v = self.next_tmp();
		writeln!(self.ir, "  {v} = load i32, ptr %r{idx}, align 4").unwrap();
		v
	}

	fn store_gpr32(&mut self, idx: usize, val: &str) {
		writeln!(self.ir, "  store i32 {val}, ptr %r{idx}, align 4").unwrap();
	}

	fn read_reg(&mut self, reg: Register, w: Width) -> String {
		let idx = reg_base_idx(reg).expect("supported GPR");
		let full = self.load_gpr32(idx);
		match w {
			Width::B32 => full,
			Width::B16 => {
				let t = self.next_tmp();
				writeln!(self.ir, "  {t} = trunc i32 {full} to i16").unwrap();
				t
			}
			Width::B8 => {
				if is_high_byte(reg) {
					let s = self.next_tmp();
					let t = self.next_tmp();
					writeln!(self.ir, "  {s} = lshr i32 {full}, 8").unwrap();
					writeln!(self.ir, "  {t} = trunc i32 {s} to i8").unwrap();
					t
				} else {
					let t = self.next_tmp();
					writeln!(self.ir, "  {t} = trunc i32 {full} to i8").unwrap();
					t
				}
			}
		}
	}

	fn write_reg(&mut self, reg: Register, w: Width, val: &str) {
		let idx = reg_base_idx(reg).expect("supported GPR");
		match w {
			Width::B32 => self.store_gpr32(idx, val),
			Width::B16 => {
				let old = self.load_gpr32(idx);
				let hi = self.next_tmp();
				let z = self.next_tmp();
				let merged = self.next_tmp();
				writeln!(self.ir, "  {hi} = and i32 {old}, -65536").unwrap(); // 0xFFFF0000
				writeln!(self.ir, "  {z} = zext i16 {val} to i32").unwrap();
				writeln!(self.ir, "  {merged} = or i32 {hi}, {z}").unwrap();
				self.store_gpr32(idx, &merged);
			}
			Width::B8 => {
				let old = self.load_gpr32(idx);
				let z = self.next_tmp();
				writeln!(self.ir, "  {z} = zext i8 {val} to i32").unwrap();
				if is_high_byte(reg) {
					let cleared = self.next_tmp();
					let shifted = self.next_tmp();
					let merged = self.next_tmp();
					writeln!(self.ir, "  {cleared} = and i32 {old}, -65281").unwrap(); // ~0xFF00
					writeln!(self.ir, "  {shifted} = shl i32 {z}, 8").unwrap();
					writeln!(self.ir, "  {merged} = or i32 {cleared}, {shifted}").unwrap();
					self.store_gpr32(idx, &merged);
				} else {
					let cleared = self.next_tmp();
					let merged = self.next_tmp();
					writeln!(self.ir, "  {cleared} = and i32 {old}, -256").unwrap(); // ~0xFF
					writeln!(self.ir, "  {merged} = or i32 {cleared}, {z}").unwrap();
					self.store_gpr32(idx, &merged);
				}
			}
		}
	}

	fn compute_ea(&mut self, instr: &Instruction) -> String {
		let mut acc: Option<String> = None;
		let base = instr.memory_base();
		if base != Register::None {
			acc = Some(self.load_gpr32(reg_base_idx(base).unwrap()));
		}
		let index = instr.memory_index();
		if index != Register::None {
			let mut iv = self.load_gpr32(reg_base_idx(index).unwrap());
			let scale = instr.memory_index_scale();
			if scale > 1 {
				let sh = scale.trailing_zeros();
				let s = self.next_tmp();
				writeln!(self.ir, "  {s} = shl i32 {iv}, {sh}").unwrap();
				iv = s;
			}
			acc = Some(match acc {
				Some(a) => {
					let sum = self.next_tmp();
					writeln!(self.ir, "  {sum} = add i32 {a}, {iv}").unwrap();
					sum
				}
				None => iv,
			});
		}
		let disp = instr.memory_displacement32();
		let disp_reloc = self.relocatable && has_disp_reloc(instr, self.relocs);
		if disp != 0 || disp_reloc || acc.is_none() {
			let disp_val = if disp_reloc {
				let d = self.next_tmp();
				writeln!(self.ir, "  {d} = add i32 {disp}, %delta").unwrap();
				d
			} else {
				format!("{disp}")
			};
			acc = Some(match acc {
				Some(a) => {
					let sum = self.next_tmp();
					writeln!(self.ir, "  {sum} = add i32 {a}, {disp_val}").unwrap();
					sum
				}
				None => disp_val,
			});
		}
		let mut addr = acc.unwrap();
		if instr.segment_prefix() == Register::FS {
			let fs = self.next_tmp();
			let sum = self.next_tmp();
			writeln!(self.ir, "  {fs} = load i32, ptr %fs_base, align 4").unwrap();
			writeln!(self.ir, "  {sum} = add i32 {addr}, {fs}").unwrap();
			addr = sum;
		}
		addr
	}

	fn load_mem(&mut self, addr: &str, w: Width) -> String {
		let v = self.next_tmp();
		let (ty, helper) = match w {
			Width::B8 => ("i8", "@g_ld8"),
			Width::B16 => ("i16", "@g_ld16"),
			Width::B32 => ("i32", "@g_ld32"),
		};
		writeln!(self.ir, "  {v} = call {ty} {helper}(ptr %mem, i32 {addr})").unwrap();
		v
	}

	fn store_mem(&mut self, addr: &str, w: Width, val: &str) {
		let (ty, helper) = match w {
			Width::B8 => ("i8", "@g_st8"),
			Width::B16 => ("i16", "@g_st16"),
			Width::B32 => ("i32", "@g_st32"),
		};
		writeln!(
			self.ir,
			"  call void {helper}(ptr %mem, i32 {addr}, {ty} {val})"
		)
		.unwrap();
	}

	fn read_op(&mut self, instr: &Instruction, idx: u32, w: Width) -> String {
		match instr.op_kind(idx) {
			OpKind::Register => self.read_reg(instr.op_register(idx), w),
			OpKind::Memory => {
				let addr = self.compute_ea(instr);
				self.load_mem(&addr, w)
			}
			OpKind::Immediate8 => format!("{}", instr.immediate8()),
			OpKind::Immediate8_2nd => format!("{}", instr.immediate8_2nd()),
			OpKind::Immediate16 => format!("{}", instr.immediate16()),
			OpKind::Immediate32 => {
				let imm = instr.immediate32();
				if self.relocatable && has_imm32_reloc(instr, self.relocs) {
					let v = self.next_tmp();
					writeln!(self.ir, "  {v} = add i32 {imm}, %delta").unwrap();
					v
				} else {
					format!("{imm}")
				}
			}
			OpKind::Immediate8to16 => format!("{}", instr.immediate8to16() as u16),
			OpKind::Immediate8to32 => format!("{}", instr.immediate8to32() as u32),
			_ => format!("{}", (instr.immediate(idx) as u32) & w.mask()),
		}
	}

	fn write_op(&mut self, instr: &Instruction, idx: u32, w: Width, val: &str) {
		match instr.op_kind(idx) {
			OpKind::Register => self.write_reg(instr.op_register(idx), w, val),
			OpKind::Memory => {
				let addr = self.compute_ea(instr);
				self.store_mem(&addr, w, val);
			}
			_ => unreachable!(),
		}
	}

	fn push32(&mut self, val: &str) {
		let esp = self.load_gpr32(REG_ESP);
		let new_esp = self.next_tmp();
		writeln!(self.ir, "  {new_esp} = sub i32 {esp}, 4").unwrap();
		self.store_mem(&new_esp, Width::B32, val);
		self.store_gpr32(REG_ESP, &new_esp);
	}

	fn pop32(&mut self) -> String {
		let esp = self.load_gpr32(REG_ESP);
		let val = self.load_mem(&esp, Width::B32);
		let new_esp = self.next_tmp();
		writeln!(self.ir, "  {new_esp} = add i32 {esp}, 4").unwrap();
		self.store_gpr32(REG_ESP, &new_esp);
		val
	}

	// --- Flag helpers ---

	fn set_szp(&mut self, w: Width, res: &str) {
		let ty = ir_ty(w);
		let z = self.next_tmp();
		let s = self.next_tmp();
		writeln!(self.ir, "  {z} = icmp eq {ty} {res}, 0").unwrap();
		writeln!(self.ir, "  {s} = icmp slt {ty} {res}, 0").unwrap();
		let lo8 = if w == Width::B8 {
			String::from(res)
		} else {
			let t = self.next_tmp();
			writeln!(self.ir, "  {t} = trunc {ty} {res} to i8").unwrap();
			t
		};
		let p = self.next_tmp();
		writeln!(self.ir, "  {p} = call i1 @calc_pf(i8 {lo8})").unwrap();
		writeln!(self.ir, "  store i1 {z}, ptr %zf, align 1").unwrap();
		writeln!(self.ir, "  store i1 {s}, ptr %sf, align 1").unwrap();
		writeln!(self.ir, "  store i1 {p}, ptr %pf, align 1").unwrap();
	}

	fn set_af(&mut self, w: Width, a: &str, b: &str, res: &str) {
		let ty = ir_ty(w);
		let x1 = self.next_tmp();
		let x2 = self.next_tmp();
		let m = self.next_tmp();
		let af = self.next_tmp();
		writeln!(self.ir, "  {x1} = xor {ty} {a}, {b}").unwrap();
		writeln!(self.ir, "  {x2} = xor {ty} {x1}, {res}").unwrap();
		writeln!(self.ir, "  {m} = and {ty} {x2}, 16").unwrap();
		writeln!(self.ir, "  {af} = icmp ne {ty} {m}, 0").unwrap();
		writeln!(self.ir, "  store i1 {af}, ptr %af, align 1").unwrap();
	}

	fn emit_add_flags(&mut self, w: Width, a: &str, b: &str, preserve_cf: bool) -> String {
		let ty = ir_ty(w);
		let bits = w.bits();
		let ov_pair = self.next_tmp();
		let res = self.next_tmp();
		let of = self.next_tmp();
		writeln!(
			self.ir,
			"  {ov_pair} = call {{ {ty}, i1 }} @llvm.sadd.with.overflow.i{bits}({ty} {a}, {ty} \
			 {b})"
		)
		.unwrap();
		writeln!(
			self.ir,
			"  {res} = extractvalue {{ {ty}, i1 }} {ov_pair}, 0"
		)
		.unwrap();
		writeln!(self.ir, "  {of} = extractvalue {{ {ty}, i1 }} {ov_pair}, 1").unwrap();
		writeln!(self.ir, "  store i1 {of}, ptr %of, align 1").unwrap();
		if !preserve_cf {
			let cf = self.next_tmp();
			writeln!(self.ir, "  {cf} = icmp ult {ty} {res}, {a}").unwrap();
			writeln!(self.ir, "  store i1 {cf}, ptr %cf, align 1").unwrap();
		}
		self.set_szp(w, &res);
		self.set_af(w, a, b, &res);
		res
	}

	/// Algebraic SUB/CMP flag emission: expresses `OF = (a <s b) ^ (res <s 0)`,
	/// `CF = (a <u b)`, `ZF = (a == b)` so LLVM `InstCombine` and `SCEV` fold
	/// `CMP + Jcc` into single PPC compares and recognize loop induction
	/// bounds.
	fn emit_sub_flags(&mut self, w: Width, a: &str, b: &str, preserve_cf: bool) -> String {
		let ty = ir_ty(w);
		let res = self.next_tmp();
		let z = self.next_tmp();
		let s = self.next_tmp();
		let slt = self.next_tmp();
		let of = self.next_tmp();
		writeln!(self.ir, "  {res} = sub {ty} {a}, {b}").unwrap();
		writeln!(self.ir, "  {z} = icmp eq {ty} {a}, {b}").unwrap();
		writeln!(self.ir, "  {s} = icmp slt {ty} {res}, 0").unwrap();
		writeln!(self.ir, "  {slt} = icmp slt {ty} {a}, {b}").unwrap();
		writeln!(self.ir, "  {of} = xor i1 {slt}, {s}").unwrap();
		writeln!(self.ir, "  store i1 {z}, ptr %zf, align 1").unwrap();
		writeln!(self.ir, "  store i1 {s}, ptr %sf, align 1").unwrap();
		writeln!(self.ir, "  store i1 {of}, ptr %of, align 1").unwrap();
		if !preserve_cf {
			let cf = self.next_tmp();
			writeln!(self.ir, "  {cf} = icmp ult {ty} {a}, {b}").unwrap();
			writeln!(self.ir, "  store i1 {cf}, ptr %cf, align 1").unwrap();
		}
		let lo8 = if w == Width::B8 {
			res.clone()
		} else {
			let t = self.next_tmp();
			writeln!(self.ir, "  {t} = trunc {ty} {res} to i8").unwrap();
			t
		};
		let p = self.next_tmp();
		writeln!(self.ir, "  {p} = call i1 @calc_pf(i8 {lo8})").unwrap();
		writeln!(self.ir, "  store i1 {p}, ptr %pf, align 1").unwrap();
		self.set_af(w, a, b, &res);
		res
	}

	fn emit_adc_flags(&mut self, w: Width, a: &str, b: &str) -> String {
		let ty = ir_ty(w);
		let bits = w.bits();
		let az = self.next_tmp();
		let bz = self.next_tmp();
		let cf0 = self.next_tmp();
		let cin = self.next_tmp();
		let s1 = self.next_tmp();
		let s2 = self.next_tmp();
		let res = self.next_tmp();
		let cshift = self.next_tmp();
		let cf = self.next_tmp();
		writeln!(self.ir, "  {az} = zext {ty} {a} to i64").unwrap();
		writeln!(self.ir, "  {bz} = zext {ty} {b} to i64").unwrap();
		writeln!(self.ir, "  {cf0} = load i1, ptr %cf, align 1").unwrap();
		writeln!(self.ir, "  {cin} = zext i1 {cf0} to i64").unwrap();
		writeln!(self.ir, "  {s1} = add i64 {az}, {bz}").unwrap();
		writeln!(self.ir, "  {s2} = add i64 {s1}, {cin}").unwrap();
		writeln!(self.ir, "  {res} = trunc i64 {s2} to {ty}").unwrap();
		writeln!(self.ir, "  {cshift} = lshr i64 {s2}, {bits}").unwrap();
		writeln!(self.ir, "  {cf} = icmp ne i64 {cshift}, 0").unwrap();
		// OF = (~(a ^ b) & (a ^ res)) < 0
		let ab = self.next_tmp();
		let nab = self.next_tmp();
		let ar = self.next_tmp();
		let ov_bits = self.next_tmp();
		let of = self.next_tmp();
		writeln!(self.ir, "  {ab} = xor {ty} {a}, {b}").unwrap();
		writeln!(self.ir, "  {nab} = xor {ty} {ab}, -1").unwrap();
		writeln!(self.ir, "  {ar} = xor {ty} {a}, {res}").unwrap();
		writeln!(self.ir, "  {ov_bits} = and {ty} {nab}, {ar}").unwrap();
		writeln!(self.ir, "  {of} = icmp slt {ty} {ov_bits}, 0").unwrap();
		writeln!(self.ir, "  store i1 {cf}, ptr %cf, align 1").unwrap();
		writeln!(self.ir, "  store i1 {of}, ptr %of, align 1").unwrap();
		self.set_szp(w, &res);
		self.set_af(w, a, b, &res);
		res
	}

	fn emit_sbb_flags(&mut self, w: Width, a: &str, b: &str) -> String {
		let ty = ir_ty(w);
		let bits = w.bits();
		let az = self.next_tmp();
		let bz = self.next_tmp();
		let cf0 = self.next_tmp();
		let bin = self.next_tmp();
		let d1 = self.next_tmp();
		let d2 = self.next_tmp();
		let res = self.next_tmp();
		let bshift = self.next_tmp();
		let cf = self.next_tmp();
		writeln!(self.ir, "  {az} = zext {ty} {a} to i64").unwrap();
		writeln!(self.ir, "  {bz} = zext {ty} {b} to i64").unwrap();
		writeln!(self.ir, "  {cf0} = load i1, ptr %cf, align 1").unwrap();
		writeln!(self.ir, "  {bin} = zext i1 {cf0} to i64").unwrap();
		writeln!(self.ir, "  {d1} = sub i64 {az}, {bz}").unwrap();
		writeln!(self.ir, "  {d2} = sub i64 {d1}, {bin}").unwrap();
		writeln!(self.ir, "  {res} = trunc i64 {d2} to {ty}").unwrap();
		writeln!(self.ir, "  {bshift} = lshr i64 {d2}, {bits}").unwrap();
		writeln!(self.ir, "  {cf} = icmp ne i64 {bshift}, 0").unwrap();
		// OF = ((a ^ b) & (a ^ res)) < 0
		let ab = self.next_tmp();
		let ar = self.next_tmp();
		let ov_bits = self.next_tmp();
		let of = self.next_tmp();
		writeln!(self.ir, "  {ab} = xor {ty} {a}, {b}").unwrap();
		writeln!(self.ir, "  {ar} = xor {ty} {a}, {res}").unwrap();
		writeln!(self.ir, "  {ov_bits} = and {ty} {ab}, {ar}").unwrap();
		writeln!(self.ir, "  {of} = icmp slt {ty} {ov_bits}, 0").unwrap();
		writeln!(self.ir, "  store i1 {cf}, ptr %cf, align 1").unwrap();
		writeln!(self.ir, "  store i1 {of}, ptr %of, align 1").unwrap();
		self.set_szp(w, &res);
		self.set_af(w, a, b, &res);
		res
	}

	fn set_logic_flags(&mut self, w: Width, res: &str) {
		writeln!(self.ir, "  store i1 false, ptr %cf, align 1").unwrap();
		writeln!(self.ir, "  store i1 false, ptr %of, align 1").unwrap();
		writeln!(self.ir, "  store i1 false, ptr %af, align 1").unwrap();
		self.set_szp(w, res);
	}

	fn eval_cc(&mut self, cc: u8) -> String {
		match cc {
			0 => self.load_flag("of"),
			1 => self.not_flag("of"),
			2 => self.load_flag("cf"),
			3 => self.not_flag("cf"),
			4 => self.load_flag("zf"),
			5 => self.not_flag("zf"),
			6 => {
				let c = self.load_flag("cf");
				let z = self.load_flag("zf");
				let o = self.next_tmp();
				writeln!(self.ir, "  {o} = or i1 {c}, {z}").unwrap();
				o
			}
			7 => {
				let c = self.load_flag("cf");
				let z = self.load_flag("zf");
				let o = self.next_tmp();
				let n = self.next_tmp();
				writeln!(self.ir, "  {o} = or i1 {c}, {z}").unwrap();
				writeln!(self.ir, "  {n} = xor i1 {o}, true").unwrap();
				n
			}
			8 => self.load_flag("sf"),
			9 => self.not_flag("sf"),
			10 => self.load_flag("pf"),
			11 => self.not_flag("pf"),
			12 => {
				let s = self.load_flag("sf");
				let o = self.load_flag("of");
				let x = self.next_tmp();
				writeln!(self.ir, "  {x} = xor i1 {s}, {o}").unwrap();
				x
			}
			13 => {
				let s = self.load_flag("sf");
				let o = self.load_flag("of");
				let x = self.next_tmp();
				writeln!(self.ir, "  {x} = icmp eq i1 {s}, {o}").unwrap();
				x
			}
			14 => {
				let s = self.load_flag("sf");
				let o = self.load_flag("of");
				let z = self.load_flag("zf");
				let x = self.next_tmp();
				let r = self.next_tmp();
				writeln!(self.ir, "  {x} = xor i1 {s}, {o}").unwrap();
				writeln!(self.ir, "  {r} = or i1 {z}, {x}").unwrap();
				r
			}
			15 => {
				let s = self.load_flag("sf");
				let o = self.load_flag("of");
				let z = self.load_flag("zf");
				let x = self.next_tmp();
				let r = self.next_tmp();
				let n = self.next_tmp();
				writeln!(self.ir, "  {x} = xor i1 {s}, {o}").unwrap();
				writeln!(self.ir, "  {r} = or i1 {z}, {x}").unwrap();
				writeln!(self.ir, "  {n} = xor i1 {r}, true").unwrap();
				n
			}
			_ => unreachable!(),
		}
	}

	fn load_flag(&mut self, name: &str) -> String {
		let v = self.next_tmp();
		writeln!(self.ir, "  {v} = load i1, ptr %{name}, align 1").unwrap();
		v
	}

	fn not_flag(&mut self, name: &str) -> String {
		let v = self.load_flag(name);
		let n = self.next_tmp();
		writeln!(self.ir, "  {n} = xor i1 {v}, true").unwrap();
		n
	}

	// --- XMM helpers ---

	fn xmm_ptr(&mut self, reg: Register, lane_byte_off: usize) -> String {
		let idx = xmm_index(reg);
		self.cpu_field_ptr(AOT_OFF_XMM + idx * 16 + lane_byte_off)
	}

	fn load_f32_op(&mut self, instr: &Instruction, idx: u32) -> String {
		if instr.op_kind(idx) == OpKind::Memory {
			let addr = self.compute_ea(instr);
			let bits = self.load_mem(&addr, Width::B32);
			let f = self.next_tmp();
			writeln!(self.ir, "  {f} = bitcast i32 {bits} to float").unwrap();
			f
		} else {
			let p = self.xmm_ptr(instr.op_register(idx), 0);
			let f = self.next_tmp();
			writeln!(self.ir, "  {f} = load float, ptr {p}, align 4").unwrap();
			f
		}
	}

	fn load_f64_op(&mut self, instr: &Instruction, idx: u32) -> String {
		if instr.op_kind(idx) == OpKind::Memory {
			let addr = self.compute_ea(instr);
			let bits = self.next_tmp();
			let f = self.next_tmp();
			writeln!(self.ir, "  {bits} = call i64 @g_ld64(ptr %mem, i32 {addr})").unwrap();
			writeln!(self.ir, "  {f} = bitcast i64 {bits} to double").unwrap();
			f
		} else {
			let p = self.xmm_ptr(instr.op_register(idx), 0);
			let f = self.next_tmp();
			writeln!(self.ir, "  {f} = load double, ptr {p}, align 8").unwrap();
			f
		}
	}

	// --- Instruction lifting ---

	/// Returns `true` if the LLVM basic block was terminated.
	fn emit_insn(&mut self, instr: &Instruction) -> bool {
		let m = instr.mnemonic();
		let ip = instr.ip32();
		let next_eip = instr.next_ip32();

		if instr.has_rep_prefix() || instr.has_repne_prefix() {
			self.emit_rep_string(instr);
			return false;
		}
		if instr.has_lock_prefix() || matches!(m, Mnemonic::Xadd | Mnemonic::Cmpxchg) {
			self.emit_atomic32(instr);
			return false;
		}

		match m {
			Mnemonic::Nop => false,

			Mnemonic::Mov => {
				let w = op_width(instr, 0);
				let v = self.read_op(instr, 1, w);
				self.write_op(instr, 0, w, &v);
				// Keep `CpuState` (ESP/EBP/regs) synced whenever an x86 SEH
				// frame is installed/removed via `FS:[0]` so exceptions unwind
				// safely even inside lifted VC6 C++ functions.
				if instr.segment_prefix() == Register::FS && instr.op0_kind() == OpKind::Memory {
					self.emit_store_state();
				}
				false
			}
			Mnemonic::Movzx => {
				let dw = op_width(instr, 0);
				let sw = op_width(instr, 1);
				let v = self.read_op(instr, 1, sw);
				let res = if dw == sw {
					v
				} else {
					let t = self.next_tmp();
					writeln!(self.ir, "  {t} = zext {} {v} to {}", ir_ty(sw), ir_ty(dw)).unwrap();
					t
				};
				self.write_op(instr, 0, dw, &res);
				false
			}
			Mnemonic::Movsx => {
				let dw = op_width(instr, 0);
				let sw = op_width(instr, 1);
				let v = self.read_op(instr, 1, sw);
				let res = if dw == sw {
					v
				} else {
					let t = self.next_tmp();
					writeln!(self.ir, "  {t} = sext {} {v} to {}", ir_ty(sw), ir_ty(dw)).unwrap();
					t
				};
				self.write_op(instr, 0, dw, &res);
				false
			}
			Mnemonic::Lea => {
				let dw = op_width(instr, 0);
				// LEA ignores segment prefixes.
				let mut acc: Option<String> = None;
				let base = instr.memory_base();
				if base != Register::None {
					acc = Some(self.load_gpr32(reg_base_idx(base).unwrap()));
				}
				let index = instr.memory_index();
				if index != Register::None {
					let mut iv = self.load_gpr32(reg_base_idx(index).unwrap());
					let scale = instr.memory_index_scale();
					if scale > 1 {
						let s = self.next_tmp();
						writeln!(self.ir, "  {s} = shl i32 {iv}, {}", scale.trailing_zeros())
							.unwrap();
						iv = s;
					}
					acc = Some(match acc {
						Some(a) => {
							let sum = self.next_tmp();
							writeln!(self.ir, "  {sum} = add i32 {a}, {iv}").unwrap();
							sum
						}
						None => iv,
					});
				}
				let disp = instr.memory_displacement32();
				let disp_reloc = self.relocatable && has_disp_reloc(instr, self.relocs);
				let addr = match acc {
					Some(a) if disp != 0 || disp_reloc => {
						let disp_val = if disp_reloc {
							let d = self.next_tmp();
							writeln!(self.ir, "  {d} = add i32 {disp}, %delta").unwrap();
							d
						} else {
							format!("{disp}")
						};
						let sum = self.next_tmp();
						writeln!(self.ir, "  {sum} = add i32 {a}, {disp_val}").unwrap();
						sum
					}
					Some(a) => a,
					None => {
						if disp_reloc {
							let d = self.next_tmp();
							writeln!(self.ir, "  {d} = add i32 {disp}, %delta").unwrap();
							d
						} else {
							format!("{disp}")
						}
					}
				};
				let val = match dw {
					Width::B32 => addr,
					Width::B16 => {
						let t = self.next_tmp();
						writeln!(self.ir, "  {t} = trunc i32 {addr} to i16").unwrap();
						t
					}
					Width::B8 => {
						let t = self.next_tmp();
						writeln!(self.ir, "  {t} = trunc i32 {addr} to i8").unwrap();
						t
					}
				};
				self.write_op(instr, 0, dw, &val);
				false
			}
			Mnemonic::Xchg => {
				let w = op_width(instr, 0);
				// A memory XCHG is locked even without an explicit F0 prefix.
				if w == Width::B32
					&& (instr.op0_kind() == OpKind::Memory || instr.op1_kind() == OpKind::Memory)
				{
					self.emit_atomic32(instr);
				} else if instr.op0_kind() == OpKind::Memory {
					let addr = self.compute_ea(instr);
					let a = self.load_mem(&addr, w);
					let b = self.read_reg(instr.op1_register(), w);
					self.store_mem(&addr, w, &b);
					self.write_reg(instr.op1_register(), w, &a);
				} else if instr.op1_kind() == OpKind::Memory {
					let addr = self.compute_ea(instr);
					let a = self.read_reg(instr.op0_register(), w);
					let b = self.load_mem(&addr, w);
					self.store_mem(&addr, w, &a);
					self.write_reg(instr.op0_register(), w, &b);
				} else {
					let a = self.read_reg(instr.op0_register(), w);
					let b = self.read_reg(instr.op1_register(), w);
					self.write_reg(instr.op0_register(), w, &b);
					self.write_reg(instr.op1_register(), w, &a);
				}
				false
			}
			Mnemonic::Bswap => {
				let v = self.read_reg(instr.op0_register(), Width::B32);
				let r = self.next_tmp();
				writeln!(self.ir, "  {r} = call i32 @llvm.bswap.i32(i32 {v})").unwrap();
				self.write_reg(instr.op0_register(), Width::B32, &r);
				false
			}
			Mnemonic::Cbw => {
				let al = self.read_reg(Register::AL, Width::B8);
				let ax = self.next_tmp();
				writeln!(self.ir, "  {ax} = sext i8 {al} to i16").unwrap();
				self.write_reg(Register::AX, Width::B16, &ax);
				false
			}
			Mnemonic::Cwde => {
				let ax = self.read_reg(Register::AX, Width::B16);
				let eax = self.next_tmp();
				writeln!(self.ir, "  {eax} = sext i16 {ax} to i32").unwrap();
				self.store_gpr32(REG_EAX, &eax);
				false
			}
			Mnemonic::Cwd => {
				let ax = self.read_reg(Register::AX, Width::B16);
				let dx = self.next_tmp();
				writeln!(self.ir, "  {dx} = ashr i16 {ax}, 15").unwrap();
				self.write_reg(Register::DX, Width::B16, &dx);
				false
			}
			Mnemonic::Cdq => {
				let eax = self.load_gpr32(REG_EAX);
				let edx = self.next_tmp();
				writeln!(self.ir, "  {edx} = ashr i32 {eax}, 31").unwrap();
				self.store_gpr32(REG_EDX, &edx);
				false
			}

			// Stack ops
			Mnemonic::Push => {
				let v = self.read_op(instr, 0, Width::B32);
				self.push32(&v);
				false
			}
			Mnemonic::Pop => {
				let v = self.pop32();
				self.write_op(instr, 0, Width::B32, &v);
				false
			}
			Mnemonic::Leave => {
				let ebp = self.load_gpr32(REG_EBP);
				self.store_gpr32(REG_ESP, &ebp);
				let old_ebp = self.pop32();
				self.store_gpr32(REG_EBP, &old_ebp);
				false
			}
			Mnemonic::Pushad => {
				let esp = self.load_gpr32(REG_ESP);
				let vals: Vec<String> = (0..8)
					.map(|r| {
						if r == REG_ESP {
							esp.clone()
						} else {
							self.load_gpr32(r)
						}
					})
					.collect();
				for v in &vals {
					self.push32(v);
				}
				false
			}
			Mnemonic::Popad => {
				let edi = self.pop32();
				let esi = self.pop32();
				let ebp = self.pop32();
				let _skip_esp = self.pop32();
				let ebx = self.pop32();
				let edx = self.pop32();
				let ecx = self.pop32();
				let eax = self.pop32();
				self.store_gpr32(REG_EDI, &edi);
				self.store_gpr32(REG_ESI, &esi);
				self.store_gpr32(REG_EBP, &ebp);
				self.store_gpr32(REG_EBX, &ebx);
				self.store_gpr32(REG_EDX, &edx);
				self.store_gpr32(REG_ECX, &ecx);
				self.store_gpr32(REG_EAX, &eax);
				false
			}
			Mnemonic::Pushfd => {
				let efl = self.emit_pack_eflags();
				let masked = self.next_tmp();
				writeln!(self.ir, "  {masked} = and i32 {efl}, {}", !0x0003_0000u32).unwrap();
				self.push32(&masked);
				false
			}
			Mnemonic::Popfd => {
				let popped = self.pop32();
				let old = self.emit_pack_eflags();
				let keep = self.next_tmp();
				let take = self.next_tmp();
				let merged = self.next_tmp();
				writeln!(self.ir, "  {keep} = and i32 {old}, {}", !USER_WRITABLE_MASK).unwrap();
				writeln!(self.ir, "  {take} = and i32 {popped}, {USER_WRITABLE_MASK}").unwrap();
				writeln!(self.ir, "  {merged} = or i32 {keep}, {take}").unwrap();
				self.emit_unpack_eflags(&merged);
				if self.mode == TargetMode::WowPpc {
					// Single-step the next instruction in the interpreter, even
					// when POPFD runs inside a nested AOT call.
					let tf = self.next_tmp();
					let trap = self.next_tmp();
					let bail = self.next_lbl("popfd_trap");
					let cont = self.next_lbl("popfd_cont");
					writeln!(self.ir, "  {tf} = and i32 {merged}, {TF}").unwrap();
					writeln!(self.ir, "  {trap} = icmp ne i32 {tf}, 0").unwrap();
					writeln!(self.ir, "  br i1 {trap}, label %{bail}, label %{cont}").unwrap();
					writeln!(self.ir, "{bail}:").unwrap();
					self.emit_sync_and_ret_const(next_eip, AOT_EXIT_BUDGET);
					writeln!(self.ir, "{cont}:").unwrap();
				}
				false
			}

			// ALU binary ops
			Mnemonic::Add => {
				let w = op_width(instr, 0);
				if instr.op0_kind() == OpKind::Memory {
					let addr = self.compute_ea(instr);
					let a = self.load_mem(&addr, w);
					let b = self.read_op(instr, 1, w);
					let r = self.emit_add_flags(w, &a, &b, false);
					self.store_mem(&addr, w, &r);
				} else {
					let a = self.read_op(instr, 0, w);
					let b = self.read_op(instr, 1, w);
					let r = self.emit_add_flags(w, &a, &b, false);
					self.write_op(instr, 0, w, &r);
				}
				false
			}
			Mnemonic::Adc => {
				let w = op_width(instr, 0);
				if instr.op0_kind() == OpKind::Memory {
					let addr = self.compute_ea(instr);
					let a = self.load_mem(&addr, w);
					let b = self.read_op(instr, 1, w);
					let r = self.emit_adc_flags(w, &a, &b);
					self.store_mem(&addr, w, &r);
				} else {
					let a = self.read_op(instr, 0, w);
					let b = self.read_op(instr, 1, w);
					let r = self.emit_adc_flags(w, &a, &b);
					self.write_op(instr, 0, w, &r);
				}
				false
			}
			Mnemonic::Sub => {
				let w = op_width(instr, 0);
				if instr.op0_kind() == OpKind::Memory {
					let addr = self.compute_ea(instr);
					let a = self.load_mem(&addr, w);
					let b = self.read_op(instr, 1, w);
					let r = self.emit_sub_flags(w, &a, &b, false);
					self.store_mem(&addr, w, &r);
				} else {
					let a = self.read_op(instr, 0, w);
					let b = self.read_op(instr, 1, w);
					let r = self.emit_sub_flags(w, &a, &b, false);
					self.write_op(instr, 0, w, &r);
				}
				false
			}
			Mnemonic::Sbb => {
				let w = op_width(instr, 0);
				if instr.op0_kind() == OpKind::Memory {
					let addr = self.compute_ea(instr);
					let a = self.load_mem(&addr, w);
					let b = self.read_op(instr, 1, w);
					let r = self.emit_sbb_flags(w, &a, &b);
					self.store_mem(&addr, w, &r);
				} else {
					let a = self.read_op(instr, 0, w);
					let b = self.read_op(instr, 1, w);
					let r = self.emit_sbb_flags(w, &a, &b);
					self.write_op(instr, 0, w, &r);
				}
				false
			}
			Mnemonic::Cmp => {
				let w = op_width(instr, 0);
				let a = self.read_op(instr, 0, w);
				let b = self.read_op(instr, 1, w);
				let _ = self.emit_sub_flags(w, &a, &b, false);
				false
			}
			Mnemonic::Inc => {
				let w = op_width(instr, 0);
				if instr.op0_kind() == OpKind::Memory {
					let addr = self.compute_ea(instr);
					let a = self.load_mem(&addr, w);
					let r = self.emit_add_flags(w, &a, "1", true);
					self.store_mem(&addr, w, &r);
				} else {
					let a = self.read_op(instr, 0, w);
					let r = self.emit_add_flags(w, &a, "1", true);
					self.write_op(instr, 0, w, &r);
				}
				false
			}
			Mnemonic::Dec => {
				let w = op_width(instr, 0);
				if instr.op0_kind() == OpKind::Memory {
					let addr = self.compute_ea(instr);
					let a = self.load_mem(&addr, w);
					let r = self.emit_sub_flags(w, &a, "1", true);
					self.store_mem(&addr, w, &r);
				} else {
					let a = self.read_op(instr, 0, w);
					let r = self.emit_sub_flags(w, &a, "1", true);
					self.write_op(instr, 0, w, &r);
				}
				false
			}
			Mnemonic::Neg => {
				let w = op_width(instr, 0);
				if instr.op0_kind() == OpKind::Memory {
					let addr = self.compute_ea(instr);
					let a = self.load_mem(&addr, w);
					let r = self.emit_sub_flags(w, "0", &a, false);
					self.store_mem(&addr, w, &r);
				} else {
					let a = self.read_op(instr, 0, w);
					let r = self.emit_sub_flags(w, "0", &a, false);
					self.write_op(instr, 0, w, &r);
				}
				false
			}
			Mnemonic::And | Mnemonic::Or | Mnemonic::Xor => {
				let w = op_width(instr, 0);
				let ty = ir_ty(w);
				let op_name = match m {
					Mnemonic::And => "and",
					Mnemonic::Or => "or",
					Mnemonic::Xor => "xor",
					_ => unreachable!(),
				};
				if instr.op0_kind() == OpKind::Memory {
					let addr = self.compute_ea(instr);
					let a = self.load_mem(&addr, w);
					let b = self.read_op(instr, 1, w);
					let r = self.next_tmp();
					writeln!(self.ir, "  {r} = {op_name} {ty} {a}, {b}").unwrap();
					self.store_mem(&addr, w, &r);
					self.set_logic_flags(w, &r);
				} else {
					let a = self.read_op(instr, 0, w);
					let b = self.read_op(instr, 1, w);
					let r = self.next_tmp();
					writeln!(self.ir, "  {r} = {op_name} {ty} {a}, {b}").unwrap();
					self.write_op(instr, 0, w, &r);
					self.set_logic_flags(w, &r);
				}
				false
			}
			Mnemonic::Test => {
				let w = op_width(instr, 0);
				let ty = ir_ty(w);
				let a = self.read_op(instr, 0, w);
				let b = self.read_op(instr, 1, w);
				let r = self.next_tmp();
				writeln!(self.ir, "  {r} = and {ty} {a}, {b}").unwrap();
				self.set_logic_flags(w, &r);
				false
			}
			Mnemonic::Not => {
				let w = op_width(instr, 0);
				let ty = ir_ty(w);
				if instr.op0_kind() == OpKind::Memory {
					let addr = self.compute_ea(instr);
					let a = self.load_mem(&addr, w);
					let r = self.next_tmp();
					writeln!(self.ir, "  {r} = xor {ty} {a}, -1").unwrap();
					self.store_mem(&addr, w, &r);
				} else {
					let a = self.read_op(instr, 0, w);
					let r = self.next_tmp();
					writeln!(self.ir, "  {r} = xor {ty} {a}, -1").unwrap();
					self.write_op(instr, 0, w, &r);
				}
				false
			}

			// Shifts & rotates
			Mnemonic::Shl
			| Mnemonic::Sal
			| Mnemonic::Shr
			| Mnemonic::Sar
			| Mnemonic::Rol
			| Mnemonic::Ror => {
				self.emit_shift_rotate(instr);
				false
			}
			Mnemonic::Shld | Mnemonic::Shrd => {
				self.emit_double_shift(instr);
				false
			}

			// Multiply & divide
			Mnemonic::Mul => {
				self.emit_mul(instr);
				false
			}
			Mnemonic::Imul => {
				self.emit_imul(instr);
				false
			}
			Mnemonic::Div | Mnemonic::Idiv => {
				self.emit_div32(instr);
				false
			}

			// Bit ops
			Mnemonic::Bt | Mnemonic::Bts | Mnemonic::Btr | Mnemonic::Btc => {
				self.emit_bit_test(instr);
				false
			}
			Mnemonic::Bsf | Mnemonic::Bsr => {
				self.emit_bit_scan(instr);
				false
			}

			// Flag manipulation
			Mnemonic::Clc => {
				writeln!(self.ir, "  store i1 false, ptr %cf, align 1").unwrap();
				false
			}
			Mnemonic::Stc => {
				writeln!(self.ir, "  store i1 true, ptr %cf, align 1").unwrap();
				false
			}
			Mnemonic::Cmc => {
				let n = self.not_flag("cf");
				writeln!(self.ir, "  store i1 {n}, ptr %cf, align 1").unwrap();
				false
			}
			Mnemonic::Cld => {
				writeln!(self.ir, "  store i1 false, ptr %df, align 1").unwrap();
				false
			}
			Mnemonic::Std => {
				writeln!(self.ir, "  store i1 true, ptr %df, align 1").unwrap();
				false
			}
			Mnemonic::Lahf => {
				let efl = self.emit_pack_eflags();
				let b = self.next_tmp();
				writeln!(self.ir, "  {b} = trunc i32 {efl} to i8").unwrap();
				self.write_reg(Register::AH, Width::B8, &b);
				false
			}
			Mnemonic::Sahf => {
				let ah = self.read_reg(Register::AH, Width::B8);
				let z = self.next_tmp();
				writeln!(self.ir, "  {z} = zext i8 {ah} to i32").unwrap();
				for (name, mask) in [("cf", CF), ("pf", PF), ("af", AF), ("zf", ZF), ("sf", SF)] {
					let m = self.next_tmp();
					let b = self.next_tmp();
					writeln!(self.ir, "  {m} = and i32 {z}, {mask}").unwrap();
					writeln!(self.ir, "  {b} = icmp ne i32 {m}, 0").unwrap();
					writeln!(self.ir, "  store i1 {b}, ptr %{name}, align 1").unwrap();
				}
				false
			}

			// Conditional move / set
			_ if cmov_cc(m).is_some() => {
				let cc = cmov_cc(m).unwrap();
				let w = op_width(instr, 0);
				let ty = ir_ty(w);
				// Always read source operand even when condition is false
				// (matches x86).
				let src = self.read_op(instr, 1, w);
				let old = self.read_op(instr, 0, w);
				let cond = self.eval_cc(cc);
				let res = self.next_tmp();
				writeln!(
					self.ir,
					"  {res} = select i1 {cond}, {ty} {src}, {ty} {old}"
				)
				.unwrap();
				self.write_op(instr, 0, w, &res);
				false
			}
			_ if setcc_cc(m).is_some() => {
				let cc = setcc_cc(m).unwrap();
				let cond = self.eval_cc(cc);
				let v = self.next_tmp();
				writeln!(self.ir, "  {v} = zext i1 {cond} to i8").unwrap();
				self.write_op(instr, 0, Width::B8, &v);
				false
			}

			// Conditional branches
			_ if jcc_cc(m).is_some() => {
				let cc = jcc_cc(m).unwrap();
				let target = instr.near_branch32();
				let cond = self.eval_cc(cc);
				let t_lbl = self.next_lbl("jcc_t");
				let f_lbl = self.next_lbl("jcc_f");
				writeln!(self.ir, "  br i1 {cond}, label %{t_lbl}, label %{f_lbl}").unwrap();
				writeln!(self.ir, "{t_lbl}:").unwrap();
				self.emit_branch_to(ip, target);
				writeln!(self.ir, "{f_lbl}:").unwrap();
				self.emit_branch_to(ip, next_eip);
				true
			}
			Mnemonic::Jecxz => {
				let target = instr.near_branch32();
				let ecx = self.load_gpr32(REG_ECX);
				let cond = self.next_tmp();
				let t_lbl = self.next_lbl("jecxz_t");
				let f_lbl = self.next_lbl("jecxz_f");
				writeln!(self.ir, "  {cond} = icmp eq i32 {ecx}, 0").unwrap();
				writeln!(self.ir, "  br i1 {cond}, label %{t_lbl}, label %{f_lbl}").unwrap();
				writeln!(self.ir, "{t_lbl}:").unwrap();
				self.emit_branch_to(ip, target);
				writeln!(self.ir, "{f_lbl}:").unwrap();
				self.emit_branch_to(ip, next_eip);
				true
			}
			Mnemonic::Loop | Mnemonic::Loope | Mnemonic::Loopne => {
				let target = instr.near_branch32();
				let ecx = self.load_gpr32(REG_ECX);
				let dec = self.next_tmp();
				let nz = self.next_tmp();
				writeln!(self.ir, "  {dec} = sub i32 {ecx}, 1").unwrap();
				self.store_gpr32(REG_ECX, &dec);
				writeln!(self.ir, "  {nz} = icmp ne i32 {dec}, 0").unwrap();
				let cond = match m {
					Mnemonic::Loop => nz,
					Mnemonic::Loope => {
						let zf = self.load_flag("zf");
						let c = self.next_tmp();
						writeln!(self.ir, "  {c} = and i1 {nz}, {zf}").unwrap();
						c
					}
					Mnemonic::Loopne => {
						let nzf = self.not_flag("zf");
						let c = self.next_tmp();
						writeln!(self.ir, "  {c} = and i1 {nz}, {nzf}").unwrap();
						c
					}
					_ => unreachable!(),
				};
				let t_lbl = self.next_lbl("loop_t");
				let f_lbl = self.next_lbl("loop_f");
				writeln!(self.ir, "  br i1 {cond}, label %{t_lbl}, label %{f_lbl}").unwrap();
				writeln!(self.ir, "{t_lbl}:").unwrap();
				self.emit_branch_to(ip, target);
				writeln!(self.ir, "{f_lbl}:").unwrap();
				self.emit_branch_to(ip, next_eip);
				true
			}

			// Unconditional JMP / CALL / RET
			Mnemonic::Jmp => {
				if instr.op0_kind() == OpKind::NearBranch32 {
					self.emit_branch_to(ip, instr.near_branch32());
				} else {
					let target = self.read_op(instr, 0, Width::B32);
					if let Some(switch_targets) = self.func.switch_tables.get(&ip) {
						let key = if self.relocatable {
							let pref = self.next_tmp();
							writeln!(self.ir, "  {pref} = sub i32 {target}, %delta").unwrap();
							pref
						} else {
							target.clone()
						};
						let miss = self.next_lbl("ijmp_miss");
						writeln!(self.ir, "  switch i32 {key}, label %{miss} [").unwrap();
						for &t in switch_targets {
							writeln!(self.ir, "    i32 {t}, label %bb_{t:08x}").unwrap();
						}
						writeln!(self.ir, "  ]").unwrap();
						writeln!(self.ir, "{miss}:").unwrap();
					}
					self.emit_sync_and_ret_val(&target, AOT_EXIT_RETURN);
				}
				true
			}
			Mnemonic::Call => {
				if instr.op0_kind() == OpKind::NearBranch32 {
					let target = instr.near_branch32();
					let ret_va = self.relocate_va(next_eip);
					self.push32(&ret_va);
					if target == next_eip && self.func.blocks.contains_key(&next_eip) {
						// x86 PIC idiom `call $+0; pop reg`
						writeln!(self.ir, "  br label %bb_{next_eip:08x}").unwrap();
					} else if self.known_funcs.contains(&target)
						&& self.func.blocks.contains_key(&next_eip)
					{
						self.emit_direct_aot_call(target, next_eip);
					} else {
						self.emit_sync_and_ret_const(target, AOT_EXIT_RETURN);
					}
				} else {
					// Read target BEFORE pushing return address (e.g. `call
					// [esp+4]`).
					let target = self.read_op(instr, 0, Width::B32);
					let ret_va = self.relocate_va(next_eip);
					self.push32(&ret_va);
					if self.func.blocks.contains_key(&next_eip) {
						self.emit_indirect_aot_call(&target, next_eip);
					} else {
						self.emit_sync_and_ret_val(&target, AOT_EXIT_RETURN);
					}
				}
				true
			}
			Mnemonic::Ret => {
				let ret_addr = self.pop32();
				if instr.op_count() == 1 {
					let imm = u32::from(instr.immediate16());
					let esp = self.load_gpr32(REG_ESP);
					let new_esp = self.next_tmp();
					writeln!(self.ir, "  {new_esp} = add i32 {esp}, {imm}").unwrap();
					self.store_gpr32(REG_ESP, &new_esp);
				}
				self.emit_sync_and_ret_val(&ret_addr, AOT_EXIT_RETURN);
				true
			}

			// Scalar SSE / SSE2
			_ => {
				self.emit_sse(instr);
				false
			}
		}
	}

	fn emit_direct_aot_call(&mut self, target: u32, ret_eip: u32) {
		self.emit_store_state();
		let has_depth = self.next_tmp();
		let do_call = self.next_lbl("dcall_go");
		let bail_depth = self.next_lbl("dcall_depth");
		writeln!(self.ir, "  {has_depth} = icmp ne i32 %depth, 0").unwrap();
		writeln!(
			self.ir,
			"  br i1 {has_depth}, label %{do_call}, label %{bail_depth}"
		)
		.unwrap();

		writeln!(self.ir, "{bail_depth}:").unwrap();
		let tgt0 = self.relocate_va(target);
		let ep0 = self.cpu_field_ptr(AOT_OFF_EIP);
		writeln!(self.ir, "  store i32 {tgt0}, ptr {ep0}, align 4").unwrap();
		writeln!(self.ir, "  ret i32 {AOT_EXIT_BUDGET}").unwrap();

		writeln!(self.ir, "{do_call}:").unwrap();
		let tgt1 = self.relocate_va(target);
		let ep1 = self.cpu_field_ptr(AOT_OFF_EIP);
		writeln!(self.ir, "  store i32 {tgt1}, ptr {ep1}, align 4").unwrap();
		let d1 = self.next_tmp();
		let rc = self.next_tmp();
		writeln!(self.ir, "  {d1} = sub i32 %depth, 1").unwrap();
		writeln!(
			self.ir,
			"  {rc} = call i32 @fn_{target:08x}(ptr noalias %cpu, ptr %mem, i32 {d1}, i32 %delta)"
		)
		.unwrap();
		self.emit_post_aot_call_check(&rc, ret_eip);
	}

	fn emit_indirect_aot_call(&mut self, target: &str, ret_eip: u32) {
		self.emit_store_state();
		let rc = self.next_tmp();
		let is_miss = self.next_tmp();
		let miss_lbl = self.next_lbl("icall_miss");
		let check_lbl = self.next_lbl("icall_chk");
		writeln!(
			self.ir,
			"  {rc} = call i32 @wx86_aot_indirect_call(ptr noalias %cpu, ptr %mem, i32 %depth, \
			 i32 %delta, i32 {target})"
		)
		.unwrap();
		writeln!(
			self.ir,
			"  {is_miss} = icmp eq i32 {rc}, {AOT_INTERNAL_MISS}"
		)
		.unwrap();
		writeln!(
			self.ir,
			"  br i1 {is_miss}, label %{miss_lbl}, label %{check_lbl}"
		)
		.unwrap();

		writeln!(self.ir, "{miss_lbl}:").unwrap();
		let ep = self.cpu_field_ptr(AOT_OFF_EIP);
		writeln!(self.ir, "  store i32 {target}, ptr {ep}, align 4").unwrap();
		writeln!(self.ir, "  ret i32 {AOT_EXIT_RETURN}").unwrap();

		writeln!(self.ir, "{check_lbl}:").unwrap();
		self.emit_post_aot_call_check(&rc, ret_eip);
	}

	fn emit_post_aot_call_check(&mut self, rc: &str, expected_ret_eip: u32) {
		let ok_rc = self.next_tmp();
		let ep = self.cpu_field_ptr(AOT_OFF_EIP);
		let actual_eip = self.next_tmp();
		let expected_va = self.relocate_va(expected_ret_eip);
		let ok_eip = self.next_tmp();
		let ok = self.next_tmp();
		let cont = self.next_lbl("call_cont");
		let prop = self.next_lbl("call_prop");
		writeln!(self.ir, "  {ok_rc} = icmp eq i32 {rc}, {AOT_EXIT_RETURN}").unwrap();
		writeln!(self.ir, "  {actual_eip} = load i32, ptr {ep}, align 4").unwrap();
		writeln!(
			self.ir,
			"  {ok_eip} = icmp eq i32 {actual_eip}, {expected_va}"
		)
		.unwrap();
		writeln!(self.ir, "  {ok} = and i1 {ok_rc}, {ok_eip}").unwrap();
		writeln!(self.ir, "  br i1 {ok}, label %{cont}, label %{prop}").unwrap();

		writeln!(self.ir, "{prop}:").unwrap();
		writeln!(self.ir, "  ret i32 {rc}").unwrap();

		writeln!(self.ir, "{cont}:").unwrap();
		self.emit_load_state();
		writeln!(self.ir, "  br label %bb_{expected_ret_eip:08x}").unwrap();
	}

	fn emit_shift_rotate(&mut self, instr: &Instruction) {
		let m = instr.mnemonic();
		let w = op_width(instr, 0);
		let ty = ir_ty(w);
		let bits = w.bits();

		let addr = (instr.op0_kind() == OpKind::Memory).then(|| self.compute_ea(instr));
		let val = match &addr {
			Some(a) => self.load_mem(a, w),
			None => self.read_reg(instr.op0_register(), w),
		};
		let raw_cnt = self.read_op(instr, 1, Width::B8);
		let cnt8 = self.next_tmp();
		let nz = self.next_tmp();
		let do_lbl = self.next_lbl("sh_do");
		let done_lbl = self.next_lbl("sh_done");
		writeln!(self.ir, "  {cnt8} = and i8 {raw_cnt}, 31").unwrap();
		writeln!(self.ir, "  {nz} = icmp ne i8 {cnt8}, 0").unwrap();
		writeln!(self.ir, "  br i1 {nz}, label %{do_lbl}, label %{done_lbl}").unwrap();

		writeln!(self.ir, "{do_lbl}:").unwrap();
		let cnt64 = self.next_tmp();
		writeln!(self.ir, "  {cnt64} = zext i8 {cnt8} to i64").unwrap();

		let res = match m {
			Mnemonic::Shl | Mnemonic::Sal => {
				let vz = self.next_tmp();
				let wide = self.next_tmp();
				let r = self.next_tmp();
				let cshift = self.next_tmp();
				let cbit = self.next_tmp();
				let cf = self.next_tmp();
				let msb = self.next_tmp();
				let of = self.next_tmp();
				writeln!(self.ir, "  {vz} = zext {ty} {val} to i64").unwrap();
				writeln!(self.ir, "  {wide} = shl i64 {vz}, {cnt64}").unwrap();
				writeln!(self.ir, "  {r} = trunc i64 {wide} to {ty}").unwrap();
				writeln!(self.ir, "  {cshift} = lshr i64 {wide}, {bits}").unwrap();
				writeln!(self.ir, "  {cbit} = and i64 {cshift}, 1").unwrap();
				writeln!(self.ir, "  {cf} = icmp ne i64 {cbit}, 0").unwrap();
				writeln!(self.ir, "  {msb} = icmp slt {ty} {r}, 0").unwrap();
				writeln!(self.ir, "  {of} = xor i1 {msb}, {cf}").unwrap();
				writeln!(self.ir, "  store i1 {cf}, ptr %cf, align 1").unwrap();
				writeln!(self.ir, "  store i1 {of}, ptr %of, align 1").unwrap();
				writeln!(self.ir, "  store i1 false, ptr %af, align 1").unwrap();
				self.set_szp(w, &r);
				r
			}
			Mnemonic::Shr => {
				let vz = self.next_tmp();
				let wide = self.next_tmp();
				let r = self.next_tmp();
				let cm1 = self.next_tmp();
				let cshift = self.next_tmp();
				let cbit = self.next_tmp();
				let cf = self.next_tmp();
				let is1 = self.next_tmp();
				let vmsb = self.next_tmp();
				let of = self.next_tmp();
				writeln!(self.ir, "  {vz} = zext {ty} {val} to i64").unwrap();
				writeln!(self.ir, "  {wide} = lshr i64 {vz}, {cnt64}").unwrap();
				writeln!(self.ir, "  {r} = trunc i64 {wide} to {ty}").unwrap();
				writeln!(self.ir, "  {cm1} = sub i64 {cnt64}, 1").unwrap();
				writeln!(self.ir, "  {cshift} = lshr i64 {vz}, {cm1}").unwrap();
				writeln!(self.ir, "  {cbit} = and i64 {cshift}, 1").unwrap();
				writeln!(self.ir, "  {cf} = icmp ne i64 {cbit}, 0").unwrap();
				writeln!(self.ir, "  {is1} = icmp eq i8 {cnt8}, 1").unwrap();
				writeln!(self.ir, "  {vmsb} = icmp slt {ty} {val}, 0").unwrap();
				writeln!(self.ir, "  {of} = and i1 {is1}, {vmsb}").unwrap();
				writeln!(self.ir, "  store i1 {cf}, ptr %cf, align 1").unwrap();
				writeln!(self.ir, "  store i1 {of}, ptr %of, align 1").unwrap();
				writeln!(self.ir, "  store i1 false, ptr %af, align 1").unwrap();
				self.set_szp(w, &r);
				r
			}
			Mnemonic::Sar => {
				let vs = self.next_tmp();
				let wide = self.next_tmp();
				let r = self.next_tmp();
				let cm1 = self.next_tmp();
				let cshift = self.next_tmp();
				let cbit = self.next_tmp();
				let cf = self.next_tmp();
				writeln!(self.ir, "  {vs} = sext {ty} {val} to i64").unwrap();
				writeln!(self.ir, "  {wide} = ashr i64 {vs}, {cnt64}").unwrap();
				writeln!(self.ir, "  {r} = trunc i64 {wide} to {ty}").unwrap();
				writeln!(self.ir, "  {cm1} = sub i64 {cnt64}, 1").unwrap();
				writeln!(self.ir, "  {cshift} = ashr i64 {vs}, {cm1}").unwrap();
				writeln!(self.ir, "  {cbit} = and i64 {cshift}, 1").unwrap();
				writeln!(self.ir, "  {cf} = icmp ne i64 {cbit}, 0").unwrap();
				writeln!(self.ir, "  store i1 {cf}, ptr %cf, align 1").unwrap();
				writeln!(self.ir, "  store i1 false, ptr %of, align 1").unwrap();
				writeln!(self.ir, "  store i1 false, ptr %af, align 1").unwrap();
				self.set_szp(w, &r);
				r
			}
			Mnemonic::Rol => {
				let eff = if w == Width::B8 {
					cnt8.clone()
				} else {
					let t = self.next_tmp();
					writeln!(self.ir, "  {t} = zext i8 {cnt8} to {ty}").unwrap();
					t
				};
				let r = self.next_tmp();
				let lsb = self.next_tmp();
				let cf = self.next_tmp();
				let msb = self.next_tmp();
				let of = self.next_tmp();
				writeln!(
					self.ir,
					"  {r} = call {ty} @llvm.fshl.i{bits}({ty} {val}, {ty} {val}, {ty} {eff})"
				)
				.unwrap();
				writeln!(self.ir, "  {lsb} = and {ty} {r}, 1").unwrap();
				writeln!(self.ir, "  {cf} = icmp ne {ty} {lsb}, 0").unwrap();
				writeln!(self.ir, "  {msb} = icmp slt {ty} {r}, 0").unwrap();
				writeln!(self.ir, "  {of} = xor i1 {msb}, {cf}").unwrap();
				writeln!(self.ir, "  store i1 {cf}, ptr %cf, align 1").unwrap();
				writeln!(self.ir, "  store i1 {of}, ptr %of, align 1").unwrap();
				r
			}
			Mnemonic::Ror => {
				let eff = if w == Width::B8 {
					cnt8.clone()
				} else {
					let t = self.next_tmp();
					writeln!(self.ir, "  {t} = zext i8 {cnt8} to {ty}").unwrap();
					t
				};
				let r = self.next_tmp();
				let cf = self.next_tmp();
				let b2 = self.next_tmp();
				let b2_bit = self.next_tmp();
				let of = self.next_tmp();
				writeln!(
					self.ir,
					"  {r} = call {ty} @llvm.fshr.i{bits}({ty} {val}, {ty} {val}, {ty} {eff})"
				)
				.unwrap();
				writeln!(self.ir, "  {cf} = icmp slt {ty} {r}, 0").unwrap();
				writeln!(self.ir, "  {b2} = shl {ty} {r}, 1").unwrap();
				writeln!(self.ir, "  {b2_bit} = icmp slt {ty} {b2}, 0").unwrap();
				writeln!(self.ir, "  {of} = xor i1 {cf}, {b2_bit}").unwrap();
				writeln!(self.ir, "  store i1 {cf}, ptr %cf, align 1").unwrap();
				writeln!(self.ir, "  store i1 {of}, ptr %of, align 1").unwrap();
				r
			}
			_ => unreachable!(),
		};

		match &addr {
			Some(a) => self.store_mem(a, w, &res),
			None => self.write_reg(instr.op0_register(), w, &res),
		}
		writeln!(self.ir, "  br label %{done_lbl}").unwrap();
		writeln!(self.ir, "{done_lbl}:").unwrap();
	}

	fn emit_double_shift(&mut self, instr: &Instruction) {
		let is_left = instr.mnemonic() == Mnemonic::Shld;
		let w = op_width(instr, 0);
		let ty = ir_ty(w);
		let bits = w.bits();

		let addr = (instr.op0_kind() == OpKind::Memory).then(|| self.compute_ea(instr));
		let dst = match &addr {
			Some(a) => self.load_mem(a, w),
			None => self.read_reg(instr.op0_register(), w),
		};
		let src = self.read_op(instr, 1, w);
		let raw_cnt = self.read_op(instr, 2, Width::B8);
		let cnt8 = self.next_tmp();
		let nz = self.next_tmp();
		let do_lbl = self.next_lbl("dsh_do");
		let done_lbl = self.next_lbl("dsh_done");
		writeln!(self.ir, "  {cnt8} = and i8 {raw_cnt}, 31").unwrap();
		writeln!(self.ir, "  {nz} = icmp ne i8 {cnt8}, 0").unwrap();
		writeln!(self.ir, "  br i1 {nz}, label %{do_lbl}, label %{done_lbl}").unwrap();

		writeln!(self.ir, "{do_lbl}:").unwrap();
		let d64 = self.next_tmp();
		let s64 = self.next_tmp();
		let c64 = self.next_tmp();
		writeln!(self.ir, "  {d64} = zext {ty} {dst} to i64").unwrap();
		writeln!(self.ir, "  {s64} = zext {ty} {src} to i64").unwrap();
		writeln!(self.ir, "  {c64} = zext i8 {cnt8} to i64").unwrap();

		let (res, cf) = if w == Width::B32 {
			if is_left {
				let dhi = self.next_tmp();
				let comb = self.next_tmp();
				let sh = self.next_tmp();
				let r64 = self.next_tmp();
				let r = self.next_tmp();
				let cpos = self.next_tmp();
				let csh = self.next_tmp();
				let cbit = self.next_tmp();
				let cf = self.next_tmp();
				writeln!(self.ir, "  {dhi} = shl i64 {d64}, 32").unwrap();
				writeln!(self.ir, "  {comb} = or i64 {dhi}, {s64}").unwrap();
				writeln!(self.ir, "  {sh} = shl i64 {comb}, {c64}").unwrap();
				writeln!(self.ir, "  {r64} = lshr i64 {sh}, 32").unwrap();
				writeln!(self.ir, "  {r} = trunc i64 {r64} to i32").unwrap();
				writeln!(self.ir, "  {cpos} = sub i64 64, {c64}").unwrap();
				writeln!(self.ir, "  {csh} = lshr i64 {comb}, {cpos}").unwrap();
				writeln!(self.ir, "  {cbit} = and i64 {csh}, 1").unwrap();
				writeln!(self.ir, "  {cf} = icmp ne i64 {cbit}, 0").unwrap();
				(r, cf)
			} else {
				let shi = self.next_tmp();
				let comb = self.next_tmp();
				let sh = self.next_tmp();
				let r = self.next_tmp();
				let cm1 = self.next_tmp();
				let csh = self.next_tmp();
				let cbit = self.next_tmp();
				let cf = self.next_tmp();
				writeln!(self.ir, "  {shi} = shl i64 {s64}, 32").unwrap();
				writeln!(self.ir, "  {comb} = or i64 {shi}, {d64}").unwrap();
				writeln!(self.ir, "  {sh} = lshr i64 {comb}, {c64}").unwrap();
				writeln!(self.ir, "  {r} = trunc i64 {sh} to i32").unwrap();
				writeln!(self.ir, "  {cm1} = sub i64 {c64}, 1").unwrap();
				writeln!(self.ir, "  {csh} = lshr i64 {comb}, {cm1}").unwrap();
				writeln!(self.ir, "  {cbit} = and i64 {csh}, 1").unwrap();
				writeln!(self.ir, "  {cf} = icmp ne i64 {cbit}, 0").unwrap();
				(r, cf)
			}
		} else {
			// 16-bit SHLD/SHRD: pack `(d << 16) | s` (or `(s << 16) | d`) in
			// i64 so counts 1..=31 stay in-bounds and match `alu::shld`/`shrd`.
			let le16 = self.next_tmp();
			if is_left {
				let dhi = self.next_tmp();
				let comb = self.next_tmp();
				let sh = self.next_tmp();
				let r_lo = self.next_tmp();
				let extra_raw = self.next_tmp();
				let extra = self.next_tmp();
				let r_hi = self.next_tmp();
				let r64 = self.next_tmp();
				let r = self.next_tmp();
				writeln!(self.ir, "  {le16} = icmp ule i64 {c64}, 16").unwrap();
				writeln!(self.ir, "  {dhi} = shl i64 {d64}, 16").unwrap();
				writeln!(self.ir, "  {comb} = or i64 {dhi}, {s64}").unwrap();
				writeln!(self.ir, "  {sh} = shl i64 {comb}, {c64}").unwrap();
				writeln!(self.ir, "  {r_lo} = lshr i64 {sh}, 16").unwrap();
				writeln!(self.ir, "  {extra_raw} = sub i64 {c64}, 16").unwrap();
				writeln!(self.ir, "  {extra} = and i64 {extra_raw}, 63").unwrap();
				writeln!(self.ir, "  {r_hi} = shl i64 {s64}, {extra}").unwrap();
				writeln!(
					self.ir,
					"  {r64} = select i1 {le16}, i64 {r_lo}, i64 {r_hi}"
				)
				.unwrap();
				writeln!(self.ir, "  {r} = trunc i64 {r64} to i16").unwrap();
				let cpos = self.next_tmp();
				let c_lo = self.next_tmp();
				let c_hi = self.next_tmp();
				let c_sel = self.next_tmp();
				let cbit = self.next_tmp();
				let cf = self.next_tmp();
				writeln!(self.ir, "  {cpos} = sub i64 32, {c64}").unwrap();
				writeln!(self.ir, "  {c_lo} = lshr i64 {comb}, {cpos}").unwrap();
				writeln!(self.ir, "  {c_hi} = lshr i64 {s64}, {cpos}").unwrap();
				writeln!(
					self.ir,
					"  {c_sel} = select i1 {le16}, i64 {c_lo}, i64 {c_hi}"
				)
				.unwrap();
				writeln!(self.ir, "  {cbit} = and i64 {c_sel}, 1").unwrap();
				writeln!(self.ir, "  {cf} = icmp ne i64 {cbit}, 0").unwrap();
				(r, cf)
			} else {
				let shi = self.next_tmp();
				let comb = self.next_tmp();
				let r_lo = self.next_tmp();
				let extra_raw = self.next_tmp();
				let extra = self.next_tmp();
				let r_hi = self.next_tmp();
				let r64 = self.next_tmp();
				let r = self.next_tmp();
				writeln!(self.ir, "  {le16} = icmp ule i64 {c64}, 16").unwrap();
				writeln!(self.ir, "  {shi} = shl i64 {s64}, 16").unwrap();
				writeln!(self.ir, "  {comb} = or i64 {shi}, {d64}").unwrap();
				writeln!(self.ir, "  {r_lo} = lshr i64 {comb}, {c64}").unwrap();
				writeln!(self.ir, "  {extra_raw} = sub i64 {c64}, 16").unwrap();
				writeln!(self.ir, "  {extra} = and i64 {extra_raw}, 63").unwrap();
				writeln!(self.ir, "  {r_hi} = lshr i64 {s64}, {extra}").unwrap();
				writeln!(
					self.ir,
					"  {r64} = select i1 {le16}, i64 {r_lo}, i64 {r_hi}"
				)
				.unwrap();
				writeln!(self.ir, "  {r} = trunc i64 {r64} to i16").unwrap();
				let cm1 = self.next_tmp();
				let c_lo = self.next_tmp();
				let cm1_hi_raw = self.next_tmp();
				let cm1_hi = self.next_tmp();
				let c_hi = self.next_tmp();
				let c_sel = self.next_tmp();
				let cbit = self.next_tmp();
				let cf = self.next_tmp();
				writeln!(self.ir, "  {cm1} = sub i64 {c64}, 1").unwrap();
				writeln!(self.ir, "  {c_lo} = lshr i64 {comb}, {cm1}").unwrap();
				writeln!(self.ir, "  {cm1_hi_raw} = sub i64 {extra_raw}, 1").unwrap();
				writeln!(self.ir, "  {cm1_hi} = and i64 {cm1_hi_raw}, 63").unwrap();
				writeln!(self.ir, "  {c_hi} = lshr i64 {s64}, {cm1_hi}").unwrap();
				writeln!(
					self.ir,
					"  {c_sel} = select i1 {le16}, i64 {c_lo}, i64 {c_hi}"
				)
				.unwrap();
				writeln!(self.ir, "  {cbit} = and i64 {c_sel}, 1").unwrap();
				writeln!(self.ir, "  {cf} = icmp ne i64 {cbit}, 0").unwrap();
				(r, cf)
			}
		};

		let _ = bits;
		let is1 = self.next_tmp();
		let ds = self.next_tmp();
		let rs = self.next_tmp();
		let diff_s = self.next_tmp();
		let of = self.next_tmp();
		writeln!(self.ir, "  {is1} = icmp eq i8 {cnt8}, 1").unwrap();
		writeln!(self.ir, "  {ds} = icmp slt {ty} {dst}, 0").unwrap();
		writeln!(self.ir, "  {rs} = icmp slt {ty} {res}, 0").unwrap();
		writeln!(self.ir, "  {diff_s} = xor i1 {ds}, {rs}").unwrap();
		writeln!(self.ir, "  {of} = and i1 {is1}, {diff_s}").unwrap();
		writeln!(self.ir, "  store i1 {cf}, ptr %cf, align 1").unwrap();
		writeln!(self.ir, "  store i1 {of}, ptr %of, align 1").unwrap();
		self.set_szp(w, &res);

		match &addr {
			Some(a) => self.store_mem(a, w, &res),
			None => self.write_reg(instr.op0_register(), w, &res),
		}
		writeln!(self.ir, "  br label %{done_lbl}").unwrap();
		writeln!(self.ir, "{done_lbl}:").unwrap();
	}

	fn emit_atomic32(&mut self, instr: &Instruction) {
		let m = instr.mnemonic();
		let ip = instr.ip32();
		let addr = self.compute_ea(instr);
		let mask = self.next_tmp();
		let aligned = self.next_tmp();
		let ok_lbl = self.next_lbl("lock_ok");
		let bail_lbl = self.next_lbl("lock_unaligned");
		writeln!(self.ir, "  {mask} = and i32 {addr}, 3").unwrap();
		writeln!(self.ir, "  {aligned} = icmp eq i32 {mask}, 0").unwrap();
		writeln!(
			self.ir,
			"  br i1 {aligned}, label %{ok_lbl}, label %{bail_lbl}"
		)
		.unwrap();

		writeln!(self.ir, "{bail_lbl}:").unwrap();
		self.emit_sync_and_ret_const(ip, AOT_EXIT_INTERPRET);

		writeln!(self.ir, "{ok_lbl}:").unwrap();
		let ptr = self.next_tmp();
		writeln!(self.ir, "  {ptr} = call ptr @g_ptr(ptr %mem, i32 {addr})").unwrap();
		match m {
			Mnemonic::Inc => {
				let old = self.next_tmp();
				writeln!(
					self.ir,
					"  {old} = atomicrmw add ptr {ptr}, i32 1 seq_cst, align 4"
				)
				.unwrap();
				let _ = self.emit_add_flags(Width::B32, &old, "1", true);
			}
			Mnemonic::Dec => {
				let old = self.next_tmp();
				writeln!(
					self.ir,
					"  {old} = atomicrmw sub ptr {ptr}, i32 1 seq_cst, align 4"
				)
				.unwrap();
				let _ = self.emit_sub_flags(Width::B32, &old, "1", true);
			}
			Mnemonic::Add => {
				let rhs = self.read_op(instr, 1, Width::B32);
				let old = self.next_tmp();
				writeln!(
					self.ir,
					"  {old} = atomicrmw add ptr {ptr}, i32 {rhs} seq_cst, align 4"
				)
				.unwrap();
				let _ = self.emit_add_flags(Width::B32, &old, &rhs, false);
			}
			Mnemonic::Sub => {
				let rhs = self.read_op(instr, 1, Width::B32);
				let old = self.next_tmp();
				writeln!(
					self.ir,
					"  {old} = atomicrmw sub ptr {ptr}, i32 {rhs} seq_cst, align 4"
				)
				.unwrap();
				let _ = self.emit_sub_flags(Width::B32, &old, &rhs, false);
			}
			Mnemonic::Xadd => {
				let rhs = self.read_reg(instr.op1_register(), Width::B32);
				let old = self.next_tmp();
				writeln!(
					self.ir,
					"  {old} = atomicrmw add ptr {ptr}, i32 {rhs} seq_cst, align 4"
				)
				.unwrap();
				self.write_reg(instr.op1_register(), Width::B32, &old);
				let _ = self.emit_add_flags(Width::B32, &old, &rhs, false);
			}
			Mnemonic::Xchg => {
				let reg = if instr.op0_kind() == OpKind::Register {
					instr.op0_register()
				} else {
					instr.op1_register()
				};
				let val = self.read_reg(reg, Width::B32);
				let old = self.next_tmp();
				writeln!(
					self.ir,
					"  {old} = atomicrmw xchg ptr {ptr}, i32 {val} seq_cst, align 4"
				)
				.unwrap();
				self.write_reg(reg, Width::B32, &old);
			}
			Mnemonic::Cmpxchg => {
				let exp = self.load_gpr32(REG_EAX);
				let new = self.read_reg(instr.op1_register(), Width::B32);
				let pair = self.next_tmp();
				let old = self.next_tmp();
				let ok = self.next_tmp();
				let next_eax = self.next_tmp();
				writeln!(
					self.ir,
					"  {pair} = cmpxchg ptr {ptr}, i32 {exp}, i32 {new} seq_cst seq_cst, align 4"
				)
				.unwrap();
				writeln!(self.ir, "  {old} = extractvalue {{ i32, i1 }} {pair}, 0").unwrap();
				writeln!(self.ir, "  {ok} = extractvalue {{ i32, i1 }} {pair}, 1").unwrap();
				writeln!(
					self.ir,
					"  {next_eax} = select i1 {ok}, i32 {exp}, i32 {old}"
				)
				.unwrap();
				self.store_gpr32(REG_EAX, &next_eax);
				let _ = self.emit_sub_flags(Width::B32, &exp, &old, false);
			}
			_ => unreachable!(),
		}
	}

	/// Lifts 32-bit `DIV`/`IDIV` on the fast 32-bit-quotient path (hardware
	/// PPC `divwu`/`divw`, zero CRT libcalls). Zero divisor, overflow, or full
	/// 64-bit dividends bail cleanly to Tier 0 for exact `#DE` SEH semantics.
	fn emit_div32(&mut self, instr: &Instruction) {
		let is_signed = instr.mnemonic() == Mnemonic::Idiv;
		let ip = instr.ip32();
		let divisor = self.read_op(instr, 0, Width::B32);
		let eax = self.load_gpr32(REG_EAX);
		let edx = self.load_gpr32(REG_EDX);
		let nz = self.next_tmp();
		let ok_lbl = self.next_lbl("div_ok");
		let bail_lbl = self.next_lbl("div_bail");
		writeln!(self.ir, "  {nz} = icmp ne i32 {divisor}, 0").unwrap();
		let can_fast = if is_signed {
			let sign = self.next_tmp();
			let hi_ok = self.next_tmp();
			let is_min = self.next_tmp();
			let is_m1 = self.next_tmp();
			let ovf = self.next_tmp();
			let not_ovf = self.next_tmp();
			let c1 = self.next_tmp();
			let c2 = self.next_tmp();
			writeln!(self.ir, "  {sign} = ashr i32 {eax}, 31").unwrap();
			writeln!(self.ir, "  {hi_ok} = icmp eq i32 {edx}, {sign}").unwrap();
			writeln!(self.ir, "  {is_min} = icmp eq i32 {eax}, -2147483648").unwrap();
			writeln!(self.ir, "  {is_m1} = icmp eq i32 {divisor}, -1").unwrap();
			writeln!(self.ir, "  {ovf} = and i1 {is_min}, {is_m1}").unwrap();
			writeln!(self.ir, "  {not_ovf} = xor i1 {ovf}, true").unwrap();
			writeln!(self.ir, "  {c1} = and i1 {nz}, {hi_ok}").unwrap();
			writeln!(self.ir, "  {c2} = and i1 {c1}, {not_ovf}").unwrap();
			c2
		} else {
			let hi_ok = self.next_tmp();
			let c1 = self.next_tmp();
			writeln!(self.ir, "  {hi_ok} = icmp eq i32 {edx}, 0").unwrap();
			writeln!(self.ir, "  {c1} = and i1 {nz}, {hi_ok}").unwrap();
			c1
		};
		writeln!(
			self.ir,
			"  br i1 {can_fast}, label %{ok_lbl}, label %{bail_lbl}"
		)
		.unwrap();

		writeln!(self.ir, "{bail_lbl}:").unwrap();
		self.emit_sync_and_ret_const(ip, AOT_EXIT_INTERPRET);

		writeln!(self.ir, "{ok_lbl}:").unwrap();
		let q = self.next_tmp();
		let r = self.next_tmp();
		let (dop, rop) = if is_signed {
			("sdiv", "srem")
		} else {
			("udiv", "urem")
		};
		writeln!(self.ir, "  {q} = {dop} i32 {eax}, {divisor}").unwrap();
		writeln!(self.ir, "  {r} = {rop} i32 {eax}, {divisor}").unwrap();
		self.store_gpr32(REG_EAX, &q);
		self.store_gpr32(REG_EDX, &r);
	}

	/// Lifts forward (`DF=0`) `REP MOVSB`/`MOVSD`/`STOSB`/`STOSD` and
	/// `REPNE SCASB` directly in LLVM IR; rare backward (`DF=1`) bails to
	/// Tier 0.
	fn emit_rep_string(&mut self, instr: &Instruction) {
		let m = instr.mnemonic();
		let ip = instr.ip32();
		let df = self.load_flag("df");
		let bail_lbl = self.next_lbl("rep_df1");
		let go_lbl = self.next_lbl("rep_go");
		let loop_lbl = self.next_lbl("rep_lp");
		let body_lbl = self.next_lbl("rep_body");
		let done_lbl = self.next_lbl("rep_done");

		writeln!(self.ir, "  br i1 {df}, label %{bail_lbl}, label %{go_lbl}").unwrap();
		writeln!(self.ir, "{bail_lbl}:").unwrap();
		self.emit_sync_and_ret_const(ip, AOT_EXIT_INTERPRET);

		writeln!(self.ir, "{go_lbl}:").unwrap();
		writeln!(self.ir, "  br label %{loop_lbl}").unwrap();

		writeln!(self.ir, "{loop_lbl}:").unwrap();
		let ecx = self.load_gpr32(REG_ECX);
		let nz = self.next_tmp();
		writeln!(self.ir, "  {nz} = icmp ne i32 {ecx}, 0").unwrap();
		writeln!(
			self.ir,
			"  br i1 {nz}, label %{body_lbl}, label %{done_lbl}"
		)
		.unwrap();

		writeln!(self.ir, "{body_lbl}:").unwrap();
		let ecx1 = self.next_tmp();
		writeln!(self.ir, "  {ecx1} = sub i32 {ecx}, 1").unwrap();
		self.store_gpr32(REG_ECX, &ecx1);
		match m {
			Mnemonic::Movsb | Mnemonic::Movsd => {
				let (w, step) = if m == Mnemonic::Movsb {
					(Width::B8, 1u32)
				} else {
					(Width::B32, 4u32)
				};
				let esi = self.load_gpr32(REG_ESI);
				let edi = self.load_gpr32(REG_EDI);
				let v = self.load_mem(&esi, w);
				self.store_mem(&edi, w, &v);
				let esi1 = self.next_tmp();
				let edi1 = self.next_tmp();
				writeln!(self.ir, "  {esi1} = add i32 {esi}, {step}").unwrap();
				writeln!(self.ir, "  {edi1} = add i32 {edi}, {step}").unwrap();
				self.store_gpr32(REG_ESI, &esi1);
				self.store_gpr32(REG_EDI, &edi1);
				writeln!(self.ir, "  br label %{loop_lbl}").unwrap();
			}
			Mnemonic::Stosb | Mnemonic::Stosd => {
				let (w, step, val) = if m == Mnemonic::Stosb {
					(Width::B8, 1u32, self.read_reg(Register::AL, Width::B8))
				} else {
					(Width::B32, 4u32, self.load_gpr32(REG_EAX))
				};
				let edi = self.load_gpr32(REG_EDI);
				self.store_mem(&edi, w, &val);
				let edi1 = self.next_tmp();
				writeln!(self.ir, "  {edi1} = add i32 {edi}, {step}").unwrap();
				self.store_gpr32(REG_EDI, &edi1);
				writeln!(self.ir, "  br label %{loop_lbl}").unwrap();
			}
			Mnemonic::Scasb => {
				let edi = self.load_gpr32(REG_EDI);
				let al = self.read_reg(Register::AL, Width::B8);
				let b = self.load_mem(&edi, Width::B8);
				let edi1 = self.next_tmp();
				writeln!(self.ir, "  {edi1} = add i32 {edi}, 1").unwrap();
				self.store_gpr32(REG_EDI, &edi1);
				let _ = self.emit_sub_flags(Width::B8, &al, &b, false);
				let zf = self.load_flag("zf");
				writeln!(
					self.ir,
					"  br i1 {zf}, label %{done_lbl}, label %{loop_lbl}"
				)
				.unwrap();
			}
			_ => unreachable!(),
		}
		writeln!(self.ir, "{done_lbl}:").unwrap();
	}

	fn emit_mul(&mut self, instr: &Instruction) {
		let w = op_width(instr, 0);
		let rhs = self.read_op(instr, 0, w);
		let ty = ir_ty(w);
		let bits = w.bits();
		let lhs = match w {
			Width::B8 => self.read_reg(Register::AL, Width::B8),
			Width::B16 => self.read_reg(Register::AX, Width::B16),
			Width::B32 => self.load_gpr32(REG_EAX),
		};
		let l64 = self.next_tmp();
		let r64 = self.next_tmp();
		let prod = self.next_tmp();
		let hi64 = self.next_tmp();
		let hi = self.next_tmp();
		let ov = self.next_tmp();
		writeln!(self.ir, "  {l64} = zext {ty} {lhs} to i64").unwrap();
		writeln!(self.ir, "  {r64} = zext {ty} {rhs} to i64").unwrap();
		writeln!(self.ir, "  {prod} = mul i64 {l64}, {r64}").unwrap();
		writeln!(self.ir, "  {hi64} = lshr i64 {prod}, {bits}").unwrap();
		writeln!(self.ir, "  {hi} = trunc i64 {hi64} to {ty}").unwrap();
		writeln!(self.ir, "  {ov} = icmp ne {ty} {hi}, 0").unwrap();
		match w {
			Width::B8 => {
				let ax = self.next_tmp();
				writeln!(self.ir, "  {ax} = trunc i64 {prod} to i16").unwrap();
				self.write_reg(Register::AX, Width::B16, &ax);
			}
			Width::B16 => {
				let lo = self.next_tmp();
				writeln!(self.ir, "  {lo} = trunc i64 {prod} to i16").unwrap();
				self.write_reg(Register::AX, Width::B16, &lo);
				self.write_reg(Register::DX, Width::B16, &hi);
			}
			Width::B32 => {
				let lo = self.next_tmp();
				writeln!(self.ir, "  {lo} = trunc i64 {prod} to i32").unwrap();
				self.store_gpr32(REG_EAX, &lo);
				self.store_gpr32(REG_EDX, &hi);
			}
		}
		writeln!(self.ir, "  store i1 {ov}, ptr %cf, align 1").unwrap();
		writeln!(self.ir, "  store i1 {ov}, ptr %of, align 1").unwrap();
		writeln!(self.ir, "  store i1 false, ptr %sf, align 1").unwrap();
		writeln!(self.ir, "  store i1 false, ptr %zf, align 1").unwrap();
		writeln!(self.ir, "  store i1 false, ptr %af, align 1").unwrap();
		writeln!(self.ir, "  store i1 false, ptr %pf, align 1").unwrap();
	}

	fn emit_imul(&mut self, instr: &Instruction) {
		let w = op_width(instr, 0);
		let ty = ir_ty(w);
		let bits = w.bits();
		match instr.op_count() {
			1 => {
				let rhs = self.read_op(instr, 0, w);
				let lhs = match w {
					Width::B8 => self.read_reg(Register::AL, Width::B8),
					Width::B16 => self.read_reg(Register::AX, Width::B16),
					Width::B32 => self.load_gpr32(REG_EAX),
				};
				let l64 = self.next_tmp();
				let r64 = self.next_tmp();
				let prod = self.next_tmp();
				let lo = self.next_tmp();
				let lo_sext = self.next_tmp();
				let ov = self.next_tmp();
				writeln!(self.ir, "  {l64} = sext {ty} {lhs} to i64").unwrap();
				writeln!(self.ir, "  {r64} = sext {ty} {rhs} to i64").unwrap();
				writeln!(self.ir, "  {prod} = mul i64 {l64}, {r64}").unwrap();
				writeln!(self.ir, "  {lo} = trunc i64 {prod} to {ty}").unwrap();
				writeln!(self.ir, "  {lo_sext} = sext {ty} {lo} to i64").unwrap();
				writeln!(self.ir, "  {ov} = icmp ne i64 {lo_sext}, {prod}").unwrap();
				match w {
					Width::B8 => {
						let ax = self.next_tmp();
						writeln!(self.ir, "  {ax} = trunc i64 {prod} to i16").unwrap();
						self.write_reg(Register::AX, Width::B16, &ax);
					}
					Width::B16 => {
						let hi64 = self.next_tmp();
						let hi = self.next_tmp();
						writeln!(self.ir, "  {hi64} = lshr i64 {prod}, {bits}").unwrap();
						writeln!(self.ir, "  {hi} = trunc i64 {hi64} to i16").unwrap();
						self.write_reg(Register::AX, Width::B16, &lo);
						self.write_reg(Register::DX, Width::B16, &hi);
					}
					Width::B32 => {
						let hi64 = self.next_tmp();
						let hi = self.next_tmp();
						writeln!(self.ir, "  {hi64} = lshr i64 {prod}, {bits}").unwrap();
						writeln!(self.ir, "  {hi} = trunc i64 {hi64} to i32").unwrap();
						self.store_gpr32(REG_EAX, &lo);
						self.store_gpr32(REG_EDX, &hi);
					}
				}
				writeln!(self.ir, "  store i1 {ov}, ptr %cf, align 1").unwrap();
				writeln!(self.ir, "  store i1 {ov}, ptr %of, align 1").unwrap();
				writeln!(self.ir, "  store i1 false, ptr %sf, align 1").unwrap();
				writeln!(self.ir, "  store i1 false, ptr %zf, align 1").unwrap();
				writeln!(self.ir, "  store i1 false, ptr %af, align 1").unwrap();
				writeln!(self.ir, "  store i1 false, ptr %pf, align 1").unwrap();
			}
			2 | 3 => {
				let a = if instr.op_count() == 2 {
					self.read_op(instr, 0, w)
				} else {
					self.read_op(instr, 1, w)
				};
				let b = self.read_op(instr, instr.op_count() - 1, w);
				let a64 = self.next_tmp();
				let b64 = self.next_tmp();
				let prod = self.next_tmp();
				let lo = self.next_tmp();
				let lo_sext = self.next_tmp();
				let ov = self.next_tmp();
				writeln!(self.ir, "  {a64} = sext {ty} {a} to i64").unwrap();
				writeln!(self.ir, "  {b64} = sext {ty} {b} to i64").unwrap();
				writeln!(self.ir, "  {prod} = mul i64 {a64}, {b64}").unwrap();
				writeln!(self.ir, "  {lo} = trunc i64 {prod} to {ty}").unwrap();
				writeln!(self.ir, "  {lo_sext} = sext {ty} {lo} to i64").unwrap();
				writeln!(self.ir, "  {ov} = icmp ne i64 {lo_sext}, {prod}").unwrap();
				self.write_op(instr, 0, w, &lo);
				writeln!(self.ir, "  store i1 {ov}, ptr %cf, align 1").unwrap();
				writeln!(self.ir, "  store i1 {ov}, ptr %of, align 1").unwrap();
				writeln!(self.ir, "  store i1 false, ptr %sf, align 1").unwrap();
				writeln!(self.ir, "  store i1 false, ptr %zf, align 1").unwrap();
				writeln!(self.ir, "  store i1 false, ptr %af, align 1").unwrap();
				writeln!(self.ir, "  store i1 false, ptr %pf, align 1").unwrap();
			}
			_ => unreachable!(),
		}
	}

	fn emit_bit_test(&mut self, instr: &Instruction) {
		let m = instr.mnemonic();
		let w = op_width(instr, 0);
		let ty = ir_ty(w);
		let bits = w.bits();
		let is_imm = instr.op1_kind() != OpKind::Register;
		let raw_idx = if is_imm {
			let b = self.read_op(instr, 1, Width::B8);
			let z = self.next_tmp();
			writeln!(self.ir, "  {z} = zext i8 {b} to i32").unwrap();
			z
		} else {
			let r = self.read_op(instr, 1, w);
			if w == Width::B32 {
				r
			} else {
				let s = self.next_tmp();
				writeln!(self.ir, "  {s} = sext {ty} {r} to i32").unwrap();
				s
			}
		};

		let bit_idx32 = self.next_tmp();
		writeln!(self.ir, "  {bit_idx32} = and i32 {raw_idx}, {}", bits - 1).unwrap();
		let bit_idx = if w == Width::B32 {
			bit_idx32
		} else {
			let t = self.next_tmp();
			writeln!(self.ir, "  {t} = trunc i32 {bit_idx32} to {ty}").unwrap();
			t
		};
		let mask = self.next_tmp();
		writeln!(self.ir, "  {mask} = shl {ty} 1, {bit_idx}").unwrap();

		let addr = if instr.op0_kind() == OpKind::Memory {
			let mut ea = self.compute_ea(instr);
			if !is_imm {
				let shift = bits.trailing_zeros();
				let woff = self.next_tmp();
				let boff = self.next_tmp();
				let sum = self.next_tmp();
				writeln!(self.ir, "  {woff} = ashr i32 {raw_idx}, {shift}").unwrap();
				writeln!(
					self.ir,
					"  {boff} = shl i32 {woff}, {}",
					(bits / 8).trailing_zeros()
				)
				.unwrap();
				writeln!(self.ir, "  {sum} = add i32 {ea}, {boff}").unwrap();
				ea = sum;
			}
			Some(ea)
		} else {
			None
		};

		let val = match &addr {
			Some(a) => self.load_mem(a, w),
			None => self.read_reg(instr.op0_register(), w),
		};
		let tested = self.next_tmp();
		let cf = self.next_tmp();
		writeln!(self.ir, "  {tested} = and {ty} {val}, {mask}").unwrap();
		writeln!(self.ir, "  {cf} = icmp ne {ty} {tested}, 0").unwrap();
		writeln!(self.ir, "  store i1 {cf}, ptr %cf, align 1").unwrap();

		let updated = match m {
			Mnemonic::Bt => None,
			Mnemonic::Bts => {
				let r = self.next_tmp();
				writeln!(self.ir, "  {r} = or {ty} {val}, {mask}").unwrap();
				Some(r)
			}
			Mnemonic::Btr => {
				let nm = self.next_tmp();
				let r = self.next_tmp();
				writeln!(self.ir, "  {nm} = xor {ty} {mask}, -1").unwrap();
				writeln!(self.ir, "  {r} = and {ty} {val}, {nm}").unwrap();
				Some(r)
			}
			Mnemonic::Btc => {
				let r = self.next_tmp();
				writeln!(self.ir, "  {r} = xor {ty} {val}, {mask}").unwrap();
				Some(r)
			}
			_ => unreachable!(),
		};
		if let Some(new_val) = updated {
			match &addr {
				Some(a) => self.store_mem(a, w, &new_val),
				None => self.write_reg(instr.op0_register(), w, &new_val),
			}
		}
	}

	fn emit_bit_scan(&mut self, instr: &Instruction) {
		let is_fwd = instr.mnemonic() == Mnemonic::Bsf;
		let w = op_width(instr, 0);
		let ty = ir_ty(w);
		let bits = w.bits();
		let src = self.read_op(instr, 1, w);
		let is_zero = self.next_tmp();
		let nz_lbl = self.next_lbl("bs_nz");
		let done_lbl = self.next_lbl("bs_done");
		writeln!(self.ir, "  {is_zero} = icmp eq {ty} {src}, 0").unwrap();
		writeln!(self.ir, "  store i1 {is_zero}, ptr %zf, align 1").unwrap();
		writeln!(
			self.ir,
			"  br i1 {is_zero}, label %{done_lbl}, label %{nz_lbl}"
		)
		.unwrap();

		writeln!(self.ir, "{nz_lbl}:").unwrap();
		let idx = if is_fwd {
			let t = self.next_tmp();
			writeln!(
				self.ir,
				"  {t} = call {ty} @llvm.cttz.i{bits}({ty} {src}, i1 true)"
			)
			.unwrap();
			t
		} else {
			let lz = self.next_tmp();
			let t = self.next_tmp();
			writeln!(
				self.ir,
				"  {lz} = call {ty} @llvm.ctlz.i{bits}({ty} {src}, i1 true)"
			)
			.unwrap();
			writeln!(self.ir, "  {t} = sub {ty} {}, {lz}", bits - 1).unwrap();
			t
		};
		self.write_op(instr, 0, w, &idx);
		writeln!(self.ir, "  br label %{done_lbl}").unwrap();
		writeln!(self.ir, "{done_lbl}:").unwrap();
	}

	fn emit_sse(&mut self, instr: &Instruction) {
		let m = instr.mnemonic();
		match m {
			Mnemonic::Movss => {
				if instr.op0_kind() == OpKind::Memory {
					let addr = self.compute_ea(instr);
					let p = self.xmm_ptr(instr.op1_register(), 0);
					let v = self.next_tmp();
					writeln!(self.ir, "  {v} = load i32, ptr {p}, align 4").unwrap();
					self.store_mem(&addr, Width::B32, &v);
				} else if instr.op1_kind() == OpKind::Memory {
					let addr = self.compute_ea(instr);
					let v = self.load_mem(&addr, Width::B32);
					let dst = instr.op0_register();
					let p0 = self.xmm_ptr(dst, 0);
					writeln!(self.ir, "  store i32 {v}, ptr {p0}, align 4").unwrap();
					for lane in 1..4 {
						let pl = self.xmm_ptr(dst, lane * 4);
						writeln!(self.ir, "  store i32 0, ptr {pl}, align 4").unwrap();
					}
				} else {
					let s = self.xmm_ptr(instr.op1_register(), 0);
					let d = self.xmm_ptr(instr.op0_register(), 0);
					let v = self.next_tmp();
					writeln!(self.ir, "  {v} = load i32, ptr {s}, align 4").unwrap();
					writeln!(self.ir, "  store i32 {v}, ptr {d}, align 4").unwrap();
				}
			}
			Mnemonic::Movsd => {
				if instr.op0_kind() == OpKind::Memory {
					let addr = self.compute_ea(instr);
					let p = self.xmm_ptr(instr.op1_register(), 0);
					let v = self.next_tmp();
					writeln!(self.ir, "  {v} = load i64, ptr {p}, align 8").unwrap();
					writeln!(
						self.ir,
						"  call void @g_st64(ptr %mem, i32 {addr}, i64 {v})"
					)
					.unwrap();
				} else if instr.op1_kind() == OpKind::Memory {
					let addr = self.compute_ea(instr);
					let v = self.next_tmp();
					writeln!(self.ir, "  {v} = call i64 @g_ld64(ptr %mem, i32 {addr})").unwrap();
					let dst = instr.op0_register();
					let p0 = self.xmm_ptr(dst, 0);
					let p1 = self.xmm_ptr(dst, 8);
					writeln!(self.ir, "  store i64 {v}, ptr {p0}, align 8").unwrap();
					writeln!(self.ir, "  store i64 0, ptr {p1}, align 8").unwrap();
				} else {
					let s = self.xmm_ptr(instr.op1_register(), 0);
					let d = self.xmm_ptr(instr.op0_register(), 0);
					let v = self.next_tmp();
					writeln!(self.ir, "  {v} = load i64, ptr {s}, align 8").unwrap();
					writeln!(self.ir, "  store i64 {v}, ptr {d}, align 8").unwrap();
				}
			}
			Mnemonic::Addss | Mnemonic::Subss | Mnemonic::Mulss | Mnemonic::Divss => {
				let a = self.load_f32_op(instr, 0);
				let b = self.load_f32_op(instr, 1);
				let op = match m {
					Mnemonic::Addss => "fadd",
					Mnemonic::Subss => "fsub",
					Mnemonic::Mulss => "fmul",
					Mnemonic::Divss => "fdiv",
					_ => unreachable!(),
				};
				let r = self.next_tmp();
				let d = self.xmm_ptr(instr.op0_register(), 0);
				writeln!(self.ir, "  {r} = {op} float {a}, {b}").unwrap();
				writeln!(self.ir, "  store float {r}, ptr {d}, align 4").unwrap();
			}
			Mnemonic::Addsd | Mnemonic::Subsd | Mnemonic::Mulsd | Mnemonic::Divsd => {
				let a = self.load_f64_op(instr, 0);
				let b = self.load_f64_op(instr, 1);
				let op = match m {
					Mnemonic::Addsd => "fadd",
					Mnemonic::Subsd => "fsub",
					Mnemonic::Mulsd => "fmul",
					Mnemonic::Divsd => "fdiv",
					_ => unreachable!(),
				};
				let r = self.next_tmp();
				let d = self.xmm_ptr(instr.op0_register(), 0);
				writeln!(self.ir, "  {r} = {op} double {a}, {b}").unwrap();
				writeln!(self.ir, "  store double {r}, ptr {d}, align 8").unwrap();
			}
			Mnemonic::Minss | Mnemonic::Maxss => {
				let a = self.load_f32_op(instr, 0);
				let b = self.load_f32_op(instr, 1);
				let pred = if m == Mnemonic::Minss { "olt" } else { "ogt" };
				let cmp = self.next_tmp();
				let r = self.next_tmp();
				let d = self.xmm_ptr(instr.op0_register(), 0);
				writeln!(self.ir, "  {cmp} = fcmp {pred} float {a}, {b}").unwrap();
				writeln!(self.ir, "  {r} = select i1 {cmp}, float {a}, float {b}").unwrap();
				writeln!(self.ir, "  store float {r}, ptr {d}, align 4").unwrap();
			}
			Mnemonic::Minsd | Mnemonic::Maxsd => {
				let a = self.load_f64_op(instr, 0);
				let b = self.load_f64_op(instr, 1);
				let pred = if m == Mnemonic::Minsd { "olt" } else { "ogt" };
				let cmp = self.next_tmp();
				let r = self.next_tmp();
				let d = self.xmm_ptr(instr.op0_register(), 0);
				writeln!(self.ir, "  {cmp} = fcmp {pred} double {a}, {b}").unwrap();
				writeln!(self.ir, "  {r} = select i1 {cmp}, double {a}, double {b}").unwrap();
				writeln!(self.ir, "  store double {r}, ptr {d}, align 8").unwrap();
			}
			Mnemonic::Ucomiss | Mnemonic::Comiss | Mnemonic::Ucomisd | Mnemonic::Comisd => {
				let is_f32 = matches!(m, Mnemonic::Ucomiss | Mnemonic::Comiss);
				let (ty, a, b) = if is_f32 {
					(
						"float",
						self.load_f32_op(instr, 0),
						self.load_f32_op(instr, 1),
					)
				} else {
					(
						"double",
						self.load_f64_op(instr, 0),
						self.load_f64_op(instr, 1),
					)
				};
				let uno = self.next_tmp();
				let oeq = self.next_tmp();
				let olt = self.next_tmp();
				let zf = self.next_tmp();
				let cf = self.next_tmp();
				writeln!(self.ir, "  {uno} = fcmp uno {ty} {a}, {b}").unwrap();
				writeln!(self.ir, "  {oeq} = fcmp oeq {ty} {a}, {b}").unwrap();
				writeln!(self.ir, "  {olt} = fcmp olt {ty} {a}, {b}").unwrap();
				writeln!(self.ir, "  {zf} = or i1 {uno}, {oeq}").unwrap();
				writeln!(self.ir, "  {cf} = or i1 {uno}, {olt}").unwrap();
				writeln!(self.ir, "  store i1 {zf}, ptr %zf, align 1").unwrap();
				writeln!(self.ir, "  store i1 {uno}, ptr %pf, align 1").unwrap();
				writeln!(self.ir, "  store i1 {cf}, ptr %cf, align 1").unwrap();
				writeln!(self.ir, "  store i1 false, ptr %of, align 1").unwrap();
				writeln!(self.ir, "  store i1 false, ptr %sf, align 1").unwrap();
				writeln!(self.ir, "  store i1 false, ptr %af, align 1").unwrap();
			}
			Mnemonic::Cvtss2sd => {
				let a = self.load_f32_op(instr, 1);
				let r = self.next_tmp();
				let d = self.xmm_ptr(instr.op0_register(), 0);
				writeln!(self.ir, "  {r} = fpext float {a} to double").unwrap();
				writeln!(self.ir, "  store double {r}, ptr {d}, align 8").unwrap();
			}
			Mnemonic::Cvtsd2ss => {
				let a = self.load_f64_op(instr, 1);
				let r = self.next_tmp();
				let d = self.xmm_ptr(instr.op0_register(), 0);
				writeln!(self.ir, "  {r} = fptrunc double {a} to float").unwrap();
				writeln!(self.ir, "  store float {r}, ptr {d}, align 4").unwrap();
			}
			Mnemonic::Cvtsi2ss => {
				let v = self.read_op(instr, 1, Width::B32);
				let r = self.next_tmp();
				let d = self.xmm_ptr(instr.op0_register(), 0);
				writeln!(self.ir, "  {r} = sitofp i32 {v} to float").unwrap();
				writeln!(self.ir, "  store float {r}, ptr {d}, align 4").unwrap();
			}
			Mnemonic::Cvtsi2sd => {
				let v = self.read_op(instr, 1, Width::B32);
				let r = self.next_tmp();
				let d = self.xmm_ptr(instr.op0_register(), 0);
				writeln!(self.ir, "  {r} = sitofp i32 {v} to double").unwrap();
				writeln!(self.ir, "  store double {r}, ptr {d}, align 8").unwrap();
			}
			Mnemonic::Cvttss2si | Mnemonic::Cvttsd2si => {
				let f64_v = if m == Mnemonic::Cvttss2si {
					let f32_v = self.load_f32_op(instr, 1);
					let ext = self.next_tmp();
					writeln!(self.ir, "  {ext} = fpext float {f32_v} to double").unwrap();
					ext
				} else {
					self.load_f64_op(instr, 1)
				};
				// Guard `fptosi` against out-of-range / NaN (which is poison in
				// LLVM) and return x86's `0x8000_0000` integer indefinite
				// value.
				let ge_min = self.next_tmp();
				let lt_max = self.next_tmp();
				let in_rng = self.next_tmp();
				let ok_lbl = self.next_lbl("cvt_ok");
				let oor_lbl = self.next_lbl("cvt_oor");
				let join_lbl = self.next_lbl("cvt_join");
				writeln!(
					self.ir,
					"  {ge_min} = fcmp oge double {f64_v}, -2.1474836480000000e+09"
				)
				.unwrap();
				writeln!(
					self.ir,
					"  {lt_max} = fcmp olt double {f64_v}, 2.1474836480000000e+09"
				)
				.unwrap();
				writeln!(self.ir, "  {in_rng} = and i1 {ge_min}, {lt_max}").unwrap();
				writeln!(
					self.ir,
					"  br i1 {in_rng}, label %{ok_lbl}, label %{oor_lbl}"
				)
				.unwrap();
				writeln!(self.ir, "{ok_lbl}:").unwrap();
				let conv = self.next_tmp();
				writeln!(self.ir, "  {conv} = fptosi double {f64_v} to i32").unwrap();
				writeln!(self.ir, "  br label %{join_lbl}").unwrap();
				writeln!(self.ir, "{oor_lbl}:").unwrap();
				writeln!(self.ir, "  br label %{join_lbl}").unwrap();
				writeln!(self.ir, "{join_lbl}:").unwrap();
				let res = self.next_tmp();
				writeln!(
					self.ir,
					"  {res} = phi i32 [ {conv}, %{ok_lbl} ], [ -2147483648, %{oor_lbl} ]"
				)
				.unwrap();
				self.write_reg(instr.op0_register(), Width::B32, &res);
			}
			Mnemonic::Movaps
			| Mnemonic::Movups
			| Mnemonic::Movapd
			| Mnemonic::Movupd
			| Mnemonic::Movdqa
			| Mnemonic::Movdqu => {
				if instr.op0_kind() == OpKind::Memory {
					let addr = self.compute_ea(instr);
					for lane in 0..4 {
						let p = self.xmm_ptr(instr.op1_register(), lane * 4);
						let v = self.next_tmp();
						writeln!(self.ir, "  {v} = load i32, ptr {p}, align 4").unwrap();
						let a = if lane == 0 {
							addr.clone()
						} else {
							let t = self.next_tmp();
							writeln!(self.ir, "  {t} = add i32 {addr}, {}", lane * 4).unwrap();
							t
						};
						self.store_mem(&a, Width::B32, &v);
					}
				} else if instr.op1_kind() == OpKind::Memory {
					let addr = self.compute_ea(instr);
					let mut lanes = Vec::with_capacity(4);
					for lane in 0..4 {
						let a = if lane == 0 {
							addr.clone()
						} else {
							let t = self.next_tmp();
							writeln!(self.ir, "  {t} = add i32 {addr}, {}", lane * 4).unwrap();
							t
						};
						lanes.push(self.load_mem(&a, Width::B32));
					}
					for (lane, v) in lanes.iter().enumerate() {
						let p = self.xmm_ptr(instr.op0_register(), lane * 4);
						writeln!(self.ir, "  store i32 {v}, ptr {p}, align 4").unwrap();
					}
				} else {
					for lane in 0..4 {
						let s = self.xmm_ptr(instr.op1_register(), lane * 4);
						let d = self.xmm_ptr(instr.op0_register(), lane * 4);
						let v = self.next_tmp();
						writeln!(self.ir, "  {v} = load i32, ptr {s}, align 4").unwrap();
						writeln!(self.ir, "  store i32 {v}, ptr {d}, align 4").unwrap();
					}
				}
			}
			Mnemonic::Movd => {
				if is_xmm(instr.op0_register()) {
					let v = self.read_op(instr, 1, Width::B32);
					let dst = instr.op0_register();
					let p0 = self.xmm_ptr(dst, 0);
					writeln!(self.ir, "  store i32 {v}, ptr {p0}, align 4").unwrap();
					for lane in 1..4 {
						let pl = self.xmm_ptr(dst, lane * 4);
						writeln!(self.ir, "  store i32 0, ptr {pl}, align 4").unwrap();
					}
				} else {
					let s = self.xmm_ptr(instr.op1_register(), 0);
					let v = self.next_tmp();
					writeln!(self.ir, "  {v} = load i32, ptr {s}, align 4").unwrap();
					self.write_op(instr, 0, Width::B32, &v);
				}
			}
			Mnemonic::Movq => {
				if instr.op0_kind() == OpKind::Memory {
					let addr = self.compute_ea(instr);
					let s = self.xmm_ptr(instr.op1_register(), 0);
					let v = self.next_tmp();
					writeln!(self.ir, "  {v} = load i64, ptr {s}, align 8").unwrap();
					writeln!(
						self.ir,
						"  call void @g_st64(ptr %mem, i32 {addr}, i64 {v})"
					)
					.unwrap();
				} else {
					let v = if instr.op1_kind() == OpKind::Memory {
						let addr = self.compute_ea(instr);
						let t = self.next_tmp();
						writeln!(self.ir, "  {t} = call i64 @g_ld64(ptr %mem, i32 {addr})")
							.unwrap();
						t
					} else {
						let s = self.xmm_ptr(instr.op1_register(), 0);
						let t = self.next_tmp();
						writeln!(self.ir, "  {t} = load i64, ptr {s}, align 8").unwrap();
						t
					};
					let dst = instr.op0_register();
					let p0 = self.xmm_ptr(dst, 0);
					let p1 = self.xmm_ptr(dst, 8);
					writeln!(self.ir, "  store i64 {v}, ptr {p0}, align 8").unwrap();
					writeln!(self.ir, "  store i64 0, ptr {p1}, align 8").unwrap();
				}
			}
			Mnemonic::Xorps
			| Mnemonic::Xorpd
			| Mnemonic::Pxor
			| Mnemonic::Andps
			| Mnemonic::Andpd
			| Mnemonic::Pand
			| Mnemonic::Orps
			| Mnemonic::Orpd
			| Mnemonic::Por => {
				let op = match m {
					Mnemonic::Xorps | Mnemonic::Xorpd | Mnemonic::Pxor => "xor",
					Mnemonic::Andps | Mnemonic::Andpd | Mnemonic::Pand => "and",
					Mnemonic::Orps | Mnemonic::Orpd | Mnemonic::Por => "or",
					_ => unreachable!(),
				};
				let dst = instr.op0_register();
				if instr.op1_kind() == OpKind::Memory {
					let addr = self.compute_ea(instr);
					let mut rhs = Vec::with_capacity(4);
					for lane in 0..4 {
						let a = if lane == 0 {
							addr.clone()
						} else {
							let t = self.next_tmp();
							writeln!(self.ir, "  {t} = add i32 {addr}, {}", lane * 4).unwrap();
							t
						};
						rhs.push(self.load_mem(&a, Width::B32));
					}
					for (lane, rv) in rhs.iter().enumerate() {
						let p = self.xmm_ptr(dst, lane * 4);
						let lv = self.next_tmp();
						let res = self.next_tmp();
						writeln!(self.ir, "  {lv} = load i32, ptr {p}, align 4").unwrap();
						writeln!(self.ir, "  {res} = {op} i32 {lv}, {rv}").unwrap();
						writeln!(self.ir, "  store i32 {res}, ptr {p}, align 4").unwrap();
					}
				} else {
					let src = instr.op1_register();
					for lane in 0..4 {
						let dp = self.xmm_ptr(dst, lane * 4);
						let sp = self.xmm_ptr(src, lane * 4);
						let lv = self.next_tmp();
						let rv = self.next_tmp();
						let res = self.next_tmp();
						writeln!(self.ir, "  {lv} = load i32, ptr {dp}, align 4").unwrap();
						writeln!(self.ir, "  {rv} = load i32, ptr {sp}, align 4").unwrap();
						writeln!(self.ir, "  {res} = {op} i32 {lv}, {rv}").unwrap();
						writeln!(self.ir, "  store i32 {res}, ptr {dp}, align 4").unwrap();
					}
				}
			}
			_ => unreachable!("unexpected mnemonic in lift_sse: {m:?}"),
		}
	}
}

#[inline]
const fn ir_ty(w: Width) -> &'static str {
	match w {
		Width::B8 => "i8",
		Width::B16 => "i16",
		Width::B32 => "i32",
	}
}

fn op_width(instr: &Instruction, idx: u32) -> Width {
	match instr.op_kind(idx) {
		OpKind::Register => reg_width(instr.op_register(idx)),
		OpKind::Memory => match instr.memory_size() {
			MemorySize::UInt8 | MemorySize::Int8 => Width::B8,
			MemorySize::UInt16 | MemorySize::Int16 => Width::B16,
			_ => Width::B32,
		},
		OpKind::Immediate8 | OpKind::Immediate8_2nd => Width::B8,
		OpKind::Immediate16 => Width::B16,
		_ => Width::B32,
	}
}

fn reg_width(reg: Register) -> Width {
	match reg {
		Register::AL
		| Register::CL
		| Register::DL
		| Register::BL
		| Register::AH
		| Register::CH
		| Register::DH
		| Register::BH => Width::B8,
		Register::AX
		| Register::CX
		| Register::DX
		| Register::BX
		| Register::SP
		| Register::BP
		| Register::SI
		| Register::DI => Width::B16,
		_ => Width::B32,
	}
}

fn reg_base_idx(reg: Register) -> Option<usize> {
	Some(match reg {
		Register::AL | Register::AH | Register::AX | Register::EAX => REG_EAX,
		Register::CL | Register::CH | Register::CX | Register::ECX => REG_ECX,
		Register::DL | Register::DH | Register::DX | Register::EDX => REG_EDX,
		Register::BL | Register::BH | Register::BX | Register::EBX => REG_EBX,
		Register::SP | Register::ESP => REG_ESP,
		Register::BP | Register::EBP => REG_EBP,
		Register::SI | Register::ESI => REG_ESI,
		Register::DI | Register::EDI => REG_EDI,
		_ => return None,
	})
}

fn is_high_byte(reg: Register) -> bool {
	matches!(
		reg,
		Register::AH | Register::CH | Register::DH | Register::BH
	)
}

fn is_xmm(reg: Register) -> bool {
	matches!(
		reg,
		Register::XMM0
			| Register::XMM1
			| Register::XMM2
			| Register::XMM3
			| Register::XMM4
			| Register::XMM5
			| Register::XMM6
			| Register::XMM7
	)
}

fn xmm_index(reg: Register) -> usize {
	match reg {
		Register::XMM0 => 0,
		Register::XMM1 => 1,
		Register::XMM2 => 2,
		Register::XMM3 => 3,
		Register::XMM4 => 4,
		Register::XMM5 => 5,
		Register::XMM6 => 6,
		Register::XMM7 => 7,
		_ => unreachable!("expected XMM0..XMM7, got {reg:?}"),
	}
}

fn jcc_cc(m: Mnemonic) -> Option<u8> {
	Some(match m {
		Mnemonic::Jo => 0,
		Mnemonic::Jno => 1,
		Mnemonic::Jb => 2,
		Mnemonic::Jae => 3,
		Mnemonic::Je => 4,
		Mnemonic::Jne => 5,
		Mnemonic::Jbe => 6,
		Mnemonic::Ja => 7,
		Mnemonic::Js => 8,
		Mnemonic::Jns => 9,
		Mnemonic::Jp => 10,
		Mnemonic::Jnp => 11,
		Mnemonic::Jl => 12,
		Mnemonic::Jge => 13,
		Mnemonic::Jle => 14,
		Mnemonic::Jg => 15,
		_ => return None,
	})
}

fn cmov_cc(m: Mnemonic) -> Option<u8> {
	Some(match m {
		Mnemonic::Cmovo => 0,
		Mnemonic::Cmovno => 1,
		Mnemonic::Cmovb => 2,
		Mnemonic::Cmovae => 3,
		Mnemonic::Cmove => 4,
		Mnemonic::Cmovne => 5,
		Mnemonic::Cmovbe => 6,
		Mnemonic::Cmova => 7,
		Mnemonic::Cmovs => 8,
		Mnemonic::Cmovns => 9,
		Mnemonic::Cmovp => 10,
		Mnemonic::Cmovnp => 11,
		Mnemonic::Cmovl => 12,
		Mnemonic::Cmovge => 13,
		Mnemonic::Cmovle => 14,
		Mnemonic::Cmovg => 15,
		_ => return None,
	})
}

fn setcc_cc(m: Mnemonic) -> Option<u8> {
	Some(match m {
		Mnemonic::Seto => 0,
		Mnemonic::Setno => 1,
		Mnemonic::Setb => 2,
		Mnemonic::Setae => 3,
		Mnemonic::Sete => 4,
		Mnemonic::Setne => 5,
		Mnemonic::Setbe => 6,
		Mnemonic::Seta => 7,
		Mnemonic::Sets => 8,
		Mnemonic::Setns => 9,
		Mnemonic::Setp => 10,
		Mnemonic::Setnp => 11,
		Mnemonic::Setl => 12,
		Mnemonic::Setge => 13,
		Mnemonic::Setle => 14,
		Mnemonic::Setg => 15,
		_ => return None,
	})
}

fn imm_byte_len(instr: &Instruction) -> u32 {
	let mut total = 0u32;
	for i in 0..instr.op_count() {
		total += match instr.op_kind(i) {
			OpKind::Immediate8
			| OpKind::Immediate8_2nd
			| OpKind::Immediate8to16
			| OpKind::Immediate8to32 => 1,
			OpKind::Immediate16 => 2,
			OpKind::Immediate32 => 4,
			_ => 0,
		};
	}
	total
}

/// Checks whether the instruction's trailing 32-bit immediate sits at an
/// `IMAGE_REL_BASED_HIGHLOW` relocation address.
fn has_imm32_reloc(instr: &Instruction, relocs: &BTreeSet<u32>) -> bool {
	let imm_va = instr.next_ip32().wrapping_sub(4);
	relocs.contains(&imm_va)
}

/// Checks whether the instruction's 32-bit memory displacement sits at an
/// `IMAGE_REL_BASED_HIGHLOW` relocation address. In 32-bit x86 encoding, a
/// displacement always precedes any immediate bytes.
fn has_disp_reloc(instr: &Instruction, relocs: &BTreeSet<u32>) -> bool {
	if instr.memory_displ_size() < 4 {
		return false;
	}
	let disp_va = instr
		.next_ip32()
		.wrapping_sub(imm_byte_len(instr))
		.wrapping_sub(4);
	relocs.contains(&disp_va)
}
