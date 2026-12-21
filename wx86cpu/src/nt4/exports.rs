// SPDX-License-Identifier: GPL-2.0-only

use crate::{
	cpu::{
		BopHost, CpuState, Memory, REG_EAX, REG_EBP, REG_EBX, REG_ECX, REG_EDI, REG_EDX, REG_ESI,
		REG_ESP, SIM_RUNNING, StepOutcome, flags::TF,
	},
	jit::{
		BLOCK_BUDGET, CODE_CACHE_BYTES, EXIT_BOP, EXIT_CHAIN, EXIT_INTERPRET, EXIT_UNSIMULATE,
		ExceptionPointers, JitHelpers,
		cache::{JitCache, MrswLock},
		compile::{CompileOutcome, compile_block},
		rollback_from_ppc_context,
		trampoline::{flush_icache_range, jit_enter_ppc, materialize_flags_code_addr},
	},
	nt4::{
		BOPFL_DIRECTCALL, BopInstr, ContextWx86, Wx86CpuHint, Wx86Tib,
		imports::{
			CloseHandle, CreateEventA, GetDirectCallInfo, GetProcessHeap, HEAP_ZERO_MEMORY,
			HeapAlloc, HeapFree, MEM_COMMIT, MEM_RESERVE, PAGE_EXECUTE_READWRITE, ResetEvent,
			SetEvent, Sleep, SuspendThread, TerminateThread, VirtualAlloc, WAIT_OBJECT_0,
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

unsafe fn acquire_sync_lock(cpu: &CpuState) {
	while cpu
		.sync_lock
		.compare_exchange(0, 1, Ordering::Acquire, Ordering::Relaxed)
		.is_err()
	{
		unsafe {
			Sleep(0);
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
		Wx86DispatchBop(bop_ptr);
	}
}

unsafe fn run_jit(cpu: &mut CpuState, cache: &mut JitCache) {
	let mut mem = NativeMemory;
	let mut host = Wx86Host;
	let helpers = JitHelpers {
		materialize_flags_code: materialize_flags_code_addr(),
	};

	cpu.enter_running(&mut host);
	loop {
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

		JIT_LOCK.lock_read(|| unsafe { Sleep(0) });
		let cur_gen = cache.generation();
		let ppc_entry = cache.lookup(cpu.eip);
		if let Some(entry) = ppc_entry {
			cpu.jit_in_code.store(1, Ordering::Release);
			let exit = unsafe {
				jit_enter_ppc(entry, cpu, cache.dispatch_table_ptr(), BLOCK_BUDGET)
			};
			cpu.jit_in_code.store(0, Ordering::Release);
			JIT_LOCK.unlock_read();

			match exit.reason {
				EXIT_UNSIMULATE => {
					cpu.leave_running(&mut host);
					return;
				}
				EXIT_BOP => {
					cpu.leave_running(&mut host);
					unsafe { dispatch_bop_fast(cpu, exit.payload) };
					cpu.enter_running(&mut host);
				}
				EXIT_INTERPRET => {
					if cpu.step(&mut mem, &mut host) == StepOutcome::Unsimulate {
						cpu.leave_running(&mut host);
						return;
					}
				}
				EXIT_CHAIN => {
					let slot_idx = exit.payload as usize;
					let target_eip = exit.next_eip;
					// Compile outside the lock so an invalid target EIP AV
					// cannot leak the writer lock.
					let existing = {
						JIT_LOCK.lock_read(|| unsafe { Sleep(0) });
						let hit = cache.lookup(target_eip);
						JIT_LOCK.unlock_read();
						hit
					};
					let target_ppc = match existing {
						Some(ppc) => Some(ppc),
						None => match compile_block(&mem, target_eip, helpers) {
							CompileOutcome::Block(buf) => {
								JIT_LOCK.lock_write(|| unsafe { Sleep(0) });
								let installed = cache.install_block(buf, flush_icache_range);
								JIT_LOCK.unlock_write();
								installed
							}
							CompileOutcome::InterpretOne => None,
						},
					};
					if let Some(ppc) = target_ppc {
						JIT_LOCK.lock_write(|| unsafe { Sleep(0) });
						cache.patch_chain_slot(
							cur_gen,
							slot_idx,
							target_eip,
							ppc,
							flush_icache_range,
						);
						JIT_LOCK.unlock_write();
					} else if cpu.step(&mut mem, &mut host) == StepOutcome::Unsimulate {
						cpu.leave_running(&mut host);
						return;
					}
				}
				_ => {}
			}
			continue;
		}
		JIT_LOCK.unlock_read();

		// Cache miss: compile outside the writer lock so fetching from an
		// unmapped EIP unwinds cleanly through SEH without leaking locks.
		match compile_block(&mem, cpu.eip, helpers) {
			CompileOutcome::Block(buf) => {
				JIT_LOCK.lock_write(|| unsafe { Sleep(0) });
				let _ = cache.install_block(buf, flush_icache_range);
				JIT_LOCK.unlock_write();
			}
			CompileOutcome::InterpretOne => {
				if cpu.step(&mut mem, &mut host) == StepOutcome::Unsimulate {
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
		if let Some(cache) = (*core::ptr::addr_of_mut!(JIT_CACHE)).as_mut() {
			JIT_LOCK.lock_write(|| Sleep(0));
			cache.flush_range(base_address as u32, length);
			JIT_LOCK.unlock_write();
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
						rollback_from_ppc_context(&mut *cpu, &*ep.context_record, cache.faults());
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
