// SPDX-License-Identifier: GPL-2.0-only

pub mod alu;
pub mod flags;
pub mod fpu;
mod ops;
pub mod simd;
#[cfg(test)]
mod tests;

use crate::{
	aot::{AOT_CACHE_LEN, AotCacheSlot},
	cpu::{
		alu::Width,
		flags::{INITIAL_EFLAGS, RESERVED1, TF, USER_WRITABLE_MASK},
		fpu::FpuState,
		simd::MXCSR_DEFAULT,
	},
	nt4::{
		BOP_UNSIMULATE, CONTEXT_CONTROL, CONTEXT_DEBUG_REGISTERS, CONTEXT_FLOATING_POINT,
		CONTEXT_INTEGER, CONTEXT_SEGMENTS, ContextWx86,
	},
};
use core::{
	ffi::c_void,
	ptr::null_mut,
	sync::atomic::{AtomicU32, Ordering},
};
use iced_x86::{Decoder, DecoderError, DecoderOptions, Instruction, MemorySize, OpKind, Register};

pub const REG_EAX: usize = 0;
pub const REG_ECX: usize = 1;
pub const REG_EDX: usize = 2;
pub const REG_EBX: usize = 3;
pub const REG_ESP: usize = 4;
pub const REG_EBP: usize = 5;
pub const REG_ESI: usize = 6;
pub const REG_EDI: usize = 7;

pub const INT_DIVIDE_ERROR: u32 = 0;
pub const INT_DEBUG: u32 = 1;
pub const INT_BREAKPOINT: u32 = 3;
pub const INT_OVERFLOW: u32 = 4;
pub const INT_BOUND: u32 = 5;
pub const INT_INVALID_OPCODE: u32 = 6;

pub const SEG_CS_DEFAULT: u16 = 0x1B;
pub const SEG_DS_DEFAULT: u16 = 0x23;
pub const SEG_FS_DEFAULT: u16 = 0x3B;

pub const SIM_OUTSIDE: u32 = 0;
pub const SIM_RUNNING: u32 = 1;
pub const SIM_PARKED: u32 = 2;

/// Guest virtual memory seam. Live NT4 PPC reads/writes the process address
/// space directly; Linux unit tests back it with a flat buffer.
pub trait Memory {
	fn read_u8(&self, addr: u32) -> u8;
	fn read_u16(&self, addr: u32) -> u16;
	fn read_u32(&self, addr: u32) -> u32;
	fn write_u8(&mut self, addr: u32, val: u8);
	fn write_u16(&mut self, addr: u32, val: u16);
	fn write_u32(&mut self, addr: u32, val: u32);

	fn read_u64(&self, addr: u32) -> u64 {
		u64::from(self.read_u32(addr)) | (u64::from(self.read_u32(addr.wrapping_add(4))) << 32)
	}

	fn write_u64(&mut self, addr: u32, val: u64) {
		self.write_u32(addr, val as u32);
		self.write_u32(addr.wrapping_add(4), (val >> 32) as u32);
	}

	fn read_u128(&self, addr: u32) -> u128 {
		u128::from(self.read_u64(addr)) | (u128::from(self.read_u64(addr.wrapping_add(8))) << 64)
	}

	fn write_u128(&mut self, addr: u32, val: u128) {
		self.write_u64(addr, val as u64);
		self.write_u64(addr.wrapping_add(8), (val >> 64) as u64);
	}

	fn read_bytes(&self, addr: u32, out: &mut [u8]) {
		for (i, slot) in out.iter_mut().enumerate() {
			*slot = self.read_u8(addr.wrapping_add(i as u32));
		}
	}

	fn write_bytes(&mut self, addr: u32, src: &[u8]) {
		for (i, &b) in src.iter().enumerate() {
			self.write_u8(addr.wrapping_add(i as u32), b);
		}
	}

	fn atomic_cmpxchg32(&mut self, addr: u32, expected: u32, new: u32) -> Result<u32, u32> {
		let cur = self.read_u32(addr);
		if cur == expected {
			self.write_u32(addr, new);
			Ok(cur)
		} else {
			Err(cur)
		}
	}

	fn atomic_cmpxchg64(&mut self, addr: u32, expected: u64, new: u64) -> Result<u64, u64> {
		let cur_lo = self.read_u32(addr);
		let cur_hi = self.read_u32(addr.wrapping_add(4));
		let cur = u64::from(cur_lo) | (u64::from(cur_hi) << 32);
		if cur == expected {
			self.write_u32(addr, new as u32);
			self.write_u32(addr.wrapping_add(4), (new >> 32) as u32);
			Ok(cur)
		} else {
			// x86 CMPXCHG8B still writes back on mismatch (COW/RO fault).
			self.write_u32(addr, cur_lo);
			self.write_u32(addr.wrapping_add(4), cur_hi);
			Err(cur)
		}
	}

	fn atomic_xadd32(&mut self, addr: u32, delta: u32) -> u32 {
		let cur = self.read_u32(addr);
		self.write_u32(addr, cur.wrapping_add(delta));
		cur
	}

	fn atomic_xchg32(&mut self, addr: u32, val: u32) -> u32 {
		let cur = self.read_u32(addr);
		self.write_u32(addr, val);
		cur
	}
}

/// Host callback seam for Wx86 BOPs, interrupts, and safe-point sync.
pub trait BopHost {
	fn dispatch_bop(&mut self, cpu: &mut CpuState, bop_addr: u32);
	fn raise_interrupt(&mut self, cpu: &mut CpuState, vector: u32, has_param: bool, param: u32);

	fn notify_safepoint(&mut self, _cpu: &CpuState) {}

	fn wait_safepoint_resume(&mut self, _cpu: &CpuState) {
		core::hint::spin_loop();
	}
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StepOutcome {
	Continue,
	Unsimulate,
}

const X87_CACHE_LEN: usize = 32;

#[derive(Clone, Copy)]
struct X87Entry {
	bytes: [u8; 8],
	instr: Instruction,
}

#[repr(C)]
pub struct CpuState {
	// Fixed cross-architecture ABI prefix shared with LLVM-compiled `.aot.dll`
	// modules (identical byte offsets on 64-bit Linux hosts and 32-bit NT4
	// PPC).
	pub regs: [u32; 8],
	pub eip: u32,
	pub eflags: u32,
	pub fs_base: u32,
	pub mxcsr: u32,
	pub xmm: [u128; 8],
	// Block AOT v3 accesses the prefix through FpuState directly. Keep
	// the start of the register file 16-byte aligned on both hosts.
	pub jit_scratch_f64: u64,
	pub tsc: u64,
	pub jit_x87_store: [u32; 3],
	pub cs: u16,
	pub ds: u16,
	pub es: u16,
	pub fs: u16,
	pub gs: u16,
	pub ss: u16,
	pub dr: [u32; 6], // dr0..dr3, dr6, dr7
	pub fpu: FpuState,
	pub jit_in_code: AtomicU32,
	pub sim_state: AtomicU32,
	pub suspend_req: AtomicU32,
	pub sync_lock: AtomicU32,
	pub parked_event: *mut c_void,
	pub resume_event: *mut c_void,
	pub aot_cache_gen: u32,
	pub aot_cache: [AotCacheSlot; AOT_CACHE_LEN],
	x87_cache: [Option<X87Entry>; X87_CACHE_LEN],
	// The cache emits the RET/INDR probes locally, so these offsets never
	// escape into a sidecar or change the shared prefix.
	pub(crate) fast_sc_ctx: *const c_void,
	pub(crate) return_generation: u32,
	pub(crate) returns: [crate::jit::ReturnSet; crate::jit::RETURN_SETS],
	pub(crate) indirects: [[u32; 2]; crate::jit::INDIRECT_SLOTS],
	#[cfg(feature = "hw-profile")]
	pub(crate) edge_ctr: i32,
}

impl CpuState {
	#[must_use]
	pub const fn new(initial_sp: u32, fs_base: u32) -> Self {
		Self {
			regs: [0, 0, 0, 0, initial_sp, 0, 0, 0],
			eip: 0,
			eflags: INITIAL_EFLAGS,
			cs: SEG_CS_DEFAULT,
			ds: SEG_DS_DEFAULT,
			es: SEG_DS_DEFAULT,
			fs: SEG_FS_DEFAULT,
			gs: 0,
			ss: SEG_DS_DEFAULT,
			fs_base,
			dr: [0; 6],
			fpu: FpuState::new(),
			xmm: [0; 8],
			mxcsr: MXCSR_DEFAULT,
			tsc: 0,
			jit_scratch_f64: 0,
			jit_x87_store: [0; 3],
			jit_in_code: AtomicU32::new(0),
			sim_state: AtomicU32::new(SIM_OUTSIDE),
			suspend_req: AtomicU32::new(0),
			sync_lock: AtomicU32::new(0),
			parked_event: null_mut(),
			resume_event: null_mut(),
			aot_cache_gen: 0,
			aot_cache: [AotCacheSlot::EMPTY; AOT_CACHE_LEN],
			x87_cache: [None; X87_CACHE_LEN],
			fast_sc_ctx: null_mut(),
			return_generation: 0,
			returns: crate::jit::EMPTY_RETURNS,
			indirects: crate::jit::EMPTY_INDIRECTS,
			#[cfg(feature = "hw-profile")]
			edge_ctr: crate::jit::EDGE_SAMPLE_PERIOD as i32,
		}
	}

	#[inline]
	#[must_use]
	pub fn get_eflags(&self) -> u32 {
		self.eflags | RESERVED1
	}

	#[inline]
	pub fn set_eflags(&mut self, val: u32) {
		self.eflags = (self.eflags & !USER_WRITABLE_MASK) | (val & USER_WRITABLE_MASK) | RESERVED1;
	}

	pub fn save_context(&self, ctx: &mut ContextWx86) {
		let flags = ctx.context_flags;
		if (flags & CONTEXT_CONTROL) == CONTEXT_CONTROL {
			ctx.ebp = self.regs[REG_EBP];
			ctx.eip = self.eip;
			ctx.seg_cs = u32::from(self.cs);
			ctx.eflags = self.get_eflags();
			ctx.esp = self.regs[REG_ESP];
			ctx.seg_ss = u32::from(self.ss);
		}
		if (flags & CONTEXT_INTEGER) == CONTEXT_INTEGER {
			ctx.edi = self.regs[REG_EDI];
			ctx.esi = self.regs[REG_ESI];
			ctx.ebx = self.regs[REG_EBX];
			ctx.edx = self.regs[REG_EDX];
			ctx.ecx = self.regs[REG_ECX];
			ctx.eax = self.regs[REG_EAX];
		}
		if (flags & CONTEXT_SEGMENTS) == CONTEXT_SEGMENTS {
			ctx.seg_gs = u32::from(self.gs);
			ctx.seg_fs = u32::from(self.fs);
			ctx.seg_es = u32::from(self.es);
			ctx.seg_ds = u32::from(self.ds);
		}
		if (flags & CONTEXT_FLOATING_POINT) == CONTEXT_FLOATING_POINT {
			ctx.float_save = self.fpu.to_floating_save_area();
		}
		if (flags & CONTEXT_DEBUG_REGISTERS) == CONTEXT_DEBUG_REGISTERS {
			ctx.dr0 = self.dr[0];
			ctx.dr1 = self.dr[1];
			ctx.dr2 = self.dr[2];
			ctx.dr3 = self.dr[3];
			ctx.dr6 = self.dr[4];
			ctx.dr7 = self.dr[5];
		}
	}

	pub fn load_context(&mut self, ctx: &ContextWx86) {
		let flags = ctx.context_flags;
		if (flags & CONTEXT_CONTROL) == CONTEXT_CONTROL {
			self.regs[REG_EBP] = ctx.ebp;
			self.eip = ctx.eip;
			self.cs = ctx.seg_cs as u16;
			self.set_eflags(ctx.eflags);
			self.regs[REG_ESP] = ctx.esp;
			self.ss = ctx.seg_ss as u16;
		}
		if (flags & CONTEXT_INTEGER) == CONTEXT_INTEGER {
			self.regs[REG_EDI] = ctx.edi;
			self.regs[REG_ESI] = ctx.esi;
			self.regs[REG_EBX] = ctx.ebx;
			self.regs[REG_EDX] = ctx.edx;
			self.regs[REG_ECX] = ctx.ecx;
			self.regs[REG_EAX] = ctx.eax;
		}
		if (flags & CONTEXT_SEGMENTS) == CONTEXT_SEGMENTS {
			self.gs = ctx.seg_gs as u16;
			self.fs = ctx.seg_fs as u16;
			self.es = ctx.seg_es as u16;
			self.ds = ctx.seg_ds as u16;
		}
		if (flags & CONTEXT_FLOATING_POINT) == CONTEXT_FLOATING_POINT {
			self.fpu.load_floating_save_area(&ctx.float_save);
		}
		if (flags & CONTEXT_DEBUG_REGISTERS) == CONTEXT_DEBUG_REGISTERS {
			self.dr[0] = ctx.dr0;
			self.dr[1] = ctx.dr1;
			self.dr[2] = ctx.dr2;
			self.dr[3] = ctx.dr3;
			self.dr[4] = ctx.dr6;
			self.dr[5] = ctx.dr7;
		}
	}

	/// Dekker-ordered transition into interpreter execution; parks if a
	/// cross-thread suspend/terminate handshake is active.
	#[inline]
	pub fn enter_running<H: BopHost>(&self, host: &mut H) {
		loop {
			self.sim_state.store(SIM_RUNNING, Ordering::SeqCst);
			if self.suspend_req.load(Ordering::SeqCst) == 0 {
				return;
			}
			self.park_at_safepoint(host);
		}
	}

	/// Leaves interpreter execution so suspenders observe a consistent state
	/// immediately (for BOP escapes, interrupts, SEH rollback, or unsimulate).
	#[inline]
	pub fn leave_running<H: BopHost>(&self, host: &mut H) {
		self.sim_state.store(SIM_OUTSIDE, Ordering::SeqCst);
		if self.suspend_req.load(Ordering::SeqCst) != 0 {
			host.notify_safepoint(self);
		}
	}

	#[cold]
	pub(crate) fn park_at_safepoint<H: BopHost>(&self, host: &mut H) {
		self.sim_state.store(SIM_PARKED, Ordering::SeqCst);
		host.notify_safepoint(self);
		while self.suspend_req.load(Ordering::SeqCst) != 0 {
			host.wait_safepoint_resume(self);
		}
	}

	/// Runs until a BOP `0xFE` unsimulate instruction returns control to
	/// `WX86.DLL`.
	pub fn run<M: Memory, H: BopHost>(&mut self, mem: &mut M, host: &mut H) {
		self.enter_running(host);
		loop {
			if self.suspend_req.load(Ordering::Relaxed) != 0 {
				self.park_at_safepoint(host);
				self.enter_running(host);
			}
			if self.step(mem, host) == StepOutcome::Unsimulate {
				self.leave_running(host);
				return;
			}
		}
	}

	/// VC6 emits runs such as FLD, FCOMP, FNSTSW. Keep these in the exact
	/// interpreter without attempting a new JIT block between instructions.
	/// Single stepping and fault retries use `step` directly.
	pub fn step_fallback<M: Memory, H: BopHost>(
		&mut self,
		mem: &mut M,
		host: &mut H,
	) -> StepOutcome {
		let mut ran = false;
		for _ in 0..8 {
			let ip = self.eip;
			if (self.eflags & TF) != 0
				|| (ip & 0xFFF) > 4096 - 8
				|| (ran && self.suspend_req.load(Ordering::Relaxed) != 0)
			{
				break;
			}
			let first = mem.read_u8(ip);
			if !matches!(first, 0x9B | 0xD8..=0xDF) {
				break;
			}
			// Unprefixed x87 fits in eight bytes. Validate the entire window
			// on reuse so code changes don't require another invalidation path.
			let mut bytes = [0; 8];
			bytes[0] = first;
			mem.read_bytes(ip + 1, &mut bytes[1..]);
			let slot = &mut self.x87_cache[((ip ^ (ip >> 7)) as usize) & (X87_CACHE_LEN - 1)];
			let instr = match slot {
				Some(entry) if entry.instr.ip32() == ip && entry.bytes == bytes => entry.instr,
				_ => {
					let instr =
						Decoder::with_ip(32, &bytes, u64::from(ip), DecoderOptions::NONE).decode();
					if instr.is_invalid() {
						break;
					}
					*slot = Some(X87Entry { bytes, instr });
					instr
				}
			};
			// Match step's clock even when the memory operand faults.
			self.tsc = self.tsc.wrapping_add(1);
			if !self.exec_x87(&instr, mem) {
				self.tsc = self.tsc.wrapping_sub(1);
				break;
			}
			ran = true;
		}
		if ran {
			StepOutcome::Continue
		} else {
			self.step(mem, host)
		}
	}

	/// Decodes and executes a single x86 instruction at `self.eip`.
	/// Keeps `self.eip` at the start of the instruction until memory accesses
	/// succeed so hardware faults report the exact faulting `EIP` to SEH.
	pub fn step<M: Memory, H: BopHost>(&mut self, mem: &mut M, host: &mut H) -> StepOutcome {
		let start_eip = self.eip;
		self.tsc = self.tsc.wrapping_add(1);

		// Wx86 BOP escape (`0xC4 0xC4` or any illegal LES `(b1 & 0xC7) ==
		// 0xC4`). Checked before iced-x86 since LES with mod=11 is
		// intentionally illegal x86.
		let b0 = mem.read_u8(start_eip);
		if b0 == 0xC4 {
			let b1 = mem.read_u8(start_eip.wrapping_add(1));
			if (b1 & 0xC7) == 0xC4 {
				let bop_num = mem.read_u8(start_eip.wrapping_add(2));
				// WX86.DLL expects EIP advanced past the 8-byte BOPINSTR before
				// dispatch.
				self.eip = start_eip.wrapping_add(8);
				if bop_num == BOP_UNSIMULATE {
					return StepOutcome::Unsimulate;
				}
				self.leave_running(host);
				host.dispatch_bop(self, start_eip);
				self.enter_running(host);
				return StepOutcome::Continue;
			}
		}

		// Read only up to the end of the current 4 KiB page first so decoding
		// near the end of a mapped page never touches an unmapped neighbor
		// page.
		let mut buf = [0u8; 15];
		buf[0] = b0;
		let page_rem = (4096 - (start_eip as usize & 0xFFF)).min(15);
		for (i, slot) in buf[1..page_rem].iter_mut().enumerate() {
			*slot = mem.read_u8(start_eip.wrapping_add((i + 1) as u32));
		}

		let mut instr = Instruction::default();
		let mut decoder = Decoder::with_ip(
			32,
			&buf[..page_rem],
			u64::from(start_eip),
			DecoderOptions::NONE,
		);
		decoder.decode_out(&mut instr);
		if decoder.last_error() == DecoderError::NoMoreBytes && page_rem < 15 {
			for (i, slot) in buf[page_rem..15].iter_mut().enumerate() {
				*slot = mem.read_u8(start_eip.wrapping_add((page_rem + i) as u32));
			}
			decoder = Decoder::with_ip(32, &buf, u64::from(start_eip), DecoderOptions::NONE);
			decoder.decode_out(&mut instr);
		}

		if instr.is_invalid() {
			self.leave_running(host);
			host.raise_interrupt(self, INT_INVALID_OPCODE, false, 0);
			self.enter_running(host);
			return StepOutcome::Continue;
		}

		let trap_before = (self.eflags & TF) != 0;
		let outcome = self.exec(&instr, mem, host);
		if trap_before && outcome == StepOutcome::Continue {
			self.leave_running(host);
			host.raise_interrupt(self, INT_DEBUG, false, 0);
			self.enter_running(host);
		}
		outcome
	}

	#[inline]
	pub(crate) fn seg_base(&self, seg: Register) -> u32 {
		if seg == Register::FS { self.fs_base } else { 0 }
	}

	#[inline]
	pub(crate) fn read_reg(&self, reg: Register) -> u32 {
		match reg {
			Register::AL => self.regs[REG_EAX] & 0xFF,
			Register::CL => self.regs[REG_ECX] & 0xFF,
			Register::DL => self.regs[REG_EDX] & 0xFF,
			Register::BL => self.regs[REG_EBX] & 0xFF,
			Register::AH => (self.regs[REG_EAX] >> 8) & 0xFF,
			Register::CH => (self.regs[REG_ECX] >> 8) & 0xFF,
			Register::DH => (self.regs[REG_EDX] >> 8) & 0xFF,
			Register::BH => (self.regs[REG_EBX] >> 8) & 0xFF,
			Register::AX => self.regs[REG_EAX] & 0xFFFF,
			Register::CX => self.regs[REG_ECX] & 0xFFFF,
			Register::DX => self.regs[REG_EDX] & 0xFFFF,
			Register::BX => self.regs[REG_EBX] & 0xFFFF,
			Register::SP => self.regs[REG_ESP] & 0xFFFF,
			Register::BP => self.regs[REG_EBP] & 0xFFFF,
			Register::SI => self.regs[REG_ESI] & 0xFFFF,
			Register::DI => self.regs[REG_EDI] & 0xFFFF,
			Register::EAX => self.regs[REG_EAX],
			Register::ECX => self.regs[REG_ECX],
			Register::EDX => self.regs[REG_EDX],
			Register::EBX => self.regs[REG_EBX],
			Register::ESP => self.regs[REG_ESP],
			Register::EBP => self.regs[REG_EBP],
			Register::ESI => self.regs[REG_ESI],
			Register::EDI => self.regs[REG_EDI],
			Register::CS => u32::from(self.cs),
			Register::DS => u32::from(self.ds),
			Register::ES => u32::from(self.es),
			Register::FS => u32::from(self.fs),
			Register::GS => u32::from(self.gs),
			Register::SS => u32::from(self.ss),
			Register::None => 0,
			_ => 0,
		}
	}

	#[inline]
	pub(crate) fn write_reg(&mut self, reg: Register, val: u32) {
		match reg {
			Register::AL => self.regs[REG_EAX] = (self.regs[REG_EAX] & !0xFF) | (val & 0xFF),
			Register::CL => self.regs[REG_ECX] = (self.regs[REG_ECX] & !0xFF) | (val & 0xFF),
			Register::DL => self.regs[REG_EDX] = (self.regs[REG_EDX] & !0xFF) | (val & 0xFF),
			Register::BL => self.regs[REG_EBX] = (self.regs[REG_EBX] & !0xFF) | (val & 0xFF),
			Register::AH => {
				self.regs[REG_EAX] = (self.regs[REG_EAX] & !0xFF00) | ((val & 0xFF) << 8);
			}
			Register::CH => {
				self.regs[REG_ECX] = (self.regs[REG_ECX] & !0xFF00) | ((val & 0xFF) << 8);
			}
			Register::DH => {
				self.regs[REG_EDX] = (self.regs[REG_EDX] & !0xFF00) | ((val & 0xFF) << 8);
			}
			Register::BH => {
				self.regs[REG_EBX] = (self.regs[REG_EBX] & !0xFF00) | ((val & 0xFF) << 8);
			}
			Register::AX => self.regs[REG_EAX] = (self.regs[REG_EAX] & !0xFFFF) | (val & 0xFFFF),
			Register::CX => self.regs[REG_ECX] = (self.regs[REG_ECX] & !0xFFFF) | (val & 0xFFFF),
			Register::DX => self.regs[REG_EDX] = (self.regs[REG_EDX] & !0xFFFF) | (val & 0xFFFF),
			Register::BX => self.regs[REG_EBX] = (self.regs[REG_EBX] & !0xFFFF) | (val & 0xFFFF),
			Register::SP => self.regs[REG_ESP] = (self.regs[REG_ESP] & !0xFFFF) | (val & 0xFFFF),
			Register::BP => self.regs[REG_EBP] = (self.regs[REG_EBP] & !0xFFFF) | (val & 0xFFFF),
			Register::SI => self.regs[REG_ESI] = (self.regs[REG_ESI] & !0xFFFF) | (val & 0xFFFF),
			Register::DI => self.regs[REG_EDI] = (self.regs[REG_EDI] & !0xFFFF) | (val & 0xFFFF),
			Register::EAX => self.regs[REG_EAX] = val,
			Register::ECX => self.regs[REG_ECX] = val,
			Register::EDX => self.regs[REG_EDX] = val,
			Register::EBX => self.regs[REG_EBX] = val,
			Register::ESP => self.regs[REG_ESP] = val,
			Register::EBP => self.regs[REG_EBP] = val,
			Register::ESI => self.regs[REG_ESI] = val,
			Register::EDI => self.regs[REG_EDI] = val,
			Register::CS => self.cs = val as u16,
			Register::DS => self.ds = val as u16,
			Register::ES => self.es = val as u16,
			Register::FS => self.fs = val as u16,
			Register::GS => self.gs = val as u16,
			Register::SS => self.ss = val as u16,
			_ => {}
		}
	}

	#[inline]
	pub(crate) fn reg_width(reg: Register) -> Width {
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
			| Register::DI
			| Register::CS
			| Register::DS
			| Register::ES
			| Register::FS
			| Register::GS
			| Register::SS => Width::B16,
			_ => Width::B32,
		}
	}

	#[inline]
	pub(crate) fn mem_width(size: MemorySize) -> Width {
		match size {
			MemorySize::UInt8 | MemorySize::Int8 => Width::B8,
			MemorySize::UInt16 | MemorySize::Int16 => Width::B16,
			_ => Width::B32,
		}
	}

	/// Raw effective address (without segment base), used by `LEA` and
	/// linear-address helpers.
	#[inline]
	pub(crate) fn effective_addr(&self, instr: &Instruction) -> u32 {
		let base = instr.memory_base();
		let index = instr.memory_index();
		let scale = instr.memory_index_scale();
		let disp = instr.memory_displacement32();
		let ea = self
			.read_reg(base)
			.wrapping_add(self.read_reg(index).wrapping_mul(scale))
			.wrapping_add(disp);
		if instr.memory_displ_size() == 2
			|| matches!(
				base,
				Register::BX | Register::BP | Register::SI | Register::DI
			)
			|| matches!(index, Register::SI | Register::DI)
		{
			ea & 0xFFFF
		} else {
			ea
		}
	}

	#[inline]
	pub(crate) fn linear_addr(&self, instr: &Instruction) -> u32 {
		self.seg_base(instr.memory_segment())
			.wrapping_add(self.effective_addr(instr))
	}

	#[inline]
	pub(crate) fn read_mem<M: Memory>(&self, mem: &M, addr: u32, w: Width) -> u32 {
		match w {
			Width::B8 => u32::from(mem.read_u8(addr)),
			Width::B16 => u32::from(mem.read_u16(addr)),
			Width::B32 => mem.read_u32(addr),
		}
	}

	#[inline]
	pub(crate) fn write_mem<M: Memory>(&self, mem: &mut M, addr: u32, w: Width, val: u32) {
		match w {
			Width::B8 => mem.write_u8(addr, val as u8),
			Width::B16 => mem.write_u16(addr, val as u16),
			Width::B32 => mem.write_u32(addr, val),
		}
	}

	#[inline]
	pub(crate) fn op_width(&self, instr: &Instruction, idx: u32) -> Width {
		match instr.op_kind(idx) {
			OpKind::Register => Self::reg_width(instr.op_register(idx)),
			OpKind::Memory => Self::mem_width(instr.memory_size()),
			OpKind::Immediate8 => Width::B8,
			OpKind::Immediate16 | OpKind::Immediate8to16 => Width::B16,
			_ => Width::B32,
		}
	}

	#[inline]
	pub(crate) fn read_op<M: Memory>(&self, instr: &Instruction, idx: u32, mem: &M) -> u32 {
		match instr.op_kind(idx) {
			OpKind::Register => self.read_reg(instr.op_register(idx)),
			OpKind::Memory => {
				let addr = self.linear_addr(instr);
				self.read_mem(mem, addr, Self::mem_width(instr.memory_size()))
			}
			OpKind::Immediate8 => u32::from(instr.immediate8()),
			OpKind::Immediate8_2nd => u32::from(instr.immediate8_2nd()),
			OpKind::Immediate16 => u32::from(instr.immediate16()),
			OpKind::Immediate32 => instr.immediate32(),
			OpKind::Immediate8to16 => instr.immediate8to16() as u16 as u32,
			OpKind::Immediate8to32 => instr.immediate8to32() as u32,
			_ => instr.immediate(idx) as u32,
		}
	}

	#[inline]
	pub(crate) fn write_op<M: Memory>(
		&mut self,
		instr: &Instruction,
		idx: u32,
		val: u32,
		mem: &mut M,
	) {
		match instr.op_kind(idx) {
			OpKind::Register => self.write_reg(instr.op_register(idx), val),
			OpKind::Memory => {
				let addr = self.linear_addr(instr);
				self.write_mem(mem, addr, Self::mem_width(instr.memory_size()), val);
			}
			_ => {}
		}
	}

	#[inline]
	pub(crate) fn push32<M: Memory>(&mut self, mem: &mut M, val: u32) {
		let sp = self.regs[REG_ESP].wrapping_sub(4);
		mem.write_u32(sp, val);
		self.regs[REG_ESP] = sp;
	}

	#[inline]
	pub(crate) fn push16<M: Memory>(&mut self, mem: &mut M, val: u16) {
		let sp = self.regs[REG_ESP].wrapping_sub(2);
		mem.write_u16(sp, val);
		self.regs[REG_ESP] = sp;
	}

	#[inline]
	pub(crate) fn pop32<M: Memory>(&mut self, mem: &M) -> u32 {
		let sp = self.regs[REG_ESP];
		let val = mem.read_u32(sp);
		self.regs[REG_ESP] = sp.wrapping_add(4);
		val
	}

	#[inline]
	pub(crate) fn pop16<M: Memory>(&mut self, mem: &M) -> u16 {
		let sp = self.regs[REG_ESP];
		let val = mem.read_u16(sp);
		self.regs[REG_ESP] = sp.wrapping_add(2);
		val
	}
}
