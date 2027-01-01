// SPDX-License-Identifier: GPL-2.0-only

use crate::{
	aot::{
		AOT_EXIT_BOP, AOT_EXIT_BUDGET, AOT_EXIT_INTERPRET, AOT_EXIT_RETURN, AOT_FLAG_RELOCATABLE,
		AOT_FLAG_WOWPPC, AOT_MAGIC, AOT_MAX_CALL_DEPTH, AOT_VERSION, AotEntry, AotHeader,
		AotRegistry, PeFingerprint,
		cfg::{DiscoveredProgram, discover_program, discover_raw_function},
		fingerprint_mapped_pe,
		lift::{LiftOutput, TargetMode, lift_program},
		pe::PeImage,
	},
	cpu::{
		BopHost, CpuState, Memory, REG_EAX, REG_EBX, REG_ECX, REG_EDX, REG_ESI, REG_ESP,
		StepOutcome, flags::TF,
	},
	nt4::BOP_UNSIMULATE,
};
use core::ffi::{CStr, c_char, c_int, c_void};
use pelite::pe32::{Pe, PeFile, exports::GetProcAddress as PeGetProcAddress};
use std::{
	collections::{BTreeMap, BTreeSet},
	env,
	ffi::CString,
	fs,
	path::Path,
	process::Command,
	sync::atomic::{AtomicU32, Ordering},
};

const CODE_BASE: u32 = 0x1000;
const DATA_BASE: u32 = 0x3000;
const STACK_TOP: u32 = 0x5000;
const TEB_ADDR: u32 = 0x6000;
const MEM_SIZE: usize = 0x8000;

static TMP_SEQ: AtomicU32 = AtomicU32::new(1);

const RTLD_NOW: c_int = 2;

unsafe extern "C" {
	fn dlopen(filename: *const c_char, flags: c_int) -> *mut c_void;
	fn dlsym(handle: *mut c_void, symbol: *const c_char) -> *mut c_void;
	fn dlclose(handle: *mut c_void) -> c_int;
	fn dlerror() -> *const c_char;
}

#[repr(align(16))]
struct TestMem {
	ram: [u8; MEM_SIZE],
}

impl TestMem {
	fn new() -> Box<Self> {
		Box::new(Self {
			ram: [0u8; MEM_SIZE],
		})
	}

	fn load(&mut self, addr: u32, bytes: &[u8]) {
		let s = addr as usize;
		self.ram[s..s + bytes.len()].copy_from_slice(bytes);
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

struct LoadedHostAot {
	handle: *mut c_void,
	so_path: std::path::PathBuf,
	header: &'static AotHeader,
}

impl Drop for LoadedHostAot {
	fn drop(&mut self) {
		unsafe {
			dlclose(self.handle);
		}
		let _ = fs::remove_file(&self.so_path);
	}
}

fn compile_and_load_host_aot(ir: &str) -> LoadedHostAot {
	let id = TMP_SEQ.fetch_add(1, Ordering::Relaxed);
	let pid = std::process::id();
	let ll_path = env::temp_dir().join(format!("wx86_aot_test_{pid}_{id}.ll"));
	let so_path = env::temp_dir().join(format!("wx86_aot_test_{pid}_{id}.so"));
	fs::write(&ll_path, ir).expect("write test .ll");

	let out = Command::new("clang")
		.arg("-O2")
		.arg("-shared")
		.arg("-fPIC")
		.arg("-Wno-override-module")
		.arg("-x")
		.arg("ir")
		.arg(&ll_path)
		.arg("-o")
		.arg(&so_path)
		.output()
		.expect("run host clang");
	let _ = fs::remove_file(&ll_path);
	assert!(
		out.status.success(),
		"host clang failed:\n{}\nIR:\n{ir}",
		String::from_utf8_lossy(&out.stderr)
	);

	let c_path = CString::new(so_path.to_str().unwrap()).unwrap();
	let handle = unsafe { dlopen(c_path.as_ptr(), RTLD_NOW) };
	assert!(!handle.is_null(), "dlopen failed: {:?}", unsafe {
		CStr::from_ptr(dlerror())
	});
	let sym = unsafe { dlsym(handle, c"Wx86AotHeader".as_ptr()) };
	assert!(!sym.is_null(), "missing Wx86AotHeader symbol");
	let header = unsafe { &*(sym as *const AotHeader) };
	LoadedHostAot {
		handle,
		so_path,
		header,
	}
}

fn lift_host_code(code: &[u8], func_entries: &[u32]) -> (PeFingerprint, LiftOutput) {
	lift_raw_code(code, func_entries, TargetMode::Host64Test)
}

fn lift_raw_code(
	code: &[u8],
	func_entries: &[u32],
	mode: TargetMode,
) -> (PeFingerprint, LiftOutput) {
	let entry_set: BTreeSet<u32> = func_entries.iter().copied().collect();
	let mut functions = BTreeMap::new();
	for &fe in func_entries {
		let f = discover_raw_function(CODE_BASE, code, fe, &entry_set);
		if !f.uses_seh {
			functions.insert(fe, f);
		}
	}
	let prog = DiscoveredProgram {
		functions,
		highlow_relocs: BTreeSet::new(),
		skipped_seh: 0,
		skipped_empty: 0,
		skipped_invalid_speculative: 0,
	};
	let fp = PeFingerprint {
		image_base: CODE_BASE,
		size_of_image: 0x2000,
		time_date_stamp: 0x1234_5678,
		entry_point_rva: 0,
		code_hash: 0xDEAD_BEEF_CAFE_BABE,
	};
	let lifted = lift_program(&prog, fp, mode);
	(fp, lifted)
}

/// Runs `code` (loaded at `CODE_BASE`) both on Tier 0 interpreter and on real
/// host `clang -O2`-compiled AOT code (with Tier 0 fallback), asserting exact
/// register, flag, XMM, host-BOP, and RAM equivalence.
fn assert_aot_lockstep(
	code: &[u8],
	func_entries: &[u32],
	init_mem: impl Fn(&mut TestMem),
	init_cpu: impl Fn(&mut CpuState),
) -> (CpuState, usize, usize) {
	// Reference run on Tier 0 interpreter.
	let mut ref_mem = TestMem::new();
	ref_mem.load(CODE_BASE, code);
	init_mem(&mut ref_mem);
	let mut ref_cpu = CpuState::new(STACK_TOP, TEB_ADDR);
	ref_cpu.eip = CODE_BASE;
	init_cpu(&mut ref_cpu);
	let mut ref_host = MockHost::default();
	ref_cpu.run(&mut *ref_mem, &mut ref_host);

	let (fp, lifted) = lift_host_code(code, func_entries);
	let loaded = compile_and_load_host_aot(&lifted.ir);
	assert!(fp.matches_header(loaded.header, CODE_BASE));

	let mut registry = AotRegistry::new();
	assert!(registry.register(loaded.handle, CODE_BASE, loaded.header));

	let mut aot_mem = TestMem::new();
	aot_mem.load(CODE_BASE, code);
	init_mem(&mut aot_mem);
	let mut aot_cpu = CpuState::new(STACK_TOP, TEB_ADDR);
	aot_cpu.eip = CODE_BASE;
	init_cpu(&mut aot_cpu);
	let mut aot_host = MockHost::default();

	let mut aot_calls = 0usize;
	let mut tier0_steps = 0usize;
	loop {
		if let Some((func, base_delta)) = registry.lookup(aot_cpu.eip) {
			aot_calls += 1;
			let reason = unsafe {
				func(
					&mut aot_cpu,
					aot_mem.ram.as_mut_ptr(),
					AOT_MAX_CALL_DEPTH,
					base_delta,
				)
			};
			match reason {
				AOT_EXIT_RETURN | AOT_EXIT_BUDGET => {}
				AOT_EXIT_BOP => {
					let bop_addr = aot_cpu.eip;
					let bop_num = aot_mem.read_u8(bop_addr + 2);
					aot_cpu.eip = bop_addr + 8;
					if bop_num == BOP_UNSIMULATE {
						break;
					}
					aot_host.dispatch_bop(&mut aot_cpu, bop_addr);
				}
				AOT_EXIT_INTERPRET => {
					tier0_steps += 1;
					if aot_cpu.step(&mut *aot_mem, &mut aot_host) == StepOutcome::Unsimulate {
						break;
					}
				}
				other => panic!("unexpected AOT exit reason {other}"),
			}
		} else {
			tier0_steps += 1;
			if aot_cpu.step(&mut *aot_mem, &mut aot_host) == StepOutcome::Unsimulate {
				break;
			}
		}
		assert!(aot_calls + tier0_steps < 100_000, "AOT test runaway");
	}

	assert_eq!(aot_cpu.regs, ref_cpu.regs, "GPR mismatch");
	assert_eq!(aot_cpu.eip, ref_cpu.eip, "EIP mismatch");
	assert_eq!(
		aot_cpu.get_eflags(),
		ref_cpu.get_eflags(),
		"EFLAGS mismatch (aot={:#x}, ref={:#x})",
		aot_cpu.get_eflags(),
		ref_cpu.get_eflags()
	);
	assert_eq!(aot_cpu.xmm, ref_cpu.xmm, "XMM mismatch");
	assert_eq!(aot_host, ref_host, "BOP/interrupt host mismatch");
	assert_eq!(aot_mem.ram, ref_mem.ram, "RAM mismatch");
	(aot_cpu, aot_calls, tier0_steps)
}

#[test]
fn aot_wowppc_shared_data_and_single_step() {
	// Run the WOWPPC IR directly on the host. All guest reads, including
	// POPFD's stack operand, point into the simulated x86 shared page.
	extern "C" fn read_shared(addr: u32, bytes: u32) -> u64 {
		match (addr, bytes) {
			(0x7FFE_002C, 4) => 0x014C_014C,
			(0x7FFE_0300, 2) => 0x548D,
			(0x7FFE_02F0, 1) => 0x81,
			(0x7FFE_0014, 8) => 0x1234_5678_90AB_CDEF,
			(0x7FFE_0080, 4) => 0x302,
			_ => 0,
		}
	}
	#[rustfmt::skip]
	let code = [
		0x8B, 0x41, 0x2C,                         // mov eax, [ecx+0x2c]
		0x0F, 0xB7, 0x15, 0x00, 0x03, 0xFE, 0x7F, // movzx edx, word [0x7ffe0300]
		0x0F, 0xB6, 0x99, 0xF0, 0x02, 0, 0,       // movzx ebx, byte [ecx+0x2f0]
		0xF2, 0x0F, 0x10, 0x41, 0x14,             // movsd xmm0, [ecx+0x14]
		0x8D, 0x71, 0x30,                         // lea esi, [ecx+0x30]
		0x9D,                                     // popfd
		0x40,                                     // inc eax
		0xCC,                                     // int3
	];
	let (fp, lifted) = lift_raw_code(&code, &[CODE_BASE], TargetMode::WowPpc);
	let loaded = compile_and_load_host_aot(&lifted.ir);
	assert!(fp.matches_target(loaded.header, CODE_BASE, AOT_FLAG_WOWPPC));
	assert!(!fp.matches_header(loaded.header, CODE_BASE));
	let mut reg = AotRegistry::new();
	assert!(reg.register(loaded.handle, CODE_BASE, loaded.header));
	let (func, delta) = reg.lookup(CODE_BASE).expect("entry");
	let mut cpu = CpuState::new(0x7FFE_0080, TEB_ADDR);
	cpu.eip = CODE_BASE;
	cpu.regs[REG_ECX] = 0x7FFE_0000;
	let reason = unsafe { func(&mut cpu, read_shared as *mut u8, AOT_MAX_CALL_DEPTH, delta) };
	assert_eq!(reason, AOT_EXIT_BUDGET);
	assert_ne!(cpu.eflags & TF, 0);
	assert_eq!(cpu.eip, CODE_BASE + code.len() as u32 - 2);
	assert_eq!(cpu.regs[REG_ESP], 0x7FFE_0084);
	assert_eq!(cpu.regs[REG_EAX], 0x014C_014C);
	assert_eq!(cpu.regs[REG_EDX], 0x548D);
	assert_eq!(cpu.regs[REG_EBX], 0x81);
	assert_eq!(cpu.xmm[0], 0x1234_5678_90AB_CDEF);
	assert_eq!(cpu.regs[REG_ESI], 0x7FFE_0030);
}

#[cfg(feature = "wowppc")]
#[test]
fn aot_lockstep_xp_sp1_syscall_gate() {
	#[rustfmt::skip]
	let code = [
		0xBA, 0, 3, 0xFE, 0x7F, // mov edx, 0x7FFE0300
		0xFF, 0xD2,              // call edx
		0x40,                    // inc eax
		0xC4, 0xC4, BOP_UNSIMULATE, 0, 0, 0, 0, 0,
	];
	let (cpu, calls, steps) = assert_aot_lockstep(&code, &[CODE_BASE], |_| {}, |_| {});
	assert_eq!(cpu.regs[REG_EDX], STACK_TOP + 4);
	assert_eq!(cpu.regs[REG_ESP], STACK_TOP);
	assert_eq!(cpu.regs[REG_EAX], 1);
	assert_eq!(calls, 2); // entry and resume after the external call
	assert_eq!(steps, 3); // lea edx, [esp+8] / int 2e / ret
}

#[test]
fn aot_lockstep_alu_flags_shifts_and_loop() {
	#[rustfmt::skip]
	let code: Vec<u8> = vec![
		// mov eax, 0x12345678; bswap eax; mov ebx, fs:[0x18]
		0xB8, 0x78, 0x56, 0x34, 0x12,
		0x0F, 0xC8,
		0x64, 0x8B, 0x1D, 0x18, 0x00, 0x00, 0x00,
		// mov ecx, 50; xor edx, edx
		0xB9, 50, 0, 0, 0,
		0x31, 0xD2,
		// loop_top (offset 21):
		// add edx, ecx; shl eax, 1; adc edx, 3; rol eax, 5; xor eax, edx
		0x01, 0xCA,
		0xD1, 0xE0,
		0x83, 0xD2, 0x03,
		0xC1, 0xC0, 0x05,
		0x31, 0xD0,
		// dec ecx; cmp ecx, 0; jg loop_top (-18 = 0xEE)
		0x49,
		0x83, 0xF9, 0x00,
		0x7F, 0xEE,
		// test CMOVcc, SETcc, IMUL, SHLD, SHRD, BTS/BSF/BSR, 8/16-bit widths
		0x39, 0xD8,                         // cmp eax, ebx
		0x0F, 0x47, 0xC3,                   // cmova eax, ebx
		0x0F, 0x95, 0xC1,                   // setne cl
		0x69, 0xF0, 0x07, 0x00, 0x00, 0x00, // imul esi, eax, 7
		0x0F, 0xA4, 0xDE, 0x05,             // shld esi, ebx, 5
		0x0F, 0xAC, 0xD6, 0x03,             // shrd esi, edx, 3
		0x0F, 0xBA, 0xEE, 0x0B,             // bts esi, 11
		0x0F, 0xBC, 0xFE,                   // bsf edi, esi
		0x0F, 0xBD, 0xD6,                   // bsr edx, esi
		0x66, 0x05, 0xFF, 0x7F,             // add ax, 0x7fff
		0x80, 0xDC, 0x01,                   // sbb ah, 1
		// BOP_UNSIMULATE
		0xC4, 0xC4, BOP_UNSIMULATE, 0x01, 0, 0, 0, 0,
	];

	let (_, aot_calls, tier0_steps) = assert_aot_lockstep(
		&code,
		&[CODE_BASE],
		|mem| {
			mem.write_u32(TEB_ADDR + 0x18, 0x7FFD_E000);
		},
		|_| {},
	);
	assert_eq!(aot_calls, 1);
	assert_eq!(tier0_steps, 0);
}

#[test]
fn aot_lockstep_direct_and_indirect_calls() {
	// Layout:
	// +0x00: main: call helper1; call [DATA_BASE + ecx*4]; call $+0; pop edi;
	// BOP_UNSIMULATE +0x40: helper1 (stdcall ret 4): mov eax, [esp+4]; add eax,
	// 100; ret 4 +0x60: helper2: imul eax, eax, 3; ret
	let mut code = vec![0x90u8; 0x80];
	let h1_va = CODE_BASE + 0x40;
	let h2_va = CODE_BASE + 0x60;

	// main at +0x00
	let mut main = Vec::new();
	main.extend_from_slice(&[0x6A, 0x2A]); // push 42
	let rel_h1 = (h1_va as i32) - ((CODE_BASE + 2 + 5) as i32);
	main.push(0xE8);
	main.extend_from_slice(&rel_h1.to_le_bytes()); // call helper1
	main.extend_from_slice(&[0xB9, 0x01, 0x00, 0x00, 0x00]); // mov ecx, 1
	// call dword ptr [DATA_BASE + ecx*4] -> FF 14 8D <DATA_BASE>
	main.extend_from_slice(&[0xFF, 0x14, 0x8D]);
	main.extend_from_slice(&DATA_BASE.to_le_bytes());
	// call $+0; pop edi
	main.extend_from_slice(&[0xE8, 0, 0, 0, 0, 0x5F]);
	// BOP_UNSIMULATE
	main.extend_from_slice(&[0xC4, 0xC4, BOP_UNSIMULATE, 0x01, 0, 0, 0, 0]);
	code[..main.len()].copy_from_slice(&main);

	// helper1 at +0x40: mov eax, [esp+4]; add eax, 100; ret 4
	let h1 = [0x8B, 0x44, 0x24, 0x04, 0x83, 0xC0, 100, 0xC2, 0x04, 0x00];
	code[0x40..0x40 + h1.len()].copy_from_slice(&h1);

	// helper2 at +0x60: imul eax, eax, 3; ret
	let h2 = [0x6B, 0xC0, 0x03, 0xC3];
	code[0x60..0x60 + h2.len()].copy_from_slice(&h2);

	let (cpu, aot_calls, tier0_steps) = assert_aot_lockstep(
		&code,
		&[CODE_BASE, h1_va, h2_va],
		|mem| {
			mem.write_u32(DATA_BASE, h1_va);
			mem.write_u32(DATA_BASE + 4, h2_va);
		},
		|_| {},
	);
	assert_eq!(cpu.regs[REG_EAX], (42 + 100) * 3);
	// Direct call + indirect call stayed 100% inside the single AOT entry!
	assert_eq!(aot_calls, 1);
	assert_eq!(tier0_steps, 0);
}

#[test]
fn aot_lockstep_unaligned_and_scalar_sse2() {
	#[rustfmt::skip]
	let code: Vec<u8> = vec![
		// Unaligned 32-bit store/load at DATA_BASE + 1
		0xB8, 0x44, 0x33, 0x22, 0x11,                       // mov eax, 0x11223344
		0xA3, 0x01, 0x30, 0x00, 0x00,                       // mov [0x3001], eax
		0x8B, 0x1D, 0x01, 0x30, 0x00, 0x00,                 // mov ebx, [0x3001]
		// Scalar SSE2: cvtsi2sd xmm0, eax; movsd xmm1, [0x3011] (unaligned f64!);
		// addsd xmm0, xmm1; mulsd xmm0, xmm1; ucomisd xmm0, xmm1; cvttsd2si ecx, xmm0
		0xB8, 0x2A, 0x00, 0x00, 0x00,                       // mov eax, 42
		0xF2, 0x0F, 0x2A, 0xC0,                             // cvtsi2sd xmm0, eax
		0xF2, 0x0F, 0x10, 0x0D, 0x11, 0x30, 0x00, 0x00,     // movsd xmm1, [0x3011]
		0xF2, 0x0F, 0x58, 0xC1,                             // addsd xmm0, xmm1
		0xF2, 0x0F, 0x59, 0xC1,                             // mulsd xmm0, xmm1
		0x66, 0x0F, 0x2E, 0xC1,                             // ucomisd xmm0, xmm1
		0xF2, 0x0F, 0x2C, 0xC8,                             // cvttsd2si ecx, xmm0
		// Overflow / NaN cvttsd2si guard -> must yield 0x8000_0000
		0xF2, 0x0F, 0x10, 0x15, 0x20, 0x30, 0x00, 0x00,     // movsd xmm2, [0x3020] (1e20)
		0xF2, 0x0F, 0x2C, 0xD2,                             // cvttsd2si edx, xmm2
		// BOP_UNSIMULATE
		0xC4, 0xC4, BOP_UNSIMULATE, 0x01, 0, 0, 0, 0,
	];

	let (cpu, aot_calls, tier0_steps) = assert_aot_lockstep(
		&code,
		&[CODE_BASE],
		|mem| {
			mem.write_u64(DATA_BASE + 0x11, 2.5f64.to_bits());
			mem.write_u64(DATA_BASE + 0x20, 1.0e20f64.to_bits());
		},
		|_| {},
	);
	assert_eq!(cpu.regs[1], 111); // (42 + 2.5) * 2.5 = 111.25 -> 111
	assert_eq!(cpu.regs[2], 0x8000_0000);
	assert_eq!(aot_calls, 1);
	assert_eq!(tier0_steps, 0);
}

#[test]
fn aot_lockstep_tier0_fallback_and_resume() {
	// Contains `cpuid` (unsupported in LLVM lifter) inside the function:
	// must drop to Tier 0 for `cpuid`, then immediately resume in AOT!
	#[rustfmt::skip]
	let code: Vec<u8> = vec![
		0xB8, 0, 0, 0, 0,   // mov eax, 0
		0x0F, 0xA2,         // cpuid -> Tier 0!
		0x83, 0xC0, 5,      // add eax, 5 -> resumes in AOT!
		0xC4, 0xC4, BOP_UNSIMULATE, 0x01, 0, 0, 0, 0,
	];

	let (cpu, aot_calls, tier0_steps) = assert_aot_lockstep(&code, &[CODE_BASE], |_| {}, |_| {});
	assert!(cpu.regs[REG_EAX] >= 6);
	assert_eq!(tier0_steps, 1);
	assert_eq!(aot_calls, 2);
}

#[test]
fn aot_lockstep_lock_div_and_rep_strings() {
	// Exercises LOCK INC/DEC/CMPXCHG/XADD, 32-bit DIV/IDIV, and REP MOVSD /
	// REP STOSB / REPNE SCASB entirely inside Tier 2 AOT (0 Tier 0 steps!).
	#[rustfmt::skip]
	let code: Vec<u8> = vec![
		0xBA, 0x00, 0x30, 0x00, 0x00, // mov edx, DATA_BASE (0x3000)
		0xF0, 0xFF, 0x42, 0x00,       // lock inc dword ptr [edx] (-1 -> 0)
		0xF0, 0xFF, 0x4A, 0x00,       // lock dec dword ptr [edx] (0 -> -1)
		0xB8, 0xFF, 0xFF, 0xFF, 0xFF, // mov eax, -1
		0xB9, 0x07, 0x00, 0x00, 0x00, // mov ecx, 7
		0xF0, 0x0F, 0xB1, 0x4A, 0x00, // lock cmpxchg [edx], ecx ([edx]=7, ZF=1)
		0xF0, 0x0F, 0xC1, 0x4A, 0x00, // lock xadd [edx], ecx ([edx]=14, ecx=7)
		// 32-bit IDIV: -100 / 7 -> eax=-14, edx=-2
		0xB8, 0x9C, 0xFF, 0xFF, 0xFF, // mov eax, -100
		0x99,                         // cdq
		0xF7, 0xF9,                   // idiv ecx
		0x89, 0x05, 0x04, 0x30, 0x00, 0x00, // mov [0x3004], eax
		0x89, 0x15, 0x08, 0x30, 0x00, 0x00, // mov [0x3008], edx
		// 32-bit DIV: 100 / 7 -> eax=14, edx=2
		0xB8, 100, 0, 0, 0,           // mov eax, 100
		0x31, 0xD2,                   // xor edx, edx
		0xF7, 0xF1,                   // div ecx
		// REP MOVSD: copy 3 dwords from 0x3020 -> 0x3040
		0xFC,                         // cld
		0xBE, 0x20, 0x30, 0x00, 0x00, // mov esi, 0x3020
		0xBF, 0x40, 0x30, 0x00, 0x00, // mov edi, 0x3040
		0xB9, 3, 0, 0, 0,             // mov ecx, 3
		0xF3, 0xA5,                   // rep movsd
		// REP STOSB: fill 5 bytes of 0x5A at 0x3060
		0xBF, 0x60, 0x30, 0x00, 0x00, // mov edi, 0x3060
		0xB9, 5, 0, 0, 0,             // mov ecx, 5
		0xB0, 0x5A,                   // mov al, 0x5A
		0xF3, 0xAA,                   // rep stosb
		// REPNE SCASB: strlen("hello\0") at 0x3080
		0xBF, 0x80, 0x30, 0x00, 0x00, // mov edi, 0x3080
		0xB9, 0xFF, 0xFF, 0xFF, 0xFF, // mov ecx, -1
		0x30, 0xC0,                   // xor al, al
		0xF2, 0xAE,                   // repne scasb
		0xC4, 0xC4, BOP_UNSIMULATE, 0x01, 0, 0, 0, 0,
	];

	let (cpu, aot_calls, tier0_steps) = assert_aot_lockstep(
		&code,
		&[CODE_BASE],
		|mem| {
			mem.write_u32(DATA_BASE, u32::MAX);
			mem.write_u32(DATA_BASE + 0x20, 0x1122_3344);
			mem.write_u32(DATA_BASE + 0x24, 0x5566_7788);
			mem.write_u32(DATA_BASE + 0x28, 0x99AA_BBCC);
			mem.load(DATA_BASE + 0x80, b"hello\0world");
		},
		|_| {},
	);
	assert_eq!(cpu.regs[REG_ECX], (!5u32).wrapping_sub(1)); // -1 - 6 = -7
	assert_eq!(aot_calls, 1);
	assert_eq!(tier0_steps, 0);
}

#[test]
fn aot_keeps_stack_probes_after_optimization() {
	// MSVC _chkstk touches each page with TEST, then immediately replaces
	// its flags. Comparing the final CPU state cannot detect a missing read.
	#[rustfmt::skip]
	let code = [
		0x81, 0xE9, 0, 0x10, 0, 0, // sub ecx, 4096
		0x2D, 0, 0x10, 0, 0,       // sub eax, 4096
		0x85, 0x01,                // test [ecx], eax
		0x3D, 0, 0x10, 0, 0,       // cmp eax, 4096
		0x73, 0xEC,                // jae loop
		0xC4, 0xC4, BOP_UNSIMULATE, 0, 0, 0, 0, 0,
	];
	let (_, lifted) = lift_host_code(&code, &[CODE_BASE]);
	let path = env::temp_dir().join(format!("wx86_probe_{}.ll", std::process::id()));
	fs::write(&path, lifted.ir).expect("write stack probe IR");
	let out = Command::new("clang")
		.args(["-O2", "-S", "-emit-llvm", "-x", "ir", "-o", "-"])
		.arg(&path)
		.output()
		.expect("optimize stack probe");
	let _ = fs::remove_file(path);
	assert!(
		out.status.success(),
		"{}",
		String::from_utf8_lossy(&out.stderr)
	);
	let ir = String::from_utf8(out.stdout).expect("optimized LLVM IR");
	for align in ["align 4", "align 1"] {
		assert!(
			ir.lines()
				.any(|line| line.contains("load volatile i32") && line.contains(align)),
			"missing {align} stack probe"
		);
	}
}

#[test]
fn aot_memory_xchg_is_implicitly_locked() {
	#[rustfmt::skip]
	let code = [
		0x87, 0x01, // xchg [ecx], eax
		0x93,       // xchg ebx, eax
		0xC4, 0xC4, BOP_UNSIMULATE, 0, 0, 0, 0, 0,
	];
	let (_, lifted) = lift_host_code(&code, &[CODE_BASE]);
	assert_eq!(lifted.ir.matches("atomicrmw xchg").count(), 1);
	for addr in [DATA_BASE, DATA_BASE + 1] {
		let (_, _, steps) = assert_aot_lockstep(
			&code,
			&[CODE_BASE],
			|mem| mem.write_u32(addr, 123),
			|cpu| {
				cpu.regs[REG_ECX] = addr;
				cpu.regs[REG_EAX] = 456;
			},
		);
		assert_eq!(steps == 0, addr == DATA_BASE);
	}
}

#[test]
fn aot_skips_fs_seh_functions() {
	// `mov fs:[0], esp; mov eax, 1; ret`
	let code: [u8; 13] = [
		0x64, 0x89, 0x25, 0x00, 0x00, 0x00, 0x00, 0xB8, 0x01, 0x00, 0x00, 0x00, 0xC3,
	];
	let f = discover_raw_function(CODE_BASE, &code, CODE_BASE, &BTreeSet::new());
	assert!(
		f.uses_seh,
		"function writing to FS:[0] must be flagged as SEH"
	);
}

#[test]
fn aot_registry_lookup_and_invalidation() {
	unsafe extern "C" fn dummy(_: *mut CpuState, _: *mut u8, _: u32, _: u32) -> u32 {
		0
	}
	let entries = [
		AotEntry {
			x86_rva: 0x1000,
			func: dummy,
		},
		AotEntry {
			x86_rva: 0x1040,
			func: dummy,
		},
	];
	let hdr = AotHeader {
		magic: AOT_MAGIC,
		version: AOT_VERSION,
		image_base: 0x1000_0000,
		size_of_image: 0x4000,
		time_date_stamp: 1,
		entry_point_rva: 0x1000,
		code_hash_lo: 0,
		code_hash_hi: 0,
		entry_count: entries.len() as u32,
		flags: AOT_FLAG_RELOCATABLE,
		entries: entries.as_ptr(),
	};

	let mut reg = AotRegistry::new();
	let fake_hmod = 0x1234usize as *mut c_void;
	// Register the relocatable DLL at a REBASED address 0x0200_0000 !=
	// 0x1000_0000.
	let rebased = 0x0200_0000u32;
	assert!(reg.register(fake_hmod, rebased, &hdr));
	let (_, delta) = reg.lookup(rebased + 0x1000).expect("hit at rebased RVA");
	assert_eq!(delta, rebased.wrapping_sub(0x1000_0000));
	assert!(reg.lookup(rebased + 0x1040).is_some());
	assert!(reg.lookup(rebased + 0x1020).is_none());

	// Probed range tracking avoids repeat `VirtualQuery` syscalls per module.
	reg.mark_probed_range(rebased, rebased + 0x4000);
	assert!(reg.is_eip_probed(rebased + 0x1020));
	assert!(!reg.is_eip_probed(0x1000_1000));

	// Non-overlapping flush preserves module and probed ranges.
	assert!(reg.invalidate_range(0x1000_0000, 0x2000).is_empty());
	assert!(reg.lookup(rebased + 0x1000).is_some());
	assert!(reg.is_eip_probed(rebased + 0x1020));

	// Overlapping flush invalidates module and probed range, returning handle
	// for FreeLibrary.
	let freed = reg.invalidate_range(rebased + 0x1000, 0x100);
	assert_eq!(freed, vec![fake_hmod]);
	assert!(reg.lookup(rebased + 0x1000).is_none());
	assert!(!reg.is_eip_probed(rebased + 0x1020));
}

#[test]
fn aot_shared_tail_fallthrough_does_not_loop_and_skips_consecutive_unsupported() {
	// Regression test for two real BYOND bugs:
	// 1. A speculative function falling through into an already-covered
	//    (`covered_ips`) block that is also in `block_starts` must exit to
	//    `next` instead of looping back to `bb.start_eip`.
	// 2. Consecutive unsupported instructions (`cpuid; cpuid`) must not
	//    register an unsupported-only resume point in AOT_REGISTRY.
	let mut code = vec![0x90u8; 0x60];
	// Speculative function at CODE_BASE + 0x00:
	//   test ecx, ecx; jz shared_tail (+0x10); add eax, 3; /* falls through to
	// shared_tail */ 0x00: 85 C9       test ecx, ecx
	// 0x02: 74 05       jz +5 (to 0x09 -> wait, let's place shared_tail at
	// 0x0A) 0x04: 83 C0 03    add eax, 3
	// 0x07: 90 90 90    nop; nop; nop
	// 0x0A (shared_tail, confirmed entry):
	//   add eax, 10; cpuid; cpuid; add eax, 5; BOP_UNSIMULATE
	let spec_fn: &[u8] = &[
		0x85, 0xC9, // test ecx, ecx
		0x74, 0x06, // jz +6 -> 0x0A
		0x83, 0xC0, 0x03, // add eax, 3
		0x90, 0x90, 0x90, // pad to 0x0A
	];
	let shared_tail: &[u8] = &[
		0x83,
		0xC0,
		0x0A, // 0x0A: add eax, 10
		0x0F,
		0xA2, // 0x0D: cpuid (unsupported #1)
		0x0F,
		0xA2, // 0x0F: cpuid (unsupported #2)
		0x83,
		0xC0,
		0x05, // 0x11: add eax, 5
		0xC4,
		0xC4,
		BOP_UNSIMULATE,
		0x01,
		0,
		0,
		0,
		0,
	];
	code[0x00..0x0A].copy_from_slice(spec_fn);
	code[0x0A..0x0A + shared_tail.len()].copy_from_slice(shared_tail);

	let mut fake_img = vec![0u8; (CODE_BASE as usize) + code.len()];
	fake_img[CODE_BASE as usize..CODE_BASE as usize + code.len()].copy_from_slice(&code);
	let fake_pe = PeImage {
		image_base: 0,
		size_of_image: fake_img.len() as u32,
		entry_point: Some(CODE_BASE + 0x0A), // confirmed first -> covers 0x0A..
		exec_ranges: vec![(CODE_BASE, CODE_BASE + code.len() as u32)],
		iat_ranges: Vec::new(),
		exports: Vec::new(),
		tls_callbacks: Vec::new(),
		reloc_code_targets: vec![CODE_BASE], // speculative -> falls through into covered 0x0A!
		highlow_relocs: BTreeSet::new(),
		rdata_code_targets: Vec::new(),
		fingerprint: PeFingerprint {
			image_base: 0,
			size_of_image: 0x4000,
			time_date_stamp: 9,
			entry_point_rva: CODE_BASE + 0x0A,
			code_hash: 0x55AA_1234,
		},
		image: fake_img,
	};
	let prog = discover_program(&fake_pe, false);
	let lifted = lift_program(&prog, fake_pe.fingerprint, TargetMode::Host64Test);
	let loaded = compile_and_load_host_aot(&lifted.ir);
	let mut reg = AotRegistry::new();
	assert!(reg.register(loaded.handle, 0, loaded.header));

	// Second `cpuid` at CODE_BASE + 0x0F must NOT be registered as an AOT
	// entry.
	assert!(reg.lookup(CODE_BASE + 0x0F).is_none());
	// First lifted instruction after both `cpuid`s (`add eax, 5` at +0x11) MUST
	// resume in AOT.
	assert!(reg.lookup(CODE_BASE + 0x11).is_some());

	// Execute starting at speculative `CODE_BASE` with ECX=1 (fallthrough path
	// into covered `0x0A`). Without the fallthrough fix this looped forever!
	let mut mem = TestMem::new();
	mem.load(CODE_BASE, &code);
	let mut cpu = CpuState::new(STACK_TOP, TEB_ADDR);
	cpu.eip = CODE_BASE;
	cpu.regs[REG_EAX] = 1;
	cpu.regs[REG_ECX] = 1;
	let mut host = MockHost::default();
	let mut aot_calls = 0usize;
	let mut tier0_steps = 0usize;
	for _ in 0..32 {
		if let Some((func, delta)) = reg.lookup(cpu.eip) {
			aot_calls += 1;
			let reason = unsafe { func(&mut cpu, mem.ram.as_mut_ptr(), AOT_MAX_CALL_DEPTH, delta) };
			match reason {
				AOT_EXIT_RETURN | AOT_EXIT_BUDGET => {}
				AOT_EXIT_BOP => {
					let bop_num = mem.read_u8(cpu.eip + 2);
					cpu.eip += 8;
					if bop_num == BOP_UNSIMULATE {
						break;
					}
				}
				AOT_EXIT_INTERPRET => {
					tier0_steps += 1;
					if cpu.step(&mut *mem, &mut host) == StepOutcome::Unsimulate {
						break;
					}
				}
				other => panic!("unexpected exit {other}"),
			}
		} else {
			tier0_steps += 1;
			if cpu.step(&mut *mem, &mut host) == StepOutcome::Unsimulate {
				break;
			}
		}
	}
	// After `add eax, 3; add eax, 10`, `cpuid` overwrites EAX with leaf 1,
	// then `add eax, 5` runs in AOT.
	assert_eq!(tier0_steps, 2, "two consecutive cpuid steps on Tier 0");
	assert_eq!(
		aot_calls, 3,
		"spec_fn -> shared_tail -> resume at +0x11 (no zero-work bounce on second cpuid)"
	);
}

#[test]
fn aot_lockstep_rebased_dll_and_string_movsd() {
	// Lifted as if the DLL's preferred base were `0x1000_0000` (code at
	// +0x1000, data at +0x3000), then executed REBASED at `0x0000_0000` (code
	// at 0x1000, data at 0x3000, `delta = -0x1000_0000`)! Also includes x86
	// string `MOVSD` (`0xA5`) to verify it falls back cleanly to Tier 0 without
	// panicking.
	let pref_base = 0x1000_0000u32;
	let pref_code = pref_base + CODE_BASE;
	let pref_data = pref_base + DATA_BASE;
	let pref_helper = pref_code + 0x40;

	let mut code = vec![0x90u8; 0x60];
	let mut relocs = BTreeSet::new();
	let mut m = Vec::new();
	// mov eax, [pref_data] -> A1 <disp32> (reloc at +1)
	m.push(0xA1);
	relocs.insert(pref_code + m.len() as u32);
	m.extend_from_slice(&pref_data.to_le_bytes());
	// mov esi, pref_data -> BE <imm32> (reloc)
	m.push(0xBE);
	relocs.insert(pref_code + m.len() as u32);
	m.extend_from_slice(&pref_data.to_le_bytes());
	// mov edi, pref_data + 0x20 -> BF <imm32> (reloc)
	m.push(0xBF);
	relocs.insert(pref_code + m.len() as u32);
	m.extend_from_slice(&(pref_data + 0x20).to_le_bytes());
	// movsd (string op 0xA5 -> Tier 0 fallback, then resumes in AOT!)
	m.push(0xA5);
	// call dword ptr [pref_data + 4] -> FF 15 <disp32> (reloc)
	m.extend_from_slice(&[0xFF, 0x15]);
	relocs.insert(pref_code + m.len() as u32);
	m.extend_from_slice(&(pref_data + 4).to_le_bytes());
	// add eax, [pref_data + 0x20] -> 03 05 <disp32> (reloc)
	m.extend_from_slice(&[0x03, 0x05]);
	relocs.insert(pref_code + m.len() as u32);
	m.extend_from_slice(&(pref_data + 0x20).to_le_bytes());
	// BOP_UNSIMULATE
	m.extend_from_slice(&[0xC4, 0xC4, BOP_UNSIMULATE, 0x01, 0, 0, 0, 0]);
	code[..m.len()].copy_from_slice(&m);

	// helper at +0x40: add eax, 7; ret
	let helper = [0x83, 0xC0, 0x07, 0xC3];
	code[0x40..0x40 + helper.len()].copy_from_slice(&helper);

	// Build relocatable AOT module at `pref_base`.
	let entry_set: BTreeSet<u32> = [pref_code, pref_helper].into_iter().collect();
	// Discover using a PeImage-like slice at `pref_code`.
	let mut fake_img = vec![0u8; (CODE_BASE as usize) + code.len()];
	fake_img[CODE_BASE as usize..CODE_BASE as usize + code.len()].copy_from_slice(&code);
	let fake_pe = PeImage {
		image_base: pref_base,
		size_of_image: fake_img.len() as u32,
		entry_point: Some(pref_code),
		exec_ranges: vec![(pref_code, pref_code + code.len() as u32)],
		iat_ranges: Vec::new(),
		exports: vec![pref_helper],
		tls_callbacks: Vec::new(),
		reloc_code_targets: Vec::new(),
		highlow_relocs: relocs.clone(),
		rdata_code_targets: Vec::new(),
		fingerprint: PeFingerprint {
			image_base: pref_base,
			size_of_image: 0x4000,
			time_date_stamp: 7,
			entry_point_rva: CODE_BASE,
			code_hash: 0x1122_3344_5566_7788,
		},
		image: fake_img,
	};
	let prog = discover_program(&fake_pe, false);
	assert_eq!(prog.functions.len(), entry_set.len());
	let lifted = lift_program(&prog, fake_pe.fingerprint, TargetMode::Host64Test);
	let loaded = compile_and_load_host_aot(&lifted.ir);
	assert_ne!(loaded.header.flags & AOT_FLAG_RELOCATABLE, 0);

	// Relocate guest code bytes to `actual_base = 0` (`delta = -pref_base`)
	// exactly as Windows NT 4.0's PE loader does when rebasing a DLL!
	let actual_base = 0u32;
	let delta = actual_base.wrapping_sub(pref_base);
	let mut rebased_code = code.clone();
	for &rva_va in &relocs {
		let off = (rva_va - pref_code) as usize;
		let v = u32::from_le_bytes(rebased_code[off..off + 4].try_into().unwrap());
		rebased_code[off..off + 4].copy_from_slice(&v.wrapping_add(delta).to_le_bytes());
	}

	// Reference run on Tier 0 interpreter with rebased code & data.
	let mut ref_mem = TestMem::new();
	ref_mem.load(CODE_BASE, &rebased_code);
	ref_mem.write_u32(DATA_BASE, 100);
	ref_mem.write_u32(DATA_BASE + 4, CODE_BASE + 0x40); // rebased helper ptr!
	let mut ref_cpu = CpuState::new(STACK_TOP, TEB_ADDR);
	ref_cpu.eip = CODE_BASE;
	let mut ref_host = MockHost::default();
	ref_cpu.run(&mut *ref_mem, &mut ref_host);
	assert_eq!(ref_cpu.regs[REG_EAX], 207); // 100 + 7 + 100 (copied via string MOVSD)

	// Rebased AOT run at `actual_base = 0`!
	assert!(
		fake_pe
			.fingerprint
			.matches_header(loaded.header, actual_base)
	);
	let mut reg = AotRegistry::new();
	assert!(reg.register(loaded.handle, actual_base, loaded.header));

	let mut aot_mem = TestMem::new();
	aot_mem.load(CODE_BASE, &rebased_code);
	aot_mem.write_u32(DATA_BASE, 100);
	aot_mem.write_u32(DATA_BASE + 4, CODE_BASE + 0x40);
	let mut aot_cpu = CpuState::new(STACK_TOP, TEB_ADDR);
	aot_cpu.eip = CODE_BASE;
	let mut aot_host = MockHost::default();
	let mut aot_calls = 0;
	let mut tier0_steps = 0;
	loop {
		if let Some((func, d)) = reg.lookup(aot_cpu.eip) {
			aot_calls += 1;
			let reason = unsafe {
				func(
					&mut aot_cpu,
					aot_mem.ram.as_mut_ptr(),
					AOT_MAX_CALL_DEPTH,
					d,
				)
			};
			match reason {
				AOT_EXIT_RETURN | AOT_EXIT_BUDGET => {}
				AOT_EXIT_BOP => {
					let bop_addr = aot_cpu.eip;
					let bop_num = aot_mem.read_u8(bop_addr + 2);
					aot_cpu.eip = bop_addr + 8;
					if bop_num == BOP_UNSIMULATE {
						break;
					}
					aot_host.dispatch_bop(&mut aot_cpu, bop_addr);
				}
				AOT_EXIT_INTERPRET => {
					tier0_steps += 1;
					if aot_cpu.step(&mut *aot_mem, &mut aot_host) == StepOutcome::Unsimulate {
						break;
					}
				}
				other => panic!("unexpected exit {other}"),
			}
		} else {
			tier0_steps += 1;
			if aot_cpu.step(&mut *aot_mem, &mut aot_host) == StepOutcome::Unsimulate {
				break;
			}
		}
	}
	assert_eq!(aot_cpu.regs, ref_cpu.regs);
	assert_eq!(aot_cpu.eip, ref_cpu.eip);
	assert_eq!(aot_mem.ram, ref_mem.ram);
	assert_eq!(tier0_steps, 1); // only string MOVSD
	assert_eq!(aot_calls, 2); // entry + resume after string MOVSD
}

#[test]
fn aot_pe_fingerprint_and_ppc32_dll_build() {
	let llvm_bin = Path::new("/opt/llvm-ppc-nt/bin");
	if !llvm_bin.join("clang").exists() || !llvm_bin.join("lld-link").exists() {
		return;
	}
	if Command::new("i686-w64-mingw32-gcc")
		.arg("--version")
		.output()
		.is_err()
	{
		return;
	}

	let id = TMP_SEQ.fetch_add(1, Ordering::Relaxed);
	let pid = std::process::id();
	let c_path = env::temp_dir().join(format!("wx86_aot_pe_{pid}_{id}.c"));
	let exe_path = env::temp_dir().join(format!("wx86_aot_pe_{pid}_{id}.exe"));
	let ll_path = env::temp_dir().join(format!("wx86_aot_pe_{pid}_{id}.ll"));
	let obj_path = env::temp_dir().join(format!("wx86_aot_pe_{pid}_{id}.obj"));
	let dll_path = env::temp_dir().join(format!("wx86_aot_pe_{pid}_{id}.aot.dll"));

	fs::write(
		&c_path,
		r#"
static int mix(int x) { return (x * 1664525) + 1013904223; }
int __stdcall entry(void) {
	int acc = 1;
	for (int i = 0; i < 100; i++) acc ^= mix(i);
	return acc;
}
"#,
	)
	.unwrap();

	let st = Command::new("i686-w64-mingw32-gcc")
		.args(["-O2", "-nostdlib", "-Wl,-e,_entry@0", "-o"])
		.arg(&exe_path)
		.arg(&c_path)
		.status()
		.unwrap();
	assert!(st.success(), "mingw gcc failed");

	let raw = fs::read(&exe_path).unwrap();
	let pe = PeImage::parse(&raw).expect("parse real i386 PE");
	assert!(pe.entry_point.is_some());

	// Simulate an executable section with a virtual tail, and one
	// populated entirely by the loader. In both cases the mapped image
	// stays full sized, but the AOT compiler must stop at the last byte
	// supplied by the file.
	let file = PeFile::from_bytes(&raw).unwrap();
	let text = file
		.section_headers()
		.iter()
		.find(|s| s.name_bytes() == b".text")
		.unwrap();
	let start = pe.image_base + text.VirtualAddress;
	let offset = &text.SizeOfRawData as *const u32 as usize - raw.as_ptr() as usize;
	for size in [0u32, 3] {
		let mut partial = raw.clone();
		partial[offset..offset + 4].copy_from_slice(&size.to_le_bytes());
		let partial = PeImage::parse(&partial).unwrap();
		assert_eq!(partial.image.len(), pe.image.len());
		assert_eq!(partial.is_exec_va(start), size != 0);
		assert!(!partial.is_exec_va(start + size));
		assert_eq!(partial.read_u8(start + size), 0);
	}

	// Verify in-memory `fingerprint_mapped_pe` equals offline
	// `PeImage::fingerprint`.
	let mapped_fp = unsafe { fingerprint_mapped_pe(pe.image.as_ptr()) }.expect("mapped fp");
	assert_eq!(mapped_fp.size_of_image, pe.fingerprint.size_of_image);
	assert_eq!(mapped_fp.time_date_stamp, pe.fingerprint.time_date_stamp);
	assert_eq!(mapped_fp.entry_point_rva, pe.fingerprint.entry_point_rva);
	assert_eq!(mapped_fp.code_hash, pe.fingerprint.code_hash);

	let prog = discover_program(&pe, false);
	assert!(!prog.functions.is_empty());
	#[cfg(feature = "wowppc")]
	let (ir, count, subsystem) = {
		let mut output = super::blocks::encode::emit(&pe, &prog);
		(
			output.modules.remove(0),
			output.entry_count,
			"/subsystem:native,5.01",
		)
	};
	#[cfg(not(feature = "wowppc"))]
	let (ir, count, subsystem) = {
		let output = lift_program(&prog, pe.fingerprint, TargetMode::Ppc32Nt);
		(output.ir, output.entry_count, "/subsystem:windows,4.00")
	};
	assert!(count > 0);
	fs::write(&ll_path, ir).unwrap();
	let clang_out = Command::new(llvm_bin.join("clang"))
		.args([
			"-target",
			"powerpcle-pc-windows-msvc",
			"-mcpu=7400",
			"-mno-altivec",
			"-O2",
			"-Wno-override-module",
			"-c",
			"-x",
			"ir",
		])
		.arg(&ll_path)
		.arg("-o")
		.arg(&obj_path)
		.output()
		.unwrap();
	assert!(
		clang_out.status.success(),
		"PPC clang failed:\n{}",
		String::from_utf8_lossy(&clang_out.stderr)
	);

	let link_out = Command::new(llvm_bin.join("lld-link"))
		.args([
			"/dll",
			"/machine:ppc",
			"/noentry",
			"/noimplib",
			"/nodefaultlib",
			subsystem,
		])
		.arg(format!("/out:{}", dll_path.display()))
		.arg(&obj_path)
		.output()
		.unwrap();
	assert!(
		link_out.status.success(),
		"PPC lld-link failed:\n{}",
		String::from_utf8_lossy(&link_out.stderr)
	);

	// Inspect the generated PowerPC `.aot.dll` with `pelite`.
	const IMAGE_FILE_MACHINE_POWERPC: u16 = 0x01F0;
	let dll_raw = fs::read(&dll_path).unwrap();
	let dll_pe = PeFile::from_bytes(&dll_raw).expect("valid PPC PE32 DLL");
	assert_eq!(dll_pe.file_header().Machine, IMAGE_FILE_MACHINE_POWERPC);
	assert!(dll_pe.imports().is_err(), ".aot.dll must have zero imports");
	assert!(
		dll_pe.get_proc_address("Wx86AotHeader").is_ok(),
		".aot.dll must export Wx86AotHeader"
	);

	#[cfg(feature = "wowppc")]
	{
		let opt = dll_pe.optional_header();
		let mut hdr = crate::wowppc::sidecar::file_header(&dll_raw).expect("valid block archive");
		let flags = AOT_FLAG_WOWPPC | super::AOT_FLAG_BLOCKS;
		assert_eq!(hdr.version, super::BLOCK_VERSION);
		for version in 3..=super::BLOCK_VERSION + 1 {
			hdr.version = version;
			assert_eq!(
				mapped_fp.matches_target(&hdr, pe.image_base, flags),
				(4..=super::BLOCK_VERSION).contains(&version)
			);
		}
		hdr.version = super::BLOCK_VERSION;
		assert!(mapped_fp.matches_target(&hdr, pe.image_base, flags));
		assert!(!mapped_fp.matches_target(&hdr, pe.image_base, AOT_FLAG_WOWPPC));
		assert_eq!(hdr.entry_count as usize, count);
		let offset = hdr.entries as usize - dll_raw.as_ptr() as usize;
		let n = u32::from_le_bytes(*dll_raw[offset..].first_chunk().unwrap()) as usize;
		let blob = &dll_raw[offset + 4..offset + 4 + n];
		let table = unsafe { super::blocks::BlockTable::new(blob) }.unwrap();
		let mut registry = AotRegistry::new();
		let handle = opt.ImageBase as *mut c_void;
		assert!(!registry.register(handle, pe.image_base, &hdr));
		assert!(registry.register_image(handle, pe.image_base, &hdr, Some(table)));
		let entry = pe.entry_point.unwrap();
		assert!(registry.has_blocks(entry));
		assert!(!registry.has_functions());
		assert!(registry.lookup(entry).is_none());
		let helpers = super::blocks::BlockHelpers {
			materialize_flags: 0x1234_5678,
			x87: 0x1234_9000,
			cmpxchg64: 0xFFFF_EC40,
			syscall: 0x1234_A000,
			div64: 0x1234_B000,
		};
		let block = registry.block(entry, helpers).expect("entry block");
		assert_eq!(block.entry_eip, entry);
		assert_eq!(registry.invalidate_range(entry, 1), [handle]);
		assert!(!registry.has_blocks(entry));
		assert!(registry.block(entry, helpers).is_none());
		assert!(!mapped_fp.matches_header(&hdr, pe.image_base));
	}

	for p in [&c_path, &exe_path, &ll_path, &obj_path, &dll_path] {
		let _ = fs::remove_file(p);
	}
}
