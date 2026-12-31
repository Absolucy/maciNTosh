// SPDX-License-Identifier: GPL-2.0-only

use crate::cpu::{
	BopHost, CpuState, INT_BOUND, INT_BREAKPOINT, INT_DIVIDE_ERROR, INT_INVALID_OPCODE,
	INT_OVERFLOW, Memory, REG_EAX, REG_EBP, REG_EBX, REG_ECX, REG_EDI, REG_EDX, REG_ESI, REG_ESP,
	StepOutcome,
	alu::{self, Width},
	flags::{AF, ARITH_MASK, CF, DF, IF, OF, PF, SF, ZF, eval_cc, szp8},
};
use iced_x86::{Code, Instruction, MemorySize, Mnemonic, OpKind, Register};

impl CpuState {
	pub(crate) fn exec<M: Memory, H: BopHost>(
		&mut self,
		instr: &Instruction,
		mem: &mut M,
		host: &mut H,
	) -> StepOutcome {
		let next_eip = instr.next_ip32();
		let mnemonic = instr.mnemonic();

		match mnemonic {
			Mnemonic::Nop | Mnemonic::Pause => {
				self.eip = next_eip;
			}

			Mnemonic::Mov => {
				let val = self.read_op(instr, 1, mem);
				self.write_op(instr, 0, val, mem);
				self.eip = next_eip;
			}
			Mnemonic::Movzx => {
				let src_w = self.op_width(instr, 1);
				let val = self.read_op(instr, 1, mem) & src_w.mask();
				self.write_op(instr, 0, val, mem);
				self.eip = next_eip;
			}
			Mnemonic::Movsx => {
				let src_w = self.op_width(instr, 1);
				let val = src_w.sign_extend_i32(self.read_op(instr, 1, mem)) as u32;
				self.write_op(instr, 0, val, mem);
				self.eip = next_eip;
			}
			Mnemonic::Lea => {
				let ea = self.effective_addr(instr);
				self.write_op(instr, 0, ea, mem);
				self.eip = next_eip;
			}
			Mnemonic::Xchg => {
				let w = self.op_width(instr, 0);
				if w == Width::B32 && instr.op0_kind() == OpKind::Memory {
					let addr = self.linear_addr(instr);
					let rhs = self.read_op(instr, 1, mem);
					let old = mem.atomic_xchg32(addr, rhs);
					self.write_op(instr, 1, old, mem);
				} else if w == Width::B32 && instr.op1_kind() == OpKind::Memory {
					let addr = self.linear_addr(instr);
					let lhs = self.read_op(instr, 0, mem);
					let old = mem.atomic_xchg32(addr, lhs);
					self.write_op(instr, 0, old, mem);
				} else {
					let a = self.read_op(instr, 0, mem);
					let b = self.read_op(instr, 1, mem);
					self.write_op(instr, 0, b, mem);
					self.write_op(instr, 1, a, mem);
				}
				self.eip = next_eip;
			}
			Mnemonic::Bswap => {
				let reg = instr.op0_register();
				let val = self.read_reg(reg).swap_bytes();
				self.write_reg(reg, val);
				self.eip = next_eip;
			}
			Mnemonic::Xlatb => {
				let base = self.seg_base(instr.memory_segment());
				let idx = self.regs[REG_EBX].wrapping_add(self.regs[REG_EAX] & 0xFF);
				let v = mem.read_u8(base.wrapping_add(idx));
				self.write_reg(Register::AL, u32::from(v));
				self.eip = next_eip;
			}

			// Binary ALU
			Mnemonic::Add => {
				self.exec_alu_rmw(instr, mem, |w, a, b, fl| alu::add(w, a, b, false, fl));
				self.eip = next_eip;
			}
			Mnemonic::Adc => {
				self.exec_alu_rmw(instr, mem, |w, a, b, fl| {
					alu::add(w, a, b, (*fl & CF) != 0, fl)
				});
				self.eip = next_eip;
			}
			Mnemonic::Sub => {
				self.exec_alu_rmw(instr, mem, |w, a, b, fl| alu::sub(w, a, b, false, fl));
				self.eip = next_eip;
			}
			Mnemonic::Sbb => {
				self.exec_alu_rmw(instr, mem, |w, a, b, fl| {
					alu::sub(w, a, b, (*fl & CF) != 0, fl)
				});
				self.eip = next_eip;
			}
			Mnemonic::And => {
				self.exec_alu_rmw(instr, mem, |w, a, b, fl| alu::logic(w, a & b, fl));
				self.eip = next_eip;
			}
			Mnemonic::Or => {
				self.exec_alu_rmw(instr, mem, |w, a, b, fl| alu::logic(w, a | b, fl));
				self.eip = next_eip;
			}
			Mnemonic::Xor => {
				self.exec_alu_rmw(instr, mem, |w, a, b, fl| alu::logic(w, a ^ b, fl));
				self.eip = next_eip;
			}
			Mnemonic::Cmp => {
				let w = self.op_width(instr, 0);
				let a = self.read_op(instr, 0, mem);
				let b = self.read_op(instr, 1, mem);
				let mut fl = self.eflags;
				let _ = alu::sub(w, a, b, false, &mut fl);
				self.eflags = fl;
				self.eip = next_eip;
			}
			Mnemonic::Test => {
				let w = self.op_width(instr, 0);
				let a = self.read_op(instr, 0, mem);
				let b = self.read_op(instr, 1, mem);
				let mut fl = self.eflags;
				let _ = alu::logic(w, a & b, &mut fl);
				self.eflags = fl;
				self.eip = next_eip;
			}

			// Unary ALU
			Mnemonic::Inc => {
				self.exec_unary_rmw(instr, mem, alu::inc);
				self.eip = next_eip;
			}
			Mnemonic::Dec => {
				self.exec_unary_rmw(instr, mem, alu::dec);
				self.eip = next_eip;
			}
			Mnemonic::Neg => {
				self.exec_unary_rmw(instr, mem, alu::neg);
				self.eip = next_eip;
			}
			Mnemonic::Not => {
				self.exec_unary_rmw(instr, mem, |w, a, _| (!a) & w.mask());
				self.eip = next_eip;
			}

			// Atomic RMW instructions (used heavily by WIKRNL32 / WINTDLL)
			Mnemonic::Xadd => {
				let w = self.op_width(instr, 0);
				let src_reg = instr.op1_register();
				let delta = self.read_reg(src_reg);
				let old = if w == Width::B32 && instr.op0_kind() == OpKind::Memory {
					let addr = self.linear_addr(instr);
					let prev = mem.atomic_xadd32(addr, delta);
					let mut fl = self.eflags;
					let _ = alu::add(Width::B32, prev, delta, false, &mut fl);
					self.eflags = fl;
					prev
				} else {
					let dst = self.read_op(instr, 0, mem);
					let mut fl = self.eflags;
					let sum = alu::add(w, dst, delta, false, &mut fl);
					self.write_op(instr, 0, sum, mem);
					self.eflags = fl;
					dst
				};
				self.write_reg(src_reg, old);
				self.eip = next_eip;
			}
			Mnemonic::Cmpxchg => {
				let w = self.op_width(instr, 0);
				let acc_reg = match w {
					Width::B8 => Register::AL,
					Width::B16 => Register::AX,
					Width::B32 => Register::EAX,
				};
				let expected = self.read_reg(acc_reg);
				let new_val = self.read_op(instr, 1, mem);
				if w == Width::B32 && instr.op0_kind() == OpKind::Memory {
					let addr = self.linear_addr(instr);
					match mem.atomic_cmpxchg32(addr, expected, new_val) {
						Ok(cur) => {
							let mut fl = self.eflags;
							let _ = alu::sub(Width::B32, expected, cur, false, &mut fl);
							self.eflags = fl;
						}
						Err(cur) => {
							let mut fl = self.eflags;
							let _ = alu::sub(Width::B32, expected, cur, false, &mut fl);
							self.eflags = fl;
							self.write_reg(acc_reg, cur);
						}
					}
				} else {
					let cur = self.read_op(instr, 0, mem);
					let mut fl = self.eflags;
					let _ = alu::sub(w, expected, cur, false, &mut fl);
					self.eflags = fl;
					if cur == expected {
						self.write_op(instr, 0, new_val, mem);
					} else {
						self.write_reg(acc_reg, cur);
					}
				}
				self.eip = next_eip;
			}
			Mnemonic::Cmpxchg8b => {
				let addr = self.linear_addr(instr);
				let expected =
					u64::from(self.regs[REG_EAX]) | (u64::from(self.regs[REG_EDX]) << 32);
				let desired = u64::from(self.regs[REG_EBX]) | (u64::from(self.regs[REG_ECX]) << 32);
				match mem.atomic_cmpxchg64(addr, expected, desired) {
					Ok(_) => {
						self.eflags |= ZF;
					}
					Err(obs) => {
						self.regs[REG_EAX] = obs as u32;
						self.regs[REG_EDX] = (obs >> 32) as u32;
						self.eflags &= !ZF;
					}
				}
				self.eip = next_eip;
			}

			// Shifts & rotates
			Mnemonic::Shl | Mnemonic::Sal => {
				self.exec_shift(instr, mem, alu::shl);
				self.eip = next_eip;
			}
			Mnemonic::Shr => {
				self.exec_shift(instr, mem, alu::shr);
				self.eip = next_eip;
			}
			Mnemonic::Sar => {
				self.exec_shift(instr, mem, alu::sar);
				self.eip = next_eip;
			}
			Mnemonic::Rol => {
				self.exec_shift(instr, mem, alu::rol);
				self.eip = next_eip;
			}
			Mnemonic::Ror => {
				self.exec_shift(instr, mem, alu::ror);
				self.eip = next_eip;
			}
			Mnemonic::Rcl => {
				self.exec_shift(instr, mem, alu::rcl);
				self.eip = next_eip;
			}
			Mnemonic::Rcr => {
				self.exec_shift(instr, mem, alu::rcr);
				self.eip = next_eip;
			}
			Mnemonic::Shld => {
				let w = self.op_width(instr, 0);
				let dst = self.read_op(instr, 0, mem);
				let src = self.read_op(instr, 1, mem);
				let cnt = self.read_op(instr, 2, mem) as u8;
				let mut fl = self.eflags;
				let res = alu::shld(w, dst, src, cnt, &mut fl);
				self.write_op(instr, 0, res, mem);
				self.eflags = fl;
				self.eip = next_eip;
			}
			Mnemonic::Shrd => {
				let w = self.op_width(instr, 0);
				let dst = self.read_op(instr, 0, mem);
				let src = self.read_op(instr, 1, mem);
				let cnt = self.read_op(instr, 2, mem) as u8;
				let mut fl = self.eflags;
				let res = alu::shrd(w, dst, src, cnt, &mut fl);
				self.write_op(instr, 0, res, mem);
				self.eflags = fl;
				self.eip = next_eip;
			}

			// Multiply / Divide
			Mnemonic::Mul => {
				let w = self.op_width(instr, 0);
				let rhs = self.read_op(instr, 0, mem);
				match w {
					Width::B8 => {
						let prod = (self.regs[REG_EAX] & 0xFF) * (rhs & 0xFF);
						self.write_reg(Register::AX, prod);
						let co = if (prod >> 8) != 0 { CF | OF } else { 0 };
						self.eflags = (self.eflags & !ARITH_MASK) | co;
					}
					Width::B16 => {
						let prod = (self.regs[REG_EAX] & 0xFFFF) * (rhs & 0xFFFF);
						self.write_reg(Register::AX, prod & 0xFFFF);
						self.write_reg(Register::DX, prod >> 16);
						let co = if (prod >> 16) != 0 { CF | OF } else { 0 };
						self.eflags = (self.eflags & !ARITH_MASK) | co;
					}
					Width::B32 => {
						let prod = u64::from(self.regs[REG_EAX]) * u64::from(rhs);
						self.regs[REG_EAX] = prod as u32;
						self.regs[REG_EDX] = (prod >> 32) as u32;
						let co = if (prod >> 32) != 0 { CF | OF } else { 0 };
						self.eflags = (self.eflags & !ARITH_MASK) | co;
					}
				}
				self.eip = next_eip;
			}
			Mnemonic::Imul => {
				match instr.op_count() {
					1 => {
						let w = self.op_width(instr, 0);
						let rhs = self.read_op(instr, 0, mem);
						match w {
							Width::B8 => {
								let a = (self.regs[REG_EAX] as u8) as i8 as i16;
								let b = (rhs as u8) as i8 as i16;
								let prod = a * b;
								self.write_reg(Register::AX, prod as u16 as u32);
								let co = if i16::from(prod as i8) != prod {
									CF | OF
								} else {
									0
								};
								self.eflags = (self.eflags & !ARITH_MASK) | co;
							}
							Width::B16 => {
								let a = (self.regs[REG_EAX] as u16) as i16 as i32;
								let b = (rhs as u16) as i16 as i32;
								let prod = a * b;
								self.write_reg(Register::AX, (prod as u32) & 0xFFFF);
								self.write_reg(Register::DX, (prod as u32) >> 16);
								let co = if i32::from(prod as i16) != prod {
									CF | OF
								} else {
									0
								};
								self.eflags = (self.eflags & !ARITH_MASK) | co;
							}
							Width::B32 => {
								let prod =
									i64::from(self.regs[REG_EAX] as i32) * i64::from(rhs as i32);
								self.regs[REG_EAX] = prod as u32;
								self.regs[REG_EDX] = (prod >> 32) as u32;
								let co = if i64::from(prod as i32) != prod {
									CF | OF
								} else {
									0
								};
								self.eflags = (self.eflags & !ARITH_MASK) | co;
							}
						}
					}
					2 => {
						let w = self.op_width(instr, 0);
						let a = self.read_op(instr, 0, mem);
						let b = self.read_op(instr, 1, mem);
						let mut fl = self.eflags;
						let res = alu::imul_trunc(w, a, b, &mut fl);
						self.write_op(instr, 0, res, mem);
						self.eflags = fl;
					}
					3 => {
						let w = self.op_width(instr, 0);
						let a = self.read_op(instr, 1, mem);
						let b = self.read_op(instr, 2, mem);
						let mut fl = self.eflags;
						let res = alu::imul_trunc(w, a, b, &mut fl);
						self.write_op(instr, 0, res, mem);
						self.eflags = fl;
					}
					_ => {}
				}
				self.eip = next_eip;
			}
			Mnemonic::Div => {
				let w = self.op_width(instr, 0);
				let rhs = self.read_op(instr, 0, mem);
				match alu::div_unsigned(w, self.regs[REG_EAX], self.regs[REG_EDX], rhs) {
					Some((q, r)) => {
						match w {
							Width::B8 => {
								self.write_reg(Register::AL, q);
								self.write_reg(Register::AH, r);
							}
							Width::B16 => {
								self.write_reg(Register::AX, q);
								self.write_reg(Register::DX, r);
							}
							Width::B32 => {
								self.regs[REG_EAX] = q;
								self.regs[REG_EDX] = r;
							}
						}
						self.eip = next_eip;
					}
					None => {
						self.raise_trap(host, INT_DIVIDE_ERROR, false, 0);
					}
				}
			}
			Mnemonic::Idiv => {
				let w = self.op_width(instr, 0);
				let rhs = self.read_op(instr, 0, mem);
				match alu::div_signed(w, self.regs[REG_EAX], self.regs[REG_EDX], rhs) {
					Some((q, r)) => {
						match w {
							Width::B8 => {
								self.write_reg(Register::AL, q);
								self.write_reg(Register::AH, r);
							}
							Width::B16 => {
								self.write_reg(Register::AX, q);
								self.write_reg(Register::DX, r);
							}
							Width::B32 => {
								self.regs[REG_EAX] = q;
								self.regs[REG_EDX] = r;
							}
						}
						self.eip = next_eip;
					}
					None => {
						self.raise_trap(host, INT_DIVIDE_ERROR, false, 0);
					}
				}
			}

			// Sign extensions & BCD
			Mnemonic::Cbw => {
				let v = (self.regs[REG_EAX] as u8) as i8 as i16 as u16;
				self.write_reg(Register::AX, u32::from(v));
				self.eip = next_eip;
			}
			Mnemonic::Cwde => {
				let v = (self.regs[REG_EAX] as u16) as i16 as i32 as u32;
				self.regs[REG_EAX] = v;
				self.eip = next_eip;
			}
			Mnemonic::Cwd => {
				let sign = if (self.regs[REG_EAX] & 0x8000) != 0 {
					0xFFFF
				} else {
					0
				};
				self.write_reg(Register::DX, sign);
				self.eip = next_eip;
			}
			Mnemonic::Cdq => {
				self.regs[REG_EDX] = if (self.regs[REG_EAX] & 0x8000_0000) != 0 {
					0xFFFF_FFFF
				} else {
					0
				};
				self.eip = next_eip;
			}
			Mnemonic::Daa => {
				let mut fl = self.eflags;
				let res = alu::daa(self.regs[REG_EAX] as u8, &mut fl);
				self.write_reg(Register::AL, u32::from(res));
				self.eflags = fl;
				self.eip = next_eip;
			}
			Mnemonic::Das => {
				let mut fl = self.eflags;
				let res = alu::das(self.regs[REG_EAX] as u8, &mut fl);
				self.write_reg(Register::AL, u32::from(res));
				self.eflags = fl;
				self.eip = next_eip;
			}
			Mnemonic::Aaa => {
				let mut fl = self.eflags;
				let res = alu::aaa(self.regs[REG_EAX] as u16, &mut fl);
				self.write_reg(Register::AX, u32::from(res));
				self.eflags = fl;
				self.eip = next_eip;
			}
			Mnemonic::Aas => {
				let mut fl = self.eflags;
				let res = alu::aas(self.regs[REG_EAX] as u16, &mut fl);
				self.write_reg(Register::AX, u32::from(res));
				self.eflags = fl;
				self.eip = next_eip;
			}
			Mnemonic::Aam => {
				let base = instr.immediate8();
				let al = self.regs[REG_EAX] as u8;
				if let (Some(ah), Some(rem)) = (al.checked_div(base), al.checked_rem(base)) {
					self.write_reg(Register::AH, u32::from(ah));
					self.write_reg(Register::AL, u32::from(rem));
					self.eflags = (self.eflags & !(SF | ZF | PF)) | szp8(rem);
					self.eip = next_eip;
				} else {
					self.raise_trap(host, INT_DIVIDE_ERROR, false, 0);
				}
			}
			Mnemonic::Aad => {
				let base = instr.immediate8();
				let al = self.regs[REG_EAX] as u8;
				let ah = (self.regs[REG_EAX] >> 8) as u8;
				let res = al.wrapping_add(ah.wrapping_mul(base));
				self.write_reg(Register::AL, u32::from(res));
				self.write_reg(Register::AH, 0);
				self.eflags = (self.eflags & !(SF | ZF | PF)) | szp8(res);
				self.eip = next_eip;
			}

			// Bit test & scan
			Mnemonic::Bt | Mnemonic::Bts | Mnemonic::Btr | Mnemonic::Btc => {
				self.exec_bit_test(instr, mem, mnemonic);
				self.eip = next_eip;
			}
			Mnemonic::Bsf => {
				let w = self.op_width(instr, 1);
				let src = self.read_op(instr, 1, mem);
				let mut fl = self.eflags;
				if let Some(bit) = alu::bsf(w, src, &mut fl) {
					self.write_op(instr, 0, bit, mem);
				}
				self.eflags = fl;
				self.eip = next_eip;
			}
			Mnemonic::Bsr => {
				let w = self.op_width(instr, 1);
				let src = self.read_op(instr, 1, mem);
				let mut fl = self.eflags;
				if let Some(bit) = alu::bsr(w, src, &mut fl) {
					self.write_op(instr, 0, bit, mem);
				}
				self.eflags = fl;
				self.eip = next_eip;
			}

			// Stack ops
			Mnemonic::Push => {
				let val = self.read_op(instr, 0, mem);
				if instr.memory_size() == MemorySize::UInt16 {
					self.push16(mem, val as u16);
				} else {
					self.push32(mem, val);
				}
				self.eip = next_eip;
			}
			Mnemonic::Pop => {
				if instr.memory_size() == MemorySize::UInt16 {
					let val = u32::from(self.pop16(mem));
					// ESP is already incremented before destination EA
					// evaluation (Intel SDM).
					self.write_op(instr, 0, val, mem);
				} else {
					let val = self.pop32(mem);
					self.write_op(instr, 0, val, mem);
				}
				self.eip = next_eip;
			}
			Mnemonic::Pushad => {
				let old_esp = self.regs[REG_ESP];
				for val in [
					self.regs[REG_EAX],
					self.regs[REG_ECX],
					self.regs[REG_EDX],
					self.regs[REG_EBX],
					old_esp,
					self.regs[REG_EBP],
					self.regs[REG_ESI],
					self.regs[REG_EDI],
				] {
					self.push32(mem, val);
				}
				self.eip = next_eip;
			}
			Mnemonic::Popad => {
				let edi = self.pop32(mem);
				let esi = self.pop32(mem);
				let ebp = self.pop32(mem);
				let _skip_esp = self.pop32(mem);
				let ebx = self.pop32(mem);
				let edx = self.pop32(mem);
				let ecx = self.pop32(mem);
				let eax = self.pop32(mem);
				self.regs[REG_EDI] = edi;
				self.regs[REG_ESI] = esi;
				self.regs[REG_EBP] = ebp;
				self.regs[REG_EBX] = ebx;
				self.regs[REG_EDX] = edx;
				self.regs[REG_ECX] = ecx;
				self.regs[REG_EAX] = eax;
				self.eip = next_eip;
			}
			Mnemonic::Pusha => {
				let old_sp = self.regs[REG_ESP] as u16;
				for val in [
					self.regs[REG_EAX] as u16,
					self.regs[REG_ECX] as u16,
					self.regs[REG_EDX] as u16,
					self.regs[REG_EBX] as u16,
					old_sp,
					self.regs[REG_EBP] as u16,
					self.regs[REG_ESI] as u16,
					self.regs[REG_EDI] as u16,
				] {
					self.push16(mem, val);
				}
				self.eip = next_eip;
			}
			Mnemonic::Popa => {
				let di = u32::from(self.pop16(mem));
				let si = u32::from(self.pop16(mem));
				let bp = u32::from(self.pop16(mem));
				let _skip = self.pop16(mem);
				let bx = u32::from(self.pop16(mem));
				let dx = u32::from(self.pop16(mem));
				let cx = u32::from(self.pop16(mem));
				let ax = u32::from(self.pop16(mem));
				self.write_reg(Register::DI, di);
				self.write_reg(Register::SI, si);
				self.write_reg(Register::BP, bp);
				self.write_reg(Register::BX, bx);
				self.write_reg(Register::DX, dx);
				self.write_reg(Register::CX, cx);
				self.write_reg(Register::AX, ax);
				self.eip = next_eip;
			}
			Mnemonic::Pushfd => {
				self.push32(mem, self.get_eflags() & !0x0003_0000);
				self.eip = next_eip;
			}
			Mnemonic::Popfd => {
				let val = self.pop32(mem);
				self.set_eflags(val);
				self.eip = next_eip;
			}
			Mnemonic::Pushf => {
				self.push16(mem, self.get_eflags() as u16);
				self.eip = next_eip;
			}
			Mnemonic::Popf => {
				let low = u32::from(self.pop16(mem));
				let cur = self.get_eflags();
				self.set_eflags((cur & !0xFFFF) | low);
				self.eip = next_eip;
			}
			Mnemonic::Enter => {
				let alloc_size = u32::from(instr.immediate16());
				let nesting = instr.immediate8_2nd() & 0x1F;
				self.push32(mem, self.regs[REG_EBP]);
				let frame_temp = self.regs[REG_ESP];
				if nesting > 0 {
					let mut ebp = self.regs[REG_EBP];
					for _ in 1..nesting {
						ebp = ebp.wrapping_sub(4);
						let ptr = mem.read_u32(ebp);
						self.push32(mem, ptr);
					}
					self.push32(mem, frame_temp);
				}
				self.regs[REG_EBP] = frame_temp;
				self.regs[REG_ESP] = self.regs[REG_ESP].wrapping_sub(alloc_size);
				self.eip = next_eip;
			}
			Mnemonic::Leave => {
				let frame = self.regs[REG_EBP];
				let saved_ebp = mem.read_u32(frame);
				self.regs[REG_EBP] = saved_ebp;
				self.regs[REG_ESP] = frame.wrapping_add(4);
				self.eip = next_eip;
			}

			// Flag manipulation
			Mnemonic::Clc => {
				self.eflags &= !CF;
				self.eip = next_eip;
			}
			Mnemonic::Stc => {
				self.eflags |= CF;
				self.eip = next_eip;
			}
			Mnemonic::Cmc => {
				self.eflags ^= CF;
				self.eip = next_eip;
			}
			Mnemonic::Cld => {
				self.eflags &= !DF;
				self.eip = next_eip;
			}
			Mnemonic::Std => {
				self.eflags |= DF;
				self.eip = next_eip;
			}
			Mnemonic::Cli => {
				self.eflags &= !IF;
				self.eip = next_eip;
			}
			Mnemonic::Sti => {
				self.eflags |= IF;
				self.eip = next_eip;
			}
			Mnemonic::Sahf => {
				let ah = (self.regs[REG_EAX] >> 8) & (CF | PF | AF | ZF | SF);
				self.eflags = (self.eflags & !(CF | PF | AF | ZF | SF)) | ah;
				self.eip = next_eip;
			}
			Mnemonic::Lahf => {
				let ah = (self.get_eflags() & 0xFF) as u8;
				self.write_reg(Register::AH, u32::from(ah));
				self.eip = next_eip;
			}

			// Control flow
			Mnemonic::Jmp => {
				let target = match instr.op0_kind() {
					OpKind::NearBranch16 | OpKind::NearBranch32 => {
						instr.near_branch_target() as u32
					}
					_ => self.read_op(instr, 0, mem),
				};
				self.eip = target;
			}
			Mnemonic::Call => {
				let target = match instr.op0_kind() {
					OpKind::NearBranch16 | OpKind::NearBranch32 => {
						instr.near_branch_target() as u32
					}
					_ => self.read_op(instr, 0, mem),
				};
				self.push32(mem, next_eip);
				self.eip = target;
			}
			Mnemonic::Ret => {
				let pop_bytes = if instr.op_count() > 0 {
					u32::from(instr.immediate16())
				} else {
					0
				};
				let ret_addr = self.pop32(mem);
				self.regs[REG_ESP] = self.regs[REG_ESP].wrapping_add(pop_bytes);
				self.eip = ret_addr;
			}

			// Conditional jumps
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
			| Mnemonic::Jg => {
				let cc = jcc_code(mnemonic);
				self.eip = if eval_cc(self.eflags, cc) {
					instr.near_branch_target() as u32
				} else {
					next_eip
				};
			}
			Mnemonic::Jecxz => {
				self.eip = if self.regs[REG_ECX] == 0 {
					instr.near_branch_target() as u32
				} else {
					next_eip
				};
			}
			Mnemonic::Jcxz => {
				self.eip = if (self.regs[REG_ECX] & 0xFFFF) == 0 {
					instr.near_branch_target() as u32
				} else {
					next_eip
				};
			}
			Mnemonic::Loop | Mnemonic::Loope | Mnemonic::Loopne => {
				let cnt = self.regs[REG_ECX].wrapping_sub(1);
				self.regs[REG_ECX] = cnt;
				let cond = match mnemonic {
					Mnemonic::Loop => cnt != 0,
					Mnemonic::Loope => cnt != 0 && (self.eflags & ZF) != 0,
					Mnemonic::Loopne => cnt != 0 && (self.eflags & ZF) == 0,
					_ => unreachable!(),
				};
				self.eip = if cond {
					instr.near_branch_target() as u32
				} else {
					next_eip
				};
			}

			// Conditional moves (i686 / Pentium Pro)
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
			| Mnemonic::Cmovg => {
				// Intel SDM: memory source is still read even when the
				// condition is false.
				let src = self.read_op(instr, 1, mem);
				if eval_cc(self.eflags, cmov_code(mnemonic)) {
					self.write_op(instr, 0, src, mem);
				}
				self.eip = next_eip;
			}

			// Conditional set byte
			Mnemonic::Seto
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
			| Mnemonic::Setg => {
				let val = u32::from(eval_cc(self.eflags, setcc_code(mnemonic)));
				self.write_op(instr, 0, val, mem);
				self.eip = next_eip;
			}

			// String instructions (disambiguate Movsd/Cmpsd string vs SSE2 by
			// Code)
			Mnemonic::Movsb | Mnemonic::Movsw | Mnemonic::Movsd
				if matches!(
					instr.code(),
					Code::Movsb_m8_m8 | Code::Movsw_m16_m16 | Code::Movsd_m32_m32
				) =>
			{
				let w = Self::mem_width(instr.memory_size());
				self.exec_string_movs(instr, mem, w);
				self.eip = next_eip;
			}
			Mnemonic::Stosb | Mnemonic::Stosw | Mnemonic::Stosd => {
				let w = Self::mem_width(instr.memory_size());
				self.exec_string_stos(instr, mem, w);
				self.eip = next_eip;
			}
			Mnemonic::Lodsb | Mnemonic::Lodsw | Mnemonic::Lodsd => {
				let w = Self::mem_width(instr.memory_size());
				self.exec_string_lods(instr, mem, w);
				self.eip = next_eip;
			}
			Mnemonic::Cmpsb | Mnemonic::Cmpsw | Mnemonic::Cmpsd
				if matches!(
					instr.code(),
					Code::Cmpsb_m8_m8 | Code::Cmpsw_m16_m16 | Code::Cmpsd_m32_m32
				) =>
			{
				let w = Self::mem_width(instr.memory_size());
				self.exec_string_cmps(instr, mem, w);
				self.eip = next_eip;
			}
			Mnemonic::Scasb | Mnemonic::Scasw | Mnemonic::Scasd => {
				let w = Self::mem_width(instr.memory_size());
				self.exec_string_scas(instr, mem, w);
				self.eip = next_eip;
			}

			// System / info / traps
			Mnemonic::Cpuid => {
				self.exec_cpuid();
				self.eip = next_eip;
			}
			Mnemonic::Rdtsc => {
				self.regs[REG_EAX] = self.tsc as u32;
				self.regs[REG_EDX] = (self.tsc >> 32) as u32;
				self.eip = next_eip;
			}
			Mnemonic::Int3 => {
				self.eip = next_eip;
				self.raise_trap(host, INT_BREAKPOINT, false, 0);
			}
			Mnemonic::Int => {
				let vec = u32::from(instr.immediate8());
				self.eip = next_eip;
				self.raise_trap(host, vec, false, 0);
			}
			Mnemonic::Into => {
				self.eip = next_eip;
				if (self.eflags & OF) != 0 {
					self.raise_trap(host, INT_OVERFLOW, false, 0);
				}
			}
			Mnemonic::Bound => {
				let w = self.op_width(instr, 0);
				let idx = w.sign_extend_i32(self.read_op(instr, 0, mem));
				let addr = self.linear_addr(instr);
				let lo = w.sign_extend_i32(self.read_mem(mem, addr, w));
				let hi = w.sign_extend_i32(self.read_mem(mem, addr.wrapping_add(w.bytes()), w));
				if idx < lo || idx > hi {
					self.raise_trap(host, INT_BOUND, false, 0);
				} else {
					self.eip = next_eip;
				}
			}
			Mnemonic::Ud2 => {
				self.raise_trap(host, INT_INVALID_OPCODE, false, 0);
			}

			_ => {
				if !self.exec_x87(instr, mem) && !self.exec_simd(instr, mem) {
					self.raise_trap(host, INT_INVALID_OPCODE, false, 0);
				}
			}
		}

		StepOutcome::Continue
	}

	#[inline]
	pub(crate) fn raise_trap<H: BopHost>(
		&mut self,
		host: &mut H,
		vector: u32,
		has_param: bool,
		param: u32,
	) {
		self.leave_running(host);
		host.raise_interrupt(self, vector, has_param, param);
		self.enter_running(host);
	}

	fn exec_alu_rmw<M: Memory>(
		&mut self,
		instr: &Instruction,
		mem: &mut M,
		op: impl Fn(Width, u32, u32, &mut u32) -> u32,
	) {
		let w = self.op_width(instr, 0);
		let rhs = self.read_op(instr, 1, mem);
		if instr.has_lock_prefix() && w == Width::B32 && instr.op0_kind() == OpKind::Memory {
			let addr = self.linear_addr(instr);
			loop {
				let cur = mem.read_u32(addr);
				let mut fl = self.eflags;
				let next = op(Width::B32, cur, rhs, &mut fl);
				if mem.atomic_cmpxchg32(addr, cur, next).is_ok() {
					self.eflags = fl;
					return;
				}
			}
		}
		let lhs = self.read_op(instr, 0, mem);
		let mut fl = self.eflags;
		let res = op(w, lhs, rhs, &mut fl);
		self.write_op(instr, 0, res, mem);
		self.eflags = fl;
	}

	fn exec_unary_rmw<M: Memory>(
		&mut self,
		instr: &Instruction,
		mem: &mut M,
		op: impl Fn(Width, u32, &mut u32) -> u32,
	) {
		let w = self.op_width(instr, 0);
		if instr.has_lock_prefix() && w == Width::B32 && instr.op0_kind() == OpKind::Memory {
			let addr = self.linear_addr(instr);
			loop {
				let cur = mem.read_u32(addr);
				let mut fl = self.eflags;
				let next = op(Width::B32, cur, &mut fl);
				if mem.atomic_cmpxchg32(addr, cur, next).is_ok() {
					self.eflags = fl;
					return;
				}
			}
		}
		let val = self.read_op(instr, 0, mem);
		let mut fl = self.eflags;
		let res = op(w, val, &mut fl);
		self.write_op(instr, 0, res, mem);
		self.eflags = fl;
	}

	fn exec_shift<M: Memory>(
		&mut self,
		instr: &Instruction,
		mem: &mut M,
		op: impl Fn(Width, u32, u8, &mut u32) -> u32,
	) {
		let w = self.op_width(instr, 0);
		let val = self.read_op(instr, 0, mem);
		let cnt = self.read_op(instr, 1, mem) as u8;
		let mut fl = self.eflags;
		let res = op(w, val, cnt, &mut fl);
		self.write_op(instr, 0, res, mem);
		self.eflags = fl;
	}

	fn exec_bit_test<M: Memory>(&mut self, instr: &Instruction, mem: &mut M, mnemonic: Mnemonic) {
		let w = self.op_width(instr, 0);
		let bits = w.bits();
		let raw_bit = self.read_op(instr, 1, mem);
		if instr.op0_kind() == OpKind::Register {
			let bit = raw_bit & (bits - 1);
			let mask = 1u32 << bit;
			let val = self.read_op(instr, 0, mem);
			let set = (val & mask) != 0;
			let next = match mnemonic {
				Mnemonic::Bt => val,
				Mnemonic::Bts => val | mask,
				Mnemonic::Btr => val & !mask,
				Mnemonic::Btc => val ^ mask,
				_ => unreachable!(),
			};
			if mnemonic != Mnemonic::Bt {
				self.write_op(instr, 0, next, mem);
			}
			self.eflags = (self.eflags & !CF) | if set { CF } else { 0 };
			return;
		}

		// Memory operand: register bit offset is signed and can span adjacent
		// words.
		let (byte_off, bit) = if instr.op1_kind() == OpKind::Register {
			let signed_bit = w.sign_extend_i32(raw_bit);
			let word_off = signed_bit.div_euclid(bits as i32);
			let bit_in_word = signed_bit.rem_euclid(bits as i32) as u32;
			(word_off.wrapping_mul(w.bytes() as i32) as u32, bit_in_word)
		} else {
			(0u32, raw_bit & (bits - 1))
		};
		let addr = self.linear_addr(instr).wrapping_add(byte_off);
		let mask = 1u32 << bit;
		if instr.has_lock_prefix() && w == Width::B32 && mnemonic != Mnemonic::Bt {
			loop {
				let cur = mem.read_u32(addr);
				let next = match mnemonic {
					Mnemonic::Bts => cur | mask,
					Mnemonic::Btr => cur & !mask,
					Mnemonic::Btc => cur ^ mask,
					_ => unreachable!(),
				};
				if mem.atomic_cmpxchg32(addr, cur, next).is_ok() {
					self.eflags = (self.eflags & !CF) | if (cur & mask) != 0 { CF } else { 0 };
					return;
				}
			}
		}
		let cur = self.read_mem(mem, addr, w);
		let set = (cur & mask) != 0;
		match mnemonic {
			Mnemonic::Bt => {}
			Mnemonic::Bts => self.write_mem(mem, addr, w, cur | mask),
			Mnemonic::Btr => self.write_mem(mem, addr, w, cur & !mask),
			Mnemonic::Btc => self.write_mem(mem, addr, w, cur ^ mask),
			_ => unreachable!(),
		}
		self.eflags = (self.eflags & !CF) | if set { CF } else { 0 };
	}

	fn step_delta(&self, w: Width) -> u32 {
		if (self.eflags & DF) != 0 {
			0u32.wrapping_sub(w.bytes())
		} else {
			w.bytes()
		}
	}

	fn exec_string_movs<M: Memory>(&mut self, instr: &Instruction, mem: &mut M, w: Width) {
		let rep = instr.has_rep_prefix();
		let delta = self.step_delta(w);
		let src_base = self.seg_base(instr.memory_segment());
		loop {
			if rep && self.regs[REG_ECX] == 0 {
				break;
			}
			let val = self.read_mem(mem, src_base.wrapping_add(self.regs[REG_ESI]), w);
			self.write_mem(mem, self.regs[REG_EDI], w, val);
			self.regs[REG_ESI] = self.regs[REG_ESI].wrapping_add(delta);
			self.regs[REG_EDI] = self.regs[REG_EDI].wrapping_add(delta);
			if !rep {
				break;
			}
			self.regs[REG_ECX] = self.regs[REG_ECX].wrapping_sub(1);
		}
	}

	fn exec_string_stos<M: Memory>(&mut self, instr: &Instruction, mem: &mut M, w: Width) {
		let rep = instr.has_rep_prefix();
		let delta = self.step_delta(w);
		let val = self.regs[REG_EAX] & w.mask();
		loop {
			if rep && self.regs[REG_ECX] == 0 {
				break;
			}
			self.write_mem(mem, self.regs[REG_EDI], w, val);
			self.regs[REG_EDI] = self.regs[REG_EDI].wrapping_add(delta);
			if !rep {
				break;
			}
			self.regs[REG_ECX] = self.regs[REG_ECX].wrapping_sub(1);
		}
	}

	fn exec_string_lods<M: Memory>(&mut self, instr: &Instruction, mem: &mut M, w: Width) {
		let rep = instr.has_rep_prefix();
		let delta = self.step_delta(w);
		let src_base = self.seg_base(instr.memory_segment());
		let acc = match w {
			Width::B8 => Register::AL,
			Width::B16 => Register::AX,
			Width::B32 => Register::EAX,
		};
		loop {
			if rep && self.regs[REG_ECX] == 0 {
				break;
			}
			let val = self.read_mem(mem, src_base.wrapping_add(self.regs[REG_ESI]), w);
			self.write_reg(acc, val);
			self.regs[REG_ESI] = self.regs[REG_ESI].wrapping_add(delta);
			if !rep {
				break;
			}
			self.regs[REG_ECX] = self.regs[REG_ECX].wrapping_sub(1);
		}
	}

	fn exec_string_cmps<M: Memory>(&mut self, instr: &Instruction, mem: &mut M, w: Width) {
		let repe = instr.has_repe_prefix();
		let repne = instr.has_repne_prefix();
		let rep = repe || repne;
		let delta = self.step_delta(w);
		let src_base = self.seg_base(instr.memory_segment());
		loop {
			if rep && self.regs[REG_ECX] == 0 {
				break;
			}
			let lhs = self.read_mem(mem, src_base.wrapping_add(self.regs[REG_ESI]), w);
			let rhs = self.read_mem(mem, self.regs[REG_EDI], w);
			let mut fl = self.eflags;
			let _ = alu::sub(w, lhs, rhs, false, &mut fl);
			self.eflags = fl;
			self.regs[REG_ESI] = self.regs[REG_ESI].wrapping_add(delta);
			self.regs[REG_EDI] = self.regs[REG_EDI].wrapping_add(delta);
			if !rep {
				break;
			}
			self.regs[REG_ECX] = self.regs[REG_ECX].wrapping_sub(1);
			let zf = (self.eflags & ZF) != 0;
			if (repe && !zf) || (repne && zf) {
				break;
			}
		}
	}

	fn exec_string_scas<M: Memory>(&mut self, instr: &Instruction, mem: &mut M, w: Width) {
		let repe = instr.has_repe_prefix();
		let repne = instr.has_repne_prefix();
		let rep = repe || repne;
		let delta = self.step_delta(w);
		let lhs = self.regs[REG_EAX] & w.mask();
		loop {
			if rep && self.regs[REG_ECX] == 0 {
				break;
			}
			let rhs = self.read_mem(mem, self.regs[REG_EDI], w);
			let mut fl = self.eflags;
			let _ = alu::sub(w, lhs, rhs, false, &mut fl);
			self.eflags = fl;
			self.regs[REG_EDI] = self.regs[REG_EDI].wrapping_add(delta);
			if !rep {
				break;
			}
			self.regs[REG_ECX] = self.regs[REG_ECX].wrapping_sub(1);
			let zf = (self.eflags & ZF) != 0;
			if (repe && !zf) || (repne && zf) {
				break;
			}
		}
	}

	fn exec_cpuid(&mut self) {
		match self.regs[REG_EAX] {
			0 => {
				self.regs[REG_EAX] = 1;
				self.regs[REG_EBX] = u32::from_le_bytes(*b"Genu");
				self.regs[REG_EDX] = u32::from_le_bytes(*b"ineI");
				self.regs[REG_ECX] = u32::from_le_bytes(*b"ntel");
			}
			1 => {
				// Family 6, Model 9, Stepping 5 (Pentium M / SSE2): FPU, TSC,
				// CX8, CMOV, CLFSH, MMX, FXSR, SSE, SSE2
				self.regs[REG_EAX] = 0x0000_0695;
				self.regs[REG_EBX] = 0x0000_0800; // CLFLUSH line size = 64B (8 * 8)
				self.regs[REG_ECX] = 0;
				self.regs[REG_EDX] = (1 << 0)
					| (1 << 4)
					| (1 << 8)
					| (1 << 15)
					| (1 << 19)
					| (1 << 23)
					| (1 << 24)
					| (1 << 25)
					| (1 << 26);
			}
			_ => {
				self.regs[REG_EAX] = 0;
				self.regs[REG_EBX] = 0;
				self.regs[REG_ECX] = 0;
				self.regs[REG_EDX] = 0;
			}
		}
	}
}

#[inline]
const fn jcc_code(m: Mnemonic) -> u8 {
	match m {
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
		_ => unreachable!(),
	}
}

#[inline]
const fn cmov_code(m: Mnemonic) -> u8 {
	match m {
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
		_ => unreachable!(),
	}
}

#[inline]
const fn setcc_code(m: Mnemonic) -> u8 {
	match m {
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
		_ => unreachable!(),
	}
}
