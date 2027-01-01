// SPDX-License-Identifier: GPL-2.0-only

//! PowerPC blocks using the register assignment and exit ABI of JitCache.
//! The outer index and each uncompressed chunk start with a sorted array
//! of (guest RVA, byte offset) pairs. Only the small outer index is read
//! when mapping the sidecar. All offsets are relative to their own table.

extern crate alloc;
use crate::jit::{
	FaultEntry,
	compile::{
		CHAIN_SLOT_INSNS, COMPACT_CHAIN_INSNS, ChainSlotDesc, CompiledBlockBuf, DispatchFixup,
		IC_SLOT_INSNS, IcSlotDesc, LEGACY_SLOT_INSNS,
	},
	ppc::R_S8,
};
use alloc::vec::Vec;
use core::mem::size_of;

// Bounds the work and scratch space needed for a single cold miss.
const MAX_CHUNK: usize = 32 * 1024;
const SLOTS: usize = 16;

/// Raw code addresses within WOWPPC, sharing the trampoline's TOC.
#[derive(Clone, Copy)]
pub struct BlockHelpers {
	pub materialize_flags: u32,
	pub x87: u32,
	pub cmpxchg64: u32,
	pub syscall: u32,
	pub div64: u32,
}

fn take<'a, const N: usize>(src: &mut &'a [u8]) -> Option<&'a [u8; N]> {
	let (item, rest) = src.split_first_chunk()?;
	*src = rest;
	Some(item)
}

fn word(src: &mut &[u8]) -> Option<u32> {
	Some(u32::from_le_bytes(*take(src)?))
}

fn half(src: &mut &[u8]) -> Option<usize> {
	Some(u16::from_le_bytes(*take(src)?) as usize)
}

fn pair(item: &[u8; 8]) -> (u32, usize) {
	let [a, b, c, d, e, f, g, h] = *item;
	(
		u32::from_le_bytes([a, b, c, d]),
		u32::from_le_bytes([e, f, g, h]) as usize,
	)
}

fn index(data: &[u8]) -> Option<&[[u8; 8]]> {
	let count = u32::from_le_bytes(*data.first_chunk()?) as usize;
	let items = data.get(4..)?.as_chunks::<8>().0.get(..count)?;
	let mut pos = 4 + items.len() * 8;
	let mut last = None;
	for entry in items {
		let (rva, off) = pair(entry);
		if last.is_some_and(|prev| prev >= rva) || off < pos || off >= data.len() {
			return None;
		}
		pos = off + 1;
		last = Some(rva);
	}
	Some(items)
}

fn range(len: usize, entries: &[[u8; 8]], i: usize) -> Option<core::ops::Range<usize>> {
	let start = pair(entries.get(i)?).1;
	let end = entries.get(i + 1).map_or(len, |e| pair(e).1);
	(start < end && end <= len).then_some(start..end)
}

#[derive(Default)]
struct Slot {
	chunk: Option<usize>,
	len: usize,
	bytes: Vec<u8>,
	count: usize,
}

pub struct BlockTable {
	blob: *const u8,
	len: usize,
	index: Vec<[u8; 8]>,
	compressed: Vec<u8>,
	slots: [Slot; SLOTS],
}

impl BlockTable {
	/// # Safety
	/// The native mapping must keep these bytes readable and immutable for
	/// the lifetime of this registry entry, including during invalidation.
	#[cfg(any(
		test,
		all(feature = "wowppc", target_arch = "powerpc", target_os = "windows")
	))]
	pub(crate) unsafe fn new(blob: &[u8]) -> Option<Self> {
		let entries = index(blob)?;
		if entries.is_empty() {
			return None;
		}
		// Never dereference file-backed memory while holding the writer
		// lock. A disk error would otherwise bypass its release in SEH.
		let mut index = Vec::new();
		index.try_reserve_exact(entries.len()).ok()?;
		index.extend_from_slice(entries);
		Some(Self {
			blob: blob.as_ptr(),
			len: blob.len(),
			index,
			compressed: Vec::new(),
			slots: core::array::from_fn(|_| Slot::default()),
		})
	}

	pub(crate) fn lookup(
		&mut self,
		rva: u32,
		base: u32,
		size: u32,
		delta: u32,
		helpers: BlockHelpers,
	) -> Option<CompiledBlockBuf> {
		let i = self
			.index
			.partition_point(|e| pair(e).0 <= rva)
			.checked_sub(1)?;
		let slot = &mut self.slots[i % SLOTS];
		if slot.chunk != Some(i) {
			#[cfg(feature = "hw-profile")]
			crate::wowppc::profile::CHNK.inc();
			let source = range(self.len, &self.index, i)?;
			if source.len() > lz4_flex::block::get_maximum_output_size(MAX_CHUNK) {
				return None;
			}
			self.compressed.clear();
			self.compressed.try_reserve_exact(source.len()).ok()?;
			unsafe {
				let ptr = self.blob.add(source.start);
				let dst = self.compressed.as_mut_ptr();
				#[cfg(all(feature = "wowppc", target_arch = "powerpc", target_os = "windows"))]
				{
					use crate::wowppc::{CURRENT_PROCESS, nt::NtReadVirtualMemory};
					let mut copied = 0;
					if NtReadVirtualMemory(
						CURRENT_PROCESS,
						ptr.cast(),
						dst,
						source.len(),
						&mut copied,
					) < 0
						|| copied != source.len()
					{
						return None;
					}
				}
				#[cfg(not(all(
					feature = "wowppc",
					target_arch = "powerpc",
					target_os = "windows"
				)))]
				core::ptr::copy_nonoverlapping(ptr, dst, source.len());
				self.compressed.set_len(source.len());
			}
			slot.chunk = None;
			if slot.bytes.is_empty() {
				slot.bytes.try_reserve_exact(MAX_CHUNK).ok()?;
				slot.bytes.resize(MAX_CHUNK, 0);
			}
			let n = lz4_flex::block::decompress_into(&self.compressed, &mut slot.bytes).ok()?;
			slot.len = n;
			slot.count = index(&slot.bytes[..n])?.len();
			slot.chunk = Some(i);
		}
		let records = &slot.bytes[4..].as_chunks::<8>().0[..slot.count];
		let j = records.binary_search_by_key(&rva, |e| pair(e).0).ok()?;
		let record = slot.bytes.get(range(slot.len, records, j)?)?;
		decode(
			record,
			base.checked_add(rva)?,
			size.checked_sub(rva)?,
			delta,
			helpers,
		)
	}
}

// Header: tagged x86 byte count, optional dispatch fixup, PPC word count,
// optional cold split offset, fault, chain, helper and base fixup counts
// (all u16). Then code and lists.
fn decode(
	mut bytes: &[u8],
	entry_eip: u32,
	remaining: u32,
	delta: u32,
	helpers: BlockHelpers,
) -> Option<CompiledBlockBuf> {
	// v5 reserves bits 14..15 for a terminal branch fixup (1 = INDR, 2 = RETN);
	// v7 uses kind 3 for an inline indirect CALL/JMP IC slot; v6 reserves bit
	// 13 for an out-of-line cold tail offset. Lengths (<= 64 x86 insns) always
	// fit.
	let header = half(&mut bytes)?;
	let len = (header & 0x1fff) as u32;
	let has_cold = (header & 0x2000) != 0;
	let (dispatch, ic_slot) = match header >> 14 {
		0 => (None, None),
		kind @ (1 | 2) => (
			Some(DispatchFixup {
				word: half(&mut bytes)?,
				is_return: kind == 2,
			}),
			None,
		),
		3 => (
			None,
			Some(IcSlotDesc {
				hot_word: half(&mut bytes)?,
				cold_miss_word: half(&mut bytes)?,
			}),
		),
		_ => unreachable!(),
	};
	let words = half(&mut bytes)?;
	let cold_offset = if has_cold { half(&mut bytes)? } else { words };
	let nf = half(&mut bytes)?;
	let nc = half(&mut bytes)?;
	let nh = half(&mut bytes)?;
	let nr = half(&mut bytes)?;
	if delta & 0xffff != 0
		|| len == 0
		|| len > remaining
		|| words == 0
		|| cold_offset == 0
		|| cold_offset > words
		|| bytes.len() != words * 4 + nf * 4 + nc * 6 + (nh + nr) * 2
	{
		return None;
	}
	let (raw, rest) = bytes.split_at(words * size_of::<u32>());
	bytes = rest;
	let mut code: Vec<u32> = raw
		.as_chunks::<4>()
		.0
		.iter()
		.copied()
		.map(u32::from_le_bytes)
		.collect();
	if let Some(fixup) = dispatch
		&& (nc != 0 || fixup.word >= cold_offset || code.get(fixup.word) != Some(&0x6000_0000))
	{
		return None;
	}
	if let Some(ic) = ic_slot
		&& (nc != 0
			|| ic.hot_word + IC_SLOT_INSNS > cold_offset
			|| ic.cold_miss_word < cold_offset
			|| ic.cold_miss_word + 4 > words
			|| code.get(ic.hot_word) != Some(&0x3C80_0000))
	{
		return None;
	}
	let mut faults = Vec::with_capacity(nf);
	for _ in 0..nf {
		let pc = half(&mut bytes)?;
		let ip = half(&mut bytes)? as u32;
		if pc >= words || ip >= len {
			return None;
		}
		faults.push(FaultEntry {
			ppc_pc: pc as u32 * 4,
			x86_eip: entry_eip + ip,
		});
	}
	let mut chain_slots = Vec::with_capacity(nc);
	for _ in 0..nc {
		let insn_offset = half(&mut bytes)?;
		let word0 = *code.get(insn_offset)?;
		let word2 = *code.get(insn_offset + 2)?;
		if word0 == 0x6000_0000 {
			if insn_offset + LEGACY_SLOT_INSNS > cold_offset {
				return None;
			}
		} else if word2 == 0x6000_0000 {
			if insn_offset + CHAIN_SLOT_INSNS > cold_offset {
				return None;
			}
		} else if (word2 >> 26) == 18 && (word2 & 3) == 0 {
			if insn_offset + COMPACT_CHAIN_INSNS > cold_offset {
				return None;
			}
			let rel_bytes = (((word2 & 0x03FF_FFFC) as i32) << 6) >> 6;
			let cold_target = (insn_offset as i32 + 2) + (rel_bytes >> 2);
			let cold_target = usize::try_from(cold_target).ok()?;
			if cold_target < cold_offset
				|| cold_target + 4 > words
				|| code[cold_target + 3] != 0x4E80_0020
			{
				return None;
			}
		} else {
			return None;
		}
		chain_slots.push(ChainSlotDesc {
			insn_offset,
			target_eip: word(&mut bytes)?.wrapping_add(delta),
		});
	}
	let mut carry_fixups = Vec::new();
	for _ in 0..nh {
		let at = half(&mut bytes)?;
		if code.get(at) == Some(&0x4800_0001) {
			if at >= cold_offset {
				return None;
			}
			carry_fixups.push(at);
			continue;
		}
		let [hi, lo] = code.get_mut(at..)?.first_chunk_mut::<2>()?;
		let reg = u32::from(R_S8);
		if *hi >> 16 != (15 << 10 | reg << 5) || *lo >> 16 != (24 << 10 | reg << 5 | reg) {
			return None;
		}
		let address = match *lo as u16 {
			0 => helpers.materialize_flags,
			1 => helpers.x87,
			2 => helpers.cmpxchg64,
			3 => helpers.syscall,
			4 => helpers.div64,
			_ => return None,
		};
		*hi = (*hi & 0xffff0000) | (address >> 16);
		*lo = (*lo & 0xffff0000) | (address & 0xffff);
	}
	for _ in 0..nr {
		let insn = code.get_mut(half(&mut bytes)?)?;
		if *insn >> 26 != 15 {
			return None;
		}
		*insn = (*insn & 0xffff0000) | (insn.wrapping_add(delta >> 16) & 0xffff);
	}
	Some(CompiledBlockBuf {
		entry_eip,
		end_eip: entry_eip.checked_add(len)?,
		code,
		cold_offset,
		faults,
		chain_slots,
		dispatch,
		ic_slot,
		carry_fixups,
	})
}

#[cfg(not(all(target_arch = "powerpc", target_os = "windows")))]
pub mod encode {
	use super::MAX_CHUNK;
	use crate::aot::{
		AOT_FLAG_BLOCKS, AOT_FLAG_RELOCATABLE, AOT_FLAG_WOWPPC, AOT_MAGIC, BLOCK_VERSION,
		cfg::DiscoveredProgram,
		compile_blocks::{OfflineBlock, compile_blocks},
		lift::ShardedLiftOutput,
		pe::PeImage,
	};
	use std::fmt::Write;

	pub fn emit(pe: &PeImage, prog: &DiscoveredProgram) -> ShardedLiftOutput {
		let blocks = compile_blocks(pe, prog);
		let fp = pe.fingerprint;
		let (blob, count) = pack(&blocks, fp.image_base);
		let flags = AOT_FLAG_WOWPPC
			| AOT_FLAG_BLOCKS
			| if pe.highlow_relocs.is_empty() {
				0
			} else {
				AOT_FLAG_RELOCATABLE
			};
		let mut ir = String::with_capacity(1024 + blob.len() * 3);
		// One relocatable pointer, no imports and no native initializers.
		writeln!(
			ir,
			"@Wx86AotHeader = dllexport constant {{ [10 x i32], ptr }} {{ [10 x i32] [i32 \
			 {AOT_MAGIC}, i32 {BLOCK_VERSION}, i32 {}, i32 {}, i32 {}, i32 {}, i32 {}, i32 {}, \
			 i32 {}, i32 {flags}], ptr @blocks }}",
			fp.image_base,
			fp.size_of_image,
			fp.time_date_stamp,
			fp.entry_point_rva,
			fp.code_hash as u32,
			fp.code_hash >> 32,
			count
		)
		.unwrap();
		write!(
			ir,
			"@blocks = internal constant {{ i32, [{} x i8] }} {{ i32 {}, [{} x i8] c\"",
			blob.len(),
			blob.len(),
			blob.len()
		)
		.unwrap();
		for byte in blob {
			write!(ir, "\\{byte:02X}").unwrap();
		}
		writeln!(ir, "\" }}, align 4").unwrap();
		ShardedLiftOutput {
			modules: vec![ir],
			function_count: prog.functions.len(),
			entry_count: count,
		}
	}

	fn record(input: &OfflineBlock) -> Vec<u8> {
		let b = &input.block;
		let mut out = Vec::new();
		let len = b.end_eip - b.entry_eip;
		assert!(len < 0x2000);
		let kind = if b.ic_slot.is_some() {
			3
		} else {
			b.dispatch.map_or(0, |f| if f.is_return { 2 } else { 1 })
		};
		let has_cold = b.cold_offset < b.code.len();
		out.extend_from_slice(
			&(len as u16 | (u16::from(has_cold) << 13) | (kind << 14)).to_le_bytes(),
		);
		if let Some(fixup) = b.dispatch {
			out.extend_from_slice(&(fixup.word as u16).to_le_bytes());
		} else if let Some(ic) = b.ic_slot {
			out.extend_from_slice(&(ic.hot_word as u16).to_le_bytes());
			out.extend_from_slice(&(ic.cold_miss_word as u16).to_le_bytes());
		}
		out.extend_from_slice(
			&u16::try_from(b.code.len())
				.expect("bounded basic block")
				.to_le_bytes(),
		);
		if has_cold {
			out.extend_from_slice(
				&u16::try_from(b.cold_offset)
					.expect("bounded basic block")
					.to_le_bytes(),
			);
		}
		for n in [
			b.faults.len(),
			b.chain_slots.len(),
			input.helpers.len(),
			input.rebases.len(),
		] {
			out.extend_from_slice(&u16::try_from(n).expect("bounded basic block").to_le_bytes());
		}
		for x in &b.code {
			out.extend_from_slice(&x.to_le_bytes());
		}
		for f in &b.faults {
			out.extend_from_slice(&((f.ppc_pc / 4) as u16).to_le_bytes());
			out.extend_from_slice(&((f.x86_eip - b.entry_eip) as u16).to_le_bytes());
		}
		for s in &b.chain_slots {
			out.extend_from_slice(&(s.insn_offset as u16).to_le_bytes());
			out.extend_from_slice(&s.target_eip.to_le_bytes());
		}
		for pos in input.helpers.iter().chain(&input.rebases) {
			out.extend_from_slice(&pos.to_le_bytes());
		}
		out
	}

	fn table(items: &[(u32, Vec<u8>)]) -> Vec<u8> {
		let mut out = Vec::new();
		out.extend_from_slice(&(items.len() as u32).to_le_bytes());
		let mut pos = 4 + 8 * items.len();
		for (rva, bytes) in items {
			out.extend_from_slice(&rva.to_le_bytes());
			out.extend_from_slice(&(pos as u32).to_le_bytes());
			pos += bytes.len();
		}
		for (_, bytes) in items {
			out.extend_from_slice(bytes);
		}
		out
	}

	pub fn pack(blocks: &[OfflineBlock], base: u32) -> (Vec<u8>, usize) {
		let mut count = 0;
		let mut chunks = Vec::new();
		let mut group: Vec<(u32, Vec<u8>)> = Vec::new();
		let mut size = 4;
		for b in blocks {
			let data = record(b);
			if data.len() + 12 > MAX_CHUNK {
				continue;
			}
			count += 1;
			if size + 8 + data.len() > MAX_CHUNK {
				chunks.push((group[0].0, lz4_flex::block::compress(&table(&group))));
				group.clear();
				size = 4;
			}
			size += 8 + data.len();
			group.push((b.block.entry_eip - base, data));
		}
		if !group.is_empty() {
			chunks.push((group[0].0, lz4_flex::block::compress(&table(&group))));
		}
		(table(&chunks), count)
	}
}

#[cfg(test)]
mod tests {
	use super::{BlockHelpers, BlockTable, MAX_CHUNK, SLOTS, encode::pack, index};
	use crate::{
		aot::compile_blocks::OfflineBlock,
		jit::{
			FaultEntry,
			compile::{ChainSlotDesc, CompiledBlockBuf},
			ppc::{PpcEmitter, R_S0, R_S8},
		},
	};

	const BASE: u32 = 0x1000_0000;
	const MOVED: u32 = 0x003E_0000;
	const HELPERS: BlockHelpers = BlockHelpers {
		materialize_flags: 0x6010_5840,
		x87: 0x6010_8090,
		cmpxchg64: 0xFFFF_EC40,
		syscall: 0x6010_A000,
		div64: 0x6010_B000,
	};

	fn sample(i: usize) -> OfflineBlock {
		let mut em = PpcEmitter::new();
		let ip = BASE + i as u32 * 64;
		em.li32_fixed(R_S0, ip + 4);
		em.li32_fixed(R_S8, 0);
		em.li32_fixed(R_S8, 1);
		em.code.resize(16, 0x6000_0000);
		OfflineBlock {
			block: CompiledBlockBuf {
				dispatch: None,
				ic_slot: None,
				carry_fixups: Vec::new(),
				entry_eip: ip,
				end_eip: ip + 8,
				cold_offset: em.code.len(),
				code: em.code,
				faults: vec![FaultEntry {
					ppc_pc: 8,
					x86_eip: ip + 3,
				}],
				chain_slots: vec![ChainSlotDesc {
					insn_offset: 6,
					target_eip: ip + 64,
				}],
			},
			helpers: vec![2, 4],
			rebases: vec![0],
		}
	}

	fn lookup(table: &mut BlockTable, i: usize) -> Option<CompiledBlockBuf> {
		table.lookup(
			i as u32 * 64,
			MOVED,
			0x10_0000,
			MOVED.wrapping_sub(BASE),
			HELPERS,
		)
	}

	#[test]
	fn packed_chunks_survive_eviction_and_fix_up_code_and_metadata() {
		let records: Vec<_> = (0..7000).map(sample).collect();
		let (bytes, count) = pack(&records, BASE);
		assert_eq!(count, records.len());
		let mut table = unsafe { BlockTable::new(&bytes) }.unwrap();
		assert!(table.index.len() > SLOTS);
		for i in (0..count).chain([0, 2, count - 1]) {
			let block = lookup(&mut table, i).expect("packed hit");
			let ip = MOVED + i as u32 * 64;
			assert_eq!((block.entry_eip, block.end_eip), (ip, ip + 8));
			assert_eq!(block.faults, [FaultEntry {
				ppc_pc: 8,
				x86_eip: ip + 3
			}]);
			assert_eq!(block.chain_slots[0].target_eip, ip + 64);
			let mut expected = PpcEmitter::new();
			expected.li32_fixed(R_S0, ip + 4);
			expected.li32_fixed(R_S8, HELPERS.materialize_flags);
			expected.li32_fixed(R_S8, HELPERS.x87);
			assert_eq!(block.code[..6], expected.code);
		}
		assert!(lookup(&mut table, count).is_none());
		assert!(table.lookup(0, MOVED, 0x100, 1, HELPERS).is_none());
	}

	#[test]
	fn invalid_indices_compression_and_fixups_are_misses() {
		for bad in [&[][..], &[0xff; 12], &[1, 0, 0, 0, 0, 0, 0, 0, 4, 0, 0, 0]] {
			assert!(index(bad).is_none());
		}
		let (mut bytes, _) = pack(&[sample(0)], BASE);
		bytes.truncate(13);
		let mut table = unsafe { BlockTable::new(&bytes) }.unwrap();
		assert!(lookup(&mut table, 0).is_none());
		let mut records: Vec<_> = (0..6).map(sample).collect();
		records[0].block.faults[0].ppc_pc = 64;
		records[1].block.chain_slots[0].insn_offset = 7;
		records[2].helpers[0] = 5;
		records[3].rebases[0] = 1;
		records[4].block.code.resize(MAX_CHUNK / 4, 0);
		let (bytes, count) = pack(&records, BASE);
		assert_eq!(count, 5);
		let mut table = unsafe { BlockTable::new(&bytes) }.unwrap();
		for i in 0..5 {
			assert!(lookup(&mut table, i).is_none());
		}
		assert!(lookup(&mut table, 5).is_some());
	}

	#[test]
	fn v6_cold_offset_round_trips_and_validates_bounds() {
		let mut split = sample(0);
		split.block.code.resize(24, 0x6000_0000);
		split.block.cold_offset = 16;
		let all_hot = sample(1);
		let mut bad_zero = sample(2);
		bad_zero.block.cold_offset = 0;
		let mut bad_chain = sample(3);
		bad_chain.block.cold_offset = 12; // chain slot at 6..16 crosses cold_offset

		let (bytes, count) = pack(&[split, all_hot, bad_zero, bad_chain], BASE);
		assert_eq!(count, 4);
		let mut table = unsafe { BlockTable::new(&bytes) }.unwrap();

		let b0 = lookup(&mut table, 0).expect("split block decodes");
		assert_eq!(b0.cold_offset, 16);
		assert_eq!(b0.code.len(), 24);

		let b1 = lookup(&mut table, 1).expect("all-hot block decodes");
		assert_eq!(b1.cold_offset, b1.code.len());

		assert!(lookup(&mut table, 2).is_none());
		assert!(lookup(&mut table, 3).is_none());
	}

	#[test]
	fn v9_compact_chains_and_carry_fixups_round_trip_and_validate() {
		let mut em = PpcEmitter::new();
		let ip = BASE;
		let carry_at = em.bl_placeholder();
		em.mtlr(31);
		let slot_at = em.len();
		em.li32_fixed(5, 0);
		let to_cold = em.b_placeholder();
		let cold_offset = em.len();
		em.patch_here(to_cold);
		let rebase_at = em.len();
		em.li32_fixed(R_S0, ip + 0x100);
		em.li(4, 2);
		em.blr();
		let valid = OfflineBlock {
			block: CompiledBlockBuf {
				entry_eip: ip,
				end_eip: ip + 6,
				code: em.code.clone(),
				cold_offset,
				faults: Vec::new(),
				chain_slots: vec![ChainSlotDesc {
					insn_offset: slot_at,
					target_eip: ip + 0x100,
				}],
				dispatch: None,
				ic_slot: None,
				carry_fixups: vec![carry_at],
			},
			helpers: vec![carry_at as u16],
			rebases: vec![rebase_at as u16],
		};

		// Bad compact chain targeting inside hot code must be rejected.
		let mut bad_chain = OfflineBlock {
			block: CompiledBlockBuf {
				entry_eip: BASE + 64,
				end_eip: BASE + 70,
				code: em.code.clone(),
				cold_offset,
				faults: Vec::new(),
				chain_slots: vec![ChainSlotDesc {
					insn_offset: slot_at,
					target_eip: BASE + 0x100,
				}],
				dispatch: None,
				ic_slot: None,
				carry_fixups: vec![carry_at],
			},
			helpers: vec![carry_at as u16],
			rebases: vec![rebase_at as u16],
		};
		bad_chain.block.code[slot_at + 2] = PpcEmitter::encode_b(-8);

		// Bad carry fixup pointing into cold region must be rejected.
		let mut bad_carry = OfflineBlock {
			block: CompiledBlockBuf {
				entry_eip: BASE + 128,
				end_eip: BASE + 134,
				code: em.code,
				cold_offset,
				faults: Vec::new(),
				chain_slots: Vec::new(),
				dispatch: None,
				ic_slot: None,
				carry_fixups: Vec::new(),
			},
			helpers: vec![cold_offset as u16],
			rebases: Vec::new(),
		};
		bad_carry.block.code[cold_offset] = 0x4800_0001;

		let (bytes, count) = pack(&[valid, bad_chain, bad_carry], BASE);
		assert_eq!(count, 3);
		let mut table = unsafe { BlockTable::new(&bytes) }.unwrap();

		let ok = lookup(&mut table, 0).expect("valid v9 block decodes");
		assert_eq!(ok.carry_fixups, vec![carry_at]);
		assert_eq!(ok.chain_slots[0].insn_offset, slot_at);
		assert_eq!(ok.chain_slots[0].target_eip, MOVED + 0x100);
		assert!(lookup(&mut table, 1).is_none());
		assert!(lookup(&mut table, 2).is_none());
	}

	#[test]
	fn v9_indirect_ic_slots_round_trip_and_validate() {
		use crate::jit::compile::IcSlotDesc;

		let make_ic = |i: usize| {
			let mut rec = sample(i);
			rec.block.chain_slots.clear();
			rec.helpers.clear();
			rec.rebases.clear();
			rec.block.faults.clear();
			rec.block.code = vec![0x6000_0000; 14];
			rec.block.code[0] = 0x3C80_0000; // lis r4, 0
			rec.block.cold_offset = 7;
			rec.block.ic_slot = Some(IcSlotDesc {
				hot_word: 0,
				cold_miss_word: 7,
			});
			rec
		};
		let ic_ok = make_ic(0);
		let mut bad_oob = make_ic(1);
		bad_oob.block.ic_slot.as_mut().unwrap().hot_word = 1; // 1 + 7 > 7

		let (bytes, count) = pack(&[ic_ok, bad_oob], BASE);
		assert_eq!(count, 2);
		let mut table = unsafe { BlockTable::new(&bytes) }.unwrap();
		assert_eq!(
			lookup(&mut table, 0).expect("indr IC decodes").ic_slot,
			Some(IcSlotDesc {
				hot_word: 0,
				cold_miss_word: 7,
			})
		);
		assert!(lookup(&mut table, 1).is_none());
	}
}
