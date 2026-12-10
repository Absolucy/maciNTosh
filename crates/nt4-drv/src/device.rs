// SPDX-License-Identifier: GPL-2.0-only
use crate::{
	status::{Result, Status},
	string::NtUnicodeString,
};
use core::ptr;
use nt4_ddk_sys::{
	DEVICE_OBJECT, DEVICE_TYPE, DO_BUFFERED_IO, DRIVER_OBJECT, IoCreateDevice,
	IoCreateSymbolicLink, IoDeleteDevice, IoDeleteSymbolicLink, OFF_DEVICE_FLAGS,
};

/// RAII wrapper owning an NT `DEVICE_OBJECT` and optional `\DosDevices\...`
/// symbolic link.
pub struct Device {
	raw: *mut DEVICE_OBJECT,
	symlink: Option<NtUnicodeString>,
}

unsafe impl Send for Device {}
unsafe impl Sync for Device {}

impl Device {
	/// Creates a named `DEVICE_OBJECT` (and optional DosDevices symlink).
	///
	/// # Safety
	/// `driver_object` must be the valid `PDRIVER_OBJECT` passed to
	/// `DriverEntry`.
	pub unsafe fn create(
		driver_object: *mut DRIVER_OBJECT,
		device_name: &str,
		dos_symlink: Option<&str>,
		device_type: DEVICE_TYPE,
		buffered_io: bool,
	) -> Result<Self> {
		let dev_ustr = NtUnicodeString::from_str(device_name);
		let dev_raw = dev_ustr.as_raw();
		let mut raw: *mut DEVICE_OBJECT = ptr::null_mut();

		let st = unsafe { IoCreateDevice(driver_object, 0, &dev_raw, device_type, 0, 0, &mut raw) };
		Status::from_raw(st).check()?;

		if buffered_io {
			unsafe {
				let flags = raw.cast::<u8>().add(OFF_DEVICE_FLAGS).cast::<u32>();
				*flags |= DO_BUFFERED_IO;
			}
		}

		let symlink = match dos_symlink {
			Some(link_name) => {
				let sym_ustr = NtUnicodeString::from_str(link_name);
				let sym_raw = sym_ustr.as_raw();
				let sym_st = unsafe { IoCreateSymbolicLink(&sym_raw, &dev_raw) };
				if let Err(err) = Status::from_raw(sym_st).check() {
					unsafe { IoDeleteDevice(raw) };
					return Err(err);
				}
				Some(sym_ustr)
			}
			None => None,
		};

		Ok(Self { raw, symlink })
	}

	#[must_use]
	pub fn as_raw(&self) -> *mut DEVICE_OBJECT {
		self.raw
	}
}

impl Drop for Device {
	fn drop(&mut self) {
		if let Some(ref sym) = self.symlink {
			let sym_raw = sym.as_raw();
			unsafe {
				IoDeleteSymbolicLink(&sym_raw);
			}
		}
		unsafe {
			IoDeleteDevice(self.raw);
		}
	}
}
