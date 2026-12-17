// SPDX-License-Identifier: GPL-2.0-only
//! Dynamic mount device objects (`\Device\Smb2Fs_Z` + `\DosDevices\Z:`).

use crate::nt_helpers::device_extension;
use alloc::{format, vec::Vec};
use core::{mem::size_of, ptr};
use nt4_drv::{
	NtUnicodeString, SpinLock,
	sys::{
		DEVICE_OBJECT, DO_BUFFERED_IO, DO_DEVICE_INITIALIZING, DRIVER_OBJECT,
		FILE_DEVICE_NETWORK_FILE_SYSTEM, FILE_REMOTE_DEVICE, IoCreateDevice, IoCreateSymbolicLink,
		IoDeleteDevice, IoDeleteSymbolicLink, NT_SUCCESS, NTSTATUS, OFF_DEVICE_FLAGS,
		OFF_DEVICE_SECTOR_SIZE, OFF_DEVICE_STACK_SIZE, STATUS_INVALID_PARAMETER,
		STATUS_NO_SUCH_DEVICE, STATUS_OBJECT_NAME_COLLISION,
	},
};
use smb2_ipc::MountRequest;

pub const DEV_KIND_CONTROL: u32 = 0x534D_4243; // 'SMBC'
pub const DEV_KIND_MOUNT: u32 = 0x534D_424D; // 'SMBM'

#[repr(C)]
pub struct DevExt {
	pub kind: u32,
	pub mount_id: u32,
	pub drive_letter: u8,
	pub _pad: u8,
	pub volume_label_len: u16,
	pub volume_label: [u16; 64],
}

struct MountEntry {
	mount_id: u32,
	drive_letter: u8,
	device: *mut DEVICE_OBJECT,
	dos_link: NtUnicodeString,
}

unsafe impl Send for MountEntry {}

pub struct MountTable {
	driver: *mut DRIVER_OBJECT,
	inner: SpinLock<(u32, Vec<MountEntry>)>,
}

unsafe impl Send for MountTable {}
unsafe impl Sync for MountTable {}

impl MountTable {
	#[must_use]
	pub fn new(driver: *mut DRIVER_OBJECT) -> Self {
		Self {
			driver,
			inner: SpinLock::new((1, Vec::new())),
		}
	}

	pub fn mount(&self, req: &MountRequest) -> Result<u32, NTSTATUS> {
		let letter = req.drive_letter.to_ascii_uppercase();
		if !letter.is_ascii_uppercase() {
			return Err(STATUS_INVALID_PARAMETER);
		}
		let mount_id = {
			let mut guard = self.inner.lock();
			if guard.1.iter().any(|m| m.drive_letter == letter) {
				return Err(STATUS_OBJECT_NAME_COLLISION);
			}
			let id = guard.0;
			guard.0 += 1;
			id
		};

		let dev_name = NtUnicodeString::from_str(&format!("\\Device\\Smb2Fs_{}", letter as char));
		let dos_link = NtUnicodeString::from_str(&format!("\\DosDevices\\{}:", letter as char));

		let mut dev: *mut DEVICE_OBJECT = ptr::null_mut();
		let dev_raw = dev_name.as_raw();
		let dos_raw = dos_link.as_raw();
		let status = unsafe {
			IoCreateDevice(
				self.driver,
				size_of::<DevExt>() as u32,
				&dev_raw,
				FILE_DEVICE_NETWORK_FILE_SYSTEM,
				FILE_REMOTE_DEVICE,
				0,
				&mut dev,
			)
		};
		if !NT_SUCCESS(status) {
			return Err(status);
		}

		unsafe {
			let ext = &mut *device_extension::<DevExt>(dev);
			ext.kind = DEV_KIND_MOUNT;
			ext.mount_id = mount_id;
			ext.drive_letter = letter;
			let label_len = (req.volume_label_len as usize).min(64);
			ext.volume_label_len = label_len as u16;
			ext.volume_label[..label_len].copy_from_slice(&req.volume_label[..label_len]);

			let base = dev.cast::<u8>();
			let flags = base.add(OFF_DEVICE_FLAGS).cast::<u32>();
			*flags = (*flags | DO_BUFFERED_IO) & !DO_DEVICE_INITIALIZING;
			*base.add(OFF_DEVICE_STACK_SIZE) = 1;
			*base.add(OFF_DEVICE_SECTOR_SIZE).cast::<u16>() = 512;

			let link_status = IoCreateSymbolicLink(&dos_raw, &dev_raw);
			if !NT_SUCCESS(link_status) {
				IoDeleteDevice(dev);
				return Err(link_status);
			}
		}

		self.inner.lock().1.push(MountEntry {
			mount_id,
			drive_letter: letter,
			device: dev,
			dos_link,
		});
		Ok(mount_id)
	}

	pub fn unmount(&self, mount_id: u32) -> Result<(), NTSTATUS> {
		let entry = {
			let mut guard = self.inner.lock();
			let pos = guard
				.1
				.iter()
				.position(|m| m.mount_id == mount_id)
				.ok_or(STATUS_NO_SUCH_DEVICE)?;
			guard.1.remove(pos)
		};
		unsafe {
			let raw = entry.dos_link.as_raw();
			IoDeleteSymbolicLink(&raw);
			IoDeleteDevice(entry.device);
		}
		Ok(())
	}

	pub fn unmount_all(&self) {
		let all: Vec<MountEntry> = {
			let mut guard = self.inner.lock();
			core::mem::take(&mut guard.1)
		};
		for entry in all {
			unsafe {
				let raw = entry.dos_link.as_raw();
				IoDeleteSymbolicLink(&raw);
				IoDeleteDevice(entry.device);
			}
		}
	}
}
