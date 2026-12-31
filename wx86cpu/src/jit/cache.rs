// SPDX-License-Identifier: GPL-2.0-only

extern crate alloc;

use crate::jit::{
	DISPATCH_TABLE_LEN, DispatchEntry, EXIT_BUDGET, FaultEntry, WOWPPC_DISPATCH_BITS,
	compile::{CHAIN_SLOT_INSNS, CompiledBlockBuf},
	dispatch::emit_probe,
	dispatch_index,
	ppc::{BO_FALSE, BO_TRUE, CR0_GT, PpcEmitter, R_BUDGET, R_S1, R_S2},
};
use alloc::{boxed::Box, vec::Vec};
use core::sync::atomic::{AtomicU32, Ordering};

// The generated probe loop relies on finding an empty slot. Keep the table
// at most half full to keep collision chains short.
const MAX_BLOCKS: usize = DISPATCH_TABLE_LEN / 2;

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

pub struct JitCache {
	#[cfg(feature = "hw-profile")]
	pub(crate) profile: Option<crate::wowppc::profile::Recording>,
	code_base: *mut u32,
	code_base_va: u32,
	code_cap_words: usize,
	code_len_words: usize,
	generation: u32,
	indirect: [Option<usize>; 2],
	dispatch: Box<[DispatchEntry; DISPATCH_TABLE_LEN]>,
	blocks: Vec<BlockRecord>,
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
			#[cfg(feature = "hw-profile")]
			profile: None,
			code_base,
			code_base_va,
			code_cap_words: cap_words,
			code_len_words: 0,
			generation: 1,
			indirect: [None; 2],
			dispatch,
			blocks: Vec::with_capacity(512),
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

	/// Only installed targets can populate the per-thread return predictor.
	/// Check under the reader lock before entering any chain.
	pub fn prepare_returns(&self, cpu: &mut crate::cpu::CpuState) {
		if self.generation != cpu.return_generation {
			cpu.returns = super::EMPTY_RETURNS;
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
			(self.code_len_words + (self.code_len_words & 1)).min(self.code_cap_words);
		for i in 0..clear_words {
			unsafe {
				self.code_base.add(i).write_volatile(0x6000_0000);
			}
		}
		self.code_len_words = 0;
		self.indirect = [None; 2];
		self.blocks.clear();
		self.chain_slots.clear();
		self.faults.clear();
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
		flush_icache: impl FnOnce(*const u32, usize),
	) -> Option<u32> {
		self.install_block_from(buf, false, flush_icache)
	}

	pub(crate) fn install_block_from(
		&mut self,
		buf: CompiledBlockBuf,
		_from_aot: bool,
		flush_icache: impl FnOnce(*const u32, usize),
	) -> Option<u32> {
		if let Some(existing) = self.lookup(buf.entry_eip) {
			return Some(existing);
		}
		let padded_len = buf.code.len().next_multiple_of(2);
		let mut reset = self.blocks.len() >= MAX_BLOCKS
			|| self.code_len_words + padded_len > self.code_cap_words;
		let mut stub = None;
		if let Some(fixup) = buf.dispatch {
			if fixup.word >= buf.code.len() {
				return None;
			}
			if reset || self.indirect[fixup.is_return as usize].is_none() {
				let mut em = PpcEmitter::new();
				emit_probe(&mut em, WOWPPC_DISPATCH_BITS, fixup.is_return);
				if em.len() & 1 != 0 {
					em.nop();
				}
				reset |= self.code_len_words + em.len() + padded_len > self.code_cap_words;
				stub = Some(em.code);
			}
		}
		let needed = padded_len + stub.as_ref().map_or(0, Vec::len);
		if needed > self.code_cap_words {
			return None;
		}
		if reset {
			#[cfg(feature = "hw-profile")]
			crate::wowppc::profile::FULL.inc();
			self.flush_all();
		}
		let flush_start = unsafe { self.code_base.add(self.code_len_words) };
		if let (Some(code), Some(fixup)) = (stub, buf.dispatch) {
			unsafe {
				core::ptr::copy_nonoverlapping(code.as_ptr(), flush_start, code.len());
			}
			self.indirect[fixup.is_return as usize] = Some(self.code_len_words);
			#[cfg(feature = "hw-profile")]
			if let Some(profile) = self.profile.as_mut() {
				profile.stub(code.len() * 4, fixup.is_return);
			}
			self.code_len_words += code.len();
		}
		let start_word = self.code_len_words;
		let ppc_entry = self.code_base_va.wrapping_add((start_word * 4) as u32);
		let dst_ptr = unsafe { self.code_base.add(start_word) };
		let dst = unsafe { core::slice::from_raw_parts_mut(dst_ptr, padded_len) };
		dst[..buf.code.len()].copy_from_slice(&buf.code);
		if padded_len > buf.code.len() {
			dst[buf.code.len()] = 0x6000_0000;
		}

		if let Some(fixup) = buf.dispatch {
			let target = self.indirect[fixup.is_return as usize]?;
			let delta = (target as i32 - (start_word + fixup.word) as i32) * 4;
			dst[fixup.word] = PpcEmitter::encode_b(delta);
		}

		// Legacy blocks begin with three nops. Compact exits put their ID
		// in the two words that become the countdown and branch on linking.
		for desc in buf.chain_slots {
			let slot_idx = self.chain_slots.len() as u32;
			let id_pos = desc.insn_offset
				+ if dst[desc.insn_offset] == 0x6000_0000 {
					6
				} else {
					0
				};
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
			profile.installed(buf.entry_eip, padded_len * 4, _from_aot);
		}
		self.code_len_words += padded_len;
		flush_icache(flush_start, needed * 4);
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
		// The conditional branch at +1 is one word earlier than the long
		// branch at +2. Nearby targets need only bgt on the hot path.
		// Both forms resume at +3 when the budget runs out.
		let conditional_rel = rel + 4;
		if i16::try_from(conditional_rel).is_ok() {
			words[2] = 0x6000_0000; // nop
			words[1] = PpcEmitter::encode_bc(BO_TRUE, CR0_GT, conditional_rel);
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
		let pair_end = (word_idx + 6 + ((word_idx + 6) & 1)).min(self.code_len_words);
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
			entry_eip: 0x1000,
			end_eip: 0x1005,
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
			assert_eq!(code[0], 0x37BD_FFFF); // addic. r29, r29, -1
			assert_eq!(code[1], 0x4181_0000 | u32::from(delta as u16));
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
