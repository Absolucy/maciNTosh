// SPDX-License-Identifier: GPL-2.0-only

use crate::{
	aot::{PeFingerprint, collect_iat_rva_ranges, fingerprint_pe_view},
	cpu::Memory,
};
use pelite::{
	image::{
		IMAGE_FILE_MACHINE_I386, IMAGE_REL_BASED_HIGHLOW, IMAGE_SCN_MEM_EXECUTE,
		IMAGE_SCN_MEM_WRITE,
	},
	pe32::{Pe, PeFile, PeView, exports::Export},
};
use std::{collections::BTreeSet, string::String, vec::Vec};

#[derive(Debug)]
pub struct PeImage {
	pub image_base: u32,
	pub size_of_image: u32,
	pub entry_point: Option<u32>,
	pub exec_ranges: Vec<(u32, u32)>,
	pub iat_ranges: Vec<(u32, u32)>,
	pub exports: Vec<u32>,
	pub tls_callbacks: Vec<u32>,
	pub reloc_code_targets: Vec<u32>,
	/// Exact preferred VAs of every `IMAGE_REL_BASED_HIGHLOW` 32-bit slot in
	/// the PE, used to emit `+ %delta` for rebased DLLs.
	pub highlow_relocs: BTreeSet<u32>,
	/// Candidate function pointers scanned from `.rdata` on stripped EXEs
	/// without `.reloc` (catches MFC vtables and `_initterm` tables).
	pub rdata_code_targets: Vec<u32>,
	pub fingerprint: PeFingerprint,
	pub image: Vec<u8>,
}

impl PeImage {
	/// Parses an on-disk 32-bit x86 PE (`.exe` or `.dll`) using `pelite` and
	/// maps its sections into a virtual image at its preferred `ImageBase`.
	pub fn parse(raw: &[u8]) -> Result<Self, String> {
		let file = PeFile::from_bytes(raw).map_err(|e| format!("invalid PE32 image: {e}"))?;
		let machine = file.file_header().Machine;
		if machine != IMAGE_FILE_MACHINE_I386 {
			return Err(format!("expected i386 PE (0x014C), got 0x{machine:04X}"));
		}

		let opt = file.optional_header();
		let image_base = opt.ImageBase;
		let size_of_image = opt.SizeOfImage;
		if !(0x1000..=256 * 1024 * 1024).contains(&size_of_image) {
			return Err(format!("invalid SizeOfImage: 0x{size_of_image:X}"));
		}

		// Map headers + sections into a virtual image buffer (`pelite`'s
		// `to_view` requires `VirtualSize == SizeOfRawData`, so we copy
		// `min(SizeOfRawData, remaining)` ourselves).
		let mut image = vec![0u8; size_of_image as usize];
		let hdr_len = (opt.SizeOfHeaders as usize).min(raw.len()).min(image.len());
		image[..hdr_len].copy_from_slice(&raw[..hdr_len]);

		let mut exec_ranges = Vec::new();
		for sec in file.section_headers() {
			let raw_start = sec.PointerToRawData as usize;
			let dst_start = sec.VirtualAddress as usize;
			let copy_len = (sec.SizeOfRawData as usize)
				.min(raw.len().saturating_sub(raw_start))
				.min(image.len().saturating_sub(dst_start));
			if copy_len > 0 {
				image[dst_start..dst_start + copy_len]
					.copy_from_slice(&raw[raw_start..raw_start + copy_len]);
			}
			if (sec.Characteristics & IMAGE_SCN_MEM_EXECUTE) != 0 {
				let span = if sec.VirtualSize != 0 {
					sec.VirtualSize
				} else {
					sec.SizeOfRawData
				};
				// A loader can populate executable zero-fill after the
				// fingerprint check (e.g. the UPX0 section in FMOD Ex).
				// Only translate bytes actually present in the file. The
				// live JIT sees the code once the module has unpacked it.
				let end_rva = sec.VirtualAddress.saturating_add(span.min(copy_len as u32));
				if sec.VirtualAddress < end_rva {
					exec_ranges.push((
						image_base.wrapping_add(sec.VirtualAddress),
						image_base.wrapping_add(end_rva),
					));
				}
			}
		}

		let view =
			PeView::from_bytes(&image).map_err(|e| format!("mapped PE32 view invalid: {e}"))?;

		let iat_ranges: Vec<(u32, u32)> = collect_iat_rva_ranges(view)
			.into_iter()
			.map(|(s, e)| (image_base.wrapping_add(s), image_base.wrapping_add(e)))
			.collect();

		let is_exec = |va: u32| -> bool {
			exec_ranges.iter().any(|&(s, e)| va >= s && va < e)
				&& !iat_ranges.iter().any(|&(s, e)| va >= s && va < e)
		};

		let entry_point = if opt.AddressOfEntryPoint != 0 {
			let va = image_base.wrapping_add(opt.AddressOfEntryPoint);
			is_exec(va).then_some(va)
		} else {
			None
		};

		let mut exports = Vec::new();
		if let Ok(exp) = view.exports()
			&& let Ok(by) = exp.by()
		{
			for res in by.iter() {
				if let Ok(Export::Symbol(&rva)) = res {
					let va = image_base.wrapping_add(rva);
					if is_exec(va) {
						exports.push(va);
					}
				}
			}
		}

		let mut tls_callbacks = Vec::new();
		if let Ok(tls) = view.tls()
			&& let Ok(cbs) = tls.callbacks()
		{
			for &va in cbs {
				if is_exec(va) {
					tls_callbacks.push(va);
				}
			}
		}

		let mut reloc_code_targets = Vec::new();
		let mut highlow_relocs = BTreeSet::new();
		if let Ok(relocs) = view.base_relocs() {
			relocs.for_each(|rva, ty| {
				if ty == IMAGE_REL_BASED_HIGHLOW {
					highlow_relocs.insert(image_base.wrapping_add(rva));
					if let Ok(&val) = view.derva::<u32>(rva)
						&& is_exec(val)
					{
						reloc_code_targets.push(val);
					}
				}
			});
		}

		// For stripped EXEs without `.reloc`, scan 4-byte-aligned read-only
		// data (`.rdata`, where VC6/MFC places vtables and `_initterm` tables)
		// for candidate pointers into `.text` starting with a typical prologue.
		let mut rdata_code_targets = Vec::new();
		if highlow_relocs.is_empty() {
			for sec in file.section_headers() {
				if (sec.Characteristics & (IMAGE_SCN_MEM_EXECUTE | IMAGE_SCN_MEM_WRITE)) != 0 {
					continue;
				}
				let span = if sec.VirtualSize != 0 {
					sec.VirtualSize
				} else {
					sec.SizeOfRawData
				};
				let start = sec.VirtualAddress as usize;
				let end = (sec.VirtualAddress.saturating_add(span).min(size_of_image)) as usize;
				let mut off = (start + 3) & !3;
				while off + 4 <= end {
					let val = u32::from_le_bytes([
						image[off],
						image[off + 1],
						image[off + 2],
						image[off + 3],
					]);
					if is_exec(val) {
						let target_off = (val - image_base) as usize;
						if let Some(p) = image.get(target_off..target_off + 3)
							&& looks_like_prologue(p)
						{
							rdata_code_targets.push(val);
						}
					}
					off += 4;
				}
			}
		}

		let fingerprint = fingerprint_pe_view(view)
			.ok_or_else(|| String::from("failed to compute PE fingerprint"))?;

		Ok(Self {
			image_base,
			size_of_image,
			entry_point,
			exec_ranges,
			iat_ranges,
			exports,
			tls_callbacks,
			reloc_code_targets,
			highlow_relocs,
			rdata_code_targets,
			fingerprint,
			image,
		})
	}

	#[inline]
	#[must_use]
	pub fn is_exec_va(&self, va: u32) -> bool {
		self.exec_ranges.iter().any(|&(s, e)| va >= s && va < e)
			&& !self.iat_ranges.iter().any(|&(s, e)| va >= s && va < e)
	}

	#[inline]
	#[must_use]
	pub fn is_in_image(&self, va: u32) -> bool {
		va >= self.image_base && (va - self.image_base) < self.size_of_image
	}

	#[inline]
	#[must_use]
	pub fn read_va_slice(&self, va: u32, max_len: usize) -> &[u8] {
		if !self.is_in_image(va) {
			return &[];
		}
		let off = (va - self.image_base) as usize;
		let end = (off + max_len).min(self.image.len());
		&self.image[off..end]
	}

	#[inline]
	#[must_use]
	pub fn read_va_u32(&self, va: u32) -> Option<u32> {
		if !self.is_in_image(va) {
			return None;
		}
		let off = (va - self.image_base) as usize;
		let b = self.image.get(off..off + 4)?;
		Some(u32::from_le_bytes([b[0], b[1], b[2], b[3]]))
	}
}

impl Memory for PeImage {
	fn read_u8(&self, addr: u32) -> u8 {
		if self.is_in_image(addr) {
			self.image[(addr - self.image_base) as usize]
		} else {
			0
		}
	}

	fn read_u16(&self, addr: u32) -> u16 {
		if self.is_in_image(addr) {
			let off = (addr - self.image_base) as usize;
			self.image
				.get(off..off + 2)
				.map_or(0, |b| u16::from_le_bytes([b[0], b[1]]))
		} else {
			0
		}
	}

	fn read_u32(&self, addr: u32) -> u32 {
		self.read_va_u32(addr).unwrap_or(0)
	}

	fn write_u8(&mut self, _addr: u32, _val: u8) {}
	fn write_u16(&mut self, _addr: u32, _val: u16) {}
	fn write_u32(&mut self, _addr: u32, _val: u32) {}
}

/// Conservative check for common x86 function prologues (`push ebp; mov
/// ebp,esp`, `sub esp, imm`, `push ebx/esi/edi/ecx`, `mov eax, fs:[0]`, `mov
/// eax, [esp+...]`) used when scanning `.rdata` vtables on stripped EXEs.
#[inline]
fn looks_like_prologue(p: &[u8]) -> bool {
	matches!(
		p,
		[0x55, 0x8B, 0xEC]
			| [0x55, 0x89, 0xE5]
			| [0x83, 0xEC, _]
			| [0x81, 0xEC, _]
			| [0x6A, _, 0x68]
			| [0x64, 0xA1, 0x00]
			| [
				0x53 | 0x56 | 0x57 | 0x51,
				0x8B | 0x53 | 0x55 | 0x56 | 0x57 | 0x83 | 0x33,
				_
			]
			| [0x8B, 0x44 | 0x4C | 0x54 | 0x41 | 0x01, _]
	)
}
