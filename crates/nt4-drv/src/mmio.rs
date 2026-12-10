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

/// Raw MMIO 8-bit read at `addr` (handles PowerPC `MSR_LE=1` address swizzle
/// on big-endian Uni-North buses).
///
/// # Safety
/// `addr` must point to mapped, valid MMIO space.
#[inline]
#[must_use]
pub unsafe fn raw_read_u8(addr: *const u8) -> u8 {
	let mut a = addr as usize;
	if !ppc::bus_is_little_endian() {
		a ^= 7;
	}
	let val: u32;
	unsafe {
		asm!(
			"lbz {val}, 0({addr})",
			"sync",
			val = out(reg) val,
			addr = in(reg_nonzero) a,
			options(nostack, preserves_flags),
		);
	}
	val as u8
}

/// Raw MMIO 8-bit write at `addr`.
///
/// # Safety
/// `addr` must point to mapped, valid MMIO space.
#[inline]
pub unsafe fn raw_write_u8(addr: *mut u8, val: u8) {
	let mut a = addr as usize;
	if !ppc::bus_is_little_endian() {
		a ^= 7;
	}
	unsafe {
		asm!(
			"stb {val}, 0({addr})",
			"eieio",
			val = in(reg) u32::from(val),
			addr = in(reg_nonzero) a,
			options(nostack, preserves_flags),
		);
	}
}

/// Raw MMIO 16-bit little-endian read at `addr` (2-byte aligned).
///
/// # Safety
/// `addr` must be 2-byte aligned and point to mapped, valid MMIO space.
#[inline]
#[must_use]
pub unsafe fn raw_read_u16(addr: *const u16) -> u16 {
	let mut a = addr as usize;
	let val: u32;
	if ppc::bus_is_little_endian() {
		unsafe {
			asm!(
				"lhz {val}, 0({addr})",
				"sync",
				val = out(reg) val,
				addr = in(reg_nonzero) a,
				options(nostack, preserves_flags),
			);
		}
	} else {
		a ^= 6;
		unsafe {
			asm!(
				"lhbrx {val}, 0, {addr}",
				"sync",
				val = out(reg) val,
				addr = in(reg) a,
				options(nostack, preserves_flags),
			);
		}
	}
	val as u16
}

/// Raw MMIO 16-bit little-endian write at `addr` (2-byte aligned).
///
/// # Safety
/// `addr` must be 2-byte aligned and point to mapped, valid MMIO space.
#[inline]
pub unsafe fn raw_write_u16(addr: *mut u16, val: u16) {
	let mut a = addr as usize;
	if ppc::bus_is_little_endian() {
		unsafe {
			asm!(
				"sth {val}, 0({addr})",
				"eieio",
				val = in(reg) u32::from(val),
				addr = in(reg_nonzero) a,
				options(nostack, preserves_flags),
			);
		}
	} else {
		a ^= 6;
		unsafe {
			asm!(
				"sthbrx {val}, 0, {addr}",
				"eieio",
				val = in(reg) u32::from(val),
				addr = in(reg) a,
				options(nostack, preserves_flags),
			);
		}
	}
}

/// Raw MMIO 32-bit little-endian read at `addr` (4-byte aligned).
///
/// # Safety
/// `addr` must be 4-byte aligned and point to mapped, valid MMIO space.
#[inline]
#[must_use]
pub unsafe fn raw_read_u32(addr: *const u32) -> u32 {
	let mut a = addr as usize;
	let val: u32;
	if ppc::bus_is_little_endian() {
		unsafe {
			asm!(
				"lwz {val}, 0({addr})",
				"sync",
				val = out(reg) val,
				addr = in(reg_nonzero) a,
				options(nostack, preserves_flags),
			);
		}
	} else {
		a ^= 4;
		unsafe {
			asm!(
				"lwbrx {val}, 0, {addr}",
				"sync",
				val = out(reg) val,
				addr = in(reg) a,
				options(nostack, preserves_flags),
			);
		}
	}
	val
}

/// Raw MMIO 32-bit little-endian write at `addr` (4-byte aligned).
///
/// # Safety
/// `addr` must be 4-byte aligned and point to mapped, valid MMIO space.
#[inline]
pub unsafe fn raw_write_u32(addr: *mut u32, val: u32) {
	let mut a = addr as usize;
	if ppc::bus_is_little_endian() {
		unsafe {
			asm!(
				"stw {val}, 0({addr})",
				"eieio",
				val = in(reg) val,
				addr = in(reg_nonzero) a,
				options(nostack, preserves_flags),
			);
		}
	} else {
		a ^= 4;
		unsafe {
			asm!(
				"stwbrx {val}, 0, {addr}",
				"eieio",
				val = in(reg) val,
				addr = in(reg) a,
				options(nostack, preserves_flags),
			);
		}
	}
}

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
		unsafe { raw_read_u8(self.check_access::<u8>(offset)) }
	}

	#[must_use]
	pub fn read_u16(&self, offset: usize) -> u16 {
		unsafe { raw_read_u16(self.check_access::<u16>(offset)) }
	}

	#[must_use]
	pub fn read_u32(&self, offset: usize) -> u32 {
		unsafe { raw_read_u32(self.check_access::<u32>(offset)) }
	}

	pub fn write_u8(&self, offset: usize, val: u8) {
		unsafe { raw_write_u8(self.check_access::<u8>(offset), val) }
	}

	pub fn write_u16(&self, offset: usize, val: u16) {
		unsafe { raw_write_u16(self.check_access::<u16>(offset), val) }
	}

	pub fn write_u32(&self, offset: usize, val: u32) {
		unsafe { raw_write_u32(self.check_access::<u32>(offset), val) }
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

	/// Translates `offset` within this DMA buffer to its physical address
	/// (needed for multi-page non-cached allocations, which are not guaranteed
	/// physically contiguous across 4 KB page boundaries).
	#[must_use]
	pub fn phys_addr_at(&self, offset: usize) -> u64 {
		assert!(offset < self.size, "DMA offset out of bounds");
		let ptr = unsafe { self.base.as_ptr().add(offset).cast::<c_void>() };
		unsafe { MmGetPhysicalAddress(ptr) }.as_u64()
	}

	#[must_use]
	pub fn read_u16_le(&self, offset: usize) -> u16 {
		assert!(offset.is_multiple_of(2) && offset + 2 <= self.size);
		let mut addr = unsafe { self.base.as_ptr().add(offset) } as usize;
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

	pub fn write_u16_le(&self, offset: usize, val: u16) {
		assert!(offset.is_multiple_of(2) && offset + 2 <= self.size);
		let mut addr = unsafe { self.base.as_ptr().add(offset) } as usize;
		if ppc::bus_is_little_endian() {
			unsafe {
				asm!(
					"sth {val}, 0({addr})",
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
					val = in(reg) u32::from(val),
					addr = in(reg) addr,
					options(nostack, preserves_flags),
				);
			}
		}
	}

	#[must_use]
	pub fn read_u32_le(&self, offset: usize) -> u32 {
		assert!(offset.is_multiple_of(4) && offset + 4 <= self.size);
		let mut addr = unsafe { self.base.as_ptr().add(offset) } as usize;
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

	pub fn write_u32_le(&self, offset: usize, val: u32) {
		assert!(offset.is_multiple_of(4) && offset + 4 <= self.size);
		let mut addr = unsafe { self.base.as_ptr().add(offset) } as usize;
		if ppc::bus_is_little_endian() {
			unsafe {
				asm!(
					"stw {val}, 0({addr})",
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
					val = in(reg) val,
					addr = in(reg) addr,
					options(nostack, preserves_flags),
				);
			}
		}
	}

	/// Copies `src` into linear physical DMA memory at `offset` (undoing
	/// `MSR_LE=1` address swizzling on big-endian Uni-North buses).
	pub fn copy_to_dma(&self, offset: usize, src: &[u8]) {
		assert!(
			offset
				.checked_add(src.len())
				.is_some_and(|end| end <= self.size),
			"DMA write out of bounds"
		);
		let dst_base = unsafe { self.base.as_ptr().add(offset) } as usize;
		if ppc::bus_is_little_endian() {
			unsafe {
				ptr::copy_nonoverlapping(src.as_ptr(), dst_base as *mut u8, src.len());
			}
			ppc::eieio();
			return;
		}
		let mut i = 0usize;
		let src_ptr = src.as_ptr() as usize;
		if ((src_ptr | dst_base) & 3) == 0 {
			while i + 4 <= src.len() {
				let w = unsafe { *((src_ptr + i) as *const u32) };
				let addr = (dst_base + i) ^ 4;
				unsafe {
					asm!(
						"stwbrx {w}, 0, {addr}",
						w = in(reg) w,
						addr = in(reg) addr,
						options(nostack, preserves_flags),
					);
				}
				i += 4;
			}
		}
		while i < src.len() {
			let b = src[i];
			let addr = (dst_base + i) ^ 7;
			unsafe {
				asm!(
					"stb {b}, 0({addr})",
					b = in(reg) u32::from(b),
					addr = in(reg_nonzero) addr,
					options(nostack, preserves_flags),
				);
			}
			i += 1;
		}
		ppc::eieio();
	}

	/// Copies from linear physical DMA memory at `offset` into `dst` (undoing
	/// `MSR_LE=1` address swizzling on big-endian Uni-North buses).
	pub fn copy_from_dma(&self, offset: usize, dst: &mut [u8]) {
		assert!(
			offset
				.checked_add(dst.len())
				.is_some_and(|end| end <= self.size),
			"DMA read out of bounds"
		);
		let src_base = unsafe { self.base.as_ptr().add(offset) } as usize;
		ppc::sync();
		if ppc::bus_is_little_endian() {
			unsafe {
				ptr::copy_nonoverlapping(src_base as *const u8, dst.as_mut_ptr(), dst.len());
			}
			return;
		}
		let mut i = 0usize;
		let dst_ptr = dst.as_mut_ptr() as usize;
		if ((src_base | dst_ptr) & 3) == 0 {
			while i + 4 <= dst.len() {
				let addr = (src_base + i) ^ 4;
				let w: u32;
				unsafe {
					asm!(
						"lwbrx {w}, 0, {addr}",
						w = out(reg) w,
						addr = in(reg) addr,
						options(nostack, preserves_flags),
					);
					*((dst_ptr + i) as *mut u32) = w;
				}
				i += 4;
			}
		}
		while i < dst.len() {
			let addr = (src_base + i) ^ 7;
			let b: u32;
			unsafe {
				asm!(
					"lbz {b}, 0({addr})",
					b = out(reg) b,
					addr = in(reg_nonzero) addr,
					options(nostack, preserves_flags),
				);
			}
			dst[i] = b as u8;
			i += 1;
		}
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
