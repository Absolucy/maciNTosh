// SPDX-License-Identifier: GPL-2.0-only

use crate::{
	aot::pe::PeImage,
	cpu::fpu::is_x87_store,
	jit::compile::{supports_block_string, supports_cmpxchg8b, supports_x87},
	nt4::{BOP_UNSIMULATE, BOPFL_ENDCODE},
};
use iced_x86::{Decoder, DecoderOptions, Instruction, MemorySize, Mnemonic, OpKind, Register};
use std::{
	collections::{BTreeMap, BTreeSet, VecDeque},
	vec::Vec,
};

const MAX_FUNC_INSNS: usize = 4096;
/// Block AOT does not build LLVM IR, so large switch-heavy functions like
/// BYOND's ~52 KiB DM bytecode VM can be discovered completely.
const MAX_BLOCK_FUNC_INSNS: usize = 65536;
const MAX_TABLE_ENTRIES: usize = 1024;

#[derive(Clone, Copy, Debug)]
pub enum CfgStep {
	Insn(Instruction),
	Unsupported {
		ip: u32,
		next_ip: u32,
	},
	Bop {
		addr: u32,
		bop_num: u8,
		end_code: bool,
	},
}

#[derive(Debug)]
pub struct CfgBlock {
	pub start_eip: u32,
	pub steps: Vec<CfgStep>,
	pub fallthrough: Option<u32>,
}

#[derive(Debug)]
pub struct CfgFunction {
	pub entry_eip: u32,
	pub resume_eips: BTreeSet<u32>,
	pub blocks: BTreeMap<u32, CfgBlock>,
	/// Per-instruction targets discovered from `jmp [table + reg*4]` switch
	/// tables.
	pub switch_tables: BTreeMap<u32, Vec<u32>>,
	pub uses_seh: bool,
	pub needs_mxcsr_guard: bool,
}

#[derive(Debug)]
pub struct DiscoveredProgram {
	pub functions: BTreeMap<u32, CfgFunction>,
	pub highlow_relocs: BTreeSet<u32>,
	pub skipped_seh: usize,
	pub skipped_empty: usize,
	pub skipped_invalid_speculative: usize,
}

/// Checks whether `instr` is supported by our LLVM IR lifter.
/// Matches the safe core integer + control-flow + scalar SSE/SSE2 subset
/// Returns whether `instr` is lifted directly into LLVM IR by `wx86-aot`
/// (excluding x87, packed SIMD, INT, CPUID, RDTSC, and `SQRTSS`/`SQRTSD`
/// since PPC604/G3/G4 lack hardware `fsqrt`).
#[must_use]
pub fn is_lifted_insn(instr: &Instruction) -> bool {
	if instr.segment_prefix() != Register::None
		&& instr.segment_prefix() != Register::FS
		&& instr.segment_prefix() != Register::DS
		&& instr.segment_prefix() != Register::SS
		&& instr.segment_prefix() != Register::ES
		&& instr.segment_prefix() != Register::CS
	{
		return false;
	}
	let m = instr.mnemonic();
	if instr.has_rep_prefix() {
		return instr.segment_prefix() == Register::None
			&& matches!(
				m,
				Mnemonic::Movsb | Mnemonic::Movsd | Mnemonic::Stosb | Mnemonic::Stosd
			);
	}
	if instr.has_repne_prefix() {
		return instr.segment_prefix() == Register::None && m == Mnemonic::Scasb;
	}
	if instr.has_lock_prefix() {
		let is_m32 = instr.op0_kind() == OpKind::Memory
			&& matches!(instr.memory_size(), MemorySize::UInt32 | MemorySize::Int32);
		return match m {
			Mnemonic::Inc | Mnemonic::Dec | Mnemonic::Add | Mnemonic::Sub => {
				is_m32 && operands_supported(instr)
			}
			Mnemonic::Xadd | Mnemonic::Cmpxchg => {
				is_m32 && instr.op1_kind() == OpKind::Register && operands_supported(instr)
			}
			Mnemonic::Xchg => {
				((is_m32 && instr.op1_kind() == OpKind::Register)
					|| (instr.op0_kind() == OpKind::Register
						&& instr.op1_kind() == OpKind::Memory
						&& matches!(instr.memory_size(), MemorySize::UInt32 | MemorySize::Int32)))
					&& operands_supported(instr)
			}
			_ => false,
		};
	}
	if matches!(
		m,
		Mnemonic::Mov
			| Mnemonic::Movzx
			| Mnemonic::Movsx
			| Mnemonic::Lea
			| Mnemonic::Xchg
			| Mnemonic::Bswap
			| Mnemonic::Cdq
			| Mnemonic::Cwde
			| Mnemonic::Cbw
			| Mnemonic::Cwd
			| Mnemonic::Nop
			| Mnemonic::Add
			| Mnemonic::Adc
			| Mnemonic::Sub
			| Mnemonic::Sbb
			| Mnemonic::Cmp
			| Mnemonic::Inc
			| Mnemonic::Dec
			| Mnemonic::Neg
			| Mnemonic::And
			| Mnemonic::Or
			| Mnemonic::Xor
			| Mnemonic::Test
			| Mnemonic::Not
			| Mnemonic::Shl
			| Mnemonic::Sal
			| Mnemonic::Shr
			| Mnemonic::Sar
			| Mnemonic::Rol
			| Mnemonic::Ror
			| Mnemonic::Shld
			| Mnemonic::Shrd
			| Mnemonic::Imul
			| Mnemonic::Mul
			| Mnemonic::Bt
			| Mnemonic::Bts
			| Mnemonic::Btr
			| Mnemonic::Btc
			| Mnemonic::Bsf
			| Mnemonic::Bsr
			| Mnemonic::Clc
			| Mnemonic::Stc
			| Mnemonic::Cmc
			| Mnemonic::Cld
			| Mnemonic::Std
			| Mnemonic::Lahf
			| Mnemonic::Sahf
			| Mnemonic::Leave
			| Mnemonic::Pushad
			| Mnemonic::Popad
			| Mnemonic::Pushfd
			| Mnemonic::Popfd
			| Mnemonic::Cmovo
			| Mnemonic::Cmovno
			| Mnemonic::Cmovb
			| Mnemonic::Cmovae
			| Mnemonic::Cmove
			| Mnemonic::Cmovne
			| Mnemonic::Cmovbe
			| Mnemonic::Cmova
			| Mnemonic::Cmovs
			| Mnemonic::Cmovns
			| Mnemonic::Cmovp
			| Mnemonic::Cmovnp
			| Mnemonic::Cmovl
			| Mnemonic::Cmovge
			| Mnemonic::Cmovle
			| Mnemonic::Cmovg
			| Mnemonic::Seto
			| Mnemonic::Setno
			| Mnemonic::Setb
			| Mnemonic::Setae
			| Mnemonic::Sete
			| Mnemonic::Setne
			| Mnemonic::Setbe
			| Mnemonic::Seta
			| Mnemonic::Sets
			| Mnemonic::Setns
			| Mnemonic::Setp
			| Mnemonic::Setnp
			| Mnemonic::Setl
			| Mnemonic::Setge
			| Mnemonic::Setle
			| Mnemonic::Setg
			| Mnemonic::Jo
			| Mnemonic::Jno
			| Mnemonic::Jb
			| Mnemonic::Jae
			| Mnemonic::Je
			| Mnemonic::Jne
			| Mnemonic::Jbe
			| Mnemonic::Ja
			| Mnemonic::Js
			| Mnemonic::Jns
			| Mnemonic::Jp
			| Mnemonic::Jnp
			| Mnemonic::Jl
			| Mnemonic::Jge
			| Mnemonic::Jle
			| Mnemonic::Jg
			| Mnemonic::Jecxz
			| Mnemonic::Loop
			| Mnemonic::Loope
			| Mnemonic::Loopne
	) {
		return operands_supported(instr);
	}
	match m {
		Mnemonic::Xadd | Mnemonic::Cmpxchg => {
			instr.op0_kind() == OpKind::Memory
				&& instr.op1_kind() == OpKind::Register
				&& matches!(instr.memory_size(), MemorySize::UInt32 | MemorySize::Int32)
				&& operands_supported(instr)
		}
		Mnemonic::Div | Mnemonic::Idiv => {
			let is_32 = match instr.op0_kind() {
				OpKind::Register => matches!(
					instr.op0_register(),
					Register::EAX
						| Register::ECX
						| Register::EDX
						| Register::EBX
						| Register::ESP
						| Register::EBP
						| Register::ESI
						| Register::EDI
				),
				OpKind::Memory => {
					matches!(instr.memory_size(), MemorySize::UInt32 | MemorySize::Int32)
				}
				_ => false,
			};
			is_32 && operands_supported(instr)
		}
		Mnemonic::Push | Mnemonic::Pop => {
			if instr.op0_kind() == OpKind::Register && is_seg_reg(instr.op0_register()) {
				return false;
			}
			// Only 32-bit stack push/pop.
			let is_16 = match instr.op0_kind() {
				OpKind::Register => matches!(
					instr.op0_register(),
					Register::AX
						| Register::CX
						| Register::DX
						| Register::BX
						| Register::SP
						| Register::BP
						| Register::SI
						| Register::DI
				),
				OpKind::Memory => {
					matches!(instr.memory_size(), MemorySize::UInt16 | MemorySize::Int16)
				}
				OpKind::Immediate16 | OpKind::Immediate8to16 => true,
				_ => instr.code_size() == iced_x86::CodeSize::Code16,
			};
			!is_16 && operands_supported(instr)
		}
		Mnemonic::Jmp | Mnemonic::Call => {
			matches!(
				instr.op0_kind(),
				OpKind::NearBranch32 | OpKind::Register | OpKind::Memory
			) && operands_supported(instr)
		}
		Mnemonic::Ret => instr.op_count() == 0 || instr.op0_kind() == OpKind::Immediate16,
		// Scalar SSE / SSE2
		Mnemonic::Movss
		| Mnemonic::Movsd
		| Mnemonic::Addss
		| Mnemonic::Subss
		| Mnemonic::Mulss
		| Mnemonic::Divss
		| Mnemonic::Minss
		| Mnemonic::Maxss
		| Mnemonic::Addsd
		| Mnemonic::Subsd
		| Mnemonic::Mulsd
		| Mnemonic::Divsd
		| Mnemonic::Minsd
		| Mnemonic::Maxsd
		| Mnemonic::Ucomiss
		| Mnemonic::Comiss
		| Mnemonic::Ucomisd
		| Mnemonic::Comisd
		| Mnemonic::Cvtss2sd
		| Mnemonic::Cvtsd2ss
		| Mnemonic::Cvtsi2ss
		| Mnemonic::Cvtsi2sd
		| Mnemonic::Cvttss2si
		| Mnemonic::Cvttsd2si
		| Mnemonic::Movaps
		| Mnemonic::Movups
		| Mnemonic::Movapd
		| Mnemonic::Movupd
		| Mnemonic::Movdqa
		| Mnemonic::Movdqu
		| Mnemonic::Xorps
		| Mnemonic::Xorpd
		| Mnemonic::Pxor
		| Mnemonic::Andps
		| Mnemonic::Andpd
		| Mnemonic::Pand
		| Mnemonic::Orps
		| Mnemonic::Orpd
		| Mnemonic::Por
		| Mnemonic::Movd
		| Mnemonic::Movq => {
			// Require 2 operands and at least one XMM0..XMM7 register; this
			// excludes x86 string `MOVSD` (`A5`, whose operands are
			// `MemoryESDI`/`MemorySegSI`), MMX
			// `MOVD`/`MOVQ`/`PXOR`/`PAND`/`POR`, and any non-XMM encodings.
			if instr.op_count() != 2 {
				return false;
			}
			let mut has_xmm = false;
			for i in 0..2 {
				if instr.op_kind(i) == OpKind::Register {
					let r = instr.op_register(i);
					if is_mmx(r) {
						return false;
					}
					if is_xmm(r) {
						has_xmm = true;
					}
				}
			}
			has_xmm && operands_supported(instr)
		}
		_ => false,
	}
}

#[must_use]
pub fn needs_default_mxcsr(instr: &Instruction) -> bool {
	matches!(
		instr.mnemonic(),
		Mnemonic::Addss
			| Mnemonic::Subss
			| Mnemonic::Mulss
			| Mnemonic::Divss
			| Mnemonic::Addsd
			| Mnemonic::Subsd
			| Mnemonic::Mulsd
			| Mnemonic::Divsd
			| Mnemonic::Cvtss2sd
			| Mnemonic::Cvtsd2ss
			| Mnemonic::Cvtsi2ss
			| Mnemonic::Cvtsi2sd
			| Mnemonic::Cvttss2si
			| Mnemonic::Cvttsd2si
	)
}

#[must_use]
fn is_seg_reg(r: Register) -> bool {
	matches!(
		r,
		Register::ES | Register::CS | Register::SS | Register::DS | Register::FS | Register::GS
	)
}

#[must_use]
fn is_mmx(r: Register) -> bool {
	matches!(
		r,
		Register::MM0
			| Register::MM1
			| Register::MM2
			| Register::MM3
			| Register::MM4
			| Register::MM5
			| Register::MM6
			| Register::MM7
	)
}

#[must_use]
fn is_xmm(r: Register) -> bool {
	matches!(
		r,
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

#[must_use]
fn operands_supported(instr: &Instruction) -> bool {
	for i in 0..instr.op_count() {
		match instr.op_kind(i) {
			OpKind::Register => {
				if is_seg_reg(instr.op_register(i)) {
					return false;
				}
			}
			OpKind::Memory => {
				if instr.memory_displ_size() == 2
					|| matches!(
						instr.memory_base(),
						Register::BX | Register::BP | Register::SI | Register::DI
					)
					|| matches!(
						instr.memory_index(),
						Register::BX | Register::BP | Register::SI | Register::DI
					) {
					return false;
				}
				if matches!(instr.memory_size(), MemorySize::Unknown)
					&& instr.mnemonic() != Mnemonic::Lea
				{
					return false;
				}
			}
			_ => {}
		}
	}
	true
}

#[must_use]
fn is_privileged_or_garbage(m: Mnemonic) -> bool {
	matches!(
		m,
		Mnemonic::In
			| Mnemonic::Out
			| Mnemonic::Insb
			| Mnemonic::Insw
			| Mnemonic::Insd
			| Mnemonic::Outsb
			| Mnemonic::Outsw
			| Mnemonic::Outsd
			| Mnemonic::Cli
			| Mnemonic::Sti
			| Mnemonic::Hlt
			| Mnemonic::Iret
			| Mnemonic::Iretd
			| Mnemonic::Lgdt
			| Mnemonic::Lidt
			| Mnemonic::Sgdt
			| Mnemonic::Sidt
			| Mnemonic::Lldt
			| Mnemonic::Ltr
			| Mnemonic::Arpl
			| Mnemonic::Les
			| Mnemonic::Lds
			| Mnemonic::Lfs
			| Mnemonic::Lgs
			| Mnemonic::Lss
			| Mnemonic::Aaa
			| Mnemonic::Aad
			| Mnemonic::Aam
			| Mnemonic::Aas
			| Mnemonic::Daa
			| Mnemonic::Das
			| Mnemonic::Bound
			| Mnemonic::Enter
			| Mnemonic::Salc
			| Mnemonic::Int1
			| Mnemonic::Into
	)
}

#[must_use]
fn has_fs_write(instr: &Instruction) -> bool {
	instr.segment_prefix() == Register::FS
		&& instr.op_count() > 0
		&& instr.op0_kind() == OpKind::Memory
		&& (!supports_x87(instr) || is_x87_store(instr.mnemonic()))
		&& !matches!(
			instr.mnemonic(),
			Mnemonic::Cmp | Mnemonic::Test | Mnemonic::Push | Mnemonic::Jmp | Mnemonic::Call
		)
}

#[must_use]
fn is_block_terminator(m: Mnemonic) -> bool {
	matches!(
		m,
		Mnemonic::Jmp
			| Mnemonic::Call
			| Mnemonic::Ret
			| Mnemonic::Jo
			| Mnemonic::Jno
			| Mnemonic::Jb
			| Mnemonic::Jae
			| Mnemonic::Je
			| Mnemonic::Jne
			| Mnemonic::Jbe
			| Mnemonic::Ja
			| Mnemonic::Js
			| Mnemonic::Jns
			| Mnemonic::Jp
			| Mnemonic::Jnp
			| Mnemonic::Jl
			| Mnemonic::Jge
			| Mnemonic::Jle
			| Mnemonic::Jg
			| Mnemonic::Jecxz
			| Mnemonic::Loop
			| Mnemonic::Loope
			| Mnemonic::Loopne
			| Mnemonic::Int
			| Mnemonic::Int3
			| Mnemonic::Ud2
	)
}

fn decode_one<const BLOCKS: bool>(pe: &PeImage, ip: u32) -> Option<CfgStep> {
	let slice = pe.read_va_slice(ip, 15);
	if slice.is_empty() {
		return None;
	}
	if slice.len() >= 8 && slice[0] == 0xC4 && (slice[1] & 0xC7) == 0xC4 {
		let bop_num = slice[2];
		let flags = slice[3];
		return Some(CfgStep::Bop {
			addr: ip,
			bop_num,
			end_code: bop_num == BOP_UNSIMULATE || (flags & BOPFL_ENDCODE) != 0,
		});
	}
	let mut decoder = Decoder::with_ip(32, slice, u64::from(ip), DecoderOptions::NONE);
	let mut instr = Instruction::default();
	decoder.decode_out(&mut instr);
	if instr.is_invalid() {
		return None;
	}
	if is_lifted_insn(&instr)
		|| (BLOCKS
			&& (supports_x87(&instr)
				|| supports_cmpxchg8b(&instr)
				|| supports_block_string(&instr)))
	{
		Some(CfgStep::Insn(instr))
	} else {
		Some(CfgStep::Unsupported {
			ip,
			next_ip: instr.next_ip32(),
		})
	}
}

/// Discovers statically reachable functions and their basic-block CFGs from a
/// 32-bit x86 PE image. When `skip_seh` is true, functions that write to `FS:`
/// (x86 SEH frame installation) are omitted so they run on Tier 1 JIT.
#[must_use]
pub fn discover_program(pe: &PeImage, skip_seh: bool) -> DiscoveredProgram {
	discover_program_for::<false>(pe, skip_seh)
}

/// Keep consecutive x87 operations in one WOWPPC block. Using LLVM's
/// unsupported-instruction boundaries here would also compile a copy of
/// every suffix of the run, each starting one instruction later.
#[must_use]
pub fn discover_block_program(pe: &PeImage, skip_seh: bool) -> DiscoveredProgram {
	discover_program_for::<true>(pe, skip_seh)
}

fn discover_program_for<const BLOCKS: bool>(pe: &PeImage, skip_seh: bool) -> DiscoveredProgram {
	let mut confirmed_seeds: VecDeque<u32> = VecDeque::new();
	let mut speculative_seeds: VecDeque<u32> = VecDeque::new();
	let mut seen_funcs: BTreeSet<u32> = BTreeSet::new();
	let mut known_func_entries: BTreeSet<u32> = BTreeSet::new();
	let mut covered_ips: BTreeSet<u32> = BTreeSet::new();

	if let Some(ep) = pe.entry_point {
		confirmed_seeds.push_back(ep);
		known_func_entries.insert(ep);
	}
	for &va in &pe.exports {
		confirmed_seeds.push_back(va);
		known_func_entries.insert(va);
	}
	for &va in &pe.tls_callbacks {
		confirmed_seeds.push_back(va);
		known_func_entries.insert(va);
	}
	for &va in &pe.reloc_code_targets {
		speculative_seeds.push_back(va);
	}
	for &va in &pe.rdata_code_targets {
		speculative_seeds.push_back(va);
	}

	let mut functions = BTreeMap::new();
	let mut skipped_seh = 0usize;
	let mut skipped_empty = 0usize;
	let mut skipped_invalid_speculative = 0usize;

	loop {
		let (func_entry, confirmed) = if let Some(va) = confirmed_seeds.pop_front() {
			(va, true)
		} else if let Some(va) = speculative_seeds.pop_front() {
			(va, false)
		} else {
			break;
		};
		if !pe.is_exec_va(func_entry) || !seen_funcs.insert(func_entry) {
			continue;
		}
		// Skip speculative seeds (such as `.reloc` jump-table case labels) that
		// already lie inside an already-discovered function.
		if !confirmed && covered_ips.contains(&func_entry) {
			continue;
		}
		known_func_entries.insert(func_entry);

		let mut extra_calls = Vec::new();
		let mut extra_spec = Vec::new();
		match discover_one_function::<BLOCKS>(
			pe,
			func_entry,
			confirmed,
			&known_func_entries,
			&covered_ips,
			&mut extra_calls,
			&mut extra_spec,
		) {
			FuncDiscovery::Ok(func) => {
				for bb in func.blocks.values() {
					covered_ips.insert(bb.start_eip);
					for step in &bb.steps {
						match step {
							CfgStep::Insn(i) => {
								covered_ips.insert(i.ip32());
							}
							CfgStep::Unsupported { ip, .. } => {
								covered_ips.insert(*ip);
							}
							CfgStep::Bop { addr, .. } => {
								covered_ips.insert(*addr);
							}
						}
					}
				}
				for va in extra_calls {
					known_func_entries.insert(va);
					if !seen_funcs.contains(&va) {
						confirmed_seeds.push_back(va);
					}
				}
				for va in extra_spec {
					if !seen_funcs.contains(&va) {
						speculative_seeds.push_back(va);
					}
				}
				if skip_seh && func.uses_seh {
					skipped_seh += 1;
				} else if !has_any_lifted_insn(&func) {
					skipped_empty += 1;
				} else {
					functions.insert(func_entry, func);
				}
			}
			FuncDiscovery::RejectSpeculative => {
				skipped_invalid_speculative += 1;
			}
		}
	}

	DiscoveredProgram {
		functions,
		highlow_relocs: pe.highlow_relocs.clone(),
		skipped_seh,
		skipped_empty,
		skipped_invalid_speculative,
	}
}

enum FuncDiscovery {
	Ok(CfgFunction),
	RejectSpeculative,
}

fn has_any_lifted_insn(func: &CfgFunction) -> bool {
	func.blocks
		.values()
		.any(|bb| bb.steps.iter().any(|s| matches!(s, CfgStep::Insn(_))))
}

/// Discovers a single function's CFG from raw code bytes (used by Linux tests
/// that don't construct a full PE wrapper).
#[must_use]
pub fn discover_raw_function(
	code_base: u32,
	code: &[u8],
	entry_eip: u32,
	extra_func_entries: &BTreeSet<u32>,
) -> CfgFunction {
	let pe = raw_image(code_base, code, entry_eip);
	let mut calls = Vec::new();
	let mut spec = Vec::new();
	let empty_covered = BTreeSet::new();
	match discover_one_function::<false>(
		&pe,
		entry_eip,
		true,
		extra_func_entries,
		&empty_covered,
		&mut calls,
		&mut spec,
	) {
		FuncDiscovery::Ok(f) => f,
		FuncDiscovery::RejectSpeculative => unreachable!(),
	}
}

fn raw_image(code_base: u32, code: &[u8], entry_eip: u32) -> PeImage {
	let mut fake_image = vec![0u8; (code_base as usize) + code.len()];
	fake_image[code_base as usize..code_base as usize + code.len()].copy_from_slice(code);
	PeImage {
		image_base: 0,
		size_of_image: fake_image.len() as u32,
		entry_point: Some(entry_eip),
		exec_ranges: vec![(code_base, code_base + code.len() as u32)],
		iat_ranges: Vec::new(),
		exports: Vec::new(),
		tls_callbacks: Vec::new(),
		reloc_code_targets: Vec::new(),
		highlow_relocs: BTreeSet::new(),
		rdata_code_targets: Vec::new(),
		fingerprint: crate::aot::PeFingerprint {
			image_base: 0,
			size_of_image: fake_image.len() as u32,
			time_date_stamp: 0,
			entry_point_rva: entry_eip,
			code_hash: 0,
		},
		image: fake_image,
	}
}

fn discover_one_function<const BLOCKS: bool>(
	pe: &PeImage,
	func_entry: u32,
	confirmed: bool,
	known_funcs: &BTreeSet<u32>,
	covered_ips: &BTreeSet<u32>,
	out_calls: &mut Vec<u32>,
	out_spec: &mut Vec<u32>,
) -> FuncDiscovery {
	// Reject speculative seeds that begin with 0x00 0x00 (`add [eax], al` zero
	// padding) or 0xCC (`int 3` alignment padding).
	if !confirmed {
		let probe = pe.read_va_slice(func_entry, 2);
		if probe.len() < 2 || (probe[0] == 0x00 && probe[1] == 0x00) || probe[0] == 0xCC {
			return FuncDiscovery::RejectSpeculative;
		}
	}

	let mut insns: BTreeMap<u32, CfgStep> = BTreeMap::new();
	let mut block_starts: BTreeSet<u32> = BTreeSet::new();
	let mut resume_eips: BTreeSet<u32> = BTreeSet::new();
	let mut switch_tables: BTreeMap<u32, Vec<u32>> = BTreeMap::new();
	let mut worklist: VecDeque<u32> = VecDeque::new();

	block_starts.insert(func_entry);
	resume_eips.insert(func_entry);
	worklist.push_back(func_entry);

	let mut uses_seh = false;
	let mut needs_mxcsr_guard = false;

	let max_insns = if BLOCKS {
		MAX_BLOCK_FUNC_INSNS
	} else {
		MAX_FUNC_INSNS
	};
	while let Some(mut ip) = worklist.pop_front() {
		while pe.is_exec_va(ip)
			&& !insns.contains_key(&ip)
			&& (confirmed || !covered_ips.contains(&ip))
			&& insns.len() < max_insns
		{
			let Some(step) = decode_one::<BLOCKS>(pe, ip) else {
				if !confirmed {
					return FuncDiscovery::RejectSpeculative;
				}
				break;
			};

			match step {
				CfgStep::Bop { addr, end_code, .. } => {
					insns.insert(ip, step);
					if !end_code {
						let next = addr.wrapping_add(8);
						if pe.is_exec_va(next) {
							block_starts.insert(next);
							resume_eips.insert(next);
							worklist.push_back(next);
						}
					}
					break;
				}
				CfgStep::Unsupported { next_ip, .. } => {
					if !confirmed {
						// Check if this is a privileged/nonsense byte sequence
						// from data.
						let slice = pe.read_va_slice(ip, 15);
						let mut dec =
							Decoder::with_ip(32, slice, u64::from(ip), DecoderOptions::NONE);
						let raw_i = dec.decode();
						if is_privileged_or_garbage(raw_i.mnemonic()) {
							return FuncDiscovery::RejectSpeculative;
						}
					}
					insns.insert(ip, step);
					let slice = pe.read_va_slice(ip, 15);
					let mut dec = Decoder::with_ip(32, slice, u64::from(ip), DecoderOptions::NONE);
					let raw_i = dec.decode();
					if !is_block_terminator(raw_i.mnemonic()) && pe.is_exec_va(next_ip) {
						block_starts.insert(next_ip);
						resume_eips.insert(next_ip);
						worklist.push_back(next_ip);
					}
					break;
				}
				CfgStep::Insn(instr) => {
					if has_fs_write(&instr) {
						uses_seh = true;
					}
					if needs_default_mxcsr(&instr) {
						needs_mxcsr_guard = true;
					}
					collect_code_hints(pe, &instr, out_spec);
					insns.insert(ip, step);

					let m = instr.mnemonic();
					let next = instr.next_ip32();
					match m {
						Mnemonic::Call => {
							if instr.op0_kind() == OpKind::NearBranch32 {
								let target = instr.near_branch32();
								if pe.is_exec_va(target) {
									out_calls.push(target);
								}
							}
							if pe.is_exec_va(next) {
								block_starts.insert(next);
								resume_eips.insert(next);
								worklist.push_back(next);
							}
							break;
						}
						Mnemonic::Jmp => {
							if instr.op0_kind() == OpKind::NearBranch32 {
								let target = instr.near_branch32();
								if pe.is_exec_va(target)
									&& (target == func_entry || !known_funcs.contains(&target))
								{
									block_starts.insert(target);
									if target <= ip {
										resume_eips.insert(target);
									}
									worklist.push_back(target);
								}
							} else if instr.op0_kind() == OpKind::Memory
								&& instr.memory_index() != Register::None
								&& instr.memory_index_scale() == 4
								&& instr.memory_base() == Register::None
							{
								// Switch jump table: `jmp [table + reg*4]`.
								let tbl = instr.memory_displacement32();
								let mut targets = Vec::new();
								for k in 0..MAX_TABLE_ENTRIES {
									let Some(t) = pe.read_va_u32(tbl.wrapping_add((k * 4) as u32))
									else {
										break;
									};
									if !pe.is_exec_va(t) {
										break;
									}
									if !targets.contains(&t) {
										targets.push(t);
									}
									block_starts.insert(t);
									resume_eips.insert(t);
									worklist.push_back(t);
								}
								if !targets.is_empty() {
									switch_tables.insert(ip, targets);
								}
							}
							break;
						}
						Mnemonic::Ret => break,
						Mnemonic::Jo
						| Mnemonic::Jno
						| Mnemonic::Jb
						| Mnemonic::Jae
						| Mnemonic::Je
						| Mnemonic::Jne
						| Mnemonic::Jbe
						| Mnemonic::Ja
						| Mnemonic::Js
						| Mnemonic::Jns
						| Mnemonic::Jp
						| Mnemonic::Jnp
						| Mnemonic::Jl
						| Mnemonic::Jge
						| Mnemonic::Jle
						| Mnemonic::Jg
						| Mnemonic::Jecxz
						| Mnemonic::Loop
						| Mnemonic::Loope
						| Mnemonic::Loopne => {
							let target = instr.near_branch32();
							if pe.is_exec_va(target) {
								block_starts.insert(target);
								if target <= ip {
									resume_eips.insert(target);
								}
								worklist.push_back(target);
							}
							if pe.is_exec_va(next) {
								block_starts.insert(next);
								worklist.push_back(next);
							}
							break;
						}
						_ => {
							ip = next;
						}
					}
				}
			}
		}
	}

	if insns.is_empty() {
		return if confirmed {
			FuncDiscovery::Ok(CfgFunction {
				entry_eip: func_entry,
				resume_eips,
				blocks: BTreeMap::new(),
				switch_tables,
				uses_seh,
				needs_mxcsr_guard,
			})
		} else {
			FuncDiscovery::RejectSpeculative
		};
	}

	// Pass 2: split linear instruction runs at every `block_starts` boundary.
	let mut blocks: BTreeMap<u32, CfgBlock> = BTreeMap::new();
	for &start in &block_starts {
		if !insns.contains_key(&start) {
			continue;
		}
		let mut steps = Vec::new();
		let mut cur = start;
		let mut fallthrough = None;
		while let Some(&step) = insns.get(&cur) {
			steps.push(step);
			match step {
				CfgStep::Bop { .. } | CfgStep::Unsupported { .. } => break,
				CfgStep::Insn(instr) => {
					if is_block_terminator(instr.mnemonic()) {
						break;
					}
					let next = instr.next_ip32();
					if block_starts.contains(&next) || !insns.contains_key(&next) {
						fallthrough = Some(next);
						break;
					}
					cur = next;
				}
			}
		}
		blocks.insert(start, CfgBlock {
			start_eip: start,
			steps,
			fallthrough,
		});
	}

	// Skip resume points that would immediately fall back to the interpreter.
	resume_eips.retain(|eip| {
		blocks
			.get(eip)
			.is_some_and(|bb| !matches!(bb.steps.first(), Some(CfgStep::Unsupported { .. })))
	});
	for targets in switch_tables.values_mut() {
		targets.retain(|eip| blocks.contains_key(eip));
	}
	switch_tables.retain(|_, targets| !targets.is_empty());

	FuncDiscovery::Ok(CfgFunction {
		entry_eip: func_entry,
		resume_eips,
		blocks,
		switch_tables,
		uses_seh,
		needs_mxcsr_guard,
	})
}

fn collect_code_hints(pe: &PeImage, instr: &Instruction, out_spec: &mut Vec<u32>) {
	// Capture `imm32` code pointers (`push offset WndProc`, `mov [x], offset
	// fn`).
	for i in 0..instr.op_count() {
		if instr.op_kind(i) == OpKind::Immediate32 {
			let v = instr.immediate32();
			if pe.is_exec_va(v) {
				out_spec.push(v);
			}
		}
	}
	// Capture function-pointer table targets (`call [table + reg*4]`).
	if instr.mnemonic() == Mnemonic::Call
		&& instr.op0_kind() == OpKind::Memory
		&& instr.memory_index() != Register::None
		&& instr.memory_index_scale() == 4
		&& instr.memory_base() == Register::None
	{
		let tbl = instr.memory_displacement32();
		for k in 0..MAX_TABLE_ENTRIES {
			let Some(t) = pe.read_va_u32(tbl.wrapping_add((k * 4) as u32)) else {
				break;
			};
			if !pe.is_exec_va(t) {
				break;
			}
			out_spec.push(t);
		}
	}
}

#[cfg(test)]
mod tests {
	use super::{CfgStep, discover_block_program, discover_program, raw_image};

	#[test]
	fn only_block_discovery_keeps_x87_runs_together() {
		let code = [
			0xD9, 0xE8, // fld1
			0xDC, 0x03, // fadd qword [ebx]
			0xD9, 0x1B, // fstp dword [ebx]
			0x0F, 0xA2, // cpuid (interpreter)
			0xD9, 0xEE, // fldz
			0xC3, // ret
		];
		let pe = raw_image(0x1000, &code, 0x1000);
		let packed = discover_block_program(&pe, false);
		let func = &packed.functions[&0x1000];
		assert_eq!(func.blocks.len(), 2);
		assert_eq!(func.resume_eips, [0x1000, 0x1008].into());
		assert!(matches!(
			func.blocks[&0x1000].steps.last(),
			Some(CfgStep::Unsupported { ip: 0x1006, .. })
		));

		let llvm = discover_program(&pe, false);
		assert_eq!(llvm.functions[&0x1000].resume_eips, [0x100A].into());
	}

	#[test]
	fn skip_seh_distinguishes_x87_loads_and_stores() {
		for (modrm, skipped) in [(0x03, 0), (0x1B, 1)] {
			// fld / fstp dword fs:[ebx]
			let pe = raw_image(0x1000, &[0x64, 0xD9, modrm, 0xC3], 0x1000);
			assert_eq!(discover_block_program(&pe, true).skipped_seh, skipped);
		}
	}
}
