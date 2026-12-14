// SPDX-License-Identifier: GPL-2.0-only
//! The record arcpart hands back to ARC: a reviewed layout for one disk.
//! Mirror of `ARCPART_REQUEST` in arcunin/source/arcpartreq.h; both sides
//! assert the same literal offsets, so a drift breaks one of the builds.
//!
//! It carries sizes, names and the previewed ranges, never write commands
//! or pointers. ARC recomputes everything and asks again before any write.

use crate::plan::{self, MAX_ENTRIES, MAX_MAC, Refused};
use core::mem::{offset_of, size_of};

pub const MAGIC: u32 = 0x5152_5041;
pub const VERSION: u32 = 4;
pub const READY: u32 = 1;
pub const PATH_MAX: usize = 64;
pub const NAME_MAX: usize = 32;
pub const VOLUME_SLOTS: usize = MAX_MAC + 1;
pub const RANGE_SLOTS: usize = MAX_ENTRIES + 1;

/// Wire values mirrored in arcpartreq.h. Keep raw firmware fields as integers.
#[repr(u32)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
	Hfs = 0,
	LinuxBootstrap = 1,
	LinuxRoot = 2,
	LinuxSwap = 3,
	OpenBsd = 4,
	MacOs9 = 5,
}

#[derive(Clone, Copy)]
pub struct PlannedVolume<'a> {
	pub name: &'a [u8],
	pub mib: u32,
	pub kind: Kind,
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct Volume {
	pub name: [u8; NAME_MAX],
	pub mib: u32,
	pub kind: u32,
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct Range {
	pub start: u64,
	pub count: u64,
}

#[repr(C)]
pub struct Request {
	pub magic: u32,
	pub version: u32,
	pub length: u32,
	pub ready: u32,
	pub path: [u8; PATH_MAX],
	pub capacity_sectors: u64,
	pub fingerprint: u32,
	/// Zero selects plain APM and a positive size for an ARC hybrid.
	pub nt_mib: u32,
	pub volume_count: u32,
	pub range_count: u32,
	pub volumes: [Volume; VOLUME_SLOTS],
	pub ranges: [Range; RANGE_SLOTS],
	pub preserve_mac: u32,
	pub reserved: u32,
}

const _: () = {
	assert!(offset_of!(Request, ready) == 0x0C);
	assert!(offset_of!(Request, path) == 0x10);
	assert!(offset_of!(Request, capacity_sectors) == 0x50);
	assert!(offset_of!(Request, fingerprint) == 0x58);
	assert!(offset_of!(Request, nt_mib) == 0x5C);
	assert!(offset_of!(Request, volume_count) == 0x60);
	assert!(offset_of!(Request, range_count) == 0x64);
	assert!(offset_of!(Request, volumes) == 0x68);
	assert!(size_of::<Volume>() == 40);
	assert!(offset_of!(Volume, kind) == 36);
	assert!(offset_of!(Request, ranges) == 0x900);
	assert!(size_of::<Range>() == 16);
	assert!(offset_of!(Request, preserve_mac) == 0xD00);
	assert!(size_of::<Request>() == 0xD08);
};

/// The disk a request is about, as arcpart saw it.
pub struct Target<'a> {
	/// ARC path without the NUL.
	pub path: &'a [u8],
	pub capacity_sectors: u64,
	pub fingerprint: u32,
}

impl Request {
	/// True when ARC prepared this buffer for a fresh launch: right header,
	/// nothing filled in yet.
	#[must_use]
	pub fn is_fresh(&self) -> bool {
		self.magic == MAGIC
			&& self.version == VERSION
			&& self.length as usize == size_of::<Self>()
			&& self.ready == 0
	}

	/// Fills in a reviewed layout and marks it ready. The header stays as ARC
	/// wrote it. Names longer than 31 bytes are cut.
	pub fn fill(
		&mut self,
		target: &Target,
		nt_mib: u32,
		volumes: &[PlannedVolume<'_>],
	) -> Result<(), Refused> {
		let mut mib = [0u32; MAX_MAC];
		if volumes.len() > MAX_MAC {
			return Err(Refused::TooManyVolumes);
		}
		volumes
			.iter()
			.zip(&mut mib)
			.for_each(|(volume, slot)| *slot = volume.mib);
		let sizes = &mib[..volumes.len()];
		let layout = if nt_mib == 0 {
			if volumes.is_empty() {
				return Err(Refused::Empty);
			}
			plan::plain(
				target.capacity_sectors,
				volumes.iter().any(|v| v.kind == Kind::MacOs9),
				sizes,
			)?
		} else {
			plan::layout(target.capacity_sectors, nt_mib, sizes)?
		};
		self.fill_unchecked(target, nt_mib, volumes, layout.as_slice());
		Ok(())
	}

	/// Writes whatever it is given, so tests can send ARC malformed requests.
	pub fn fill_unchecked(
		&mut self,
		target: &Target,
		nt_mib: u32,
		volumes: &[PlannedVolume<'_>],
		ranges: &[plan::Range],
	) {
		self.populate(target, nt_mib, volumes, ranges, false);
	}

	pub fn fill_preserving(
		&mut self,
		disk: &crate::Disk,
		path: &[u8],
		nt_mib: u32,
	) -> Result<(), Refused> {
		let layout = plan::preserve(disk, nt_mib)?;
		let target = Target {
			path,
			capacity_sectors: disk.capacity(),
			fingerprint: disk.fingerprint(),
		};
		self.populate(&target, nt_mib, &[], layout.as_slice(), true);
		Ok(())
	}

	fn populate(
		&mut self,
		target: &Target,
		nt_mib: u32,
		volumes: &[PlannedVolume<'_>],
		ranges: &[plan::Range],
		preserve: bool,
	) {
		self.preserve_mac = u32::from(preserve);
		self.reserved = 0;
		let path_len = target.path.len().min(PATH_MAX - 1);
		self.path = [0; PATH_MAX];
		self.path[..path_len].copy_from_slice(&target.path[..path_len]);
		self.capacity_sectors = target.capacity_sectors;
		self.fingerprint = target.fingerprint;
		self.nt_mib = nt_mib;
		self.volume_count = volumes.len() as u32;
		for (slot, volume) in self.volumes.iter_mut().zip(volumes) {
			let name = volume.name;
			let n = name.len().min(NAME_MAX - 1);
			slot.name = [0; NAME_MAX];
			slot.name[..n].copy_from_slice(&name[..n]);
			slot.mib = volume.mib;
			slot.kind = volume.kind as u32;
		}
		self.range_count = ranges.len() as u32;
		for (slot, r) in self.ranges.iter_mut().zip(ranges) {
			*slot = Range {
				start: r.start,
				count: r.count,
			};
		}
		// ARC reads the record only after arcpart returns, but keep the
		// promise anyway: everything else is in place before Ready
		core::sync::atomic::compiler_fence(core::sync::atomic::Ordering::SeqCst);
		// SAFETY: plain aligned field write, volatile so it is not reordered or
		// dropped
		unsafe { core::ptr::write_volatile(&raw mut self.ready, READY) };
	}
}
