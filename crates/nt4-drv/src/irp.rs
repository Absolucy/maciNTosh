// SPDX-License-Identifier: GPL-2.0-only
use crate::status::Status;
use core::slice;
use nt4_ddk_sys::{
	IO_NO_INCREMENT, IO_STATUS_BLOCK, IRP, IofCompleteRequest, NTSTATUS, OFF_IOSTACK_IOCTL_CODE,
	OFF_IOSTACK_IOCTL_IN_LEN, OFF_IOSTACK_IOCTL_OUT_LEN, OFF_IOSTACK_MAJOR_FUNCTION,
	OFF_IOSTACK_MINOR_FUNCTION, OFF_IOSTACK_READ_LEN, OFF_IOSTACK_READ_OFFSET,
	OFF_IOSTACK_WRITE_LEN, OFF_IOSTACK_WRITE_OFFSET, OFF_IRP_CUR_STACK, OFF_IRP_IO_STATUS,
	OFF_IRP_SYSTEM_BUFFER,
};

/// Safe view over an in-flight NT I/O Request Packet (`IRP`).
pub struct Irp {
	raw: *mut IRP,
}

impl Irp {
	/// Wraps a raw kernel `PIRP`.
	///
	/// # Safety
	/// `raw` must be a valid, non-null `PIRP` currently owned by this dispatch
	/// call.
	#[must_use]
	pub unsafe fn from_raw(raw: *mut IRP) -> Self {
		Self { raw }
	}

	#[must_use]
	pub fn as_raw(&self) -> *mut IRP {
		self.raw
	}

	fn current_stack(&self) -> *const u8 {
		unsafe {
			*(self
				.raw
				.cast::<u8>()
				.add(OFF_IRP_CUR_STACK)
				.cast::<*const u8>())
		}
	}

	fn system_buffer(&self) -> *mut u8 {
		unsafe {
			*(self
				.raw
				.cast::<u8>()
				.add(OFF_IRP_SYSTEM_BUFFER)
				.cast::<*mut u8>())
		}
	}

	#[must_use]
	pub fn major_function(&self) -> u8 {
		unsafe { *self.current_stack().add(OFF_IOSTACK_MAJOR_FUNCTION) }
	}

	#[must_use]
	pub fn minor_function(&self) -> u8 {
		unsafe { *self.current_stack().add(OFF_IOSTACK_MINOR_FUNCTION) }
	}

	#[must_use]
	pub fn ioctl_code(&self) -> u32 {
		unsafe {
			*(self
				.current_stack()
				.add(OFF_IOSTACK_IOCTL_CODE)
				.cast::<u32>())
		}
	}

	#[must_use]
	pub fn ioctl_input_len(&self) -> usize {
		unsafe {
			*(self
				.current_stack()
				.add(OFF_IOSTACK_IOCTL_IN_LEN)
				.cast::<u32>()) as usize
		}
	}

	#[must_use]
	pub fn ioctl_output_len(&self) -> usize {
		unsafe {
			*(self
				.current_stack()
				.add(OFF_IOSTACK_IOCTL_OUT_LEN)
				.cast::<u32>()) as usize
		}
	}

	#[must_use]
	pub fn read_len(&self) -> usize {
		unsafe { *(self.current_stack().add(OFF_IOSTACK_READ_LEN).cast::<u32>()) as usize }
	}

	#[must_use]
	pub fn read_offset(&self) -> i64 {
		unsafe {
			*(self
				.current_stack()
				.add(OFF_IOSTACK_READ_OFFSET)
				.cast::<i64>())
		}
	}

	#[must_use]
	pub fn write_len(&self) -> usize {
		unsafe {
			*(self
				.current_stack()
				.add(OFF_IOSTACK_WRITE_LEN)
				.cast::<u32>()) as usize
		}
	}

	#[must_use]
	pub fn write_offset(&self) -> i64 {
		unsafe {
			*(self
				.current_stack()
				.add(OFF_IOSTACK_WRITE_OFFSET)
				.cast::<i64>())
		}
	}

	/// Returns the `METHOD_BUFFERED` input buffer for an
	/// `IRP_MJ_DEVICE_CONTROL` request.
	#[must_use]
	pub fn ioctl_input(&self) -> &[u8] {
		let len = self.ioctl_input_len();
		let buf = self.system_buffer();
		if len == 0 || buf.is_null() {
			return &[];
		}
		unsafe { slice::from_raw_parts(buf, len) }
	}

	/// Returns the `METHOD_BUFFERED` output buffer for an
	/// `IRP_MJ_DEVICE_CONTROL` request.
	#[must_use]
	pub fn ioctl_output_mut(&mut self) -> &mut [u8] {
		let len = self.ioctl_output_len();
		let buf = self.system_buffer();
		if len == 0 || buf.is_null() {
			return &mut [];
		}
		unsafe { slice::from_raw_parts_mut(buf, len) }
	}

	/// Returns the buffered I/O buffer for `IRP_MJ_READ` (for `DO_BUFFERED_IO`
	/// devices).
	#[must_use]
	pub fn buffered_read_mut(&mut self) -> &mut [u8] {
		let len = self.read_len();
		let buf = self.system_buffer();
		if len == 0 || buf.is_null() {
			return &mut [];
		}
		unsafe { slice::from_raw_parts_mut(buf, len) }
	}

	/// Returns the buffered I/O buffer for `IRP_MJ_WRITE` (for `DO_BUFFERED_IO`
	/// devices).
	#[must_use]
	pub fn buffered_write(&self) -> &[u8] {
		let len = self.write_len();
		let buf = self.system_buffer();
		if len == 0 || buf.is_null() {
			return &[];
		}
		unsafe { slice::from_raw_parts(buf, len) }
	}

	/// Completes the IRP with `status` and `information` (bytes transferred).
	pub fn complete(self, status: Status, information: usize) -> NTSTATUS {
		unsafe {
			let io_status = &mut *self
				.raw
				.cast::<u8>()
				.add(OFF_IRP_IO_STATUS)
				.cast::<IO_STATUS_BLOCK>();
			io_status.status = status.raw();
			io_status.information = information;
			IofCompleteRequest(self.raw, IO_NO_INCREMENT);
		}
		status.raw()
	}
}
