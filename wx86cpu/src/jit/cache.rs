// SPDX-License-Identifier: GPL-2.0-only

extern crate alloc;

use crate::jit::{
	DISPATCH_TABLE_LEN, DispatchEntry, EXIT_BUDGET, FaultEntry, WOWPPC_DISPATCH_BITS,
	compile::{CHAIN_SLOT_INSNS, CompiledBlockBuf, IC_SLOT_FLAG, IC_SLOT_INSNS},
	dispatch::{ProbeMode, emit_probe},
	dispatch_index,
	ppc::{BO_FALSE, BO_TRUE, CR0_GT, PpcEmitter, R_BUDGET, R_S1, R_S2},
};
use alloc::{boxed::Box, vec::Vec};
use core::sync::atomic::{AtomicU32, Ordering};

// The generated probe loop relies on finding an empty slot. Keep the table
// at most half full to keep collision chains short.
const MAX_BLOCKS: usize = DISPATCH_TABLE_LEN / 2;

// Divide large caches into 32 KiB (8-page) super-chunks of 6 hot pages +
// 2 cold pages. Every hot->cold `bc` stays within signed 16-bit displacement
// (`<= 8191 * 4 = 32764` bytes), while cold stubs never share L1I lines or
// ITLB entries with hot blocks.
pub(crate) const CHUNK_WORDS: usize = 8192;
pub(crate) const HOT_WORDS: usize = 6144;
pub(crate) const COLD_WORDS: usize = CHUNK_WORDS - HOT_WORDS;

const WRITER_BIT: u32 = 0x8000_0000;

/// Multi-reader, single-writer spinlock for the global translation cache.
/// Readers execute JIT code concurrently; compiling, branch patching, and
/// cache invalidation take the exclusive writer lock.
pub struct MrswLock {
	state: AtomicU32,
}

impl Default for MrswLock {
	fn default() -> Self {
		Self::new()
	}
}

impl MrswLock {
	#[cfg(all(feature = "wowppc", target_arch = "powerpc", target_os = "windows"))]
	pub(crate) fn state_ptr(&self) -> *const u32 {
		self.state.as_ptr()
	}

	#[must_use]
	pub const fn new() -> Self {
		Self {
			state: AtomicU32::new(0),
		}
	}

	#[inline]
	pub fn lock_read(&self, mut yield_fn: impl FnMut()) {
		loop {
			let cur = self.state.load(Ordering::Relaxed);
			if (cur & WRITER_BIT) != 0 {
				yield_fn();
				continue;
			}
			if self
				.state
				.compare_exchange_weak(cur, cur + 1, Ordering::Acquire, Ordering::Relaxed)
				.is_ok()
			{
				return;
			}
		}
	}

	#[inline]
	pub fn unlock_read(&self) {
		self.state.fetch_sub(1, Ordering::Release);
	}

	pub fn lock_write(&self, mut yield_fn: impl FnMut()) {
		loop {
			let cur = self.state.load(Ordering::Relaxed);
			if (cur & WRITER_BIT) != 0 {
				yield_fn();
				continue;
			}
			if self
				.state
				.compare_exchange_weak(cur, cur | WRITER_BIT, Ordering::Acquire, Ordering::Relaxed)
				.is_ok()
			{
				break;
			}
		}
		while (self.state.load(Ordering::Acquire) & !WRITER_BIT) != 0 {
			yield_fn();
		}
	}

	#[inline]
	pub fn unlock_write(&self) {
		self.state.fetch_and(!WRITER_BIT, Ordering::Release);
	}
}

#[derive(Clone, Copy)]
struct BlockRecord {
	x86_eip: u32,
	x86_end: u32,
}

#[derive(Clone, Copy)]
struct ChainSlotRecord {
	ppc_slot_word_idx: usize,
	target_eip: u32,
	patched: bool,
}

#[derive(Clone, Copy)]
struct IcSlotRecord {
	hot_word: usize,
	miss_word: usize,
	patched: bool,
}

pub struct JitCache {
	#[cfg(feature = "hw-profile")]
	pub(crate) profile: Option<crate::wowppc::profile::Recording>,
	code_base: *mut u32,
	code_base_va: u32,
	code_cap_words: usize,
	chunk_idx: usize,
	hot_in_chunk: usize,
	cold_in_chunk: usize,
	high_water_words: usize,
	generation: u32,
	indirect: [Option<usize>; 2],
	dispatch: Box<[DispatchEntry; DISPATCH_TABLE_LEN]>,
	blocks: Vec<BlockRecord>,
	chain_slots: Vec<ChainSlotRecord>,
	ic_slots: Vec<IcSlotRecord>,
	hot_faults: Vec<FaultEntry>,
	cold_faults: Vec<FaultEntry>,
}

impl JitCache {
	/// Creates a cache over a pre-allocated executable buffer of `cap_words`
	/// 32-bit PowerPC instructions whose guest/host virtual base is
	/// `code_base_va`.
	#[must_use]
	pub fn new(code_base: *mut u32, code_base_va: u32, cap_words: usize) -> Self {
		let dispatch = alloc::vec![DispatchEntry::default(); DISPATCH_TABLE_LEN]
			.into_boxed_slice()
			.try_into()
			.ok()
			.expect("dispatch table length matches DISPATCH_TABLE_LEN");
		Self {
			#[cfg(feature = "hw-profile")]
			profile: None,
			code_base,
			code_base_va,
			code_cap_words: cap_words,
			chunk_idx: 0,
			hot_in_chunk: 0,
			cold_in_chunk: 0,
			high_water_words: 0,
			generation: 1,
			indirect: [None; 2],
			dispatch,
			blocks: Vec::with_capacity(512),
			chain_slots: Vec::with_capacity(512),
			ic_slots: Vec::with_capacity(256),
			hot_faults: Vec::with_capacity(1024),
			cold_faults: Vec::with_capacity(512),
		}
	}

	#[inline]
	fn is_split(&self) -> bool {
		self.code_cap_words >= CHUNK_WORDS
	}

	#[inline]
	#[must_use]
	pub fn generation(&self) -> u32 {
		self.generation
	}

	#[inline]
	#[must_use]
	pub fn dispatch_table_ptr(&self) -> *const DispatchEntry {
		self.dispatch.as_ptr()
	}

	#[inline]
	#[must_use]
	pub fn faults(&self) -> &[FaultEntry] {
		&self.hot_faults
	}

	/// Reconstructs architectural `CpuState` for a fault in either hot or cold
	/// cache code (or a leaf helper invoked via `bctrl`).
	pub fn rollback_context(
		&self,
		cpu: &mut crate::cpu::CpuState,
		ctx: &crate::jit::ContextPpc,
		helper_ranges: &[core::ops::Range<u32>],
	) -> bool {
		crate::jit::rollback_from_ppc_context_with_helper(cpu, ctx, &self.hot_faults, helper_ranges)
			|| crate::jit::rollback_from_ppc_context_with_helper(
				cpu,
				ctx,
				&self.cold_faults,
				helper_ranges,
			)
	}

	#[inline]
	#[must_use]
	pub fn code_base_va(&self) -> u32 {
		self.code_base_va
	}

	#[inline]
	#[must_use]
	pub fn code_slice(&self) -> &[u32] {
		unsafe { core::slice::from_raw_parts(self.code_base, self.high_water_words) }
	}

	#[inline]
	#[must_use]
	pub fn contains_pc(&self, pc: u32) -> bool {
		let end = self
			.code_base_va
			.wrapping_add((self.high_water_words * 4) as u32);
		pc >= self.code_base_va && pc < end
	}

	#[inline]
	fn find_slot(&self, x86_eip: u32) -> usize {
		let mut slot = dispatch_index(x86_eip);
		loop {
			let entry = self.dispatch[slot];
			if entry.ppc_entry == 0 || entry.x86_eip == x86_eip {
				return slot;
			}
			slot = (slot + 1) & (DISPATCH_TABLE_LEN - 1);
		}
	}

	#[must_use]
	pub fn lookup(&self, x86_eip: u32) -> Option<u32> {
		let entry = self.dispatch[self.find_slot(x86_eip)];
		(entry.ppc_entry != 0).then_some(entry.ppc_entry)
	}

	/// Only installed targets can populate the per-thread L1 dispatch tables.
	/// Check under the reader lock before entering any chain.
	pub fn prepare_returns(&self, cpu: &mut crate::cpu::CpuState) {
		if self.generation != cpu.return_generation {
			cpu.returns = super::EMPTY_RETURNS;
			cpu.indirects = super::EMPTY_INDIRECTS;
			cpu.return_generation = self.generation;
		}
	}

	/// Resets the entire translation cache, invalidating all blocks, chain
	/// slots, fault entries, and dispatch entries.
	pub fn flush_all(&mut self) {
		#[cfg(feature = "hw-profile")]
		if let Some(profile) = &mut self.profile {
			profile.reset_cache();
		}
		// In PowerPC swizzled little-endian mode (MSR[LE]=1), 32-bit stores XOR
		// their physical address by 4. Clearing the old span in 8-byte pairs
		// ensures both halves of every pair are written so QEMU's TCG dirty
		// tracking cannot leave stale 1-instruction blocks behind across a
		// flush.
		let clear_words =
			(self.high_water_words + (self.high_water_words & 1)).min(self.code_cap_words);
		for i in 0..clear_words {
			unsafe {
				self.code_base.add(i).write_volatile(0x6000_0000);
			}
		}
		self.chunk_idx = 0;
		self.hot_in_chunk = 0;
		self.cold_in_chunk = 0;
		self.high_water_words = 0;
		self.indirect = [None; 2];
		self.blocks.clear();
		self.chain_slots.clear();
		self.ic_slots.clear();
		self.hot_faults.clear();
		self.cold_faults.clear();
		self.dispatch.fill(DispatchEntry::default());
		self.generation = self.generation.wrapping_add(1);
		if self.generation == 0 {
			self.generation = 1;
		}
	}

	/// Invalidates translated code overlapping `[base, base + len)`.
	/// Newly mapped DLLs that have no overlapping blocks leave the cache warm.
	pub fn flush_range(&mut self, base: u32, len: u32) {
		if base == 0 || len == u32::MAX {
			self.flush_all();
			return;
		}
		if len == 0 {
			return;
		}
		let end = base.saturating_add(len);
		let overlaps = self
			.blocks
			.iter()
			.any(|b| b.x86_eip < end && b.x86_end > base);
		if overlaps {
			self.flush_all();
		}
	}

	/// Copies a freshly compiled block into the executable code buffer, assigns
	/// chain slot IDs, updates the lookup + dispatch tables, and flushes
	/// icache.
	pub fn install_block(
		&mut self,
		buf: CompiledBlockBuf,
		flush_icache: impl FnMut(*const u32, usize),
	) -> Option<u32> {
		self.install_block_from(buf, false, flush_icache)
	}

	pub(crate) fn install_block_from(
		&mut self,
		buf: CompiledBlockBuf,
		_from_aot: bool,
		mut flush_icache: impl FnMut(*const u32, usize),
	) -> Option<u32> {
		if let Some(existing) = self.lookup(buf.entry_eip) {
			return Some(existing);
		}
		if buf.code.is_empty() {
			return None;
		}
		let split = self.is_split();
		let hot_raw = if split {
			buf.cold_offset.min(buf.code.len())
		} else {
			buf.code.len()
		};
		if hot_raw == 0 {
			return None;
		}
		let cold_raw = buf.code.len() - hot_raw;
		let hot_len = hot_raw.next_multiple_of(2);
		let cold_len = cold_raw.next_multiple_of(2);
		if let Some(fixup) = buf.dispatch
			&& (fixup.word >= hot_raw || buf.ic_slot.is_some())
		{
			return None;
		}
		if let Some(ic) = buf.ic_slot
			&& (ic.hot_word + IC_SLOT_INSNS > hot_raw
				|| ic.cold_miss_word + 4 > buf.code.len()
				|| (cold_len > 0 && ic.cold_miss_word < hot_raw))
		{
			return None;
		}

		let build_stub = |is_return: bool| {
			let mut em = PpcEmitter::new();
			let mode = if is_return {
				ProbeMode::Return
			} else {
				ProbeMode::Indirect
			};
			emit_probe(&mut em, WOWPPC_DISPATCH_BITS, mode);
			if em.len() & 1 != 0 {
				em.nop();
			}
			em.code
		};

		let need_stub = buf
			.dispatch
			.map(|f| f.is_return)
			.or(buf.ic_slot.map(|_| false));
		let mut stub = need_stub
			.filter(|&is_ret| self.indirect[is_ret as usize].is_none())
			.map(build_stub);
		let mut stub_len = stub.as_ref().map_or(0, Vec::len);

		let (reset, advance_chunk) = if split {
			if hot_len > HOT_WORDS || cold_len > COLD_WORDS {
				return None;
			}
			let num_chunks = self.code_cap_words / CHUNK_WORDS;
			if self.blocks.len() >= MAX_BLOCKS {
				(true, false)
			} else if self.hot_in_chunk + stub_len + hot_len <= HOT_WORDS
				&& self.cold_in_chunk + cold_len <= COLD_WORDS
			{
				(false, false)
			} else if self.chunk_idx + 1 < num_chunks && stub_len + hot_len <= HOT_WORDS {
				(false, true)
			} else {
				(true, false)
			}
		} else {
			if hot_len > self.code_cap_words {
				return None;
			}
			let need_reset = self.blocks.len() >= MAX_BLOCKS
				|| self.hot_in_chunk + stub_len + hot_len > self.code_cap_words;
			(need_reset, false)
		};

		if reset {
			if let Some(is_ret) = need_stub
				&& stub.is_none()
			{
				let s = build_stub(is_ret);
				stub_len = s.len();
				stub = Some(s);
			}
			let cap = if split {
				HOT_WORDS
			} else {
				self.code_cap_words
			};
			if stub_len + hot_len > cap {
				return None;
			}
			#[cfg(feature = "hw-profile")]
			crate::wowppc::profile::FULL.inc();
			self.flush_all();
		} else if advance_chunk {
			self.chunk_idx += 1;
			self.hot_in_chunk = 0;
			self.cold_in_chunk = 0;
		}

		let chunk_base = if split {
			self.chunk_idx * CHUNK_WORDS
		} else {
			0
		};
		let hot_flush_start_word = chunk_base + self.hot_in_chunk;
		if let (Some(code), Some(is_ret)) = (stub, need_stub) {
			let stub_word = chunk_base + self.hot_in_chunk;
			unsafe {
				core::ptr::copy_nonoverlapping(
					code.as_ptr(),
					self.code_base.add(stub_word),
					code.len(),
				);
			}
			self.indirect[is_ret as usize] = Some(stub_word);
			#[cfg(feature = "hw-profile")]
			if let Some(profile) = self.profile.as_mut() {
				profile.stub_at(stub_word * 4, code.len() * 4, is_ret);
			}
			self.hot_in_chunk += code.len();
		}

		let hot_start = chunk_base + self.hot_in_chunk;
		let ppc_entry = self.code_base_va.wrapping_add((hot_start * 4) as u32);
		let hot_dst =
			unsafe { core::slice::from_raw_parts_mut(self.code_base.add(hot_start), hot_len) };
		hot_dst[..hot_raw].copy_from_slice(&buf.code[..hot_raw]);
		if hot_len > hot_raw {
			hot_dst[hot_raw] = 0x6000_0000;
		}

		let cold_start = if cold_len > 0 {
			chunk_base + HOT_WORDS + self.cold_in_chunk
		} else {
			0
		};
		if cold_len > 0 {
			let cold_dst = unsafe {
				core::slice::from_raw_parts_mut(self.code_base.add(cold_start), cold_len)
			};
			cold_dst[..cold_raw].copy_from_slice(&buf.code[hot_raw..]);
			if cold_len > cold_raw {
				cold_dst[cold_raw] = 0x6000_0000;
			}
			let shift = (cold_start as i32) - ((hot_start + hot_raw) as i32);
			relocate_split_branches(hot_dst, cold_dst, hot_raw, buf.code.len(), shift);
		}

		if let Some(fixup) = buf.dispatch {
			let target = self.indirect[fixup.is_return as usize]?;
			let delta = (target as i32 - (hot_start + fixup.word) as i32) * 4;
			hot_dst[fixup.word] = PpcEmitter::encode_b(delta);
		}
		if let Some(ic) = buf.ic_slot {
			let miss_word = if cold_len > 0 {
				cold_start + (ic.cold_miss_word - hot_raw)
			} else {
				hot_start + ic.cold_miss_word
			};
			let tagged_idx = IC_SLOT_FLAG | (self.ic_slots.len() as u32);
			unsafe {
				self.code_base.add(miss_word + 1).write(
					(15 << 26) | (u32::from(R_S2) << 21) | ((tagged_idx >> 16) & 0xFFFF),
				);
				self.code_base.add(miss_word + 2).write(
					(24 << 26)
						| (u32::from(R_S2) << 21)
						| (u32::from(R_S2) << 16)
						| (tagged_idx & 0xFFFF),
				);
			}
			self.ic_slots.push(IcSlotRecord {
				hot_word: hot_start + ic.hot_word,
				miss_word,
				patched: false,
			});
		}

		// Legacy blocks begin with three nops. Compact exits put their ID
		// in the two words that become the countdown and branch on linking.
		for desc in buf.chain_slots {
			let slot_idx = self.chain_slots.len() as u32;
			let id_pos = desc.insn_offset
				+ if hot_dst[desc.insn_offset] == 0x6000_0000 {
					6
				} else {
					0
				};
			hot_dst[id_pos] = (15 << 26) | (u32::from(R_S2) << 21) | ((slot_idx >> 16) & 0xFFFF);
			hot_dst[id_pos + 1] = (24 << 26)
				| (u32::from(R_S2) << 21)
				| (u32::from(R_S2) << 16)
				| (slot_idx & 0xFFFF);
			self.chain_slots.push(ChainSlotRecord {
				ppc_slot_word_idx: hot_start + desc.insn_offset,
				target_eip: desc.target_eip,
				patched: false,
			});
		}

		let cold_entry = self.code_base_va.wrapping_add((cold_start * 4) as u32);
		for f in buf.faults {
			let word_off = (f.ppc_pc / 4) as usize;
			if cold_raw > 0 && word_off >= hot_raw {
				self.cold_faults.push(FaultEntry {
					ppc_pc: cold_entry.wrapping_add(((word_off - hot_raw) * 4) as u32),
					x86_eip: f.x86_eip,
				});
			} else {
				self.hot_faults.push(FaultEntry {
					ppc_pc: ppc_entry.wrapping_add(f.ppc_pc),
					x86_eip: f.x86_eip,
				});
			}
		}

		self.blocks.push(BlockRecord {
			x86_eip: buf.entry_eip,
			x86_end: buf.end_eip,
		});
		let slot = self.find_slot(buf.entry_eip);
		self.dispatch[slot] = DispatchEntry {
			x86_eip: buf.entry_eip,
			ppc_entry,
		};

		#[cfg(feature = "hw-profile")]
		if let Some(profile) = &mut self.profile {
			profile.installed_at(
				buf.entry_eip,
				hot_start * 4,
				hot_len * 4,
				cold_start * 4,
				cold_len * 4,
				_from_aot,
			);
		}
		self.hot_in_chunk += hot_len;
		self.cold_in_chunk += cold_len;
		self.high_water_words = self.high_water_words.max(hot_start + hot_len);
		if cold_len > 0 {
			self.high_water_words = self.high_water_words.max(cold_start + cold_len);
		}
		let hot_flush_words = (hot_start + hot_len) - hot_flush_start_word;
		flush_icache(
			unsafe { self.code_base.add(hot_flush_start_word) },
			hot_flush_words * 4,
		);
		if cold_len > 0 {
			flush_icache(unsafe { self.code_base.add(cold_start) }, cold_len * 4);
		}
		Some(ppc_entry)
	}

	/// Patches a direct-branch chain slot (or inline monomorphic cache slot
	/// when `IC_SLOT_FLAG` is set) so future executions branch directly to
	/// `target_ppc` without exiting JIT.
	pub fn patch_chain_slot(
		&mut self,
		expected_gen: u32,
		slot_idx: usize,
		expected_target_eip: u32,
		target_ppc: u32,
		mut flush_icache: impl FnMut(*const u32, usize),
	) {
		if self.generation != expected_gen {
			return;
		}
		if (slot_idx as u32 & IC_SLOT_FLAG) != 0 {
			self.patch_ic_slot(
				(slot_idx as u32 & !IC_SLOT_FLAG) as usize,
				expected_target_eip,
				target_ppc,
				&mut flush_icache,
			);
			return;
		}
		let Some(rec) = self.chain_slots.get_mut(slot_idx) else {
			return;
		};
		if rec.patched || rec.target_eip != expected_target_eip {
			return;
		}
		let word_idx = rec.ppc_slot_word_idx;
		if word_idx + CHAIN_SLOT_INSNS > self.high_water_words {
			return;
		}
		let branch_ppc = self.code_base_va.wrapping_add(((word_idx + 2) * 4) as u32);
		let rel = target_ppc.wrapping_sub(branch_ppc) as i32;
		// PowerPC `b` signed 26-bit displacement range is +/-32 MiB.
		if !(-0x0200_0000..0x0200_0000).contains(&rel) {
			return;
		}

		let slot_ptr = unsafe { self.code_base.add(word_idx) };
		let words = unsafe { core::slice::from_raw_parts_mut(slot_ptr, CHAIN_SLOT_INSNS) };
		// +5: li r4, EXIT_BUDGET
		words[5] = (14 << 26) | (u32::from(R_S1) << 21) | (EXIT_BUDGET & 0xFFFF);
		// The conditional branch at +1 is one word earlier than the long
		// branch at +2. Nearby targets need only bgt on the hot path.
		// Both forms resume at +3 when the budget runs out.
		let conditional_rel = rel + 4;
		if i16::try_from(conditional_rel).is_ok() {
			words[2] = 0x6000_0000; // nop
			// Flip the PowerPC static branch hint (y=1) on forward chains so
			// MPC7400 predicts them taken instead of falling into the budget
			// exit.
			let bo = if conditional_rel > 0 {
				BO_TRUE | 1
			} else {
				BO_TRUE
			};
			words[1] = PpcEmitter::encode_bc(bo, CR0_GT, conditional_rel);
		} else {
			words[2] = PpcEmitter::encode_b(rel);
			words[1] = PpcEmitter::encode_bc(BO_FALSE, CR0_GT, 8);
		}
		// +0: addic. r29, r29, -1
		words[0] = (13 << 26) | (u32::from(R_BUDGET) << 21) | (u32::from(R_BUDGET) << 16) | 0xFFFF;
		// Touch both words of every touched 8-byte swizzle pair (MSR[LE]=1 XORs
		// physical word addresses by 4) so QEMU invalidates every modified
		// slot.
		let pair_start = word_idx & !1;
		let pair_end = (word_idx + 6 + ((word_idx + 6) & 1)).min(self.high_water_words);
		for i in pair_start..pair_end {
			unsafe {
				let p = self.code_base.add(i);
				p.write_volatile(p.read_volatile());
			}
		}
		#[cfg(feature = "hw-profile")]
		crate::wowppc::profile::LINK.inc();
		rec.patched = true;
		flush_icache(
			unsafe { self.code_base.add(pair_start) },
			(pair_end - pair_start) * 4,
		);
	}

	fn patch_ic_slot(
		&mut self,
		slot_idx: usize,
		expected_target_eip: u32,
		target_ppc: u32,
		flush_icache: &mut impl FnMut(*const u32, usize),
	) {
		if expected_target_eip == 0 {
			return;
		}
		let Some(indr_word) = self.indirect[0] else {
			return;
		};
		let Some(rec) = self.ic_slots.get_mut(slot_idx) else {
			return;
		};
		if rec.patched
			|| rec.hot_word + IC_SLOT_INSNS > self.high_water_words
			|| rec.miss_word >= self.high_water_words
		{
			return;
		}
		let branch_ppc = self.code_base_va.wrapping_add(((rec.hot_word + 6) * 4) as u32);
		let rel_target = target_ppc.wrapping_sub(branch_ppc) as i32;
		let rel_indr = ((indr_word as i32) - (rec.miss_word as i32)) * 4;
		if !(-0x0200_0000..0x0200_0000).contains(&rel_target)
			|| !(-0x0200_0000..0x0200_0000).contains(&rel_indr)
		{
			return;
		}

		let hot_word = rec.hot_word;
		let miss_word = rec.miss_word;
		let hot = unsafe { core::slice::from_raw_parts_mut(self.code_base.add(hot_word), IC_SLOT_INSNS) };
		hot[6] = PpcEmitter::encode_b(rel_target);
		hot[0] = (15 << 26) | (u32::from(R_S1) << 21) | ((expected_target_eip >> 16) & 0xFFFF);
		hot[1] = (24 << 26)
			| (u32::from(R_S1) << 21)
			| (u32::from(R_S1) << 16)
			| (expected_target_eip & 0xFFFF);
		unsafe {
			self.code_base
				.add(miss_word)
				.write(PpcEmitter::encode_b(rel_indr));
		}

		for (start, len) in [(hot_word, IC_SLOT_INSNS), (miss_word, 1)] {
			let pair_start = start & !1;
			let pair_end = (start + len + ((start + len) & 1)).min(self.high_water_words);
			for i in pair_start..pair_end {
				unsafe {
					let p = self.code_base.add(i);
					p.write_volatile(p.read_volatile());
				}
			}
			flush_icache(
				unsafe { self.code_base.add(pair_start) },
				(pair_end - pair_start) * 4,
			);
		}
		#[cfg(feature = "hw-profile")]
		crate::wowppc::profile::LINK.inc();
		rec.patched = true;
	}
}

fn relocate_split_branches(
	hot: &mut [u32],
	cold: &mut [u32],
	hot_raw: usize,
	total_words: usize,
	shift: i32,
) {
	if shift == 0 {
		return;
	}
	for (i, insn) in hot[..hot_raw].iter_mut().enumerate() {
		relocate_branch_word(insn, i, hot_raw, total_words, true, shift);
	}
	for (j, insn) in cold[..(total_words - hot_raw)].iter_mut().enumerate() {
		relocate_branch_word(insn, hot_raw + j, hot_raw, total_words, false, -shift);
	}
}

fn relocate_branch_word(
	insn: &mut u32,
	flat_idx: usize,
	hot_raw: usize,
	total_words: usize,
	in_hot: bool,
	delta_words: i32,
) {
	if (*insn & 2) != 0 {
		return;
	}
	let op = *insn >> 26;
	if op == 16 {
		let rel_w = ((*insn as i16 & !3) as i32) >> 2;
		let target = flat_idx as i32 + rel_w;
		if target < 0 || target as usize >= total_words {
			return;
		}
		let crosses = if in_hot {
			target as usize >= hot_raw
		} else {
			(target as usize) < hot_raw
		};
		if crosses {
			let new_bytes = (rel_w + delta_words) * 4;
			debug_assert!(i16::try_from(new_bytes).is_ok());
			*insn = (*insn & 0xFFFF_0003) | ((new_bytes as u32) & 0x0000_FFFC);
		}
	} else if op == 18 {
		let rel_bytes = (((*insn & 0x03FF_FFFC) as i32) << 6) >> 6;
		let rel_w = rel_bytes >> 2;
		let target = flat_idx as i32 + rel_w;
		if target < 0 || target as usize >= total_words {
			return;
		}
		let crosses = if in_hot {
			target as usize >= hot_raw
		} else {
			(target as usize) < hot_raw
		};
		if crosses {
			let new_bytes = (rel_w + delta_words) * 4;
			*insn = (*insn & 0xFC00_0003) | ((new_bytes as u32) & 0x03FF_FFFC);
		}
	}
}

#[cfg(test)]
mod tests {
	use super::JitCache;
	use crate::jit::compile::{ChainSlotDesc, CompiledBlockBuf, LEGACY_SLOT_INSNS};

	fn patch(displacement: i32) -> [u32; LEGACY_SLOT_INSNS] {
		const BASE: u32 = 0x7000_0000;
		const TARGET: u32 = 0x1234_5678;
		let mut code = [0u32; LEGACY_SLOT_INSNS];
		let mut cache = JitCache::new(code.as_mut_ptr(), BASE, code.len());
		let mut slot = vec![0x6000_0000; LEGACY_SLOT_INSNS];
		slot[3..6].copy_from_slice(&[0x3C60_1234, 0x6063_5678, 0x3880_0002]);
		let block = CompiledBlockBuf {
			dispatch: None,
			ic_slot: None,
			entry_eip: 0x1000,
			end_eip: 0x1005,
			cold_offset: slot.len(),
			code: slot,
			faults: Vec::new(),
			chain_slots: vec![ChainSlotDesc {
				insn_offset: 0,
				target_eip: TARGET,
			}],
		};
		assert_eq!(cache.install_block(block, |_, _| {}), Some(BASE));
		let target = (BASE + 4).wrapping_add_signed(displacement);
		cache.patch_chain_slot(cache.generation(), 0, TARGET, target, |_, _| {});
		code
	}

	#[test]
	fn nearby_chains_use_bgt_and_fall_through_to_the_budget_exit() {
		for delta in [-0x8000, -4, 0x7FFC] {
			let code = patch(delta);
			let expected_bc = if delta > 0 { 0x41A1_0000 } else { 0x4181_0000 };
			assert_eq!(code[0], 0x37BD_FFFF); // addic. r29, r29, -1
			assert_eq!(code[1], expected_bc | u32::from(delta as u16));
			assert_eq!(code[2], 0x6000_0000);
			assert_eq!(code[3..6], [0x3C60_1234, 0x6063_5678, 0x3880_0001]);
		}
	}

	#[test]
	fn farther_chains_use_ble_and_branch_relative_to_the_next_word() {
		for delta in [-0x8004, 0x8000] {
			let code = patch(delta);
			assert_eq!(code[1], 0x4081_0008);
			assert_eq!(code[2], 0x4800_0000 | ((delta - 4) as u32 & 0x03FF_FFFC));
			assert_eq!(code[3..6], [0x3C60_1234, 0x6063_5678, 0x3880_0001]);
		}
	}
}
