// SPDX-License-Identifier: GPL-2.0-only
use crate::{
	ppc,
	register::{RegWidth, Register},
	status::{Result, Status},
};
use core::{
	arch::asm,
	ffi::c_void,
	ptr::{self, NonNull},
	slice,
};
use nt4_ddk_sys::{
	MEMORY_CACHING_TYPE, MmAllocateNonCachedMemory, MmFreeNonCachedMemory, MmGetPhysicalAddress,
	MmMapIoSpace, MmUnmapIoSpace, PHYSICAL_ADDRESS,
};

/// RAII wrapper around `MmMapIoSpace` / `MmUnmapIoSpace` for hardware MMIO
/// registers.
///
/// Every typed accessor checks bounds and natural alignment (PowerPC `MSR_LE=1`
/// traps with an Alignment Exception on unaligned multi-byte loads/stores).
pub struct IoMapping {
	base: NonNull<u8>,
	size: usize,
}

unsafe impl Send for IoMapping {}
unsafe impl Sync for IoMapping {}

impl IoMapping {
	pub fn map(phys_addr: u64, size: usize, cache: MEMORY_CACHING_TYPE) -> Result<Self> {
		if size == 0 {
			return Err(Status::INVALID_PARAMETER);
		}
		let raw = unsafe { MmMapIoSpace(PHYSICAL_ADDRESS::from_u64(phys_addr), size, cache) };
		let Some(base) = NonNull::new(raw.cast::<u8>()) else {
			return Err(Status::INSUFFICIENT_RESOURCES);
		};
		Ok(Self { base, size })
	}

	pub fn map_uncached(phys_addr: u64, size: usize) -> Result<Self> {
		Self::map(phys_addr, size, MEMORY_CACHING_TYPE::MmNonCached)
	}

	#[must_use]
	pub fn len(&self) -> usize {
		self.size
	}

	#[must_use]
	pub fn is_empty(&self) -> bool {
		self.size == 0
	}

	#[must_use]
	pub fn as_ptr(&self) -> *mut u8 {
		self.base.as_ptr()
	}

	fn check_access<T>(&self, offset: usize) -> *mut T {
		let sz = core::mem::size_of::<T>();
		let align = core::mem::align_of::<T>();
		assert!(offset.is_multiple_of(align), "unaligned MMIO access");
		assert!(
			offset.checked_add(sz).is_some_and(|end| end <= self.size),
			"MMIO offset out of bounds"
		);
		unsafe { self.base.as_ptr().add(offset).cast::<T>() }
	}

	#[must_use]
	pub fn read_u8(&self, offset: usize) -> u8 {
		let mut addr = self.check_access::<u8>(offset) as usize;
		if !ppc::bus_is_little_endian() {
			addr ^= 7;
		}
		let val: u32;
		unsafe {
			asm!(
				"lbz {val}, 0({addr})",
				"sync",
				val = out(reg) val,
				addr = in(reg_nonzero) addr,
				options(nostack, preserves_flags),
			);
		}
		val as u8
	}

	#[must_use]
	pub fn read_u16(&self, offset: usize) -> u16 {
		let mut addr = self.check_access::<u16>(offset) as usize;
		let val: u32;
		if ppc::bus_is_little_endian() {
			unsafe {
				asm!(
					"lhz {val}, 0({addr})",
					"sync",
					val = out(reg) val,
					addr = in(reg_nonzero) addr,
					options(nostack, preserves_flags),
				);
			}
		} else {
			addr ^= 6;
			unsafe {
				asm!(
					"lhbrx {val}, 0, {addr}",
					"sync",
					val = out(reg) val,
					addr = in(reg) addr,
					options(nostack, preserves_flags),
				);
			}
		}
		val as u16
	}

	#[must_use]
	pub fn read_u32(&self, offset: usize) -> u32 {
		let mut addr = self.check_access::<u32>(offset) as usize;
		let val: u32;
		if ppc::bus_is_little_endian() {
			unsafe {
				asm!(
					"lwz {val}, 0({addr})",
					"sync",
					val = out(reg) val,
					addr = in(reg_nonzero) addr,
					options(nostack, preserves_flags),
				);
			}
		} else {
			addr ^= 4;
			unsafe {
				asm!(
					"lwbrx {val}, 0, {addr}",
					"sync",
					val = out(reg) val,
					addr = in(reg) addr,
					options(nostack, preserves_flags),
				);
			}
		}
		val
	}

	pub fn write_u8(&self, offset: usize, val: u8) {
		let mut addr = self.check_access::<u8>(offset) as usize;
		if !ppc::bus_is_little_endian() {
			addr ^= 7;
		}
		unsafe {
			asm!(
				"stb {val}, 0({addr})",
				"eieio",
				val = in(reg) u32::from(val),
				addr = in(reg_nonzero) addr,
				options(nostack, preserves_flags),
			);
		}
	}

	pub fn write_u16(&self, offset: usize, val: u16) {
		let mut addr = self.check_access::<u16>(offset) as usize;
		if ppc::bus_is_little_endian() {
			unsafe {
				asm!(
					"sth {val}, 0({addr})",
					"eieio",
					val = in(reg) u32::from(val),
					addr = in(reg_nonzero) addr,
					options(nostack, preserves_flags),
				);
			}
		} else {
			addr ^= 6;
			unsafe {
				asm!(
					"sthbrx {val}, 0, {addr}",
					"eieio",
					val = in(reg) u32::from(val),
					addr = in(reg) addr,
					options(nostack, preserves_flags),
				);
			}
		}
	}

	pub fn write_u32(&self, offset: usize, val: u32) {
		let mut addr = self.check_access::<u32>(offset) as usize;
		if ppc::bus_is_little_endian() {
			unsafe {
				asm!(
					"stw {val}, 0({addr})",
					"eieio",
					val = in(reg) val,
					addr = in(reg_nonzero) addr,
					options(nostack, preserves_flags),
				);
			}
		} else {
			addr ^= 4;
			unsafe {
				asm!(
					"stwbrx {val}, 0, {addr}",
					"eieio",
					val = in(reg) val,
					addr = in(reg) addr,
					options(nostack, preserves_flags),
				);
			}
		}
	}

	/// Reads a typed MMIO [`Register`] at `R::OFFSET`.
	#[inline]
	#[must_use]
	pub fn read_reg<R: Register>(&self) -> R {
		R::from_raw(R::Raw::read_from(self, R::OFFSET))
	}

	/// Writes a typed MMIO [`Register`] at `R::OFFSET`.
	#[inline]
	pub fn write_reg<R: Register>(&self, val: R) {
		R::Raw::write_to(self, R::OFFSET, val.raw());
	}

	/// Reads a typed MMIO [`Register`], transforms it with `f`, and writes it
	/// back.
	#[inline]
	pub fn update_reg<R: Register>(&self, f: impl FnOnce(R) -> R) -> R {
		let next = f(self.read_reg::<R>());
		self.write_reg(next);
		next
	}
}

/// Polls `op` every `step_us` microseconds (via `KeStallExecutionProcessor`,
/// safe at any IRQL) until `cond(&val)` returns `true` or `timeout_us` elapses.
pub fn poll_us<T>(
	mut op: impl FnMut() -> T,
	mut cond: impl FnMut(&T) -> bool,
	step_us: u32,
	timeout_us: u32,
) -> Result<T> {
	let step = step_us.max(1);
	let mut elapsed = 0u32;
	loop {
		let val = op();
		if cond(&val) {
			return Ok(val);
		}
		if elapsed >= timeout_us {
			return Err(Status::IO_TIMEOUT);
		}
		let wait = step.min(timeout_us - elapsed);
		ppc::stall_us(wait);
		elapsed = elapsed.saturating_add(wait);
	}
}

/// Polls `op` every `step_ms` milliseconds (via `KeDelayExecutionThread`,
/// `PASSIVE_LEVEL` only) until `cond(&val)` returns `true` or `timeout_ms`
/// elapses.
pub fn poll_ms<T>(
	mut op: impl FnMut() -> T,
	mut cond: impl FnMut(&T) -> bool,
	step_ms: u32,
	timeout_ms: u32,
) -> Result<T> {
	let step = step_ms.max(1);
	let mut elapsed = 0u32;
	loop {
		let val = op();
		if cond(&val) {
			return Ok(val);
		}
		if elapsed >= timeout_ms {
			return Err(Status::IO_TIMEOUT);
		}
		let wait = step.min(timeout_ms - elapsed);
		ppc::delay_ms(wait)?;
		elapsed = elapsed.saturating_add(wait);
	}
}

impl Drop for IoMapping {
	fn drop(&mut self) {
		unsafe {
			MmUnmapIoSpace(self.base.as_ptr().cast::<c_void>(), self.size);
		}
	}
}

/// RAII wrapper around `MmAllocateNonCachedMemory` / `MmFreeNonCachedMemory`
/// for DMA buffers.
pub struct DmaBuffer {
	base: NonNull<u8>,
	size: usize,
	phys: u64,
}

unsafe impl Send for DmaBuffer {}
unsafe impl Sync for DmaBuffer {}

impl DmaBuffer {
	pub fn allocate(size: usize) -> Result<Self> {
		if size == 0 {
			return Err(Status::INVALID_PARAMETER);
		}
		let raw = unsafe { MmAllocateNonCachedMemory(size) };
		let Some(base) = NonNull::new(raw.cast::<u8>()) else {
			return Err(Status::INSUFFICIENT_RESOURCES);
		};
		let phys = unsafe { MmGetPhysicalAddress(raw) }.as_u64();
		unsafe {
			ptr::write_bytes(base.as_ptr(), 0, size);
		}
		Ok(Self { base, size, phys })
	}

	#[must_use]
	pub fn phys_addr(&self) -> u64 {
		self.phys
	}

	#[must_use]
	pub fn len(&self) -> usize {
		self.size
	}

	#[must_use]
	pub fn is_empty(&self) -> bool {
		self.size == 0
	}

	#[must_use]
	pub fn as_ptr(&self) -> *const u8 {
		self.base.as_ptr()
	}

	#[must_use]
	pub fn as_mut_ptr(&mut self) -> *mut u8 {
		self.base.as_ptr()
	}

	#[must_use]
	pub fn as_slice(&self) -> &[u8] {
		unsafe { slice::from_raw_parts(self.base.as_ptr(), self.size) }
	}

	#[must_use]
	pub fn as_mut_slice(&mut self) -> &mut [u8] {
		unsafe { slice::from_raw_parts_mut(self.base.as_ptr(), self.size) }
	}
}

impl Drop for DmaBuffer {
	fn drop(&mut self) {
		unsafe {
			MmFreeNonCachedMemory(self.base.as_ptr().cast::<c_void>(), self.size);
		}
	}
}
