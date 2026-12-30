// SPDX-License-Identifier: GPL-2.0-only

//! Data and image views of wx86-aot's import-free PowerPC DLLs. The shared
//! PEB belongs to x86 ntdll, so the native loader cannot fix them up for us.

extern crate alloc;

use crate::aot::{AOT_FLAG_BLOCKS, AotHeader};
use alloc::vec::Vec;
use core::ops::Range;
use pelite::{
	image::{
		IMAGE_DIRECTORY_ENTRY_DELAY_IMPORT, IMAGE_DIRECTORY_ENTRY_EXPORT,
		IMAGE_DIRECTORY_ENTRY_IAT, IMAGE_DIRECTORY_ENTRY_IMPORT, IMAGE_DIRECTORY_ENTRY_TLS,
		IMAGE_FILE_DLL, IMAGE_REL_BASED_ABSOLUTE, IMAGE_REL_BASED_HIGHLOW, IMAGE_SCN_MEM_EXECUTE,
		IMAGE_SCN_MEM_READ, IMAGE_SCN_MEM_WRITE,
	},
	pe32::{Pe, PeFile, PeView, exports::GetProcAddress},
};

const IMAGE_FILE_MACHINE_POWERPC: u16 = 0x01F0;

fn view(image: &[u8]) -> Option<PeView<'_>> {
	let pe = PeView::from_bytes(image).ok()?;
	if pe.optional_header().SizeOfImage as usize != image.len() {
		return None;
	}
	check_layout(pe)?;
	Some(pe)
}

fn check_layout<'a>(pe: impl Pe<'a>) -> Option<()> {
	let opt = pe.optional_header();
	if pe.file_header().Machine != IMAGE_FILE_MACHINE_POWERPC
		|| pe.file_header().Characteristics & IMAGE_FILE_DLL == 0
		|| pe.file_header().SizeOfOptionalHeader != 224
		|| opt.AddressOfEntryPoint != 0
		|| opt.SectionAlignment != 0x1000
	{
		return None;
	}
	for index in [
		IMAGE_DIRECTORY_ENTRY_IMPORT,
		IMAGE_DIRECTORY_ENTRY_IAT,
		IMAGE_DIRECTORY_ENTRY_DELAY_IMPORT,
		IMAGE_DIRECTORY_ENTRY_TLS,
	] {
		let dir = pe.data_directory().get(index)?;
		if dir.VirtualAddress != 0 || dir.Size != 0 {
			return None;
		}
	}
	// lld emits contiguous, page-aligned sections with just .text executable.
	// Reject gaps or writable sections before reading the export directory or
	// temporarily changing protection on the data pages.
	let mut next = 0x1000;
	for sec in pe.section_headers() {
		let access = sec.Characteristics
			& (IMAGE_SCN_MEM_READ | IMAGE_SCN_MEM_WRITE | IMAGE_SCN_MEM_EXECUTE);
		let expected = if sec.name_bytes() == b".text" {
			IMAGE_SCN_MEM_READ | IMAGE_SCN_MEM_EXECUTE
		} else {
			IMAGE_SCN_MEM_READ
		};
		if access != expected || sec.VirtualAddress != next || sec.VirtualSize == 0 {
			return None;
		}
		next = next
			.checked_add(sec.VirtualSize)?
			.checked_next_multiple_of(0x1000)?;
	}
	(next == opt.SizeOfImage).then_some(())
}

pub(super) struct Relocations {
	pub(super) range: Range<usize>,
	offsets: Vec<usize>,
	delta: u32,
}

impl Relocations {
	/// Only the data pages in `range` need copy-on-write protection.
	pub(super) fn apply(&self, data: &mut [u8]) -> Option<()> {
		if data.len() != self.range.len() {
			return None;
		}
		for &offset in &self.offsets {
			let slot = data.get_mut(offset..)?.first_chunk_mut::<4>()?;
			*slot = u32::from_le_bytes(*slot)
				.wrapping_add(self.delta)
				.to_le_bytes();
		}
		Some(())
	}
}

/// Validate the entire fixup list before making any page writable. This is
/// separate from the guest's base delta passed to the generated functions.
pub(super) fn relocations(image: &[u8], base: u32) -> Option<Relocations> {
	let pe = view(image)?;
	let delta = base.wrapping_sub(pe.optional_header().ImageBase);
	let mut offsets = Vec::new();
	if delta == 0 {
		return Some(Relocations {
			range: 0..0,
			offsets,
			delta,
		});
	}

	let sections = pe.section_headers();
	let data = sections.by_name(".rdata")?.virtual_range();
	let pdata_start = data.end.checked_next_multiple_of(0x1000)?;
	let end = if let Some(pdata) = sections.by_name(".pdata") {
		if pdata.VirtualAddress != pdata_start {
			return None;
		}
		pdata.virtual_range().end
	} else {
		data.end
	};

	let relocs = pe.base_relocs().ok()?;
	let mut remaining = relocs.image().len();
	offsets.try_reserve_exact(remaining / 2).ok()?;
	for block in relocs.iter_blocks() {
		let size = block.image().SizeOfBlock as usize;
		if size & 3 != 0
			|| size != 8 + size_of_val(block.words())
			|| block.image().VirtualAddress & 0xfff != 0
		{
			return None;
		}
		remaining = remaining.checked_sub(size)?;
		for word in block.words() {
			match block.type_of(word) {
				IMAGE_REL_BASED_ABSOLUTE => continue,
				IMAGE_REL_BASED_HIGHLOW => {}
				_ => return None,
			}
			let rva = block.rva_of(word);
			let offset = rva.checked_sub(data.start)? as usize;
			let limit = if rva < pdata_start { data.end } else { end };
			if rva & 3 != 0
				|| rva.checked_add(4)? > limit
				|| offsets.last().is_some_and(|&prev| prev >= offset)
			{
				return None;
			}
			offsets.push(offset);
		}
	}
	if remaining != 0 || offsets.is_empty() {
		return None;
	}
	Some(Relocations {
		range: data.start as usize..end as usize,
		offsets,
		delta,
	})
}

/// Read the 32-bit ABI as words, even on a 64-bit test host. Never form a
/// Rust function pointer from an unchecked descriptor. The caller checks
/// the version, target flags and guest fingerprint before registration.
fn read_header<'a>(pe: impl Pe<'a>) -> Option<AotHeader> {
	let export = pe.data_directory().get(IMAGE_DIRECTORY_ENTRY_EXPORT)?;
	if export.VirtualAddress.checked_add(export.Size)? > pe.optional_header().SizeOfImage {
		return None;
	}
	let data = pe.section_headers().by_name(".rdata")?.virtual_range();
	let rva = pe.get_export("Wx86AotHeader").ok()?.symbol()?;
	if rva < data.start || rva.checked_add(44)? > data.end {
		return None;
	}
	let &[
		magic,
		version,
		image_base,
		size_of_image,
		time_date_stamp,
		entry_point_rva,
		code_hash_lo,
		code_hash_hi,
		entry_count,
		flags,
		entries,
	] = pe.derva::<[u32; 11]>(rva).ok()?;
	let header = AotHeader {
		magic,
		version,
		image_base,
		size_of_image,
		time_date_stamp,
		entry_point_rva,
		code_hash_lo,
		code_hash_hi,
		entry_count,
		flags,
		entries: entries as *const _,
	};
	(entry_count != 0).then_some(header)
}

/// A block archive is a read-only data file. Resolve its single preferred
/// VA to a file offset. Nothing in the file is ever called directly.
pub(crate) fn file_header(bytes: &[u8]) -> Option<AotHeader> {
	let pe = PeFile::from_bytes(bytes).ok()?;
	check_layout(pe)?;
	let mut header = read_header(pe)?;
	if header.flags & AOT_FLAG_BLOCKS != 0 {
		let table = (header.entries as u32).checked_sub(pe.optional_header().ImageBase)?;
		let data = pe.section_headers().by_name(".rdata")?.virtual_range();
		let len = *pe.derva::<u32>(table).ok()?;
		if len == 0 || table < data.start || table.checked_add(4)?.checked_add(len)? > data.end {
			return None;
		}
		let blob = pe.derva_slice::<u8>(table, len as usize + 4).ok()?;
		header.entries = blob.as_ptr().cast();
	}
	Some(header)
}

/// Legacy LLVM sidecars execute in place and use native descriptors.
pub(crate) fn header(image: &[u8], base: u32) -> Option<AotHeader> {
	let pe = view(image)?;
	let header = read_header(pe)?;
	let table = (header.entries as u32).checked_sub(base)?;
	let data = pe.section_headers().by_name(".rdata")?.virtual_range();
	if header.flags & AOT_FLAG_BLOCKS != 0 || table < data.start {
		return None;
	}
	let entry_count = header.entry_count;
	let size_of_image = header.size_of_image;
	let text = pe.section_headers().by_name(".text")?.virtual_range();
	if table.checked_add(entry_count.checked_mul(8)?)? > data.end {
		return None;
	}
	let mut last = None;
	for &[guest_rva, descriptor] in pe
		.derva_slice::<[u32; 2]>(table, entry_count as usize)
		.ok()?
	{
		if guest_rva >= size_of_image || last.is_some_and(|prev| prev >= guest_rva) {
			return None;
		}
		last = Some(guest_rva);
		let desc = descriptor.checked_sub(base)?;
		if desc < data.start || desc.checked_add(8)? > data.end {
			return None;
		}
		let &[code, toc] = pe.derva::<[u32; 2]>(desc).ok()?;
		// NT PPC descriptors carry the TOC address biased by 32 KiB. For
		// small sidecars, r2 itself can lie outside SizeOfImage.
		if (code | toc) & 3 != 0
			|| !text.contains(&code.checked_sub(base)?)
			|| !data.contains(&toc.checked_sub(base)?.checked_sub(0x8000)?)
		{
			return None;
		}
	}
	Some(header)
}

#[cfg(test)]
mod tests {
	use super::{header, relocations};
	use crate::aot::{AOT_FLAG_WOWPPC, AOT_MAGIC, AOT_VERSION};

	const BASE: u32 = 0x2400_0000;
	const MOVED: u32 = 0x1800_0000;

	fn put(image: &mut [u8], at: usize, words: &[u32]) {
		for (slot, word) in image[at..].as_chunks_mut::<4>().0.iter_mut().zip(words) {
			*slot = word.to_le_bytes();
		}
	}

	// Minimal SEC_IMAGE layout with two guest resume points using the same
	// PPC function and a TOC biased beyond the end of this tiny image.
	fn mapped() -> Vec<u8> {
		let mut image = vec![0; 0x5000];
		put(&mut image, 0, &[0x5A4D]);
		put(&mut image, 0x3C, &[0x80]);
		put(&mut image, 0x80, &[
			0x4550,
			0x0004_01F0,
			0,
			0,
			0,
			0x2102_00E0,
			0x10B,
		]);
		put(&mut image, 0x98 + 28, &[BASE, 0x1000, 0x200]);
		put(&mut image, 0x98 + 56, &[0x5000, 0x400]);
		put(&mut image, 0x98 + 92, &[16, 0x2100, 0x60]);
		put(&mut image, 0x98 + 96 + 5 * 8, &[0x4000, 32]);
		for (i, name) in [b".text".as_slice(), b".rdata", b".pdata", b".reloc"]
			.iter()
			.enumerate()
		{
			let sec = 0x178 + i * 40;
			image[sec..sec + name.len()].copy_from_slice(name);
			put(&mut image, sec + 8, &[0x200, (i as u32 + 1) * 0x1000]);
			put(&mut image, sec + 36, &[if i == 0 {
				0x6000_0020
			} else {
				0x4000_0040
			}]);
		}
		put(&mut image, 0x2000, &[
			AOT_MAGIC,
			AOT_VERSION,
			0x400000,
			0x3000,
			123,
			0x1000,
			4,
			5,
			2,
			AOT_FLAG_WOWPPC,
			BASE + 0x2040,
		]);
		put(&mut image, 0x2040, &[
			0x1000,
			BASE + 0x2060,
			0x1008,
			BASE + 0x2060,
		]);
		put(&mut image, 0x2060, &[BASE + 0x1000, BASE + 0xA068]);
		put(&mut image, 0x2100 + 16, &[1, 1, 1, 0x2140, 0x2144, 0x2148]);
		put(&mut image, 0x2140, &[0x2000, 0x2150]);
		image[0x2150..0x215D].copy_from_slice(b"Wx86AotHeader");
		put(&mut image, 0x3000, &[BASE + 0x1000]);
		put(&mut image, 0x4000, &[
			0x2000,
			20,
			0x3044_3028,
			0x3060_304C,
			0x3064,
			0x3000,
			12,
			0x3000,
		]);
		image
	}

	#[test]
	fn relocates_only_native_pointers() {
		let mut image = mapped();
		assert!(relocations(&image, BASE).unwrap().range.is_empty());
		assert_eq!(header(&image, BASE).unwrap().entry_count, 2);
		assert!(header(&image, MOVED).is_none());
		let plan = relocations(&image, MOVED).unwrap();
		assert_eq!(plan.range, 0x2000..0x3200);
		plan.apply(&mut image[plan.range.clone()]).unwrap();
		let hdr = header(&image, MOVED).unwrap();
		assert_eq!(hdr.entries as u32, MOVED + 0x2040);
		assert_eq!(hdr.image_base, 0x400000);
		assert_eq!(image[0x3000..0x3004], (MOVED + 0x1000).to_le_bytes());
	}

	#[test]
	fn rejects_malformed_sidecars() {
		for (at, value) in [
			(0x84, 0x0004_014C),     // x86
			(0x98 + 16, 0x1000),     // DLL entry point
			(0x98 + 96 + 8, 0x2200), // imports
			(0x2140, 0x21FC),        // truncated header
			(0x2020, u32::MAX),      // entry count overflow
			(0x2028, BASE + 0x2041), // misaligned table
			(0x2048, 0x1000),        // duplicate guest RVA
			(0x2048, 0x3000),        // beyond guest image
			(0x2044, BASE + 0x21FC), // truncated descriptor
			(0x2060, BASE + 0x2000), // non-executable code
			(0x2064, 0),             // invalid TOC
		] {
			let mut image = mapped();
			put(&mut image, at, &[value]);
			assert!(header(&image, BASE).is_none(), "offset {at:#x}");
		}
	}

	#[test]
	fn rejects_invalid_fixups_before_writing() {
		for (at, value) in [
			(0x4000, 0x1000),      // would modify executable code
			(0x4004, 0x100),       // truncated block
			(0x4008, 0x3044_A028), // unsupported DIR64
			(0x4008, 0x3028_3028), // duplicate
			(0x4008, 0x3044_3029), // misaligned
			(0x4010, 0x3FFC),      // gap before .pdata
			(0x4014, 0x5000),      // beyond image
		] {
			let mut image = mapped();
			put(&mut image, at, &[value]);
			assert!(relocations(&image, MOVED).is_none(), "offset {at:#x}");
		}
	}
}
