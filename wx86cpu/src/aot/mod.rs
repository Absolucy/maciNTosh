// SPDX-License-Identifier: GPL-2.0-only

extern crate alloc;

pub mod blocks;

#[cfg(not(all(target_arch = "powerpc", target_os = "windows")))]
pub mod cfg;
#[cfg(not(all(target_arch = "powerpc", target_os = "windows")))]
pub mod compile_blocks;
#[cfg(not(all(target_arch = "powerpc", target_os = "windows")))]
pub mod lift;
#[cfg(not(all(target_arch = "powerpc", target_os = "windows")))]
pub mod pe;
#[cfg(test)]
mod tests;

use crate::cpu::CpuState;
use alloc::vec::Vec;
use core::{ffi::c_void, mem::offset_of};
use pelite::{
	image::{
		IMAGE_DIRECTORY_ENTRY_IAT, IMAGE_FILE_MACHINE_I386, IMAGE_REL_BASED_HIGHLOW,
		IMAGE_SCN_MEM_EXECUTE,
	},
	pe32::{Pe, PeObject, PeView},
};

pub const AOT_MAGIC: u32 = u32::from_le_bytes(*b"W86A");
pub const AOT_VERSION: u32 = 2;
/// v9 uses 3-word compact direct exits (with 4-word cold stubs), `bl 0` helper
/// fixups for the shared carry stub, and header kind 3 inline monomorphic IC
/// slots on indirect `CALL`/`JMP` exits. Earlier runtimes must reject it.
/// The runtime accepts v4..=v9 blocks.
pub const BLOCK_VERSION: u32 = 9;

/// Set in `AotHeader.flags` when the `.aot.dll` uses RVA entries and applies
/// `base_delta` to all `.reloc`-marked operands so it can run at any load base.
pub const AOT_FLAG_RELOCATABLE: u32 = 1 << 0;

/// The memory argument is WOWPPC's shared-page read callback. NT 4.0
/// translations dereference guest addresses directly, including 0x7FFE0000.
pub const AOT_FLAG_WOWPPC: u32 = 1 << 1;

/// The entry pointer addresses a length-prefixed block archive. Only
/// WOWPPC understands the code cache ABI used by these blocks.
pub const AOT_FLAG_BLOCKS: u32 = 1 << 2;

pub const AOT_EXIT_RETURN: u32 = 0;
pub const AOT_EXIT_BUDGET: u32 = 1;
pub const AOT_EXIT_INTERPRET: u32 = 2;
pub const AOT_EXIT_BOP: u32 = 3;

/// Loop back-edge budget before an AOT function yields back to `wx86cpu.dll`
/// so `CpuSuspendThread` and `MrswLock` writers stay responsive without memory
/// traffic inside loops.
pub const AOT_LOOP_BUDGET: u32 = 4_096;

/// Maximum nested direct AOT-to-AOT calls before bouncing back to the
/// dispatcher so runaway x86 recursion cannot overflow the native PowerPC
/// stack.
pub const AOT_MAX_CALL_DEPTH: u32 = 64;

pub const AOT_OFF_REGS: usize = 0x00;
pub const AOT_OFF_EIP: usize = 0x20;
pub const AOT_OFF_EFLAGS: usize = 0x24;
pub const AOT_OFF_FS_BASE: usize = 0x28;
pub const AOT_OFF_MXCSR: usize = 0x2C;
pub const AOT_OFF_XMM: usize = 0x30;

const _: () = {
	assert!(offset_of!(CpuState, regs) == AOT_OFF_REGS);
	assert!(offset_of!(CpuState, eip) == AOT_OFF_EIP);
	assert!(offset_of!(CpuState, eflags) == AOT_OFF_EFLAGS);
	assert!(offset_of!(CpuState, fs_base) == AOT_OFF_FS_BASE);
	assert!(offset_of!(CpuState, mxcsr) == AOT_OFF_MXCSR);
	assert!(offset_of!(CpuState, xmm) == AOT_OFF_XMM);
};

/// Native signature of every LLVM-compiled AOT function.
///
/// - `cpu`: per-thread `CpuState` pointer.
/// - `mem_base`: null on NT 4.0, WOWPPC's shared-page reader on XP, or a flat
///   guest RAM base pointer in 64-bit Linux lockstep tests.
/// - `depth`: remaining direct AOT-to-AOT call depth.
/// - `base_delta`: `actual_load_base.wrapping_sub(preferred_image_base)` (`0`
///   when loaded at preferred `ImageBase`).
///
/// Always writes `cpu.eip` to the next x86 EIP (or the faulting/unhandled/BOP
/// EIP) and returns one of `AOT_EXIT_*`.
pub type AotFn =
	unsafe extern "C" fn(cpu: *mut CpuState, mem_base: *mut u8, depth: u32, base_delta: u32) -> u32;

#[repr(C)]
#[derive(Clone, Copy)]
pub struct AotEntry {
	pub x86_rva: u32,
	pub func: AotFn,
}

#[repr(C)]
pub struct AotHeader {
	pub magic: u32,
	pub version: u32,
	pub image_base: u32,
	pub size_of_image: u32,
	pub time_date_stamp: u32,
	pub entry_point_rva: u32,
	pub code_hash_lo: u32,
	pub code_hash_hi: u32,
	pub entry_count: u32,
	pub flags: u32,
	pub entries: *const AotEntry,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PeFingerprint {
	pub image_base: u32,
	pub size_of_image: u32,
	pub time_date_stamp: u32,
	pub entry_point_rva: u32,
	pub code_hash: u64,
}

impl PeFingerprint {
	#[must_use]
	pub fn matches_header(&self, hdr: &AotHeader, actual_load_base: u32) -> bool {
		self.matches_target(hdr, actual_load_base, 0)
	}

	#[must_use]
	pub fn matches_target(
		&self,
		hdr: &AotHeader,
		actual_load_base: u32,
		target_flags: u32,
	) -> bool {
		let base_ok = actual_load_base == hdr.image_base || (hdr.flags & AOT_FLAG_RELOCATABLE) != 0;
		hdr.magic == AOT_MAGIC
			&& (hdr.version == AOT_VERSION
				|| ((4..=BLOCK_VERSION).contains(&hdr.version)
					&& target_flags == (AOT_FLAG_BLOCKS | AOT_FLAG_WOWPPC)))
			&& hdr.flags & !AOT_FLAG_RELOCATABLE == target_flags
			&& hdr.image_base == self.image_base
			&& hdr.size_of_image == self.size_of_image
			&& hdr.time_date_stamp == self.time_date_stamp
			&& hdr.entry_point_rva == self.entry_point_rva
			&& hdr.code_hash_lo == (self.code_hash as u32)
			&& hdr.code_hash_hi == ((self.code_hash >> 32) as u32)
			&& base_ok
	}
}

const FNV_OFFSET: u64 = 0xCBF2_9CE4_8422_2325;
const FNV_PRIME: u64 = 0x0000_0100_0000_01B3;

#[inline]
fn fnv_byte(h: u64, b: u8) -> u64 {
	(h ^ u64::from(b)).wrapping_mul(FNV_PRIME)
}

/// Collects RVA ranges of IAT `FirstThunk` arrays (which the NT loader
/// overwrites during import snapping) from any `pelite` PE32 view or file.
#[must_use]
pub fn collect_iat_rva_ranges<'a, P: Pe<'a>>(pe: P) -> Vec<(u32, u32)> {
	let mut ranges = Vec::new();
	if let Some(dir) = pe.data_directory().get(IMAGE_DIRECTORY_ENTRY_IAT)
		&& dir.VirtualAddress != 0
		&& dir.Size != 0
	{
		ranges.push((
			dir.VirtualAddress,
			dir.VirtualAddress.saturating_add(dir.Size),
		));
	}
	if let Ok(imports) = pe.imports() {
		for desc in imports {
			let first = desc.image().FirstThunk;
			if first == 0 {
				continue;
			}
			if let Ok(iat) = desc.iat() {
				let bytes = (iat.len() * 4) as u32;
				if bytes > 0 {
					ranges.push((first, first.saturating_add(bytes)));
				}
			}
		}
	}
	ranges
}

/// Computes the deterministic PE fingerprint over a virtually mapped 32-bit x86
/// image (`PeView`). Excludes IAT `FirstThunk` arrays and `HIGHLOW` base-reloc
/// slots so the hash matches byte-for-byte between on-disk PE files and live
/// NT 4.0 mapped modules even when a DLL is rebased to a different address.
#[must_use]
pub fn fingerprint_pe_view(view: PeView<'_>) -> Option<PeFingerprint> {
	let fh = view.file_header();
	if fh.Machine != IMAGE_FILE_MACHINE_I386 {
		return None;
	}
	let opt = view.optional_header();
	let size_of_image = opt.SizeOfImage;
	let image = view.image();
	if (size_of_image as usize) > image.len() {
		return None;
	}

	let mut skip_ranges = collect_iat_rva_ranges(view);
	if let Ok(relocs) = view.base_relocs() {
		relocs.for_each(|rva, ty| {
			if ty == IMAGE_REL_BASED_HIGHLOW {
				skip_ranges.push((rva, rva.saturating_add(4)));
			}
		});
	}
	skip_ranges.sort_unstable_by_key(|&(s, _)| s);
	// Merge overlapping skip intervals so hashing stays O(N) on large DLLs.
	let mut merged: Vec<(u32, u32)> = Vec::with_capacity(skip_ranges.len());
	for (s, e) in skip_ranges {
		if let Some(last) = merged.last_mut()
			&& s <= last.1
		{
			if e > last.1 {
				last.1 = e;
			}
		} else {
			merged.push((s, e));
		}
	}

	let mut hash = FNV_OFFSET;
	let mut skip_idx = 0usize;
	for sec in view.section_headers() {
		if (sec.Characteristics & IMAGE_SCN_MEM_EXECUTE) == 0 {
			continue;
		}
		let span = if sec.VirtualSize != 0 {
			sec.VirtualSize
		} else {
			sec.SizeOfRawData
		};
		let start = sec.VirtualAddress;
		let end = start.saturating_add(span).min(size_of_image);
		if start >= end {
			continue;
		}
		// Reset cursor if sections are not sorted by VirtualAddress.
		if skip_idx > 0 && merged[skip_idx - 1].1 > start {
			skip_idx = merged.partition_point(|&(_, e)| e <= start);
		}
		for rva in start..end {
			while skip_idx < merged.len() && merged[skip_idx].1 <= rva {
				skip_idx += 1;
			}
			if skip_idx < merged.len() && rva >= merged[skip_idx].0 {
				continue;
			}
			hash = fnv_byte(hash, image[rva as usize]);
		}
	}

	Some(PeFingerprint {
		image_base: opt.ImageBase,
		size_of_image,
		time_date_stamp: fh.TimeDateStamp,
		entry_point_rva: opt.AddressOfEntryPoint,
		code_hash: hash,
	})
}

/// Computes the `PeFingerprint` of a live mapped PE32 module in memory without
/// copying the image.
///
/// # Safety
/// `base` must point to a readable mapped PE image whose headers are valid.
#[must_use]
pub unsafe fn fingerprint_mapped_pe(base: *const u8) -> Option<PeFingerprint> {
	if base.is_null() {
		return None;
	}
	// Validate the first page as a PE32 header before constructing the full
	// `SizeOfImage` slice.
	let hdr_probe = unsafe { core::slice::from_raw_parts(base, 0x1000) };
	let probe = PeView::from_bytes(hdr_probe).ok()?;
	let size_of_image = probe.optional_header().SizeOfImage as usize;
	if !(0x1000..=256 * 1024 * 1024).contains(&size_of_image) {
		return None;
	}
	let full = unsafe { core::slice::from_raw_parts(base, size_of_image) };
	let view = PeView::from_bytes(full).ok()?;
	fingerprint_pe_view(view)
}

#[derive(Clone, Copy)]
pub struct AotCacheSlot {
	pub x86_eip: u32,
	pub base_delta: u32,
	pub func: Option<AotFn>,
}

impl AotCacheSlot {
	pub const EMPTY: Self = Self {
		x86_eip: 0,
		base_delta: 0,
		func: None,
	};
}

pub const AOT_CACHE_LEN: usize = 256;
const AOT_CACHE_MASK: usize = AOT_CACHE_LEN - 1;

struct LoadedAotModule {
	hmodule: *mut c_void,
	actual_base: u32,
	actual_end: u32,
	base_delta: u32,
	code: ModuleCode,
}

enum ModuleCode {
	Functions(*const AotEntry, usize),
	Blocks(alloc::boxed::Box<blocks::BlockTable>),
}

pub struct AotRegistry {
	generation: u32,
	probed_ranges: Vec<(u32, u32)>,
	modules: Vec<LoadedAotModule>,
	function_modules: usize,
}

impl Default for AotRegistry {
	fn default() -> Self {
		Self::new()
	}
}

impl AotRegistry {
	#[must_use]
	pub fn new() -> Self {
		Self {
			generation: 1,
			probed_ranges: Vec::with_capacity(32),
			modules: Vec::with_capacity(16),
			function_modules: 0,
		}
	}

	#[inline]
	#[must_use]
	pub fn generation(&self) -> u32 {
		self.generation
	}

	#[inline]
	#[must_use]
	pub fn has_functions(&self) -> bool {
		self.function_modules != 0
	}

	#[inline]
	pub fn has_blocks(&self, eip: u32) -> bool {
		self.modules.len() > self.function_modules
			&& self.modules.iter().any(|m| {
				m.actual_base <= eip
					&& eip < m.actual_end
					&& matches!(m.code, ModuleCode::Blocks(_))
			})
	}

	pub fn block(
		&mut self,
		eip: u32,
		helpers: blocks::BlockHelpers,
	) -> Option<crate::jit::compile::CompiledBlockBuf> {
		let m = self
			.modules
			.iter_mut()
			.find(|m| m.actual_base <= eip && eip < m.actual_end)?;
		let ModuleCode::Blocks(table) = &mut m.code else {
			return None;
		};
		table.lookup(
			eip - m.actual_base,
			m.actual_base,
			m.actual_end - m.actual_base,
			m.base_delta,
			helpers,
		)
	}

	#[inline]
	#[must_use]
	pub fn is_eip_probed(&self, eip: u32) -> bool {
		self.probed_ranges
			.iter()
			.any(|&(start, end)| eip >= start && eip < end)
	}

	pub fn mark_probed_range(&mut self, start: u32, end: u32) {
		if start >= end {
			return;
		}
		if self
			.probed_ranges
			.iter()
			.any(|&(s, e)| start >= s && end <= e)
		{
			return;
		}
		self.probed_ranges.push((start, end));
	}

	/// Registers a validated `.aot.dll` module mapped for a guest PE loaded at
	/// `actual_base`. Returns `false` if its range overlaps an existing module.
	pub fn register(&mut self, hmodule: *mut c_void, actual_base: u32, hdr: &AotHeader) -> bool {
		self.register_image(hmodule, actual_base, hdr, None)
	}

	pub fn register_image(
		&mut self,
		hmodule: *mut c_void,
		actual_base: u32,
		hdr: &AotHeader,
		blocks: Option<blocks::BlockTable>,
	) -> bool {
		if hdr.entry_count == 0
			|| hdr.entries.is_null()
			|| (hdr.flags & AOT_FLAG_BLOCKS != 0) != blocks.is_some()
		{
			return false;
		}
		if actual_base != hdr.image_base && (hdr.flags & AOT_FLAG_RELOCATABLE) == 0 {
			return false;
		}
		let actual_end = actual_base.saturating_add(hdr.size_of_image);
		if self
			.modules
			.iter()
			.any(|m| m.actual_base < actual_end && m.actual_end > actual_base)
		{
			return false;
		}
		self.modules.push(LoadedAotModule {
			hmodule,
			actual_base,
			actual_end,
			base_delta: actual_base.wrapping_sub(hdr.image_base),
			code: match blocks {
				Some(table) => ModuleCode::Blocks(alloc::boxed::Box::new(table)),
				None => {
					self.function_modules += 1;
					ModuleCode::Functions(hdr.entries, hdr.entry_count as usize)
				}
			},
		});
		self.generation = self.generation.wrapping_add(1);
		true
	}

	#[inline]
	#[must_use]
	pub fn lookup_cached(
		&self,
		x86_eip: u32,
		cache: &mut [AotCacheSlot; AOT_CACHE_LEN],
		cache_gen: &mut u32,
	) -> Option<(AotFn, u32)> {
		if *cache_gen != self.generation {
			cache.fill(AotCacheSlot::EMPTY);
			*cache_gen = self.generation;
		}
		if x86_eip == 0 {
			return None;
		}
		let idx = ((x86_eip.wrapping_mul(0x9E37_79B1)) >> 24) as usize & AOT_CACHE_MASK;
		let slot = cache[idx];
		if slot.x86_eip == x86_eip {
			return slot.func.map(|f| (f, slot.base_delta));
		}
		let hit = self.lookup(x86_eip);
		cache[idx] = AotCacheSlot {
			x86_eip,
			base_delta: hit.map_or(0, |(_, d)| d),
			func: hit.map(|(f, _)| f),
		};
		hit
	}

	#[inline]
	#[must_use]
	pub fn lookup(&self, x86_eip: u32) -> Option<(AotFn, u32)> {
		for m in &self.modules {
			if x86_eip >= m.actual_base && x86_eip < m.actual_end {
				let rva = x86_eip.wrapping_sub(m.actual_base);
				let ModuleCode::Functions(entries, count) = m.code else {
					return None;
				};
				let entries = unsafe { core::slice::from_raw_parts(entries, count) };
				if let Ok(idx) = entries.binary_search_by_key(&rva, |e| e.x86_rva) {
					return Some((entries[idx].func, m.base_delta));
				}
				return None;
			}
		}
		None
	}

	/// Invalidates any loaded AOT modules overlapping `[base, base + len)`.
	/// Returns their native `HMODULE` handles so the caller can `FreeLibrary`
	/// them after releasing `JIT_LOCK`.
	pub fn invalidate_range(&mut self, base: u32, len: u32) -> Vec<*mut c_void> {
		let mut freed = Vec::new();
		if base == 0 || len == u32::MAX {
			for m in self.modules.drain(..) {
				freed.push(m.hmodule);
			}
			self.function_modules = 0;
			self.probed_ranges.clear();
			self.generation = self.generation.wrapping_add(1);
			return freed;
		}
		if len == 0 {
			return freed;
		}
		let end = base.saturating_add(len);
		self.probed_ranges.retain(|&(s, e)| e <= base || s >= end);
		let mut i = 0;
		while i < self.modules.len() {
			let m = &self.modules[i];
			if m.actual_base < end && m.actual_end > base {
				if matches!(m.code, ModuleCode::Functions(..)) {
					self.function_modules -= 1;
				}
				freed.push(self.modules.swap_remove(i).hmodule);
			} else {
				i += 1;
			}
		}
		if !freed.is_empty() {
			self.generation = self.generation.wrapping_add(1);
		}
		freed
	}
}
