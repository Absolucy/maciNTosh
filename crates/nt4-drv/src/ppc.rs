// SPDX-License-Identifier: GPL-2.0-only
use crate::status::{Result, Status};
use core::{
	arch::asm,
	sync::atomic::{AtomicU8, Ordering},
};
use nt4_ddk_sys::{KeDelayExecutionThread, KeStallExecutionProcessor, LARGE_INTEGER};

// 0 = unknown, 1 = big-endian bus (Uni-North/Mac99), 2 = little-endian bus
// (Grackle/Bandit)
static BUS_ENDIAN_CACHE: AtomicU8 = AtomicU8::new(0);

/// Returns `true` if the PCI host bridge is little-endian (Grackle/Bandit) and
/// `false` on Mac99 Uni-North big-endian bus systems where `halunin.dll` sets
/// bit 0 of `IBAT3L` (SPR 535).
#[inline]
#[must_use]
pub fn bus_is_little_endian() -> bool {
	match BUS_ENDIAN_CACHE.load(Ordering::Relaxed) {
		1 => false,
		2 => true,
		_ => {
			let ibat3l: u32;
			unsafe {
				asm!("mfspr {}, 535", out(reg) ibat3l, options(nomem, nostack, preserves_flags));
			}
			let is_le = (ibat3l & 1) == 0;
			BUS_ENDIAN_CACHE.store(if is_le { 2 } else { 1 }, Ordering::Relaxed);
			is_le
		}
	}
}

#[inline]
pub fn eieio() {
	unsafe {
		asm!("eieio", options(nostack, preserves_flags));
	}
}

#[inline]
pub fn sync() {
	unsafe {
		asm!("sync", options(nostack, preserves_flags));
	}
}

#[inline]
pub fn isync() {
	unsafe {
		asm!("isync", options(nostack, preserves_flags));
	}
}

/// Returns `true` when booted under QEMU (flagged by `arcunin` in the ARC
/// runtime block at `0x8000_403C`, slot `RUNTIME_IN_EMULATOR = 1`).
#[must_use]
pub fn in_emulator() -> bool {
	// ARC runtime pointer lives in the System Parameter Block tail in low RAM.
	let block_ptr = unsafe { *(0x8000_403Cu32 as *const u32) };
	// Sanity-check it points into KSEG0 RAM (0x8000_0001..=0x8FFF_FFFF).
	if block_ptr.wrapping_add(0x7FFF_FFFF) > 0x0FFF_FFFE {
		return false;
	}
	let flag = unsafe { *((block_ptr as usize + 4) as *const u32) };
	flag != 0
}

/// Reads the PowerPC Processor Version Register (SPR 287, supervisor mode).
#[inline]
#[must_use]
pub fn read_pvr() -> u32 {
	let pvr: u32;
	unsafe {
		asm!("mfspr {}, 287", out(reg) pvr, options(nomem, nostack, preserves_flags));
	}
	pvr
}

/// Reads the 64-bit PowerPC timebase (`tbu`/`tbl`), retrying across upper-word
/// rollover.
#[inline]
#[must_use]
pub fn read_timebase() -> u64 {
	loop {
		let hi1: u32;
		let lo: u32;
		let hi2: u32;
		unsafe {
			asm!(
				"mftbu {hi1}",
				"mftb {lo}",
				"mftbu {hi2}",
				hi1 = out(reg) hi1,
				lo = out(reg) lo,
				hi2 = out(reg) hi2,
				options(nomem, nostack, preserves_flags),
			);
		}
		if hi1 == hi2 {
			return ((hi1 as u64) << 32) | (lo as u64);
		}
	}
}

/// Busy-waits for `microseconds` at any IRQL.
#[inline]
pub fn stall_us(microseconds: u32) {
	unsafe {
		KeStallExecutionProcessor(microseconds);
	}
}

/// Sleeps the current kernel thread for `milliseconds` (must be called at
/// `PASSIVE_LEVEL`).
pub fn delay_ms(milliseconds: u32) -> Result<()> {
	// Negative interval is relative in 100-nanosecond ticks.
	let ticks = -(milliseconds as i64) * 10_000;
	let interval = LARGE_INTEGER::from_i64(ticks);
	let status = unsafe { KeDelayExecutionThread(0, 0, &interval) };
	Status::from_raw(status).check()
}
