// SPDX-License-Identifier: GPL-2.0-only

extern crate alloc;

use crate::jit::{
	DISPATCH_TABLE_LEN, DispatchEntry, EXIT_BUDGET, FaultEntry,
	compile::{CHAIN_SLOT_ID_INSN, CHAIN_SLOT_INSNS, CompiledBlockBuf},
	dispatch_index,
	ppc::{BO_FALSE, CR0_GT, PpcEmitter, R_BUDGET, R_S1, R_S2},
};
use alloc::{boxed::Box, vec::Vec};
use core::sync::atomic::{AtomicU32, Ordering};

const BLOCK_INDEX_LEN: usize = 32768;
const BLOCK_INDEX_MASK: usize = BLOCK_INDEX_LEN - 1;
const MAX_BLOCKS: usize = 16384;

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
				.compare_exchange_weak(
					cur,
					cur | WRITER_BIT,
					Ordering::Acquire,
					Ordering::Relaxed,
				)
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
	ppc_entry: u32,
}

#[derive(Clone, Copy)]
struct ChainSlotRecord {
	ppc_slot_word_idx: usize,
	target_eip: u32,
	patched: bool,
}

pub struct JitCache {
	code_base: *mut u32,
	code_base_va: u32,
	code_cap_words: usize,
	code_len_words: usize,
	generation: u32,
	dispatch: Box<[DispatchEntry; DISPATCH_TABLE_LEN]>,
	blocks: Vec<BlockRecord>,
	block_index: Vec<u32>,
	chain_slots: Vec<ChainSlotRecord>,
	faults: Vec<FaultEntry>,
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
			code_base,
			code_base_va,
			code_cap_words: cap_words,
			code_len_words: 0,
			generation: 1,
			dispatch,
			blocks: Vec::with_capacity(512),
			block_index: alloc::vec![0u32; BLOCK_INDEX_LEN],
			chain_slots: Vec::with_capacity(512),
			faults: Vec::with_capacity(1024),
		}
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
		&self.faults
	}

	#[inline]
	#[must_use]
	pub fn code_base_va(&self) -> u32 {
		self.code_base_va
	}

	#[inline]
	#[must_use]
	pub fn code_slice(&self) -> &[u32] {
		unsafe { core::slice::from_raw_parts(self.code_base, self.code_len_words) }
	}

	#[inline]
	#[must_use]
	pub fn contains_pc(&self, pc: u32) -> bool {
		let end = self
			.code_base_va
			.wrapping_add((self.code_len_words * 4) as u32);
		pc >= self.code_base_va && pc < end
	}

	#[inline]
	fn hash_eip(eip: u32) -> usize {
		let mut h = eip;
		h ^= h >> 16;
		h = h.wrapping_mul(0x045D_9F3B);
		h ^= h >> 16;
		(h as usize) & BLOCK_INDEX_MASK
	}

	#[must_use]
	pub fn lookup(&self, x86_eip: u32) -> Option<u32> {
		let mut slot = Self::hash_eip(x86_eip);
		loop {
			let entry = self.block_index[slot];
			if entry == 0 {
				return None;
			}
			let rec = self.blocks[(entry - 1) as usize];
			if rec.x86_eip == x86_eip {
				return Some(rec.ppc_entry);
			}
			slot = (slot + 1) & BLOCK_INDEX_MASK;
		}
	}

	/// Resets the entire translation cache, invalidating all blocks, chain
	/// slots, fault entries, and dispatch entries.
	pub fn flush_all(&mut self) {
		// In PowerPC swizzled little-endian mode (MSR[LE]=1), 32-bit stores XOR
		// their physical address by 4. Clearing the old span in 8-byte pairs
		// ensures both halves of every pair are written so QEMU's TCG dirty
		// tracking cannot leave stale 1-instruction blocks behind across a flush.
		let clear_words = (self.code_len_words + (self.code_len_words & 1)).min(self.code_cap_words);
		for i in 0..clear_words {
			unsafe {
				self.code_base.add(i).write_volatile(0x6000_0000);
			}
		}
		self.code_len_words = 0;
		self.blocks.clear();
		self.chain_slots.clear();
		self.faults.clear();
		self.block_index.fill(0);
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
	/// chain slot IDs, updates the lookup + dispatch tables, and flushes icache.
	pub fn install_block(
		&mut self,
		buf: CompiledBlockBuf,
		flush_icache: impl FnOnce(*const u32, usize),
	) -> Option<u32> {
		let padded_len = buf.code.len() + (buf.code.len() & 1);
		if padded_len > self.code_cap_words {
			return None;
		}
		if let Some(existing) = self.lookup(buf.entry_eip) {
			return Some(existing);
		}
		if self.code_len_words + padded_len > self.code_cap_words
			|| self.blocks.len() >= MAX_BLOCKS
		{
			self.flush_all();
		}

		let start_word = self.code_len_words;
		let ppc_entry = self.code_base_va.wrapping_add((start_word * 4) as u32);
		let dst_ptr = unsafe { self.code_base.add(start_word) };
		let dst = unsafe { core::slice::from_raw_parts_mut(dst_ptr, padded_len) };
		dst[..buf.code.len()].copy_from_slice(&buf.code);
		if padded_len > buf.code.len() {
			dst[buf.code.len()] = 0x6000_0000;
		}

		// Assign chain slot indices and patch `lis`/`ori r5, slot_idx` in place.
		for desc in buf.chain_slots {
			let slot_idx = self.chain_slots.len() as u32;
			let id_pos = desc.insn_offset + CHAIN_SLOT_ID_INSN;
			dst[id_pos] = (15 << 26) | (u32::from(R_S2) << 21) | ((slot_idx >> 16) & 0xFFFF);
			dst[id_pos + 1] = (24 << 26)
				| (u32::from(R_S2) << 21)
				| (u32::from(R_S2) << 16)
				| (slot_idx & 0xFFFF);
			self.chain_slots.push(ChainSlotRecord {
				ppc_slot_word_idx: start_word + desc.insn_offset,
				target_eip: desc.target_eip,
				patched: false,
			});
		}

		for f in buf.faults {
			self.faults.push(FaultEntry {
				ppc_pc: ppc_entry.wrapping_add(f.ppc_pc),
				x86_eip: f.x86_eip,
			});
		}

		let block_idx = self.blocks.len() as u32;
		self.blocks.push(BlockRecord {
			x86_eip: buf.entry_eip,
			x86_end: buf.end_eip,
			ppc_entry,
		});
		let mut slot = Self::hash_eip(buf.entry_eip);
		while self.block_index[slot] != 0 {
			slot = (slot + 1) & BLOCK_INDEX_MASK;
		}
		self.block_index[slot] = block_idx + 1;

		self.dispatch[dispatch_index(buf.entry_eip)] = DispatchEntry {
			x86_eip: buf.entry_eip,
			ppc_entry,
		};

		self.code_len_words += padded_len;
		flush_icache(dst_ptr, padded_len * 4);
		Some(ppc_entry)
	}

	/// Patches a direct-branch chain slot so future executions decrement
	/// `R_BUDGET` and branch directly to `target_ppc` without exiting JIT.
	pub fn patch_chain_slot(
		&mut self,
		expected_gen: u32,
		slot_idx: usize,
		expected_target_eip: u32,
		target_ppc: u32,
		flush_icache: impl FnOnce(*const u32, usize),
	) {
		if self.generation != expected_gen {
			return;
		}
		let Some(rec) = self.chain_slots.get_mut(slot_idx) else {
			return;
		};
		if rec.patched || rec.target_eip != expected_target_eip {
			return;
		}
		let word_idx = rec.ppc_slot_word_idx;
		if word_idx + CHAIN_SLOT_INSNS > self.code_len_words {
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
		// +2: b target_ppc
		words[2] = PpcEmitter::encode_b(rel);
		// +1: ble +8 (skip over `b target_ppc` to budget exit at +3)
		words[1] = PpcEmitter::encode_bc(BO_FALSE, CR0_GT, 8);
		// +0: addic. r29, r29, -1
		words[0] = (13 << 26)
			| (u32::from(R_BUDGET) << 21)
			| (u32::from(R_BUDGET) << 16)
			| 0xFFFF;
		// Touch both words of every touched 8-byte swizzle pair (MSR[LE]=1 XORs
		// physical word addresses by 4) so QEMU invalidates every modified slot.
		let pair_start = word_idx & !1;
		let pair_end = (word_idx + 6 + ((word_idx + 6) & 1)).min(self.code_len_words);
		for i in pair_start..pair_end {
			unsafe {
				let p = self.code_base.add(i);
				p.write_volatile(p.read_volatile());
			}
		}
		rec.patched = true;
		flush_icache(
			unsafe { self.code_base.add(pair_start) },
			(pair_end - pair_start) * 4,
		);
	}
}
