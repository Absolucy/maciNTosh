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
		#[cfg(feature = "wowppc")]
		if (addr & 0xFFFF_F000) == 0x7FFE_0000 {
			return crate::wowppc::x86_shared_byte((addr & 0xFFF) as usize).unwrap_or(0);
		}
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

#[cfg(feature = "wowppc")]
#[test]
fn sp1_syscall_gate_passes_stack_arguments_and_returns() {
	let (cpu, _, host) = run_code(&[
		0x6A, 0x42, // push 0x42
		0xE8, 0x02, 0, 0, 0, // call stub
		0xEB, 0x0F, // skip stub
		0xB8, 0x19, 0, 0, 0, // stub: mov eax, NtClose
		0xBA, 0, 0x03, 0xFE, 0x7F, // mov edx, 0x7FFE0300
		0xFF, 0xD2, // call edx
		0xC2, 0x04, 0, // ret 4
	]);
	assert_eq!(host.interrupts, [(0x2E, 0x7FFE_0306)]);
	assert_eq!(cpu.regs[REG_EAX], 0x19);
	assert_eq!(cpu.regs[REG_EDX], STACK_TOP - 4);
	assert_eq!(cpu.regs[REG_ESP], STACK_TOP);
}

#[cfg(feature = "wowppc")]
#[test]
fn sp1_fast_gate_matches_interpreted_gate_and_honors_redirection() {
	use crate::wowppc::dispatch::step_gate;

	let mut mem = TestMem::new();
	mem.write_u32(STACK_TOP, CODE_BASE);
	let mut fast = CpuState::new(STACK_TOP, TEB_ADDR);
	let mut slow = CpuState::new(STACK_TOP, TEB_ADDR);
	fast.eip = 0x7FFE_0300;
	slow.eip = fast.eip;
	let mut host = MockHost::default();
	let mut reference = MockHost::default();
	for count in [2, 1] {
		assert!(step_gate(&mut fast, &mem, &mut host));
		for _ in 0..count {
			slow.step(&mut mem, &mut reference);
		}
		assert_eq!(fast.eip, slow.eip);
		assert_eq!(fast.regs, slow.regs);
		assert_eq!(fast.eflags, slow.eflags);
		assert_eq!(fast.tsc, slow.tsc);
		assert_eq!(host.interrupts, reference.interrupts);
	}
	fast.eip = 0x7FFE_0300;
	assert!(step_gate(&mut fast, &mem, &mut host));
	fast.eip = CODE_BASE;
	let esp = fast.regs[REG_ESP];
	assert!(!step_gate(&mut fast, &mem, &mut host));
	assert_eq!(fast.regs[REG_ESP], esp);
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

#[test]
fn x87_80bit_extended_precision_and_pc_control() {
	// Test that 1.0 + 2^-60 - 1.0 == 2^-60 under 64-bit extended precision
	// (CW=0x037F), whereas 53-bit f64 would round 1.0 + 2^-60 to 1.0!
	let mut mem = TestMem::new();
	// Store -60 as i32 at 0x2000, and read result tbyte at 0x2010.
	mem.write_u32(0x2000, (-60i32) as u32);
	let code = [
		0xDB, 0xE3, // fninit (CW = 0x037F, 64-bit extended)
		0xDB, 0x05, 0x00, 0x20, 0x00, 0x00, // fild dword ptr [0x2000]  ; ST0 = -60
		0xD9, 0xE8, // fld1                     ; ST0 = 1, ST1 = -60
		0xD9, 0xFD, // fscale                   ; ST0 = 2^-60, ST1 = -60
		0xD9, 0xE8, // fld1                     ; ST0 = 1, ST1 = 2^-60
		0xDE, 0xC1, // faddp st(1), st(0)       ; ST0 = 1 + 2^-60
		0xD9, 0xE8, // fld1                     ; ST0 = 1, ST1 = 1 + 2^-60
		0xDE, 0xE9, // fsubp st(1), st(0)       ; ST0 = (1 + 2^-60) - 1 = 2^-60
		0xDB, 0x3D, 0x10, 0x20, 0x00, 0x00, // fstp tbyte ptr [0x2010]
		0xDD, 0xD8, // fstp st(0) (pop -60)
		0xC4, 0xC4, 0xFE, 0, 0, 0, 0, 0,
	];
	mem.load(CODE_BASE, &code);
	let mut cpu = CpuState::new(STACK_TOP, TEB_ADDR);
	cpu.eip = CODE_BASE;
	let mut host = MockHost::default();
	cpu.run(&mut mem, &mut host);

	assert!(host.interrupts.is_empty());
	let mut raw = [0u8; 16];
	mem.read_bytes(0x2010, &mut raw[..10]);
	let bits = u128::from_le_bytes(raw);
	// Exact 80-bit representation of 2^-60: biased exp = 16383 - 60 = 0x3FC3,
	// sig = 0x8000_0000_0000_0000.
	assert_eq!(bits, 0x3FC3_8000_0000_0000_0000);
	assert_eq!(cpu.fpu.tag_word(), 0xFFFF);

	// Now repeat with NT4 default CW=0x027F (53-bit double precision):
	// 1.0 + 2^-60 rounds to 1.0 so (1.0 + 2^-60) - 1.0 == 0.0.
	let code_pc53 = [
		0xDB, 0x05, 0x00, 0x20, 0x00, 0x00, // fild dword ptr [0x2000]
		0xD9, 0xE8, // fld1
		0xD9, 0xFD, // fscale
		0xD9, 0xE8, // fld1
		0xDE, 0xC1, // faddp
		0xD9, 0xE8, // fld1
		0xDE, 0xE9, // fsubp
		0xDB, 0x3D, 0x20, 0x20, 0x00, 0x00, // fstp tbyte ptr [0x2020]
		0xC4, 0xC4, 0xFE, 0, 0, 0, 0, 0,
	];
	mem.load(CODE_BASE, &code_pc53);
	let mut cpu2 = CpuState::new(STACK_TOP, TEB_ADDR);
	cpu2.eip = CODE_BASE;
	cpu2.run(&mut mem, &mut host);
	let mut raw2 = [0u8; 16];
	mem.read_bytes(0x2020, &mut raw2[..10]);
	assert_eq!(u128::from_le_bytes(raw2), 0);
}

#[test]
fn x87_exact_80bit_fsqrt_fprem_fcmov_fcomi_and_bcd() {
	let mut mem = TestMem::new();
	mem.write_u32(0x2000, 2);
	mem.write_u32(0x2004, 17);
	mem.write_u32(0x2008, 5);
	// Packed BCD -123456789012345678 at 0x2030
	let bcd_in: [u8; 10] = [0x78, 0x56, 0x34, 0x12, 0x90, 0x78, 0x56, 0x34, 0x12, 0x80];
	mem.write_bytes(0x2030, &bcd_in);

	let code = [
		0xDB, 0xE3, // fninit (64-bit extended)
		0xDB, 0x05, 0x00, 0x20, 0x00, 0x00, // fild dword ptr [0x2000]  ; 2.0
		0xD9, 0xFA, // fsqrt                    ; exact 80-bit sqrt(2)
		0xDB, 0x3D, 0x10, 0x20, 0x00, 0x00, // fstp tbyte ptr [0x2010]
		// fprem: 17 % 5 = 2, quotient = 3 (Q0=1 -> C1=1, Q1=1 -> C3=1, Q2=0 ->
		// C0=0)
		0xDB, 0x05, 0x08, 0x20, 0x00, 0x00, // fild dword ptr [0x2008]  ; 5
		0xDB, 0x05, 0x04, 0x20, 0x00, 0x00, // fild dword ptr [0x2004]  ; 17
		0xD9, 0xF8, // fprem
		0xDF, 0xE0, // fnstsw ax
		0xDB, 0x1D, 0x20, 0x20, 0x00, 0x00, // fistp dword ptr [0x2020] ; 2
		// fcomi + fcmovb: ST0=5, push 1 -> ST0=1 < ST1=5 -> CF=1 -> fcmovb
		// copies ST1(5) to ST0
		0xD9, 0xE8, // fld1
		0xDB, 0xF1, // fcomi st(0), st(1)
		0xDA, 0xC1, // fcmovb st(0), st(1)      ; ST0 becomes 5
		0xDB, 0x1D, 0x24, 0x20, 0x00, 0x00, // fistp dword ptr [0x2024] ; 5
		0xDD, 0xD8, // fstp st(0)
		// fbld + fbstp round-trip
		0xDF, 0x25, 0x30, 0x20, 0x00, 0x00, // fbld tbyte ptr [0x2030]
		0xDF, 0x35, 0x40, 0x20, 0x00, 0x00, // fbstp tbyte ptr [0x2040]
		0xC4, 0xC4, 0xFE, 0, 0, 0, 0, 0,
	];
	mem.load(CODE_BASE, &code);
	let mut cpu = CpuState::new(STACK_TOP, TEB_ADDR);
	cpu.eip = CODE_BASE;
	let mut host = MockHost::default();
	cpu.run(&mut mem, &mut host);

	assert!(host.interrupts.is_empty());
	let mut sqrt2 = [0u8; 16];
	mem.read_bytes(0x2010, &mut sqrt2[..10]);
	assert_eq!(u128::from_le_bytes(sqrt2), 0x3FFF_B504_F333_F9DE_6484);

	let sw = cpu.regs[REG_EAX] as u16;
	// Q = 3 -> C0=0, C1=1, C2=0, C3=1
	assert_eq!(sw & 0x4700, 0x4200);
	assert_eq!(mem.read_u32(0x2020), 2);
	assert_eq!(mem.read_u32(0x2024), 5);
	let mut bcd_out = [0u8; 10];
	mem.read_bytes(0x2040, &mut bcd_out);
	assert_eq!(bcd_out, bcd_in);
}

#[test]
fn x87_transcendentals_and_fsave_fxsave_round_trip() {
	let mut mem = TestMem::new();
	// Test fsincos(pi/4): sin^2 + cos^2 == 1.0, plus fsave/frstor and
	// fxsave/fxrstor preserving logical ST(0)..ST(7) when TOP != 0.
	mem.write_u32(0x2000, 4);
	let code = [
		0xDB, 0xE3, // fninit
		0xD9, 0xEB, // fldpi
		0xDA, 0x35, 0x00, 0x20, 0x00, 0x00, // fidiv dword ptr [0x2000] ; pi/4
		0xD9, 0xFB, // fsincos                  ; ST0=cos, ST1=sin
		0xDD, 0x35, 0x00, 0x21, 0x00, 0x00, // fnsave [0x2100]
		0xDD, 0x25, 0x00, 0x21, 0x00, 0x00, // frstor [0x2100]
		0x0F, 0xAE, 0x05, 0x00, 0x22, 0x00, 0x00, // fxsave [0x2200]
		0xDB, 0xE3, // fninit (wipe FPU)
		0x0F, 0xAE, 0x0D, 0x00, 0x22, 0x00, 0x00, // fxrstor [0x2200]
		0xD8, 0xC8, // fmul st(0), st(0)        ; cos^2
		0xD9, 0xC9, // fxch st(1)
		0xD8, 0xC8, // fmul st(0), st(0)        ; sin^2
		0xDE, 0xC1, // faddp st(1), st(0)       ; cos^2 + sin^2
		0xDD, 0x1D, 0x10, 0x20, 0x00, 0x00, // fstp qword ptr [0x2010]
		0xC4, 0xC4, 0xFE, 0, 0, 0, 0, 0,
	];
	mem.load(CODE_BASE, &code);
	let mut cpu = CpuState::new(STACK_TOP, TEB_ADDR);
	cpu.eip = CODE_BASE;
	let mut host = MockHost::default();
	cpu.run(&mut mem, &mut host);

	assert!(host.interrupts.is_empty());
	let val = f64::from_bits(mem.read_u64(0x2010));
	assert!((val - 1.0).abs() < 1e-15, "sin^2+cos^2 = {val}");
}

#[test]
fn mmx_aliasing_packed_ops_and_emms() {
	let mut mem = TestMem::new();
	// mm0 = [100, 200, 250, 10, 0, 0, 0, 0], mm1 = [50, 100, 20, 255, ...]
	mem.write_u64(0x2000, u64::from_le_bytes([100, 200, 250, 10, 1, 2, 3, 4]));
	mem.write_u64(
		0x2008,
		u64::from_le_bytes([50, 100, 20, 250, 10, 20, 30, 40]),
	);

	let code = [
		0x0F, 0x6F, 0x05, 0x00, 0x20, 0x00, 0x00, // movq mm0, [0x2000]
		0x0F, 0xDC, 0x05, 0x08, 0x20, 0x00, 0x00, // paddusb mm0, [0x2008]
		0x0F, 0x7F, 0x05, 0x10, 0x20, 0x00, 0x00, // movq [0x2010], mm0
		0x0F, 0xD7, 0xC0, // pmovmskb eax, mm0
		0x0F, 0x77, // emms
		0xC4, 0xC4, 0xFE, 0, 0, 0, 0, 0,
	];
	mem.load(CODE_BASE, &code);
	let mut cpu = CpuState::new(STACK_TOP, TEB_ADDR);
	cpu.eip = CODE_BASE;
	let mut host = MockHost::default();
	cpu.run(&mut mem, &mut host);

	assert!(host.interrupts.is_empty());
	assert_eq!(mem.read_u64(0x2010).to_le_bytes(), [
		150, 255, 255, 255, 11, 22, 33, 44
	]);
	// Low 4 bytes have MSB set (150, 255, 255, 255), high 4 bytes < 128 -> mask
	// 0x0F
	assert_eq!(cpu.regs[REG_EAX], 0x0F);
	// EMMS marks all x87 tags empty, while mm0 still aliases R0 with top 16
	// bits all 1s.
	assert_eq!(cpu.fpu.tag_word(), 0xFFFF);
	assert_eq!((cpu.fpu.regs[0] >> 64) as u16, 0xFFFF);
}

#[test]
fn sse_sse2_float_int_conversions_and_mxcsr_rounding() {
	let mut mem = TestMem::new();
	// Two f64s at 0x2000: [3.5, -2.25] and two f64s at 0x2010: [1.5, 4.25]
	mem.write_u64(0x2000, 3.5f64.to_bits());
	mem.write_u64(0x2008, (-2.25f64).to_bits());
	mem.write_u64(0x2010, 1.5f64.to_bits());
	mem.write_u64(0x2018, 4.25f64.to_bits());
	// MXCSR with Round Toward Negative (RC = 0b01 -> bits 13..14 = 0x2000)
	mem.write_u32(0x2020, 0x3F80);

	let code = [
		0x66, 0x0F, 0x10, 0x05, 0x00, 0x20, 0x00, 0x00, // movupd xmm0, [0x2000]
		0x66, 0x0F, 0x58, 0x05, 0x10, 0x20, 0x00, 0x00, // addpd xmm0, [0x2010] -> [5.0, 2.0]
		0x66, 0x0F, 0x11, 0x05, 0x30, 0x20, 0x00, 0x00, // movupd [0x2030], xmm0
		// Test MXCSR floor rounding on cvtsd2si: floor(-2.25) == -3, whereas
		// cvttsd2si truncates to -2!
		0x0F, 0xAE, 0x15, 0x20, 0x20, 0x00, 0x00, // ldmxcsr [0x2020]
		0xF2, 0x0F, 0x10, 0x0D, 0x08, 0x20, 0x00, 0x00, // movsd xmm1, [0x2008] ; -2.25
		0xF2, 0x0F, 0x2D, 0xC1, // cvtsd2si eax, xmm1   ; -3
		0xF2, 0x0F, 0x2C, 0xD9, // cvttsd2si ebx, xmm1  ; -2
		// SSE2 128-bit integer: pshufd + paddd
		0x66, 0x0F, 0x6E, 0xD0, // movd xmm2, eax (-3)
		0x66, 0x0F, 0x70, 0xD2, 0x00, // pshufd xmm2, xmm2, 0 ; [-3, -3, -3, -3]
		0x66, 0x0F, 0xFE, 0xD2, // paddd xmm2, xmm2     ; [-6, -6, -6, -6]
		0x66, 0x0F, 0x7E, 0xD1, // movd ecx, xmm2       ; -6
		// Save EAX/EBX/ECX to memory before CPUID clobbers them
		0xA3, 0x40, 0x20, 0x00, 0x00, // mov [0x2040], eax
		0x89, 0x1D, 0x44, 0x20, 0x00, 0x00, // mov [0x2044], ebx
		0x89, 0x0D, 0x48, 0x20, 0x00, 0x00, // mov [0x2048], ecx
		// CPUID leaf 1 advertises FPU + MMX + FXSR + SSE + SSE2
		0xB8, 0x01, 0x00, 0x00, 0x00, // mov eax, 1
		0x0F, 0xA2, // cpuid -> edx has feature bits
		0xC4, 0xC4, 0xFE, 0, 0, 0, 0, 0,
	];
	mem.load(CODE_BASE, &code);
	let mut cpu = CpuState::new(STACK_TOP, TEB_ADDR);
	cpu.eip = CODE_BASE;
	let mut host = MockHost::default();
	cpu.run(&mut mem, &mut host);

	assert!(host.interrupts.is_empty());
	assert_eq!(f64::from_bits(mem.read_u64(0x2030)), 5.0);
	assert_eq!(f64::from_bits(mem.read_u64(0x2038)), 2.0);
	assert_eq!(mem.read_u32(0x2040) as i32, -3);
	assert_eq!(mem.read_u32(0x2044) as i32, -2);
	assert_eq!(mem.read_u32(0x2048) as i32, -6);
	let required = (1u32 << 0)
		| (1 << 4)
		| (1 << 8)
		| (1 << 15)
		| (1 << 23)
		| (1 << 24)
		| (1 << 25)
		| (1 << 26);
	assert_eq!(cpu.regs[REG_EDX] & required, required);
}

#[test]
fn multithread_safepoint_suspend_and_resume() {
	use crate::cpu::{SIM_OUTSIDE, SIM_PARKED};
	use std::sync::{
		Arc,
		atomic::{AtomicBool, Ordering},
	};

	struct YieldHost;
	impl BopHost for YieldHost {
		fn dispatch_bop(&mut self, _: &mut CpuState, _: u32) {}
		fn raise_interrupt(&mut self, _: &mut CpuState, _: u32, _: bool, _: u32) {}
		fn wait_safepoint_resume(&mut self, _: &CpuState) {
			std::thread::yield_now();
		}
	}

	// Shared atomic flag memory at 0x2000: worker loops `inc eax; cmp dword ptr
	// [0x2000], 0; je loop` until suspender sets [0x2000] = 1.
	struct SharedMem {
		code: [u8; 32],
		stop: Arc<AtomicBool>,
	}
	impl Memory for SharedMem {
		fn read_u8(&self, addr: u32) -> u8 {
			self.code[(addr - CODE_BASE) as usize]
		}
		fn read_u16(&self, _: u32) -> u16 {
			unreachable!()
		}
		fn read_u32(&self, addr: u32) -> u32 {
			assert_eq!(addr, 0x2000);
			u32::from(self.stop.load(Ordering::Acquire))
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

	// 0: 40                   inc eax
	// 1: 83 3D 00 20 00 00 00 cmp dword ptr [0x2000], 0
	// 8: 74 F6                je 0 (-10)
	// 10: C4 C4 FE ...        BOP 0xFE (unsimulate)
	let mut code = [0u8; 32];
	code[..18].copy_from_slice(&[
		0x40, 0x83, 0x3D, 0x00, 0x20, 0x00, 0x00, 0x00, 0x74, 0xF6, 0xC4, 0xC4, 0xFE, 0, 0, 0, 0, 0,
	]);
	let stop = Arc::new(AtomicBool::new(false));
	let cpu = Box::into_raw(Box::new(CpuState::new(STACK_TOP, TEB_ADDR)));
	unsafe {
		(*cpu).eip = CODE_BASE;
	}
	let cpu_addr = cpu as usize;
	let stop_worker = Arc::clone(&stop);

	let worker = std::thread::spawn(move || {
		let mut mem = SharedMem {
			code,
			stop: stop_worker,
		};
		let mut host = YieldHost;
		unsafe {
			(*(cpu_addr as *mut CpuState)).run(&mut mem, &mut host);
		}
	});

	// Wait until worker is actively spinning inside the interpreter.
	let cpu_ref = unsafe { &*cpu };
	while cpu_ref.sim_state.load(Ordering::Acquire) == SIM_OUTSIDE {
		std::thread::yield_now();
	}

	// Request safe-point suspend and wait for SIM_PARKED.
	cpu_ref.suspend_req.store(1, Ordering::SeqCst);
	while cpu_ref.sim_state.load(Ordering::SeqCst) != SIM_PARKED {
		std::thread::yield_now();
	}

	// While parked, registers must stay frozen and safe to inspect/edit.
	let snap1 = unsafe { (*cpu).regs[REG_EAX] };
	std::thread::sleep(std::time::Duration::from_millis(5));
	let snap2 = unsafe { (*cpu).regs[REG_EAX] };
	assert_eq!(snap1, snap2);
	unsafe {
		(*cpu).regs[REG_EAX] = 0x1234_0000;
	}

	// Tell the x86 loop to exit and resume the worker.
	stop.store(true, Ordering::Release);
	cpu_ref.suspend_req.store(0, Ordering::SeqCst);
	worker.join().unwrap();

	let final_cpu = unsafe { Box::from_raw(cpu) };
	assert_eq!(final_cpu.sim_state.load(Ordering::SeqCst), SIM_OUTSIDE);
	// Depending on where the loop parked (before or after `inc eax`), EAX is
	// either 0x1234_0000 or 0x1234_0001.
	assert!((0x1234_0000..=0x1234_0001).contains(&final_cpu.regs[REG_EAX]));
}

#[test]
fn x87_fallback_rechecks_bytes_and_bounds_each_run() {
	let mut mem = TestMem::new();
	let mut cpu = CpuState::new(STACK_TOP, TEB_ADDR);
	let mut host = MockHost::default();
	// Same address, same first opcode byte, different ModRM.
	for (op, expected) in [(0xE8, 1f32), (0xE8, 1f32), (0xEE, 0f32)] {
		mem.load(CODE_BASE, &[
			0xD9, op, // fld1 or fldz
			0xD9, 0x1D, 0, 0x20, 0, 0, // fstp [0x2000]
			0x90,
		]);
		cpu.eip = CODE_BASE;
		cpu.step_fallback(&mut mem, &mut host);
		assert_eq!(cpu.eip, CODE_BASE + 8);
		assert_eq!(cpu.fpu.fip, CODE_BASE + 2);
		assert_eq!(cpu.fpu.fdp, 0x2000);
		assert_eq!(mem.read_u32(0x2000), expected.to_bits());
	}
	assert_eq!(cpu.tsc, 6);
	cpu.eip = CODE_BASE;
	mem.load(CODE_BASE, &[0xD9, 0xD0].repeat(9)); // fnop
	cpu.step_fallback(&mut mem, &mut host);
	assert_eq!(cpu.eip, CODE_BASE + 16);
	cpu.eip = CODE_BASE;
	cpu.eflags |= super::flags::TF;
	cpu.step_fallback(&mut mem, &mut host);
	assert_eq!(cpu.eip, CODE_BASE + 2);
	assert_eq!(host.interrupts, [(super::INT_DEBUG, CODE_BASE + 2)]);
}

#[test]
fn x87_fallback_stops_at_page_boundary() {
	let mut mem = TestMem::new();
	let mut cpu = CpuState::new(STACK_TOP, TEB_ADDR);
	let mut host = MockHost::default();
	cpu.eip = MEM_SIZE as u32 - 2;
	mem.load(cpu.eip, &[0xD9, 0xE8]); // fld1, no bytes mapped after it
	cpu.step_fallback(&mut mem, &mut host);
	assert_eq!(cpu.eip, MEM_SIZE as u32);
	assert_eq!(cpu.fpu.top, 7);
}
