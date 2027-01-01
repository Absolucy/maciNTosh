// SPDX-License-Identifier: GPL-2.0-only

extern crate alloc;

mod conditions;
mod memory;
mod scalar;
mod walk;
mod x87;

use crate::{
	cpu::{
		Memory, REG_EAX, REG_EBP, REG_EBX, REG_ECX, REG_EDI, REG_EDX, REG_ESI, REG_ESP,
		alu::Width,
		flags::{AF, ARITH_MASK, CF, DF, OF, PF, RESERVED1, SF, USER_WRITABLE_MASK, ZF},
		fpu::block,
	},
	jit::{
		DISPATCH_TABLE_BITS, EXIT_BOP, EXIT_BUDGET, EXIT_CHAIN, EXIT_DISPATCH, EXIT_INTERPRET,
		EXIT_UNSIMULATE, FaultEntry, JitHelpers, LAZY_ADD8, LAZY_ADD16, LAZY_ADD32, LAZY_DEC8,
		LAZY_DEC16, LAZY_DEC32, LAZY_INC8, LAZY_INC16, LAZY_INC32, LAZY_LOGIC8, LAZY_LOGIC16,
		LAZY_LOGIC32, LAZY_NONE, LAZY_SAR8, LAZY_SAR16, LAZY_SAR32, LAZY_SHL8, LAZY_SHL16,
		LAZY_SHL32, LAZY_SHR8, LAZY_SHR16, LAZY_SHR32, LAZY_SUB8, LAZY_SUB16, LAZY_SUB32,
		OFF_MXCSR, OFF_SCRATCH_F64, OFF_XMM,
		ppc::{
			BO_FALSE, BranchFixup, CR0_EQ, PpcEmitter, R_BUDGET, R_CPU, R_EAX, R_EBP, R_EBX, R_ECX,
			R_EDI, R_EDX, R_EFLAGS, R_ESI, R_ESP, R_EXIT, R_FSBASE, R_LAZY_LHS, R_LAZY_OP,
			R_LAZY_RES, R_LAZY_RHS, R_S0, R_S1, R_S2, R_S3, R_S4, R_S5, R_S6, R_S7, R_S8, x86_gpr,
		},
	},
	nt4::BOP_UNSIMULATE,
};
use alloc::vec::Vec;
use iced_x86::{
	Code, Decoder, DecoderError, DecoderOptions, Instruction, MemorySize, Mnemonic, OpKind,
	Register,
};
pub(crate) use conditions::emit_ensure_carry_stub;
pub(crate) use x87::supports_x87;

const MAX_BLOCK_INSNS: usize = 64;

/// v9 keeps three hot words per direct exit and moves target loading and
/// `blr` into a four-word cold stub. v5..v8 keep seven inline words; v4 and
/// NT4 keep ten inline words starting with three nops.
pub const COMPACT_CHAIN_INSNS: usize = 3;
pub const CHAIN_SLOT_INSNS: usize = 7;
pub const LEGACY_SLOT_INSNS: usize = 10;
pub const IC_SLOT_INSNS: usize = 7;
/// Tagged in `EXIT_CHAIN` payload bit 31 to distinguish inline monomorphic
/// cache slots (`CALL`/`JMP [abs32]`) from regular direct chain slots.
pub const IC_SLOT_FLAG: u32 = 0x8000_0000;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DispatchFixup {
	pub word: usize,
	pub is_return: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct IcSlotDesc {
	pub hot_word: usize,
	pub cold_miss_word: usize,
}

#[derive(Clone, Copy, Debug)]
pub struct ChainSlotDesc {
	pub insn_offset: usize,
	pub target_eip: u32,
}

pub struct CompiledBlockBuf {
	pub entry_eip: u32,
	pub end_eip: u32,
	pub code: Vec<u32>,
	/// Word index where out-of-line cold exits and unaligned byte stubs start
	/// (`<= code.len()`). `JitCache` splits `code[cold_offset..]` onto cold
	/// pages when large enough for 32 KiB super-chunks.
	pub cold_offset: usize,
	pub faults: Vec<FaultEntry>,
	pub chain_slots: Vec<ChainSlotDesc>,
	pub dispatch: Option<DispatchFixup>,
	pub ic_slot: Option<IcSlotDesc>,
	/// Hot word offsets of `bl 0` placeholders calling `JitCache`'s shared
	/// `ensure_carry` stub.
	pub carry_fixups: Vec<usize>,
}

pub enum CompileOutcome {
	/// First instruction at `entry_eip` is better handled directly by the
	/// Tier 0 interpreter (e.g. x87, packed SIMD, INT or invalid opcodes).
	InterpretOne,
	Block(CompiledBlockBuf),
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum LazyState {
	Clean,
	Dirty { op: u32, carry_in: bool },
	Unknown,
}

#[derive(Clone, Copy)]
enum DecodedStep {
	Bop { addr: u32, bop_num: u8 },
	Insn(Instruction),
}

/// Decodes and translates one x86 basic block at `entry_eip` into little-endian
/// PowerPC machine code.
pub fn compile_block<M: Memory>(mem: &M, entry_eip: u32, helpers: JitHelpers) -> CompileOutcome {
	compile_for(
		mem,
		entry_eip,
		helpers,
		&mut Live::<{ cfg!(feature = "wowppc") }>,
	)
}

/// The offline compiler records instructions that need patching at install.
/// The live JIT has the actual addresses already, so its hooks compile away.
pub(crate) trait BlockTarget {
	const WOWPPC: bool;
	const OFFLINE: bool = false;

	fn decoded(&mut self, _decoder: &Decoder<'_>, _instr: &Instruction) {}
	fn relocated(&self, _ip: u32, _kind: OpKind) -> bool {
		false
	}
	fn rebase(&mut self, _word: usize) {}
	fn helper(&mut self, _word: usize) {}
}

pub(crate) struct Live<const XP: bool>;

impl<const XP: bool> BlockTarget for Live<XP> {
	const WOWPPC: bool = XP;
}

pub(crate) fn compile_for<T: BlockTarget>(
	mem: &impl Memory,
	entry_eip: u32,
	helpers: JitHelpers,
	target: &mut T,
) -> CompileOutcome {
	if T::WOWPPC && (entry_eip & 0xFFFF_F000) == 0x7FFE_0000 {
		return CompileOutcome::InterpretOne;
	}

	// Don't allocate a block or decode twice on a pure x87 fallback.
	let first_byte = mem.read_u8(entry_eip);
	if !T::WOWPPC && matches!(first_byte, 0x9B | 0xD8..=0xDF) {
		return CompileOutcome::InterpretOne;
	}

	#[cfg(any(
		feature = "wowppc",
		not(all(target_arch = "powerpc", target_os = "windows"))
	))]
	if T::WOWPPC
		&& first_byte == 0xB8
		&& (T::OFFLINE || helpers.syscall_code != 0)
		&& let Some(block) = try_xp_syscall_stub(mem, entry_eip, helpers, target)
	{
		return CompileOutcome::Block(block);
	}

	let entry_page = entry_eip & !0xFFF;
	let mut steps: Vec<DecodedStep> = Vec::with_capacity(16);
	let mut cur_eip = entry_eip;
	let mut stop_for_interpret = false;

	while steps.len() < MAX_BLOCK_INSNS {
		// Keep each block within a single 4 KiB page so invalidation and
		// page-boundary faults stay simple.
		if !steps.is_empty() && (cur_eip & !0xFFF) != entry_page {
			break;
		}

		let b0 = if steps.is_empty() {
			first_byte
		} else {
			mem.read_u8(cur_eip)
		};
		if b0 == 0xC4 {
			let b1 = mem.read_u8(cur_eip.wrapping_add(1));
			if (b1 & 0xC7) == 0xC4 {
				let bop_num = mem.read_u8(cur_eip.wrapping_add(2));
				steps.push(DecodedStep::Bop {
					addr: cur_eip,
					bop_num,
				});
				cur_eip = cur_eip.wrapping_add(8);
				break;
			}
		}

		let mut buf = [0u8; 15];
		buf[0] = b0;
		let page_rem = (4096 - (cur_eip as usize & 0xFFF)).min(15);
		for (i, slot) in buf[1..page_rem].iter_mut().enumerate() {
			*slot = mem.read_u8(cur_eip.wrapping_add((i + 1) as u32));
		}

		let mut instr = Instruction::default();
		let mut decoder = Decoder::with_ip(
			32,
			&buf[..page_rem],
			u64::from(cur_eip),
			DecoderOptions::NONE,
		);
		decoder.decode_out(&mut instr);
		if decoder.last_error() == DecoderError::NoMoreBytes && page_rem < 15 {
			for (i, slot) in buf[page_rem..15].iter_mut().enumerate() {
				*slot = mem.read_u8(cur_eip.wrapping_add((page_rem + i) as u32));
			}
			decoder = Decoder::with_ip(32, &buf, u64::from(cur_eip), DecoderOptions::NONE);
			decoder.decode_out(&mut instr);
		}

		if instr.is_invalid()
			|| !(is_supported(&instr)
				|| (T::WOWPPC && (supports_x87(&instr) || supports_cmpxchg8b(&instr))))
		{
			if steps.is_empty() {
				return CompileOutcome::InterpretOne;
			}
			stop_for_interpret = true;
			break;
		}

		#[cfg(any(
			feature = "wowppc",
			not(all(target_arch = "powerpc", target_os = "windows"))
		))]
		if T::WOWPPC && !translate_shared_data(&mut instr) {
			if steps.is_empty() {
				return CompileOutcome::InterpretOne;
			}
			stop_for_interpret = true;
			break;
		}

		target.decoded(&decoder, &instr);
		let is_term = is_terminator(&instr);
		cur_eip = instr.next_ip32();
		steps.push(DecodedStep::Insn(instr));
		if is_term {
			// Three-way comparisons often branch twice on the same CMP.
			// Only look at bytes already fetched on this page. A taken
			// branch must never fault fetching its fallthrough.
			if steps.len() < MAX_BLOCK_INSNS
				&& jcc_code(instr.mnemonic()).is_some()
				&& cur_eip & !0xFFF == entry_page
				&& decoder.can_decode()
			{
				let next = decoder.decode();
				if next.op0_kind() == OpKind::NearBranch32
					&& jcc_code(next.mnemonic()).is_some()
					&& is_supported(&next)
				{
					target.decoded(&decoder, &next);
					cur_eip = next.next_ip32();
					steps.push(DecodedStep::Insn(next));
				}
			}
			break;
		}
	}

	if steps.is_empty() {
		return CompileOutcome::InterpretOne;
	}

	// Backward dead-flag liveness analysis. Any memory-touching instruction
	// keeps ARITH_MASK live so a hardware fault always observes exact EFLAGS.
	let mut flags_needed = [0u32; MAX_BLOCK_INSNS];
	let mut live = ARITH_MASK;
	for i in (0..steps.len()).rev() {
		match steps[i] {
			DecodedStep::Bop { .. } => {
				live = ARITH_MASK;
			}
			DecodedStep::Insn(ref insn) => {
				let (read, written) = flag_usage(insn);
				flags_needed[i] = live & written;
				live = (live & !written) | read;
				if may_fault(insn) {
					live |= ARITH_MASK;
				}
			}
		}
	}

	let needs_mxcsr_guard = steps.iter().any(|s| match s {
		DecodedStep::Insn(insn) => needs_default_mxcsr(insn),
		DecodedStep::Bop { .. } => false,
	});

	let mut c = BlockCompiler {
		em: PpcEmitter::new(),
		target,
		helpers,
		faults: Vec::new(),
		chain_slots: Vec::new(),
		dispatch: None,
		pending_ic: None,
		carry_fixups: Vec::new(),
		lazy: LazyState::Unknown,
		live_cr: 0,
		aligned_gprs: 0,
		cold_chains: Vec::new(),
		cold_exits: Vec::new(),
		cold_div64: Vec::new(),
		x87_slow: Vec::new(),
		cold_rep_movsd: Vec::new(),
		unaligned: Vec::new(),
	};

	if needs_mxcsr_guard {
		// Bail to Tier 0 if non-default MXCSR rounding, FTZ, or DAZ is active.
		c.em.lwz(R_S0, R_CPU, OFF_MXCSR);
		c.em.andi_dot(R_S0, R_S0, 0xE040);
		let bail = c.em.bne_placeholder();
		c.branch_to_cold_exit(bail, entry_eip, EXIT_INTERPRET);
	}

	if T::WOWPPC
		&& let [DecodedStep::Insn(cmp), DecodedStep::Insn(branch)] = steps.as_slice()
		&& let Some(end) = c.try_list_walk(mem, cmp, branch)
	{
		return c.finish(entry_eip, end);
	}

	let mut terminated = false;
	let mut i = 0;
	while i < steps.len() {
		match steps[i] {
			DecodedStep::Bop { addr, bop_num } => {
				let next = addr.wrapping_add(8);
				if bop_num == BOP_UNSIMULATE {
					c.emit_exit(next, EXIT_UNSIMULATE, 0);
				} else {
					c.emit_exit(next, EXIT_BOP, addr);
				}
				terminated = true;
				break;
			}
			DecodedStep::Insn(ref insn) => {
				if T::WOWPPC
					&& matches!(insn.mnemonic(), Mnemonic::Fild | Mnemonic::Fld)
					&& let Some(len) = c.try_x87_store_pair(insn, &steps[i + 1..])
				{
					i += len;
					continue;
				}
				if T::WOWPPC && insn.mnemonic() == Mnemonic::Fld {
					if let Some(len) = c.try_fld_compare(insn, &steps[i + 1..]) {
						i += len;
						continue;
					}
					if let Some(DecodedStep::Insn(next)) = steps.get(i + 1)
						&& c.try_fld_arithmetic(insn, next)
					{
						i += 2;
						continue;
					}
				}
				if insn.mnemonic() == Mnemonic::Mov
					&& let Some(extra) =
						c.try_copy_mask(insn, &steps[i + 1..], &flags_needed[i + 1..])
				{
					i += extra + 1;
					continue;
				}
				if insn.mnemonic() == Mnemonic::Test
					&& let [DecodedStep::Insn(branch)] = &steps[i + 1..]
					&& c.try_byte_test_branch(insn, branch)
				{
					terminated = true;
					break;
				}
				if let Some(DecodedStep::Insn(high)) = steps.get(i + 1)
					&& matches!(high.mnemonic(), Mnemonic::Adc | Mnemonic::Sbb)
					&& c.try_carry_pair(insn, high, flags_needed[i + 1])
				{
					i += 2;
					continue;
				}
				if let Some(cc) = jcc_code(insn.mnemonic())
					&& let Some(DecodedStep::Insn(second)) = steps.get(i + 1)
				{
					// Both tests run before any exit slot changes CR0.
					let taken = c.emit_branch_cc_true(cc);
					terminated = c.emit_insn(second, flags_needed[i + 1]);
					c.em.patch_here(taken);
					c.emit_chain_exit(insn.near_branch32());
					break;
				}
				terminated = c.emit_insn(insn, flags_needed[i]);
				i += 1;
				if terminated {
					break;
				}
			}
		}
	}

	if !terminated {
		if stop_for_interpret {
			c.emit_exit(cur_eip, EXIT_INTERPRET, 0);
		} else {
			c.emit_chain_exit(cur_eip);
		}
	}

	c.finish(entry_eip, cur_eip)
}

#[cfg(any(
	feature = "wowppc",
	not(all(target_arch = "powerpc", target_os = "windows"))
))]
fn try_xp_syscall_stub<T: BlockTarget>(
	mem: &impl Memory,
	entry_eip: u32,
	helpers: JitHelpers,
	target: &mut T,
) -> Option<CompiledBlockBuf> {
	// XP SP1 ntdll/user32/gdi32 stubs are 13 or 15 bytes on one page:
	//   b8 lo hi 00 00         mov eax, <num>
	//   ba 00 03 fe 7f         mov edx, 0x7FFE0300
	//   ff d2                  call edx
	//   c3 | c2 pop_lo pop_hi  ret [pop_bytes]
	let page_rem = 4096 - (entry_eip as usize & 0xFFF);
	if page_rem < 13 {
		return None;
	}
	let mut bytes = [0u8; 15];
	let fetch = page_rem.min(15);
	mem.read_bytes(entry_eip, &mut bytes[..fetch]);
	if bytes[0] != 0xB8
		|| bytes[3] != 0
		|| bytes[4] != 0
		|| bytes[5..12] != [0xBA, 0x00, 0x03, 0xFE, 0x7F, 0xFF, 0xD2]
	{
		return None;
	}
	let (stub_len, pop_bytes) = match bytes[12] {
		0xC3 => (13u32, 0u32),
		0xC2 if fetch >= 15 => (15u32, u32::from(u16::from_le_bytes([bytes[13], bytes[14]]))),
		_ => return None,
	};
	if (pop_bytes & 3) != 0 || pop_bytes > 72 {
		return None;
	}
	let num = u32::from(u16::from_le_bytes([bytes[1], bytes[2]]));
	// NtQueryInformationFile (0x0097) and NtSetInformationFile (0x00e0) only
	// need interception when args[2] (FileInformation) is not 8-byte aligned
	// for PowerPC iomgr LARGE_INTEGER probes.
	let align_io_buf = matches!(num, 0x0097 | 0x00E0) && pop_bytes == 20;
	if !crate::jit::is_passthrough_syscall(num) && !align_io_buf {
		return None;
	}

	let mut c = BlockCompiler {
		em: PpcEmitter::new(),
		target,
		helpers,
		faults: Vec::new(),
		chain_slots: Vec::new(),
		dispatch: None,
		pending_ic: None,
		carry_fixups: Vec::new(),
		lazy: LazyState::Unknown,
		live_cr: 0,
		aligned_gprs: 0,
		cold_chains: Vec::new(),
		cold_exits: Vec::new(),
		cold_div64: Vec::new(),
		x87_slow: Vec::new(),
		cold_rep_movsd: Vec::new(),
		unaligned: Vec::new(),
	};
	c.guard_stack_alignment(entry_eip, R_ESP);
	if align_io_buf {
		c.record_fault(entry_eip);
		c.em.lwz(R_S2, R_ESP, 12);
		c.em.andi_dot(R_S2, R_S2, 7);
		let unaligned_io = c.em.bne_placeholder();
		c.branch_to_cold_exit(unaligned_io, entry_eip, EXIT_INTERPRET);
	}
	c.em.li(R_S0, num as i16);
	c.em.li(R_S1, (pop_bytes / 4) as i16);
	if T::OFFLINE {
		c.target.helper(c.em.len());
		c.em.li32_fixed(R_S8, 3);
	} else {
		c.em.li32(R_S8, c.helpers.syscall_code);
	}
	c.em.mtctr(R_S8);
	c.record_fault(entry_eip);
	c.em.bctrl();
	c.em.mtlr(R_EXIT);
	c.emit_indirect_dispatch(R_S0, true);
	let CompileOutcome::Block(block) = c.finish(entry_eip, entry_eip.wrapping_add(stub_len)) else {
		unreachable!()
	};
	Some(block)
}

#[cfg(any(
	feature = "wowppc",
	not(all(target_arch = "powerpc", target_os = "windows"))
))]
pub(super) fn translate_shared_data(instr: &mut Instruction) -> bool {
	let addr = instr.memory_displacement32();
	if (addr & 0xFFFF_F000) != 0x7FFE_0000
		|| instr.memory_base() != Register::None
		|| instr.memory_index() != Register::None
		|| instr.mnemonic() == Mnemonic::Lea
		|| !(0..instr.op_count()).any(|idx| instr.op_kind(idx) == OpKind::Memory)
	{
		return true;
	}

	// XP's heap tests a shared byte on every allocation and free. Read the
	// live PPC mapping directly, except where the guest sees synthetic data
	// (machine type and syscall gate). Writes still go through NativeMemory.
	let read_only = match instr.mnemonic() {
		Mnemonic::Test | Mnemonic::Cmp => true,
		Mnemonic::Mov | Mnemonic::Movzx | Mnemonic::Movsx => instr.op1_kind() == OpKind::Memory,
		_ => false,
	};
	if !read_only || instr.memory_segment() == Register::FS {
		return false;
	}
	let offset = (addr & 0xFFF) as usize;
	let end = offset + mem_width(instr.memory_size()).bits() as usize / 8;
	if end > 0x1000 || (offset..end).any(|i| crate::jit::x86_shared_byte(i).is_some()) {
		return false;
	}
	instr.set_memory_displacement32(0xFFFF_E000 | offset as u32);
	true
}

/// Only the plain 32-bit address forms. The MOVSW operand-size prefix
/// accounts for its extra byte. SSE2 MOVSD has a different instruction code.
fn single_movs(instr: &Instruction) -> Option<Width> {
	match (instr.code(), instr.len()) {
		(Code::Movsb_m8_m8, 1) => Some(Width::B8),
		(Code::Movsw_m16_m16, 2) => Some(Width::B16),
		(Code::Movsd_m32_m32, 1) => Some(Width::B32),
		_ => None,
	}
}

/// Plain 32-bit unprefixed `STOSB`/`STOSW`/`STOSD`.
fn single_stos(instr: &Instruction) -> Option<Width> {
	match (instr.code(), instr.len()) {
		(Code::Stosb_m8_AL, 1) => Some(Width::B8),
		(Code::Stosw_m16_AX, 2) => Some(Width::B16),
		(Code::Stosd_m32_EAX, 1) => Some(Width::B32),
		_ => None,
	}
}

#[cfg(not(all(target_arch = "powerpc", target_os = "windows")))]
pub(crate) fn supports_block_string(instr: &Instruction) -> bool {
	single_movs(instr).is_some()
		|| single_stos(instr).is_some()
		|| ((instr.has_rep_prefix() || instr.has_repne_prefix())
			&& instr.code() == Code::Scasw_AX_m16
			&& instr.len() == 3)
}

pub(crate) fn supports_cmpxchg8b(instr: &Instruction) -> bool {
	instr.mnemonic() == Mnemonic::Cmpxchg8b
		&& instr.op0_kind() == OpKind::Memory
		&& !instr.has_rep_prefix()
		&& !instr.has_repne_prefix()
		&& matches!(
			instr.memory_segment(),
			Register::None
				| Register::DS
				| Register::SS
				| Register::ES
				| Register::CS
				| Register::FS
		)
}

fn is_supported(instr: &Instruction) -> bool {
	if single_movs(instr).is_some() || single_stos(instr).is_some() {
		return true;
	}
	if instr.has_rep_prefix() || instr.has_repne_prefix() {
		if instr.code() == Code::Scasw_AX_m16 && instr.len() == 3 {
			return true;
		}
		// Only the two-byte forms use the default address size, plain
		// segments and no extra prefixes. This also excludes SSE2 MOVSD.
		return instr.len() == 2
			&& match instr.mnemonic() {
				Mnemonic::Scasb | Mnemonic::Cmpsb => true,
				Mnemonic::Movsb | Mnemonic::Movsd | Mnemonic::Stosb | Mnemonic::Stosd => {
					instr.has_rep_prefix()
				}
				_ => false,
			};
	}
	// Bail on unusual segment overrides (only flat DS/ES/SS/CS and FS are
	// handled).
	let seg = instr.memory_segment();
	if !matches!(
		seg,
		Register::None | Register::DS | Register::SS | Register::ES | Register::CS | Register::FS
	) {
		return false;
	}

	let m = instr.mnemonic();
	if instr.has_lock_prefix() {
		return match m {
			Mnemonic::Inc | Mnemonic::Dec | Mnemonic::Add | Mnemonic::Sub => {
				instr.op0_kind() == OpKind::Memory && op_width(instr, 0) == Width::B32
			}
			Mnemonic::Xadd | Mnemonic::Cmpxchg => {
				instr.op0_kind() == OpKind::Memory
					&& instr.op1_kind() == OpKind::Register
					&& op_width(instr, 0) == Width::B32
			}
			Mnemonic::Xchg => {
				((instr.op0_kind() == OpKind::Memory && instr.op1_kind() == OpKind::Register)
					|| (instr.op0_kind() == OpKind::Register && instr.op1_kind() == OpKind::Memory))
					&& op_width(instr, 0) == Width::B32
			}
			_ => false,
		};
	}
	match m {
		Mnemonic::Nop
		| Mnemonic::Pause
		| Mnemonic::Lea
		| Mnemonic::Bswap
		| Mnemonic::Cbw
		| Mnemonic::Cwde
		| Mnemonic::Cwd
		| Mnemonic::Cdq
		| Mnemonic::Clc
		| Mnemonic::Stc
		| Mnemonic::Cmc
		| Mnemonic::Cld
		| Mnemonic::Std
		| Mnemonic::Lahf
		| Mnemonic::Sahf
		| Mnemonic::Pushfd
		| Mnemonic::Popfd
		| Mnemonic::Leave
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
		| Mnemonic::Loopne => true,

		// Basic integer ops (reject segment-register MOVs).
		Mnemonic::Mov => !is_seg_reg(instr.op0_register()) && !is_seg_reg(instr.op1_register()),
		Mnemonic::Movzx | Mnemonic::Movsx => true,
		Mnemonic::Xchg => {
			(instr.op0_kind() == OpKind::Register && instr.op1_kind() == OpKind::Register)
				|| (((instr.op0_kind() == OpKind::Memory && instr.op1_kind() == OpKind::Register)
					|| (instr.op0_kind() == OpKind::Register
						&& instr.op1_kind() == OpKind::Memory))
					&& op_width(instr, 0) == Width::B32)
		}
		Mnemonic::Xadd | Mnemonic::Cmpxchg => {
			instr.op0_kind() == OpKind::Memory
				&& instr.op1_kind() == OpKind::Register
				&& op_width(instr, 0) == Width::B32
		}
		Mnemonic::Add
		| Mnemonic::Adc
		| Mnemonic::Sub
		| Mnemonic::Sbb
		| Mnemonic::And
		| Mnemonic::Or
		| Mnemonic::Xor
		| Mnemonic::Cmp
		| Mnemonic::Test
		| Mnemonic::Inc
		| Mnemonic::Dec
		| Mnemonic::Neg
		| Mnemonic::Not => true,

		Mnemonic::Shl | Mnemonic::Sal | Mnemonic::Shr | Mnemonic::Sar => true,
		Mnemonic::Rol | Mnemonic::Ror => {
			matches!(op_width(instr, 0), Width::B32)
		}
		Mnemonic::Imul => {
			// Support 1-op 32-bit and 2/3-op 32-bit IMUL.
			op_width(instr, 0) == Width::B32
		}
		Mnemonic::Mul => op_width(instr, 0) == Width::B32,
		Mnemonic::Div | Mnemonic::Idiv => {
			matches!(instr.op0_kind(), OpKind::Register | OpKind::Memory)
				&& op_width(instr, 0) == Width::B32
		}

		Mnemonic::Bt | Mnemonic::Bts | Mnemonic::Btr | Mnemonic::Btc => {
			op_width(instr, 0) == Width::B32
				&& (instr.op0_kind() == OpKind::Register || instr.op0_kind() == OpKind::Memory)
		}
		Mnemonic::Bsf | Mnemonic::Bsr => op_width(instr, 0) == Width::B32,

		Mnemonic::Cmovo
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
		| Mnemonic::Cmovg => op_width(instr, 0) == Width::B32,

		Mnemonic::Push => {
			instr.memory_size() != MemorySize::UInt16
				&& !(instr.op0_kind() == OpKind::Register
					&& (is_seg_reg(instr.op0_register())
						|| reg_width(instr.op0_register()) != Width::B32))
		}
		Mnemonic::Pop => {
			instr.op0_kind() == OpKind::Register
				&& !is_seg_reg(instr.op0_register())
				&& reg_width(instr.op0_register()) == Width::B32
		}
		Mnemonic::Pushad | Mnemonic::Popad => true,

		// iced distinguishes near indirect code pointers (DwordOffset)
		// from ordinary UInt32 data and from far segment:offset pointers.
		Mnemonic::Jmp | Mnemonic::Call => match instr.op0_kind() {
			OpKind::NearBranch32 => true,
			OpKind::Register => reg_width(instr.op0_register()) == Width::B32,
			OpKind::Memory => instr.memory_size() == MemorySize::DwordOffset,
			_ => false,
		},
		Mnemonic::Ret => instr.op_count() == 0 || instr.op0_kind() == OpKind::Immediate16,

		// Scalar SSE / SSE2 on hardware PPC FPU + 128-bit reg/mem moves &
		// bitwise.
		Mnemonic::Movss
		| Mnemonic::Movsd
		| Mnemonic::Addss
		| Mnemonic::Subss
		| Mnemonic::Mulss
		| Mnemonic::Divss
		| Mnemonic::Addsd
		| Mnemonic::Subsd
		| Mnemonic::Mulsd
		| Mnemonic::Divsd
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
		| Mnemonic::Andps
		| Mnemonic::Andpd
		| Mnemonic::Orps
		| Mnemonic::Orpd
		| Mnemonic::Pxor
		| Mnemonic::Pand
		| Mnemonic::Por => {
			// Ensure MOVSD is SSE2 (2 operands), not string MOVSD (0 operands /
			// mem-mem).
			if m == Mnemonic::Movsd {
				instr.op_count() == 2
					&& (is_xmm(instr.op0_register()) || is_xmm(instr.op1_register()))
			} else {
				true
			}
		}
		Mnemonic::Movd => {
			// XMM <-> r/m32 only (leave MMX MOVD on Tier 0).
			is_xmm(instr.op0_register()) || is_xmm(instr.op1_register())
		}
		Mnemonic::Movq => {
			// XMM <-> XMM/m64 only (leave MMX MOVQ on Tier 0).
			is_xmm(instr.op0_register()) || is_xmm(instr.op1_register())
		}

		_ => false,
	}
}

fn needs_default_mxcsr(instr: &Instruction) -> bool {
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
			| Mnemonic::Cvtsd2ss
			| Mnemonic::Cvtsi2ss
	)
}

fn is_terminator(instr: &Instruction) -> bool {
	matches!(
		instr.mnemonic(),
		Mnemonic::Jmp
			| Mnemonic::Call
			| Mnemonic::Ret
			| Mnemonic::Popfd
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
	)
}

fn may_fault(instr: &Instruction) -> bool {
	// String operands are implicit. An empty comparison preserves flags.
	if instr.has_rep_prefix()
		|| instr.has_repne_prefix()
		|| single_movs(instr).is_some()
		|| single_stos(instr).is_some()
	{
		return true;
	}
	if matches!(
		instr.mnemonic(),
		Mnemonic::Div
			| Mnemonic::Idiv
			| Mnemonic::Push
			| Mnemonic::Pop
			| Mnemonic::Pushfd
			| Mnemonic::Popfd
			| Mnemonic::Pushad
			| Mnemonic::Popad
			| Mnemonic::Call
			| Mnemonic::Ret
			| Mnemonic::Leave
	) {
		return true;
	}
	for idx in 0..instr.op_count() {
		if instr.op_kind(idx) == OpKind::Memory && instr.mnemonic() != Mnemonic::Lea {
			return true;
		}
	}
	false
}

/// Returns `(read_flags, written_flags)` over `ARITH_MASK`
/// (`CF|PF|AF|ZF|SF|OF`).
fn flag_usage(instr: &Instruction) -> (u32, u32) {
	let m = instr.mnemonic();
	match m {
		Mnemonic::Add
		| Mnemonic::Sub
		| Mnemonic::Cmp
		| Mnemonic::Neg
		| Mnemonic::And
		| Mnemonic::Or
		| Mnemonic::Xor
		| Mnemonic::Test
		| Mnemonic::Xadd
		| Mnemonic::Cmpxchg
		| Mnemonic::Ucomiss
		| Mnemonic::Comiss
		| Mnemonic::Ucomisd
		| Mnemonic::Comisd => (0, ARITH_MASK),
		Mnemonic::Adc | Mnemonic::Sbb => (CF, ARITH_MASK),
		Mnemonic::Inc | Mnemonic::Dec => (0, ARITH_MASK & !CF),
		Mnemonic::Shl | Mnemonic::Sal | Mnemonic::Shr | Mnemonic::Sar => {
			// Variable shift by CL may have count == 0 (leaves flags
			// untouched); non-zero shifts overwrite all arithmetic flags
			// (clearing undefined AF).
			if instr.op1_kind() == OpKind::Register {
				(ARITH_MASK, ARITH_MASK)
			} else if (instr.immediate8() & 0x1F) == 0 {
				(0, 0)
			} else {
				(0, ARITH_MASK)
			}
		}
		Mnemonic::Rol | Mnemonic::Ror => {
			if instr.op1_kind() == OpKind::Register {
				(CF | OF, CF | OF)
			} else if (instr.immediate8() & 0x1F) == 0 {
				(0, 0)
			} else {
				(0, CF | OF)
			}
		}
		Mnemonic::Imul | Mnemonic::Mul => (0, ARITH_MASK),
		Mnemonic::Bt | Mnemonic::Bts | Mnemonic::Btr | Mnemonic::Btc => (0, CF),
		Mnemonic::Bsf | Mnemonic::Bsr | Mnemonic::Cmpxchg8b => (0, ZF),
		Mnemonic::Clc | Mnemonic::Stc => (0, CF),
		Mnemonic::Cmc => (CF, CF),
		Mnemonic::Lahf | Mnemonic::Pushfd => (ARITH_MASK, 0),
		Mnemonic::Sahf => (0, CF | PF | AF | ZF | SF),
		Mnemonic::Popfd => (0, ARITH_MASK),
		m if block::reads_flags(m) => (CF | ZF | PF, 0),
		m if block::writes_flags(m) => (0, ARITH_MASK),
		Mnemonic::Loope | Mnemonic::Loopne => (ZF, 0),
		_ => {
			if let Some(cc) = jcc_code(m)
				.or_else(|| setcc_code(m))
				.or_else(|| cmovcc_code(m))
			{
				(jcc_read_mask(cc), 0)
			} else {
				(0, 0)
			}
		}
	}
}

fn jcc_read_mask(cc: u8) -> u32 {
	match cc & 0xF {
		0x0 | 0x1 => OF,
		0x2 | 0x3 => CF,
		0x4 | 0x5 => ZF,
		0x6 | 0x7 => CF | ZF,
		0x8 | 0x9 => SF,
		0xA | 0xB => PF,
		0xC | 0xD => SF | OF,
		0xE | 0xF => ZF | SF | OF,
		_ => ARITH_MASK,
	}
}

fn is_seg_reg(reg: Register) -> bool {
	matches!(
		reg,
		Register::CS | Register::DS | Register::ES | Register::FS | Register::GS | Register::SS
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

fn xmm_idx(reg: Register) -> usize {
	match reg {
		Register::XMM0 => 0,
		Register::XMM1 => 1,
		Register::XMM2 => 2,
		Register::XMM3 => 3,
		Register::XMM4 => 4,
		Register::XMM5 => 5,
		Register::XMM6 => 6,
		Register::XMM7 => 7,
		_ => 0,
	}
}

fn xmm_off(reg: Register) -> i16 {
	OFF_XMM + (xmm_idx(reg) as i16) * 16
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

fn mem_width(size: MemorySize) -> Width {
	match size {
		MemorySize::UInt8 | MemorySize::Int8 => Width::B8,
		MemorySize::UInt16 | MemorySize::Int16 => Width::B16,
		_ => Width::B32,
	}
}

fn op_width(instr: &Instruction, idx: u32) -> Width {
	match instr.op_kind(idx) {
		OpKind::Register => reg_width(instr.op_register(idx)),
		OpKind::Memory => mem_width(instr.memory_size()),
		OpKind::Immediate8 => Width::B8,
		OpKind::Immediate16 | OpKind::Immediate8to16 => Width::B16,
		_ => Width::B32,
	}
}

fn reg_base_idx(reg: Register) -> Option<usize> {
	match reg {
		Register::AL | Register::AH | Register::AX | Register::EAX => Some(REG_EAX),
		Register::CL | Register::CH | Register::CX | Register::ECX => Some(REG_ECX),
		Register::DL | Register::DH | Register::DX | Register::EDX => Some(REG_EDX),
		Register::BL | Register::BH | Register::BX | Register::EBX => Some(REG_EBX),
		Register::SP | Register::ESP => Some(REG_ESP),
		Register::BP | Register::EBP => Some(REG_EBP),
		Register::SI | Register::ESI => Some(REG_ESI),
		Register::DI | Register::EDI => Some(REG_EDI),
		_ => None,
	}
}

fn is_high_byte(reg: Register) -> bool {
	matches!(
		reg,
		Register::AH | Register::CH | Register::DH | Register::BH
	)
}

fn jcc_code(m: Mnemonic) -> Option<u8> {
	Some(match m {
		Mnemonic::Jo => 0x0,
		Mnemonic::Jno => 0x1,
		Mnemonic::Jb => 0x2,
		Mnemonic::Jae => 0x3,
		Mnemonic::Je => 0x4,
		Mnemonic::Jne => 0x5,
		Mnemonic::Jbe => 0x6,
		Mnemonic::Ja => 0x7,
		Mnemonic::Js => 0x8,
		Mnemonic::Jns => 0x9,
		Mnemonic::Jp => 0xA,
		Mnemonic::Jnp => 0xB,
		Mnemonic::Jl => 0xC,
		Mnemonic::Jge => 0xD,
		Mnemonic::Jle => 0xE,
		Mnemonic::Jg => 0xF,
		_ => return None,
	})
}

fn setcc_code(m: Mnemonic) -> Option<u8> {
	Some(match m {
		Mnemonic::Seto => 0x0,
		Mnemonic::Setno => 0x1,
		Mnemonic::Setb => 0x2,
		Mnemonic::Setae => 0x3,
		Mnemonic::Sete => 0x4,
		Mnemonic::Setne => 0x5,
		Mnemonic::Setbe => 0x6,
		Mnemonic::Seta => 0x7,
		Mnemonic::Sets => 0x8,
		Mnemonic::Setns => 0x9,
		Mnemonic::Setp => 0xA,
		Mnemonic::Setnp => 0xB,
		Mnemonic::Setl => 0xC,
		Mnemonic::Setge => 0xD,
		Mnemonic::Setle => 0xE,
		Mnemonic::Setg => 0xF,
		_ => return None,
	})
}

fn cmovcc_code(m: Mnemonic) -> Option<u8> {
	Some(match m {
		Mnemonic::Cmovo => 0x0,
		Mnemonic::Cmovno => 0x1,
		Mnemonic::Cmovb => 0x2,
		Mnemonic::Cmovae => 0x3,
		Mnemonic::Cmove => 0x4,
		Mnemonic::Cmovne => 0x5,
		Mnemonic::Cmovbe => 0x6,
		Mnemonic::Cmova => 0x7,
		Mnemonic::Cmovs => 0x8,
		Mnemonic::Cmovns => 0x9,
		Mnemonic::Cmovp => 0xA,
		Mnemonic::Cmovnp => 0xB,
		Mnemonic::Cmovl => 0xC,
		Mnemonic::Cmovge => 0xD,
		Mnemonic::Cmovle => 0xE,
		Mnemonic::Cmovg => 0xF,
		_ => return None,
	})
}

struct ColdExit {
	branch: BranchFixup,
	ip: u32,
	reason: u32,
}

struct ColdDiv64 {
	branch: BranchFixup,
	resume: usize,
	ip: u32,
	divisor: u8,
	signed: bool,
}

struct ColdRepMovsd {
	branch: BranchFixup,
	done: usize,
	ip: u32,
}

struct BlockCompiler<'a, T> {
	em: PpcEmitter,
	target: &'a mut T,
	helpers: JitHelpers,
	faults: Vec<FaultEntry>,
	chain_slots: Vec<ChainSlotDesc>,
	dispatch: Option<DispatchFixup>,
	pending_ic: Option<(usize, BranchFixup, BranchFixup)>,
	carry_fixups: Vec<usize>,
	lazy: LazyState,
	live_cr: u8,
	/// Bitmask of 32-bit x86 GPRs (`1 << REG_*`) proven 4-byte aligned on all
	/// paths reaching the current instruction.
	aligned_gprs: u8,
	cold_chains: Vec<(BranchFixup, u32)>,
	cold_exits: Vec<ColdExit>,
	cold_div64: Vec<ColdDiv64>,
	x87_slow: Vec<x87::X87Slow>,
	cold_rep_movsd: Vec<ColdRepMovsd>,
	unaligned: Vec<memory::Unaligned>,
}

fn is_abs32_mem(instr: &Instruction) -> bool {
	instr.op0_kind() == OpKind::Memory
		&& instr.memory_base() == Register::None
		&& instr.memory_index() == Register::None
		&& instr.memory_segment() != Register::FS
		&& instr.memory_displ_size() != 2
}

fn imm32_operand(instr: &Instruction, idx: u32) -> Option<u32> {
	match instr.op_kind(idx) {
		OpKind::Immediate8to32 => Some(instr.immediate8to32() as u32),
		OpKind::Immediate32 => Some(instr.immediate32()),
		_ => None,
	}
}

fn uses_aligned_esp_slot(instr: &Instruction) -> bool {
	if matches!(
		instr.mnemonic(),
		Mnemonic::Lea | Mnemonic::Pushad | Mnemonic::Popad
	) || instr.has_rep_prefix()
		|| instr.has_repne_prefix()
		|| single_movs(instr).is_some()
		|| single_stos(instr).is_some()
	{
		return false;
	}
	(0..instr.op_count()).any(|idx| instr.op_kind(idx) == OpKind::Memory)
		&& instr.memory_base() == Register::ESP
		&& instr.memory_index() == Register::None
		&& instr.memory_segment() != Register::FS
		&& instr.memory_displ_size() != 2
		&& mem_width(instr.memory_size()) == Width::B32
		&& i16::try_from(instr.memory_displacement32() as i32).is_ok_and(|disp| (disp & 3) == 0)
}

impl<T: BlockTarget> BlockCompiler<'_, T> {
	#[inline]
	fn is_gpr_aligned(&self, idx: usize) -> bool {
		(self.aligned_gprs & (1 << idx)) != 0
	}

	#[inline]
	fn set_gpr_aligned(&mut self, idx: usize, aligned: bool) {
		if aligned {
			self.aligned_gprs |= 1 << idx;
		} else {
			self.aligned_gprs &= !(1 << idx);
		}
	}

	fn branch_to_cold_exit(&mut self, branch: BranchFixup, ip: u32, reason: u32) {
		self.cold_exits.push(ColdExit { branch, ip, reason });
	}

	fn emit_cold_exits(&mut self) {
		let exits = core::mem::take(&mut self.cold_exits);
		let mut emitted: Vec<(u32, u32, usize)> = Vec::new();
		for exit in exits {
			if let Some(&(_, _, target)) = emitted
				.iter()
				.find(|&&(ip, reason, _)| ip == exit.ip && reason == exit.reason)
			{
				self.em.patch_to(exit.branch, target);
			} else {
				let target = self.em.len();
				self.em.patch_here(exit.branch);
				self.emit_exit(exit.ip, exit.reason, 0);
				emitted.push((exit.ip, exit.reason, target));
			}
		}
	}

	fn emit_cold_div64(&mut self) {
		for cold in core::mem::take(&mut self.cold_div64) {
			self.em.patch_here(cold.branch);
			// Move divisor first in case it came from a memory load in R_S2.
			self.em.mr(R_S3, cold.divisor);
			self.em.mr(R_S0, R_CPU);
			self.em.mr(R_S1, R_EAX);
			self.em.mr(R_S2, R_EDX);
			self.em.li(R_S4, i16::from(cold.signed));
			if T::OFFLINE {
				self.target.helper(self.em.len());
				self.em.li32_fixed(R_S8, 4);
			} else {
				self.em.li32(R_S8, self.helpers.div64_code);
			}
			self.em.mtctr(R_S8);
			self.em.bctrl();
			self.em.mtlr(R_EXIT);
			self.em.cmpwi(R_S0, 0);
			let ok = self.em.bne_placeholder();
			self.emit_exit(cold.ip, EXIT_INTERPRET, 0);
			self.em.patch_here(ok);
			self.em.lwz(R_EAX, R_CPU, OFF_SCRATCH_F64);
			self.em.lwz(R_EDX, R_CPU, OFF_SCRATCH_F64 + 4);
			self.em.b_to(cold.resume);
		}
	}

	fn emit_cold_rep_movsd(&mut self) {
		for cold in core::mem::take(&mut self.cold_rep_movsd) {
			self.em.patch_here(cold.branch);
			self.em.li(R_S4, 4096);
			self.em.mtctr(R_S4);
			let start = self.em.len();
			self.record_fault(cold.ip);
			self.em.lbz(R_S0, R_ESI, 0);
			self.record_fault(cold.ip);
			self.em.lbz(R_S1, R_ESI, 1);
			self.record_fault(cold.ip);
			self.em.lbz(R_S2, R_ESI, 2);
			self.record_fault(cold.ip);
			self.em.lbz(R_S3, R_ESI, 3);
			self.record_fault(cold.ip);
			self.em.stb(R_S0, R_EDI, 0);
			self.record_fault(cold.ip);
			self.em.stb(R_S1, R_EDI, 1);
			self.record_fault(cold.ip);
			self.em.stb(R_S2, R_EDI, 2);
			self.record_fault(cold.ip);
			self.em.stb(R_S3, R_EDI, 3);
			self.em.addi(R_ESI, R_ESI, 4);
			self.em.addi(R_EDI, R_EDI, 4);
			self.em.addic_dot(R_ECX, R_ECX, -1);
			let more = self.em.bne_placeholder();
			self.em.b_to(cold.done);
			self.em.patch_here(more);
			self.em.bdnz_to(start);
			self.emit_exit(cold.ip, EXIT_BUDGET, 0);
		}
	}

	fn emit_cold_chains(&mut self) {
		for (branch, target_eip) in core::mem::take(&mut self.cold_chains) {
			self.em.patch_here(branch);
			self.target.rebase(self.em.len());
			self.em.li32_fixed(R_S0, target_eip);
			self.em.li(R_S1, EXIT_CHAIN as i16);
			self.em.blr();
		}
	}

	fn finish(mut self, entry_eip: u32, end_eip: u32) -> CompileOutcome {
		let cold_offset = self.em.len();
		self.emit_cold_chains();
		self.emit_cold_exits();
		self.emit_cold_div64();
		self.emit_x87_slow();
		self.emit_cold_rep_movsd();
		self.emit_unaligned_paths();
		let ic_slot = self.pending_ic.map(|(hot_word, miss, budget)| {
			let cold_miss_word = self.em.len();
			self.em.patch_here(miss);
			// First miss requests patching via EXIT_CHAIN with IC_SLOT_FLAG.
			// Once patched, this first word becomes `b INDR` so polymorphic
			// sites never trap back to Rust again.
			self.em.li(R_S1, EXIT_CHAIN as i16);
			self.em.li32_fixed(R_S2, 0);
			self.em.blr();
			self.em.patch_here(budget);
			self.em.li(R_S1, EXIT_BUDGET as i16);
			self.em.li(R_S2, 0);
			self.em.blr();
			IcSlotDesc {
				hot_word,
				cold_miss_word,
			}
		});
		CompileOutcome::Block(CompiledBlockBuf {
			entry_eip,
			end_eip,
			code: self.em.code,
			cold_offset,
			faults: self.faults,
			chain_slots: self.chain_slots,
			dispatch: self.dispatch,
			ic_slot,
			carry_fixups: self.carry_fixups,
		})
	}

	#[inline]
	fn record_fault(&mut self, x86_eip: u32) {
		self.faults.push(FaultEntry {
			ppc_pc: self.em.byte_offset(),
			x86_eip,
		});
	}

	/// Materializes deferred lazy flags into `R_EFLAGS` if they might be
	/// pending.
	fn materialize_flags_if_needed(&mut self) {
		match self.lazy {
			LazyState::Clean => return,
			LazyState::Unknown => {
				self.em.cmpwi(R_LAZY_OP, 0);
				let skip = self.em.beq_placeholder();
				self.emit_materialize_call();
				self.em.patch_here(skip);
			}
			LazyState::Dirty { .. } => {
				self.emit_materialize_call();
			}
		}
		self.lazy = LazyState::Clean;
	}

	fn emit_materialize_call(&mut self) {
		self.em.mr(R_S0, R_EFLAGS);
		self.em.mr(R_S1, R_LAZY_OP);
		self.em.mr(R_S2, R_LAZY_LHS);
		self.em.mr(R_S3, R_LAZY_RHS);
		self.em.mr(R_S4, R_LAZY_RES);
		if T::OFFLINE {
			self.target.helper(self.em.len());
			self.em.li32_fixed(R_S8, 0);
		} else {
			self.em.li32(R_S8, self.helpers.materialize_flags_code);
		}
		self.em.mtctr(R_S8);
		self.em.bctrl();
		self.live_cr = 0;
		// Restore LR to the trampoline so NT4 PPC leaf-function SEH unwind
		// always finds jit_enter_ppc's .pdata entry on any later fault.
		self.em.mtlr(R_EXIT);
		self.em.mr(R_EFLAGS, R_S0);
		self.em.li(R_LAZY_OP, LAZY_NONE as i16);
	}

	fn set_lazy(&mut self, op: u32, lhs: u8, rhs: u8, res: u8) {
		self.em.mr(R_LAZY_LHS, lhs);
		self.em.mr(R_LAZY_RHS, rhs);
		self.em.mr(R_LAZY_RES, res);
		self.set_lazy_op(op);
	}

	fn set_lazy_logic(&mut self, op: u32, res: u8) {
		self.em.mr(R_LAZY_RES, res);
		self.set_lazy_op(op);
	}

	fn set_lazy_op(&mut self, op: u32) {
		self.live_cr = 0;
		if !matches!(self.lazy, LazyState::Dirty {op: previous, ..} if op == previous) {
			self.em.li(R_LAZY_OP, op as i16);
		}
		self.lazy = LazyState::Dirty {
			op,
			carry_in: false,
		};
	}

	fn emit_guest_address(&mut self, dst: u8, addr: u32) {
		if T::OFFLINE {
			self.target.rebase(self.em.len());
			self.em.li32_fixed(dst, addr);
		} else {
			self.em.li32(dst, addr);
		}
	}

	fn emit_exit(&mut self, next_eip: u32, reason: u32, payload: u32) {
		self.emit_guest_address(R_S0, next_eip);
		self.em.li32(R_S1, reason);
		if reason == EXIT_BOP {
			self.emit_guest_address(R_S2, payload);
		} else {
			self.em.li32(R_S2, payload);
		}
		// LR always points to the trampoline, including after helper calls.
		self.em.blr();
	}

	/// Emit a patchable direct-branch chain slot.
	fn emit_chain_exit(&mut self, target_eip: u32) {
		let insn_offset = self.em.len();
		self.chain_slots.push(ChainSlotDesc {
			insn_offset,
			target_eip,
		});
		if T::WOWPPC {
			// +0..+1: slot ID until linked, then budget countdown + bgt/ble.
			// +2: jumps to the 4-word cold stub (or becomes `b far_target`).
			self.em.li32_fixed(R_S2, 0);
			let to_cold = self.em.b_placeholder();
			self.cold_chains.push((to_cold, target_eip));
			debug_assert_eq!(self.em.len() - insn_offset, COMPACT_CHAIN_INSNS);
			return;
		}
		self.em.nop();
		self.em.nop();
		self.em.nop();
		// +3..+4: target x86 EIP
		self.target.rebase(self.em.len());
		self.em.li32_fixed(R_S0, target_eip);
		// +5: patched to `li r4, EXIT_BUDGET`
		self.em.li(R_S1, EXIT_CHAIN as i16);
		// +6..+7: patched with `slot_idx` when installed in JitCache
		self.em.li32_fixed(R_S2, 0);
		// +8..+9: return to trampoline
		self.em.mtctr(R_EXIT);
		self.em.bctr();
		debug_assert_eq!(self.em.len() - insn_offset, LEGACY_SLOT_INSNS);
	}

	fn emit_ic_dispatch(&mut self, target_reg: u8) {
		self.em.mr(R_S0, target_reg);
		let hot_word = self.em.len();
		// +0..+1: cached guest VA (0 = unpatched; page 0 is never executable)
		self.em.li32_fixed(R_S1, 0);
		// +2..+3: compare and branch to cold miss stub on mismatch
		self.em.cmpw(R_S0, R_S1);
		let miss = self.em.bne_placeholder();
		// +4..+6: budget check + patched unconditional `b target` (BTIC-folded)
		self.em.addic_dot(R_BUDGET, R_BUDGET, -1);
		let budget = self.em.ble_placeholder();
		self.em.nop();
		debug_assert_eq!(self.em.len() - hot_word, IC_SLOT_INSNS);
		self.pending_ic = Some((hot_word, miss, budget));
	}

	fn emit_indirect_dispatch(&mut self, target_reg: u8, is_return: bool) {
		self.em.mr(R_S0, target_reg);
		if T::WOWPPC {
			// Each block has at most one terminal indirect transfer.
			self.dispatch = Some(DispatchFixup {
				word: self.em.len(),
				is_return,
			});
			self.em.nop();
		} else {
			super::dispatch::emit_probe(
				&mut self.em,
				DISPATCH_TABLE_BITS,
				super::dispatch::ProbeMode::GlobalOnly,
			);
		}
	}

	// --- Operand helpers ---

	/// Reads x86 register into `dst` (zero-extended for 8/16-bit).
	fn emit_read_reg(&mut self, reg: Register, dst: u8) {
		let Some(idx) = reg_base_idx(reg) else {
			self.em.li(dst, 0);
			return;
		};
		let ppc = x86_gpr(idx);
		match reg_width(reg) {
			Width::B32 => self.em.mr(dst, ppc),
			Width::B16 => self.em.rlwinm(dst, ppc, 0, 16, 31),
			Width::B8 => {
				if is_high_byte(reg) {
					self.em.rlwinm(dst, ppc, 24, 24, 31);
				} else {
					self.em.rlwinm(dst, ppc, 0, 24, 31);
				}
			}
		}
	}

	/// Writes `src` into x86 register, preserving upper bits for 8/16-bit.
	fn emit_write_reg(&mut self, reg: Register, src: u8) {
		let Some(idx) = reg_base_idx(reg) else {
			return;
		};
		let ppc = x86_gpr(idx);
		match reg_width(reg) {
			Width::B32 => self.em.mr(ppc, src),
			Width::B16 => self.em.rlwimi(ppc, src, 0, 16, 31),
			Width::B8 => {
				if is_high_byte(reg) {
					self.em.rlwimi(ppc, src, 8, 16, 23);
				} else {
					self.em.rlwimi(ppc, src, 0, 24, 31);
				}
			}
		}
	}

	/// Copy directly between pinned x86 GPRs. A 16-bit extension still
	/// needs a temporary to preserve the upper half, even for MOVSX AX,AH.
	fn try_register_move(&mut self, instr: &Instruction) -> bool {
		if instr.op0_kind() != OpKind::Register || instr.op1_kind() != OpKind::Register {
			return false;
		}
		let dst = instr.op0_register();
		let src = instr.op1_register();
		let (Some(rd), Some(rs)) = (reg_base_idx(dst), reg_base_idx(src)) else {
			return false;
		};
		let (rd, rs) = (x86_gpr(rd), x86_gpr(rs));
		let dst_width = reg_width(dst);
		let src_width = reg_width(src);
		if dst_width == src_width {
			if dst == src {
				return true;
			}
			if dst_width == Width::B8 {
				// Rotate into place. PPC mask bit 0 is the most significant.
				let from = 8 * u8::from(is_high_byte(src));
				let to = 8 * u8::from(is_high_byte(dst));
				self.em
					.rlwimi(rd, rs, (32 + to - from) & 31, 24 - to, 31 - to);
			} else {
				self.emit_write_reg(dst, rs);
			}
			return true;
		}

		let out = if dst_width == Width::B32 { rd } else { R_S0 };
		if instr.mnemonic() == Mnemonic::Movsx {
			if is_high_byte(src) {
				self.emit_read_reg(src, out);
				self.em.extsb(out, out);
			} else {
				self.emit_sext_width(out, rs, src_width);
			}
		} else {
			self.emit_read_reg(src, out);
		}
		if dst_width == Width::B16 {
			self.em.rlwimi(rd, out, 0, 16, 31);
		}
		true
	}

	/// Computes raw effective address (without segment base) into `dst`.
	/// Clobbers `tmp` (must differ from `dst`).
	fn emit_effective_addr(&mut self, instr: &Instruction, dst: u8, tmp: u8) {
		let base = instr.memory_base();
		let index = instr.memory_index();
		let scale = instr.memory_index_scale();
		let disp = instr.memory_displacement32();

		// Keep input GPRs in place. The caller supplies scratch registers
		// so computing a scaled index never destroys a guest operand.
		let base_reg = reg_base_idx(base).map(x86_gpr);
		let index_reg = reg_base_idx(index).map(x86_gpr);
		let addr = match (base_reg, index_reg) {
			(Some(a), Some(b)) => {
				if scale == 1 {
					self.em.add(dst, a, b);
				} else {
					self.em.slwi(tmp, b, scale.trailing_zeros() as u8);
					self.em.add(dst, a, tmp);
				}
				Some(dst)
			}
			(Some(a), None) => Some(a),
			(None, Some(b)) if scale == 1 => Some(b),
			(None, Some(b)) => {
				self.em.slwi(dst, b, scale.trailing_zeros() as u8);
				Some(dst)
			}
			(None, None) => None,
		};
		match (addr, self.target.relocated(instr.ip32(), OpKind::Memory)) {
			(Some(reg), true) => {
				// The low half is signed. Only the high half changes for
				// NT's 64 KiB-aligned image relocations.
				self.target.rebase(self.em.len());
				self.em
					.addis(dst, reg, (disp.wrapping_add(0x8000) >> 16) as i16);
				if disp as i16 != 0 {
					self.em.addi(dst, dst, disp as i16);
				}
			}
			(Some(reg), false) => self.em.add_imm32(dst, reg, disp),
			(None, true) => self.emit_guest_address(dst, disp),
			(None, false) => self.em.li32(dst, disp),
		}
		if instr.memory_displ_size() == 2
			|| matches!(
				base,
				Register::BX | Register::BP | Register::SI | Register::DI
			)
			|| matches!(index, Register::SI | Register::DI)
		{
			self.em.rlwinm(dst, dst, 0, 16, 31);
		}
	}

	/// Computes linear address (including `FS:` base when overridden) into
	/// `dst`.
	fn emit_linear_addr(&mut self, instr: &Instruction, dst: u8, tmp: u8) {
		self.emit_effective_addr(instr, dst, tmp);
		if instr.memory_segment() == Register::FS {
			self.em.add(dst, dst, R_FSBASE);
		}
	}

	/// Reads operand `idx` into `dst`. May clobber `tmp` if operand is Memory.
	fn emit_read_op(&mut self, instr: &Instruction, idx: u32, dst: u8, tmp: u8) {
		match instr.op_kind(idx) {
			OpKind::Register => self.emit_read_reg(instr.op_register(idx), dst),
			OpKind::Memory => self.load_operand(instr, dst, tmp, R_S8),
			OpKind::Immediate8 => self.em.li32(dst, u32::from(instr.immediate8())),
			OpKind::Immediate8_2nd => self.em.li32(dst, u32::from(instr.immediate8_2nd())),
			OpKind::Immediate16 => self.em.li32(dst, u32::from(instr.immediate16())),
			OpKind::Immediate32 if self.target.relocated(instr.ip32(), OpKind::Immediate32) => {
				self.emit_guest_address(dst, instr.immediate32());
			}
			OpKind::Immediate32 => self.em.li32(dst, instr.immediate32()),
			OpKind::Immediate8to16 => self.em.li32(dst, instr.immediate8to16() as u16 as u32),
			OpKind::Immediate8to32 => self.em.li32(dst, instr.immediate8to32() as u32),
			_ => self.em.li32(dst, instr.immediate(idx) as u32),
		}
	}

	/// Writes `val_reg` to operand `idx`. May clobber `tmp1`, `tmp2`.
	fn emit_write_op(&mut self, instr: &Instruction, idx: u32, val_reg: u8, tmp1: u8, tmp2: u8) {
		match instr.op_kind(idx) {
			OpKind::Register => self.emit_write_reg(instr.op_register(idx), val_reg),
			OpKind::Memory => {
				self.store_operand(instr, val_reg, tmp1, tmp2);
			}
			_ => {}
		}
	}

	fn emit_mask_width(&mut self, dst: u8, src: u8, w: Width) {
		match w {
			Width::B8 => self.em.rlwinm(dst, src, 0, 24, 31),
			Width::B16 => self.em.rlwinm(dst, src, 0, 16, 31),
			Width::B32 => self.em.mr(dst, src),
		}
	}

	fn emit_sext_width(&mut self, dst: u8, src: u8, w: Width) {
		match w {
			Width::B8 => self.em.extsb(dst, src),
			Width::B16 => self.em.extsh(dst, src),
			Width::B32 => self.em.mr(dst, src),
		}
	}

	fn emit_branch_cc_true(&mut self, cc: u8) -> BranchFixup {
		if let Some((bo, bit)) = self.deferred_condition(cc) {
			return self.em.bc_placeholder(bo, bit);
		}
		self.materialize_flags_if_needed();
		match cc & 0xF {
			0x0 => {
				self.em.andi_dot(R_S5, R_EFLAGS, OF as u16);
				self.em.bne_placeholder()
			}
			0x1 => {
				self.em.andi_dot(R_S5, R_EFLAGS, OF as u16);
				self.em.beq_placeholder()
			}
			0x2 => {
				self.em.andi_dot(R_S5, R_EFLAGS, CF as u16);
				self.em.bne_placeholder()
			}
			0x3 => {
				self.em.andi_dot(R_S5, R_EFLAGS, CF as u16);
				self.em.beq_placeholder()
			}
			0x4 => {
				self.em.andi_dot(R_S5, R_EFLAGS, ZF as u16);
				self.em.bne_placeholder()
			}
			0x5 => {
				self.em.andi_dot(R_S5, R_EFLAGS, ZF as u16);
				self.em.beq_placeholder()
			}
			0x6 => {
				// CF || ZF
				self.em.andi_dot(R_S5, R_EFLAGS, (CF | ZF) as u16);
				self.em.bne_placeholder()
			}
			0x7 => {
				// !CF && !ZF
				self.em.andi_dot(R_S5, R_EFLAGS, (CF | ZF) as u16);
				self.em.beq_placeholder()
			}
			0x8 => {
				self.em.andi_dot(R_S5, R_EFLAGS, SF as u16);
				self.em.bne_placeholder()
			}
			0x9 => {
				self.em.andi_dot(R_S5, R_EFLAGS, SF as u16);
				self.em.beq_placeholder()
			}
			0xA => {
				self.em.andi_dot(R_S5, R_EFLAGS, PF as u16);
				self.em.bne_placeholder()
			}
			0xB => {
				self.em.andi_dot(R_S5, R_EFLAGS, PF as u16);
				self.em.beq_placeholder()
			}
			0xC | 0xD => {
				// SF != OF (0xC) or SF == OF (0xD). Align OF (bit 11) onto SF
				// (bit 7): >> 4.
				self.em.srwi(R_S5, R_EFLAGS, 4);
				self.em.xor(R_S5, R_S5, R_EFLAGS);
				self.em.andi_dot(R_S5, R_S5, SF as u16);
				if (cc & 1) == 0 {
					self.em.bne_placeholder()
				} else {
					self.em.beq_placeholder()
				}
			}
			0xE | 0xF => {
				// LE: ZF || (SF != OF); G: !ZF && (SF == OF).
				self.em.srwi(R_S5, R_EFLAGS, 4);
				self.em.xor(R_S5, R_S5, R_EFLAGS);
				self.em.andi_dot(R_S5, R_S5, SF as u16);
				self.em.andi_dot(R_S6, R_EFLAGS, ZF as u16);
				self.em.or_dot(R_S5, R_S5, R_S6);
				if (cc & 1) == 0 {
					self.em.bne_placeholder()
				} else {
					self.em.beq_placeholder()
				}
			}
			_ => unreachable!(),
		}
	}

	fn store_conditional(&mut self, ip: u32, src: u8, retry: usize) {
		// A read-only page can let LWARX succeed but fault on STWCX.
		// The guest flags still describe the preceding instruction.
		self.record_fault(ip);
		self.em.stwcx_dot(src, 0, R_S7);
		self.em.bc_to(BO_FALSE, CR0_EQ, retry);
		self.em.isync();
	}

	fn emit_atomic32(&mut self, instr: &Instruction, need_flags: u32) {
		let m = instr.mnemonic();
		let ip = instr.ip32();
		if need_flags != 0 && matches!(m, Mnemonic::Inc | Mnemonic::Dec) {
			self.ensure_carry();
		}
		let aligned = self.is_linear_addr_aligned(instr, Width::B32);
		self.emit_linear_addr(instr, R_S7, R_S6);
		if !aligned {
			// Hardware `lwarx`/`stwcx.` requires 4-byte alignment; fall back to
			// Tier 0 if an unaligned atomic ever occurs.
			self.em.andi_dot(R_S3, R_S7, 3);
			let unaligned = self.em.bne_placeholder();
			self.branch_to_cold_exit(unaligned, ip, EXIT_INTERPRET);
		}

		let xchg_reg = if m == Mnemonic::Xchg {
			if instr.op0_kind() == OpKind::Register {
				instr.op0_register()
			} else {
				instr.op1_register()
			}
		} else {
			Register::None
		};
		match m {
			Mnemonic::Add | Mnemonic::Sub | Mnemonic::Xadd | Mnemonic::Cmpxchg => {
				self.emit_read_op(instr, 1, R_S1, R_S5);
			}
			Mnemonic::Xchg => {
				self.emit_read_reg(xchg_reg, R_S1);
			}
			_ => {}
		}
		if m == Mnemonic::Cmpxchg {
			self.em.mr(R_S3, R_EAX);
		}

		self.em.sync();
		let retry = self.em.len();
		self.record_fault(ip);
		self.em.lwarx(R_S0, 0, R_S7);
		match m {
			Mnemonic::Inc => {
				self.em.addi(R_S2, R_S0, 1);
				self.store_conditional(ip, R_S2, retry);
				if need_flags != 0 {
					self.em.li(R_S1, 1);
					self.set_lazy(LAZY_INC32, R_S0, R_S1, R_S2);
				}
			}
			Mnemonic::Dec => {
				self.em.addi(R_S2, R_S0, -1);
				self.store_conditional(ip, R_S2, retry);
				if need_flags != 0 {
					self.em.li(R_S1, 1);
					self.set_lazy(LAZY_DEC32, R_S0, R_S1, R_S2);
				}
			}
			Mnemonic::Add => {
				self.em.add(R_S2, R_S0, R_S1);
				self.store_conditional(ip, R_S2, retry);
				if need_flags != 0 {
					self.set_lazy(LAZY_ADD32, R_S0, R_S1, R_S2);
				}
			}
			Mnemonic::Sub => {
				self.em.sub(R_S2, R_S0, R_S1);
				self.store_conditional(ip, R_S2, retry);
				if need_flags != 0 {
					self.set_lazy(LAZY_SUB32, R_S0, R_S1, R_S2);
				}
			}
			Mnemonic::Xadd => {
				self.em.add(R_S2, R_S0, R_S1);
				self.store_conditional(ip, R_S2, retry);
				self.emit_write_reg(instr.op1_register(), R_S0);
				if need_flags != 0 {
					self.set_lazy(LAZY_ADD32, R_S0, R_S1, R_S2);
				}
			}
			Mnemonic::Xchg => {
				self.store_conditional(ip, R_S1, retry);
				self.emit_write_reg(xchg_reg, R_S0);
			}
			Mnemonic::Cmpxchg => {
				self.em.cmpw(R_S0, R_S3);
				let mismatch = self.em.bne_placeholder();
				self.store_conditional(ip, R_S1, retry);
				let done = self.em.b_placeholder();
				self.em.patch_here(mismatch);
				self.em.mr(R_EAX, R_S0);
				self.em.patch_here(done);
				if need_flags != 0 {
					self.em.sub(R_S2, R_S3, R_S0);
					self.set_lazy(LAZY_SUB32, R_S3, R_S0, R_S2);
				}
			}
			_ => unreachable!(),
		}
	}

	/// Calls the PowerXP 64-bit CAS user helper (`0xFFFFEC40`) directly via
	/// `bctrl`. The helper preserves `r14..r31` and runs a UP restartable
	/// atomic sequence for 8-byte aligned targets or kernel syscall `0x3000`
	/// otherwise, delivering exact faults with `LR = bctrl + 4`.
	fn emit_cmpxchg8b(&mut self, instr: &Instruction, need_flags: u32) {
		let ip = instr.ip32();
		if need_flags != 0 {
			self.materialize_flags_if_needed();
		}
		self.emit_linear_addr(instr, R_S0, R_S7);
		self.em.mr(R_S1, R_EAX);
		self.em.mr(R_S2, R_EDX);
		self.em.mr(R_S3, R_EBX);
		self.em.mr(R_S4, R_ECX);
		if T::OFFLINE {
			self.target.helper(self.em.len());
			self.em.li32_fixed(R_S8, 2);
		} else {
			self.em.li32(R_S8, self.helpers.cmpxchg64_code);
		}
		self.em.mtctr(R_S8);
		self.record_fault(ip);
		self.em.bctrl();
		self.live_cr = 0;
		self.em.mtlr(R_EXIT);

		self.em.cmpwi(R_S2, 0);
		let mismatch = self.em.beq_placeholder();
		if need_flags != 0 {
			self.em.ori(R_EFLAGS, R_EFLAGS, ZF as u16);
		}
		let done = self.em.b_placeholder();
		self.em.patch_here(mismatch);
		self.em.mr(R_EAX, R_S0);
		self.em.mr(R_EDX, R_S1);
		if need_flags != 0 {
			// Clear ZF (x86 bit 6 = PPC bit 25) without disturbing other flags.
			self.em.rlwinm(R_EFLAGS, R_EFLAGS, 0, 26, 24);
		}
		self.em.patch_here(done);
	}

	/// Forward copies and byte/word comparisons in VC6/ntdll string routines.
	/// Commit registers one element at a time and keep the original flags until
	/// a comparison finishes, so a fault can restart at the same x86 EIP.
	fn emit_rep(&mut self, instr: &Instruction) {
		let ip = instr.ip32();
		let m = instr.mnemonic();
		let word = m == Mnemonic::Scasw;
		let compare = matches!(m, Mnemonic::Scasb | Mnemonic::Scasw | Mnemonic::Cmpsb);
		let source = matches!(m, Mnemonic::Movsb | Mnemonic::Movsd | Mnemonic::Cmpsb);
		let dword = matches!(m, Mnemonic::Movsd | Mnemonic::Stosd);
		let delta = if dword {
			4
		} else if word {
			2
		} else {
			1
		};
		self.em.cmpwi(R_ECX, 0);
		let empty = self.em.beq_placeholder();
		self.em.andi_dot(R_S0, R_EFLAGS, DF as u16);
		let unaligned_movsd = if m == Mnemonic::Movsd {
			let df_bail = self.em.bne_placeholder();
			self.branch_to_cold_exit(df_bail, ip, EXIT_INTERPRET);
			self.em.or(R_S1, R_ESI, R_EDI);
			self.em.andi_dot(R_S1, R_S1, 3);
			Some(self.em.bne_placeholder())
		} else {
			if dword {
				self.em.andi_dot(R_S1, R_EDI, 3);
				self.em.or_dot(R_S0, R_S0, R_S1);
			} else if word {
				self.em.andi_dot(R_S1, R_EDI, 1);
				self.em.or_dot(R_S0, R_S0, R_S1);
			}
			let bail = self.em.bne_placeholder();
			self.branch_to_cold_exit(bail, ip, EXIT_INTERPRET);
			None
		};

		// strlen/wcslen start with ECX = -1. Bound work without rejecting large
		// counts or reading past the terminator.
		// No calls or indirect transfers inside the loop. CTR tracks the
		// budget while ECX still commits after each successful element.
		self.em.li(R_S4, 4096);
		self.em.mtctr(R_S4);
		match m {
			Mnemonic::Scasb => self.em.andi_dot(R_S0, R_EAX, 0xFF),
			Mnemonic::Scasw => self.em.rlwinm(R_S0, R_EAX, 0, 16, 31),
			_ => {}
		}
		let start = self.em.len();
		if source {
			self.record_fault(ip);
			if dword {
				self.em.lwz(R_S0, R_ESI, 0);
			} else {
				self.em.lbz(R_S0, R_ESI, 0);
			}
		}
		self.record_fault(ip);
		let value = if source { R_S0 } else { R_EAX };
		if compare {
			if word {
				self.em.lhz(R_S1, R_EDI, 0);
			} else {
				self.em.lbz(R_S1, R_EDI, 0);
			}
		} else if dword {
			self.em.stw(value, R_EDI, 0);
		} else {
			self.em.stb(value, R_EDI, 0);
		}
		if source {
			self.em.addi(R_ESI, R_ESI, delta);
		}
		self.em.addi(R_EDI, R_EDI, delta);
		self.em.addic_dot(R_ECX, R_ECX, -1);
		let exhausted = self.em.beq_placeholder();
		let matched = compare.then(|| {
			self.em.cmpw(R_S0, R_S1);
			if instr.has_repne_prefix() {
				self.em.beq_placeholder()
			} else {
				self.em.bne_placeholder()
			}
		});
		self.em.bdnz_to(start);
		self.emit_exit(ip, EXIT_BUDGET, 0);

		self.em.patch_here(exhausted);
		if let Some(stop) = matched {
			self.em.patch_here(stop);
			self.em.sub(R_S2, R_S0, R_S1);
			self.set_lazy(if word { LAZY_SUB16 } else { LAZY_SUB8 }, R_S0, R_S1, R_S2);
			// ECX == 0 at entry skipped the comparison.
			self.lazy = LazyState::Unknown;
		}
		self.em.patch_here(empty);
		if let Some(branch) = unaligned_movsd {
			self.cold_rep_movsd.push(ColdRepMovsd {
				branch,
				done: self.em.len(),
				ip,
			});
		}
	}

	/// Use hardware division when EDX:EAX is the zero- or sign-extension
	/// of EAX. Wide dividends call `jit_div64_32` out-of-line; only `#DE`
	/// (divide-by-zero or quotient overflow) bails to Tier 0 at the original IP.
	fn emit_div32(&mut self, instr: &Instruction) {
		let signed = instr.mnemonic() == Mnemonic::Idiv;
		let divisor = if instr.op0_kind() == OpKind::Memory {
			// Read before checking the dividend. A bad address takes priority
			// over #DE, and the address may itself use EDX or EAX.
			self.load_operand(instr, R_S2, R_S4, R_S7);
			R_S2
		} else {
			x86_gpr(reg_base_idx(instr.op0_register()).expect("DIV/IDIV r32"))
		};
		if signed {
			self.em.srawi(R_S0, R_EAX, 31);
			self.em.cmpw(R_EDX, R_S0);
		} else {
			self.em.cmpwi(R_EDX, 0);
		}
		let ip = instr.ip32();
		let wide = self.em.bne_placeholder();
		let use_helper = T::OFFLINE || self.helpers.div64_code != 0;
		if !use_helper {
			self.branch_to_cold_exit(wide, ip, EXIT_INTERPRET);
		}
		if signed {
			// Both terms are zero only for i32::MIN / -1.
			self.em.xoris(R_S0, R_EAX, 0x8000);
			self.em.addi(R_S1, divisor, 1);
			self.em.or_dot(R_S0, R_S0, R_S1);
			let overflow = self.em.beq_placeholder();
			self.branch_to_cold_exit(overflow, ip, EXIT_INTERPRET);
		}
		self.em.cmpwi(divisor, 0);
		let div_zero = self.em.beq_placeholder();
		self.branch_to_cold_exit(div_zero, ip, EXIT_INTERPRET);

		// The divisor may alias either output. Keep EAX intact through
		// remainder calculation and leave the guest's lazy flags untouched.
		if signed {
			self.em.divw(R_S0, R_EAX, divisor);
		} else {
			self.em.divwu(R_S0, R_EAX, divisor);
		}
		self.em.mullw(R_S1, R_S0, divisor);
		self.em.sub(R_EDX, R_EAX, R_S1);
		self.em.mr(R_EAX, R_S0);
		if use_helper {
			self.live_cr = 0;
			self.cold_div64.push(ColdDiv64 {
				branch: wide,
				resume: self.em.len(),
				ip,
				divisor,
				signed,
			});
		}
	}

	/// Check before reading even the source of a PUSH or indirect CALL.
	/// A misaligned stack restarts the whole instruction in the interpreter.
	fn guard_stack_alignment(&mut self, ip: u32, base: u8) {
		self.em.andi_dot(R_S8, base, 3);
		let unaligned = self.em.bne_placeholder();
		self.branch_to_cold_exit(unaligned, ip, EXIT_INTERPRET);
	}

	fn emit_push32(&mut self, ip: u32, src: u8) {
		// PUSH ESP stores the old ESP. Fault rollback also needs the old ESP.
		self.record_fault(ip);
		self.em.stw(src, R_ESP, -4);
		self.em.addi(R_ESP, R_ESP, -4);
	}

	fn update_aligned_gprs(&mut self, instr: &Instruction) {
		let m = instr.mnemonic();
		if instr.has_rep_prefix() || instr.has_repne_prefix() {
			self.set_gpr_aligned(REG_ECX, false);
			self.set_gpr_aligned(REG_EDI, false);
			if matches!(m, Mnemonic::Movsb | Mnemonic::Movsd | Mnemonic::Cmpsb) {
				self.set_gpr_aligned(REG_ESI, false);
			}
			return;
		}
		if let Some(width) = single_movs(instr) {
			if width != Width::B32 {
				self.set_gpr_aligned(REG_ESI, false);
				self.set_gpr_aligned(REG_EDI, false);
			}
			return;
		}
		if let Some(width) = single_stos(instr) {
			if width != Width::B32 {
				self.set_gpr_aligned(REG_EDI, false);
			}
			return;
		}
		match m {
			Mnemonic::Nop
			| Mnemonic::Pause
			| Mnemonic::Cmp
			| Mnemonic::Test
			| Mnemonic::Clc
			| Mnemonic::Stc
			| Mnemonic::Cmc
			| Mnemonic::Cld
			| Mnemonic::Std
			| Mnemonic::Sahf
			| Mnemonic::Bt
			| Mnemonic::Push
			| Mnemonic::Pushfd
			| Mnemonic::Pushad
			| Mnemonic::Movss
			| Mnemonic::Movsd
			| Mnemonic::Addss
			| Mnemonic::Subss
			| Mnemonic::Mulss
			| Mnemonic::Divss
			| Mnemonic::Addsd
			| Mnemonic::Subsd
			| Mnemonic::Mulsd
			| Mnemonic::Divsd
			| Mnemonic::Ucomiss
			| Mnemonic::Comiss
			| Mnemonic::Ucomisd
			| Mnemonic::Comisd
			| Mnemonic::Cvtss2sd
			| Mnemonic::Cvtsd2ss
			| Mnemonic::Cvtsi2ss
			| Mnemonic::Cvtsi2sd
			| Mnemonic::Movaps
			| Mnemonic::Movups
			| Mnemonic::Movapd
			| Mnemonic::Movupd
			| Mnemonic::Movdqa
			| Mnemonic::Movdqu
			| Mnemonic::Movq
			| Mnemonic::Xorps
			| Mnemonic::Xorpd
			| Mnemonic::Pxor
			| Mnemonic::Andps
			| Mnemonic::Andpd
			| Mnemonic::Pand
			| Mnemonic::Orps
			| Mnemonic::Orpd
			| Mnemonic::Por => {}
			Mnemonic::Fnstsw => {
				if instr.op0_kind() == OpKind::Register {
					self.set_gpr_aligned(REG_EAX, false);
				}
			}
			_ if block::supported(m) => {}
			Mnemonic::Pop => {
				if let Some(dst) = reg_base_idx(instr.op0_register()) {
					self.set_gpr_aligned(dst, false);
				}
			}
			Mnemonic::Popad => {
				self.aligned_gprs &= 1 << REG_ESP;
			}
			Mnemonic::Leave => {
				self.set_gpr_aligned(REG_ESP, true);
				self.set_gpr_aligned(REG_EBP, false);
			}
			Mnemonic::Cbw | Mnemonic::Cwde | Mnemonic::Lahf | Mnemonic::Cmpxchg => {
				self.set_gpr_aligned(REG_EAX, false);
			}
			Mnemonic::Cwd | Mnemonic::Cdq => {
				self.set_gpr_aligned(REG_EDX, false);
			}
			Mnemonic::Mul | Mnemonic::Div | Mnemonic::Idiv | Mnemonic::Cmpxchg8b => {
				self.set_gpr_aligned(REG_EAX, false);
				self.set_gpr_aligned(REG_EDX, false);
			}
			Mnemonic::Imul if instr.op_count() == 1 => {
				self.set_gpr_aligned(REG_EAX, false);
				self.set_gpr_aligned(REG_EDX, false);
			}
			Mnemonic::Xadd => {
				if let Some(idx) = reg_base_idx(instr.op1_register()) {
					self.set_gpr_aligned(idx, false);
				}
			}
			Mnemonic::Xchg => {
				if instr.op0_kind() == OpKind::Register && instr.op1_kind() == OpKind::Register {
					if let (Some(a), Some(b)) = (
						reg_base_idx(instr.op0_register()),
						reg_base_idx(instr.op1_register()),
					) {
						if reg_width(instr.op0_register()) == Width::B32 {
							let al_a = self.is_gpr_aligned(a);
							let al_b = self.is_gpr_aligned(b);
							self.set_gpr_aligned(a, al_b);
							self.set_gpr_aligned(b, al_a);
						} else {
							self.set_gpr_aligned(a, false);
							self.set_gpr_aligned(b, false);
						}
					}
				} else {
					for idx in 0..2 {
						if instr.op_kind(idx) == OpKind::Register
							&& let Some(reg) = reg_base_idx(instr.op_register(idx))
						{
							self.set_gpr_aligned(reg, false);
						}
					}
				}
			}
			Mnemonic::Mov => {
				if instr.op0_kind() == OpKind::Register
					&& let Some(dst) = reg_base_idx(instr.op0_register())
				{
					let aligned = reg_width(instr.op0_register()) == Width::B32
						&& match instr.op1_kind() {
							OpKind::Register => reg_base_idx(instr.op1_register())
								.is_some_and(|src| self.is_gpr_aligned(src)),
							OpKind::Immediate8to32 | OpKind::Immediate32 => {
								imm32_operand(instr, 1).is_some_and(|imm| (imm & 3) == 0)
							}
							_ => false,
						};
					self.set_gpr_aligned(dst, aligned);
				}
			}
			Mnemonic::Lea => {
				if instr.op0_kind() == OpKind::Register
					&& let Some(dst) = reg_base_idx(instr.op0_register())
				{
					let aligned = reg_width(instr.op0_register()) == Width::B32
						&& self.is_linear_addr_aligned(instr, Width::B32);
					self.set_gpr_aligned(dst, aligned);
				}
			}
			Mnemonic::Add | Mnemonic::Sub => {
				if instr.op0_kind() == OpKind::Register
					&& let Some(dst) = reg_base_idx(instr.op0_register())
				{
					let aligned = reg_width(instr.op0_register()) == Width::B32
						&& ((m == Mnemonic::Sub
							&& instr.op1_kind() == OpKind::Register
							&& instr.op0_register() == instr.op1_register())
							|| (self.is_gpr_aligned(dst)
								&& ((instr.op1_kind() == OpKind::Register
									&& reg_base_idx(instr.op1_register())
										.is_some_and(|src| self.is_gpr_aligned(src)))
									|| imm32_operand(instr, 1).is_some_and(|imm| (imm & 3) == 0))));
					self.set_gpr_aligned(dst, aligned);
				}
			}
			Mnemonic::And => {
				if instr.op0_kind() == OpKind::Register
					&& let Some(dst) = reg_base_idx(instr.op0_register())
				{
					let aligned = reg_width(instr.op0_register()) == Width::B32
						&& (self.is_gpr_aligned(dst)
							|| (instr.op1_kind() == OpKind::Register
								&& reg_base_idx(instr.op1_register())
									.is_some_and(|src| self.is_gpr_aligned(src)))
							|| imm32_operand(instr, 1).is_some_and(|imm| (imm & 3) == 0));
					self.set_gpr_aligned(dst, aligned);
				}
			}
			Mnemonic::Xor => {
				if instr.op0_kind() == OpKind::Register
					&& let Some(dst) = reg_base_idx(instr.op0_register())
				{
					let aligned = reg_width(instr.op0_register()) == Width::B32
						&& instr.op1_kind() == OpKind::Register
						&& instr.op0_register() == instr.op1_register();
					self.set_gpr_aligned(dst, aligned);
				}
			}
			Mnemonic::Shl | Mnemonic::Sal => {
				if instr.op0_kind() == OpKind::Register
					&& let Some(dst) = reg_base_idx(instr.op0_register())
				{
					if reg_width(instr.op0_register()) == Width::B32
						&& instr.op1_kind() != OpKind::Register
					{
						if (instr.immediate8() & 0x1F) >= 2 {
							self.set_gpr_aligned(dst, true);
						}
					} else {
						self.set_gpr_aligned(dst, false);
					}
				}
			}
			Mnemonic::Movzx
			| Mnemonic::Movsx
			| Mnemonic::Bswap
			| Mnemonic::Adc
			| Mnemonic::Sbb
			| Mnemonic::Or
			| Mnemonic::Inc
			| Mnemonic::Dec
			| Mnemonic::Neg
			| Mnemonic::Not
			| Mnemonic::Shr
			| Mnemonic::Sar
			| Mnemonic::Rol
			| Mnemonic::Ror
			| Mnemonic::Imul
			| Mnemonic::Bts
			| Mnemonic::Btr
			| Mnemonic::Btc
			| Mnemonic::Bsf
			| Mnemonic::Bsr
			| Mnemonic::Cvttss2si
			| Mnemonic::Cvttsd2si
			| Mnemonic::Movd => {
				if instr.op0_kind() == OpKind::Register
					&& let Some(dst) = reg_base_idx(instr.op0_register())
				{
					self.set_gpr_aligned(dst, false);
				}
			}
			_ if setcc_code(m).is_some() => {
				if instr.op0_kind() == OpKind::Register
					&& let Some(dst) = reg_base_idx(instr.op0_register())
				{
					self.set_gpr_aligned(dst, false);
				}
			}
			_ if cmovcc_code(m).is_some() => {
				if let Some(dst) = reg_base_idx(instr.op0_register()) {
					let aligned = self.is_gpr_aligned(dst)
						&& instr.op1_kind() == OpKind::Register
						&& reg_base_idx(instr.op1_register())
							.is_some_and(|src| self.is_gpr_aligned(src));
					self.set_gpr_aligned(dst, aligned);
				}
			}
			_ => self.aligned_gprs = 0,
		}
	}

	/// Emits PPC instructions for a single supported x86 instruction.
	/// Returns `true` if the instruction terminated the basic block.
	fn emit_insn(&mut self, instr: &Instruction, need_flags: u32) -> bool {
		let terminated = self.emit_insn_body(instr, need_flags);
		if !terminated {
			self.update_aligned_gprs(instr);
		}
		terminated
	}

	fn emit_insn_body(&mut self, instr: &Instruction, need_flags: u32) -> bool {
		let m = instr.mnemonic();
		let ip = instr.ip32();
		let next_eip = instr.next_ip32();

		if T::WOWPPC && block::supported(m) {
			self.emit_x87(instr);
			return false;
		}

		// Guard ESP/EBP once per block before stack ops or aligned `[esp+4*k]`
		// accesses so subsequent stack and frame slots skip unaligned stubs.
		match m {
			Mnemonic::Push
			| Mnemonic::Pop
			| Mnemonic::Pushfd
			| Mnemonic::Popfd
			| Mnemonic::Call
			| Mnemonic::Ret => {
				if !self.is_gpr_aligned(REG_ESP) {
					self.guard_stack_alignment(ip, R_ESP);
					self.set_gpr_aligned(REG_ESP, true);
				}
			}
			Mnemonic::Leave => {
				if !self.is_gpr_aligned(REG_EBP) {
					self.guard_stack_alignment(ip, R_EBP);
					self.set_gpr_aligned(REG_EBP, true);
				}
			}
			_ if uses_aligned_esp_slot(instr)
				&& !self.target.relocated(ip, OpKind::Memory)
				&& !self.is_gpr_aligned(REG_ESP) =>
			{
				self.guard_stack_alignment(ip, R_ESP);
				self.set_gpr_aligned(REG_ESP, true);
			}
			_ => {}
		}

		if instr.has_rep_prefix() || instr.has_repne_prefix() {
			self.emit_rep(instr);
			return false;
		}

		if let Some(width) = single_movs(instr) {
			// XP's CRT interleaves single MOVSDs and pushes. Neither
			// pointer advances until both memory accesses have succeeded.
			let src_aligned = self.is_gpr_aligned(REG_ESI);
			let dst_aligned = self.is_gpr_aligned(REG_EDI);
			self.emit_load_mem(ip, R_ESI, width, R_S0, src_aligned);
			self.emit_store_mem(ip, R_EDI, width, R_S0, dst_aligned);
			// delta = size - (DF ? 2 * size : 0)
			let bit = (width.bytes() * 2).trailing_zeros() as u8;
			let shift = 32 - DF.trailing_zeros() as u8 + bit;
			self.em.rlwinm(R_S1, R_EFLAGS, shift, 31 - bit, 31 - bit);
			self.em.subfic(R_S1, R_S1, width.bytes() as i16);
			self.em.add(R_ESI, R_ESI, R_S1);
			self.em.add(R_EDI, R_EDI, R_S1);
			return false;
		}

		if let Some(width) = single_stos(instr) {
			let dst_aligned = self.is_gpr_aligned(REG_EDI);
			self.emit_store_mem(ip, R_EDI, width, R_EAX, dst_aligned);
			let bit = (width.bytes() * 2).trailing_zeros() as u8;
			let shift = 32 - DF.trailing_zeros() as u8 + bit;
			self.em.rlwinm(R_S1, R_EFLAGS, shift, 31 - bit, 31 - bit);
			self.em.subfic(R_S1, R_S1, width.bytes() as i16);
			self.em.add(R_EDI, R_EDI, R_S1);
			return false;
		}

		if T::WOWPPC && m == Mnemonic::Cmpxchg8b {
			self.emit_cmpxchg8b(instr, need_flags);
			return false;
		}

		if instr.has_lock_prefix()
			|| matches!(m, Mnemonic::Xadd | Mnemonic::Cmpxchg)
			|| (m == Mnemonic::Xchg
				&& (instr.op0_kind() == OpKind::Memory || instr.op1_kind() == OpKind::Memory))
		{
			self.emit_atomic32(instr, need_flags);
			return false;
		}

		match m {
			Mnemonic::Nop | Mnemonic::Pause => false,

			Mnemonic::Mov | Mnemonic::Movzx | Mnemonic::Movsx if self.try_register_move(instr) => {
				false
			}
			Mnemonic::Mov | Mnemonic::Movzx
				if instr.op1_kind() == OpKind::Memory && op_width(instr, 0) == Width::B32 =>
			{
				// A narrow load already zero extends. Keep the guest register
				// intact until the entire operand has been fetched.
				let dst = x86_gpr(reg_base_idx(instr.op0_register()).expect("MOV to GPR"));
				self.load_operand(instr, dst, R_S4, R_S0);
				false
			}
			Mnemonic::Mov
				if instr.op0_kind() == OpKind::Memory
					&& instr.op1_kind() == OpKind::Register
					&& !is_high_byte(instr.op1_register()) =>
			{
				let src = x86_gpr(reg_base_idx(instr.op1_register()).expect("MOV from GPR"));
				self.store_operand(instr, src, R_S4, R_S5);
				false
			}
			Mnemonic::Mov | Mnemonic::Movzx => {
				self.emit_read_op(instr, 1, R_S0, R_S4);
				self.emit_write_op(instr, 0, R_S0, R_S4, R_S5);
				false
			}
			Mnemonic::Movsx => {
				self.emit_read_op(instr, 1, R_S0, R_S4);
				let src_w = op_width(instr, 1);
				self.emit_sext_width(R_S0, R_S0, src_w);
				self.emit_write_op(instr, 0, R_S0, R_S4, R_S5);
				false
			}
			Mnemonic::Lea => {
				self.emit_effective_addr(instr, R_S0, R_S4);
				self.emit_write_op(instr, 0, R_S0, R_S4, R_S5);
				false
			}
			Mnemonic::Xchg => {
				self.emit_read_reg(instr.op0_register(), R_S0);
				self.emit_read_reg(instr.op1_register(), R_S1);
				self.emit_write_reg(instr.op0_register(), R_S1);
				self.emit_write_reg(instr.op1_register(), R_S0);
				false
			}
			Mnemonic::Bswap => {
				let reg = instr.op0_register();
				let ppc = x86_gpr(reg_base_idx(reg).unwrap_or(0));
				self.em.rlwinm(R_S0, ppc, 8, 0, 31);
				self.em.rlwimi(R_S0, ppc, 24, 0, 7);
				self.em.rlwimi(R_S0, ppc, 24, 16, 23);
				self.em.mr(ppc, R_S0);
				false
			}
			Mnemonic::Cbw => {
				self.em.extsb(R_S0, R_EAX);
				self.em.rlwimi(R_EAX, R_S0, 0, 16, 31);
				false
			}
			Mnemonic::Cwde => {
				self.em.extsh(R_EAX, R_EAX);
				false
			}
			Mnemonic::Cwd => {
				self.em.extsh(R_S0, R_EAX);
				self.em.srawi(R_S0, R_S0, 16);
				self.em.rlwimi(R_EDX, R_S0, 0, 16, 31);
				false
			}
			Mnemonic::Cdq => {
				self.em.srawi(R_EDX, R_EAX, 31);
				false
			}

			// --- Binary ALU ---
			Mnemonic::And | Mnemonic::Or | Mnemonic::Xor | Mnemonic::Test
				if self.try_word_logic(instr, need_flags) =>
			{
				false
			}
			Mnemonic::Add | Mnemonic::Sub if self.try_word_arithmetic(instr, need_flags) => false,
			Mnemonic::Inc | Mnemonic::Dec if self.try_word_inc_dec(instr, need_flags) => false,
			Mnemonic::Add | Mnemonic::Adc | Mnemonic::Sub | Mnemonic::Sbb => {
				let with_carry = matches!(m, Mnemonic::Adc | Mnemonic::Sbb);
				if with_carry {
					self.ensure_carry();
				}
				let is_sub = matches!(m, Mnemonic::Sub | Mnemonic::Sbb);
				let w = op_width(instr, 0);
				let mem_loc = if instr.op0_kind() == OpKind::Memory {
					let (base, disp, aligned) = self.memory_address(instr, R_S7, R_S6);
					self.load_at(ip, base, disp, w, R_S0, aligned);
					Some((base, disp, aligned))
				} else {
					self.emit_read_reg(instr.op0_register(), R_S0);
					None
				};
				self.emit_read_op(instr, 1, R_S1, R_S5);
				self.emit_mask_width(R_S0, R_S0, w);
				self.emit_mask_width(R_S1, R_S1, w);

				if is_sub {
					self.em.sub(R_S2, R_S0, R_S1);
					if with_carry {
						self.em.rlwinm(R_S3, R_EFLAGS, 0, 31, 31);
						self.em.sub(R_S2, R_S2, R_S3);
					}
				} else {
					self.em.add(R_S2, R_S0, R_S1);
					if with_carry {
						self.em.rlwinm(R_S3, R_EFLAGS, 0, 31, 31);
						self.em.add(R_S2, R_S2, R_S3);
					}
				}
				self.emit_mask_width(R_S2, R_S2, w);

				if let Some((base, disp, aligned)) = mem_loc {
					self.store_at(ip, base, disp, w, R_S2, aligned);
				} else {
					self.emit_write_reg(instr.op0_register(), R_S2);
				}
				if need_flags != 0 {
					let op = match (is_sub, w) {
						(false, Width::B8) => LAZY_ADD8,
						(false, Width::B16) => LAZY_ADD16,
						(false, Width::B32) => LAZY_ADD32,
						(true, Width::B8) => LAZY_SUB8,
						(true, Width::B16) => LAZY_SUB16,
						(true, Width::B32) => LAZY_SUB32,
					};
					self.set_lazy(op, R_S0, R_S1, R_S2);
					self.lazy = LazyState::Dirty {
						op,
						carry_in: with_carry,
					};
				}
				false
			}
			Mnemonic::Cmp => {
				// An operand fetch can fault. Commit r25..r28 only after
				// that load, even when the next instruction consumes ZF.
				let w = op_width(instr, 0);
				for (idx, tmp) in [(0, R_S0), (1, R_S1)] {
					if instr.op_kind(idx) == OpKind::Memory {
						self.emit_read_op(instr, idx, tmp, R_S4);
					}
				}
				if need_flags != 0 {
					for (idx, tmp, dst) in [(0, R_S0, R_LAZY_LHS), (1, R_S1, R_LAZY_RHS)] {
						if instr.op_kind(idx) == OpKind::Memory {
							self.em.mr(dst, tmp);
						} else {
							self.emit_read_op(instr, idx, dst, R_S4);
						}
					}
					self.em.sub(R_LAZY_RES, R_LAZY_LHS, R_LAZY_RHS);
					self.set_lazy_op(match w {
						Width::B8 => LAZY_SUB8,
						Width::B16 => LAZY_SUB16,
						Width::B32 => LAZY_SUB32,
					});
				}
				false
			}
			Mnemonic::Inc | Mnemonic::Dec => {
				let is_dec = m == Mnemonic::Dec;
				let w = op_width(instr, 0);
				if need_flags != 0 {
					self.ensure_carry();
				}
				let mem_loc = if instr.op0_kind() == OpKind::Memory {
					let (base, disp, aligned) = self.memory_address(instr, R_S7, R_S6);
					self.load_at(ip, base, disp, w, R_S0, aligned);
					Some((base, disp, aligned))
				} else {
					self.emit_read_reg(instr.op0_register(), R_S0);
					None
				};
				self.emit_mask_width(R_S0, R_S0, w);
				self.em.addi(R_S2, R_S0, if is_dec { -1 } else { 1 });
				self.emit_mask_width(R_S2, R_S2, w);
				if let Some((base, disp, aligned)) = mem_loc {
					self.store_at(ip, base, disp, w, R_S2, aligned);
				} else {
					self.emit_write_reg(instr.op0_register(), R_S2);
				}
				if need_flags != 0 {
					let op = match (is_dec, w) {
						(false, Width::B8) => LAZY_INC8,
						(false, Width::B16) => LAZY_INC16,
						(false, Width::B32) => LAZY_INC32,
						(true, Width::B8) => LAZY_DEC8,
						(true, Width::B16) => LAZY_DEC16,
						(true, Width::B32) => LAZY_DEC32,
					};
					self.em.li(R_S1, 1);
					self.set_lazy(op, R_S0, R_S1, R_S2);
				}
				false
			}
			Mnemonic::Neg => {
				let w = op_width(instr, 0);
				let mem_loc = if instr.op0_kind() == OpKind::Memory {
					let (base, disp, aligned) = self.memory_address(instr, R_S7, R_S6);
					self.load_at(ip, base, disp, w, R_S1, aligned);
					Some((base, disp, aligned))
				} else {
					self.emit_read_reg(instr.op0_register(), R_S1);
					None
				};
				self.emit_mask_width(R_S1, R_S1, w);
				self.em.neg(R_S2, R_S1);
				self.emit_mask_width(R_S2, R_S2, w);
				if let Some((base, disp, aligned)) = mem_loc {
					self.store_at(ip, base, disp, w, R_S2, aligned);
				} else {
					self.emit_write_reg(instr.op0_register(), R_S2);
				}
				if need_flags != 0 {
					self.em.li(R_S0, 0);
					let op = match w {
						Width::B8 => LAZY_SUB8,
						Width::B16 => LAZY_SUB16,
						Width::B32 => LAZY_SUB32,
					};
					self.set_lazy(op, R_S0, R_S1, R_S2);
				}
				false
			}
			Mnemonic::Not => {
				let w = op_width(instr, 0);
				let mem_loc = if instr.op0_kind() == OpKind::Memory {
					let (base, disp, aligned) = self.memory_address(instr, R_S7, R_S6);
					self.load_at(ip, base, disp, w, R_S0, aligned);
					Some((base, disp, aligned))
				} else {
					self.emit_read_reg(instr.op0_register(), R_S0);
					None
				};
				self.em.not(R_S2, R_S0);
				self.emit_mask_width(R_S2, R_S2, w);
				if let Some((base, disp, aligned)) = mem_loc {
					self.store_at(ip, base, disp, w, R_S2, aligned);
				} else {
					self.emit_write_reg(instr.op0_register(), R_S2);
				}
				false
			}
			Mnemonic::And | Mnemonic::Or | Mnemonic::Xor => {
				let w = op_width(instr, 0);
				let mem_loc = if instr.op0_kind() == OpKind::Memory {
					let (base, disp, aligned) = self.memory_address(instr, R_S7, R_S6);
					self.load_at(ip, base, disp, w, R_S0, aligned);
					Some((base, disp, aligned))
				} else {
					self.emit_read_reg(instr.op0_register(), R_S0);
					None
				};
				self.emit_read_op(instr, 1, R_S1, R_S5);
				match m {
					Mnemonic::And => self.em.and(R_S2, R_S0, R_S1),
					Mnemonic::Or => self.em.or(R_S2, R_S0, R_S1),
					Mnemonic::Xor => self.em.xor(R_S2, R_S0, R_S1),
					_ => unreachable!(),
				}
				self.emit_mask_width(R_S2, R_S2, w);
				if let Some((base, disp, aligned)) = mem_loc {
					self.store_at(ip, base, disp, w, R_S2, aligned);
				} else {
					self.emit_write_reg(instr.op0_register(), R_S2);
				}
				if need_flags != 0 {
					let op = match w {
						Width::B8 => LAZY_LOGIC8,
						Width::B16 => LAZY_LOGIC16,
						Width::B32 => LAZY_LOGIC32,
					};
					self.set_lazy_logic(op, R_S2);
				}
				false
			}
			Mnemonic::Test => {
				let w = op_width(instr, 0);
				if instr.op0_kind() == OpKind::Register
					&& instr.op0_register() == instr.op1_register()
				{
					if need_flags != 0 {
						self.emit_read_reg(instr.op0_register(), R_LAZY_RES);
					}
				} else {
					self.emit_read_op(instr, 0, R_S0, R_S4);
					self.emit_read_op(instr, 1, R_S1, R_S5);
					if need_flags != 0 {
						self.em.and(R_LAZY_RES, R_S0, R_S1);
					}
				}
				if need_flags != 0 {
					self.set_lazy_op(match w {
						Width::B8 => LAZY_LOGIC8,
						Width::B16 => LAZY_LOGIC16,
						Width::B32 => LAZY_LOGIC32,
					});
				}
				false
			}

			// --- Shifts and rotates ---
			Mnemonic::Shl | Mnemonic::Sal | Mnemonic::Shr | Mnemonic::Sar => {
				let w = op_width(instr, 0);
				let is_var = instr.op1_kind() == OpKind::Register;
				let imm_cnt = if is_var { 0 } else { instr.immediate8() & 0x1F };
				if !is_var && imm_cnt == 0 {
					return false;
				}
				let mem_loc = if instr.op0_kind() == OpKind::Memory {
					let (base, disp, aligned) = self.memory_address(instr, R_S7, R_S6);
					self.load_at(ip, base, disp, w, R_S0, aligned);
					Some((base, disp, aligned))
				} else {
					self.emit_read_reg(instr.op0_register(), R_S0);
					None
				};
				self.emit_mask_width(R_S0, R_S0, w);

				let skip_zero = if is_var {
					self.em.andi_dot(R_S1, R_ECX, 0x1F);
					Some(self.em.beq_placeholder())
				} else {
					self.em.li(R_S1, i16::from(imm_cnt));
					None
				};

				match m {
					Mnemonic::Shl | Mnemonic::Sal => {
						self.em.slw(R_S2, R_S0, R_S1);
						self.emit_mask_width(R_S2, R_S2, w);
					}
					Mnemonic::Shr => {
						self.em.srw(R_S2, R_S0, R_S1);
					}
					Mnemonic::Sar => {
						self.emit_sext_width(R_S3, R_S0, w);
						self.em.sraw(R_S2, R_S3, R_S1);
						self.emit_mask_width(R_S2, R_S2, w);
					}
					_ => unreachable!(),
				}

				if let Some((base, disp, aligned)) = mem_loc {
					self.store_at(ip, base, disp, w, R_S2, aligned);
				} else {
					self.emit_write_reg(instr.op0_register(), R_S2);
				}
				if need_flags != 0 {
					let op = match (m, w) {
						(Mnemonic::Shl | Mnemonic::Sal, Width::B8) => LAZY_SHL8,
						(Mnemonic::Shl | Mnemonic::Sal, Width::B16) => LAZY_SHL16,
						(Mnemonic::Shl | Mnemonic::Sal, Width::B32) => LAZY_SHL32,
						(Mnemonic::Shr, Width::B8) => LAZY_SHR8,
						(Mnemonic::Shr, Width::B16) => LAZY_SHR16,
						(Mnemonic::Shr, Width::B32) => LAZY_SHR32,
						(Mnemonic::Sar, Width::B8) => LAZY_SAR8,
						(Mnemonic::Sar, Width::B16) => LAZY_SAR16,
						(Mnemonic::Sar, Width::B32) => LAZY_SAR32,
						_ => unreachable!(),
					};
					self.set_lazy(op, R_S0, R_S1, R_S2);
				}
				if let Some(fixup) = skip_zero {
					self.em.patch_here(fixup);
					// Count == 0 leaves the incoming lazy tuple intact while
					// non-zero replaces it, so the post-join state is Unknown.
					if need_flags != 0 {
						self.lazy = LazyState::Unknown;
					}
				}
				false
			}
			Mnemonic::Rol | Mnemonic::Ror => {
				let is_var = instr.op1_kind() == OpKind::Register;
				let imm_cnt = if is_var { 0 } else { instr.immediate8() & 0x1F };
				if !is_var && imm_cnt == 0 {
					return false;
				}
				if need_flags != 0 {
					self.materialize_flags_if_needed();
				}
				let mem_loc = if instr.op0_kind() == OpKind::Memory {
					let (base, disp, aligned) = self.memory_address(instr, R_S7, R_S6);
					self.load_at(ip, base, disp, Width::B32, R_S0, aligned);
					Some((base, disp, aligned))
				} else {
					self.emit_read_reg(instr.op0_register(), R_S0);
					None
				};
				let skip_zero = if is_var {
					self.em.andi_dot(R_S1, R_ECX, 0x1F);
					Some(self.em.beq_placeholder())
				} else {
					self.em.li(R_S1, i16::from(imm_cnt));
					None
				};
				if m == Mnemonic::Rol {
					self.em.rlwnm(R_S2, R_S0, R_S1, 0, 31);
				} else {
					self.em.subfic(R_S3, R_S1, 32);
					self.em.rlwnm(R_S2, R_S0, R_S3, 0, 31);
				}
				if let Some((base, disp, aligned)) = mem_loc {
					self.store_at(ip, base, disp, Width::B32, R_S2, aligned);
				} else {
					self.emit_write_reg(instr.op0_register(), R_S2);
				}
				if need_flags != 0 {
					// Clear CF and OF, then recompute from rotated result.
					self.em.li32(R_S4, !(CF | OF));
					self.em.and(R_EFLAGS, R_EFLAGS, R_S4);
					if m == Mnemonic::Rol {
						// CF = res & 1; OF = (res >> 31) ^ CF
						self.em.rlwinm(R_S3, R_S2, 0, 31, 31);
						self.em.srwi(R_S4, R_S2, 31);
						self.em.xor(R_S4, R_S4, R_S3);
					} else {
						// CF = res >> 31; OF = (res >> 31) ^ ((res >> 30) & 1)
						self.em.srwi(R_S3, R_S2, 31);
						self.em.rlwinm(R_S4, R_S2, 2, 31, 31);
						self.em.xor(R_S4, R_S3, R_S4);
					}
					self.em.or(R_EFLAGS, R_EFLAGS, R_S3);
					self.em.slwi(R_S4, R_S4, 11);
					self.em.or(R_EFLAGS, R_EFLAGS, R_S4);
				}
				if let Some(fixup) = skip_zero {
					self.em.patch_here(fixup);
				}
				false
			}

			Mnemonic::Div | Mnemonic::Idiv => {
				self.emit_div32(instr);
				false
			}
			Mnemonic::Mul => {
				self.emit_read_op(instr, 0, R_S0, R_S4);
				self.em.mulhwu(R_S1, R_EAX, R_S0);
				self.em.mullw(R_EAX, R_EAX, R_S0);
				self.em.mr(R_EDX, R_S1);
				if need_flags != 0 {
					self.em.li32(R_S2, !ARITH_MASK);
					self.em.and(R_EFLAGS, R_EFLAGS, R_S2);
					self.em.cmpwi(R_EDX, 0);
					let no_ovf = self.em.beq_placeholder();
					self.em.ori(R_EFLAGS, R_EFLAGS, (CF | OF) as u16);
					self.em.patch_here(no_ovf);
					if self.lazy != LazyState::Clean {
						self.em.li(R_LAZY_OP, LAZY_NONE as i16);
					}
					self.lazy = LazyState::Clean;
					self.live_cr = 0;
				}
				false
			}
			Mnemonic::Imul => {
				if instr.op_count() == 1 {
					self.emit_read_op(instr, 0, R_S0, R_S4);
					self.em.mulhw(R_S1, R_EAX, R_S0);
					self.em.mullw(R_EAX, R_EAX, R_S0);
					self.em.mr(R_EDX, R_S1);
					if need_flags != 0 {
						self.em.li32(R_S2, !ARITH_MASK);
						self.em.and(R_EFLAGS, R_EFLAGS, R_S2);
						self.em.srawi(R_S3, R_EAX, 31);
						self.em.cmpw(R_EDX, R_S3);
						let no_ovf = self.em.beq_placeholder();
						self.em.ori(R_EFLAGS, R_EFLAGS, (CF | OF) as u16);
						self.em.patch_here(no_ovf);
						if self.lazy != LazyState::Clean {
							self.em.li(R_LAZY_OP, LAZY_NONE as i16);
						}
						self.lazy = LazyState::Clean;
						self.live_cr = 0;
					}
				} else {
					let (a_idx, b_idx) = if instr.op_count() == 2 {
						(0, 1)
					} else {
						(1, 2)
					};
					self.emit_read_op(instr, a_idx, R_S0, R_S4);
					self.emit_read_op(instr, b_idx, R_S1, R_S5);
					self.em.mullw(R_S2, R_S0, R_S1);
					if need_flags != 0 {
						self.em.mulhw(R_S3, R_S0, R_S1);
					}
					self.emit_write_op(instr, 0, R_S2, R_S4, R_S5);
					if need_flags != 0 {
						self.em.li32(R_S4, !ARITH_MASK);
						self.em.and(R_EFLAGS, R_EFLAGS, R_S4);
						self.em.srawi(R_S5, R_S2, 31);
						self.em.cmpw(R_S3, R_S5);
						let no_ovf = self.em.beq_placeholder();
						self.em.ori(R_EFLAGS, R_EFLAGS, (CF | OF) as u16);
						self.em.patch_here(no_ovf);
						if self.lazy != LazyState::Clean {
							self.em.li(R_LAZY_OP, LAZY_NONE as i16);
						}
						self.lazy = LazyState::Clean;
						self.live_cr = 0;
					}
				}
				false
			}

			// --- Bit test & scan ---
			Mnemonic::Bt | Mnemonic::Bts | Mnemonic::Btr | Mnemonic::Btc => {
				if need_flags != 0 {
					self.materialize_flags_if_needed();
				}
				if instr.op0_kind() == OpKind::Memory {
					let aligned = self.is_linear_addr_aligned(instr, Width::B32);
					self.emit_linear_addr(instr, R_S7, R_S6);
					self.emit_read_op(instr, 1, R_S0, R_S4);
					if instr.op1_kind() == OpKind::Register {
						// Memory bit offset adds `((bit_idx as i32) >> 5) * 4`.
						self.em.srawi(R_S3, R_S0, 5);
						self.em.slwi(R_S3, R_S3, 2);
						self.em.add(R_S7, R_S7, R_S3);
					}
					self.em.andi_dot(R_S0, R_S0, 31);
					self.emit_load_mem(ip, R_S7, Width::B32, R_S1, aligned);
					if need_flags != 0 {
						// Do not expose the new CF until a possible store
						// succeeds.
						self.em.srw(R_S3, R_S1, R_S0);
					}
					if m != Mnemonic::Bt {
						self.em.li(R_S2, 1);
						self.em.slw(R_S2, R_S2, R_S0);
						match m {
							Mnemonic::Bts => self.em.or(R_S1, R_S1, R_S2),
							Mnemonic::Btr => self.em.andc(R_S1, R_S1, R_S2),
							Mnemonic::Btc => self.em.xor(R_S1, R_S1, R_S2),
							_ => unreachable!(),
						}
						self.emit_store_mem(ip, R_S7, Width::B32, R_S1, aligned);
					}
					if need_flags != 0 {
						self.em.rlwimi(R_EFLAGS, R_S3, 0, 31, 31);
					}
				} else {
					let dst = x86_gpr(reg_base_idx(instr.op0_register()).unwrap_or(0));
					self.emit_read_op(instr, 1, R_S0, R_S4);
					self.em.andi_dot(R_S0, R_S0, 31);
					if need_flags != 0 {
						self.em.srw(R_S1, dst, R_S0);
						self.em.rlwimi(R_EFLAGS, R_S1, 0, 31, 31);
					}
					if m != Mnemonic::Bt {
						self.em.li(R_S2, 1);
						self.em.slw(R_S2, R_S2, R_S0);
						match m {
							Mnemonic::Bts => self.em.or(dst, dst, R_S2),
							Mnemonic::Btr => self.em.andc(dst, dst, R_S2),
							Mnemonic::Btc => self.em.xor(dst, dst, R_S2),
							_ => unreachable!(),
						}
					}
				}
				false
			}
			Mnemonic::Bsf | Mnemonic::Bsr => {
				if need_flags != 0 {
					self.materialize_flags_if_needed();
				}
				self.emit_read_op(instr, 1, R_S0, R_S4);
				self.em.cmpwi(R_S0, 0);
				let is_zero = self.em.beq_placeholder();
				if m == Mnemonic::Bsr {
					self.em.cntlzw(R_S1, R_S0);
					self.em.subfic(R_S1, R_S1, 31);
				} else {
					// Isolate lowest set bit: `lsb = x & -x`, then `31 -
					// cntlzw(lsb)`.
					self.em.neg(R_S1, R_S0);
					self.em.and(R_S1, R_S0, R_S1);
					self.em.cntlzw(R_S1, R_S1);
					self.em.subfic(R_S1, R_S1, 31);
				}
				self.emit_write_reg(instr.op0_register(), R_S1);
				if need_flags != 0 {
					self.em.li32(R_S2, !ZF);
					self.em.and(R_EFLAGS, R_EFLAGS, R_S2);
				}
				let done = self.em.b_placeholder();
				self.em.patch_here(is_zero);
				if need_flags != 0 {
					self.em.ori(R_EFLAGS, R_EFLAGS, ZF as u16);
				}
				self.em.patch_here(done);
				false
			}

			// --- Flag manipulation ---
			Mnemonic::Clc => {
				self.materialize_flags_if_needed();
				self.em.rlwinm(R_EFLAGS, R_EFLAGS, 0, 0, 30);
				false
			}
			Mnemonic::Stc => {
				self.materialize_flags_if_needed();
				self.em.ori(R_EFLAGS, R_EFLAGS, CF as u16);
				false
			}
			Mnemonic::Cmc => {
				self.materialize_flags_if_needed();
				self.em.xori(R_EFLAGS, R_EFLAGS, CF as u16);
				false
			}
			Mnemonic::Cld => {
				self.em.rlwinm(R_EFLAGS, R_EFLAGS, 0, 22, 20);
				false
			}
			Mnemonic::Std => {
				self.em.ori(R_EFLAGS, R_EFLAGS, DF as u16);
				false
			}
			Mnemonic::Lahf => {
				self.materialize_flags_if_needed();
				self.em.ori(R_S0, R_EFLAGS, RESERVED1 as u16);
				self.em.rlwimi(R_EAX, R_S0, 8, 16, 23);
				false
			}
			Mnemonic::Sahf => {
				self.materialize_flags_if_needed();
				let mask = CF | PF | AF | ZF | SF;
				self.em.li32(R_S0, !mask);
				self.em.and(R_EFLAGS, R_EFLAGS, R_S0);
				self.em.rlwinm(R_S1, R_EAX, 24, 24, 31);
				self.em.andi_dot(R_S1, R_S1, mask as u16);
				self.em.or(R_EFLAGS, R_EFLAGS, R_S1);
				self.em.ori(R_EFLAGS, R_EFLAGS, RESERVED1 as u16);
				false
			}

			// --- Stack ---
			Mnemonic::Push => {
				let src = if instr.op0_kind() == OpKind::Register {
					x86_gpr(reg_base_idx(instr.op0_register()).expect("PUSH r32"))
				} else {
					self.emit_read_op(instr, 0, R_S0, R_S4);
					R_S0
				};
				self.emit_push32(ip, src);
				false
			}
			Mnemonic::Pop => {
				let dst = x86_gpr(reg_base_idx(instr.op0_register()).expect("POP r32"));
				self.record_fault(ip);
				self.em.lwz(dst, R_ESP, 0);
				if dst != R_ESP {
					self.em.addi(R_ESP, R_ESP, 4);
				}
				false
			}
			Mnemonic::Pushfd => {
				self.materialize_flags_if_needed();
				self.em.rlwinm(R_S0, R_EFLAGS, 0, 16, 13);
				self.em.ori(R_S0, R_S0, RESERVED1 as u16);
				self.emit_push32(ip, R_S0);
				false
			}
			Mnemonic::Popfd => {
				self.record_fault(ip);
				self.em.lwz(R_S0, R_ESP, 0);
				self.em.addi(R_ESP, R_ESP, 4);
				self.em.li32(R_S1, !USER_WRITABLE_MASK);
				self.em.and(R_EFLAGS, R_EFLAGS, R_S1);
				self.em.li32(R_S1, USER_WRITABLE_MASK);
				self.em.and(R_S0, R_S0, R_S1);
				self.em.or(R_EFLAGS, R_EFLAGS, R_S0);
				self.em.ori(R_EFLAGS, R_EFLAGS, RESERVED1 as u16);
				self.em.li(R_LAZY_OP, LAZY_NONE as i16);
				self.lazy = LazyState::Clean;
				// Exit to dispatcher so TF (single-step) takes effect
				// immediately.
				self.emit_exit(next_eip, EXIT_DISPATCH, 0);
				true
			}
			Mnemonic::Pushad => {
				// Store all 8 regs before modifying ESP so any fault is clean.
				let aligned = self.is_gpr_aligned(REG_ESP);
				let order = [R_EAX, R_ECX, R_EDX, R_EBX, R_ESP, R_EBP, R_ESI, R_EDI];
				for (i, &r) in order.iter().enumerate() {
					let off = -(((i + 1) * 4) as i16);
					self.store_at(ip, R_ESP, off, Width::B32, r, aligned);
				}
				self.em.addi(R_ESP, R_ESP, -32);
				false
			}
			Mnemonic::Popad => {
				// Load into scratch regs first? Order EDI..EAX (skip ESP at
				// +12). Checking the top and bottom addresses first isn't
				// needed if we load into scratch regs or commit only after all
				// 7 loads succeed.
				let aligned = self.is_gpr_aligned(REG_ESP);
				let offs = [
					(0i16, R_S0),
					(4, R_S1),
					(8, R_S2),
					(16, R_S3),
					(20, R_S4),
					(24, R_S5),
					(28, R_S6),
				];
				for &(off, dst) in &offs {
					self.load_at(ip, R_ESP, off, Width::B32, dst, aligned);
				}
				self.em.mr(R_EDI, R_S0);
				self.em.mr(R_ESI, R_S1);
				self.em.mr(R_EBP, R_S2);
				self.em.mr(R_EBX, R_S3);
				self.em.mr(R_EDX, R_S4);
				self.em.mr(R_ECX, R_S5);
				self.em.mr(R_EAX, R_S6);
				self.em.addi(R_ESP, R_ESP, 32);
				false
			}
			Mnemonic::Leave => {
				self.record_fault(ip);
				self.em.lwz(R_S0, R_EBP, 0);
				self.em.addi(R_ESP, R_EBP, 4);
				self.em.mr(R_EBP, R_S0);
				false
			}

			// --- Conditional set & move ---
			_ if setcc_code(m).is_some() => {
				let cc = setcc_code(m).unwrap();
				if let Some((bo, bit)) = self.deferred_condition(cc) {
					self.em.mfcr(R_S0);
					self.em.rlwinm(R_S0, R_S0, (bit + 1) & 31, 31, 31);
					if bo == BO_FALSE {
						self.em.xori(R_S0, R_S0, 1);
					}
				} else {
					let is_true = self.emit_branch_cc_true(cc);
					self.em.li(R_S0, 0);
					let done = self.em.b_placeholder();
					self.em.patch_here(is_true);
					self.em.li(R_S0, 1);
					self.em.patch_here(done);
				}
				self.emit_write_op(instr, 0, R_S0, R_S4, R_S5);
				false
			}
			_ if cmovcc_code(m).is_some() => {
				let cc = cmovcc_code(m).unwrap();
				// CMOV always fetches its source. Any helper must run
				// before the load, while CR5..7 survive the CR0 guards.
				if self.deferred_condition(cc).is_none() {
					self.materialize_flags_if_needed();
				}
				self.emit_read_op(instr, 1, R_S0, R_S4);
				let done = self.emit_branch_cc_true(cc ^ 1);
				self.emit_write_reg(instr.op0_register(), R_S0);
				self.em.patch_here(done);
				false
			}

			// --- Control flow ---
			_ if jcc_code(m).is_some() => {
				let cc = jcc_code(m).unwrap();
				let target_eip = instr.near_branch32();
				let incoming = self.incoming_comparison(cc);
				let taken = self.emit_branch_cc_true(cc);
				if let Some((_, fallthrough)) = incoming {
					self.em.patch_here(fallthrough);
				}
				self.emit_chain_exit(next_eip);
				if let Some((matched, _)) = incoming {
					self.em.patch_here(matched);
				}
				self.em.patch_here(taken);
				self.emit_chain_exit(target_eip);
				true
			}
			Mnemonic::Jecxz => {
				let target_eip = instr.near_branch32();
				self.em.cmpwi(R_ECX, 0);
				let taken = self.em.beq_placeholder();
				self.emit_chain_exit(next_eip);
				self.em.patch_here(taken);
				self.emit_chain_exit(target_eip);
				true
			}
			Mnemonic::Loop | Mnemonic::Loope | Mnemonic::Loopne => {
				let target_eip = instr.near_branch32();
				if m != Mnemonic::Loop {
					self.materialize_flags_if_needed();
				}
				self.em.addi(R_ECX, R_ECX, -1);
				self.em.cmpwi(R_ECX, 0);
				let not_taken = self.em.beq_placeholder();
				let cond_fail = match m {
					Mnemonic::Loop => None,
					Mnemonic::Loope => {
						self.em.andi_dot(R_S0, R_EFLAGS, ZF as u16);
						Some(self.em.beq_placeholder())
					}
					Mnemonic::Loopne => {
						self.em.andi_dot(R_S0, R_EFLAGS, ZF as u16);
						Some(self.em.bne_placeholder())
					}
					_ => unreachable!(),
				};
				self.emit_chain_exit(target_eip);
				self.em.patch_here(not_taken);
				if let Some(f) = cond_fail {
					self.em.patch_here(f);
				}
				self.emit_chain_exit(next_eip);
				true
			}
			Mnemonic::Jmp => {
				if instr.op0_kind() == OpKind::NearBranch32 {
					self.emit_chain_exit(instr.near_branch32());
				} else {
					self.emit_read_op(instr, 0, R_S0, R_S4);
					if T::WOWPPC && is_abs32_mem(instr) {
						self.emit_ic_dispatch(R_S0);
					} else {
						self.emit_indirect_dispatch(R_S0, false);
					}
				}
				true
			}
			Mnemonic::Call => {
				let direct = instr.op0_kind() == OpKind::NearBranch32;
				if !direct {
					// Read target BEFORE modifying ESP in case target is
					// [esp+...] or faults.
					self.emit_read_op(instr, 0, R_S7, R_S4);
				}
				self.emit_guest_address(R_S0, next_eip);
				self.emit_push32(ip, R_S0);
				if direct {
					self.emit_chain_exit(instr.near_branch32());
				} else if T::WOWPPC && is_abs32_mem(instr) {
					self.emit_ic_dispatch(R_S7);
				} else {
					self.emit_indirect_dispatch(R_S7, false);
				}
				true
			}
			Mnemonic::Ret => {
				let pop_imm = if instr.op_count() > 0 {
					u32::from(instr.immediate16())
				} else {
					0
				};
				self.record_fault(ip);
				self.em.lwz(R_S0, R_ESP, 0);
				self.em.add_imm32(R_ESP, R_ESP, 4 + pop_imm);
				self.emit_indirect_dispatch(R_S0, true);
				true
			}

			// --- Scalar SSE / SSE2 on PPC hardware FPU + 128-bit moves/bitwise
			// ---
			Mnemonic::Movss => {
				if instr.op0_kind() == OpKind::Memory {
					self.em.lwz(R_S0, R_CPU, xmm_off(instr.op1_register()));
					let (base, disp, aligned) = self.memory_address(instr, R_S7, R_S4);
					self.store_at(ip, base, disp, Width::B32, R_S0, aligned);
				} else if instr.op1_kind() == OpKind::Memory {
					let (base, disp, aligned) = self.memory_address(instr, R_S7, R_S4);
					self.load_at(ip, base, disp, Width::B32, R_S0, aligned);
					let off = xmm_off(instr.op0_register());
					self.em.li(R_S1, 0);
					self.em.stw(R_S0, R_CPU, off);
					self.em.stw(R_S1, R_CPU, off + 4);
					self.em.stw(R_S1, R_CPU, off + 8);
					self.em.stw(R_S1, R_CPU, off + 12);
				} else {
					let src = xmm_off(instr.op1_register());
					let dst = xmm_off(instr.op0_register());
					self.em.lwz(R_S0, R_CPU, src);
					self.em.stw(R_S0, R_CPU, dst);
				}
				false
			}
			Mnemonic::Movsd => {
				if instr.op0_kind() == OpKind::Memory {
					let aligned = self.is_linear_addr_aligned(instr, Width::B32);
					self.emit_linear_addr(instr, R_S7, R_S4);
					let src = xmm_off(instr.op1_register());
					self.em.lwz(R_S0, R_CPU, src);
					self.em.lwz(R_S1, R_CPU, src + 4);
					self.emit_store_mem(ip, R_S7, Width::B32, R_S0, aligned);
					self.em.addi(R_S6, R_S7, 4);
					self.emit_store_mem(ip, R_S6, Width::B32, R_S1, aligned);
				} else if instr.op1_kind() == OpKind::Memory {
					let aligned = self.is_linear_addr_aligned(instr, Width::B32);
					self.emit_linear_addr(instr, R_S7, R_S4);
					self.emit_load_mem(ip, R_S7, Width::B32, R_S0, aligned);
					self.em.addi(R_S6, R_S7, 4);
					self.emit_load_mem(ip, R_S6, Width::B32, R_S1, aligned);
					let dst = xmm_off(instr.op0_register());
					self.em.li(R_S2, 0);
					self.em.stw(R_S0, R_CPU, dst);
					self.em.stw(R_S1, R_CPU, dst + 4);
					self.em.stw(R_S2, R_CPU, dst + 8);
					self.em.stw(R_S2, R_CPU, dst + 12);
				} else {
					let src = xmm_off(instr.op1_register());
					let dst = xmm_off(instr.op0_register());
					self.em.lwz(R_S0, R_CPU, src);
					self.em.lwz(R_S1, R_CPU, src + 4);
					self.em.stw(R_S0, R_CPU, dst);
					self.em.stw(R_S1, R_CPU, dst + 4);
				}
				false
			}
			Mnemonic::Addss | Mnemonic::Subss | Mnemonic::Mulss | Mnemonic::Divss => {
				let dst = xmm_off(instr.op0_register());
				self.emit_load_f32_op(instr, 1, 1);
				self.em.lfs(0, R_CPU, dst);
				match m {
					Mnemonic::Addss => self.em.fadds(0, 0, 1),
					Mnemonic::Subss => self.em.fsubs(0, 0, 1),
					Mnemonic::Mulss => self.em.fmuls(0, 0, 1),
					Mnemonic::Divss => self.em.fdivs(0, 0, 1),
					_ => unreachable!(),
				}
				self.em.stfs(0, R_CPU, dst);
				false
			}
			Mnemonic::Addsd | Mnemonic::Subsd | Mnemonic::Mulsd | Mnemonic::Divsd => {
				let dst = xmm_off(instr.op0_register());
				self.emit_load_f64_op(instr, 1, 1);
				self.em.lfd(0, R_CPU, dst);
				match m {
					Mnemonic::Addsd => self.em.fadd(0, 0, 1),
					Mnemonic::Subsd => self.em.fsub(0, 0, 1),
					Mnemonic::Mulsd => self.em.fmul(0, 0, 1),
					Mnemonic::Divsd => self.em.fdiv(0, 0, 1),
					_ => unreachable!(),
				}
				self.em.stfd(0, R_CPU, dst);
				false
			}
			Mnemonic::Ucomiss | Mnemonic::Comiss => {
				self.emit_load_f32_op(instr, 1, 1);
				self.em.lfs(0, R_CPU, xmm_off(instr.op0_register()));
				self.emit_fcmpu_flags();
				false
			}
			Mnemonic::Ucomisd | Mnemonic::Comisd => {
				self.emit_load_f64_op(instr, 1, 1);
				self.em.lfd(0, R_CPU, xmm_off(instr.op0_register()));
				self.emit_fcmpu_flags();
				false
			}
			Mnemonic::Cvtss2sd => {
				self.emit_load_f32_op(instr, 1, 0);
				// PPC `lfs` already widens IEEE f32 to exact f64 in f0.
				self.em.stfd(0, R_CPU, xmm_off(instr.op0_register()));
				false
			}
			Mnemonic::Cvtsd2ss => {
				self.emit_load_f64_op(instr, 1, 0);
				self.em.frsp(0, 0);
				self.em.stfs(0, R_CPU, xmm_off(instr.op0_register()));
				false
			}
			Mnemonic::Cvtsi2ss | Mnemonic::Cvtsi2sd => {
				self.emit_read_op(instr, 1, R_S0, R_S4);
				// Exact i32 -> f64 using (2^52 + 2^31 + i32) - (2^52 + 2^31).
				self.em.lis(R_S1, 0x4330);
				self.em.xoris(R_S2, R_S0, 0x8000);
				self.em.stw(R_S2, R_CPU, OFF_SCRATCH_F64);
				self.em.stw(R_S1, R_CPU, OFF_SCRATCH_F64 + 4);
				self.em.lfd(0, R_CPU, OFF_SCRATCH_F64);
				self.em.lis(R_S2, -0x8000i16);
				self.em.stw(R_S2, R_CPU, OFF_SCRATCH_F64);
				self.em.lfd(1, R_CPU, OFF_SCRATCH_F64);
				self.em.fsub(0, 0, 1);
				let dst = xmm_off(instr.op0_register());
				if m == Mnemonic::Cvtsi2ss {
					self.em.frsp(0, 0);
					self.em.stfs(0, R_CPU, dst);
				} else {
					self.em.stfd(0, R_CPU, dst);
				}
				false
			}
			Mnemonic::Cvttss2si | Mnemonic::Cvttsd2si => {
				if m == Mnemonic::Cvttss2si {
					self.emit_load_f32_op(instr, 1, 0);
				} else {
					self.emit_load_f64_op(instr, 1, 0);
				}
				// x86 returns 0x8000_0000 on NaN, < -2^31, or >= +2^31; PPC
				// `fctiwz` clamps >= +2^31 to 0x7FFF_FFFF, so guard >= 2^31.
				self.em.lis(R_S1, 0x41E0); // +2147483648.0 = 0x41E0_0000_0000_0000
				self.em.li(R_S2, 0);
				self.em.stw(R_S2, R_CPU, OFF_SCRATCH_F64);
				self.em.stw(R_S1, R_CPU, OFF_SCRATCH_F64 + 4);
				self.em.lfd(1, R_CPU, OFF_SCRATCH_F64);
				self.em.fcmpu(0, 0, 1);
				// On PPC fcmpu, !LT covers >, ==, and unordered (NaN).
				let out_ge_or_un = self.em.bge_placeholder();
				self.em.fctiwz(0, 0);
				self.em.stfd(0, R_CPU, OFF_SCRATCH_F64);
				self.em.lwz(R_S0, R_CPU, OFF_SCRATCH_F64);
				let done = self.em.b_placeholder();
				self.em.patch_here(out_ge_or_un);
				self.em.lis(R_S0, -0x8000i16);
				self.em.patch_here(done);
				self.emit_write_reg(instr.op0_register(), R_S0);
				false
			}
			Mnemonic::Movaps
			| Mnemonic::Movups
			| Mnemonic::Movapd
			| Mnemonic::Movupd
			| Mnemonic::Movdqa
			| Mnemonic::Movdqu => {
				if instr.op0_kind() == OpKind::Memory {
					let aligned = self.is_linear_addr_aligned(instr, Width::B32);
					self.emit_linear_addr(instr, R_S7, R_S4);
					let src = xmm_off(instr.op1_register());
					for lane in 0..4 {
						self.em.lwz(R_S0, R_CPU, src + lane * 4);
						if lane == 0 {
							self.emit_store_mem(ip, R_S7, Width::B32, R_S0, aligned);
						} else {
							self.em.addi(R_S6, R_S7, lane * 4);
							self.emit_store_mem(ip, R_S6, Width::B32, R_S0, aligned);
						}
					}
				} else if instr.op1_kind() == OpKind::Memory {
					let aligned = self.is_linear_addr_aligned(instr, Width::B32);
					self.emit_linear_addr(instr, R_S7, R_S4);
					// Load all 4 lanes before writing cpu.xmm so a mid-load
					// fault leaves the destination register unmodified.
					let regs = [R_S0, R_S1, R_S2, R_S3];
					for (lane, &r) in regs.iter().enumerate() {
						if lane == 0 {
							self.emit_load_mem(ip, R_S7, Width::B32, r, aligned);
						} else {
							self.em.addi(R_S6, R_S7, (lane * 4) as i16);
							self.emit_load_mem(ip, R_S6, Width::B32, r, aligned);
						}
					}
					let dst = xmm_off(instr.op0_register());
					for (lane, &r) in regs.iter().enumerate() {
						self.em.stw(r, R_CPU, dst + (lane * 4) as i16);
					}
				} else {
					let src = xmm_off(instr.op1_register());
					let dst = xmm_off(instr.op0_register());
					for lane in 0..4 {
						self.em.lwz(R_S0, R_CPU, src + lane * 4);
						self.em.stw(R_S0, R_CPU, dst + lane * 4);
					}
				}
				false
			}
			Mnemonic::Movd => {
				if is_xmm(instr.op0_register()) {
					self.emit_read_op(instr, 1, R_S0, R_S4);
					let dst = xmm_off(instr.op0_register());
					self.em.li(R_S1, 0);
					self.em.stw(R_S0, R_CPU, dst);
					self.em.stw(R_S1, R_CPU, dst + 4);
					self.em.stw(R_S1, R_CPU, dst + 8);
					self.em.stw(R_S1, R_CPU, dst + 12);
				} else {
					let src = xmm_off(instr.op1_register());
					self.em.lwz(R_S0, R_CPU, src);
					self.emit_write_op(instr, 0, R_S0, R_S4, R_S5);
				}
				false
			}
			Mnemonic::Movq => {
				if instr.op0_kind() == OpKind::Memory {
					let aligned = self.is_linear_addr_aligned(instr, Width::B32);
					self.emit_linear_addr(instr, R_S7, R_S4);
					let src = xmm_off(instr.op1_register());
					self.em.lwz(R_S0, R_CPU, src);
					self.em.lwz(R_S1, R_CPU, src + 4);
					self.emit_store_mem(ip, R_S7, Width::B32, R_S0, aligned);
					self.em.addi(R_S6, R_S7, 4);
					self.emit_store_mem(ip, R_S6, Width::B32, R_S1, aligned);
				} else {
					if instr.op1_kind() == OpKind::Memory {
						let aligned = self.is_linear_addr_aligned(instr, Width::B32);
						self.emit_linear_addr(instr, R_S7, R_S4);
						self.emit_load_mem(ip, R_S7, Width::B32, R_S0, aligned);
						self.em.addi(R_S6, R_S7, 4);
						self.emit_load_mem(ip, R_S6, Width::B32, R_S1, aligned);
					} else {
						let src = xmm_off(instr.op1_register());
						self.em.lwz(R_S0, R_CPU, src);
						self.em.lwz(R_S1, R_CPU, src + 4);
					}
					let dst = xmm_off(instr.op0_register());
					self.em.li(R_S2, 0);
					self.em.stw(R_S0, R_CPU, dst);
					self.em.stw(R_S1, R_CPU, dst + 4);
					self.em.stw(R_S2, R_CPU, dst + 8);
					self.em.stw(R_S2, R_CPU, dst + 12);
				}
				false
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
				let dst = xmm_off(instr.op0_register());
				if instr.op1_kind() == OpKind::Memory {
					let aligned = self.is_linear_addr_aligned(instr, Width::B32);
					self.emit_linear_addr(instr, R_S7, R_S4);
					let regs = [R_S0, R_S1, R_S2, R_S3];
					for (lane, &r) in regs.iter().enumerate() {
						if lane == 0 {
							self.emit_load_mem(ip, R_S7, Width::B32, r, aligned);
						} else {
							self.em.addi(R_S6, R_S7, (lane * 4) as i16);
							self.emit_load_mem(ip, R_S6, Width::B32, r, aligned);
						}
					}
					for (lane, &r) in regs.iter().enumerate() {
						let off = dst + (lane * 4) as i16;
						self.em.lwz(R_S4, R_CPU, off);
						self.emit_vec_bitop(m, R_S4, R_S4, r);
						self.em.stw(R_S4, R_CPU, off);
					}
				} else {
					let src = xmm_off(instr.op1_register());
					if matches!(m, Mnemonic::Xorps | Mnemonic::Xorpd | Mnemonic::Pxor) && src == dst
					{
						self.em.li(R_S0, 0);
						for lane in 0..4 {
							self.em.stw(R_S0, R_CPU, dst + lane * 4);
						}
					} else {
						for lane in 0..4 {
							let loff = lane * 4;
							self.em.lwz(R_S0, R_CPU, dst + loff);
							self.em.lwz(R_S1, R_CPU, src + loff);
							self.emit_vec_bitop(m, R_S0, R_S0, R_S1);
							self.em.stw(R_S0, R_CPU, dst + loff);
						}
					}
				}
				false
			}

			_ => {
				self.emit_exit(ip, EXIT_INTERPRET, 0);
				true
			}
		}
	}

	fn emit_vec_bitop(&mut self, m: Mnemonic, dst: u8, a: u8, b: u8) {
		match m {
			Mnemonic::Xorps | Mnemonic::Xorpd | Mnemonic::Pxor => self.em.xor(dst, a, b),
			Mnemonic::Andps | Mnemonic::Andpd | Mnemonic::Pand => self.em.and(dst, a, b),
			Mnemonic::Orps | Mnemonic::Orpd | Mnemonic::Por => self.em.or(dst, a, b),
			_ => unreachable!(),
		}
	}

	fn emit_load_f32_op(&mut self, instr: &Instruction, idx: u32, fpr: u8) {
		if instr.op_kind(idx) == OpKind::Memory {
			let (base, disp, aligned) = self.memory_address(instr, R_S7, R_S4);
			self.load_at(instr.ip32(), base, disp, Width::B32, R_S0, aligned);
			self.em.stw(R_S0, R_CPU, OFF_SCRATCH_F64);
			self.em.lfs(fpr, R_CPU, OFF_SCRATCH_F64);
		} else {
			self.em.lfs(fpr, R_CPU, xmm_off(instr.op_register(idx)));
		}
	}

	fn emit_load_f64_op(&mut self, instr: &Instruction, idx: u32, fpr: u8) {
		if instr.op_kind(idx) == OpKind::Memory {
			// Load as two 32-bit words into the 8-byte-aligned scratch slot so
			// 4-byte-aligned x86 stack doubles never trigger PPC alignment
			// traps.
			let aligned = self.is_linear_addr_aligned(instr, Width::B32);
			self.emit_linear_addr(instr, R_S7, R_S4);
			self.emit_load_mem(instr.ip32(), R_S7, Width::B32, R_S0, aligned);
			self.em.addi(R_S6, R_S7, 4);
			self.emit_load_mem(instr.ip32(), R_S6, Width::B32, R_S1, aligned);
			self.em.stw(R_S0, R_CPU, OFF_SCRATCH_F64);
			self.em.stw(R_S1, R_CPU, OFF_SCRATCH_F64 + 4);
			self.em.lfd(fpr, R_CPU, OFF_SCRATCH_F64);
		} else {
			self.em.lfd(fpr, R_CPU, xmm_off(instr.op_register(idx)));
		}
	}

	fn emit_fcmpu_flags(&mut self) {
		self.em.li32(R_S0, !ARITH_MASK);
		self.em.and(R_EFLAGS, R_EFLAGS, R_S0);
		self.em.li(R_LAZY_OP, LAZY_NONE as i16);
		self.lazy = LazyState::Clean;
		self.em.fcmpu(0, 0, 1);
		let gt = self.em.bgt_placeholder();
		let eq = self.em.beq_placeholder();
		let lt = self.em.blt_placeholder();
		// Unordered (NaN): ZF | PF | CF
		self.em.ori(R_EFLAGS, R_EFLAGS, (ZF | PF | CF) as u16);
		let done1 = self.em.b_placeholder();
		self.em.patch_here(eq);
		self.em.ori(R_EFLAGS, R_EFLAGS, ZF as u16);
		let done2 = self.em.b_placeholder();
		self.em.patch_here(lt);
		self.em.ori(R_EFLAGS, R_EFLAGS, CF as u16);
		self.em.patch_here(gt);
		self.em.patch_here(done1);
		self.em.patch_here(done2);
	}
}
