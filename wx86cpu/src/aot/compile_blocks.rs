// SPDX-License-Identifier: GPL-2.0-only

//! Compile PowerXP blocks with the same register and chaining ABI as the
//! running JIT. Address fixups are recorded while emitting PPC instructions,
//! so a literal that happens to look like a guest pointer stays untouched.

use crate::{
	aot::{cfg::DiscoveredProgram, pe::PeImage},
	jit::{
		JitHelpers,
		compile::{BlockTarget, CompileOutcome, CompiledBlockBuf, compile_for},
	},
};
use iced_x86::{Decoder, Instruction, OpKind};
use std::collections::BTreeSet;

pub struct OfflineBlock {
	pub block: CompiledBlockBuf,
	/// Word offsets of `lis/ori` pairs for runtime helpers.
	pub helpers: Vec<u16>,
	/// Word offsets of `lis/addis` instructions with guest VA high halves.
	pub rebases: Vec<u16>,
}

struct Fixups<'a> {
	highlow: &'a BTreeSet<u32>,
	has_short_ip: bool,
	operands: Vec<(u32, OpKind)>,
	helpers: Vec<u16>,
	rebases: Vec<u16>,
}

impl BlockTarget for Fixups<'_> {
	const WOWPPC: bool = true;
	const OFFLINE: bool = true;

	fn decoded(&mut self, decoder: &Decoder<'_>, instr: &Instruction) {
		// An operand-size override truncates the branch target to IP.
		// The code cache adds a full base delta to every chain target.
		self.has_short_ip |= instr.op0_kind() == OpKind::NearBranch16;
		let ip = instr.ip32();
		let offsets = decoder.get_constant_offsets(instr);
		if offsets.displacement_size() == 4
			&& self
				.highlow
				.contains(&ip.wrapping_add(offsets.displacement_offset() as u32))
		{
			self.operands.push((ip, OpKind::Memory));
		}
		if offsets.immediate_size() == 4
			&& instr.op_kinds().any(|kind| kind == OpKind::Immediate32)
			&& self
				.highlow
				.contains(&ip.wrapping_add(offsets.immediate_offset() as u32))
		{
			self.operands.push((ip, OpKind::Immediate32));
		}
	}

	fn relocated(&self, ip: u32, kind: OpKind) -> bool {
		self.operands.contains(&(ip, kind))
	}

	// Discard blocks too long for 16-bit word offsets before serializing.
	fn rebase(&mut self, word: usize) {
		self.rebases.push(word as u16);
	}

	fn helper(&mut self, word: usize) {
		self.helpers.push(word as u16);
	}
}

fn compile_one(pe: &PeImage, entry: u32) -> Option<OfflineBlock> {
	if !pe.is_exec_va(entry) {
		return None;
	}
	let mut fixups = Fixups {
		highlow: &pe.highlow_relocs,
		has_short_ip: false,
		operands: Vec::new(),
		helpers: Vec::new(),
		rebases: Vec::new(),
	};
	let CompileOutcome::Block(block) = compile_for(pe, entry, JitHelpers::default(), &mut fixups)
	else {
		return None;
	};
	let end = block.end_eip;
	// The fingerprint excludes the IAT and HIGHLOW bytes. Only admit a
	// block if every fixup it overlaps belongs to a decoded dword operand.
	if fixups.has_short_ip
		|| end <= entry
		|| block.code.len() > u16::MAX as usize
		|| !pe.exec_ranges.iter().any(|&(s, e)| s <= entry && end <= e)
		|| pe.iat_ranges.iter().any(|&(s, e)| s < end && entry < e)
		|| pe
			.highlow_relocs
			.range(entry.saturating_sub(3)..end)
			.count()
			!= fixups.operands.len()
	{
		return None;
	}
	Some(OfflineBlock {
		block,
		helpers: fixups.helpers,
		rebases: fixups.rebases,
	})
}

#[must_use]
pub fn compile_blocks(pe: &PeImage, prog: &DiscoveredProgram) -> Vec<OfflineBlock> {
	let mut starts: BTreeSet<u32> = prog
		.functions
		.values()
		.flat_map(|f| f.blocks.keys().copied())
		.collect();
	let mut result = Vec::with_capacity(starts.len());
	while let Some(entry) = starts.pop_first() {
		let Some(compiled) = compile_one(pe, entry) else {
			continue;
		};
		// The JIT also splits straight-line code at a guest page boundary
		// or its instruction cap. The fallthrough is always after this key.
		let block = &compiled.block;
		if block
			.chain_slots
			.iter()
			.any(|slot| slot.target_eip == block.end_eip)
		{
			starts.insert(block.end_eip);
		}
		result.push(compiled);
	}
	result
}

#[cfg(test)]
mod tests {
	use super::{compile_blocks, compile_one};
	use crate::{
		aot::{
			PeFingerprint,
			blocks::{BlockHelpers, BlockTable, encode::pack},
			cfg::{discover_block_program, discover_program},
			pe::PeImage,
		},
		jit::{
			JitHelpers,
			compile::{CompileOutcome, Live, compile_for},
		},
	};
	use std::collections::BTreeSet;

	const BASE: u32 = 0x1500_0000;
	const ENTRY: u32 = BASE + 0x1000;

	fn image(code: &[u8]) -> PeImage {
		let mut image = vec![0; 0x10000];
		image[0x1000..0x1000 + code.len()].copy_from_slice(code);
		PeImage {
			image_base: BASE,
			size_of_image: image.len() as u32,
			entry_point: Some(ENTRY),
			exec_ranges: vec![(ENTRY, ENTRY + code.len() as u32)],
			iat_ranges: Vec::new(),
			exports: Vec::new(),
			tls_callbacks: Vec::new(),
			reloc_code_targets: Vec::new(),
			highlow_relocs: BTreeSet::new(),
			rdata_code_targets: Vec::new(),
			fingerprint: PeFingerprint {
				image_base: BASE,
				size_of_image: image.len() as u32,
				time_date_stamp: 0,
				entry_point_rva: 0x1000,
				code_hash: 0,
			},
			image,
		}
	}

	#[test]
	fn rebased_blocks_match_live_xp_codegen() {
		const MOVED: u32 = 0x0200_0000;
		const DELTA: u32 = MOVED.wrapping_sub(BASE);
		const HELPER: u32 = 0x6010_5818;
		let mut pe = image(&[
			0xB8, 0x34, 0xA2, 0, 0x15, // mov eax, literal (same value as next pointer)
			0xB9, 0x34, 0xA2, 0, 0x15, // mov ecx, offset
			0xC7, 0x82, 0x34, 0xA2, 0, 0x15, 0x34, 0xA2, 0, 0x15, // mov [edx + disp32], imm32
			0x9C, 0x5A, // pushfd / pop edx (materialize flags)
			0xE8, 7, 0, 0, 0, // call helper
			0xFF, 0x15, 0x88, 0x30, 0, 0x15, // call [iat]
			0xC3, // ret
			0xA1, 4, 0, 0xFE, 0x7F, // mov eax, [7FFE0004] (XP shared data)
			0xC3, // ret
		]);
		pe.highlow_relocs = [6, 12, 16, 29].map(|offset| ENTRY + offset).into();
		let mut blocks = compile_blocks(&pe, &discover_program(&pe, false));
		assert_eq!(blocks.len(), 4);
		assert!(!blocks[0].helpers.is_empty());
		assert!(!blocks[0].block.chain_slots.is_empty());

		// Independently rebase the x86 image as the guest loader does.
		for &va in &pe.highlow_relocs {
			let slot = pe.image[(va - BASE) as usize..]
				.first_chunk_mut::<4>()
				.unwrap();
			*slot = u32::from_le_bytes(*slot).wrapping_add(DELTA).to_le_bytes();
		}
		pe.image_base = MOVED;
		for compiled in &mut blocks {
			let block = &mut compiled.block;
			for &word in &compiled.rebases {
				let insn = &mut block.code[usize::from(word)];
				assert_eq!(*insn >> 26, 15);
				*insn = (*insn & !0xFFFF)
					| u32::from((*insn as u16).wrapping_add((DELTA >> 16) as u16));
			}
			for &word in &compiled.helpers {
				if block.code[usize::from(word)] == 0x4800_0001 {
					continue;
				}
				block.code[usize::from(word)] |= HELPER >> 16;
				block.code[usize::from(word) + 1] |= HELPER & 0xFFFF;
			}
			let CompileOutcome::Block(live) = compile_for(
				&pe,
				block.entry_eip.wrapping_add(DELTA),
				JitHelpers {
					materialize_flags_code: HELPER,
					x87_code: HELPER,
					cmpxchg64_code: HELPER,
					syscall_code: HELPER,
					div64_code: HELPER,
				},
				&mut Live::<true>,
			) else {
				panic!("expected a live block");
			};
			assert_eq!(block.end_eip.wrapping_add(DELTA), live.end_eip);
			assert_eq!(block.code, live.code);
			assert_eq!(block.faults.len(), live.faults.len());
			for (a, b) in block.faults.iter().zip(live.faults) {
				assert_eq!(a.ppc_pc, b.ppc_pc);
				assert_eq!(a.x86_eip.wrapping_add(DELTA), b.x86_eip);
			}
			assert_eq!(block.chain_slots.len(), live.chain_slots.len());
			for (a, b) in block.chain_slots.iter().zip(live.chain_slots) {
				assert_eq!(a.insn_offset, b.insn_offset);
				assert_eq!(a.target_eip.wrapping_add(DELTA), b.target_eip);
			}
		}
	}

	#[test]
	fn relocated_x87_faults_operands_and_fip_match_live_codegen() {
		const MOVED: u32 = 0x0300_0000;
		let mut pe = image(&[
			0xd9, 0x05, 0x04, 0xa2, 0, 0x15, // fld dword [0x1500a204]
			0xd8, 0x0d, 0x08, 0xa2, 0, 0x15, // fmul dword [0x1500a208]
			0xd9, 0xfa, // fsqrt
			0xdd, 0x1d, 0x0c, 0xa2, 0, 0x15, // fstp qword [0x1500a20c]
			0xd9, 0x05, 0x04, 0xa2, 0, 0x15, // fld dword [0x1500a204]
			0xd8, 0x1d, 0x08, 0xa2, 0, 0x15, // fcomp dword [0x1500a208]
			0xdf, 0xe0, // fnstsw ax
			0xdb, 0x05, 0x04, 0xa2, 0, 0x15, // fild dword [0x1500a204]
			0xd9, 0x1d, 0x08, 0xa2, 0, 0x15, // fstp dword [0x1500a208]
			0xcc,
		]);
		pe.highlow_relocs = [2, 8, 16, 22, 28, 36, 42].map(|at| ENTRY + at).into();
		let blocks = compile_blocks(&pe, &discover_block_program(&pe, false));
		let (blob, count) = pack(&blocks, BASE);
		assert_eq!(count, 1);
		let helpers = BlockHelpers {
			materialize_flags: 0x60101234,
			x87: 0x60105678,
			cmpxchg64: 0xFFFFEC40,
			syscall: 0x60109ABC,
			div64: 0x6010DEF0,
		};
		let mut table = unsafe { BlockTable::new(&blob) }.unwrap();
		let rva = ENTRY - BASE;
		let packed = table
			.lookup(
				rva,
				MOVED,
				pe.size_of_image,
				MOVED.wrapping_sub(BASE),
				helpers,
			)
			.unwrap();

		pe.image_base = MOVED;
		for &va in &pe.highlow_relocs {
			pe.image[(va - BASE + 3) as usize] = (MOVED >> 24) as u8;
		}
		let CompileOutcome::Block(live) = compile_for(
			&pe,
			MOVED + rva,
			JitHelpers {
				materialize_flags_code: helpers.materialize_flags,
				x87_code: helpers.x87,
				cmpxchg64_code: helpers.cmpxchg64,
				syscall_code: helpers.syscall,
				div64_code: helpers.div64,
			},
			&mut Live::<true>,
		) else {
			panic!("expected live block")
		};
		assert_eq!(packed.end_eip, MOVED + rva + 46);
		assert_eq!(packed.code, live.code);
		assert_eq!(packed.faults, live.faults);
	}

	#[test]
	fn shared_dispatch_fixups_survive_packing_and_rebasing() {
		let helpers = BlockHelpers {
			materialize_flags: 0,
			x87: 0,
			cmpxchg64: 0,
			syscall: 0x6010_A000,
			div64: 0,
		};
		// RET and fast XP syscall stubs use a direct shared RETN dispatch fixup.
		let syscall_stub = [
			0xb8, 0xb7, 0x00, 0x00, 0x00, // mov eax, 0xb7 (NtQueryPerformanceCounter)
			0xba, 0x00, 0x03, 0xfe, 0x7f, // mov edx, 0x7FFE0300
			0xff, 0xd2, // call edx
			0xc2, 0x08, 0x00, // ret 8
		];
		for bytes in [&[0xc3][..], &[0xc2, 8, 0][..], &syscall_stub[..]] {
			let block = compile_one(&image(bytes), ENTRY).unwrap();
			let expected = block.block.dispatch.unwrap();
			assert!(expected.is_return);
			assert!(block.block.ic_slot.is_none());
			let (bytes, _) = pack(&[block], BASE);
			let mut table = unsafe { BlockTable::new(&bytes) }.unwrap();
			let moved = BASE + 0x10000;
			let packed = table
				.lookup(ENTRY - BASE, moved, 0x10000, moved - BASE, helpers)
				.unwrap();
			assert_eq!(packed.dispatch, Some(expected));
			assert_eq!(packed.code[expected.word], 0x6000_0000);
		}

		// All indirect CALL/JMP exits encode an inline monomorphic IC slot
		// (header kind 3).
		for bytes in [
			&[0xff, 0xe0][..],
			&[0xff, 0x10][..],
			&[0xff, 0x24, 0x95, 0x88, 0x30, 0, 0x15][..],
			&[0xff, 0x15, 0x88, 0x30, 0, 0x15][..],
			&[0xff, 0x25, 0x88, 0x30, 0, 0x15][..],
		] {
			let block = compile_one(&image(bytes), ENTRY).unwrap();
			let expected = block.block.ic_slot.unwrap();
			assert!(block.block.dispatch.is_none());
			let (bytes, _) = pack(&[block], BASE);
			let mut table = unsafe { BlockTable::new(&bytes) }.unwrap();
			let moved = BASE + 0x10000;
			let packed = table
				.lookup(ENTRY - BASE, moved, 0x10000, moved - BASE, helpers)
				.unwrap();
			assert_eq!(packed.ic_slot, Some(expected));
			assert!(packed.dispatch.is_none());
		}
	}

	#[test]
	fn skips_non_code_unsupported_instructions_and_unrecognized_relocations() {
		let mut pe = image(&[0xB8, 1, 2, 3, 4, 0xC3]);
		assert!(compile_one(&pe, ENTRY).is_some());
		pe.iat_ranges.push((ENTRY + 2, ENTRY + 4));
		assert!(compile_one(&pe, ENTRY).is_none());
		pe.iat_ranges.clear();
		pe.highlow_relocs.insert(ENTRY + 2);
		assert!(compile_one(&pe, ENTRY).is_none());
		pe.highlow_relocs.clear();
		pe.exec_ranges[0].1 -= 1;
		assert!(compile_one(&pe, ENTRY).is_none());
		assert!(compile_one(&image(&[0xD9, 0xE8, 0xC3]), ENTRY).is_some()); // fld1
		assert!(compile_one(&image(&[0xDD, 0x30]), ENTRY).is_none()); // fnsave
		assert!(compile_one(&image(&[0x66, 0x72, 0x65]), ENTRY).is_none()); // jb rel16
		assert!(compile_one(&image(&[0xA1, 0, 3, 0xFE, 0x7F]), ENTRY).is_none()); // x86 syscall gate
	}

	#[test]
	fn list_walk_covers_its_tail_and_rejects_unhandled_relocations() {
		let mut pe = image(&[
			0x39, 0x30, // cmp [eax],esi
			0x74, 10, // je done
			0x8b, 0x80, 0x8c, 0, 0, 0, // mov eax,[eax+8ch]
			0x85, 0xc0, // test eax,eax
			0x75, 0xf2, // jne walk
			0xc3,
		]);
		let compiled = compile_one(&pe, ENTRY).unwrap();
		assert_eq!(compiled.block.end_eip, ENTRY + 14);
		assert_eq!(compiled.block.chain_slots.len(), 1);
		assert_eq!(compiled.block.chain_slots[0].target_eip, ENTRY + 14);
		assert_eq!(compiled.rebases.len(), 2); // chain destination and budget retry
		pe.highlow_relocs.insert(ENTRY + 6);
		assert!(compile_one(&pe, ENTRY).is_none());
		// The ordinary entry into the second block can still rebase the MOV.
		assert!(compile_one(&pe, ENTRY + 4).is_some());
	}

	#[test]
	fn splits_straight_line_code_at_the_jit_limit() {
		let mut code = vec![0x90; 130];
		code.push(0xC3);
		let pe = image(&code);
		let blocks = compile_blocks(&pe, &discover_program(&pe, false));
		assert_eq!(
			blocks.iter().map(|b| b.block.entry_eip).collect::<Vec<_>>(),
			[ENTRY, ENTRY + 64, ENTRY + 128]
		);
	}
}
