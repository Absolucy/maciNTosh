// SPDX-License-Identifier: GPL-2.0-only

use crate::{
	aot::{AOT_EXIT_RETURN, AOT_MAX_CALL_DEPTH, AotRegistry},
	cpu::{BopHost, CpuState, Memory, REG_EDX, REG_ESP, flags::TF},
};
use core::sync::atomic::Ordering;

// WowPpcPrepareForException releases the same reader lock for either tier.
// Only a JIT fault has pinned registers and an instruction rollback table.
pub(super) const IN_JIT: u32 = 1;
pub(super) const IN_AOT: u32 = 2;

/// Execute the fixed SP1 gate after either translation tier exits to it.
/// Keep RET separate: a callback return can stop simulation, and NtContinue
/// can replace EIP and ESP entirely. TF and fault retries use CpuState::step.
#[inline]
pub(crate) fn step_gate(cpu: &mut CpuState, mem: &impl Memory, host: &mut impl BopHost) -> bool {
	match cpu.eip {
		0x7FFE_0300 => {
			cpu.regs[REG_EDX] = cpu.regs[REG_ESP].wrapping_add(8);
			cpu.eip = 0x7FFE_0306;
			cpu.tsc = cpu.tsc.wrapping_add(2);
			cpu.raise_trap(host, 0x2E, false, 0);
		}
		0x7FFE_0306 => {
			cpu.tsc = cpu.tsc.wrapping_add(1);
			cpu.eip = cpu.pop32(mem);
		}
		_ => return false,
	}
	true
}

/// The caller holds the translation cache read lock and has already handled
/// single stepping and the USER32 entry hooks for the initial EIP.
pub(super) unsafe fn run_aot(
	registry: &AotRegistry,
	cpu: &mut CpuState,
	read_shared: extern "C" fn(u32, u32) -> u64,
	needs_dispatch: impl Fn(u32) -> bool,
) -> Option<u32> {
	if !registry.has_functions() {
		return None;
	}
	let (mut func, mut delta) =
		registry.lookup_cached(cpu.eip, &mut cpu.aot_cache, &mut cpu.aot_cache_gen)?;
	cpu.jit_in_code.store(IN_AOT, Ordering::Release);
	let mut reason = AOT_EXIT_RETURN;
	for step in 1..=64 {
		reason = unsafe { func(cpu, read_shared as *mut u8, AOT_MAX_CALL_DEPTH, delta) };
		if reason != AOT_EXIT_RETURN
			|| step == 64
			|| cpu.eflags & TF != 0
			|| needs_dispatch(cpu.eip)
		{
			break;
		}
		let Some(next) =
			registry.lookup_cached(cpu.eip, &mut cpu.aot_cache, &mut cpu.aot_cache_gen)
		else {
			break;
		};
		(func, delta) = next;
	}
	cpu.jit_in_code.store(0, Ordering::Release);
	Some(reason)
}

#[cfg(test)]
mod tests {
	use super::{IN_AOT, IN_JIT, run_aot};
	use crate::{
		aot::{
			AOT_EXIT_BOP, AOT_EXIT_BUDGET, AOT_EXIT_INTERPRET, AOT_EXIT_RETURN,
			AOT_FLAG_RELOCATABLE, AOT_FLAG_WOWPPC, AOT_MAGIC, AOT_MAX_CALL_DEPTH, AOT_VERSION,
			AotEntry, AotHeader, AotRegistry,
		},
		cpu::{CpuState, flags::TF},
	};
	use core::{ptr::null_mut, sync::atomic::Ordering};

	const FIRST: u32 = 0x401000;
	const SECOND: u32 = 0x201000;

	extern "C" fn read_shared(_: u32, _: u32) -> u64 {
		0
	}

	unsafe extern "C" fn translated(
		cpu: *mut CpuState,
		reader: *mut u8,
		depth: u32,
		delta: u32,
	) -> u32 {
		let cpu = unsafe { &mut *cpu };
		cpu.regs[0] += 1;
		cpu.regs[1] = delta;
		cpu.regs[2] = depth;
		cpu.regs[3] = cpu.jit_in_code.load(Ordering::Relaxed);
		cpu.regs[5] = u32::from(reader == read_shared as *mut u8);
		cpu.eflags |= cpu.regs[6];
		cpu.eip = if cpu.eip == FIRST { SECOND } else { FIRST };
		cpu.regs[7]
	}

	static ENTRY: AotEntry = AotEntry {
		x86_rva: 0x1000,
		func: translated,
	};

	fn registry() -> AotRegistry {
		let mut reg = AotRegistry::new();
		let header = AotHeader {
			magic: AOT_MAGIC,
			version: AOT_VERSION,
			image_base: FIRST - 0x1000,
			size_of_image: 0x2000,
			time_date_stamp: 1,
			entry_point_rva: 0x1000,
			code_hash_lo: 0,
			code_hash_hi: 0,
			entry_count: 1,
			flags: AOT_FLAG_RELOCATABLE | AOT_FLAG_WOWPPC,
			entries: &ENTRY,
		};
		for base in [FIRST - 0x1000, SECOND - 0x1000] {
			assert!(reg.register(null_mut(), base, &header));
		}
		reg
	}

	#[test]
	fn chains_rebased_entries_with_a_budget_and_drops_cached_hits_on_flush() {
		let mut reg = registry();
		let mut cpu = CpuState::new(0, 0);
		cpu.eip = FIRST;
		assert_eq!(
			unsafe { run_aot(&reg, &mut cpu, read_shared, |_| false) },
			Some(AOT_EXIT_RETURN)
		);
		assert_eq!(cpu.regs[0], 64);
		assert_eq!(cpu.regs[1], SECOND.wrapping_sub(FIRST));
		assert_eq!(cpu.regs[2], AOT_MAX_CALL_DEPTH);
		assert_eq!(cpu.regs[3], IN_AOT);
		assert_ne!(IN_AOT, IN_JIT);
		assert_eq!(cpu.regs[5], 1);
		assert_eq!(cpu.jit_in_code.load(Ordering::Relaxed), 0);

		assert_eq!(reg.invalidate_range(SECOND, 1).len(), 1);
		assert_eq!(
			unsafe { run_aot(&reg, &mut cpu, read_shared, |_| false) },
			Some(AOT_EXIT_RETURN)
		);
		assert_eq!(cpu.regs[0], 65);
		assert_eq!(cpu.eip, SECOND);
		assert_eq!(
			unsafe { run_aot(&reg, &mut cpu, read_shared, |_| false) },
			None
		);
	}

	#[test]
	fn returns_to_dispatcher_for_user32_hooks_traps_and_non_return_exits() {
		let reg = registry();
		for (reason, trap, hook) in [
			(AOT_EXIT_RETURN, TF, false),
			(AOT_EXIT_RETURN, 0, true),
			(AOT_EXIT_INTERPRET, 0, false),
			(AOT_EXIT_BOP, 0, false),
			(AOT_EXIT_BUDGET, 0, false),
		] {
			let mut cpu = CpuState::new(0, 0);
			cpu.eip = FIRST;
			cpu.regs[6] = trap;
			cpu.regs[7] = reason;
			let result = unsafe { run_aot(&reg, &mut cpu, read_shared, |ip| hook && ip == SECOND) };
			assert_eq!(result, Some(reason));
			assert_eq!(cpu.eip, SECOND);
			assert_eq!(cpu.regs[0], 1);
			assert_eq!(cpu.jit_in_code.load(Ordering::Relaxed), 0);
		}
	}
}
