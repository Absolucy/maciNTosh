// SPDX-License-Identifier: GPL-2.0-only

//! ProfileTime counts interrupted PCs, including the interiors of linked
//! chains. Keep ownership of the address map with the translation cache.

#![cfg_attr(not(target_arch = "powerpc"), allow(dead_code))]

extern crate alloc;
#[cfg(all(target_arch = "powerpc", target_os = "windows"))]
pub(crate) mod nt;
pub(super) mod pmu;

use alloc::vec::Vec;
use core::sync::atomic::{AtomicU32, Ordering};
use Ordering::{Acquire, Relaxed, Release};

const BUCKET: usize = 8; // install_block pads to pairs of PowerPC words.
type Record = [u32; 4];

pub(crate) struct Counter(AtomicU32);

impl Counter {
	#[inline]
	pub fn add(&self, n: u32) {
		self.0.fetch_add(n, Relaxed);
	}

	#[inline]
	pub fn inc(&self) {
		self.add(1);
	}
}

macro_rules! counters {
	($($name:ident),*) => {
		$(pub(crate) static $name: Counter = Counter(AtomicU32::new(0));)*
		const METRICS: &[(&str, &Counter)] = &[$((stringify!($name), &$name)),*];
	};
}

counters!(
	FULL, LINK, FLSH, INVA, RYLD, WYLD, FAUL, RETR, FORC, FALL, LOST, PROB, SIDE, MISS, CHNK, COMP,
	SKIP, RACE, FAIL, LLVM, PTIM, ATIM, JTIM, ITIM, AINS, JINS, ABYT, JBYT, RIDX, REST, ERL1, ER2H,
	ERGL, EIL1, EIGL, EICM, ELOS
);

// Lock-free sampled indirect/return edge table, drained under the writer lock
// in `Recording::drain_cache` before any code-cache reset can reuse PPC PCs.
// `src_ppc` uses a 3-state publish protocol (0 = empty, 1 = claiming, aligned
// PPC VA >= 4 = published) so 32-bit PowerPC needs no 64-bit atomics.
const EDGE_TABLE_LEN: usize = 2048;

struct EdgeSlot {
	src_ppc: AtomicU32,
	dst_eip: AtomicU32,
	is_indr: AtomicU32,
	hits: AtomicU32,
}

impl EdgeSlot {
	const fn new() -> Self {
		Self {
			src_ppc: AtomicU32::new(0),
			dst_eip: AtomicU32::new(0),
			is_indr: AtomicU32::new(0),
			hits: AtomicU32::new(0),
		}
	}
}

static EDGES: [EdgeSlot; EDGE_TABLE_LEN] = [const { EdgeSlot::new() }; EDGE_TABLE_LEN];

/// Sampled edge recorder called from `RETN` / `INDR` stubs via `bctrl` once
/// every `EDGE_SAMPLE_PERIOD` transfers. Returns `target_ppc` unchanged so
/// the stub can jump straight to the target without spilling a register.
pub(crate) extern "C" fn record_edge(
	src_ppc: u32,
	dst_eip: u32,
	kind: u32,
	target_ppc: u32,
) -> u32 {
	match kind {
		crate::jit::EDGE_RETN_WAY0 => ERL1.inc(),
		crate::jit::EDGE_RETN_WAY1 => ER2H.inc(),
		crate::jit::EDGE_RETN_GLOBAL => ERGL.inc(),
		crate::jit::EDGE_INDR_L1 => EIL1.inc(),
		crate::jit::EDGE_INDR_GLOBAL => EIGL.inc(),
		_ => {}
	}
	if src_ppc < 4 || (src_ppc & 3) != 0 {
		return target_ppc;
	}
	let is_indr = u32::from(kind >= crate::jit::EDGE_INDR_L1);
	let hash = src_ppc
		.wrapping_mul(0x9e37_79b9)
		.wrapping_add(dst_eip.wrapping_mul(0x85eb_ca6b))
		^ is_indr;
	let start = (hash >> 21) as usize;
	for i in 0..8 {
		let slot = &EDGES[(start + i) & (EDGE_TABLE_LEN - 1)];
		let cur = slot.src_ppc.load(Acquire);
		if cur == src_ppc {
			if slot.dst_eip.load(Relaxed) == dst_eip && slot.is_indr.load(Relaxed) == is_indr {
				slot.hits.fetch_add(1, Relaxed);
				return target_ppc;
			}
			continue;
		}
		if cur == 0
			&& slot
				.src_ppc
				.compare_exchange(0, 1, Acquire, Relaxed)
				.is_ok()
		{
			slot.dst_eip.store(dst_eip, Relaxed);
			slot.is_indr.store(is_indr, Relaxed);
			slot.hits.store(1, Relaxed);
			slot.src_ppc.store(src_ppc, Release);
			return target_ppc;
		}
	}
	ELOS.inc();
	target_ppc
}

pub(crate) static EXITS: [Counter; 7] = [const { Counter(AtomicU32::new(0)) }; 7];
static SERVICES: [Counter; 1024] = [const { Counter(AtomicU32::new(0)) }; 1024];

pub(crate) fn syscall(num: u32) {
	let slot = match num {
		0..=283 => num,
		0x1000..=0x129a => num - 0x1000 + 284,
		_ => return,
	};
	SERVICES[slot as usize].inc();
}

// Never lock or allocate on fallback. Keys stay assigned for process lifetime.
// Report untracked events explicitly if four probes fail.
static SITES: [(AtomicU32, Counter); 4096] =
	[const { (AtomicU32::new(0), Counter(AtomicU32::new(0))) }; 4096];

pub(crate) fn fallback(eip: u32) {
	FALL.inc();
	let start = (eip.wrapping_mul(0x9e37_79b9) >> 20) as usize;
	for i in 0..4 {
		let (key, hits) = &SITES[(start + i) & (SITES.len() - 1)];
		let found = key.load(Relaxed);
		if eip != 0
			&& (found == eip
				|| (found == 0 && key.compare_exchange(0, eip, Relaxed, Relaxed).is_ok()))
		{
			hits.inc();
			return;
		}
	}
	LOST.inc();
}

#[derive(Default)]
struct Batch {
	rows: Vec<Record>,
	dropped: u32,
}

impl Batch {
	fn push(&mut self, tag: &[u8; 4], a: u32, b: u32, n: u32) {
		if self.rows.len() >= 16384 {
			self.dropped += 1;
			return;
		}
		self.rows.push([u32::from_le_bytes(*tag), a, b, n]);
	}

	fn counter(&mut self, tag: &[u8; 4], id: u32, counter: &Counter) {
		if counter.0.load(Relaxed) != 0 {
			self.push(tag, id, 0, counter.0.swap(0, Relaxed));
		}
	}
}

struct Block {
	eip: u32,
	start: usize,
	end: usize,
	base_off: u32,
	tag: [u8; 4],
}

#[derive(Default)]
pub(crate) struct Recording {
	// Storage stays at a fixed address for the lifetime of the NT profile
	// objects. NT updates these through a locked kernel alias.
	pub(crate) code_base_va: u32,
	cache: Vec<AtomicU32>,
	native: Vec<AtomicU32>,
	hot: Vec<Block>,
	cold: Vec<Block>,
	high_water: usize,
	live_blocks: u32,
	peak_blocks: u32,
	longest_probe: u32,
	total_probes: u32,
	batch: Batch,
}

impl Recording {
	// Only count new keys. Each insertion probes exactly the same slots as
	// a subsequent successful lookup until the table is cleared.
	pub fn dispatch_insert(&mut self, blocks: usize, probes: usize) {
		self.live_blocks = blocks as u32;
		self.peak_blocks = self.peak_blocks.max(self.live_blocks);
		self.longest_probe = self.longest_probe.max(probes as u32);
		self.total_probes += probes as u32;
	}

	pub fn installed_at(
		&mut self,
		eip: u32,
		hot_off: usize,
		hot_bytes: usize,
		cold_off: usize,
		cold_bytes: usize,
		aot: bool,
	) {
		let total = (hot_bytes + cold_bytes) as u32;
		if aot {
			AINS.inc();
			ABYT.add(total);
		} else {
			JINS.inc();
			JBYT.add(total);
		}
		let tag = if aot { *b"AOT " } else { *b"JIT " };
		let hot_start = hot_off / BUCKET;
		let hot_end = hot_start + hot_bytes / BUCKET;
		self.hot.push(Block {
			eip,
			start: hot_start,
			end: hot_end,
			base_off: 0,
			tag,
		});
		self.high_water = self.high_water.max(hot_end);
		if cold_bytes > 0 {
			let cold_start = cold_off / BUCKET;
			let cold_end = cold_start + cold_bytes / BUCKET;
			self.cold.push(Block {
				eip,
				start: cold_start,
				end: cold_end,
				base_off: hot_bytes as u32,
				tag,
			});
			self.high_water = self.high_water.max(cold_end);
		}
	}

	pub fn stub_at(&mut self, off: usize, bytes: usize, is_return: bool) {
		let start = off / BUCKET;
		let end = start + bytes / BUCKET;
		self.hot.push(Block {
			eip: 0,
			start,
			end,
			base_off: 0,
			tag: if is_return { *b"RETN" } else { *b"INDR" },
		});
		self.high_water = self.high_water.max(end);
	}

	pub fn carry_stub_at(&mut self, off: usize, bytes: usize) {
		let start = off / BUCKET;
		let end = start + bytes / BUCKET;
		self.hot.push(Block {
			eip: 0,
			start,
			end,
			base_off: 0,
			tag: *b"CARY",
		});
		self.high_water = self.high_water.max(end);
	}

	// Always called with exclusive access, so no thread can execute in
	// the cache while we drain it or reuse a PC for another guest block.
	fn drain_cache(&mut self) {
		fn find(blocks: &[Block], i: usize) -> Option<&Block> {
			let idx = blocks.partition_point(|b| b.start <= i).checked_sub(1)?;
			let block = &blocks[idx];
			(i < block.end).then_some(block)
		}
		for (i, slot) in self.cache.iter().take(self.high_water).enumerate() {
			if slot.load(Relaxed) == 0 {
				continue;
			}
			let Some(block) = find(&self.hot, i).or_else(|| find(&self.cold, i)) else {
				let _ = slot.swap(0, Relaxed);
				continue;
			};
			self.batch.push(
				&block.tag,
				block.eip,
				block.base_off + ((i - block.start) * BUCKET) as u32,
				slot.swap(0, Relaxed),
			);
		}
		if self.code_base_va != 0 {
			for slot in &EDGES {
				let src_ppc = slot.src_ppc.load(Relaxed);
				if src_ppc <= 1 {
					continue;
				}
				let dst_eip = slot.dst_eip.load(Relaxed);
				let is_indr = slot.is_indr.load(Relaxed);
				let hits = slot.hits.swap(0, Relaxed);
				slot.dst_eip.store(0, Relaxed);
				slot.is_indr.store(0, Relaxed);
				slot.src_ppc.store(0, Relaxed);
				if hits == 0 {
					continue;
				}
				let call_pc = src_ppc.wrapping_sub(4);
				if call_pc < self.code_base_va {
					continue;
				}
				let bucket = (call_pc - self.code_base_va) as usize / BUCKET;
				let resolved = find(&self.hot, bucket)
					.map(|b| (b.eip, false))
					.or_else(|| find(&self.cold, bucket).map(|b| (b.eip, true)));
				if let Some((src_eip, is_cold)) = resolved
					&& src_eip != 0
				{
					let tag = if is_indr == 0 {
						*b"EDGR"
					} else if is_cold {
						EICM.add(hits);
						*b"EDGC"
					} else {
						*b"EDGI"
					};
					self.batch.push(&tag, src_eip, dst_eip, hits);
				}
			}
		}
	}

	pub fn reset_cache(&mut self) {
		self.drain_cache();
		self.live_blocks = 0;
		self.hot.clear();
		self.cold.clear();
		self.high_water = 0;
		FLSH.inc();
	}

	pub fn module(&mut self, start: u32, end: u32, name: &[u16]) {
		self.batch.push(b"MOD ", start, end, 0);
		for chunk in name.chunks(8) {
			let mut bytes = [0; 8];
			for (b, &c) in bytes.iter_mut().zip(chunk) {
				*b = u8::try_from(c)
					.ok()
					.filter(u8::is_ascii_graphic)
					.unwrap_or(b'_');
			}
			let bits = u64::from_le_bytes(bytes);
			self.batch
				.push(b"NAME", start, bits as u32, (bits >> 32) as u32);
		}
	}

	pub fn snapshot(
		&mut self,
		timestamp: u64,
		cpu: Option<(u32, u32)>,
		pmu: Option<pmu::Snapshot>,
		force: bool,
	) -> Vec<Record> {
		self.drain_cache();
		// Preserve the peak even when a capacity flush preceded the checkpoint.
		self.batch.push(
			b"SLOT",
			self.peak_blocks,
			self.longest_probe,
			self.total_probes,
		);
		self.peak_blocks = self.live_blocks;
		self.longest_probe = 0;
		self.total_probes = 0;
		for (i, slot) in self.native.iter().enumerate() {
			if slot.load(Relaxed) != 0 {
				self.batch
					.push(b"NAT ", (i * BUCKET) as u32, 0, slot.swap(0, Relaxed));
			}
		}
		for &(name, counter) in METRICS {
			self.batch
				.counter(name.as_bytes().try_into().unwrap(), 0, counter);
		}
		for (i, counter) in EXITS.iter().enumerate() {
			self.batch.counter(b"EXIT", i as u32, counter);
		}
		for (i, counter) in SERVICES.iter().enumerate() {
			self.batch.counter(
				b"CALL",
				if i < 284 { i } else { i - 284 + 0x1000 } as u32,
				counter,
			);
		}
		for (key, hits) in &SITES {
			if hits.0.load(Relaxed) != 0 {
				self.batch.counter(b"SITE", key.load(Relaxed), hits);
			}
		}
		if let Some(totals) = pmu {
			totals.append(&mut self.batch);
		}
		if let Some((kernel, user)) = cpu {
			self.batch.push(b"CPU ", kernel, user, 0);
		}
		let mut batch = core::mem::take(&mut self.batch);
		let tag = if force { *b"STOP" } else { *b"TIME" };
		batch.rows.push([
			u32::from_le_bytes(tag),
			timestamp as u32,
			(timestamp >> 32) as u32,
			batch.dropped,
		]);
		batch.rows
	}
}

#[cfg(test)]
mod tests {
	use super::Recording;
	use core::sync::atomic::{AtomicU32, Ordering::Relaxed};

	#[test]
	fn dispatch_peaks_survive_flushes_within_a_checkpoint() {
		let mut p = Recording::default();
		p.dispatch_insert(1, 1);
		p.dispatch_insert(2, 2);
		p.reset_cache();
		p.dispatch_insert(1, 1);
		let slot = u32::from_le_bytes(*b"SLOT");
		assert!(p.snapshot(1, None, None, false).contains(&[slot, 2, 2, 4]));
		assert!(p.snapshot(2, None, None, false).contains(&[slot, 1, 0, 0]));
	}

	#[test]
	fn shared_probes_have_their_own_pc_buckets() {
		let mut p = Recording {
			cache: (0..8).map(|_| AtomicU32::new(0)).collect(),
			..Recording::default()
		};
		p.stub_at(0, 16, true);
		p.stub_at(16, 16, false);
		p.carry_stub_at(32, 16);
		p.installed_at(0x1234, 48, 16, 0, 0, true);
		for i in [1, 3, 5, 7] {
			p.cache[i].store(2, Relaxed);
		}
		let rows = p.snapshot(1, None, None, false);
		assert_eq!(rows[..4], [
			[u32::from_le_bytes(*b"RETN"), 0, 8, 2],
			[u32::from_le_bytes(*b"INDR"), 0, 8, 2],
			[u32::from_le_bytes(*b"CARY"), 0, 8, 2],
			[u32::from_le_bytes(*b"AOT "), 0x1234, 8, 2],
		]);
	}

	#[test]
	fn separates_linked_blocks_and_reused_addresses() {
		let mut p = Recording {
			cache: (0..6).map(|_| AtomicU32::new(0)).collect(),
			..Recording::default()
		};
		p.installed_at(0x1000, 0, 16, 0, 0, true);
		p.installed_at(0x2000, 16, 32, 0, 0, false);
		p.cache[1].store(3, Relaxed);
		p.cache[2].store(4, Relaxed);
		p.cache[5].store(5, Relaxed);
		p.reset_cache();
		p.installed_at(0x3000, 0, 16, 0, 0, false);
		p.cache[1].store(6, Relaxed);
		let rows = p.snapshot(1, None, None, false);
		let aot = u32::from_le_bytes(*b"AOT ");
		let jit = u32::from_le_bytes(*b"JIT ");
		assert_eq!(rows[..4], [
			[aot, 0x1000, 8, 3],
			[jit, 0x2000, 0, 4],
			[jit, 0x2000, 24, 5],
			[jit, 0x3000, 8, 6]
		]);
		assert!(
			p.snapshot(2, None, None, true)
				.iter()
				.all(|r| r[0] != aot && r[0] != jit)
		);
	}

	#[test]
	fn attributes_hot_and_cold_split_samples_separately() {
		let mut p = Recording {
			cache: (0..16).map(|_| AtomicU32::new(0)).collect(),
			..Recording::default()
		};
		// Hot at bytes 0..16 (buckets 0..2), unused gap at 2..10, cold at
		// bytes 80..96 (buckets 10..12).
		p.installed_at(0x4000, 0, 16, 80, 16, true);
		p.cache[1].store(7, Relaxed); // hot offset +8
		p.cache[5].store(9, Relaxed); // unused gap (ignored cleanly)
		p.cache[11].store(3, Relaxed); // cold offset 16 + 8 = 24
		let rows = p.snapshot(1, None, None, false);
		let aot = u32::from_le_bytes(*b"AOT ");
		assert_eq!(rows[..2], [[aot, 0x4000, 8, 7], [aot, 0x4000, 24, 3]]);
	}
}
