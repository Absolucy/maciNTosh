// SPDX-License-Identifier: GPL-2.0-only

extern crate alloc;

use crate::{
	cpu::{
		Memory, REG_EAX, REG_EBP, REG_EBX, REG_ECX, REG_EDI, REG_EDX, REG_ESI, REG_ESP,
		alu::Width,
		flags::{AF, ARITH_MASK, CF, DF, OF, PF, RESERVED1, SF, USER_WRITABLE_MASK, ZF},
		fpu::{FCOMP32, FLD32, FNSTSW_AX},
	},
	jit::{
		DISPATCH_TABLE_BITS, EXIT_BOP, EXIT_BUDGET, EXIT_CHAIN, EXIT_DISPATCH, EXIT_INTERPRET,
		EXIT_UNSIMULATE, FaultEntry, JitHelpers, LAZY_ADD8, LAZY_ADD16, LAZY_ADD32, LAZY_DEC8,
		LAZY_DEC16, LAZY_DEC32, LAZY_INC8, LAZY_INC16, LAZY_INC32, LAZY_LOGIC8, LAZY_LOGIC16,
		LAZY_LOGIC32, LAZY_NONE, LAZY_SAR8, LAZY_SAR16, LAZY_SAR32, LAZY_SHL8, LAZY_SHL16,
		LAZY_SHL32, LAZY_SHR8, LAZY_SHR16, LAZY_SHR32, LAZY_SUB8, LAZY_SUB16, LAZY_SUB32,
		OFF_MXCSR, OFF_SCRATCH_F64, OFF_XMM, WOWPPC_DISPATCH_BITS,
		ppc::{
			BO_FALSE, BO_TRUE, BranchFixup, CR0_EQ, CR0_GT, CR0_LT, PpcEmitter, R_BUDGET, R_CPU,
			R_DISPATCH, R_EAX, R_EBP, R_EBX, R_ECX, R_EDI, R_EDX, R_EFLAGS, R_ESI, R_ESP, R_EXIT,
			R_FSBASE, R_LAZY_LHS, R_LAZY_OP, R_LAZY_RES, R_LAZY_RHS, R_S0, R_S1, R_S2, R_S3, R_S4,
			R_S5, R_S6, R_S7, R_S8, R_S9, x86_gpr,
		},
	},
	nt4::BOP_UNSIMULATE,
};
use alloc::vec::Vec;
use iced_x86::{
	Decoder, DecoderError, DecoderOptions, Instruction, MemorySize, Mnemonic, OpKind, Register,
};

const MAX_BLOCK_INSNS: usize = 64;

/// Fixed instruction count of a patchable direct branch chain slot.
pub const CHAIN_SLOT_INSNS: usize = 10;

/// Instruction offset within a `ChainSlot` where `lis r5, hi(slot_id)` sits.
pub const CHAIN_SLOT_ID_INSN: usize = 6;

#[derive(Clone, Copy, Debug)]
pub struct ChainSlotDesc {
	pub insn_offset: usize,
	pub target_eip: u32,
}

pub struct CompiledBlockBuf {
	pub entry_eip: u32,
	pub end_eip: u32,
	pub code: Vec<u32>,
	pub faults: Vec<FaultEntry>,
	pub chain_slots: Vec<ChainSlotDesc>,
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
	Dirty,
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
	if !T::OFFLINE && matches!(first_byte, 0x9B | 0xD8..=0xDF) {
		return CompileOutcome::InterpretOne;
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
			|| !(is_supported(&instr) || T::OFFLINE && x87_helper(&instr).is_some())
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
		lazy: LazyState::Unknown,
		esp_aligned: false,
	};

	if needs_mxcsr_guard {
		// Bail to Tier 0 if non-default MXCSR rounding, FTZ, or DAZ is active.
		c.em.lwz(R_S0, R_CPU, OFF_MXCSR);
		c.em.andi_dot(R_S0, R_S0, 0xE040);
		let ok = c.em.beq_placeholder();
		c.emit_exit(entry_eip, EXIT_INTERPRET, 0);
		c.em.patch_here(ok);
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
				// Lookahead fusion: `CMP/TEST` immediately followed by `Jcc`
				// when flags after `Jcc` don't need materialization, or we
				// still record lazy flags if needed while using CR0 for the
				// branch.
				if i + 1 < steps.len()
					&& let DecodedStep::Insn(ref next_insn) = steps[i + 1]
					&& let Some(cc) = jcc_code(next_insn.mnemonic())
					&& c.try_emit_fused_jcc(
						insn,
						next_insn,
						cc,
						flags_needed[i + 1] != 0 || (flags_needed[i] & !jcc_read_mask(cc)) != 0,
					) {
					terminated = true;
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

	CompileOutcome::Block(CompiledBlockBuf {
		entry_eip,
		end_eip: cur_eip,
		code: c.em.code,
		faults: c.faults,
		chain_slots: c.chain_slots,
	})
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

/// VC6 frequently tests a float with FLD, FCOMP, FNSTSW AX. Keep the
/// guest registers pinned through the exact x87 operations.
fn x87_helper(instr: &Instruction) -> Option<u32> {
	if instr.has_lock_prefix() || instr.has_rep_prefix() || instr.has_repne_prefix() {
		return None;
	}
	match instr.mnemonic() {
		Mnemonic::Fld | Mnemonic::Fcomp
			if instr.op0_kind() == OpKind::Memory && instr.memory_size() == MemorySize::Float32 =>
		{
			Some(if instr.mnemonic() == Mnemonic::Fld {
				FLD32
			} else {
				FCOMP32
			})
		}
		Mnemonic::Fnstsw if instr.op0_register() == Register::AX => Some(FNSTSW_AX),
		_ => None,
	}
}

fn is_supported(instr: &Instruction) -> bool {
	if instr.has_rep_prefix() || instr.has_repne_prefix() {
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
			instr.op0_kind() == OpKind::Register && op_width(instr, 0) == Width::B32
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
	if instr.has_rep_prefix() || instr.has_repne_prefix() {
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
			// untouched).
			if instr.op1_kind() == OpKind::Register {
				(ARITH_MASK, CF | OF | SF | ZF | PF)
			} else if (instr.immediate8() & 0x1F) == 0 {
				(0, 0)
			} else {
				(0, CF | OF | SF | ZF | PF)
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
		Mnemonic::Imul | Mnemonic::Mul => (0, CF | OF),
		Mnemonic::Bt | Mnemonic::Bts | Mnemonic::Btr | Mnemonic::Btc => (0, CF),
		Mnemonic::Bsf | Mnemonic::Bsr => (0, ZF),
		Mnemonic::Clc | Mnemonic::Stc => (0, CF),
		Mnemonic::Cmc => (CF, CF),
		Mnemonic::Lahf | Mnemonic::Pushfd => (ARITH_MASK, 0),
		Mnemonic::Sahf => (0, CF | PF | AF | ZF | SF),
		Mnemonic::Popfd => (0, ARITH_MASK),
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

struct BlockCompiler<'a, T> {
	em: PpcEmitter,
	target: &'a mut T,
	helpers: JitHelpers,
	faults: Vec<FaultEntry>,
	chain_slots: Vec<ChainSlotDesc>,
	lazy: LazyState,
	esp_aligned: bool,
}

impl<T: BlockTarget> BlockCompiler<'_, T> {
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
			LazyState::Dirty => {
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
		self.em.li(R_LAZY_OP, op as i16);
		self.lazy = LazyState::Dirty;
	}

	fn set_lazy_logic(&mut self, op: u32, res: u8) {
		self.em.mr(R_LAZY_RES, res);
		self.em.li(R_LAZY_OP, op as i16);
		self.lazy = LazyState::Dirty;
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
		self.em.mtctr(R_EXIT);
		self.em.bctr();
	}

	/// Emits a fixed 10-instruction patchable direct-branch chain slot.
	fn emit_chain_exit(&mut self, target_eip: u32) {
		let insn_offset = self.em.len();
		self.chain_slots.push(ChainSlotDesc {
			insn_offset,
			target_eip,
		});
		// +0..+2: patched to `addic. r29, r29, -1; ble +8; b target_ppc`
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
		debug_assert_eq!(self.em.len() - insn_offset, CHAIN_SLOT_INSNS);
	}

	/// Probe JitCache's block index in place. Returning to the trampoline on
	/// collisions would spill all guest registers on every trip around a loop.
	fn emit_indirect_dispatch(&mut self, target_reg: u8) {
		self.em.mr(R_S0, target_reg);
		self.em.addic_dot(R_BUDGET, R_BUDGET, -1);
		let miss_budget = self.em.ble_placeholder();
		// dispatch_index(eip) * size_of::<DispatchEntry>()
		let bits = if T::WOWPPC {
			WOWPPC_DISPATCH_BITS
		} else {
			DISPATCH_TABLE_BITS
		};
		let mb = 32 - bits as u8 - 3;
		self.em.srwi(R_S1, R_S0, 12);
		self.em.xor(R_S1, R_S0, R_S1);
		self.em.rlwinm(R_S1, R_S1, 3, mb, 28);
		let probe = self.em.len();
		self.em.add(R_S2, R_DISPATCH, R_S1);
		self.em.lwz(R_S3, R_S2, 4);
		self.em.lwz(R_S4, R_S2, 0);
		self.em.cmpwi(R_S3, 0);
		let miss_empty = self.em.beq_placeholder();
		self.em.cmpw(R_S4, R_S0);
		let collision = self.em.bne_placeholder();
		self.em.mtctr(R_S3);
		self.em.bctr();

		self.em.patch_here(collision);
		self.em.addi(R_S1, R_S1, 8);
		self.em.rlwinm(R_S1, R_S1, 0, mb, 28);
		self.em.b_to(probe);

		self.em.patch_here(miss_budget);
		self.em.li(R_S1, EXIT_BUDGET as i16);
		self.em.li(R_S2, 0);
		self.em.mtctr(R_EXIT);
		self.em.bctr();

		self.em.patch_here(miss_empty);
		self.em.li(R_S1, EXIT_DISPATCH as i16);
		self.em.li(R_S2, 0);
		self.em.mtctr(R_EXIT);
		self.em.bctr();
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

	/// Computes raw effective address (without segment base) into `dst`.
	/// Clobbers `tmp` (must differ from `dst`).
	fn emit_effective_addr(&mut self, instr: &Instruction, dst: u8, tmp: u8) {
		let base = instr.memory_base();
		let index = instr.memory_index();
		let scale = instr.memory_index_scale();
		let disp = instr.memory_displacement32();

		let mut has_val = false;
		if base != Register::None {
			self.emit_read_reg(base, dst);
			has_val = true;
		}
		if index != Register::None {
			let target = if has_val { tmp } else { dst };
			self.emit_read_reg(index, target);
			match scale {
				1 => {}
				2 => self.em.slwi(target, target, 1),
				4 => self.em.slwi(target, target, 2),
				8 => self.em.slwi(target, target, 3),
				_ => {}
			}
			if has_val {
				self.em.add(dst, dst, tmp);
			}
			has_val = true;
		}
		if self.target.relocated(instr.ip32(), OpKind::Memory) {
			if has_val {
				// NT maps images on 64 KiB boundaries. Only the high half
				// changes, even when the signed low half needs a carry.
				self.target.rebase(self.em.len());
				self.em
					.addis(dst, dst, (disp.wrapping_add(0x8000) >> 16) as i16);
				if disp as i16 != 0 {
					self.em.addi(dst, dst, disp as i16);
				}
			} else {
				self.emit_guest_address(dst, disp);
			}
		} else if !has_val {
			self.em.li32(dst, disp);
		} else if disp != 0 {
			self.em.add_imm32(dst, dst, disp);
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

	// PowerPC little-endian mode (MSR_LE=1) cannot execute unaligned
	// lwz/lhz/stw/sth natively: real G4 hardware traps into NT4's slow
	// KiEmulateReference handler, and QEMU's LE address-munge corrupts
	// unaligned words crossing an 8-byte boundary. Fast-path naturally aligned
	// accesses and assemble unaligned ones byte-by-byte.
	fn emit_load_mem(&mut self, x86_eip: u32, addr_reg: u8, w: Width, dst: u8) {
		match w {
			Width::B8 => {
				self.record_fault(x86_eip);
				self.em.lbz(dst, addr_reg, 0);
			}
			Width::B16 => {
				self.em.andi_dot(R_S8, addr_reg, 1);
				let slow = self.em.bne_placeholder();
				self.record_fault(x86_eip);
				self.em.lhz(dst, addr_reg, 0);
				let done = self.em.b_placeholder();
				self.em.patch_here(slow);
				self.record_fault(x86_eip);
				self.em.lbz(R_S8, addr_reg, 0);
				self.record_fault(x86_eip);
				self.em.lbz(R_S9, addr_reg, 1);
				self.em.rlwimi(R_S8, R_S9, 8, 16, 23);
				self.em.mr(dst, R_S8);
				self.em.patch_here(done);
			}
			Width::B32 => {
				self.em.andi_dot(R_S8, addr_reg, 3);
				let slow = self.em.bne_placeholder();
				self.record_fault(x86_eip);
				self.em.lwz(dst, addr_reg, 0);
				let done = self.em.b_placeholder();
				self.em.patch_here(slow);
				self.record_fault(x86_eip);
				self.em.lbz(R_S8, addr_reg, 0);
				self.record_fault(x86_eip);
				self.em.lbz(R_S9, addr_reg, 1);
				self.em.rlwimi(R_S8, R_S9, 8, 16, 23);
				self.record_fault(x86_eip);
				self.em.lbz(R_S9, addr_reg, 2);
				self.em.rlwimi(R_S8, R_S9, 16, 8, 15);
				self.record_fault(x86_eip);
				self.em.lbz(R_S9, addr_reg, 3);
				self.em.rlwimi(R_S8, R_S9, 24, 0, 7);
				self.em.mr(dst, R_S8);
				self.em.patch_here(done);
			}
		}
	}

	fn emit_store_mem(&mut self, x86_eip: u32, addr_reg: u8, w: Width, val_reg: u8) {
		match w {
			Width::B8 => {
				self.record_fault(x86_eip);
				self.em.stb(val_reg, addr_reg, 0);
			}
			Width::B16 => {
				self.em.andi_dot(R_S8, addr_reg, 1);
				let slow = self.em.bne_placeholder();
				self.record_fault(x86_eip);
				self.em.sth(val_reg, addr_reg, 0);
				let done = self.em.b_placeholder();
				self.em.patch_here(slow);
				self.record_fault(x86_eip);
				self.em.stb(val_reg, addr_reg, 0);
				self.em.srwi(R_S8, val_reg, 8);
				self.record_fault(x86_eip);
				self.em.stb(R_S8, addr_reg, 1);
				self.em.patch_here(done);
			}
			Width::B32 => {
				self.em.andi_dot(R_S8, addr_reg, 3);
				let slow = self.em.bne_placeholder();
				self.record_fault(x86_eip);
				self.em.stw(val_reg, addr_reg, 0);
				let done = self.em.b_placeholder();
				self.em.patch_here(slow);
				self.record_fault(x86_eip);
				self.em.stb(val_reg, addr_reg, 0);
				self.em.srwi(R_S8, val_reg, 8);
				self.record_fault(x86_eip);
				self.em.stb(R_S8, addr_reg, 1);
				self.em.srwi(R_S8, val_reg, 16);
				self.record_fault(x86_eip);
				self.em.stb(R_S8, addr_reg, 2);
				self.em.srwi(R_S8, val_reg, 24);
				self.record_fault(x86_eip);
				self.em.stb(R_S8, addr_reg, 3);
				self.em.patch_here(done);
			}
		}
	}

	/// Reads operand `idx` into `dst`. May clobber `tmp` if operand is Memory.
	fn emit_read_op(&mut self, instr: &Instruction, idx: u32, dst: u8, tmp: u8) {
		match instr.op_kind(idx) {
			OpKind::Register => self.emit_read_reg(instr.op_register(idx), dst),
			OpKind::Memory => {
				self.emit_linear_addr(instr, tmp, dst);
				let w = mem_width(instr.memory_size());
				self.emit_load_mem(instr.ip32(), tmp, w, dst);
			}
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
				self.emit_linear_addr(instr, tmp1, tmp2);
				let w = mem_width(instr.memory_size());
				self.emit_store_mem(instr.ip32(), tmp1, w, val_reg);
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

	/// Evaluates x86 condition code `cc` (`0..=15`) from materialized
	/// `R_EFLAGS` and emits a branch taken when the condition is **true**.
	fn emit_branch_cc_true(&mut self, cc: u8) -> BranchFixup {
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

	/// Fuses `CMP` or `TEST` immediately followed by `Jcc` into native
	/// PowerPC `cmpw`/`cmplw` + `bc` without calling `jit_materialize_flags`.
	fn try_emit_fused_jcc(
		&mut self,
		first: &Instruction,
		jcc: &Instruction,
		cc: u8,
		keep_flags: bool,
	) -> bool {
		let m = first.mnemonic();
		let w = op_width(first, 0);
		// Only fuse condition codes that map cleanly to a single PPC CR0 bit.
		let target_eip = jcc.near_branch32();
		let fallthrough_eip = jcc.next_ip32();

		match m {
			Mnemonic::Cmp => {
				let (signed, bo, bi) = match cc {
					0x2 => (false, BO_TRUE, CR0_LT),  // JB  (<u)
					0x3 => (false, BO_FALSE, CR0_LT), // JAE (>=u)
					0x4 => (false, BO_TRUE, CR0_EQ),  // JE  (==)
					0x5 => (false, BO_FALSE, CR0_EQ), // JNE (!=)
					0x6 => (false, BO_FALSE, CR0_GT), // JBE (<=u)
					0x7 => (false, BO_TRUE, CR0_GT),  // JA  (>u)
					0xC => (true, BO_TRUE, CR0_LT),   // JL  (<s)
					0xD => (true, BO_FALSE, CR0_LT),  // JGE (>=s)
					0xE => (true, BO_FALSE, CR0_GT),  // JLE (<=s)
					0xF => (true, BO_TRUE, CR0_GT),   // JG  (>s)
					_ => return false,
				};
				self.emit_read_op(first, 0, R_S0, R_S4);
				self.emit_read_op(first, 1, R_S1, R_S5);
				if keep_flags {
					let op = match w {
						Width::B8 => LAZY_SUB8,
						Width::B16 => LAZY_SUB16,
						Width::B32 => LAZY_SUB32,
					};
					// materialize_sub masks the result to the guest width.
					self.em.sub(R_S2, R_S0, R_S1);
					self.set_lazy(op, R_S0, R_S1, R_S2);
				}
				// emit_read_op zero-extends narrow operands. Only signed
				// ordering needs to propagate bit 7 or 15 into bit 31.
				if signed {
					self.emit_sext_width(R_S0, R_S0, w);
					self.emit_sext_width(R_S1, R_S1, w);
					self.em.cmpw(R_S0, R_S1);
				} else {
					self.em.cmplw(R_S0, R_S1);
				}
				let taken = self.em.bc_placeholder(bo, bi);
				self.emit_chain_exit(fallthrough_eip);
				self.em.patch_here(taken);
				self.emit_chain_exit(target_eip);
				true
			}
			Mnemonic::Test => {
				// TEST clears OF and CF, so signed comparisons simplify to CR0
				// against 0.
				let (bo, bi) = match cc {
					0x4 => (BO_TRUE, CR0_EQ),        // JE  (== 0)
					0x5 => (BO_FALSE, CR0_EQ),       // JNE (!= 0)
					0x8 | 0xC => (BO_TRUE, CR0_LT),  // JS / JL  (< 0)
					0x9 | 0xD => (BO_FALSE, CR0_LT), // JNS / JGE (>= 0)
					0xE => (BO_FALSE, CR0_GT),       // JLE (<= 0)
					0xF => (BO_TRUE, CR0_GT),        // JG  (> 0)
					_ => return false,
				};
				let same_reg = first.op0_kind() == OpKind::Register
					&& first.op1_kind() == OpKind::Register
					&& first.op0_register() == first.op1_register();
				let signed = bi != CR0_EQ && w != Width::B32;
				if same_reg {
					self.emit_read_op(first, 0, R_S2, R_S4);
				} else {
					self.emit_read_op(first, 0, R_S0, R_S4);
					self.emit_read_op(first, 1, R_S1, R_S5);
					self.em.and_dot(R_S2, R_S0, R_S1);
				}
				if keep_flags {
					let op = match w {
						Width::B8 => LAZY_LOGIC8,
						Width::B16 => LAZY_LOGIC16,
						Width::B32 => LAZY_LOGIC32,
					};
					self.set_lazy_logic(op, R_S2);
				}
				if signed {
					self.emit_sext_width(R_S2, R_S2, w);
				}
				if same_reg || signed {
					self.em.cmpwi(R_S2, 0);
				}
				let taken = self.em.bc_placeholder(bo, bi);
				self.emit_chain_exit(fallthrough_eip);
				self.em.patch_here(taken);
				self.emit_chain_exit(target_eip);
				true
			}
			_ => false,
		}
	}

	fn emit_atomic32(&mut self, instr: &Instruction, need_flags: u32) {
		let m = instr.mnemonic();
		let ip = instr.ip32();
		if need_flags != 0 && matches!(m, Mnemonic::Inc | Mnemonic::Dec) {
			self.materialize_flags_if_needed();
		}
		self.emit_linear_addr(instr, R_S7, R_S6);
		// Hardware `lwarx`/`stwcx.` requires 4-byte alignment; fall back to
		// Tier 0 if an unaligned atomic ever occurs.
		self.em.andi_dot(R_S3, R_S7, 3);
		let aligned = self.em.beq_placeholder();
		self.emit_exit(ip, EXIT_INTERPRET, 0);
		self.em.patch_here(aligned);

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
		self.faults.push(FaultEntry {
			ppc_pc: self.em.byte_offset(),
			x86_eip: ip,
		});
		self.em.lwarx(R_S0, 0, R_S7);
		match m {
			Mnemonic::Inc => {
				self.em.addi(R_S2, R_S0, 1);
				self.em.stwcx_dot(R_S2, 0, R_S7);
				self.em.bc_to(BO_FALSE, CR0_EQ, retry);
				self.em.isync();
				if need_flags != 0 {
					self.em.li(R_S1, 1);
					self.set_lazy(LAZY_INC32, R_S0, R_S1, R_S2);
				}
			}
			Mnemonic::Dec => {
				self.em.addi(R_S2, R_S0, -1);
				self.em.stwcx_dot(R_S2, 0, R_S7);
				self.em.bc_to(BO_FALSE, CR0_EQ, retry);
				self.em.isync();
				if need_flags != 0 {
					self.em.li(R_S1, 1);
					self.set_lazy(LAZY_DEC32, R_S0, R_S1, R_S2);
				}
			}
			Mnemonic::Add => {
				self.em.add(R_S2, R_S0, R_S1);
				self.em.stwcx_dot(R_S2, 0, R_S7);
				self.em.bc_to(BO_FALSE, CR0_EQ, retry);
				self.em.isync();
				if need_flags != 0 {
					self.set_lazy(LAZY_ADD32, R_S0, R_S1, R_S2);
				}
			}
			Mnemonic::Sub => {
				self.em.sub(R_S2, R_S0, R_S1);
				self.em.stwcx_dot(R_S2, 0, R_S7);
				self.em.bc_to(BO_FALSE, CR0_EQ, retry);
				self.em.isync();
				if need_flags != 0 {
					self.set_lazy(LAZY_SUB32, R_S0, R_S1, R_S2);
				}
			}
			Mnemonic::Xadd => {
				self.em.add(R_S2, R_S0, R_S1);
				self.em.stwcx_dot(R_S2, 0, R_S7);
				self.em.bc_to(BO_FALSE, CR0_EQ, retry);
				self.em.isync();
				self.emit_write_reg(instr.op1_register(), R_S0);
				if need_flags != 0 {
					self.set_lazy(LAZY_ADD32, R_S0, R_S1, R_S2);
				}
			}
			Mnemonic::Xchg => {
				self.em.stwcx_dot(R_S1, 0, R_S7);
				self.em.bc_to(BO_FALSE, CR0_EQ, retry);
				self.em.isync();
				self.emit_write_reg(xchg_reg, R_S0);
			}
			Mnemonic::Cmpxchg => {
				self.em.cmpw(R_S0, R_S3);
				let mismatch = self.em.bne_placeholder();
				self.em.stwcx_dot(R_S1, 0, R_S7);
				self.em.bc_to(BO_FALSE, CR0_EQ, retry);
				self.em.isync();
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

	/// Forward copies and byte comparisons in VC6 string routines. Commit
	/// registers one element at a time and keep the original flags until a
	/// comparison finishes, so a fault can restart at the same x86 EIP.
	fn emit_rep(&mut self, instr: &Instruction) {
		let ip = instr.ip32();
		let m = instr.mnemonic();
		let compare = matches!(m, Mnemonic::Scasb | Mnemonic::Cmpsb);
		let source = matches!(m, Mnemonic::Movsb | Mnemonic::Movsd | Mnemonic::Cmpsb);
		let dword = matches!(m, Mnemonic::Movsd | Mnemonic::Stosd);
		let delta = if dword { 4 } else { 1 };
		self.em.cmpwi(R_ECX, 0);
		let empty = self.em.beq_placeholder();
		self.em.andi_dot(R_S0, R_EFLAGS, DF as u16);
		if dword {
			if source {
				self.em.or(R_S1, R_ESI, R_EDI);
			}
			self.em.andi_dot(R_S1, if source { R_S1 } else { R_EDI }, 3);
			self.em.or_dot(R_S0, R_S0, R_S1);
		}
		let forward = self.em.beq_placeholder();
		self.emit_exit(ip, EXIT_INTERPRET, 0);
		self.em.patch_here(forward);

		// strlen starts with ECX = -1. Bound work without rejecting large
		// counts or reading past the terminator.
		self.em.li(R_S4, 4096);
		if m == Mnemonic::Scasb {
			self.em.andi_dot(R_S0, R_EAX, 0xFF);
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
			self.em.lbz(R_S1, R_EDI, 0);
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
		self.em.addic_dot(R_S4, R_S4, -1);
		self.em.bc_to(BO_FALSE, CR0_EQ, start);
		self.emit_exit(ip, EXIT_BUDGET, 0);

		self.em.patch_here(exhausted);
		if let Some(stop) = matched {
			self.em.patch_here(stop);
			self.em.sub(R_S2, R_S0, R_S1);
			self.set_lazy(LAZY_SUB8, R_S0, R_S1, R_S2);
			// ECX == 0 at entry skipped the comparison.
			self.lazy = LazyState::Unknown;
		}
		self.em.patch_here(empty);
	}

	/// Use hardware division when EDX:EAX is the zero- or sign-extension
	/// of EAX. Tier 0 handles wide dividends and raises #DE at the original IP.
	fn emit_div32(&mut self, instr: &Instruction) {
		let signed = instr.mnemonic() == Mnemonic::Idiv;
		let divisor = x86_gpr(reg_base_idx(instr.op0_register()).expect("DIV/IDIV r32"));
		if signed {
			self.em.srawi(R_S0, R_EAX, 31);
			self.em.cmpw(R_EDX, R_S0);
		} else {
			self.em.cmpwi(R_EDX, 0);
		}
		let wide = self.em.bne_placeholder();
		let overflow = if signed {
			// Both terms are zero only for i32::MIN / -1.
			self.em.xoris(R_S0, R_EAX, 0x8000);
			self.em.addi(R_S1, divisor, 1);
			self.em.or_dot(R_S0, R_S0, R_S1);
			Some(self.em.beq_placeholder())
		} else {
			None
		};
		self.em.cmpwi(divisor, 0);
		let valid = self.em.bne_placeholder();
		self.em.patch_here(wide);
		if let Some(overflow) = overflow {
			self.em.patch_here(overflow);
		}
		self.emit_exit(instr.ip32(), EXIT_INTERPRET, 0);
		self.em.patch_here(valid);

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
	}

	/// Check before reading even the source of a PUSH or indirect CALL.
	/// A misaligned stack restarts the whole instruction in the interpreter.
	fn guard_stack_alignment(&mut self, ip: u32, base: u8) {
		self.em.andi_dot(R_S8, base, 3);
		let aligned = self.em.beq_placeholder();
		self.emit_exit(ip, EXIT_INTERPRET, 0);
		self.em.patch_here(aligned);
	}

	fn emit_push32(&mut self, ip: u32, src: u8) {
		// PUSH ESP stores the old ESP. Fault rollback also needs the old ESP.
		self.record_fault(ip);
		self.em.stw(src, R_ESP, -4);
		self.em.addi(R_ESP, R_ESP, -4);
	}

	/// Fold aligned stack arguments and relocated globals into PPC D-form
	/// loads and stores. A faulting load leaves its destination untouched.
	fn try_direct_transfer(&mut self, instr: &Instruction) -> bool {
		let ip = instr.ip32();
		let disp = instr.memory_displacement32();
		if instr.memory_index() != Register::None
			|| instr.memory_segment() == Register::FS
			|| !matches!(instr.memory_size(), MemorySize::UInt32 | MemorySize::Int32)
			|| disp & 3 != 0
		{
			return false;
		}

		let base = match (
			instr.memory_base(),
			self.target.relocated(ip, OpKind::Memory),
		) {
			(Register::ESP, false) if i16::try_from(disp as i32).is_ok() => {
				// Share the guard when copying arguments onto the outgoing
				// stack.
				if !self.esp_aligned {
					self.guard_stack_alignment(ip, R_ESP);
					self.esp_aligned = true;
				}
				R_ESP
			}
			(Register::None, true) if instr.mnemonic() == Mnemonic::Mov => {
				// The loader changes only the high half. Account for the signed
				// displacement in lwz/stw even when the low half is >= 0x8000.
				self.target.rebase(self.em.len());
				self.em.lis(R_S4, (disp.wrapping_add(0x8000) >> 16) as i16);
				R_S4
			}
			_ => return false,
		};
		if instr.mnemonic() == Mnemonic::Push {
			self.record_fault(ip);
			self.em.lwz(R_S0, R_ESP, disp as i16);
			self.emit_push32(ip, R_S0);
		} else if instr.op0_kind() == OpKind::Memory {
			let src = if instr.op1_kind() == OpKind::Register {
				x86_gpr(reg_base_idx(instr.op1_register()).expect("MOV r/m32, r32"))
			} else {
				self.emit_read_op(instr, 1, R_S0, R_S4);
				R_S0
			};
			self.record_fault(ip);
			self.em.stw(src, base, disp as i16);
		} else {
			let dst = x86_gpr(reg_base_idx(instr.op0_register()).expect("MOV r32, r/m32"));
			self.record_fault(ip);
			self.em.lwz(dst, base, disp as i16);
			self.esp_aligned &= dst != R_ESP;
		}
		true
	}

	/// Emits PPC instructions for a single supported x86 instruction.
	/// Returns `true` if the instruction terminated the basic block.
	fn emit_insn(&mut self, instr: &Instruction, need_flags: u32) -> bool {
		let m = instr.mnemonic();
		let ip = instr.ip32();
		let next_eip = instr.next_ip32();

		if T::OFFLINE
			&& let Some(op) = x87_helper(instr)
		{
			if op != FNSTSW_AX {
				self.emit_linear_addr(instr, R_S2, R_S7);
				self.emit_load_mem(ip, R_S2, Width::B32, R_S3);
				self.emit_guest_address(R_S4, ip);
			}
			self.em.mr(R_S0, R_CPU);
			self.em.li(R_S1, op as i16);
			self.target.helper(self.em.len());
			self.em.li32_fixed(R_S8, 1);
			self.em.mtctr(R_S8);
			self.em.bctrl();
			self.em.mtlr(R_EXIT);
			if op == FNSTSW_AX {
				self.emit_write_reg(Register::AX, R_S0);
			}
			return false;
		}

		if T::OFFLINE
			&& matches!(m, Mnemonic::Mov | Mnemonic::Push)
			&& self.try_direct_transfer(instr)
		{
			return false;
		}

		// POP ESP replaces the pointer. LEAVE derives its new ESP from EBP.
		match m {
			Mnemonic::Push
			| Mnemonic::Pop
			| Mnemonic::Pushfd
			| Mnemonic::Popfd
			| Mnemonic::Call
			| Mnemonic::Ret => {
				if !self.esp_aligned {
					self.guard_stack_alignment(ip, R_ESP);
				}
				self.esp_aligned = m != Mnemonic::Pop || instr.op0_register() != Register::ESP;
			}
			Mnemonic::Leave => {
				self.guard_stack_alignment(ip, R_EBP);
				self.esp_aligned = true;
			}
			Mnemonic::Mov | Mnemonic::Movzx | Mnemonic::Movsx | Mnemonic::Lea if T::OFFLINE => {
				if matches!(instr.op0_register(), Register::ESP | Register::SP) {
					self.esp_aligned = false;
				}
			}
			_ => self.esp_aligned = false,
		}

		if instr.has_rep_prefix() || instr.has_repne_prefix() {
			self.emit_rep(instr);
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

			Mnemonic::Mov => {
				if T::OFFLINE
					&& instr.op0_kind() == OpKind::Register
					&& instr.op1_kind() == OpKind::Register
					&& reg_width(instr.op0_register()) == Width::B32
					&& let Some(dst) = reg_base_idx(instr.op0_register())
				{
					self.emit_read_reg(instr.op1_register(), x86_gpr(dst));
					return false;
				}
				self.emit_read_op(instr, 1, R_S0, R_S4);
				self.emit_write_op(instr, 0, R_S0, R_S4, R_S5);
				false
			}
			Mnemonic::Movzx => {
				self.emit_read_op(instr, 1, R_S0, R_S4);
				let src_w = op_width(instr, 1);
				self.emit_mask_width(R_S0, R_S0, src_w);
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
			Mnemonic::Add | Mnemonic::Adc | Mnemonic::Sub | Mnemonic::Sbb => {
				let with_carry = matches!(m, Mnemonic::Adc | Mnemonic::Sbb);
				if with_carry {
					self.materialize_flags_if_needed();
				}
				let is_sub = matches!(m, Mnemonic::Sub | Mnemonic::Sbb);
				let w = op_width(instr, 0);
				let is_mem = instr.op0_kind() == OpKind::Memory;
				if is_mem {
					self.emit_linear_addr(instr, R_S7, R_S6);
					self.emit_load_mem(ip, R_S7, w, R_S0);
				} else {
					self.emit_read_reg(instr.op0_register(), R_S0);
				}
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

				if is_mem {
					self.emit_store_mem(ip, R_S7, w, R_S2);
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
				}
				false
			}
			Mnemonic::Cmp => {
				let w = op_width(instr, 0);
				self.emit_read_op(instr, 0, R_S0, R_S4);
				self.emit_read_op(instr, 1, R_S1, R_S5);
				self.emit_mask_width(R_S0, R_S0, w);
				self.emit_mask_width(R_S1, R_S1, w);
				if need_flags != 0 {
					self.em.sub(R_S2, R_S0, R_S1);
					self.emit_mask_width(R_S2, R_S2, w);
					let op = match w {
						Width::B8 => LAZY_SUB8,
						Width::B16 => LAZY_SUB16,
						Width::B32 => LAZY_SUB32,
					};
					self.set_lazy(op, R_S0, R_S1, R_S2);
				}
				false
			}
			Mnemonic::Inc | Mnemonic::Dec => {
				let is_dec = m == Mnemonic::Dec;
				let w = op_width(instr, 0);
				if need_flags != 0 {
					// Preserve CF from any pending lazy op before overwriting
					// R_LAZY_*.
					self.materialize_flags_if_needed();
				}
				let is_mem = instr.op0_kind() == OpKind::Memory;
				if is_mem {
					self.emit_linear_addr(instr, R_S7, R_S6);
					self.emit_load_mem(ip, R_S7, w, R_S0);
				} else {
					self.emit_read_reg(instr.op0_register(), R_S0);
				}
				self.emit_mask_width(R_S0, R_S0, w);
				self.em.addi(R_S2, R_S0, if is_dec { -1 } else { 1 });
				self.emit_mask_width(R_S2, R_S2, w);
				if is_mem {
					self.emit_store_mem(ip, R_S7, w, R_S2);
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
				let is_mem = instr.op0_kind() == OpKind::Memory;
				if is_mem {
					self.emit_linear_addr(instr, R_S7, R_S6);
					self.emit_load_mem(ip, R_S7, w, R_S1);
				} else {
					self.emit_read_reg(instr.op0_register(), R_S1);
				}
				self.emit_mask_width(R_S1, R_S1, w);
				self.em.neg(R_S2, R_S1);
				self.emit_mask_width(R_S2, R_S2, w);
				if is_mem {
					self.emit_store_mem(ip, R_S7, w, R_S2);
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
				let is_mem = instr.op0_kind() == OpKind::Memory;
				if is_mem {
					self.emit_linear_addr(instr, R_S7, R_S6);
					self.emit_load_mem(ip, R_S7, w, R_S0);
				} else {
					self.emit_read_reg(instr.op0_register(), R_S0);
				}
				self.em.not(R_S2, R_S0);
				self.emit_mask_width(R_S2, R_S2, w);
				if is_mem {
					self.emit_store_mem(ip, R_S7, w, R_S2);
				} else {
					self.emit_write_reg(instr.op0_register(), R_S2);
				}
				false
			}
			Mnemonic::And | Mnemonic::Or | Mnemonic::Xor => {
				let w = op_width(instr, 0);
				let is_mem = instr.op0_kind() == OpKind::Memory;
				if is_mem {
					self.emit_linear_addr(instr, R_S7, R_S6);
					self.emit_load_mem(ip, R_S7, w, R_S0);
				} else {
					self.emit_read_reg(instr.op0_register(), R_S0);
				}
				self.emit_read_op(instr, 1, R_S1, R_S5);
				match m {
					Mnemonic::And => self.em.and(R_S2, R_S0, R_S1),
					Mnemonic::Or => self.em.or(R_S2, R_S0, R_S1),
					Mnemonic::Xor => self.em.xor(R_S2, R_S0, R_S1),
					_ => unreachable!(),
				}
				self.emit_mask_width(R_S2, R_S2, w);
				if is_mem {
					self.emit_store_mem(ip, R_S7, w, R_S2);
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
				self.emit_read_op(instr, 0, R_S0, R_S4);
				self.emit_read_op(instr, 1, R_S1, R_S5);
				if need_flags != 0 {
					self.em.and(R_S2, R_S0, R_S1);
					self.emit_mask_width(R_S2, R_S2, w);
					let op = match w {
						Width::B8 => LAZY_LOGIC8,
						Width::B16 => LAZY_LOGIC16,
						Width::B32 => LAZY_LOGIC32,
					};
					self.set_lazy_logic(op, R_S2);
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
				if need_flags != 0 {
					// Shifts preserve AF (and preserve everything when CL & 31
					// == 0).
					self.materialize_flags_if_needed();
				}
				let is_mem = instr.op0_kind() == OpKind::Memory;
				if is_mem {
					self.emit_linear_addr(instr, R_S7, R_S6);
					self.emit_load_mem(ip, R_S7, w, R_S0);
				} else {
					self.emit_read_reg(instr.op0_register(), R_S0);
				}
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

				if is_mem {
					self.emit_store_mem(ip, R_S7, w, R_S2);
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
					// When count == 0 at runtime, R_LAZY_OP stays LAZY_NONE
					// while non-zero sets Dirty, so post-join state is Unknown.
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
				let is_mem = instr.op0_kind() == OpKind::Memory;
				if is_mem {
					self.emit_linear_addr(instr, R_S7, R_S6);
					self.emit_load_mem(ip, R_S7, Width::B32, R_S0);
				} else {
					self.emit_read_reg(instr.op0_register(), R_S0);
				}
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
				if is_mem {
					self.emit_store_mem(ip, R_S7, Width::B32, R_S2);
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
				if need_flags != 0 {
					self.materialize_flags_if_needed();
				}
				self.emit_read_op(instr, 0, R_S0, R_S4);
				self.em.mulhwu(R_S1, R_EAX, R_S0);
				self.em.mullw(R_EAX, R_EAX, R_S0);
				self.em.mr(R_EDX, R_S1);
				if need_flags != 0 {
					self.em.li32(R_S2, !(CF | OF));
					self.em.and(R_EFLAGS, R_EFLAGS, R_S2);
					self.em.cmpwi(R_EDX, 0);
					let no_ovf = self.em.beq_placeholder();
					self.em.ori(R_EFLAGS, R_EFLAGS, (CF | OF) as u16);
					self.em.patch_here(no_ovf);
				}
				false
			}
			Mnemonic::Imul => {
				if need_flags != 0 {
					self.materialize_flags_if_needed();
				}
				if instr.op_count() == 1 {
					self.emit_read_op(instr, 0, R_S0, R_S4);
					self.em.mulhw(R_S1, R_EAX, R_S0);
					self.em.mullw(R_EAX, R_EAX, R_S0);
					self.em.mr(R_EDX, R_S1);
					if need_flags != 0 {
						self.em.li32(R_S2, !(CF | OF));
						self.em.and(R_EFLAGS, R_EFLAGS, R_S2);
						self.em.srawi(R_S3, R_EAX, 31);
						self.em.cmpw(R_EDX, R_S3);
						let no_ovf = self.em.beq_placeholder();
						self.em.ori(R_EFLAGS, R_EFLAGS, (CF | OF) as u16);
						self.em.patch_here(no_ovf);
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
						self.em.li32(R_S4, !(CF | OF));
						self.em.and(R_EFLAGS, R_EFLAGS, R_S4);
						self.em.srawi(R_S5, R_S2, 31);
						self.em.cmpw(R_S3, R_S5);
						let no_ovf = self.em.beq_placeholder();
						self.em.ori(R_EFLAGS, R_EFLAGS, (CF | OF) as u16);
						self.em.patch_here(no_ovf);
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
					self.emit_linear_addr(instr, R_S7, R_S6);
					self.emit_read_op(instr, 1, R_S0, R_S4);
					if instr.op1_kind() == OpKind::Register {
						// Memory bit offset adds `((bit_idx as i32) >> 5) * 4`.
						self.em.srawi(R_S3, R_S0, 5);
						self.em.slwi(R_S3, R_S3, 2);
						self.em.add(R_S7, R_S7, R_S3);
					}
					self.em.andi_dot(R_S0, R_S0, 31);
					self.emit_load_mem(ip, R_S7, Width::B32, R_S1);
					if need_flags != 0 {
						self.em.srw(R_S2, R_S1, R_S0);
						self.em.rlwimi(R_EFLAGS, R_S2, 0, 31, 31);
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
						self.emit_store_mem(ip, R_S7, Width::B32, R_S1);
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
				self.em.li32(R_S0, !CF);
				self.em.and(R_EFLAGS, R_EFLAGS, R_S0);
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
				self.em.li32(R_S0, !DF);
				self.em.and(R_EFLAGS, R_EFLAGS, R_S0);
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
				self.em.li32(R_S0, !0x0003_0000);
				self.em.and(R_S0, R_EFLAGS, R_S0);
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
				let order = [R_EAX, R_ECX, R_EDX, R_EBX, R_ESP, R_EBP, R_ESI, R_EDI];
				for (i, &r) in order.iter().enumerate() {
					let off = -(((i + 1) * 4) as i16);
					self.em.addi(R_S0, R_ESP, off);
					self.emit_store_mem(ip, R_S0, Width::B32, r);
				}
				self.em.addi(R_ESP, R_ESP, -32);
				false
			}
			Mnemonic::Popad => {
				// Load into scratch regs first? Order EDI..EAX (skip ESP at
				// +12). Checking the top and bottom addresses first isn't
				// needed if we load into scratch regs or commit only after all
				// 7 loads succeed.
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
					self.em.addi(R_S7, R_ESP, off);
					self.emit_load_mem(ip, R_S7, Width::B32, dst);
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
				let is_true = self.emit_branch_cc_true(cc);
				self.em.li(R_S0, 0);
				let done = self.em.b_placeholder();
				self.em.patch_here(is_true);
				self.em.li(R_S0, 1);
				self.em.patch_here(done);
				self.emit_write_op(instr, 0, R_S0, R_S4, R_S5);
				false
			}
			_ if cmovcc_code(m).is_some() => {
				let cc = cmovcc_code(m).unwrap();
				// Materialize lazy flags BEFORE reading op1 into R_S0 so the
				// helper call cannot clobber R_S0.
				self.materialize_flags_if_needed();
				// x86 CMOVcc always reads its memory operand (can fault even if
				// false).
				self.emit_read_op(instr, 1, R_S0, R_S4);
				let is_true = self.emit_branch_cc_true(cc);
				let done = self.em.b_placeholder();
				self.em.patch_here(is_true);
				self.emit_write_reg(instr.op0_register(), R_S0);
				self.em.patch_here(done);
				false
			}

			// --- Control flow ---
			_ if jcc_code(m).is_some() => {
				let cc = jcc_code(m).unwrap();
				let target_eip = instr.near_branch32();
				let taken = self.emit_branch_cc_true(cc);
				self.emit_chain_exit(next_eip);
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
					self.emit_indirect_dispatch(R_S0);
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
				} else {
					self.emit_indirect_dispatch(R_S7);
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
				self.em.lwz(R_S7, R_ESP, 0);
				self.em.add_imm32(R_ESP, R_ESP, 4 + pop_imm);
				self.emit_indirect_dispatch(R_S7);
				true
			}

			// --- Scalar SSE / SSE2 on PPC hardware FPU + 128-bit moves/bitwise
			// ---
			Mnemonic::Movss => {
				if instr.op0_kind() == OpKind::Memory {
					self.emit_linear_addr(instr, R_S7, R_S4);
					self.em.lwz(R_S0, R_CPU, xmm_off(instr.op1_register()));
					self.emit_store_mem(ip, R_S7, Width::B32, R_S0);
				} else if instr.op1_kind() == OpKind::Memory {
					self.emit_linear_addr(instr, R_S7, R_S4);
					self.emit_load_mem(ip, R_S7, Width::B32, R_S0);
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
					self.emit_linear_addr(instr, R_S7, R_S4);
					let src = xmm_off(instr.op1_register());
					self.em.lwz(R_S0, R_CPU, src);
					self.em.lwz(R_S1, R_CPU, src + 4);
					self.emit_store_mem(ip, R_S7, Width::B32, R_S0);
					self.em.addi(R_S6, R_S7, 4);
					self.emit_store_mem(ip, R_S6, Width::B32, R_S1);
				} else if instr.op1_kind() == OpKind::Memory {
					self.emit_linear_addr(instr, R_S7, R_S4);
					self.emit_load_mem(ip, R_S7, Width::B32, R_S0);
					self.em.addi(R_S6, R_S7, 4);
					self.emit_load_mem(ip, R_S6, Width::B32, R_S1);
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
					self.emit_linear_addr(instr, R_S7, R_S4);
					let src = xmm_off(instr.op1_register());
					for lane in 0..4 {
						self.em.lwz(R_S0, R_CPU, src + lane * 4);
						if lane == 0 {
							self.emit_store_mem(ip, R_S7, Width::B32, R_S0);
						} else {
							self.em.addi(R_S6, R_S7, lane * 4);
							self.emit_store_mem(ip, R_S6, Width::B32, R_S0);
						}
					}
				} else if instr.op1_kind() == OpKind::Memory {
					self.emit_linear_addr(instr, R_S7, R_S4);
					// Load all 4 lanes before writing cpu.xmm so a mid-load
					// fault leaves the destination register unmodified.
					let regs = [R_S0, R_S1, R_S2, R_S3];
					for (lane, &r) in regs.iter().enumerate() {
						if lane == 0 {
							self.emit_load_mem(ip, R_S7, Width::B32, r);
						} else {
							self.em.addi(R_S6, R_S7, (lane * 4) as i16);
							self.emit_load_mem(ip, R_S6, Width::B32, r);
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
					self.emit_linear_addr(instr, R_S7, R_S4);
					let src = xmm_off(instr.op1_register());
					self.em.lwz(R_S0, R_CPU, src);
					self.em.lwz(R_S1, R_CPU, src + 4);
					self.emit_store_mem(ip, R_S7, Width::B32, R_S0);
					self.em.addi(R_S6, R_S7, 4);
					self.emit_store_mem(ip, R_S6, Width::B32, R_S1);
				} else {
					if instr.op1_kind() == OpKind::Memory {
						self.emit_linear_addr(instr, R_S7, R_S4);
						self.emit_load_mem(ip, R_S7, Width::B32, R_S0);
						self.em.addi(R_S6, R_S7, 4);
						self.emit_load_mem(ip, R_S6, Width::B32, R_S1);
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
					self.emit_linear_addr(instr, R_S7, R_S4);
					let regs = [R_S0, R_S1, R_S2, R_S3];
					for (lane, &r) in regs.iter().enumerate() {
						if lane == 0 {
							self.emit_load_mem(ip, R_S7, Width::B32, r);
						} else {
							self.em.addi(R_S6, R_S7, (lane * 4) as i16);
							self.emit_load_mem(ip, R_S6, Width::B32, r);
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
			self.emit_linear_addr(instr, R_S7, R_S4);
			self.emit_load_mem(instr.ip32(), R_S7, Width::B32, R_S0);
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
			self.emit_linear_addr(instr, R_S7, R_S4);
			self.emit_load_mem(instr.ip32(), R_S7, Width::B32, R_S0);
			self.em.addi(R_S6, R_S7, 4);
			self.emit_load_mem(instr.ip32(), R_S6, Width::B32, R_S1);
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
