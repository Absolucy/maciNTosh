// SPDX-License-Identifier: GPL-2.0-only

//! Read-only G4Pmu v1 device protocol. Group totals belong to the CPU.
//! A process records its own baseline even when another process has it open.

use super::Batch;

#[repr(C)]
#[derive(Default)]
pub(crate) struct Snapshot {
	pub version: u32,
	pub pvr: u32,
	pub status: u32,
	pub clients: u32,
	pub groups: [[u64; 7]; 4],
}

const _: () = assert!(size_of::<Snapshot>() == 240);

impl Snapshot {
	pub(super) fn append(&self, batch: &mut Batch) {
		batch.push(b"PMU1", self.pvr, self.status, self.clients);
		if self.status == 0 {
			for (group, totals) in self.groups.iter().enumerate() {
				for (field, &value) in totals.iter().enumerate() {
					batch.push(
						b"PMC ",
						(group * 8 + field) as u32,
						value as u32,
						(value >> 32) as u32,
					);
				}
			}
		}
	}
}

#[cfg(all(target_arch = "powerpc", target_os = "windows"))]
mod device {
	use super::Snapshot;
	use crate::wowppc::{
		FILE_READ_DATA, FILE_SHARE_READ, FILE_SYNCHRONOUS_IO_NONALERT, IoStatusBlock,
		OBJ_CASE_INSENSITIVE, ObjectAttributes, SYNCHRONIZE, UnicodeString,
		nt::{NtClose, NtOpenFile},
		utf16::utf16,
	};
	use core::{
		ffi::c_void,
		ptr::{null, null_mut},
		sync::atomic::{AtomicU32, Ordering},
	};

	static DEVICE: AtomicU32 = AtomicU32::new(0);

	unsafe extern "C" {
		fn NtReadFile(
			file: *mut c_void,
			event: *mut c_void,
			apc: *mut c_void,
			context: *mut c_void,
			iosb: *mut IoStatusBlock,
			buffer: *mut Snapshot,
			length: u32,
			offset: *const i64,
			key: *const u32,
		) -> i32;
	}

	pub fn close() {
		let handle = DEVICE.swap(0, Ordering::AcqRel);
		if handle != 0 {
			unsafe { NtClose(handle as *mut c_void) };
		}
	}

	fn error(status: i32) -> Snapshot {
		Snapshot {
			status: status as u32,
			..Snapshot::default()
		}
	}

	pub fn open() -> Snapshot {
		let path = utf16!(r"\Device\G4Pmu");
		let len = size_of_val(path) as u16;
		let mut name = UnicodeString {
			length: len,
			maximum_length: len,
			buffer: path.as_ptr().cast_mut(),
		};
		let mut oa = ObjectAttributes {
			length: size_of::<ObjectAttributes>() as u32,
			root_directory: null_mut(),
			object_name: &mut name,
			attributes: OBJ_CASE_INSENSITIVE,
			security_descriptor: null_mut(),
			security_quality_of_service: null_mut(),
		};
		let mut iosb = IoStatusBlock {
			status: 0,
			information: 0,
		};
		let mut handle = null_mut();
		let status = unsafe {
			NtOpenFile(
				&mut handle,
				FILE_READ_DATA | SYNCHRONIZE,
				&mut oa,
				&mut iosb,
				FILE_SHARE_READ,
				FILE_SYNCHRONOUS_IO_NONALERT,
			)
		};
		if status < 0 {
			return error(status);
		}
		DEVICE.store(handle as u32, Ordering::Release);
		read().unwrap_or_else(|| error(0xc0000008u32 as i32))
	}

	pub fn read() -> Option<Snapshot> {
		let h = DEVICE.load(Ordering::Acquire);
		if h == 0 {
			return None;
		}
		let mut result = Snapshot::default();
		let mut iosb = IoStatusBlock {
			status: 0,
			information: 0,
		};
		let bytes = size_of::<Snapshot>();
		let status = unsafe {
			NtReadFile(
				h as *mut c_void,
				null_mut(),
				null_mut(),
				null_mut(),
				&mut iosb,
				&mut result,
				bytes as u32,
				&0,
				null(),
			)
		};
		if status != 0 || iosb.information != bytes || result.version != 1 {
			close();
			return Some(error(if status < 0 {
				status
			} else {
				0xc0000059u32 as i32
			}));
		}
		if result.status != 0 {
			close();
		}
		Some(result)
	}
}

#[cfg(all(target_arch = "powerpc", target_os = "windows"))]
pub(crate) use device::{close, open, read};

#[cfg(test)]
mod tests {
	use super::{Batch, Snapshot};

	#[test]
	fn wire_totals_keep_high_words_and_unavailable_has_no_counts() {
		let mut p = Snapshot::default();
		let mut batch = Batch::default();
		p.groups[3][6] = 0x1234_5678_9abc_def0;
		p.append(&mut batch);
		assert_eq!(batch.rows.len(), 29);
		assert_eq!(batch.rows[28][1..], [30, 0x9abc_def0, 0x1234_5678]);
		p.status = 1;
		p.append(&mut batch);
		assert_eq!(batch.rows.len(), 30);
	}
}
