// SPDX-License-Identifier: GPL-2.0-only

mod comparisons;
mod dispatch;
mod fast_paths;
mod lazy;
mod scalar;
mod transfers;
mod walk;
mod x87;

use crate::{
	cpu::{BopHost, CpuState, Memory, REG_EAX, REG_ESP, StepOutcome, flags::TF},
	jit::{
		BLOCK_BUDGET, ContextPpc, DISPATCH_TABLE_LEN, DispatchEntry, EXIT_BOP, EXIT_CHAIN,
		EXIT_INTERPRET, EXIT_UNSIMULATE, JitExit, JitHelpers, OFF_EFLAGS, OFF_FS_BASE, OFF_MXCSR,
		OFF_REGS, OFF_SCRATCH_F64, OFF_XMM,
		cache::JitCache,
		compile::{BlockTarget, CompileOutcome, CompiledBlockBuf, compile_block, compile_for},
		materialize_flags,
		ppc::{
			R_BUDGET, R_CPU, R_DISPATCH, R_EFLAGS, R_EXIT, R_FSBASE, R_LAZY_LHS, R_LAZY_OP,
			R_LAZY_RES, R_LAZY_RHS, x86_gpr,
		},
		rollback_from_ppc_context, rollback_from_ppc_context_with_helper,
	},
};

const CODE_BASE: u32 = 0x1000;
const STACK_TOP: u32 = 0x4000;
const TEB_ADDR: u32 = 0x5000;
const MEM_SIZE: usize = 0x8000;

const VM_CODE_VA: u32 = 0x7000_0000;
const VM_CPU_VA: u32 = 0x7800_0000;
const VM_DISPATCH_VA: u32 = 0x7900_0000;
const VM_EXIT_VA: u32 = 0x7A00_0000;
const VM_HELPER_MAT_FLAGS_VA: u32 = 0x7B00_0000;
const VM_X87_VA: u32 = 0x7C00_0000;
const VM_CMPXCHG64_VA: u32 = 0x7D00_0000;
const VM_CMPXCHG64_END: u32 = 0x7D00_0100;
const VM_SYSCALL_VA: u32 = 0x7E00_0000;
const VM_SYSCALL_END: u32 = 0x7E00_0100;
#[cfg(feature = "hw-profile")]
const VM_EDGE_HELPER_VA: u32 = 0x7E40_0000;
const VM_DIV64_VA: u32 = 0x7E80_0000;
const VM_CARRY_STUB_VA: u32 = 0x7EC0_0000;
const VM_LEAF_VA: u32 = 0x7F00_0000;
const VM_FAST_HEAP_VA: u32 = 0x7F80_0000;

struct TestMem {
	ram: Vec<u8>,
}

impl TestMem {
	fn new() -> Self {
		Self {
			ram: vec![0u8; MEM_SIZE],
		}
	}

	fn load(&mut self, addr: u32, bytes: &[u8]) {
		let s = addr as usize;
		self.ram[s..s + bytes.len()].copy_from_slice(bytes);
	}
}

impl Memory for TestMem {
	fn read_u8(&self, addr: u32) -> u8 {
		self.ram[addr as usize]
	}
	fn read_u16(&self, addr: u32) -> u16 {
		let a = addr as usize;
		u16::from_le_bytes([self.ram[a], self.ram[a + 1]])
	}
	fn read_u32(&self, addr: u32) -> u32 {
		let a = addr as usize;
		u32::from_le_bytes([
			self.ram[a],
			self.ram[a + 1],
			self.ram[a + 2],
			self.ram[a + 3],
		])
	}
	fn write_u8(&mut self, addr: u32, val: u8) {
		self.ram[addr as usize] = val;
	}
	fn write_u16(&mut self, addr: u32, val: u16) {
		let a = addr as usize;
		self.ram[a..a + 2].copy_from_slice(&val.to_le_bytes());
	}
	fn write_u32(&mut self, addr: u32, val: u32) {
		let a = addr as usize;
		self.ram[a..a + 4].copy_from_slice(&val.to_le_bytes());
	}
}

#[derive(Default, PartialEq, Eq, Debug)]
struct MockHost {
	bops: Vec<(u32, u32)>,
	interrupts: Vec<(u32, u32)>,
}

impl BopHost for MockHost {
	fn dispatch_bop(&mut self, cpu: &mut CpuState, bop_addr: u32) {
		self.bops.push((bop_addr, cpu.eip));
		cpu.regs[REG_EAX] = 0xCAFE_BABE;
	}

	fn raise_interrupt(&mut self, cpu: &mut CpuState, vector: u32, _has_param: bool, _param: u32) {
		self.interrupts.push((vector, cpu.eip));
	}
}

/// Minimal 32-bit little-endian PowerPC VM executing only the instructions our
/// JIT emits, so Linux `cargo nextest` verifies real PPCLE machine code
/// lockstep against the Tier 0 interpreter.
#[derive(Default)]
struct PpcVm {
	gpr: [u32; 32],
	fpr: [f64; 32],
	cr: u32,
	lr: u32,
	ctr: u32,
	carry: bool,
	read_only: Option<u32>,
	pc: u32,
	insns_executed: u64,
	mat_flags_calls: u32,
	x87_calls: u32,
	cmpxchg64_calls: u32,
	div64_calls: u32,
	syscalls: Vec<(u32, Vec<u32>)>,
	syscall_ret: u32,
	syscall_flush_bail: bool,
	heap_calls: Vec<(u32, u32, u32, u32, [u32; 5])>,
	heap_ret: u32,
	heap_flush_bail: bool,
	heap_exc_bail: bool,
	tick_low: u32,
	tick_mult: u32,
	leaf_code: Vec<u32>,
	carry_code: Vec<u32>,
}

enum VmStop {
	Exit(JitExit),
	Fault { iar: u32 },
}

impl PpcVm {
	fn set_cr0_signed(&mut self, a: i32, b: i32) {
		self.set_cr(0, a.cmp(&b));
	}

	fn set_cr(&mut self, field: usize, order: core::cmp::Ordering) {
		let bits = match order {
			core::cmp::Ordering::Less => 0b1000,
			core::cmp::Ordering::Greater => 0b0100,
			core::cmp::Ordering::Equal => 0b0010,
		};
		let shift = (7 - field) * 4;
		self.cr = (self.cr & !(0xf << shift)) | (bits << shift);
	}

	fn set_cr_fp(&mut self, bf: u8, a: f64, b: f64) {
		let bits = if a.is_nan() || b.is_nan() {
			0b0001
		} else if a < b {
			0b1000
		} else if a > b {
			0b0100
		} else {
			0b0010
		};
		let shift = (7 - u32::from(bf)) * 4;
		self.cr = (self.cr & !(0xF << shift)) | (bits << shift);
	}

	fn read_mem_u8<M: Memory>(
		&self,
		mem: &M,
		cpu: &CpuState,
		dispatch: &[DispatchEntry],
		addr: u32,
	) -> Option<u8> {
		if (0x000F_0000..0x5000_0000).contains(&addr) {
			None
		} else if addr >= VM_CPU_VA {
			let word = self.read_mem_u32(mem, cpu, dispatch, addr & !3)?;
			Some((word >> ((addr & 3) * 8)) as u8)
		} else {
			Some(mem.read_u8(addr))
		}
	}

	fn read_mem_u16<M: Memory>(
		&self,
		mem: &M,
		cpu: &CpuState,
		dispatch: &[DispatchEntry],
		addr: u32,
	) -> Option<u16> {
		if addr >= VM_CPU_VA {
			let word = self.read_mem_u32(mem, cpu, dispatch, addr & !3)?;
			return Some((word >> ((addr & 2) * 8)) as u16);
		}
		if (0x000F_0000..0x5000_0000).contains(&addr) {
			None
		} else {
			Some(mem.read_u16(addr))
		}
	}

	fn read_mem_u32<M: Memory>(
		&self,
		mem: &M,
		cpu: &CpuState,
		dispatch: &[DispatchEntry],
		addr: u32,
	) -> Option<u32> {
		if addr == 0xFFFF_E000 {
			return Some(self.tick_low);
		}
		if addr == 0xFFFF_E004 {
			return Some(self.tick_mult);
		}
		if (VM_CPU_VA..VM_CPU_VA + 0x8000).contains(&addr) {
			let off = (addr - VM_CPU_VA) as i16;
			return Some(read_cpu_u32(cpu, off));
		}
		if (VM_DISPATCH_VA..VM_DISPATCH_VA + (DISPATCH_TABLE_LEN as u32) * 8).contains(&addr) {
			let rel = (addr - VM_DISPATCH_VA) as usize;
			let entry = dispatch[rel / 8];
			return Some(if (rel & 4) == 0 {
				entry.x86_eip
			} else {
				entry.ppc_entry
			});
		}
		if (0x000F_0000..0x5000_0000).contains(&addr) {
			None
		} else {
			Some(mem.read_u32(addr))
		}
	}

	fn write_mem_u8<M: Memory>(&self, mem: &mut M, cpu: &mut CpuState, addr: u32, val: u8) -> bool {
		if addr >= VM_CPU_VA {
			let old = read_cpu_u32(cpu, ((addr - VM_CPU_VA) & !3) as i16);
			let shift = (addr & 3) * 8;
			let new = (old & !(u32::from(u8::MAX) << shift)) | (u32::from(val) << shift);
			return self.write_mem_u32(mem, cpu, addr & !3, new);
		}
		if (0x000F_0000..0x5000_0000).contains(&addr) {
			false
		} else {
			mem.write_u8(addr, val);
			true
		}
	}

	fn write_mem_u16<M: Memory>(
		&self,
		mem: &mut M,
		cpu: &mut CpuState,
		addr: u32,
		val: u16,
	) -> bool {
		if addr >= VM_CPU_VA {
			let old = read_cpu_u32(cpu, ((addr - VM_CPU_VA) & !3) as i16);
			let shift = (addr & 3) * 8;
			let new = (old & !(u32::from(u16::MAX) << shift)) | (u32::from(val) << shift);
			return self.write_mem_u32(mem, cpu, addr & !3, new);
		}
		if (0x000F_0000..0x5000_0000).contains(&addr) {
			false
		} else {
			mem.write_u16(addr, val);
			true
		}
	}

	fn write_mem_u32<M: Memory>(
		&self,
		mem: &mut M,
		cpu: &mut CpuState,
		addr: u32,
		val: u32,
	) -> bool {
		if self.read_only == Some(addr) {
			return false;
		}
		if (VM_CPU_VA..VM_CPU_VA + 0x8000).contains(&addr) {
			let off = (addr - VM_CPU_VA) as i16;
			write_cpu_u32(cpu, off, val);
			return true;
		}
		if (0x000F_0000..0x5000_0000).contains(&addr) {
			false
		} else {
			mem.write_u32(addr, val);
			true
		}
	}

	fn run<M: Memory>(
		&mut self,
		entry_pc: u32,
		cpu: &mut CpuState,
		mem: &mut M,
		code: &[u32],
		dispatch: &[DispatchEntry],
	) -> VmStop {
		for i in 0..8 {
			self.gpr[x86_gpr(i) as usize] = cpu.regs[i];
		}
		self.gpr[R_CPU as usize] = VM_CPU_VA;
		self.gpr[R_EFLAGS as usize] = cpu.eflags;
		self.gpr[R_FSBASE as usize] = cpu.fs_base;
		self.gpr[R_LAZY_OP as usize] = 0;
		self.gpr[R_LAZY_LHS as usize] = 0;
		self.gpr[R_LAZY_RHS as usize] = 0;
		self.gpr[R_LAZY_RES as usize] = 0;
		self.gpr[R_BUDGET as usize] = BLOCK_BUDGET;
		self.gpr[R_DISPATCH as usize] = VM_DISPATCH_VA;
		self.gpr[R_EXIT as usize] = VM_EXIT_VA;
		self.lr = VM_EXIT_VA;
		self.pc = entry_pc;

		loop {
			if self.pc == VM_EXIT_VA {
				for i in 0..8 {
					cpu.regs[i] = self.gpr[x86_gpr(i) as usize];
				}
				cpu.eflags = materialize_flags(
					self.gpr[R_EFLAGS as usize],
					self.gpr[R_LAZY_OP as usize],
					self.gpr[R_LAZY_LHS as usize],
					self.gpr[R_LAZY_RHS as usize],
					self.gpr[R_LAZY_RES as usize],
				);
				cpu.eip = self.gpr[3];
				return VmStop::Exit(JitExit {
					next_eip: self.gpr[3],
					reason: self.gpr[4],
					payload: self.gpr[5],
				});
			}
			if self.pc == VM_CMPXCHG64_VA {
				self.cmpxchg64_calls += 1;
				let addr = self.gpr[3];
				let exp_lo = self.gpr[4];
				let exp_hi = self.gpr[5];
				let des_lo = self.gpr[6];
				let des_hi = self.gpr[7];
				let Some(obs_lo) = self.read_mem_u32(mem, cpu, dispatch, addr) else {
					return VmStop::Fault {
						iar: VM_CMPXCHG64_VA + 0x14,
					};
				};
				let Some(obs_hi) = self.read_mem_u32(mem, cpu, dispatch, addr.wrapping_add(4))
				else {
					return VmStop::Fault {
						iar: VM_CMPXCHG64_VA + 0x18,
					};
				};
				let (write_lo, write_hi, exchanged) = if obs_lo == exp_lo && obs_hi == exp_hi {
					(des_lo, des_hi, 1u32)
				} else {
					(obs_lo, obs_hi, 0u32)
				};
				if !self.write_mem_u32(mem, cpu, addr, write_lo)
					|| !self.write_mem_u32(mem, cpu, addr.wrapping_add(4), write_hi)
				{
					return VmStop::Fault {
						iar: VM_CMPXCHG64_VA + 0x40,
					};
				}
				self.gpr[3] = obs_lo;
				self.gpr[4] = obs_hi;
				self.gpr[5] = exchanged;
				// Clobber remaining volatile registers to verify ABI hygiene.
				self.gpr[0] = 0xDEAD_0000;
				for (r, slot) in self.gpr.iter_mut().enumerate().take(13).skip(6) {
					*slot = 0xDEAD_0000 | (r as u32);
				}
				self.cr = 0xA5A5_A5A5;
				self.ctr = 0xDEAD_C700;
				self.pc = self.lr;
				continue;
			}
			if self.pc == VM_DIV64_VA {
				assert_eq!(self.gpr[3], VM_CPU_VA);
				self.div64_calls += 1;
				self.gpr[3] = crate::jit::jit_div64_32(
					cpu,
					self.gpr[4],
					self.gpr[5],
					self.gpr[6],
					self.gpr[7],
				);
				self.gpr[0] = 0xDEAD_0000;
				for (r, slot) in self.gpr.iter_mut().enumerate().take(13).skip(4) {
					*slot = 0xDEAD_0000 | (r as u32);
				}
				self.cr = 0xA5A5_A5A5;
				self.ctr = 0xDEAD_C700;
				self.pc = self.lr;
				continue;
			}
			#[cfg(feature = "hw-profile")]
			if self.pc == VM_EDGE_HELPER_VA {
				self.gpr[3] = crate::wowppc::profile::record_edge(
					self.gpr[3],
					self.gpr[4],
					self.gpr[5],
					self.gpr[6],
				);
				self.gpr[0] = 0xDEAD_0000;
				for (r, slot) in self.gpr.iter_mut().enumerate().take(13).skip(4) {
					*slot = 0xDEAD_0000 | (r as u32);
				}
				self.cr = 0xA5A5_A5A5;
				self.ctr = 0xDEAD_C700;
				self.pc = self.lr;
				continue;
			}
			if self.pc == VM_HELPER_MAT_FLAGS_VA || self.pc == VM_X87_VA {
				self.gpr[3] = if self.pc == VM_X87_VA {
					assert_eq!(self.gpr[3], VM_CPU_VA);
					self.x87_calls += 1;
					crate::cpu::fpu::block::execute(
						cpu,
						self.gpr[4],
						self.gpr[5],
						self.gpr[6],
						self.gpr[7],
						self.gpr[8],
						self.gpr[9],
					)
				} else {
					self.mat_flags_calls += 1;
					materialize_flags(
						self.gpr[3],
						self.gpr[4],
						self.gpr[5],
						self.gpr[6],
						self.gpr[7],
					)
				};
				// Clobber volatile NT4 PPC ABI registers so tests catch any
				// live scratch register accidentally held across a helper call.
				self.gpr[0] = 0xDEAD_0000;
				for (r, slot) in self.gpr.iter_mut().enumerate().take(13).skip(4) {
					*slot = 0xDEAD_0000 | (r as u32);
				}
				self.cr = 0xA5A5_A5A5;
				self.ctr = 0xDEAD_C700;
				self.pc = self.lr;
				continue;
			}

			if self.pc == VM_SYSCALL_VA {
				let num = self.gpr[3];
				let arg_words = self.gpr[4];
				let esp = self.gpr[crate::jit::ppc::R_ESP as usize];
				let Some(popped_ret) = self.read_mem_u32(mem, cpu, dispatch, esp) else {
					return VmStop::Fault {
						iar: VM_SYSCALL_VA + 0x10,
					};
				};
				let mut args = Vec::with_capacity(arg_words as usize);
				for i in 0..arg_words {
					let addr = esp.wrapping_add(4 + i * 4);
					let Some(w) = self.read_mem_u32(mem, cpu, dispatch, addr) else {
						return VmStop::Fault {
							iar: VM_SYSCALL_VA + 0x20,
						};
					};
					args.push(w);
				}
				self.syscalls.push((num, args));
				self.gpr[crate::jit::ppc::R_EAX as usize] = self.syscall_ret;
				self.gpr[crate::jit::ppc::R_EDX as usize] = esp.wrapping_add(4);
				self.gpr[crate::jit::ppc::R_ESP as usize] = esp.wrapping_add(4 + arg_words * 4);
				self.gpr[0] = 0xDEAD_0000;
				for (r, slot) in self.gpr.iter_mut().enumerate().take(13).skip(6) {
					*slot = 0xDEAD_0000 | (r as u32);
				}
				self.cr = 0xA5A5_A5A5;
				self.ctr = 0xDEAD_C700;
				self.gpr[3] = popped_ret;
				if self.syscall_flush_bail {
					self.gpr[4] = crate::jit::EXIT_DISPATCH;
					self.gpr[5] = 0;
					self.pc = VM_EXIT_VA;
				} else {
					self.pc = self.lr;
				}
				continue;
			}

			if self.pc == VM_FAST_HEAP_VA {
				let args = [
					self.gpr[3],
					self.gpr[4],
					self.gpr[5],
					self.gpr[6],
					self.gpr[7],
				];
				let desc = self.gpr[8];
				let entry_eip = self.gpr[9];
				let pop_bytes = self.gpr[10] & i16::MAX as u32;
				let zero_return = (self.gpr[10] as i32) < 0;
				let ret_eip = self.gpr[11];
				self.heap_calls
					.push((desc, entry_eip, pop_bytes, ret_eip, args));
				self.gpr[0] = 0xDEAD_0000;
				for (r, slot) in self.gpr.iter_mut().enumerate().take(13).skip(6) {
					*slot = 0xDEAD_0000 | (r as u32);
				}
				self.cr = 0xA5A5_A5A5;
				self.ctr = 0xDEAD_C700;
				if self.heap_exc_bail {
					self.gpr[3] = entry_eip;
					self.gpr[4] = crate::jit::EXIT_NATIVE_EXC;
					self.gpr[5] = 0;
					self.pc = VM_EXIT_VA;
				} else {
					self.gpr[crate::jit::ppc::R_EAX as usize] =
						if zero_return { 0 } else { self.heap_ret };
					self.gpr[crate::jit::ppc::R_ESP as usize] =
						self.gpr[crate::jit::ppc::R_ESP as usize].wrapping_add(pop_bytes);
					self.gpr[3] = ret_eip;
					if self.heap_flush_bail {
						self.gpr[4] = crate::jit::EXIT_DISPATCH;
						self.gpr[5] = 0;
						self.pc = VM_EXIT_VA;
					} else {
						self.pc = self.lr;
					}
				}
				continue;
			}

			let insn = if !self.leaf_code.is_empty()
				&& self.pc >= VM_LEAF_VA
				&& self.pc < VM_LEAF_VA + (self.leaf_code.len() * 4) as u32
			{
				self.leaf_code[((self.pc - VM_LEAF_VA) / 4) as usize]
			} else if !self.carry_code.is_empty()
				&& self.pc >= VM_CARRY_STUB_VA
				&& self.pc < VM_CARRY_STUB_VA + (self.carry_code.len() * 4) as u32
			{
				self.carry_code[((self.pc - VM_CARRY_STUB_VA) / 4) as usize]
			} else {
				let word_idx = ((self.pc - VM_CODE_VA) / 4) as usize;
				code[word_idx]
			};
			let cur_pc = self.pc;
			self.pc = self.pc.wrapping_add(4);
			self.insns_executed += 1;
			assert!(self.insns_executed < 5_000_000, "PPC VM runaway loop");

			let op = insn >> 26;
			let rt = ((insn >> 21) & 31) as usize;
			let ra = ((insn >> 16) & 31) as usize;
			let rb = ((insn >> 11) & 31) as usize;
			let simm = (insn as u16) as i16 as i32;
			let uimm = insn & 0xFFFF;
			let ra0 = if ra == 0 { 0 } else { self.gpr[ra] };

			match op {
				8 => {
					// subfic
					self.carry = simm as u32 >= self.gpr[ra];
					self.gpr[rt] = (simm as u32).wrapping_sub(self.gpr[ra]);
				}
				10 => {
					// cmplwi
					self.set_cr(rt >> 2, self.gpr[ra].cmp(&uimm));
				}
				11 => {
					// cmpwi
					self.set_cr(rt >> 2, (self.gpr[ra] as i32).cmp(&simm));
				}
				13 => {
					// addic.
					let (v, ca) = self.gpr[ra].overflowing_add(simm as u32);
					self.carry = ca;
					self.gpr[rt] = v;
					self.set_cr0_signed(v as i32, 0);
				}
				14 => {
					// addi / li
					self.gpr[rt] = ra0.wrapping_add(simm as u32);
				}
				15 => {
					// addis / lis
					self.gpr[rt] = ra0.wrapping_add((uimm) << 16);
				}
				16 => {
					// bc
					let bo = (insn >> 21) & 31;
					let bi = (insn >> 16) & 31;
					let bd = ((insn & 0xFFFC) as u16) as i16 as i32;
					let cr_bit = (self.cr >> (31 - bi)) & 1;
					let cond_ok = ((bo >> 4) & 1) != 0 || cr_bit == ((bo >> 3) & 1);
					if bo & 4 == 0 {
						self.ctr = self.ctr.wrapping_sub(1);
					}
					let count_ok = bo & 4 != 0 || (self.ctr == 0) == (bo & 2 != 0);
					if cond_ok && count_ok {
						self.pc = cur_pc.wrapping_add(bd as u32);
					}
				}
				18 => {
					// b / bl (`bl 0` in uninstalled test blocks routes to the
					// emitted shared carry stub).
					let mut li = (insn & 0x03FF_FFFC) as i32;
					if (li & 0x0200_0000) != 0 {
						li |= !0x03FF_FFFFu32 as i32;
					}
					if (insn & 1) != 0 {
						self.lr = cur_pc.wrapping_add(4);
						if li == 0 {
							if self.carry_code.is_empty() {
								let mut em = crate::jit::ppc::PpcEmitter::new();
								crate::jit::compile::emit_ensure_carry_stub(&mut em);
								self.carry_code = em.code;
							}
							self.pc = VM_CARRY_STUB_VA;
							continue;
						}
					}
					self.pc = cur_pc.wrapping_add(li as u32);
				}
				19 => {
					let xo = (insn >> 1) & 0x3FF;
					let lk = (insn & 1) != 0;
					match xo {
						16 => {
							// blr / bclr
							let bo = (insn >> 21) & 31;
							let bi = (insn >> 16) & 31;
							if bo & 16 == 0 && ((self.cr >> (31 - bi)) & 1) != ((bo >> 3) & 1) {
								continue;
							}
							let target = self.lr;
							if lk {
								self.lr = cur_pc.wrapping_add(4);
							}
							self.pc = target;
						}
						150 => {} // isync
						528 => {
							// bctr / bctrl / beqctr
							let bo = (insn >> 21) & 31;
							let bi = (insn >> 16) & 31;
							if bo & 16 == 0 && ((self.cr >> (31 - bi)) & 1) != ((bo >> 3) & 1) {
								continue;
							}
							let target = self.ctr;
							if lk {
								self.lr = cur_pc.wrapping_add(4);
							}
							self.pc = target;
						}
						_ => panic!("unhandled op19 xo={xo}"),
					}
				}
				20 => {
					// rlwimi
					let sh = (insn >> 11) & 31;
					let mb = (insn >> 6) & 31;
					let me = (insn >> 1) & 31;
					let rot = self.gpr[rt].rotate_left(sh);
					let mask = ppc_mask(mb, me);
					self.gpr[ra] = (rot & mask) | (self.gpr[ra] & !mask);
					if (insn & 1) != 0 {
						self.set_cr0_signed(self.gpr[ra] as i32, 0);
					}
				}
				21 => {
					// rlwinm
					let sh = (insn >> 11) & 31;
					let mb = (insn >> 6) & 31;
					let me = (insn >> 1) & 31;
					let rot = self.gpr[rt].rotate_left(sh);
					let mask = ppc_mask(mb, me);
					self.gpr[ra] = rot & mask;
					if (insn & 1) != 0 {
						self.set_cr0_signed(self.gpr[ra] as i32, 0);
					}
				}
				23 => {
					// rlwnm
					let sh = self.gpr[rb] & 31;
					let mb = (insn >> 6) & 31;
					let me = (insn >> 1) & 31;
					let rot = self.gpr[rt].rotate_left(sh);
					let mask = ppc_mask(mb, me);
					self.gpr[ra] = rot & mask;
					if (insn & 1) != 0 {
						self.set_cr0_signed(self.gpr[ra] as i32, 0);
					}
				}
				24 => self.gpr[ra] = self.gpr[rt] | uimm,
				25 => self.gpr[ra] = self.gpr[rt] | (uimm << 16),
				26 => self.gpr[ra] = self.gpr[rt] ^ uimm,
				27 => self.gpr[ra] = self.gpr[rt] ^ (uimm << 16),
				28 => {
					self.gpr[ra] = self.gpr[rt] & uimm;
					self.set_cr0_signed(self.gpr[ra] as i32, 0);
				}
				29 => {
					self.gpr[ra] = self.gpr[rt] & (uimm << 16);
					self.set_cr0_signed(self.gpr[ra] as i32, 0);
				}
				31 => {
					let xo = (insn >> 1) & 0x3FF;
					let rc = (insn & 1) != 0;
					match xo {
						0 => {
							self.set_cr(rt >> 2, (self.gpr[ra] as i32).cmp(&(self.gpr[rb] as i32)))
						}
						11 => {
							let p = u64::from(self.gpr[ra]) * u64::from(self.gpr[rb]);
							self.gpr[rt] = (p >> 32) as u32;
						}
						8 | 10 | 136 | 138 => {
							let sub = xo == 8 || xo == 136;
							let a = if sub { !self.gpr[ra] } else { self.gpr[ra] };
							let ca = if xo >= 128 { self.carry } else { sub };
							let sum = u64::from(a) + u64::from(self.gpr[rb]) + u64::from(ca);
							self.gpr[rt] = sum as u32;
							self.carry = sum >> 32 != 0;
						}
						19 => self.gpr[rt] = self.cr,
						20 => {
							// lwarx
							let ea =
								(if ra == 0 { 0 } else { self.gpr[ra] }).wrapping_add(self.gpr[rb]);
							let Some(v) = self.read_mem_u32(mem, cpu, dispatch, ea) else {
								return VmStop::Fault { iar: cur_pc };
							};
							self.gpr[rt] = v;
						}
						24 => {
							let sh = self.gpr[rb] & 63;
							self.gpr[ra] = if sh < 32 { self.gpr[rt] << sh } else { 0 };
						}
						26 => self.gpr[ra] = self.gpr[rt].leading_zeros(),
						28 => {
							self.gpr[ra] = self.gpr[rt] & self.gpr[rb];
							if rc {
								self.set_cr0_signed(self.gpr[ra] as i32, 0);
							}
						}
						32 => self.set_cr(rt >> 2, self.gpr[ra].cmp(&self.gpr[rb])),
						40 => self.gpr[rt] = self.gpr[rb].wrapping_sub(self.gpr[ra]),
						60 => self.gpr[ra] = self.gpr[rt] & !self.gpr[rb],
						75 => {
							let p = i64::from(self.gpr[ra] as i32) * i64::from(self.gpr[rb] as i32);
							self.gpr[rt] = (p >> 32) as u32;
						}
						104 => self.gpr[rt] = self.gpr[ra].wrapping_neg(),
						124 => self.gpr[ra] = !(self.gpr[rt] | self.gpr[rb]),
						150 => {
							// stwcx.
							let ea =
								(if ra == 0 { 0 } else { self.gpr[ra] }).wrapping_add(self.gpr[rb]);
							if !self.write_mem_u32(mem, cpu, ea, self.gpr[rt]) {
								return VmStop::Fault { iar: cur_pc };
							}
							self.cr = (self.cr & 0x0FFF_FFFF) | (0b0010 << 28);
						}
						235 => self.gpr[rt] = self.gpr[ra].wrapping_mul(self.gpr[rb]),
						266 => {
							self.gpr[rt] = self.gpr[ra].wrapping_add(self.gpr[rb]);
							if rc {
								self.set_cr0_signed(self.gpr[rt] as i32, 0);
							}
						}
						316 => {
							self.gpr[ra] = self.gpr[rt] ^ self.gpr[rb];
							if rc {
								self.set_cr0_signed(self.gpr[ra] as i32, 0);
							}
						}
						339 if ra == 8 && rb == 0 => self.gpr[rt] = self.lr,
						339 if ra == 9 && rb == 0 => self.gpr[rt] = self.ctr,
						444 => {
							self.gpr[ra] = self.gpr[rt] | self.gpr[rb];
							if rc {
								self.set_cr0_signed(self.gpr[ra] as i32, 0);
							}
						}
						459 => self.gpr[rt] = self.gpr[ra] / self.gpr[rb],
						467 => {
							// mtspr
							let spr = ((insn >> 16) & 31) | (((insn >> 11) & 31) << 5);
							match spr {
								8 => self.lr = self.gpr[rt],
								9 => self.ctr = self.gpr[rt],
								_ => panic!("unhandled mtspr {spr}"),
							}
						}
						491 => {
							self.gpr[rt] = ((self.gpr[ra] as i32) / (self.gpr[rb] as i32)) as u32;
						}
						536 => {
							let sh = self.gpr[rb] & 63;
							self.gpr[ra] = if sh < 32 { self.gpr[rt] >> sh } else { 0 };
						}
						598 => {} // sync
						792 => {
							let sh = self.gpr[rb] & 63;
							let sv = self.gpr[rt] as i32;
							self.gpr[ra] = if sh < 32 {
								(sv >> sh) as u32
							} else if sv < 0 {
								u32::MAX
							} else {
								0
							};
						}
						824 => {
							let sh = rb as u32;
							self.gpr[ra] = ((self.gpr[rt] as i32) >> sh) as u32;
						}
						922 => self.gpr[ra] = (self.gpr[rt] as u16) as i16 as i32 as u32,
						954 => self.gpr[ra] = (self.gpr[rt] as u8) as i8 as i32 as u32,
						_ => panic!("unhandled op31 xo={xo} insn={insn:#010x}"),
					}
				}
				32 => {
					// lwz (enforce PPC32 LE natural 4-byte alignment)
					let addr = ra0.wrapping_add(simm as u32);
					assert_eq!(addr & 3, 0, "unaligned lwz at {addr:#x}");
					let Some(v) = self.read_mem_u32(mem, cpu, dispatch, addr) else {
						return VmStop::Fault { iar: cur_pc };
					};
					self.gpr[rt] = v;
				}
				34 => {
					// lbz
					let addr = ra0.wrapping_add(simm as u32);
					let Some(v) = self.read_mem_u8(mem, cpu, dispatch, addr) else {
						return VmStop::Fault { iar: cur_pc };
					};
					self.gpr[rt] = u32::from(v);
				}
				36 => {
					// stw (enforce PPC32 LE natural 4-byte alignment)
					let addr = ra0.wrapping_add(simm as u32);
					assert_eq!(addr & 3, 0, "unaligned stw at {addr:#x}");
					if !self.write_mem_u32(mem, cpu, addr, self.gpr[rt]) {
						return VmStop::Fault { iar: cur_pc };
					}
				}
				38 => {
					// stb
					let addr = ra0.wrapping_add(simm as u32);
					if !self.write_mem_u8(mem, cpu, addr, self.gpr[rt] as u8) {
						return VmStop::Fault { iar: cur_pc };
					}
				}
				40 => {
					// lhz (enforce PPC32 LE natural 2-byte alignment)
					let addr = ra0.wrapping_add(simm as u32);
					assert_eq!(addr & 1, 0, "unaligned lhz at {addr:#x}");
					let Some(v) = self.read_mem_u16(mem, cpu, dispatch, addr) else {
						return VmStop::Fault { iar: cur_pc };
					};
					self.gpr[rt] = u32::from(v);
				}
				44 => {
					// sth (enforce PPC32 LE natural 2-byte alignment)
					let addr = ra0.wrapping_add(simm as u32);
					assert_eq!(addr & 1, 0, "unaligned sth at {addr:#x}");
					if !self.write_mem_u16(mem, cpu, addr, self.gpr[rt] as u16) {
						return VmStop::Fault { iar: cur_pc };
					}
				}
				48 => {
					// lfs
					let addr = ra0.wrapping_add(simm as u32);
					assert_eq!(addr & 3, 0, "unaligned lfs at {addr:#x}");
					let Some(bits) = self.read_mem_u32(mem, cpu, dispatch, addr) else {
						return VmStop::Fault { iar: cur_pc };
					};
					self.fpr[rt] = f64::from(f32::from_bits(bits));
				}
				50 => {
					// lfd
					let addr = ra0.wrapping_add(simm as u32);
					assert_eq!(addr & 7, 0, "unaligned lfd at {addr:#x}");
					let Some(lo) = self.read_mem_u32(mem, cpu, dispatch, addr) else {
						return VmStop::Fault { iar: cur_pc };
					};
					let Some(hi) = self.read_mem_u32(mem, cpu, dispatch, addr.wrapping_add(4))
					else {
						return VmStop::Fault { iar: cur_pc };
					};
					self.fpr[rt] = f64::from_bits(u64::from(lo) | (u64::from(hi) << 32));
				}
				52 => {
					// stfs
					let addr = ra0.wrapping_add(simm as u32);
					assert_eq!(addr & 3, 0, "unaligned stfs at {addr:#x}");
					let bits = (self.fpr[rt] as f32).to_bits();
					if !self.write_mem_u32(mem, cpu, addr, bits) {
						return VmStop::Fault { iar: cur_pc };
					}
				}
				54 => {
					// stfd
					let addr = ra0.wrapping_add(simm as u32);
					assert_eq!(addr & 7, 0, "unaligned stfd at {addr:#x}");
					let bits = self.fpr[rt].to_bits();
					if !self.write_mem_u32(mem, cpu, addr, bits as u32)
						|| !self.write_mem_u32(mem, cpu, addr.wrapping_add(4), (bits >> 32) as u32)
					{
						return VmStop::Fault { iar: cur_pc };
					}
				}
				59 => {
					let xo = (insn >> 1) & 31;
					let rc = ((insn >> 6) & 31) as usize;
					match xo {
						18 => {
							self.fpr[rt] = f64::from((self.fpr[ra] as f32) / (self.fpr[rb] as f32))
						}
						20 => {
							self.fpr[rt] = f64::from((self.fpr[ra] as f32) - (self.fpr[rb] as f32))
						}
						21 => {
							self.fpr[rt] = f64::from((self.fpr[ra] as f32) + (self.fpr[rb] as f32))
						}
						25 => {
							self.fpr[rt] = f64::from((self.fpr[ra] as f32) * (self.fpr[rc] as f32))
						}
						_ => panic!("unhandled op59 xo={xo}"),
					}
				}
				63 => {
					let xo_full = (insn >> 1) & 0x3FF;
					let xo_a = (insn >> 1) & 31;
					let rc = ((insn >> 6) & 31) as usize;
					match xo_full {
						0 => self.set_cr_fp((rt >> 2) as u8, self.fpr[ra], self.fpr[rb]),
						12 => self.fpr[rt] = f64::from(self.fpr[rb] as f32),
						15 => {
							// fctiwz: truncate toward zero, clamp to i32, place
							// in low 32 bits
							let v = self.fpr[rb];
							let i = if v.is_nan() || v <= -2_147_483_648.0 {
								i32::MIN
							} else if v >= 2_147_483_647.0 {
								i32::MAX
							} else {
								v as i32
							};
							self.fpr[rt] = f64::from_bits(u64::from(i as u32));
						}
						40 => self.fpr[rt] = -self.fpr[rb],
						72 => self.fpr[rt] = self.fpr[rb],
						264 => self.fpr[rt] = self.fpr[rb].abs(),
						_ => match xo_a {
							18 => self.fpr[rt] = self.fpr[ra] / self.fpr[rb],
							20 => self.fpr[rt] = self.fpr[ra] - self.fpr[rb],
							21 => self.fpr[rt] = self.fpr[ra] + self.fpr[rb],
							25 => self.fpr[rt] = self.fpr[ra] * self.fpr[rc],
							_ => panic!("unhandled op63 xo={xo_full}"),
						},
					}
				}
				_ => panic!("unhandled PPC opcode {op} insn={insn:#010x}"),
			}
		}
	}
}

fn ppc_mask(mb: u32, me: u32) -> u32 {
	let m_start = u32::MAX >> mb;
	let m_end = u32::MAX << (31 - me);
	if mb <= me {
		m_start & m_end
	} else {
		m_start | m_end
	}
}

fn return_word(off: i16) -> Option<(usize, usize, usize)> {
	if off < super::OFF_RETURNS {
		return None;
	}
	let index = (off - super::OFF_RETURNS) as usize / 4;
	(index < 4 * super::RETURN_SETS).then_some((index / 4, (index / 2) % 2, index % 2))
}

fn indirect_word(off: i16) -> Option<(usize, usize)> {
	if off < super::OFF_INDIRECTS {
		return None;
	}
	let index = (off - super::OFF_INDIRECTS) as usize / 4;
	(index < 2 * super::INDIRECT_SLOTS).then_some((index / 2, index % 2))
}

fn read_cpu_u32(cpu: &CpuState, off: i16) -> u32 {
	if let Some((set, way, word)) = return_word(off) {
		return cpu.returns[set].0[way][word];
	}
	if let Some((slot, word)) = indirect_word(off) {
		return cpu.indirects[slot][word];
	}
	#[cfg(feature = "hw-profile")]
	if off == super::OFF_EDGE_CTR {
		return cpu.edge_ctr as u32;
	}
	if (OFF_REGS..OFF_REGS + 32).contains(&off) {
		return cpu.regs[((off - OFF_REGS) / 4) as usize];
	}
	if off == OFF_EFLAGS {
		return cpu.eflags;
	}
	if off == OFF_FS_BASE {
		return cpu.fs_base;
	}
	if off == OFF_MXCSR {
		return cpu.mxcsr;
	}
	if off == OFF_SCRATCH_F64 {
		return cpu.jit_scratch_f64 as u32;
	}
	if off == OFF_SCRATCH_F64 + 4 {
		return (cpu.jit_scratch_f64 >> 32) as u32;
	}
	if (OFF_XMM..OFF_XMM + 128).contains(&off) {
		let rel = (off - OFF_XMM) as usize;
		let reg = rel / 16;
		let lane = (rel % 16) / 4;
		return (cpu.xmm[reg] >> (lane * 32)) as u32;
	}
	// Offsets in the block v3 prefix. Model initialized fields only.
	match off {
		184 => cpu.tsc as u32,
		188 => (cpu.tsc >> 32) as u32,
		192..=200 => cpu.jit_x87_store[((off - 192) / 4) as usize],
		204 => u32::from(cpu.cs) | u32::from(cpu.ds) << 16,
		240..=364 => {
			let pos = (off - 240) as usize;
			(cpu.fpu.regs[pos / 16] >> (8 * (pos % 16))) as u32
		}
		368 | 372 => {
			let pos = (off - 368) as usize;
			u32::from_le_bytes(cpu.fpu.tags[pos..pos + 4].try_into().unwrap())
		}
		376 => u32::from(cpu.fpu.cw) | u32::from(cpu.fpu.sw_flags) << 16,
		380 => u32::from(cpu.fpu.top),
		384 => cpu.fpu.fip,
		388 => u32::from(cpu.fpu.fcs) | u32::from(cpu.fpu.fop) << 16,
		392 => cpu.fpu.fdp,
		396 => u32::from(cpu.fpu.fds),
		_ => panic!("unexpected CpuState read offset {off}"),
	}
}

fn write_cpu_u32(cpu: &mut CpuState, off: i16, val: u32) {
	if let Some((set, way, word)) = return_word(off) {
		cpu.returns[set].0[way][word] = val;
		return;
	}
	if let Some((slot, word)) = indirect_word(off) {
		cpu.indirects[slot][word] = val;
		return;
	}
	#[cfg(feature = "hw-profile")]
	if off == super::OFF_EDGE_CTR {
		cpu.edge_ctr = val as i32;
		return;
	}
	if (OFF_REGS..OFF_REGS + 32).contains(&off) {
		cpu.regs[((off - OFF_REGS) / 4) as usize] = val;
		return;
	}
	if off == OFF_EFLAGS {
		cpu.eflags = val;
		return;
	}
	if off == OFF_MXCSR {
		cpu.mxcsr = val;
		return;
	}
	if off == OFF_SCRATCH_F64 {
		cpu.jit_scratch_f64 = (cpu.jit_scratch_f64 & 0xFFFF_FFFF_0000_0000) | u64::from(val);
		return;
	}
	if off == OFF_SCRATCH_F64 + 4 {
		cpu.jit_scratch_f64 =
			(cpu.jit_scratch_f64 & 0x0000_0000_FFFF_FFFF) | (u64::from(val) << 32);
		return;
	}
	if (OFF_XMM..OFF_XMM + 128).contains(&off) {
		let rel = (off - OFF_XMM) as usize;
		let reg = rel / 16;
		let lane = (rel % 16) / 4;
		let shift = lane * 32;
		cpu.xmm[reg] = (cpu.xmm[reg] & !(0xFFFF_FFFFu128 << shift)) | (u128::from(val) << shift);
		return;
	}
	match off {
		184 => cpu.tsc = cpu.tsc & !0xffff_ffff | u64::from(val),
		188 => cpu.tsc = cpu.tsc & 0xffff_ffff | u64::from(val) << 32,
		240..=364 => {
			let pos = (off - 240) as usize;
			let word = &mut cpu.fpu.regs[pos / 16];
			let shift = 8 * (pos % 16);
			*word = (*word & !(0xffff_ffffu128 << shift)) | (u128::from(val) << shift);
		}
		368 | 372 => {
			let pos = (off - 368) as usize;
			cpu.fpu.tags[pos..pos + 4].copy_from_slice(&val.to_le_bytes());
		}
		376 => {
			cpu.fpu.cw = val as u16;
			cpu.fpu.sw_flags = (val >> 16) as u16;
		}
		380 => cpu.fpu.top = val as u8,
		384 => cpu.fpu.fip = val,
		388 => {
			cpu.fpu.fcs = val as u16;
			cpu.fpu.fop = (val >> 16) as u16;
		}
		392 => cpu.fpu.fdp = val,
		396 => cpu.fpu.fds = val as u16,
		_ => panic!("unexpected CpuState write offset {off}"),
	}
}

fn run_jit_vm(
	code_bytes: &[u8],
	setup: impl Fn(&mut CpuState, &mut TestMem),
) -> (CpuState, TestMem, MockHost, u64) {
	let mut mem = TestMem::new();
	mem.load(CODE_BASE, code_bytes);
	mem.load(CODE_BASE + code_bytes.len() as u32, &[
		0xC4, 0xC4, 0xFE, 0, 0, 0, 0, 0,
	]);
	let mut cpu = CpuState::new(STACK_TOP, TEB_ADDR);
	cpu.eip = CODE_BASE;
	setup(&mut cpu, &mut mem);
	let mut host = MockHost::default();

	let mut code_buf = vec![0u32; 65536];
	let mut cache = JitCache::new(code_buf.as_mut_ptr(), VM_CODE_VA, code_buf.len());
	let helpers = JitHelpers {
		materialize_flags_code: VM_HELPER_MAT_FLAGS_VA,
		x87_code: VM_X87_VA,
		cmpxchg64_code: VM_CMPXCHG64_VA,
		syscall_code: 0,
		div64_code: VM_DIV64_VA,
	};
	let mut vm = PpcVm::default();

	loop {
		if (cpu.eflags & TF) != 0 {
			if cpu.step(&mut mem, &mut host) == StepOutcome::Unsimulate {
				break;
			}
			continue;
		}
		let cur_gen = cache.generation();
		cache.prepare_returns(&mut cpu);
		let ppc_entry = match cache.lookup(cpu.eip) {
			Some(p) => p,
			None => match compile_block(&mem, cpu.eip, helpers) {
				CompileOutcome::Block(buf) => cache.install_block(buf, |_, _| {}).unwrap(),
				CompileOutcome::InterpretOne => {
					if cpu.step_fallback(&mut mem, &mut host) == StepOutcome::Unsimulate {
						break;
					}
					continue;
				}
			},
		};

		let dispatch_slice =
			unsafe { core::slice::from_raw_parts(cache.dispatch_table_ptr(), DISPATCH_TABLE_LEN) };
		let stop = vm.run(
			ppc_entry,
			&mut cpu,
			&mut mem,
			cache.code_slice(),
			dispatch_slice,
		);
		let VmStop::Exit(exit) = stop else {
			panic!("unexpected fault in differential test");
		};
		match exit.reason {
			EXIT_UNSIMULATE => break,
			EXIT_BOP => host.dispatch_bop(&mut cpu, exit.payload),
			EXIT_INTERPRET => {
				if cpu.step_fallback(&mut mem, &mut host) == StepOutcome::Unsimulate {
					break;
				}
			}
			EXIT_CHAIN => {
				let slot_idx = exit.payload as usize;
				let target_eip = exit.next_eip;
				let target_ppc = match cache.lookup(target_eip) {
					Some(p) => Some(p),
					None => match compile_block(&mem, target_eip, helpers) {
						CompileOutcome::Block(buf) => cache.install_block(buf, |_, _| {}),
						CompileOutcome::InterpretOne => None,
					},
				};
				if let Some(ppc) = target_ppc {
					cache.patch_chain_slot(cur_gen, slot_idx, target_eip, ppc, |_, _| {});
				} else if cpu.step_fallback(&mut mem, &mut host) == StepOutcome::Unsimulate {
					break;
				}
			}
			_ => {}
		}
	}

	(cpu, mem, host, vm.insns_executed)
}

fn assert_matches_interp(code_bytes: &[u8], setup: impl Fn(&mut CpuState, &mut TestMem)) {
	let mut interp_mem = TestMem::new();
	interp_mem.load(CODE_BASE, code_bytes);
	interp_mem.load(CODE_BASE + code_bytes.len() as u32, &[
		0xC4, 0xC4, 0xFE, 0, 0, 0, 0, 0,
	]);
	let mut interp_cpu = CpuState::new(STACK_TOP, TEB_ADDR);
	interp_cpu.eip = CODE_BASE;
	setup(&mut interp_cpu, &mut interp_mem);
	let mut interp_host = MockHost::default();
	interp_cpu.run(&mut interp_mem, &mut interp_host);

	let (jit_cpu, jit_mem, jit_host, ppc_insns) = run_jit_vm(code_bytes, setup);
	assert!(
		ppc_insns > 0,
		"expected JIT to execute native PPC instructions"
	);
	assert_eq!(jit_cpu.regs, interp_cpu.regs, "GPR mismatch");
	assert_eq!(jit_cpu.eip, interp_cpu.eip, "EIP mismatch");
	assert_eq!(
		jit_cpu.get_eflags(),
		interp_cpu.get_eflags(),
		"EFLAGS mismatch: jit={:#x} interp={:#x}",
		jit_cpu.get_eflags(),
		interp_cpu.get_eflags()
	);
	assert_eq!(jit_cpu.xmm, interp_cpu.xmm, "XMM mismatch");
	assert_eq!(jit_mem.ram, interp_mem.ram, "RAM mismatch");
	assert_eq!(jit_host, interp_host, "BopHost mismatch");
}

#[test]
fn jit_alu_flags_shifts_and_partial_regs() {
	// Exercises 8/16/32-bit
	// ADD/ADC/SUB/SBB/INC/DEC/NEG/AND/OR/XOR/SHL/SHR/SAR/ROL/ROR/BSWAP/IMUL/
	// MUL/BT/BSF/BSR/CMOV/SETcc
	let code: &[u8] = &[
		0xB8, 0x78, 0x56, 0x34, 0x12, // mov eax, 0x12345678
		0x0F, 0xC8, // bswap eax -> 0x78563412
		0x88, 0xE3, // mov bl, ah -> bl = 0x34
		0x80, 0xC4, 0xCC, // add ah, 0xCC -> 0x34 + 0xCC = 0x00, CF=1, ZF=1, PF=1, AF=1
		0x14, 0x05, // adc al, 5 -> 0x12 + 5 + 1 = 0x18
		0x43, // inc ebx (must preserve CF=0 from adc)
		0x66, 0xBA, 0xFF, 0x7F, // mov dx, 0x7FFF
		0x66, 0x42, // inc dx -> 0x8000 (OF=1, SF=1)
		0x0F, 0x90, 0xC1, // seto cl -> cl = 1
		0xB9, 0x03, 0x00, 0x00, 0x00, // mov ecx, 3
		0xD3, 0xE0, // shl eax, cl
		0xC1, 0xF8, 0x04, // sar eax, 4
		0xC1, 0xC0, 0x07, // rol eax, 7
		0xC1, 0xC8, 0x03, // ror eax, 3
		0x69, 0xF0, 0x37, 0x13, 0x00, 0x00, // imul esi, eax, 0x1337
		0x0F, 0xBC, 0xFE, // bsf edi, esi
		0x0F, 0xBD, 0xD6, // bsr edx, esi
		0x0F, 0xBA, 0xF2, 0x05, // btr edx, 5
		0x39, 0xF7, // cmp edi, esi
		0x0F, 0x47, 0xDA, // cmova ebx, edx
		0xF7, 0xD8, // neg eax
	];
	assert_matches_interp(code, |_, _| {});
}

#[test]
fn jit_loop_chaining_calls_and_indirect_ret() {
	// Computes sum(1..=2048) using a function called in a loop (exceeds
	// both block budgets to verify budget expiry + branch chaining + CALL/RET
	// indirect dispatch table).
	//
	// 0x1000: xor eax, eax          ; 31 C0
	// 0x1002: mov ecx, 2048         ; B9 00 08 00 00
	// 0x1007: call +9 (0x1015)      ; E8 09 00 00 00
	// 0x100C: dec ecx               ; 49
	// 0x100D: cmp ecx, 0            ; 83 F9 00
	// 0x1010: jg -11 (0x1007)       ; 7F F5
	// 0x1012: jmp +7 (0x101B)       ; EB 07
	// 0x1014: nop                   ; 90
	// 0x1015: add eax, ecx          ; 01 C8
	// 0x1017: ret                   ; C3
	// 0x1018: nop; nop; nop         ; 90 90 90
	// 0x101B: (BOP 0xFE appended)
	let code: &[u8] = &[
		0x31, 0xC0, 0xB9, 0x00, 0x08, 0x00, 0x00, 0xE8, 0x09, 0x00, 0x00, 0x00, 0x49, 0x83, 0xF9,
		0x00, 0x7F, 0xF5, 0xEB, 0x07, 0x90, 0x01, 0xC8, 0xC3, 0x90, 0x90, 0x90,
	];
	assert_matches_interp(code, |_, _| {});
}

#[test]
fn jit_sse_sse2_scalar_fp_and_mxcsr_fallback() {
	// Tests cvtsi2sd, addsd, mulsd, divsd, cvtsd2ss, addss, ucomisd (ordered +
	// NaN), cvttsd2si (normal + positive overflow -> 0x80000000), and FS:
	// memory load.
	let code: &[u8] = &[
		0xB8, 0x2A, 0x00, 0x00, 0x00, // mov eax, 42
		0xF2, 0x0F, 0x2A, 0xC0, // cvtsi2sd xmm0, eax -> 42.0
		0x64, 0x8B, 0x1D, 0x18, 0x00, 0x00, 0x00, // mov ebx, fs:[0x18]
		0xF2, 0x0F, 0x10, 0x0D, 0x00, 0x20, 0x00, 0x00, // movsd xmm1, [0x2000] (3.5)
		0xF2, 0x0F, 0x59, 0xC1, // mulsd xmm0, xmm1 -> 147.0
		0xF2, 0x0F, 0x58, 0xC1, // addsd xmm0, xmm1 -> 150.5
		0xF2, 0x0F, 0x5E, 0xC1, // divsd xmm0, xmm1 -> 43.0
		0xF2, 0x0F, 0x2C, 0xC8, // cvttsd2si ecx, xmm0 -> 43
		0xF2, 0x0F, 0x5A, 0xD0, // cvtsd2ss xmm2, xmm0 -> 43.0f
		0xF3, 0x0F, 0x58, 0xD2, // addss xmm2, xmm2 -> 86.0f
		0xF3, 0x0F, 0x2C, 0xD2, // cvttss2si edx, xmm2 -> 86
		// Positive overflow into cvttsd2si must yield 0x8000_0000, not
		// 0x7FFF_FFFF
		0xF2, 0x0F, 0x10, 0x1D, 0x08, 0x20, 0x00, 0x00, // movsd xmm3, [0x2008] (1e15)
		0xF2, 0x0F, 0x2C, 0xF3, // cvttsd2si esi, xmm3 -> 0x80000000
		// Unordered NaN compare sets ZF=1, PF=1, CF=1
		0xF2, 0x0F, 0x10, 0x25, 0x10, 0x20, 0x00, 0x00, // movsd xmm4, [0x2010] (NaN)
		0x66, 0x0F, 0x2E, 0xC4, // ucomisd xmm0, xmm4
		0x9C, // pushfd
		0x5F, // pop edi
	];
	assert_matches_interp(code, |_, mem| {
		mem.write_u32(TEB_ADDR + 0x18, 0x7FFD_E000);
		mem.write_u64(0x2000, 3.5f64.to_bits());
		mem.write_u64(0x2008, 1.0e15f64.to_bits());
		mem.write_u64(0x2010, f64::NAN.to_bits());
	});
}

#[test]
fn jit_mixed_x87_bop_and_interpreter_fallback() {
	// Interleave integer code, x87 (compiled on XP, interpreted on NT4)
	// and a Wx86 BOP dispatch.
	let code: &[u8] = &[
		0xB8, 0x07, 0x00, 0x00, 0x00, // mov eax, 7
		0xD9, 0xE8, // fld1
		0xD9, 0xE8, // fld1
		0xDE, 0xC1, // faddp st(1), st(0) -> 2.0
		0xDB, 0x1D, 0x00, 0x20, 0x00, 0x00, // fistp dword ptr [0x2000] -> 2
		0x03, 0x05, 0x00, 0x20, 0x00, 0x00, // add eax, [0x2000] -> 9 (back in JIT)
		0x89, 0xC3, // mov ebx, eax
		0xC4, 0xC4, 0x00, 0x00, 0x01, 0x00, 0x04,
		0x00, // BOP 0 (MockHost sets EAX=0xCAFEBABE)
		0x01, 0xD8, // add eax, ebx
	];
	assert_matches_interp(code, |_, _| {});
}

#[test]
fn jit_seh_fault_rollback_reconstructs_exact_eip_gprs_and_eflags() {
	// 0x1000: mov eax, 0x12345678  (5 bytes)
	// 0x1005: add eax, 0x10        (3 bytes -> lazy flags dirty!)
	// 0x1008: mov ebx, [0x000F0000] (6 bytes -> unmapped RAM, faults!)
	// 0x100E: mov eax, 0x99999999  (must NOT execute)
	let code: &[u8] = &[
		0xB8, 0x78, 0x56, 0x34, 0x12, 0x83, 0xC0, 0x10, 0x8B, 0x1D, 0x00, 0x00, 0x0F, 0x00, 0xB8,
		0x99, 0x99, 0x99, 0x99,
	];
	let mut mem = TestMem::new();
	mem.load(CODE_BASE, code);
	let mut cpu = CpuState::new(STACK_TOP, TEB_ADDR);
	cpu.eip = CODE_BASE;

	let mut code_buf = vec![0u32; 4096];
	let mut cache = JitCache::new(code_buf.as_mut_ptr(), VM_CODE_VA, code_buf.len());
	let helpers = JitHelpers {
		materialize_flags_code: VM_HELPER_MAT_FLAGS_VA,
		x87_code: VM_X87_VA,
		cmpxchg64_code: VM_CMPXCHG64_VA,
		syscall_code: 0,
		div64_code: VM_DIV64_VA,
	};
	let CompileOutcome::Block(buf) = compile_block(&mem, CODE_BASE, helpers) else {
		panic!("expected JIT block");
	};
	let entry = cache.install_block(buf, |_, _| {}).unwrap();
	let dispatch_slice =
		unsafe { core::slice::from_raw_parts(cache.dispatch_table_ptr(), DISPATCH_TABLE_LEN) };

	let mut vm = PpcVm::default();
	let VmStop::Fault { iar } = vm.run(
		entry,
		&mut cpu,
		&mut mem,
		cache.code_slice(),
		dispatch_slice,
	) else {
		panic!("expected unmapped load to fault");
	};

	// Build an NT4 PPC CONTEXT from the faulting PPC VM state and invoke the
	// exact rollback path used by CpuResetToConsistentState.
	let mut ppc_ctx = ContextPpc {
		fpr: vm.fpr,
		fpscr: 0.0,
		gpr: vm.gpr,
		cr: vm.cr,
		xer: 0,
		msr: 0,
		iar,
		lr: vm.lr,
		ctr: vm.ctr,
		context_flags: 0,
		fill: [0; 3],
		dr: [0; 8],
	};
	assert!(
		rollback_from_ppc_context(&mut cpu, &ppc_ctx, cache.faults()),
		"faulting PPC PC {iar:#x} not found in fault table"
	);
	assert_eq!(cpu.eip, CODE_BASE + 8, "faulting EIP must be exact");
	assert_eq!(
		cpu.regs[REG_EAX], 0x1234_5688,
		"pre-fault EAX must be preserved"
	);
	assert_eq!(cpu.regs[REG_ESP], STACK_TOP);
	// Verify lazy flags from `add eax, 0x10` (0x12345678 + 0x10 = 0x12345688:
	// PF=1) materialized!
	assert_ne!(cpu.get_eflags() & crate::cpu::flags::PF, 0);
	assert_eq!(cpu.get_eflags() & crate::cpu::flags::ZF, 0);
	// LR must still point back to the trampoline so NT4 SEH leaf unwind reaches
	// CpuSimulationExFilter.
	ppc_ctx.lr = vm.lr;
	assert_eq!(ppc_ctx.lr, VM_EXIT_VA);
}

#[test]
fn jit_flush_range_only_invalidates_overlapping_blocks() {
	let mut mem = TestMem::new();
	mem.load(CODE_BASE, &[0x90, 0xC4, 0xC4, 0xFE, 0, 0, 0, 0, 0]);
	let mut code_buf = vec![0u32; 4096];
	let mut cache = JitCache::new(code_buf.as_mut_ptr(), VM_CODE_VA, code_buf.len());
	let helpers = JitHelpers {
		materialize_flags_code: VM_HELPER_MAT_FLAGS_VA,
		x87_code: VM_X87_VA,
		cmpxchg64_code: VM_CMPXCHG64_VA,
		syscall_code: 0,
		div64_code: VM_DIV64_VA,
	};
	let CompileOutcome::Block(buf) = compile_block(&mem, CODE_BASE, helpers) else {
		panic!("expected JIT block");
	};
	let gen0 = cache.generation();
	cache.install_block(buf, |_, _| {}).unwrap();
	assert!(cache.lookup(CODE_BASE).is_some());

	// Non-overlapping DLL map must keep existing blocks warm.
	cache.flush_range(0x2000_0000, 0x10000);
	assert_eq!(cache.generation(), gen0);
	assert!(cache.lookup(CODE_BASE).is_some());

	// Overlapping range invalidates cache and bumps generation.
	cache.flush_range(CODE_BASE, 0x100);
	assert_ne!(cache.generation(), gen0);
	assert!(cache.lookup(CODE_BASE).is_none());
}

#[test]
fn jit_shift_zero_count_pushad_popad_leave_and_flags() {
	// Tests CL=0 shift flag preservation, 8-bit SAR, PUSHAD/POPAD, LEAVE,
	// LAHF/SAHF, CLC/STC/CMC/STD/CLD, SBB borrow propagation, and MUL/IMUL.
	let code: &[u8] = &[
		0xF9, // stc (CF=1)
		0x31, 0xC9, // xor ecx, ecx (CL=0, CF=0)
		0xF9, // stc (CF=1)
		0xB8, 0x80, 0x00, 0x00, 0x00, // mov eax, 0x80
		0xD2, 0xE0, // shl al, cl (CL=0 -> MUST preserve CF=1!)
		0x9F, // lahf (captures CF=1 in AH)
		0xC0, 0xF8, 0x02, // sar al, 2 (0x80 -> 0xE0 signed!)
		0x19, 0xC0, // sbb eax, eax
		0xB8, 0x01, 0x00, 0x00, 0x80, // mov eax, 0x80000001
		0xBA, 0x03, 0x00, 0x00, 0x00, // mov edx, 3
		0xF7, 0xE2, // mul edx (EDX:EAX = 0x1_8000_0003, CF=1, OF=1)
		0x60, // pushad
		0x31, 0xC0, // xor eax, eax
		0x31, 0xDB, // xor ebx, ebx
		0x61, // popad (restores all regs)
		0x55, // push ebp
		0x89, 0xE5, // mov ebp, esp
		0x83, 0xEC, 0x10, // sub esp, 16
		0xC9, // leave
		0xFD, // std
		0xF5, // cmc
		0xFC, // cld
	];
	assert_matches_interp(code, |_, _| {});
}

#[test]
fn jit_mxcsr_floor_rounding_falls_back_cleanly() {
	// Sets MXCSR floor rounding (0x3F80), executes addsd/cvtsd2si/cvttsd2si,
	// verifying the JIT bails to Tier 0 for non-default MXCSR rounding.
	let code: &[u8] = &[
		0x0F, 0xAE, 0x15, 0x00, 0x20, 0x00, 0x00, // ldmxcsr [0x2000] (floor: 0x3F80)
		0xF2, 0x0F, 0x10, 0x05, 0x08, 0x20, 0x00, 0x00, // movsd xmm0, [0x2008] (-2.25)
		0xF2, 0x0F, 0x58, 0x05, 0x10, 0x20, 0x00, 0x00, // addsd xmm0, [0x2010] (-0.1)
		0xF2, 0x0F, 0x2D, 0xC0, // cvtsd2si eax, xmm0 -> floor(-2.35) = -3
		0xF2, 0x0F, 0x2C, 0xD8, // cvttsd2si ebx, xmm0 -> trunc(-2.35) = -2
	];
	assert_matches_interp(code, |_, mem| {
		mem.write_u32(0x2000, 0x3F80);
		mem.write_u64(0x2008, (-2.25f64).to_bits());
		mem.write_u64(0x2010, (-0.1f64).to_bits());
	});
}

#[test]
fn jit_unaligned_memory_matches_interpreter() {
	// Exercises 16-bit and 32-bit loads, stores, and read-modify-write across
	// every alignment offset including 8-byte boundary straddles (+6, +7).
	let code: &[u8] = &[
		0xBE, 0x00, 0x20, 0x00, 0x00, // mov esi, 0x2000
		0x8B, 0x46, 0x01, // mov eax, [esi+1]
		0x8B, 0x5E, 0x02, // mov ebx, [esi+2]
		0x8B, 0x4E, 0x06, // mov ecx, [esi+6] (straddles 8-byte boundary)
		0x8B, 0x56, 0x07, // mov edx, [esi+7]
		0x89, 0x4E, 0x16, // mov [esi+0x16], ecx (straddles 8-byte boundary)
		0x89, 0x56, 0x11, // mov [esi+0x11], edx
		0xFF, 0x46, 0x16, // inc dword ptr [esi+0x16]
		0x66, 0x8B, 0x7E, 0x03, // mov di, [esi+3]
		0x66, 0x89, 0x7E, 0x1D, // mov [esi+0x1D], di
		0x83, 0xEC, 0x02, // sub esp, 2 (2-byte-aligned stack)
		0x51, // push ecx
		0x58, // pop eax
		0x83, 0xC4, 0x02, // add esp, 2
		0x03, 0x46, 0x16, // add eax, [esi+0x16]
	];
	assert_matches_interp(code, |_, mem| {
		for i in 0..16u32 {
			mem.write_u8(0x2000 + i, 0x11u8.wrapping_mul((i + 1) as u8));
		}
	});
}

#[test]
fn jit_cache_install_pads_to_8_bytes_and_flush_clears_old_code() {
	let mut buf = vec![0xDEAD_BEEFu32; 64];
	let mut cache = JitCache::new(buf.as_mut_ptr(), 0x2000_0000, buf.len());

	let block = crate::jit::compile::CompiledBlockBuf {
		dispatch: None,
		ic_slot: None,
		carry_fixups: Vec::new(),
		entry_eip: 0x1000,
		end_eip: 0x1005,
		cold_offset: 3,
		code: vec![0x3860_0001, 0x3880_0002, 0x4E80_0420], // 3 words (odd)
		faults: Vec::new(),
		chain_slots: Vec::new(),
	};
	let entry = cache
		.install_block(block, |_, _| {})
		.expect("block installs");
	assert_eq!(entry & 7, 0);
	assert_eq!(cache.code_slice().len(), 4);
	assert_eq!(cache.code_slice()[3], 0x6000_0000);

	cache.flush_all();
	assert_eq!(&buf[0..4], &[0x6000_0000; 4]);
}

#[test]
fn jit_lock_atomics_and_memory_bt() {
	// Exercises 32-bit LOCK atomics (matching WINTDLL RtlEnterCriticalSection /
	// RtlLeaveCriticalSection) plus XADD, CMPXCHG (hit + miss), XCHG, and
	// memory-operand BT/BTS/BTR/BTC against Tier 0.
	#[rustfmt::skip]
	let code: &[u8] = &[
		0xBA, 0x00, 0x20, 0x00, 0x00, // mov edx, 0x2000
		0xF9,                         // stc (verify LOCK INC/DEC preserve CF)
		0xF0, 0xFF, 0x42, 0x04,       // lock inc dword ptr [edx+4] (-1 -> 0, ZF=1, CF=1)
		0x75, 0x02,                   // jne +2
		0xB0, 0x11,                   // mov al, 0x11
		0xF0, 0xFF, 0x4A, 0x04,       // lock dec dword ptr [edx+4] (0 -> -1, SF=1, CF=1)
		0x7D, 0x02,                   // jge +2
		0xB4, 0x22,                   // mov ah, 0x22
		0xB9, 0x05, 0x00, 0x00, 0x00, // mov ecx, 5
		0xF0, 0x0F, 0xC1, 0x4A, 0x08, // lock xadd [edx+8], ecx (10 -> 15, ecx=10)
		0xB8, 0x0F, 0x00, 0x00, 0x00, // mov eax, 15
		0xBB, 0x2A, 0x00, 0x00, 0x00, // mov ebx, 42
		0xF0, 0x0F, 0xB1, 0x5A, 0x08, // lock cmpxchg [edx+8], ebx (hit: [edx+8]=42, ZF=1)
		0xF0, 0x0F, 0xB1, 0x4A, 0x08, // lock cmpxchg [edx+8], ecx (miss: eax=42, ZF=0)
		0x87, 0x5A, 0x0C,             // xchg [edx+12], ebx
		0xBE, 0x25, 0x00, 0x00, 0x00, // mov esi, 37 (dword +1, bit 5)
		0x0F, 0xAB, 0x72, 0x10,       // bts [edx+0x10], esi
		0x0F, 0xA3, 0x72, 0x10,       // bt  [edx+0x10], esi (CF=1)
		0x0F, 0xBA, 0x72, 0x14, 0x05, // btr dword ptr [edx+0x14], 5
	];
	assert_matches_interp(code, |_, mem| {
		mem.write_u32(0x2004, u32::MAX); // LockCount = -1
		mem.write_u32(0x2008, 10);
		mem.write_u32(0x200C, 0x1234_5678);
		mem.write_u32(0x2010, 0);
		mem.write_u32(0x2014, 0);
	});
}

#[test]
fn jit_narrow_test_and_cmp_loop() {
	// BYOND 334 commonly branches on a byte return value and compares a
	// word-sized field to AX. Run both patterns through patched chains.
	let code: &[u8] = &[
		0xBB, 0, 0x20, 0, 0, // mov ebx, 0x2000
		0xB9, 0x2C, 1, 0, 0, // mov ecx, 300
		0x84, 0xC0, // test al, al
		0x74, 8, // je done
		0x66, 0x39, 0x43, 4, // cmp word ptr [ebx+4], ax
		0x72, 2, // jb done
		0xB2, 1, // mov dl, 1
		0xE2, 0xF2, // done: loop test
	];
	let setup = |cpu: &mut CpuState, mem: &mut TestMem| {
		cpu.regs[REG_EAX] = 0xABCD_8001;
		mem.write_u16(0x2004, 0x7FFF);
	};
	assert_matches_interp(code, setup);
	let (_, _, _, count) = run_jit_vm(code, setup);
	assert!(count < 40 * 300, "unexpected PPC instruction count {count}");
}

#[test]
fn jit_narrow_cmp_test_preserve_flags_on_both_paths() {
	for (op, branch) in [
		(&[0x38, 0xC4][..], 0x7C),         // cmp ah, al / jl
		(&[0x38, 0xC4], 0x76),             // cmp ah, al / jbe
		(&[0x66, 0x83, 0xF8, 0xFF], 0x7D), // cmp ax, -1 / jge
		(&[0x66, 0x83, 0xF8, 0xFF], 0x74), // cmp ax, -1 / je
		(&[0x84, 0xE4], 0x78),             // test ah, ah / js
		(&[0x66, 0xA9, 0x01, 0x80], 0x7F), // test ax, 0x8001 / jg
		(&[0x66, 0xA9, 0x01, 0x80], 0x75), // test ax, 0x8001 / jne
	] {
		let mut code = op.to_vec();
		code.extend_from_slice(&[
			branch, 2, // skip mov
			0xB2, 1, // mov dl, 1
			0x0F, 0x90, 0xC1, // seto cl
			0x0F, 0x92, 0xC5, // setb ch
		]);
		for ax in [0, 1, 0x7F80, 0x807F, 0x8000, 0xFFFF] {
			assert_matches_interp(&code, |cpu, _| cpu.regs[REG_EAX] = 0xABCD_0000 | ax);
		}
	}
}

#[test]
fn jit_stack_argument_run_shares_one_guard() {
	let mut mem = TestMem::new();
	mem.load(CODE_BASE, &[
		0x56, 0x57, 0x50, 0x53, // push esi, edi, eax, ebx
		0xE8, 0x10, 0, 0, 0, // call rel32
	]);
	let CompileOutcome::Block(block) = compile_block(&mem, CODE_BASE, JitHelpers::default()) else {
		panic!("expected a JIT block");
	};
	assert_eq!(block.faults.len(), 5);
	assert!(block.code.len() <= 32);
}

fn offline_block(mem: &mut TestMem, code: &[u8]) -> CompiledBlockBuf {
	struct Offline(Vec<usize>);
	impl BlockTarget for Offline {
		const WOWPPC: bool = true;
		const OFFLINE: bool = true;

		fn helper(&mut self, pos: usize) {
			self.0.push(pos);
		}
	}
	mem.load(CODE_BASE, code);
	mem.load(CODE_BASE + code.len() as u32, &[0xCC]);
	let mut target = Offline(Vec::new());
	let CompileOutcome::Block(mut block) =
		compile_for(mem, CODE_BASE, JitHelpers::default(), &mut target)
	else {
		panic!("expected a precompiled block");
	};
	for pos in target.0 {
		if block.code[pos] == 0x4800_0001 {
			continue;
		}
		let addr = match block.code[pos + 1] as u16 {
			0 => VM_HELPER_MAT_FLAGS_VA,
			1 => VM_X87_VA,
			2 => VM_CMPXCHG64_VA,
			3 => VM_SYSCALL_VA,
			4 => VM_DIV64_VA,
			_ => panic!("unknown helper"),
		};
		block.code[pos] |= addr >> 16;
		block.code[pos + 1] = (block.code[pos + 1] & !0xffff) | (addr & 0xffff);
	}
	block
}

fn compile_both(code: &[u8]) -> [CompiledBlockBuf; 2] {
	let mut mem = TestMem::new();
	let offline = offline_block(&mut mem, code);
	let CompileOutcome::Block(live) = compile_block(&mem, CODE_BASE, JitHelpers {
		materialize_flags_code: VM_HELPER_MAT_FLAGS_VA,
		x87_code: VM_X87_VA,
		cmpxchg64_code: VM_CMPXCHG64_VA,
		syscall_code: VM_SYSCALL_VA,
		div64_code: VM_DIV64_VA,
	}) else {
		panic!("expected native block");
	};
	[live, offline]
}

#[test]
fn offline_stack_arguments_share_one_guard() {
	let mut mem = TestMem::new();
	// BYOND forwards successive arguments using the same displacement as
	// each PUSH moves ESP. Keep the register copy and both forms of PUSH.
	let code = [
		0x8B, 0x54, 0x24, 16, // mov edx,[esp+16]
		0x89, 0xD1, // mov ecx,edx
		0x51, // push ecx
		0x8B, 0x54, 0x24, 16,   // mov edx,[esp+16]
		0x52, // push edx
		0xFF, 0x74, 0x24, 16, // push [esp+16]
		0x89, 0x64, 0x24, 0xFC, // mov [esp-4],esp
	];
	let block = offline_block(&mut mem, &code);
	let CompileOutcome::Block(live) = compile_block(&mem, CODE_BASE, JitHelpers::default()) else {
		panic!("expected a live block");
	};
	for compiled in [&block, &live] {
		assert_eq!(
			compiled.code[..compiled.cold_offset]
				.iter()
				.filter(|&&op| op >> 26 == 28)
				.count(),
			1
		); // single andi. guard shared across all stack arguments
		assert_eq!(compiled.faults.len(), 7);
		assert!(compiled.cold_offset <= 22);
	}
	for compiled in [&block, &live] {
		let mut mem = TestMem::new();
		for i in 1..=4 {
			mem.write_u32(STACK_TOP + i * 4, i);
		}
		let mut vm = PpcVm::default();
		let mut cpu = CpuState::new(STACK_TOP, TEB_ADDR);
		let VmStop::Exit(exit) = vm.run(VM_CODE_VA, &mut cpu, &mut mem, &compiled.code, &[]) else {
			panic!("unexpected stack fault");
		};
		assert_eq!(exit.next_eip, CODE_BASE + code.len() as u32);
		assert_eq!(cpu.regs[REG_ESP], STACK_TOP - 12);
		assert_eq!(mem.read_u32(STACK_TOP - 4), 4);
		assert_eq!(mem.read_u32(STACK_TOP - 8), 3);
		assert_eq!(mem.read_u32(STACK_TOP - 12), 2);
		assert_eq!(mem.read_u32(STACK_TOP - 16), STACK_TOP - 12);
	}
}

#[test]
fn offline_stack_offsets_wrap_and_keep_irregular_operands() {
	for (op, esp, addr) in [
		(&[0x8B, 0x44, 0x24, 4][..], u32::MAX - 3, 0), // [esp+4] wraps
		(&[0x8B, 0x44, 0x24, 1], STACK_TOP, STACK_TOP + 1), // unaligned [esp+1]
		(&[0x8B, 0x84, 0x24, 0, 0x80, 0, 0], 0xFFFF_8000, 0), // +32768
		(&[0x8B, 0x04, 0x8C], STACK_TOP, STACK_TOP + 12), // [esp+ecx*4]
		(&[0x64, 0x8B, 0x04, 0x24], 4, TEB_ADDR + 4),  // fs:[esp]
	] {
		let mut mem = TestMem::new();
		let block = offline_block(&mut mem, op);
		mem.write_u32(addr, 0xCAFEBABE);
		let mut cpu = CpuState::new(esp, TEB_ADDR);
		cpu.regs[crate::cpu::REG_ECX] = 3;
		let mut vm = PpcVm::default();
		let VmStop::Exit(exit) = vm.run(VM_CODE_VA, &mut cpu, &mut mem, &block.code, &[]) else {
			panic!("unexpected stack fault");
		};
		assert_eq!(exit.next_eip, CODE_BASE + op.len() as u32);
		assert_eq!(cpu.regs[REG_EAX], 0xCAFE_BABE);
	}
}

#[test]
fn offline_relocated_globals_use_signed_displacements() {
	use iced_x86::OpKind;

	#[derive(Default)]
	struct Globals(Vec<usize>);
	impl BlockTarget for Globals {
		const WOWPPC: bool = true;
		const OFFLINE: bool = true;

		fn relocated(&self, _: u32, kind: OpKind) -> bool {
			kind == OpKind::Memory
		}
		fn rebase(&mut self, word: usize) {
			self.0.push(word);
		}
	}

	let mut mem = TestMem::new();
	mem.load(CODE_BASE, &[
		0xA1, 0xFC, 0xFF, 0, 0x10, // mov eax,[0x1000fffc]
		0xA3, 4, 0, 0, 0x10, // mov [0x10000004],eax
		0xCC,
	]);
	let mut target = Globals::default();
	let CompileOutcome::Block(mut block) =
		compile_for(&mem, CODE_BASE, JitHelpers::default(), &mut target)
	else {
		panic!("expected a precompiled block");
	};
	assert_eq!(target.0[..2], [0, 2]);
	assert_eq!(block.faults.len(), 2);
	// Rebase from 0x10000000 to 0x10000.
	for i in target.0.into_iter().take(2) {
		let hi = &mut block.code[i];
		*hi = (*hi & !0xFFFF) | u32::from((*hi as u16).wrapping_sub(0x0FFF));
	}
	mem.ram.resize(0x20000, 0);
	mem.write_u32(0x1FFFC, 123);
	let mut cpu = CpuState::new(STACK_TOP, TEB_ADDR);
	let mut vm = PpcVm::default();
	let VmStop::Exit(_) = vm.run(VM_CODE_VA, &mut cpu, &mut mem, &block.code, &[]) else {
		panic!("unexpected fault");
	};
	assert_eq!(cpu.regs[REG_EAX], 123);
	assert_eq!(mem.read_u32(0x10004), 123);
}

#[test]
fn offline_stack_moves_invalidate_alignment_on_esp_or_sp_writes() {
	for transfer in [
		&[0x8B, 0x64, 0x24, 4][..], // mov esp,[esp+4]
		&[0x66, 0xBC, 1, 0x30],     // mov sp,0x3001
		&[0x89, 0xC4],              // mov esp,eax
	] {
		let mut code = vec![0x50]; // push eax
		code.extend_from_slice(transfer);
		code.push(0x50); // push eax at the new stack pointer
		let mut mem = TestMem::new();
		let block = offline_block(&mut mem, &code);
		mem.write_u32(STACK_TOP, 0x3001);
		let mut cpu = CpuState::new(STACK_TOP, TEB_ADDR);
		cpu.regs[REG_EAX] = 0x3001;
		let mut vm = PpcVm::default();
		let VmStop::Exit(exit) = vm.run(VM_CODE_VA, &mut cpu, &mut mem, &block.code, &[]) else {
			panic!("unexpected stack fault");
		};
		assert_eq!(exit.reason, EXIT_INTERPRET);
		assert_eq!(exit.next_eip, CODE_BASE + code.len() as u32 - 1);
		assert_eq!(cpu.regs[REG_ESP], 0x3001);
		assert_eq!(mem.read_u32(0x2FFD), 0);
	}
}

#[test]
fn offline_stack_faults_preserve_registers_and_ip() {
	const ESP: u32 = 0x000F_0004;
	for op in [
		&[0x8B, 0x04, 0x24][..],   // mov eax,[esp]
		&[0x89, 0x04, 0x24],       // mov [esp],eax
		&[0xFF, 0x34, 0x24],       // push [esp] faults reading the source
		&[0xFF, 0x74, 0x24, 0xF8], // push [esp-8] faults on the store
	] {
		let mut mem = TestMem::new();
		mem.ram.resize(0x000F_0000, 0);
		let block = offline_block(&mut mem, op);
		let mut vm = PpcVm::default();
		for offset in 1..=3 {
			let mut cpu = CpuState::new(ESP + offset, TEB_ADDR);
			let VmStop::Exit(exit) = vm.run(VM_CODE_VA, &mut cpu, &mut mem, &block.code, &[])
			else {
				panic!("unaligned operand accessed before guard");
			};
			assert_eq!(exit.reason, EXIT_INTERPRET);
			assert_eq!(exit.next_eip, CODE_BASE);
			assert_eq!(cpu.regs[REG_ESP], ESP + offset);
		}
		let mut cpu = CpuState::new(ESP, TEB_ADDR);
		cpu.regs[REG_EAX] = 123;
		let VmStop::Fault { iar } = vm.run(VM_CODE_VA, &mut cpu, &mut mem, &block.code, &[]) else {
			panic!("expected a fault");
		};
		assert_eq!(vm.gpr[x86_gpr(REG_ESP) as usize], ESP);
		assert_eq!(vm.gpr[x86_gpr(REG_EAX) as usize], 123);
		assert!(
			block
				.faults
				.iter()
				.any(|f| f.ppc_pc == iar - VM_CODE_VA && f.x86_eip == CODE_BASE)
		);
	}
}

#[test]
fn jit_stack_ops_match_at_each_alignment() {
	let code: &[u8] = &[
		0x54, 0x58, // push esp / pop eax
		0x9C, 0x9D, // pushfd / popfd
		0x68, 0x12, 0x10, 0, 0, // push 0x1012
		0xFF, 0x34, 0x24, // push [esp]
		0xFF, 0x14, 0x24, // call [esp]
		0x5A, // pop edx
		0xEB, 7, // jump past callee
		0x55, 0x89, 0xE5, 0xC9, // push ebp / mov ebp,esp / leave
		0xC2, 4, 0, // ret 4
	];
	for offset in 0..4 {
		assert_matches_interp(code, |cpu, _| cpu.regs[REG_ESP] -= offset);
	}
	assert_matches_interp(
		&[
			0x68, 1, 0x30, 0, 0, // push 0x3001
			0x5C, 0x54, 0x5B, // pop esp / push esp / pop ebx
			0xBD, 2, 0x20, 0, 0, // mov ebp,0x2002
			0xBC, 0, 0x40, 0, 0, // mov esp,0x4000
			0x50, 0xC9, 0x59, // push eax / leave / pop ecx
		],
		|_, _| {},
	);
}

#[test]
fn jit_stack_guard_precedes_operand_read_and_faults_keep_esp() {
	// PUSH and CALL both read an unmapped operand. Only aligned stacks
	// should reach that load. A register PUSH faults on the store instead.
	for (op, esp) in [
		(&[0xFF, 0x35, 0, 0, 0x0F, 0][..], STACK_TOP),
		(&[0xFF, 0x15, 0, 0, 0x0F, 0], STACK_TOP),
		(&[0x50], 0x000F_0004),
		(&[0x58], 0x000F_0000),
		(&[0xC3], 0x000F_0000),
	] {
		let mut mem = TestMem::new();
		mem.load(CODE_BASE, &[0x83, 0xC0, 1]); // add eax,1
		let ip = CODE_BASE + 3;
		mem.load(ip, op);
		mem.load(ip + op.len() as u32, &[0xCC]);
		let CompileOutcome::Block(block) = compile_block(&mem, CODE_BASE, JitHelpers::default())
		else {
			panic!("expected a JIT block");
		};
		let mut vm = PpcVm::default();
		let mut cpu = CpuState::new(esp + 1, TEB_ADDR);
		let VmStop::Exit(exit) = vm.run(VM_CODE_VA, &mut cpu, &mut mem, &block.code, &[]) else {
			panic!("operand accessed before stack guard");
		};
		assert_eq!(exit.reason, EXIT_INTERPRET);
		assert_eq!(exit.next_eip, ip);
		assert_eq!(cpu.regs[REG_ESP], esp + 1);
		assert_eq!(cpu.regs[REG_EAX], 1);

		let mut cpu = CpuState::new(esp, TEB_ADDR);
		let VmStop::Fault { iar } = vm.run(VM_CODE_VA, &mut cpu, &mut mem, &block.code, &[]) else {
			panic!("expected a fault");
		};
		assert_eq!(vm.gpr[x86_gpr(REG_ESP) as usize], esp);
		assert!(
			block
				.faults
				.iter()
				.any(|f| f.ppc_pc == iar - VM_CODE_VA && f.x86_eip == ip)
		);
	}
}

#[test]
fn jit_div32_matches_interpreter_with_signed_remainders_and_aliases() {
	use crate::cpu::{REG_ECX, REG_EDX};
	let neg = u32::MAX;
	let min = i32::MIN as u32;
	for (op, hi, lo, divisor) in [
		(0xF1, 0, u32::MAX, 3), // div ecx
		(0xF1, 0, 7, u32::MAX),
		(0xF1, 1, 19, 3), // wide dividend, valid quotient
		(0xF9, 0, 19, 4), // idiv ecx
		(0xF9, neg, (-19i32) as u32, 4),
		(0xF9, 0, 19, (-4i32) as u32),
		(0xF9, neg, min, 1),
		(0xF9, neg, min, min),
		(0xF9, 0, min, 2),               // positive 2^31, valid quotient
		(0xF0, 0, 17, 0),                // div eax
		(0xF8, neg, min, 0),             // idiv eax
		(0xFA, neg, (-19i32) as u32, 0), // idiv edx
	] {
		let code = [0x83, 0xFB, 1, 0xF7, op]; // cmp ebx,1 / div or idiv
		assert_matches_interp(&code, |cpu, _| {
			cpu.regs[REG_EAX] = lo;
			cpu.regs[REG_EDX] = hi;
			cpu.regs[REG_ECX] = divisor;
		});
	}
}

#[test]
fn jit_div32_guards_preserve_operands_and_fault_ip() {
	use crate::cpu::{INT_DIVIDE_ERROR, REG_ECX, REG_EDX, flags::CF};
	for (op, hi, lo, divisor, fast) in [
		(0xF1, 0, 19, 4, true),
		(0xF9, u32::MAX, (-19i32) as u32, 4, true),
		(0xF1, 0, 19, 0, false),
		(0xF9, 0, 19, 0, false),
		(0xF1, 4, 19, 4, false),
		(0xF9, 0, u32::MAX, 1, false),
		(0xF9, u32::MAX, i32::MIN as u32, u32::MAX, false),
	] {
		let mut mem = TestMem::new();
		mem.load(CODE_BASE, &[
			0x83, 0xFB, 1, // cmp ebx,1 (CF set)
			0xF7, op, // div or idiv ecx
			0x31, 0xDB, // xor ebx,ebx (must not kill CF on a fault)
			0xC4, 0xC4, 0xFE, 0, 0, 0, 0, 0,
		]);
		let CompileOutcome::Block(block) = compile_block(&mem, CODE_BASE, JitHelpers::default())
		else {
			panic!("expected a JIT block");
		};
		let mut vm = PpcVm::default();
		let mut cpu = CpuState::new(STACK_TOP, TEB_ADDR);
		cpu.regs[REG_EAX] = lo;
		cpu.regs[REG_EDX] = hi;
		cpu.regs[REG_ECX] = divisor;
		let before = cpu.regs;
		let VmStop::Exit(exit) = vm.run(VM_CODE_VA, &mut cpu, &mut mem, &block.code, &[]) else {
			panic!("unexpected PPC fault");
		};
		if fast {
			assert_eq!(exit.reason, EXIT_UNSIMULATE);
			continue;
		}
		assert_eq!(exit.reason, EXIT_INTERPRET);
		assert_eq!(exit.next_eip, CODE_BASE + 3);
		assert_eq!(cpu.regs, before);
		assert_ne!(cpu.get_eflags() & CF, 0);
		let mut host = MockHost::default();
		cpu.step(&mut mem, &mut host);
		assert_eq!(host.interrupts, [(INT_DIVIDE_ERROR, CODE_BASE + 3)]);
		assert_eq!(cpu.regs, before);
	}
}

#[test]
fn jit_indirect_dispatch_collisions_wrap_and_stop_at_empty_slot() {
	use crate::jit::{EXIT_DISPATCH, dispatch_index};

	let mut mem = TestMem::new();
	mem.load(CODE_BASE, &[0xFF, 0x24, 0x85, 0, 0x20, 0, 0]); // jmp [eax*4 + 0x2000]
	let mut code = vec![0; 512];
	let mut cache = JitCache::new(code.as_mut_ptr(), VM_CODE_VA, code.len());
	let compile = |mem: &TestMem| {
		let CompileOutcome::Block(block) = compile_block(mem, CODE_BASE, JitHelpers::default())
		else {
			panic!("expected compiled indirect branch or BOP");
		};
		block
	};
	let entry = cache.install_block(compile(&mem), |_, _| {}).unwrap();
	// Under wowppc, jmp [eax*4 + 0x2000] starts with an inline IC slot; latch
	// it on a separate dummy target so all three colliding targets below go
	// through the shared INDR global-table probe.
	if cfg!(feature = "wowppc") {
		let dummy = 0x2800u32;
		mem.write_u32(0x2000 + 12, dummy);
		mem.load(CODE_BASE, &[0xC4, 0xC4, 0xFE, 0, 0, 0, 0, 0]);
		let mut block = compile(&mem);
		block.entry_eip = dummy;
		block.end_eip = dummy + 8;
		let dummy_ppc = cache.install_block(block, |_, _| {}).unwrap();
		let mut cpu = CpuState::new(STACK_TOP, TEB_ADDR);
		cache.prepare_returns(&mut cpu);
		cpu.regs[REG_EAX] = 3;
		let dispatch =
			unsafe { core::slice::from_raw_parts(cache.dispatch_table_ptr(), DISPATCH_TABLE_LEN) };
		let VmStop::Exit(ex) =
			PpcVm::default().run(entry, &mut cpu, &mut mem, cache.code_slice(), dispatch)
		else {
			panic!("unexpected memory fault");
		};
		assert_eq!(ex.reason, EXIT_CHAIN);
		// Latch dummy, then feed 2 misses to dummy2 to freeze cold_miss -> INDR.
		cache.patch_chain_slot(
			cache.generation(),
			ex.payload as usize,
			dummy,
			dummy_ppc,
			|_, _| {},
		);
		for _ in 0..2 {
			cache.patch_chain_slot(
				cache.generation(),
				ex.payload as usize,
				dummy ^ 0x10,
				dummy_ppc,
				|_, _| {},
			);
		}
	}
	// Invert the XOR shift for three keys mapping to the final slot.
	let targets = [1, 2, 3].map(|i| {
		let key = i * DISPATCH_TABLE_LEN as u32 - 1;
		key ^ (key >> 12) ^ (key >> 24)
	});
	for (i, &addr) in targets.iter().enumerate() {
		assert_eq!(dispatch_index(addr), DISPATCH_TABLE_LEN - 1);
		mem.write_u32(0x2000 + 4 * i as u32, addr);
		if i < 2 {
			mem.load(CODE_BASE, &[0xC4, 0xC4, [0, 0xFE][i], 0, 0, 0, 0, 0]);
			let mut block = compile(&mem);
			block.entry_eip = addr;
			block.end_eip = addr + 8;
			let ppc = cache.install_block(block, |_, _| {}).unwrap();
			assert_eq!(cache.lookup(addr), Some(ppc));
		}
	}
	let dispatch =
		unsafe { core::slice::from_raw_parts(cache.dispatch_table_ptr(), DISPATCH_TABLE_LEN) };
	let mut vm = PpcVm::default();
	for (i, reason) in [EXIT_BOP, EXIT_UNSIMULATE, EXIT_DISPATCH]
		.into_iter()
		.enumerate()
	{
		let mut cpu = CpuState::new(STACK_TOP, TEB_ADDR);
		cpu.regs[REG_EAX] = i as u32;
		let VmStop::Exit(exit) = vm.run(entry, &mut cpu, &mut mem, cache.code_slice(), dispatch)
		else {
			panic!("unexpected memory fault");
		};
		assert_eq!(exit.reason, reason);
		if reason == EXIT_DISPATCH {
			assert_eq!(exit.next_eip, targets[i]);
		}
	}
	cache.flush_range(targets[1], 1);
	assert!(cache.lookup(targets[0]).is_none());
	assert!(cache.lookup(targets[1]).is_none());
}

#[cfg(feature = "wowppc")]
#[test]
fn jit_shared_data_only_translates_native_reads() {
	use iced_x86::{Decoder, DecoderOptions};

	for (bytes, expected) in [
		(&[0xF6, 5, 0xF0, 2, 0xFE, 0x7F, 2][..], Some(0xFFFF_E2F0)), // XP heap TEST
		(&[0x0F, 0xB6, 5, 0x2B, 0, 0xFE, 0x7F], Some(0xFFFF_E02B)),
		(&[0x0F, 0xB7, 5, 0x2B, 0, 0xFE, 0x7F], None), // overlaps ImageNumberLow
		(&[0xA1, 0xFD, 2, 0xFE, 0x7F], None),          // overlaps syscall gate
		(&[0xA1, 0xFE, 0x0F, 0xFE, 0x7F], None),       // crosses page
		(&[0xA3, 8, 0, 0xFE, 0x7F], None),             // store
		(&[0x64, 0xA1, 8, 0, 0xFE, 0x7F], None),       // FS
		(&[0x8D, 5, 8, 0, 0xFE, 0x7F], Some(0x7FFE_0008)), // LEA
	] {
		let mut instr = Decoder::new(32, bytes, DecoderOptions::NONE).decode();
		let accepted = super::compile::translate_shared_data(&mut instr);
		assert_eq!(accepted.then_some(instr.memory_displacement32()), expected);
	}
}

#[test]
fn jit_rep_strings_match_flags_and_partial_counts() {
	use crate::cpu::{
		REG_ECX, REG_EDI, REG_ESI,
		flags::{CF, DF, ZF},
	};

	for op in [0xA4, 0xA5, 0xAA, 0xAB, 0xA6, 0xAE] {
		for prefix in [0xF3, 0xF2] {
			if prefix == 0xF2 && !matches!(op, 0xA6 | 0xAE) {
				continue;
			}
			let code = [
				prefix, op, 0x0F, 0x92, 0xC2, // setb dl
				0x0F, 0x94, 0xC6, // sete dh
			];
			let mut mem = TestMem::new();
			mem.load(CODE_BASE, &code);
			mem.load(CODE_BASE + code.len() as u32, &[0xCC]);
			assert!(matches!(
				compile_block(&mem, CODE_BASE, JitHelpers::default()),
				CompileOutcome::Block(_)
			));
			for (count, offset, flags) in [
				(0, 0, CF | ZF),
				(1, 0, 0),
				(7, 0, CF),
				(6, 1, 0),
				(7, 0, DF),
			] {
				assert_matches_interp(&code, |cpu, mem| {
					cpu.eflags |= flags;
					cpu.regs[REG_EAX] = 0xDEAD_BEEF;
					cpu.regs[REG_ECX] = count;
					cpu.regs[REG_ESI] = 0x2000 + offset;
					cpu.regs[REG_EDI] = 0x3000 + offset;
					mem.load(0x2000, &[0xEF, 0x10, 0x90, 0xEF, 0x44]);
					mem.load(0x3000, &[0xEF, 0x10, 0xA0, 0xEF, 0]);
				});
			}
		}
	}
}

#[test]
fn jit_rep_scan_restarts_after_budget_and_stops_at_first_nul() {
	use crate::cpu::{REG_ECX, REG_EDI};

	assert_matches_interp(&[0xF2, 0xAE], |cpu, mem| {
		cpu.regs[REG_ECX] = u32::MAX;
		cpu.regs[REG_EDI] = 0x2000;
		mem.ram[0x2000..0x3400].fill(1);
	});
}

#[test]
fn jit_rep_copy_fault_keeps_first_uncommitted_element() {
	use crate::cpu::{REG_ECX, REG_EDI, REG_ESI};
	let mut mem = TestMem::new();
	mem.load(CODE_BASE, &[0xF3, 0xA4, 0xCC]); // rep movsb
	let CompileOutcome::Block(block) = compile_block(&mem, CODE_BASE, JitHelpers::default()) else {
		panic!("expected compiled REP MOVSB");
	};
	let mut cpu = CpuState::new(STACK_TOP, TEB_ADDR);
	cpu.regs[REG_ECX] = 4;
	cpu.regs[REG_ESI] = 0x2000;
	cpu.regs[REG_EDI] = 0x000E_FFFE;
	mem.ram.resize(0x000F_0000, 0);
	mem.load(0x2000, &[1, 2, 3, 4]);
	let mut vm = PpcVm::default();
	let VmStop::Fault { iar } = vm.run(VM_CODE_VA, &mut cpu, &mut mem, &block.code, &[]) else {
		panic!("expected fault");
	};
	assert!(
		block
			.faults
			.iter()
			.any(|f| f.ppc_pc == iar - VM_CODE_VA && f.x86_eip == CODE_BASE)
	);
	assert_eq!(&mem.ram[0x000E_FFFE..], &[1, 2]);
	assert_eq!(vm.gpr[x86_gpr(REG_ECX) as usize], 2);
	assert_eq!(vm.gpr[x86_gpr(REG_ESI) as usize], 0x2002);
	assert_eq!(vm.gpr[x86_gpr(REG_EDI) as usize], 0x000F_0000);
}

#[test]
fn packed_x87_compare_matches_interpreter_and_retains_fault_state() {
	use crate::aot::{
		blocks::{BlockHelpers, BlockTable, encode::pack},
		compile_blocks::OfflineBlock,
	};

	#[derive(Default)]
	struct Target(Vec<u16>);
	impl BlockTarget for Target {
		const WOWPPC: bool = true;
		const OFFLINE: bool = true;
		fn helper(&mut self, word: usize) {
			self.0.push(word as u16);
		}
	}
	let mut mem = TestMem::new();
	mem.load(CODE_BASE, &[
		0xD9, 0x44, 0x24, 4, // fld dword [esp+4]
		0xD8, 0x19, // fcomp dword [ecx]
		0xDF, 0xE0, // fnstsw ax
		0xCC,
	]);
	let mut target = Target::default();
	let CompileOutcome::Block(block) =
		compile_for(&mem, CODE_BASE, JitHelpers::default(), &mut target)
	else {
		panic!("expected native x87 block")
	};
	assert_eq!(block.end_eip, CODE_BASE + 8);
	assert_eq!(target.0.len(), 2);
	let (bytes, count) = pack(
		&[OfflineBlock {
			block,
			helpers: target.0,
			rebases: vec![],
		}],
		0,
	);
	assert_eq!(count, 1);
	let mut table = unsafe { BlockTable::new(&bytes) }.unwrap();
	let helpers = BlockHelpers {
		materialize_flags: VM_HELPER_MAT_FLAGS_VA,
		x87: VM_X87_VA,
		cmpxchg64: VM_CMPXCHG64_VA,
		syscall: VM_SYSCALL_VA,
		div64: VM_DIV64_VA,
	};
	let block = table
		.lookup(CODE_BASE, 0, MEM_SIZE as u32, 0, helpers)
		.unwrap();
	let compare_state = |cpu: &CpuState, reference: &CpuState| {
		assert_eq!(cpu.eip, reference.eip);
		assert_eq!(cpu.regs, reference.regs);
		assert_eq!(cpu.get_eflags(), reference.get_eflags());
		assert_eq!(cpu.tsc, reference.tsc);
		let (a, b) = (&cpu.fpu, &reference.fpu);
		assert_eq!(a.regs, b.regs);
		assert_eq!(a.tags, b.tags);
		assert_eq!((a.top, a.cw, a.sw_flags), (b.top, b.cw, b.sw_flags));
		assert_eq!(
			(a.fip, a.fcs, a.fop, a.fdp, a.fds, a.cr0_npx_state),
			(b.fip, b.fcs, b.fop, b.fdp, b.fds, b.cr0_npx_state),
		);
	};
	for &(a, b) in &[
		(0.0, -0.0),
		(1.25, -1.0),
		(-3.0, 4.0),
		(f32::INFINITY, 0.0),
		(f32::from_bits(1), f32::NAN),
		(f32::from_bits(0x7F80_0001), 0.0),
	] {
		mem.write_u32(STACK_TOP + 4, a.to_bits());
		mem.write_u32(0x3001, b.to_bits());
		let mut reference = CpuState::new(STACK_TOP, TEB_ADDR);
		let mut cpu = CpuState::new(STACK_TOP, TEB_ADDR);
		for c in [&mut reference, &mut cpu] {
			c.regs[1] = 0x3001;
			c.regs[REG_EAX] = 0xA5A5_0000;
			c.eip = CODE_BASE;
		}
		for _ in 0..3 {
			reference.step(&mut mem, &mut MockHost::default());
		}
		let VmStop::Exit(exit) =
			PpcVm::default().run(VM_CODE_VA, &mut cpu, &mut mem, &block.code, &[])
		else {
			panic!("unexpected fault")
		};
		assert_eq!(exit.next_eip, reference.eip);
		compare_state(&cpu, &reference);
	}
	mem.write_u32(STACK_TOP + 4, (-3.25f32).to_bits());
	let mut reference = CpuState::new(STACK_TOP, TEB_ADDR);
	let mut cpu = CpuState::new(STACK_TOP, TEB_ADDR);
	for c in [&mut reference, &mut cpu] {
		c.eip = CODE_BASE;
		c.regs[1] = 0x000F_0000;
		c.tsc = u64::MAX;
		c.fpu.push_bits(1 << 79);
	}
	reference.step(&mut mem, &mut MockHost::default());
	let mut vm = PpcVm::default();
	let VmStop::Fault { iar } = vm.run(VM_CODE_VA, &mut cpu, &mut mem, &block.code, &[]) else {
		panic!("expected fault on FCOMP")
	};
	assert_eq!(
		block
			.faults
			.iter()
			.find(|f| VM_CODE_VA + f.ppc_pc == iar)
			.unwrap()
			.x86_eip,
		CODE_BASE + 4
	);
	let ctx = ContextPpc {
		gpr: vm.gpr,
		iar: iar - VM_CODE_VA,
		// SAFETY: CONTEXT contains only numbers.
		..unsafe { core::mem::zeroed() }
	};
	// An external write between the fault and rollback must not change the
	// value already fetched by FLD.
	mem.write_u32(STACK_TOP + 4, f32::NAN.to_bits());
	assert!(rollback_from_ppc_context(&mut cpu, &ctx, &block.faults));
	compare_state(&cpu, &reference);
}

#[test]
fn wowppc_cmpxchg8b_lockstep_and_flags() {
	// Exercises LOCK CMPXCHG8B and unlocked CMPXCHG8B in both match and
	// mismatch cases, verifying ZF update, preservation of CF/PF/AF/SF/OF
	// across pending lazy flags, and raw 64-bit SNaN/word-order bit patterns.
	#[rustfmt::skip]
	let code: &[u8] = &[
		0xBF, 0x00, 0x20, 0x00, 0x00, // mov edi, 0x2000
		0xB8, 0x01, 0x00, 0x00, 0x00, // mov eax, 1
		0xBA, 0x00, 0x00, 0xF0, 0x7F, // mov edx, 0x7FF00000 (SNaN hi)
		0xBB, 0x04, 0x03, 0x02, 0x01, // mov ebx, 0x01020304
		0xB9, 0x08, 0x07, 0x06, 0x05, // mov ecx, 0x05060708
		0x6A, 0x01,                   // push 1
		0x5E,                         // pop esi
		0x83, 0xEE, 0x02,             // sub esi, 2 (lazy: CF=1, SF=1, AF=1, PF=1, ZF=0, OF=0)
		0xF0, 0x0F, 0xC7, 0x0F,       // lock cmpxchg8b qword ptr [edi] -> MATCH (ZF=1, others kept)
		0x75, 0x02,                   // jne +2 (not taken)
		0xB0, 0xAA,                   // mov al, 0xAA (causes next cmpxchg8b to miss)
		0x0F, 0xC7, 0x0F,             // cmpxchg8b qword ptr [edi] -> MISS (ZF=0, EDX:EAX=05060708:01020304)
		0x74, 0x02,                   // je +2 (not taken)
		0x83, 0xC6, 0x00,             // add esi, 0 (keep block alive)
		0xF0, 0x0F, 0xC7, 0x4F, 0x04, // lock cmpxchg8b qword ptr [edi+4] -> 4-byte aligned MISS
	];
	let setup = |_: &mut CpuState, mem: &mut TestMem| {
		mem.write_u32(0x2000, 1);
		mem.write_u32(0x2004, 0x7FF0_0000);
		mem.write_u32(0x2008, 0xDEAD_BEEF);
	};
	assert_matches_interp(code, setup);

	// Also verify offline packed block roundtrip compiles straight-line
	// CMPXCHG8B instructions natively into one block using helper slot 2.
	#[rustfmt::skip]
	let straight: &[u8] = &[
		0xBF, 0x00, 0x20, 0x00, 0x00, // mov edi, 0x2000
		0xB8, 0x01, 0x00, 0x00, 0x00, // mov eax, 1
		0xBA, 0x00, 0x00, 0xF0, 0x7F, // mov edx, 0x7FF00000
		0xBB, 0x04, 0x03, 0x02, 0x01, // mov ebx, 0x01020304
		0xB9, 0x08, 0x07, 0x06, 0x05, // mov ecx, 0x05060708
		0xF0, 0x0F, 0xC7, 0x0F,       // lock cmpxchg8b [edi] -> MATCH
		0xB0, 0xAA,                   // mov al, 0xAA
		0x0F, 0xC7, 0x0F,             // cmpxchg8b [edi] -> MISS
		0xF0, 0x0F, 0xC7, 0x4F, 0x04, // lock cmpxchg8b [edi+4] -> MISS
	];
	let mut mem = TestMem::new();
	setup(&mut CpuState::new(STACK_TOP, TEB_ADDR), &mut mem);
	let offline = offline_block(&mut mem, straight);
	assert_eq!(offline.end_eip, CODE_BASE + straight.len() as u32);
	let mut cpu = CpuState::new(STACK_TOP, TEB_ADDR);
	cpu.eip = CODE_BASE;
	let mut vm = PpcVm::default();
	let VmStop::Exit(_) = vm.run(VM_CODE_VA, &mut cpu, &mut mem, &offline.code, &[]) else {
		panic!("expected clean block exit");
	};
	assert_eq!(vm.cmpxchg64_calls, 3);
	assert_eq!(mem.read_u32(0x2000), 0x0102_0304);
	assert_eq!(mem.read_u32(0x2004), 0x0506_0708);
	assert_eq!(cpu.regs[REG_EAX], 0x0506_0708);
	assert_eq!(cpu.regs[2], 0xDEAD_BEEF); // EDX
}

#[test]
fn wowppc_cmpxchg8b_fault_rolls_back_via_helper_lr() {
	// Verify that a fault raised inside the kernel CMPXCHG64 helper (on both
	// an unmapped address and a read-only mismatch writeback) rolls back via
	// LR - 4 to the exact CMPXCHG8B EIP with all pre-fault registers and lazy
	// flags intact.
	#[rustfmt::skip]
	let code: &[u8] = &[
		0xB8, 0x11, 0x00, 0x00, 0x00, // mov eax, 0x11
		0xBA, 0x22, 0x00, 0x00, 0x00, // mov edx, 0x22
		0xBB, 0x33, 0x00, 0x00, 0x00, // mov ebx, 0x33
		0xB9, 0x44, 0x00, 0x00, 0x00, // mov ecx, 0x44
		0x83, 0xC0, 0x01,             // add eax, 1 (EAX=0x12, lazy PF=1, ZF=0)
		0xF0, 0x0F, 0xC7, 0x0E,       // lock cmpxchg8b [esi] (offset +23)
	];
	let fault_eip = CODE_BASE + 23;
	for (addr, ro) in [(0x0020_0000u32, None), (0x2000u32, Some(0x2000u32))] {
		let mut mem = TestMem::new();
		mem.write_u32(0x2000, 0x9999_9999);
		mem.write_u32(0x2004, 0x8888_8888);
		let block = offline_block(&mut mem, code);
		let mut code_buf = vec![0u32; 4096];
		let mut cache = JitCache::new(code_buf.as_mut_ptr(), VM_CODE_VA, code_buf.len());
		let entry = cache.install_block(block, |_, _| {}).unwrap();
		let dispatch_slice =
			unsafe { core::slice::from_raw_parts(cache.dispatch_table_ptr(), DISPATCH_TABLE_LEN) };
		let mut cpu = CpuState::new(STACK_TOP, TEB_ADDR);
		cpu.eip = CODE_BASE;
		cpu.regs[6] = addr; // ESI
		let mut vm = PpcVm {
			read_only: ro,
			..PpcVm::default()
		};
		let VmStop::Fault { iar } = vm.run(
			entry,
			&mut cpu,
			&mut mem,
			cache.code_slice(),
			dispatch_slice,
		) else {
			panic!("expected fault for addr={addr:#x} ro={ro:?}");
		};
		assert!((VM_CMPXCHG64_VA..VM_CMPXCHG64_END).contains(&iar));
		let ctx = ContextPpc {
			fpr: vm.fpr,
			fpscr: 0.0,
			gpr: vm.gpr,
			cr: vm.cr,
			xer: 0,
			msr: 0,
			iar,
			lr: vm.lr,
			ctr: vm.ctr,
			context_flags: 0,
			fill: [0; 3],
			dr: [0; 8],
		};
		let helper_range = VM_CMPXCHG64_VA..VM_CMPXCHG64_END;
		assert!(rollback_from_ppc_context_with_helper(
			&mut cpu,
			&ctx,
			cache.faults(),
			core::slice::from_ref(&helper_range),
		));
		assert_eq!(cpu.eip, fault_eip);
		assert_eq!(cpu.regs[REG_EAX], 0x12);
		assert_eq!(cpu.regs[2], 0x22); // EDX untouched
		assert_eq!(cpu.regs[3], 0x33); // EBX untouched
		assert_eq!(cpu.regs[1], 0x44); // ECX untouched
		assert_ne!(cpu.get_eflags() & crate::cpu::flags::PF, 0);
		assert_eq!(cpu.get_eflags() & crate::cpu::flags::ZF, 0);
	}
}

#[test]
fn jit_cache_splits_hot_and_cold_pages_with_relocation_and_fault_rollback() {
	use crate::jit::cache::{CHUNK_WORDS, HOT_WORDS};

	// Block 1 (at CODE_BASE):
	//   push eax          (1 byte: cold stack-alignment guard -> cold exit)
	//   add ecx, 1        (3 bytes: dirty lazy flags to verify rollback)
	//   mov eax, [ebx+4]  (3 bytes: hot aligned lwz + cold unaligned byte loop)
	//   jmp block2        (5 bytes: chain slot to block 2)
	// Block 2 (at CODE_BASE + 0x20):
	//   pop edx           (1 byte)
	//   BOP_UNSIMULATE
	let block1_eip = CODE_BASE;
	let block2_eip = CODE_BASE + 0x20;
	let rel_b2 = (block2_eip as i32) - ((block1_eip + 1 + 3 + 3 + 5) as i32);
	let mut b1_bytes = vec![
		0x50, // push eax
		0x83, 0xC1, 0x01, // add ecx, 1
		0x8B, 0x43, 0x04, // mov eax, [ebx+4]
		0xE9,
	];
	b1_bytes.extend_from_slice(&rel_b2.to_le_bytes());
	let b2_bytes = [0x5A, 0xC4, 0xC4, crate::nt4::BOP_UNSIMULATE, 0, 0, 0, 0, 0];

	let mut mem = TestMem::new();
	mem.load(block1_eip, &b1_bytes);
	mem.load(block2_eip, &b2_bytes);
	mem.write_u32(0x2004, 0x1122_3344);
	mem.write_u32(0x2015, 0x5566_7788);

	let helpers = JitHelpers {
		materialize_flags_code: VM_HELPER_MAT_FLAGS_VA,
		x87_code: VM_X87_VA,
		cmpxchg64_code: VM_CMPXCHG64_VA,
		syscall_code: 0,
		div64_code: VM_DIV64_VA,
	};
	let CompileOutcome::Block(b1) = compile_block(&mem, block1_eip, helpers) else {
		panic!("expected block 1");
	};
	let CompileOutcome::Block(b2) = compile_block(&mem, block2_eip, helpers) else {
		panic!("expected block 2");
	};
	assert!(
		b1.cold_offset < b1.code.len(),
		"block 1 must have cold tail"
	);

	// Allocate two full 32 KiB super-chunks so JitCache enables hot/cold split.
	let mut code_buf = vec![0u32; 2 * CHUNK_WORDS];
	let mut cache = JitCache::new(code_buf.as_mut_ptr(), VM_CODE_VA, code_buf.len());
	let mut flushes = Vec::new();
	let entry1 = cache
		.install_block(b1, |ptr, bytes| {
			flushes.push((
				unsafe { ptr.offset_from(code_buf.as_ptr()) } as usize,
				bytes,
			));
		})
		.expect("install block 1");
	assert_eq!(entry1, VM_CODE_VA);
	assert_eq!(flushes.len(), 2, "must flush both hot and cold spans");
	assert_eq!(flushes[0].0, 0);
	assert_eq!(flushes[1].0, HOT_WORDS);

	let b2_hot_len = b2.cold_offset.next_multiple_of(2);
	let entry2 = cache.install_block(b2, |_, _| {}).expect("install block 2");
	assert!(entry2 > entry1 && entry2 < VM_CODE_VA + (HOT_WORDS * 4) as u32);
	cache.patch_chain_slot(cache.generation(), 0, block2_eip, entry2, |_, _| {});

	let dispatch =
		unsafe { core::slice::from_raw_parts(cache.dispatch_table_ptr(), DISPATCH_TABLE_LEN) };

	// 1. Aligned fast path: stays in hot pages and chains forward to block 2.
	let mut cpu = CpuState::new(STACK_TOP, TEB_ADDR);
	cpu.regs[REG_EAX] = 0xCAFE_0001;
	cpu.regs[1] = 10; // ECX
	cpu.regs[3] = 0x2000; // EBX (aligned)
	let mut vm = PpcVm::default();
	let VmStop::Exit(exit) = vm.run(entry1, &mut cpu, &mut mem, cache.code_slice(), dispatch)
	else {
		panic!("unexpected fault on aligned path");
	};
	assert_eq!(exit.reason, EXIT_UNSIMULATE);
	assert_eq!(cpu.regs[REG_EAX], 0x1122_3344);
	assert_eq!(cpu.regs[1], 11);
	assert_eq!(cpu.regs[2], 0xCAFE_0001); // EDX popped from stack
	assert_eq!(cpu.regs[REG_ESP], STACK_TOP);

	// 2. Unaligned load path: jumps from hot -> cold byte loop -> hot -> block
	//    2.
	let mut cpu = CpuState::new(STACK_TOP, TEB_ADDR);
	cpu.regs[REG_EAX] = 0xCAFE_0002;
	cpu.regs[1] = 20;
	cpu.regs[3] = 0x2011; // EBX (unaligned)
	let mut vm = PpcVm::default();
	let VmStop::Exit(exit) = vm.run(entry1, &mut cpu, &mut mem, cache.code_slice(), dispatch)
	else {
		panic!("unexpected fault on unaligned path");
	};
	assert_eq!(exit.reason, EXIT_UNSIMULATE);
	assert_eq!(cpu.regs[REG_EAX], 0x5566_7788);
	assert_eq!(cpu.regs[1], 21);
	assert_eq!(cpu.regs[2], 0xCAFE_0002);

	// 3. Cold exit path: unaligned ESP branches to cold EXIT_INTERPRET.
	let mut cpu = CpuState::new(STACK_TOP - 1, TEB_ADDR);
	let mut vm = PpcVm::default();
	let VmStop::Exit(exit) = vm.run(entry1, &mut cpu, &mut mem, cache.code_slice(), dispatch)
	else {
		panic!("unexpected fault on cold exit");
	};
	assert_eq!(exit.reason, EXIT_INTERPRET);
	assert_eq!(exit.next_eip, block1_eip);

	// 4. Fault rollback in BOTH hot aligned load AND cold unaligned byte loop.
	let mut fault_mem = TestMem::new();
	fault_mem.ram.resize(0x000F_0000, 0x55);
	for (ebx, expect_cold) in [(0x000F_0000u32 - 4, false), (0x000F_0000u32 - 7, true)] {
		let mut cpu = CpuState::new(STACK_TOP, TEB_ADDR);
		cpu.regs[REG_EAX] = 0xDEAD_BEEF;
		cpu.regs[1] = 0xFFFF_FFFF; // add ecx, 1 -> 0 (ZF=1, PF=1)
		cpu.regs[3] = ebx;
		let mut vm = PpcVm::default();
		let VmStop::Fault { iar } = vm.run(
			entry1,
			&mut cpu,
			&mut fault_mem,
			cache.code_slice(),
			dispatch,
		) else {
			panic!("expected fault for ebx={ebx:#x}");
		};
		let cold_va = VM_CODE_VA + (HOT_WORDS * 4) as u32;
		assert_eq!(
			iar >= cold_va,
			expect_cold,
			"iar={iar:#x} cold_va={cold_va:#x}"
		);
		let ctx = ContextPpc {
			gpr: vm.gpr,
			iar,
			lr: vm.lr,
			..unsafe { core::mem::zeroed() }
		};
		assert!(cache.rollback_context(&mut cpu, &ctx, &[]));
		assert_eq!(cpu.eip, block1_eip + 4, "exact faulting MOV EIP");
		assert_eq!(cpu.regs[REG_EAX], 0xDEAD_BEEF, "faulting dst untouched");
		assert_eq!(cpu.regs[1], 0);
		assert_ne!(cpu.get_eflags() & crate::cpu::flags::ZF, 0);
	}

	// 5. Verify chunk rollover into chunk 1 preserves hot/cold split and
	//    faults.
	let used_hot = ((entry2 - VM_CODE_VA) as usize / 4) + b2_hot_len;
	let filler_hot = HOT_WORDS - used_hot;
	let filler = CompiledBlockBuf {
		entry_eip: 0x9000,
		end_eip: 0x9004,
		cold_offset: filler_hot,
		code: vec![0x6000_0000; filler_hot],
		faults: Vec::new(),
		chain_slots: Vec::new(),
		dispatch: None,
		ic_slot: None,
		carry_fixups: Vec::new(),
	};
	assert!(cache.install_block(filler, |_, _| {}).is_some());
	let CompileOutcome::Block(mut b3) = compile_block(&mem, block1_eip, helpers) else {
		panic!("expected block 3");
	};
	b3.entry_eip = 0xA000;
	b3.end_eip = 0xA000 + b1_bytes.len() as u32;
	let entry3 = cache.install_block(b3, |_, _| {}).expect("roll to chunk 1");
	let chunk1_va = VM_CODE_VA + (CHUNK_WORDS * 4) as u32;
	assert_eq!(entry3, chunk1_va);
	let mut cpu = CpuState::new(STACK_TOP, TEB_ADDR);
	cpu.regs[3] = 0x000F_0000u32 - 7; // triggers cold byte-loop fault in chunk 1
	let mut vm = PpcVm::default();
	let VmStop::Fault { iar } = vm.run(
		entry3,
		&mut cpu,
		&mut fault_mem,
		cache.code_slice(),
		dispatch,
	) else {
		panic!("expected cold fault in chunk 1");
	};
	assert!(iar >= chunk1_va + (HOT_WORDS * 4) as u32);
	let ctx = ContextPpc {
		gpr: vm.gpr,
		iar,
		lr: vm.lr,
		..unsafe { core::mem::zeroed() }
	};
	assert!(cache.rollback_context(&mut cpu, &ctx, &[]));
	assert_eq!(cpu.eip, block1_eip + 4);
}
