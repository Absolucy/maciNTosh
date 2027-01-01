// SPDX-License-Identifier: GPL-2.0-only

#[cfg(feature = "profile")]
use crate::nt4::profile;
use crate::{
	aot::{
		AOT_EXIT_BOP, AOT_EXIT_BUDGET, AOT_EXIT_INTERPRET, AOT_EXIT_RETURN, AOT_MAX_CALL_DEPTH,
		AotHeader, AotRegistry, fingerprint_mapped_pe,
	},
	cpu::{
		BopHost, CpuState, Memory, REG_EAX, REG_EBP, REG_EBX, REG_ECX, REG_EDI, REG_EDX, REG_ESI,
		REG_ESP, SIM_RUNNING, StepOutcome, flags::TF,
	},
	jit::{
		BLOCK_BUDGET, CODE_CACHE_BYTES, EXIT_BOP, EXIT_CHAIN, EXIT_INTERPRET, EXIT_UNSIMULATE,
		ExceptionPointers, JitHelpers,
		cache::{JitCache, MrswLock},
		compile::{CompileOutcome, compile_block},
		trampoline::{flush_icache_range, jit_enter_ppc, materialize_flags_code_addr},
	},
	nt4::{
		BOP_UNSIMULATE, BOPFL_DIRECTCALL, BopInstr, ContextWx86, Wx86CpuHint, Wx86Tib,
		imports::{
			CloseHandle, CreateEventA, FreeLibrary, GetDirectCallInfo, GetFileAttributesA,
			GetModuleFileNameA, GetProcAddress, GetProcessHeap, HEAP_ZERO_MEMORY, HeapAlloc,
			HeapFree, INVALID_FILE_ATTRIBUTES, LoadLibraryA, MEM_COMMIT, MEM_IMAGE, MEM_RESERVE,
			MemoryBasicInformation, PAGE_EXECUTE_READWRITE, ResetEvent, SetEvent, Sleep,
			SuspendThread, TerminateThread, VirtualAlloc, VirtualQuery, WAIT_OBJECT_0,
			WaitForSingleObject, Wx86DispatchBop, Wx86RaiseInterrupt, wx86_current_tib,
		},
	},
};
use core::{
	ffi::c_void,
	ptr::{null, null_mut, read_unaligned, write_unaligned},
	sync::atomic::{AtomicU32, Ordering},
};

static JIT_LOCK: MrswLock = MrswLock::new();
static mut JIT_CACHE: Option<JitCache> = None;
static mut AOT_REGISTRY: Option<AotRegistry> = None;

struct NativeMemory;

impl Memory for NativeMemory {
	#[inline(always)]
	fn read_u8(&self, addr: u32) -> u8 {
		unsafe { *(addr as *const u8) }
	}

	#[inline(always)]
	fn read_u16(&self, addr: u32) -> u16 {
		// Unaligned access avoids slow NT4 PPC alignment traps in
		// KiEmulateReference.
		unsafe { read_unaligned(addr as *const u16) }
	}

	#[inline(always)]
	fn read_u32(&self, addr: u32) -> u32 {
		unsafe { read_unaligned(addr as *const u32) }
	}

	#[inline(always)]
	fn write_u8(&mut self, addr: u32, val: u8) {
		unsafe { *(addr as *mut u8) = val }
	}

	#[inline(always)]
	fn write_u16(&mut self, addr: u32, val: u16) {
		unsafe { write_unaligned(addr as *mut u16, val) }
	}

	#[inline(always)]
	fn write_u32(&mut self, addr: u32, val: u32) {
		unsafe { write_unaligned(addr as *mut u32, val) }
	}

	#[inline(always)]
	fn read_u64(&self, addr: u32) -> u64 {
		unsafe { read_unaligned(addr as *const u64) }
	}

	#[inline(always)]
	fn write_u64(&mut self, addr: u32, val: u64) {
		unsafe { write_unaligned(addr as *mut u64, val) }
	}

	#[inline(always)]
	fn read_u128(&self, addr: u32) -> u128 {
		unsafe { read_unaligned(addr as *const u128) }
	}

	#[inline(always)]
	fn write_u128(&mut self, addr: u32, val: u128) {
		unsafe { write_unaligned(addr as *mut u128, val) }
	}

	#[inline]
	fn atomic_cmpxchg32(&mut self, addr: u32, expected: u32, new: u32) -> Result<u32, u32> {
		if (addr & 3) == 0 {
			let cell = unsafe { &*(addr as *const AtomicU32) };
			cell.compare_exchange(expected, new, Ordering::SeqCst, Ordering::SeqCst)
		} else {
			let cur = self.read_u32(addr);
			if cur == expected {
				self.write_u32(addr, new);
				Ok(cur)
			} else {
				Err(cur)
			}
		}
	}

	#[inline]
	fn atomic_xadd32(&mut self, addr: u32, delta: u32) -> u32 {
		if (addr & 3) == 0 {
			let cell = unsafe { &*(addr as *const AtomicU32) };
			cell.fetch_add(delta, Ordering::SeqCst)
		} else {
			let cur = self.read_u32(addr);
			self.write_u32(addr, cur.wrapping_add(delta));
			cur
		}
	}

	#[inline]
	fn atomic_xchg32(&mut self, addr: u32, val: u32) -> u32 {
		if (addr & 3) == 0 {
			let cell = unsafe { &*(addr as *const AtomicU32) };
			cell.swap(val, Ordering::SeqCst)
		} else {
			let cur = self.read_u32(addr);
			self.write_u32(addr, val);
			cur
		}
	}
}

struct Wx86Host;

impl BopHost for Wx86Host {
	#[inline]
	fn dispatch_bop(&mut self, _cpu: &mut CpuState, bop_addr: u32) {
		unsafe {
			Wx86DispatchBop(bop_addr as *const BopInstr);
		}
	}

	#[inline]
	fn raise_interrupt(&mut self, cpu: &mut CpuState, vector: u32, has_param: bool, param: u32) {
		unsafe {
			Wx86RaiseInterrupt(
				vector,
				cpu.eip,
				cpu.regs[REG_ESP],
				i32::from(has_param),
				param,
			);
		}
	}

	#[inline]
	fn notify_safepoint(&mut self, cpu: &CpuState) {
		if !cpu.parked_event.is_null() {
			unsafe {
				SetEvent(cpu.parked_event);
			}
		}
	}

	#[inline]
	fn wait_safepoint_resume(&mut self, cpu: &CpuState) {
		if !cpu.resume_event.is_null() {
			unsafe {
				WaitForSingleObject(cpu.resume_event, 20);
			}
		} else {
			unsafe {
				Sleep(0);
			}
		}
	}
}

/// Yields cleanly under `MrswLock` contention without priority-inversion
/// livelock: on single-CPU NT 4.0, `Sleep(0)` never yields to lower-priority
/// threads, so after a few fast yields we fall back to `Sleep(1)` so any
/// lower-priority lock holder can run immediately.
#[inline]
unsafe fn lock_read_nt() {
	let mut spins = 0u32;
	JIT_LOCK.lock_read(|| {
		#[cfg(feature = "profile")]
		profile::LOCK_R_Y.fetch_add(1, Ordering::Relaxed);
		spins = spins.wrapping_add(1);
		unsafe {
			Sleep(u32::from(spins > 16));
		}
	});
}

#[inline]
unsafe fn lock_write_nt() {
	let mut spins = 0u32;
	JIT_LOCK.lock_write(|| {
		#[cfg(feature = "profile")]
		profile::LOCK_W_Y.fetch_add(1, Ordering::Relaxed);
		spins = spins.wrapping_add(1);
		unsafe {
			Sleep(u32::from(spins > 16));
		}
	});
}

unsafe fn acquire_sync_lock(cpu: &CpuState) {
	let mut spins = 0u32;
	while cpu
		.sync_lock
		.compare_exchange(0, 1, Ordering::Acquire, Ordering::Relaxed)
		.is_err()
	{
		spins = spins.wrapping_add(1);
		unsafe {
			Sleep(u32::from(spins > 16));
		}
	}
}

unsafe fn ensure_safepoint_events(cpu: &mut CpuState) {
	unsafe {
		if cpu.parked_event.is_null() {
			cpu.parked_event = CreateEventA(null_mut(), 1, 0, null());
		}
		if cpu.resume_event.is_null() {
			cpu.resume_event = CreateEventA(null_mut(), 1, 0, null());
		}
	}
}

unsafe fn close_safepoint_events(cpu: &mut CpuState) {
	unsafe {
		if !cpu.parked_event.is_null() {
			CloseHandle(cpu.parked_event);
			cpu.parked_event = null_mut();
		}
		if !cpu.resume_event.is_null() {
			CloseHandle(cpu.resume_event);
			cpu.resume_event = null_mut();
		}
	}
}

#[inline]
unsafe fn current_cpu() -> *mut CpuState {
	unsafe {
		let tib = wx86_current_tib();
		if tib.is_null() {
			return null_mut();
		}
		(*tib).cpu_context.cast::<CpuState>()
	}
}

#[unsafe(no_mangle)]
pub extern "C" fn CpuProcessInit() -> i32 {
	unsafe {
		if (*core::ptr::addr_of!(AOT_REGISTRY)).is_none() {
			*core::ptr::addr_of_mut!(AOT_REGISTRY) = Some(AotRegistry::new());
		}
		if (*core::ptr::addr_of!(JIT_CACHE)).is_none() {
			let buf = VirtualAlloc(
				null_mut(),
				CODE_CACHE_BYTES,
				MEM_COMMIT | MEM_RESERVE,
				PAGE_EXECUTE_READWRITE,
			);
			if !buf.is_null() {
				let cache = JitCache::new(
					buf.cast::<u32>(),
					buf as u32,
					CODE_CACHE_BYTES / core::mem::size_of::<u32>(),
				);
				*core::ptr::addr_of_mut!(JIT_CACHE) = Some(cache);
			}
		}
	}
	1
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn CpuThreadInit(wx86_tib: *mut Wx86Tib, teb: *mut c_void) -> i32 {
	if wx86_tib.is_null() {
		return 0;
	}
	unsafe {
		if !(*wx86_tib).cpu_context.is_null() {
			return 1;
		}
		let mem = HeapAlloc(
			GetProcessHeap(),
			HEAP_ZERO_MEMORY,
			core::mem::size_of::<CpuState>(),
		)
		.cast::<CpuState>();
		if mem.is_null() {
			return 0;
		}
		mem.write(CpuState::new((*wx86_tib).initial_sp, teb as u32));
		(*wx86_tib).cpu_context = mem.cast::<c_void>();
		1
	}
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn CpuThreadTerm() -> i32 {
	#[cfg(feature = "profile")]
	profile::dump_now(unsafe { crate::nt4::imports::GetTickCount() });
	unsafe {
		let tib = wx86_current_tib();
		if !tib.is_null() && !(*tib).cpu_context.is_null() {
			let ptr = (*tib).cpu_context;
			(*tib).cpu_context = null_mut();
			close_safepoint_events(&mut *ptr.cast::<CpuState>());
			HeapFree(GetProcessHeap(), 0, ptr);
		}
		1
	}
}

#[inline]
unsafe fn dispatch_bop_fast(cpu: &mut CpuState, bop_addr: u32) {
	unsafe {
		let bop_ptr = bop_addr as *const BopInstr;
		let bop = read_unaligned(bop_ptr);
		if (bop.flags & BOPFL_DIRECTCALL) != 0
			&& bop.ret_size <= 4
			&& matches!(bop.arg_size, 0 | 4 | 8 | 12)
		{
			let func = GetDirectCallInfo(bop_ptr);
			if !func.is_null() {
				#[cfg(feature = "profile")]
				profile::BOP_FAST.fetch_add(1, Ordering::Relaxed);
				let esp = cpu.regs[REG_ESP];
				let tib = wx86_current_tib();
				if !tib.is_null() {
					(*tib).in_cpu_simulation = 0;
				}
				let ret: u32 = match bop.arg_size {
					0 => {
						let f: extern "C" fn() -> u32 = core::mem::transmute(func);
						f()
					}
					4 => {
						let a0 = read_unaligned(esp.wrapping_add(4) as *const u32);
						let f: extern "C" fn(u32) -> u32 = core::mem::transmute(func);
						f(a0)
					}
					8 => {
						let a0 = read_unaligned(esp.wrapping_add(4) as *const u32);
						let a1 = read_unaligned(esp.wrapping_add(8) as *const u32);
						let f: extern "C" fn(u32, u32) -> u32 = core::mem::transmute(func);
						f(a0, a1)
					}
					12 => {
						let a0 = read_unaligned(esp.wrapping_add(4) as *const u32);
						let a1 = read_unaligned(esp.wrapping_add(8) as *const u32);
						let a2 = read_unaligned(esp.wrapping_add(12) as *const u32);
						let f: extern "C" fn(u32, u32, u32) -> u32 = core::mem::transmute(func);
						f(a0, a1, a2)
					}
					_ => 0,
				};
				if !tib.is_null() {
					(*tib).in_cpu_simulation = 1;
				}
				match bop.ret_size {
					1 => cpu.regs[REG_EAX] = (cpu.regs[REG_EAX] & !0xFF) | (ret & 0xFF),
					2 => cpu.regs[REG_EAX] = (cpu.regs[REG_EAX] & !0xFFFF) | (ret & 0xFFFF),
					4 => cpu.regs[REG_EAX] = ret,
					_ => {}
				}
				return;
			}
		}
		#[cfg(feature = "profile")]
		profile::BOP_SLOW.fetch_add(1, Ordering::Relaxed);
		Wx86DispatchBop(bop_ptr);
	}
}

/// Probes once per mapped `MEM_IMAGE` x86 PE for a sidecar `<module>.aot.dll`,
/// validates its PE fingerprint and load base, and registers it into
/// `AOT_REGISTRY`.
unsafe fn try_load_aot_for_eip(cpu: &mut CpuState, host: &mut Wx86Host, eip: u32) -> bool {
	unsafe {
		let Some(aot) = (*core::ptr::addr_of_mut!(AOT_REGISTRY)).as_mut() else {
			return false;
		};

		// Fast path: check cached probed address ranges BEFORE calling
		// `VirtualQuery`, so repeated `InterpretOne` instructions in non-AOT
		// DLLs (e.g. `WICRTDLL`/`MSVCRT`) never hit the kernel.
		lock_read_nt();
		let already = aot.is_eip_probed(eip);
		JIT_LOCK.unlock_read();
		if already {
			return false;
		}

		let mut mbi = MemoryBasicInformation {
			base_address: null_mut(),
			allocation_base: null_mut(),
			allocation_protect: 0,
			region_size: 0,
			state: 0,
			protect: 0,
			mem_type: 0,
		};
		if VirtualQuery(
			eip as *const c_void,
			&mut mbi,
			core::mem::size_of::<MemoryBasicInformation>(),
		) == 0
		{
			return false;
		}
		let region_start = mbi.base_address as u32;
		let region_end = region_start.saturating_add(mbi.region_size as u32);
		if mbi.mem_type != MEM_IMAGE || mbi.allocation_base.is_null() {
			lock_write_nt();
			aot.mark_probed_range(region_start, region_end);
			JIT_LOCK.unlock_write();
			return false;
		}
		let alloc_base = mbi.allocation_base as u32;
		let fp = fingerprint_mapped_pe(mbi.allocation_base.cast::<u8>());
		let probe_end = fp
			.map(|f| alloc_base.saturating_add(f.size_of_image))
			.unwrap_or(region_end)
			.max(region_end);

		// Mark the whole mapped PE image probed immediately so missing or
		// mismatched `.aot.dll` files never call `VirtualQuery` or touch the
		// filesystem more than once per mapped PE.
		lock_write_nt();
		let raced = aot.is_eip_probed(eip);
		if !raced {
			aot.mark_probed_range(alloc_base, probe_end);
		}
		JIT_LOCK.unlock_write();
		if raced {
			return false;
		}

		let Some(fp) = fp else {
			return false;
		};

		let mut path = [0u8; 520];
		let len = GetModuleFileNameA(mbi.allocation_base, path.as_mut_ptr(), 500) as usize;
		if len == 0 || len >= 500 {
			return false;
		}
		let suffix = b".aot.dll\0";
		path[len..len + suffix.len()].copy_from_slice(suffix);

		if GetFileAttributesA(path.as_ptr()) == INVALID_FILE_ATTRIBUTES {
			return false;
		}

		// Leave simulation and clear `UseKnownWx86Dll` so
		// `ntdll!LdrpWx86MapDll` loads the native PowerPC `.aot.dll` as a RISC
		// module.
		cpu.leave_running(host);
		let tib = wx86_current_tib();
		let saved_known = if !tib.is_null() {
			let prev = (*tib).use_known_wx86_dll;
			(*tib).in_cpu_simulation = 0;
			(*tib).use_known_wx86_dll = 0;
			prev
		} else {
			0
		};

		let hmod = LoadLibraryA(path.as_ptr());
		let mut valid_hdr: *const AotHeader = null();
		if !hmod.is_null() {
			let hdr_ptr =
				GetProcAddress(hmod, c"Wx86AotHeader".as_ptr().cast::<u8>()).cast::<AotHeader>();
			if !hdr_ptr.is_null() && fp.matches_header(&*hdr_ptr, alloc_base) {
				valid_hdr = hdr_ptr;
				#[cfg(feature = "profile")]
				profile::log_aot_event("AOT_OK", &path, alloc_base, (*hdr_ptr).entry_count);
			} else {
				#[cfg(feature = "profile")]
				profile::log_aot_event(
					"AOT_MISMATCH",
					&path,
					alloc_base,
					if hdr_ptr.is_null() {
						0
					} else {
						(*hdr_ptr).flags
					},
				);
				FreeLibrary(hmod);
			}
		} else {
			#[cfg(feature = "profile")]
			profile::log_aot_event("AOT_LOAD_FAIL", &path, alloc_base, 0);
		}

		if !tib.is_null() {
			(*tib).use_known_wx86_dll = saved_known;
			(*tib).in_cpu_simulation = 1;
		}
		cpu.enter_running(host);

		if valid_hdr.is_null() {
			return false;
		}

		lock_write_nt();
		let ok = aot.register(hmod, alloc_base, &*valid_hdr);
		JIT_LOCK.unlock_write();
		if !ok {
			cpu.leave_running(host);
			if !tib.is_null() {
				(*tib).in_cpu_simulation = 0;
			}
			FreeLibrary(hmod);
			if !tib.is_null() {
				(*tib).in_cpu_simulation = 1;
			}
			cpu.enter_running(host);
			return false;
		}
		true
	}
}

#[inline]
fn interpret_fallback(
	cpu: &mut CpuState,
	mem: &mut NativeMemory,
	host: &mut Wx86Host,
) -> StepOutcome {
	#[cfg(feature = "profile")]
	let before = cpu.tsc;
	let outcome = cpu.step_fallback(mem, host);
	#[cfg(feature = "profile")]
	profile::T0_STEPS.fetch_add(cpu.tsc.wrapping_sub(before) as u32, Ordering::Relaxed);
	outcome
}

unsafe fn run_jit(cpu: &mut CpuState, cache: &mut JitCache) {
	let mut mem = NativeMemory;
	let mut host = Wx86Host;
	let helpers = JitHelpers {
		materialize_flags_code: materialize_flags_code_addr(),
		x87_code: 0,
		cmpxchg64_code: 0,
		syscall_code: 0,
		div64_code: unsafe { *(crate::jit::jit_div64_32 as *const () as *const u32) },
	};

	cpu.enter_running(&mut host);
	loop {
		#[cfg(feature = "profile")]
		profile::maybe_dump();
		if cpu.suspend_req.load(Ordering::Relaxed) != 0 {
			cpu.park_at_safepoint(&mut host);
			cpu.enter_running(&mut host);
		}
		if (cpu.eflags & TF) != 0 {
			if cpu.step(&mut mem, &mut host) == StepOutcome::Unsimulate {
				cpu.leave_running(&mut host);
				return;
			}
			continue;
		}

		unsafe { lock_read_nt() };
		let aot_hit = unsafe {
			(*core::ptr::addr_of!(AOT_REGISTRY))
				.as_ref()
				.and_then(|r| r.lookup_cached(cpu.eip, &mut cpu.aot_cache, &mut cpu.aot_cache_gen))
		};
		if let Some((mut func, mut base_delta)) = aot_hit {
			cpu.jit_in_code.store(1, Ordering::Release);
			let mut reason = AOT_EXIT_RETURN;
			for step_i in 0..64 {
				#[cfg(feature = "profile")]
				profile::AOT_ENT.fetch_add(1, Ordering::Relaxed);
				reason = unsafe { func(cpu, null_mut(), AOT_MAX_CALL_DEPTH, base_delta) };
				if reason != AOT_EXIT_RETURN || (cpu.eflags & TF) != 0 {
					break;
				}
				#[cfg(feature = "profile")]
				{
					profile::AOT_RET.fetch_add(1, Ordering::Relaxed);
					profile::sample_eip(cpu.eip);
				}
				if step_i == 63 {
					break;
				}
				let next = unsafe {
					(*core::ptr::addr_of!(AOT_REGISTRY)).as_ref().and_then(|r| {
						r.lookup_cached(cpu.eip, &mut cpu.aot_cache, &mut cpu.aot_cache_gen)
					})
				};
				if let Some((nf, nd)) = next {
					func = nf;
					base_delta = nd;
				} else {
					break;
				}
			}
			cpu.jit_in_code.store(0, Ordering::Release);
			JIT_LOCK.unlock_read();

			match reason {
				AOT_EXIT_RETURN => {}
				AOT_EXIT_BUDGET => {
					#[cfg(feature = "profile")]
					{
						profile::AOT_BGT.fetch_add(1, Ordering::Relaxed);
						profile::sample_eip(cpu.eip);
					}
				}
				AOT_EXIT_BOP => {
					#[cfg(feature = "profile")]
					profile::AOT_BOP.fetch_add(1, Ordering::Relaxed);
					let bop_addr = cpu.eip;
					let bop_num = mem.read_u8(bop_addr.wrapping_add(2));
					cpu.eip = bop_addr.wrapping_add(8);
					if bop_num == BOP_UNSIMULATE {
						cpu.leave_running(&mut host);
						return;
					}
					cpu.leave_running(&mut host);
					unsafe { dispatch_bop_fast(cpu, bop_addr) };
					cpu.enter_running(&mut host);
				}
				AOT_EXIT_INTERPRET => {
					#[cfg(feature = "profile")]
					{
						profile::AOT_INT.fetch_add(1, Ordering::Relaxed);
						profile::sample_eip(cpu.eip);
					}
					if interpret_fallback(cpu, &mut mem, &mut host) == StepOutcome::Unsimulate {
						cpu.leave_running(&mut host);
						return;
					}
				}
				_ => {}
			}
			continue;
		}

		let cur_gen = cache.generation();
		let ppc_entry = cache.lookup(cpu.eip);
		if let Some(entry) = ppc_entry {
			#[cfg(feature = "profile")]
			{
				profile::JIT_ENT.fetch_add(1, Ordering::Relaxed);
				profile::sample_eip(cpu.eip);
			}
			cpu.jit_in_code.store(1, Ordering::Release);
			let exit = unsafe {
				jit_enter_ppc(
					entry,
					cpu,
					cache.dispatch_table_ptr(),
					BLOCK_BUDGET,
					core::ptr::null(),
				)
			};
			cpu.jit_in_code.store(0, Ordering::Release);
			JIT_LOCK.unlock_read();

			match exit.reason {
				EXIT_UNSIMULATE => {
					cpu.leave_running(&mut host);
					return;
				}
				EXIT_BOP => {
					#[cfg(feature = "profile")]
					profile::JIT_BOP.fetch_add(1, Ordering::Relaxed);
					cpu.leave_running(&mut host);
					unsafe { dispatch_bop_fast(cpu, exit.payload) };
					cpu.enter_running(&mut host);
				}
				EXIT_INTERPRET => {
					#[cfg(feature = "profile")]
					{
						profile::JIT_INT.fetch_add(1, Ordering::Relaxed);
						profile::sample_eip(cpu.eip);
					}
					if interpret_fallback(cpu, &mut mem, &mut host) == StepOutcome::Unsimulate {
						cpu.leave_running(&mut host);
						return;
					}
				}
				EXIT_CHAIN => {
					#[cfg(feature = "profile")]
					profile::JIT_CHN.fetch_add(1, Ordering::Relaxed);
					let slot_idx = exit.payload as usize;
					let target_eip = exit.next_eip;
					// If `target_eip` belongs to a loaded AOT module, let the
					// top of the loop dispatch straight to Tier 2 AOT instead
					// of duplicating it into Tier 1 JIT.
					let in_aot = unsafe {
						lock_read_nt();
						let hit = (*core::ptr::addr_of!(AOT_REGISTRY))
							.as_ref()
							.and_then(|r| {
								r.lookup_cached(
									target_eip,
									&mut cpu.aot_cache,
									&mut cpu.aot_cache_gen,
								)
							})
							.is_some();
						JIT_LOCK.unlock_read();
						hit
					};
					if in_aot {
						continue;
					}
					// Compile outside the lock so an invalid target EIP AV
					// cannot leak the writer lock.
					let existing = {
						unsafe { lock_read_nt() };
						let hit = cache.lookup(target_eip);
						JIT_LOCK.unlock_read();
						hit
					};
					let target_ppc = match existing {
						Some(ppc) => Some(ppc),
						None => match compile_block(&mem, target_eip, helpers) {
							CompileOutcome::Block(buf) => {
								unsafe { lock_write_nt() };
								let installed = cache.install_block(buf, flush_icache_range);
								JIT_LOCK.unlock_write();
								installed
							}
							CompileOutcome::InterpretOne => None,
						},
					};
					if let Some(ppc) = target_ppc {
						unsafe { lock_write_nt() };
						cache.patch_chain_slot(
							cur_gen,
							slot_idx,
							target_eip,
							ppc,
							flush_icache_range,
						);
						JIT_LOCK.unlock_write();
					} else {
						if interpret_fallback(cpu, &mut mem, &mut host) == StepOutcome::Unsimulate {
							cpu.leave_running(&mut host);
							return;
						}
					}
				}
				_ => {
					#[cfg(feature = "profile")]
					profile::JIT_BGT.fetch_add(1, Ordering::Relaxed);
				}
			}
			continue;
		}
		JIT_LOCK.unlock_read();

		// First miss inside a newly seen x86 PE image: check once for a sidecar
		// `<module>.aot.dll` before falling back to Tier 1 JIT compilation.
		if unsafe { try_load_aot_for_eip(cpu, &mut host, cpu.eip) } {
			continue;
		}

		// Cache miss: compile outside the writer lock so fetching from an
		// unmapped EIP unwinds cleanly through SEH without leaking locks.
		match compile_block(&mem, cpu.eip, helpers) {
			CompileOutcome::Block(buf) => {
				#[cfg(feature = "profile")]
				profile::JIT_CMP.fetch_add(1, Ordering::Relaxed);
				unsafe { lock_write_nt() };
				let _ = cache.install_block(buf, flush_icache_range);
				JIT_LOCK.unlock_write();
			}
			CompileOutcome::InterpretOne => {
				#[cfg(feature = "profile")]
				{
					profile::sample_eip(cpu.eip);
				}
				if interpret_fallback(cpu, &mut mem, &mut host) == StepOutcome::Unsimulate {
					cpu.leave_running(&mut host);
					return;
				}
			}
		}
	}
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn CpuSimulate(_hint: *mut Wx86CpuHint) {
	unsafe {
		let cpu = current_cpu();
		if cpu.is_null() {
			return;
		}
		if let Some(cache) = (*core::ptr::addr_of_mut!(JIT_CACHE)).as_mut() {
			run_jit(&mut *cpu, cache);
		} else {
			let mut mem = NativeMemory;
			let mut host = Wx86Host;
			(*cpu).run(&mut mem, &mut host);
		}
	}
}

#[unsafe(no_mangle)]
pub extern "C" fn CpuFlushInstructionCache(base_address: *mut c_void, length: u32) {
	unsafe {
		lock_write_nt();
		if let Some(cache) = (*core::ptr::addr_of_mut!(JIT_CACHE)).as_mut() {
			cache.flush_range(base_address as u32, length);
		}
		let freed = (*core::ptr::addr_of_mut!(AOT_REGISTRY))
			.as_mut()
			.map(|r| r.invalidate_range(base_address as u32, length));
		JIT_LOCK.unlock_write();

		// Unload invalidated `.aot.dll` modules outside `JIT_LOCK` so we never
		// nest the NT loader lock inside `JIT_LOCK`.
		if let Some(handles) = freed {
			for h in handles {
				if !h.is_null() {
					FreeLibrary(h);
				}
			}
		}
	}
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn CpuResetToConsistentState(exception_pointers: *mut c_void) {
	unsafe {
		let cpu = current_cpu();
		if !cpu.is_null() {
			if (*cpu).jit_in_code.swap(0, Ordering::AcqRel) != 0 {
				if !exception_pointers.is_null()
					&& let Some(cache) = (*core::ptr::addr_of!(JIT_CACHE)).as_ref()
				{
					let ep = &*(exception_pointers as *const ExceptionPointers);
					if !ep.context_record.is_null() {
						cache.rollback_context(&mut *cpu, &*ep.context_record, &[]);
					}
				}
				JIT_LOCK.unlock_read();
			}
			let mut host = Wx86Host;
			(*cpu).leave_running(&mut host);
		}
	}
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn CpuSuspendThread(thread: *mut c_void, cpu_context: *mut c_void) -> u32 {
	unsafe {
		let cur = current_cpu();
		let target = cpu_context.cast::<CpuState>();
		if target.is_null() || target == cur {
			if !cur.is_null() {
				let mut host = Wx86Host;
				(*cur).leave_running(&mut host);
			}
			return SuspendThread(thread);
		}

		acquire_sync_lock(&*target);
		ensure_safepoint_events(&mut *target);
		if !(*target).resume_event.is_null() {
			ResetEvent((*target).resume_event);
		}
		if !(*target).parked_event.is_null() {
			ResetEvent((*target).parked_event);
		}
		(*target).suspend_req.store(1, Ordering::SeqCst);

		while (*target).sim_state.load(Ordering::SeqCst) == SIM_RUNNING {
			if !(*target).parked_event.is_null() {
				WaitForSingleObject((*target).parked_event, 20);
			} else {
				Sleep(0);
			}
			if WaitForSingleObject(thread, 0) == WAIT_OBJECT_0 {
				break;
			}
		}

		let prev = SuspendThread(thread);
		(*target).suspend_req.store(0, Ordering::SeqCst);
		if !(*target).resume_event.is_null() {
			SetEvent((*target).resume_event);
		}
		(*target).sync_lock.store(0, Ordering::Release);
		prev
	}
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn CpuTerminateThread(
	thread: *mut c_void,
	cpu_context: *mut c_void,
	exit_code: u32,
) -> u32 {
	unsafe {
		let cur = current_cpu();
		let target = cpu_context.cast::<CpuState>();
		if target.is_null() || target == cur {
			return TerminateThread(thread, exit_code) as u32;
		}

		acquire_sync_lock(&*target);
		ensure_safepoint_events(&mut *target);
		if !(*target).resume_event.is_null() {
			ResetEvent((*target).resume_event);
		}
		if !(*target).parked_event.is_null() {
			ResetEvent((*target).parked_event);
		}
		(*target).suspend_req.store(1, Ordering::SeqCst);

		for _ in 0..25 {
			if (*target).sim_state.load(Ordering::SeqCst) != SIM_RUNNING {
				break;
			}
			if !(*target).parked_event.is_null() {
				WaitForSingleObject((*target).parked_event, 20);
			} else {
				Sleep(0);
			}
			if WaitForSingleObject(thread, 0) == WAIT_OBJECT_0 {
				break;
			}
		}

		let ok = TerminateThread(thread, exit_code);
		(*target).suspend_req.store(0, Ordering::SeqCst);
		if ok != 0 {
			close_safepoint_events(&mut *target);
		} else if !(*target).resume_event.is_null() {
			SetEvent((*target).resume_event);
		}
		(*target).sync_lock.store(0, Ordering::Release);
		ok as u32
	}
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn CpuGetContext(ctx: *mut ContextWx86, _acquire_lock: i32) -> i32 {
	unsafe {
		let cpu = current_cpu();
		if cpu.is_null() || ctx.is_null() {
			return 0;
		}
		(*cpu).save_context(&mut *ctx);
		1
	}
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn CpuSetContext(ctx: *const ContextWx86, _keep_lock: i32) -> i32 {
	unsafe {
		let cpu = current_cpu();
		if cpu.is_null() || ctx.is_null() {
			return 0;
		}
		(*cpu).load_context(&*ctx);
		1
	}
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn CpuGetThreadContext(
	_thread: *mut c_void,
	cpu_context: *mut c_void,
	ctx: *mut ContextWx86,
) -> i32 {
	if cpu_context.is_null() || ctx.is_null() {
		return 0;
	}
	unsafe {
		(*cpu_context.cast::<CpuState>()).save_context(&mut *ctx);
		1
	}
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn CpuSetThreadContext(
	_thread: *mut c_void,
	cpu_context: *mut c_void,
	ctx: *const ContextWx86,
) -> i32 {
	if cpu_context.is_null() || ctx.is_null() {
		return 0;
	}
	unsafe {
		(*cpu_context.cast::<CpuState>()).load_context(&*ctx);
		1
	}
}

macro_rules! reg32_accessors {
	($get:ident, $set:ident, $idx:expr) => {
		#[unsafe(no_mangle)]
		pub unsafe extern "C" fn $get(cpu_context: *const c_void) -> u32 {
			unsafe { (*cpu_context.cast::<CpuState>()).regs[$idx] }
		}

		#[unsafe(no_mangle)]
		pub unsafe extern "C" fn $set(cpu_context: *mut c_void, val: u32) {
			unsafe {
				(*cpu_context.cast::<CpuState>()).regs[$idx] = val;
			}
		}
	};
}

reg32_accessors!(GetEax, SetEax, REG_EAX);
reg32_accessors!(GetEbx, SetEbx, REG_EBX);
reg32_accessors!(GetEcx, SetEcx, REG_ECX);
reg32_accessors!(GetEdx, SetEdx, REG_EDX);
reg32_accessors!(GetEsi, SetEsi, REG_ESI);
reg32_accessors!(GetEdi, SetEdi, REG_EDI);
reg32_accessors!(GetEbp, SetEbp, REG_EBP);
reg32_accessors!(GetEsp, SetEsp, REG_ESP);

#[unsafe(no_mangle)]
pub unsafe extern "C" fn GetEip(cpu_context: *const c_void) -> u32 {
	unsafe { (*cpu_context.cast::<CpuState>()).eip }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn SetEip(cpu_context: *mut c_void, val: u32) {
	unsafe {
		(*cpu_context.cast::<CpuState>()).eip = val;
	}
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn GetEfl(cpu_context: *const c_void) -> u32 {
	unsafe { (*cpu_context.cast::<CpuState>()).get_eflags() }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn SetEfl(cpu_context: *mut c_void, val: u32) {
	unsafe {
		(*cpu_context.cast::<CpuState>()).set_eflags(val);
	}
}

macro_rules! seg16_accessors {
	($get:ident, $set:ident, $field:ident) => {
		#[unsafe(no_mangle)]
		pub unsafe extern "C" fn $get(cpu_context: *const c_void) -> u16 {
			unsafe { (*cpu_context.cast::<CpuState>()).$field }
		}

		#[unsafe(no_mangle)]
		pub unsafe extern "C" fn $set(cpu_context: *mut c_void, val: u16) {
			unsafe {
				(*cpu_context.cast::<CpuState>()).$field = val;
			}
		}
	};
}

seg16_accessors!(GetCs, SetCs, cs);
seg16_accessors!(GetDs, SetDs, ds);
seg16_accessors!(GetEs, SetEs, es);
seg16_accessors!(GetFs, SetFs, fs);
seg16_accessors!(GetGs, SetGs, gs);
seg16_accessors!(GetSs, SetSs, ss);
