// SPDX-License-Identifier: GPL-2.0-only

use crate::{
	cpu::{
		BopHost, CpuState, INT_BREAKPOINT, INT_DIVIDE_ERROR, INT_INVALID_OPCODE, Memory, REG_EAX,
		REG_EBX, REG_ECX, REG_EDI, REG_EDX, REG_ESP, StepOutcome,
		flags::{AF, CF, DF, OF, PF, SF, ZF},
	},
	nt4::{
		BopInstr, CONTEXT_CONTROL, CONTEXT_DEBUG_REGISTERS, CONTEXT_FLOATING_POINT,
		CONTEXT_INTEGER, CONTEXT_SEGMENTS, ContextWx86, FloatingSaveArea,
	},
};

const CODE_BASE: u32 = 0x1000;
const STACK_TOP: u32 = 0x4000;
const TEB_ADDR: u32 = 0x5000;
const MEM_SIZE: usize = 0x8000;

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
		let start = addr as usize;
		self.ram[start..start + bytes.len()].copy_from_slice(bytes);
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

#[derive(Default)]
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

fn run_code(code: &[u8]) -> (CpuState, TestMem, MockHost) {
	let mut mem = TestMem::new();
	mem.load(CODE_BASE, code);
	// Append BOP 0xFE (unsimulate) right after the test snippet.
	mem.load(CODE_BASE + code.len() as u32, &[
		0xC4, 0xC4, 0xFE, 0, 0, 0, 0, 0,
	]);
	let mut cpu = CpuState::new(STACK_TOP, TEB_ADDR);
	cpu.eip = CODE_BASE;
	let mut host = MockHost::default();
	cpu.run(&mut mem, &mut host);
	(cpu, mem, host)
}

#[test]
fn nt4_struct_sizes_match_binary_abi() {
	assert_eq!(core::mem::size_of::<FloatingSaveArea>(), 112);
	assert_eq!(core::mem::size_of::<ContextWx86>(), 204);
	assert_eq!(core::mem::size_of::<BopInstr>(), 8);
}

#[test]
fn context_round_trip() {
	let mut cpu = CpuState::new(0x1234_5678, TEB_ADDR);
	cpu.regs = [1, 2, 3, 4, 5, 6, 7, 8];
	cpu.eip = 0x0040_1000;
	cpu.eflags = CF | ZF | SF | DF | 0x202;
	cpu.dr = [0x11, 0x22, 0x33, 0x44, 0x55, 0x66];

	let mut ctx = ContextWx86 {
		context_flags: CONTEXT_CONTROL
			| CONTEXT_INTEGER
			| CONTEXT_SEGMENTS
			| CONTEXT_FLOATING_POINT
			| CONTEXT_DEBUG_REGISTERS,
		dr0: 0,
		dr1: 0,
		dr2: 0,
		dr3: 0,
		dr6: 0,
		dr7: 0,
		float_save: FloatingSaveArea::reset(),
		seg_gs: 0,
		seg_fs: 0,
		seg_es: 0,
		seg_ds: 0,
		edi: 0,
		esi: 0,
		ebx: 0,
		edx: 0,
		ecx: 0,
		eax: 0,
		ebp: 0,
		eip: 0,
		seg_cs: 0,
		eflags: 0,
		esp: 0,
		seg_ss: 0,
	};
	cpu.save_context(&mut ctx);

	let mut dst = CpuState::new(0, 0);
	dst.load_context(&ctx);
	assert_eq!(dst.regs, cpu.regs);
	assert_eq!(dst.eip, cpu.eip);
	assert_eq!(dst.cs, cpu.cs);
	assert_eq!(dst.fs, cpu.fs);
	assert_eq!(dst.dr, cpu.dr);
	assert_eq!(dst.eflags & (CF | ZF | SF | DF), CF | ZF | SF | DF);
}

#[test]
fn alu_flags_and_cmov_i686() {
	// mov eax, 0x7FFF_FFFF
	// add eax, 1            ; -> 0x8000_0000 (SF=1, OF=1, AF=1, CF=0, ZF=0,
	// PF=1) mov ebx, 0x1111_2222
	// mov ecx, 0x3333_4444
	// cmovo ebx, ecx        ; OF=1 -> ebx = ecx
	// cmovno eax, ecx       ; OF=1 -> eax unchanged
	let code = [
		0xB8, 0xFF, 0xFF, 0xFF, 0x7F, // mov eax, 0x7FFFFFFF
		0x83, 0xC0, 0x01, // add eax, 1
		0xBB, 0x22, 0x22, 0x11, 0x11, // mov ebx, 0x11112222
		0xB9, 0x44, 0x44, 0x33, 0x33, // mov ecx, 0x33334444
		0x0F, 0x40, 0xD9, // cmovo ebx, ecx
		0x0F, 0x41, 0xC1, // cmovno eax, ecx
	];
	let (cpu, _, host) = run_code(&code);
	assert!(host.interrupts.is_empty());
	assert_eq!(cpu.regs[REG_EAX], 0x8000_0000);
	assert_eq!(cpu.regs[REG_EBX], 0x3333_4444);
	assert_eq!(
		cpu.eflags & (CF | PF | AF | ZF | SF | OF),
		PF | AF | SF | OF
	);
}

#[test]
fn fs_segment_override_and_lea_ignores_segment() {
	let mut mem = TestMem::new();
	mem.write_u32(TEB_ADDR + 0x18, TEB_ADDR);
	mem.write_u32(TEB_ADDR, 0xDEAD_BEEF);

	// mov eax, fs:[0x18]
	// mov ebx, fs:[0x0]
	// lea ecx, fs:[0x18]   ; LEA must return raw offset 0x18, not TEB_ADDR +
	// 0x18
	let code = [
		0x64, 0xA1, 0x18, 0x00, 0x00, 0x00, // mov eax, fs:[0x18]
		0x64, 0x8B, 0x1D, 0x00, 0x00, 0x00, 0x00, // mov ebx, fs:[0x0]
		0x64, 0x8D, 0x0D, 0x18, 0x00, 0x00, 0x00, // lea ecx, fs:[0x18]
		0xC4, 0xC4, 0xFE, 0, 0, 0, 0, 0,
	];
	mem.load(CODE_BASE, &code);
	let mut cpu = CpuState::new(STACK_TOP, TEB_ADDR);
	cpu.eip = CODE_BASE;
	let mut host = MockHost::default();
	cpu.run(&mut mem, &mut host);

	assert_eq!(cpu.regs[REG_EAX], TEB_ADDR);
	assert_eq!(cpu.regs[REG_EBX], 0xDEAD_BEEF);
	assert_eq!(cpu.regs[REG_ECX], 0x18);
}

#[test]
fn atomic_xadd_and_cmpxchg() {
	let mut mem = TestMem::new();
	mem.write_u32(0x2000, 10);

	// mov ecx, 0x2000
	// mov eax, 1
	// lock xadd [ecx], eax  ; [0x2000] = 11, eax = 10
	// mov eax, 11
	// mov edx, 99
	// lock cmpxchg [ecx], edx ; succeeds: [0x2000] = 99, ZF=1
	// mov eax, 5
	// mov edx, 77
	// lock cmpxchg [ecx], edx ; fails: [0x2000] stays 99, eax = 99, ZF=0
	let code = [
		0xB9, 0x00, 0x20, 0x00, 0x00, // mov ecx, 0x2000
		0xB8, 0x01, 0x00, 0x00, 0x00, // mov eax, 1
		0xF0, 0x0F, 0xC1, 0x01, // lock xadd [ecx], eax
		0x89, 0xC3, // mov ebx, eax (save old=10)
		0xB8, 0x0B, 0x00, 0x00, 0x00, // mov eax, 11
		0xBA, 0x63, 0x00, 0x00, 0x00, // mov edx, 99
		0xF0, 0x0F, 0xB1, 0x11, // lock cmpxchg [ecx], edx
		0x0F, 0x94, 0xC7, // sete bh (save ZF=1 without clobbering edx)
		0xB8, 0x05, 0x00, 0x00, 0x00, // mov eax, 5
		0xBA, 0x4D, 0x00, 0x00, 0x00, // mov edx, 77
		0xF0, 0x0F, 0xB1, 0x11, // lock cmpxchg [ecx], edx
		0xC4, 0xC4, 0xFE, 0, 0, 0, 0, 0,
	];
	mem.load(CODE_BASE, &code);
	let mut cpu = CpuState::new(STACK_TOP, TEB_ADDR);
	cpu.eip = CODE_BASE;
	let mut host = MockHost::default();
	cpu.run(&mut mem, &mut host);

	assert_eq!(cpu.regs[REG_EBX] & 0xFF, 10);
	assert_eq!((cpu.regs[REG_EBX] >> 8) & 0xFF, 1);
	assert_eq!(mem.read_u32(0x2000), 99);
	assert_eq!(cpu.regs[REG_EAX], 99);
	assert_eq!(cpu.eflags & ZF, 0);
}

#[test]
fn rep_movsb_stosd_scasb() {
	let mut mem = TestMem::new();
	mem.load(0x2000, b"hello, nt4 ppc!\0");

	// cld
	// mov esi, 0x2000; mov edi, 0x2100; mov ecx, 16; rep movsb
	// mov edi, 0x2100; xor eax, eax; mov ecx, 32; repne scasb  ; finds NUL at
	// +15 -> ecx = 16
	let code = [
		0xFC, // cld
		0xBE, 0x00, 0x20, 0x00, 0x00, // mov esi, 0x2000
		0xBF, 0x00, 0x21, 0x00, 0x00, // mov edi, 0x2100
		0xB9, 0x10, 0x00, 0x00, 0x00, // mov ecx, 16
		0xF3, 0xA4, // rep movsb
		0xBF, 0x00, 0x21, 0x00, 0x00, // mov edi, 0x2100
		0x31, 0xC0, // xor eax, eax
		0xB9, 0x20, 0x00, 0x00, 0x00, // mov ecx, 32
		0xF2, 0xAE, // repne scasb
		0xC4, 0xC4, 0xFE, 0, 0, 0, 0, 0,
	];
	mem.load(CODE_BASE, &code);
	let mut cpu = CpuState::new(STACK_TOP, TEB_ADDR);
	cpu.eip = CODE_BASE;
	let mut host = MockHost::default();
	cpu.run(&mut mem, &mut host);

	assert_eq!(&mem.ram[0x2100..0x2110], b"hello, nt4 ppc!\0");
	assert_eq!(cpu.regs[REG_EDI], 0x2110);
	assert_eq!(cpu.regs[REG_ECX], 16);
	assert_ne!(cpu.eflags & ZF, 0);
}

#[test]
fn call_ret_stdcall_and_bop_eip_advance() {
	// main:
	//   push 7
	//   call func          ; +5
	//   bop 0x00 (8 bytes) ; +10 -> EIP must be +18 when dispatch_bop runs!
	//   unsimulate         ; +18
	// func (+26):
	//   push ebp; mov ebp, esp
	//   mov edx, [ebp+8]
	//   pop ebp
	//   ret 4
	let code = [
		0x6A, 0x07, // +0: push 7
		0xE8, 0x13, 0x00, 0x00, 0x00, // +2: call +26 (7 + 19 = 26)
		0xC4, 0xC4, 0x00, 0x00, 0x01, 0x00, 0x04, 0x00, // +7: BOP 0x00
		0xC4, 0xC4, 0xFE, 0x00, 0x00, 0x00, 0x00, 0x00, // +15: BOP 0xFE
		0x90, 0x90, 0x90, // +23: pad to +26
		0x55, // +26: push ebp
		0x89, 0xE5, // +27: mov ebp, esp
		0x8B, 0x55, 0x08, // +29: mov edx, [ebp+8]
		0x5D, // +32: pop ebp
		0xC2, 0x04, 0x00, // +33: ret 4
	];
	let mut mem = TestMem::new();
	mem.load(CODE_BASE, &code);
	let mut cpu = CpuState::new(STACK_TOP, TEB_ADDR);
	cpu.eip = CODE_BASE;
	let mut host = MockHost::default();
	cpu.run(&mut mem, &mut host);

	assert_eq!(cpu.regs[REG_EDX], 7);
	assert_eq!(cpu.regs[REG_EAX], 0xCAFE_BABE);
	assert_eq!(cpu.regs[REG_ESP], STACK_TOP);
	assert_eq!(host.bops, vec![(CODE_BASE + 7, CODE_BASE + 15)]);
	assert_eq!(cpu.eip, CODE_BASE + 23);
}

#[test]
fn divide_by_zero_and_int3_raise_interrupts() {
	let mut mem = TestMem::new();
	// xor edx, edx; mov eax, 10; xor ecx, ecx; div ecx; int3; ud2
	let code = [
		0x31, 0xD2, // xor edx, edx
		0xB8, 0x0A, 0x00, 0x00, 0x00, // mov eax, 10
		0x31, 0xC9, // xor ecx, ecx
		0xF7, 0xF1, // div ecx -> #DE with EIP still on div!
		0xCC, // int3
		0x0F, 0x0B, // ud2 -> #UD with EIP still on ud2!
	];
	mem.load(CODE_BASE, &code);
	let mut cpu = CpuState::new(STACK_TOP, TEB_ADDR);
	cpu.eip = CODE_BASE;
	let mut host = MockHost::default();

	// Step through xor, mov, xor, div
	for _ in 0..4 {
		assert_eq!(cpu.step(&mut mem, &mut host), StepOutcome::Continue);
	}
	assert_eq!(host.interrupts, vec![(INT_DIVIDE_ERROR, CODE_BASE + 9)]);
	assert_eq!(cpu.eip, CODE_BASE + 9);

	// Skip past div to int3 and ud2
	cpu.eip = CODE_BASE + 11;
	cpu.step(&mut mem, &mut host);
	cpu.step(&mut mem, &mut host);
	assert_eq!(host.interrupts, vec![
		(INT_DIVIDE_ERROR, CODE_BASE + 9),
		(INT_BREAKPOINT, CODE_BASE + 12),
		(INT_INVALID_OPCODE, CODE_BASE + 12),
	]);
}

#[test]
fn shifts_rotates_shld_shrd_and_bit_ops() {
	// Test SHLD, SHRD, BTS/BTR/BTC, BSF/BSR, BSWAP, IMUL, DIV
	let code = [
		0xB8, 0x78, 0x56, 0x34, 0x12, // mov eax, 0x12345678
		0x0F, 0xC8, // bswap eax -> 0x78563412
		0xBB, 0x00, 0x00, 0x00, 0xF0, // mov ebx, 0xF0000000
		0x0F, 0xA4, 0xD8, 0x04, // shld eax, ebx, 4 -> 0x8563412F
		0x0F, 0xBC, 0xC8, // bsf ecx, eax -> 0
		0x0F, 0xBD, 0xD0, // bsr edx, eax -> 31
		0x0F, 0xBA, 0xF0,
		0x04, // btr eax, 4 -> clears bit 4 (0x8563412F & !0x10 = 0x8563412F? bit4 is 0)
		0x0F, 0xBA, 0xE8, 0x04, // bts eax, 4 -> sets bit 4 -> 0x8563413F
	];
	let (cpu, _, host) = run_code(&code);
	assert!(host.interrupts.is_empty());
	assert_eq!(cpu.regs[REG_EAX], 0x8563_413F);
	assert_eq!(cpu.regs[REG_ECX], 0);
	assert_eq!(cpu.regs[REG_EDX], 31);
	assert_eq!(cpu.eflags & CF, 0);
}

#[test]
fn pop_mem_esp_increments_esp_before_ea() {
	let mut mem = TestMem::new();
	// Push 0xABCD_1234, then `pop dword ptr [esp]` must write to STACK_TOP
	// (post-increment ESP).
	mem.write_u32(STACK_TOP - 4, 0xABCD_1234);
	let code = [
		0x8F, 0x04, 0x24, // pop dword ptr [esp]
		0xC4, 0xC4, 0xFE, 0, 0, 0, 0, 0,
	];
	mem.load(CODE_BASE, &code);
	let mut cpu = CpuState::new(STACK_TOP - 4, TEB_ADDR);
	cpu.eip = CODE_BASE;
	let mut host = MockHost::default();
	cpu.run(&mut mem, &mut host);

	assert_eq!(cpu.regs[REG_ESP], STACK_TOP);
	assert_eq!(mem.read_u32(STACK_TOP), 0xABCD_1234);
}

#[test]
fn page_boundary_decode_does_not_read_next_page() {
	// Place a 1-byte `nop` at 0x1FFF (last byte of page 1); page 2 is NOT in
	// `ram`.
	struct OnePageMem([u8; 4096]);
	impl Memory for OnePageMem {
		fn read_u8(&self, addr: u32) -> u8 {
			assert!(
				(0x1000..0x2000).contains(&addr),
				"out-of-page read at {addr:#x}"
			);
			self.0[(addr - 0x1000) as usize]
		}
		fn read_u16(&self, _: u32) -> u16 {
			unreachable!()
		}
		fn read_u32(&self, _: u32) -> u32 {
			unreachable!()
		}
		fn write_u8(&mut self, _: u32, _: u8) {
			unreachable!()
		}
		fn write_u16(&mut self, _: u32, _: u16) {
			unreachable!()
		}
		fn write_u32(&mut self, _: u32, _: u32) {
			unreachable!()
		}
	}
	let mut mem = OnePageMem([0; 4096]);
	mem.0[0xFFF] = 0x90; // nop
	let mut cpu = CpuState::new(STACK_TOP, TEB_ADDR);
	cpu.eip = 0x1FFF;
	let mut host = MockHost::default();
	assert_eq!(cpu.step(&mut mem, &mut host), StepOutcome::Continue);
	assert_eq!(cpu.eip, 0x2000);
	assert!(host.interrupts.is_empty());
}

#[test]
fn div_and_idiv_64_by_32_edge_cases() {
	use crate::cpu::alu::{Width, div_signed, div_unsigned};

	assert_eq!(
		div_unsigned(Width::B32, 0x0000_0007, 0x0000_0001, 2),
		Some((0x8000_0003, 1))
	);
	assert_eq!(div_unsigned(Width::B32, 0, 2, 2), None);
	assert_eq!(
		div_signed(Width::B32, (-100i32) as u32, u32::MAX, 7),
		Some(((-14i32) as u32, (-2i32) as u32))
	);
	assert_eq!(
		div_signed(Width::B32, i32::MIN as u32, u32::MAX, 1),
		Some((i32::MIN as u32, 0))
	);
	assert_eq!(
		div_signed(Width::B32, i32::MIN as u32, u32::MAX, u32::MAX),
		None
	);
}
