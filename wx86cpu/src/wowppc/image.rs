// SPDX-License-Identifier: GPL-2.0-only

//! Native image mappings. Once x86 ntdll takes over the PEB we cannot call
//! the PPC loader, whose module list, lock and heap are no longer available.

extern crate alloc;

use super::{
	CURRENT_PROCESS, FILE_EXECUTE, FILE_READ_DATA, FILE_SHARE_DELETE, FILE_SHARE_READ,
	FILE_SYNCHRONOUS_IO_NONALERT, IoStatusBlock, MemoryInfo, OBJ_CASE_INSENSITIVE,
	ObjectAttributes, SEC_IMAGE, SECTION_ALL_ACCESS, SYNCHRONIZE, UnicodeString,
	nt::{
		NtClose, NtCreateSection, NtMapViewOfSection, NtOpenFile, NtProtectVirtualMemory,
		NtQueryVirtualMemory, NtReadVirtualMemory, NtUnmapViewOfSection,
	},
	sidecar,
	utf16::utf16,
};
use crate::aot::{
	AOT_FLAG_BLOCKS, AOT_FLAG_WOWPPC, AotHeader, blocks::BlockTable, fingerprint_pe_view,
};
use alloc::vec::Vec;
use core::{
	ffi::c_void,
	mem::{MaybeUninit, size_of},
	ops::Range,
	ptr::null_mut,
};
use pelite::{
	Pod,
	image::{
		IMAGE_DOS_HEADER, IMAGE_DOS_SIGNATURE, IMAGE_NT_HEADERS_SIGNATURE, IMAGE_NT_HEADERS32,
	},
	pe32::PeView,
};

const MEMORY_BASIC_INFORMATION: u32 = 0;
const MEMORY_MAPPED_FILENAME_INFORMATION: u32 = 2;
const SEC_COMMIT: u32 = 0x0800_0000;
const PAGE_READONLY: u32 = 2;
const PAGE_EXECUTE_READ: u32 = 0x20;
const PAGE_WRITECOPY: u32 = 8;
const VIEW_UNMAP: u32 = 2;

pub(super) struct MappedImage {
	pub base: *mut c_void,
	size: usize,
}

impl Drop for MappedImage {
	fn drop(&mut self) {
		unsafe {
			NtUnmapViewOfSection(CURRENT_PROCESS, self.base);
		}
	}
}

impl MappedImage {
	pub fn into_raw(self) -> *mut c_void {
		let base = self.base;
		core::mem::forget(self);
		base
	}

	pub fn open(path: &[u16], inherit: u32) -> Result<Self, i32> {
		Self::map(path, inherit, SEC_IMAGE, PAGE_EXECUTE_READ)
	}

	fn map(path: &[u16], inherit: u32, section: u32, protect: u32) -> Result<Self, i32> {
		let mut us = UnicodeString {
			length: (path.len() * 2) as u16,
			maximum_length: (path.len() * 2) as u16,
			buffer: path.as_ptr() as *mut u16,
		};
		let mut oa = ObjectAttributes {
			length: core::mem::size_of::<ObjectAttributes>() as u32,
			root_directory: null_mut(),
			object_name: &mut us,
			attributes: OBJ_CASE_INSENSITIVE,
			security_descriptor: null_mut(),
			security_quality_of_service: null_mut(),
		};
		let mut iosb = IoStatusBlock {
			status: 0,
			information: 0,
		};
		let mut file_h: *mut c_void = null_mut();
		let st = unsafe {
			NtOpenFile(
				&mut file_h,
				FILE_READ_DATA | FILE_EXECUTE | SYNCHRONIZE,
				&mut oa,
				&mut iosb,
				FILE_SHARE_READ | FILE_SHARE_DELETE,
				FILE_SYNCHRONOUS_IO_NONALERT,
			)
		};
		if st < 0 {
			return Err(st);
		}

		let mut sec_h: *mut c_void = null_mut();
		let st = unsafe {
			NtCreateSection(
				&mut sec_h,
				SECTION_ALL_ACCESS,
				null_mut(),
				null_mut(),
				protect,
				section,
				file_h,
			)
		};
		unsafe {
			let _ = NtClose(file_h);
		}
		if st < 0 {
			return Err(st);
		}

		let mut base: *mut c_void = null_mut();
		let mut view_size: usize = 0;
		let st = unsafe {
			NtMapViewOfSection(
				sec_h,
				CURRENT_PROCESS,
				&mut base,
				0,
				0,
				null_mut(),
				&mut view_size,
				inherit,
				0,
				protect,
			)
		};
		unsafe {
			let _ = NtClose(sec_h);
		}
		if st < 0 {
			return Err(st);
		}
		Ok(Self {
			base,
			size: view_size,
		})
	}

	/// No loader callbacks, imports or entry point. Only the sidecar's
	/// constant tables need fixups when its preferred address is busy.
	fn aot_header(&mut self) -> Option<AotHeader> {
		let base = self.base as u32;
		let end = base.checked_add(self.size as u32)?;
		let mut addr = base;
		while addr < end {
			let info = query(addr)?;
			if info.allocation_base != base || !info.readable() {
				return None;
			}
			addr = info.end()?;
		}

		let bytes = self.base.cast::<u8>();
		let plan = sidecar::relocations(
			unsafe { core::slice::from_raw_parts(bytes, self.size) },
			base,
		)?;
		if !plan.range.is_empty() {
			let data = unsafe { bytes.add(plan.range.start) };
			let mut ptr = data.cast::<c_void>();
			let mut size = plan.range.len();
			let mut old = 0;
			if unsafe {
				NtProtectVirtualMemory(
					CURRENT_PROCESS,
					&mut ptr,
					&mut size,
					PAGE_WRITECOPY,
					&mut old,
				)
			} < 0
			{
				return None;
			}
			let span = unsafe { core::slice::from_raw_parts_mut(data, plan.range.len()) };
			plan.apply(span)?;
			if unsafe {
				NtProtectVirtualMemory(CURRENT_PROCESS, &mut ptr, &mut size, old, &mut old)
			} < 0
			{
				return None;
			}
		}
		sidecar::header(
			unsafe { core::slice::from_raw_parts(bytes, self.size) },
			base,
		)
	}
}

impl MemoryInfo {
	fn end(&self) -> Option<u32> {
		self.base
			.checked_add(self.region_size)
			.filter(|&end| end > self.base)
	}

	// NtQueryVirtualMemory starts at the queried page and stops at the next
	// protection change. An unmap drops the entire view, including earlier
	// pages when the syscall was given an interior address.
	fn allocation(&self) -> Option<Range<u32>> {
		let base = self.allocation_base;
		if base == 0 {
			return None;
		}
		let mut end = self.end()?;
		while let Some(next) = query(end) {
			if next.allocation_base != base {
				break;
			}
			end = next.end()?;
		}
		Some(base..end)
	}
}

fn query(addr: u32) -> Option<MemoryInfo> {
	query_process(CURRENT_PROCESS, addr)
}

fn query_process(process: *mut c_void, addr: u32) -> Option<MemoryInfo> {
	let mut info = MemoryInfo::default();
	let status = unsafe {
		NtQueryVirtualMemory(
			process,
			addr as *const c_void,
			MEMORY_BASIC_INFORMATION,
			core::ptr::from_mut(&mut info).cast(),
			size_of::<MemoryInfo>(),
			null_mut(),
		)
	};
	(status >= 0).then_some(info)
}

// NtQueryVirtualMemory describes the view at one instant. The guest can
// unmap it on another thread, and the target may be a different process.
// Have NT probe and copy the headers instead of dereferencing guest pointers.
fn read_header<T: Pod>(process: *mut c_void, addr: u32) -> Option<T> {
	let mut header = MaybeUninit::<T>::uninit();
	let mut copied = 0;
	let status = unsafe {
		NtReadVirtualMemory(
			process,
			addr as *const c_void,
			header.as_mut_ptr().cast(),
			size_of::<T>(),
			&mut copied,
		)
	};
	// Every bit pattern is valid for a Pod and the complete header was copied.
	(status >= 0 && copied == size_of::<T>()).then(|| unsafe { header.assume_init() })
}

pub(super) fn guest_map_status(process: *mut c_void, base: u32, status: i32) -> i32 {
	let Some(info) = query_process(process, base) else {
		return status;
	};
	info.guest_status(base, status, || {
		let dos = read_header::<IMAGE_DOS_HEADER>(process, base)?;
		let end = dos
			.e_lfanew
			.checked_add(size_of::<IMAGE_NT_HEADERS32>() as u32)?;
		if dos.e_magic != IMAGE_DOS_SIGNATURE || end > info.region_size {
			return None;
		}
		let pe = read_header::<IMAGE_NT_HEADERS32>(process, base.checked_add(dos.e_lfanew)?)?;
		(pe.Signature == IMAGE_NT_HEADERS_SIGNATURE)
			.then_some((pe.FileHeader.Machine, pe.OptionalHeader.ImageBase))
	})
}

pub(super) fn allocation(addr: u32) -> Option<Range<u32>> {
	query(addr)?.allocation()
}

#[repr(C)]
struct MappedName {
	name: UnicodeString,
	path: [u16; 520],
}

/// Query the actual section file name. The x86 loader may still be starting
/// up or may have opened a System32 path redirected to SysWOW32.
fn mapped_name(base: u32) -> Option<(MappedName, Range<usize>)> {
	let mut buf = MappedName {
		name: UnicodeString {
			length: 0,
			maximum_length: 0,
			buffer: null_mut(),
		},
		path: [0; 520],
	};
	let mut returned = 0;
	let status = unsafe {
		NtQueryVirtualMemory(
			CURRENT_PROCESS,
			base as *const c_void,
			MEMORY_MAPPED_FILENAME_INFORMATION,
			core::ptr::from_mut(&mut buf).cast(),
			size_of::<MappedName>(),
			&mut returned,
		)
	};
	if status < 0 || buf.name.length == 0 || buf.name.length % 2 != 0 {
		return None;
	}
	let offset = (buf.name.buffer as usize).checked_sub(buf.path.as_ptr() as usize)?;
	if offset % 2 != 0 {
		return None;
	}
	let start = offset / 2;
	let end = start + usize::from(buf.name.length) / 2;
	buf.path.get(start..end)?;
	Some((buf, start..end))
}

pub(super) fn basename(base: u32) -> Option<Vec<u16>> {
	let (buf, range) = mapped_name(base)?;
	Some(
		buf.path[range]
			.rsplit(|c| *c == b'\\' as u16)
			.next()?
			.to_vec(),
	)
}

fn open_sidecar(base: u32) -> Option<(MappedImage, AotHeader)> {
	let (mut buf, Range { start, end }) = mapped_name(base)?;
	let suffix = utf16!(".aot.dll");
	buf.path
		.get_mut(end..end + suffix.len())?
		.copy_from_slice(suffix);
	let path = &buf.path[start..end + suffix.len()];
	// SEC_IMAGE can page in an entire DLL on removable media. Compressed
	// blocks are data. Fault in just the index and chunks the process uses.
	let file = MappedImage::map(path, VIEW_UNMAP, SEC_COMMIT, PAGE_READONLY).ok()?;
	let bytes = unsafe { core::slice::from_raw_parts(file.base.cast::<u8>(), file.size) };
	let hdr = sidecar::file_header(bytes)?;
	if hdr.flags & AOT_FLAG_BLOCKS != 0 {
		return Some((file, hdr));
	}
	drop(file);
	// Revalidate after reopening: the path could resolve to a different
	// file, and the loader may have relocated the function descriptors.
	let mut image = MappedImage::open(path, VIEW_UNMAP).ok()?;
	let hdr = image.aot_header()?;
	Some((image, hdr))
}

pub(super) struct Translation {
	pub image: MappedImage,
	pub header: AotHeader,
	pub blocks: Option<BlockTable>,
}

fn load_sidecar(guest: &Range<u32>) -> Option<Translation> {
	let (image, hdr) = open_sidecar(guest.start)?;
	let size = guest.len();
	if size != hdr.size_of_image as usize || !(0x1000..=256 * 1024 * 1024).contains(&size) {
		return None;
	}

	// A guest may have discarded sections or unloaded the DLL on another
	// thread. Have NT probe and copy the mapping before parsing it. Ordinary
	// images without a sidecar never need this allocation or hash.
	let mut bytes = Vec::new();
	bytes.try_reserve_exact(size).ok()?;
	let mut copied = 0;
	let status = unsafe {
		NtReadVirtualMemory(
			CURRENT_PROCESS,
			guest.start as *const c_void,
			bytes.as_mut_ptr(),
			size,
			&mut copied,
		)
	};
	if status < 0 || copied != size {
		return None;
	}
	unsafe { bytes.set_len(copied) };
	let fp = fingerprint_pe_view(PeView::from_bytes(&bytes).ok()?)?;
	let packed = hdr.flags & AOT_FLAG_BLOCKS;
	if !fp.matches_target(&hdr, guest.start, AOT_FLAG_WOWPPC | packed) {
		return None;
	}
	let blocks = if packed != 0 {
		// sidecar::file_header checked that the length-prefixed archive lies
		// entirely inside .rdata. The registry retains the mapping.
		let ptr = hdr.entries.cast::<u32>();
		unsafe {
			let blob = core::slice::from_raw_parts(ptr.add(1).cast::<u8>(), *ptr as usize);
			Some(BlockTable::new(blob)?)
		}
	} else {
		None
	};
	Some(Translation {
		image,
		header: hdr,
		blocks,
	})
}

pub(super) struct Probe {
	pub range: Range<u32>,
	pub sidecar: Option<Translation>,
}

pub(super) fn probe(eip: u32) -> Option<Probe> {
	let info = query(eip)?;
	if info.allocation_base == 0 {
		return None;
	}
	if info.kind != SEC_IMAGE {
		return Some(Probe {
			range: info.base..info.end()?,
			sidecar: None,
		});
	}
	let range = info.allocation()?;
	let sidecar = load_sidecar(&range);
	Some(Probe { range, sidecar })
}
