// SPDX-License-Identifier: GPL-2.0-only
use core::fmt;
use nt4_ddk_sys::{
	NT_SUCCESS, NTSTATUS, STATUS_ACCESS_DENIED, STATUS_BUFFER_TOO_SMALL, STATUS_DEVICE_NOT_READY,
	STATUS_INSUFFICIENT_RESOURCES, STATUS_INVALID_DEVICE_REQUEST, STATUS_INVALID_PARAMETER,
	STATUS_IO_TIMEOUT, STATUS_NO_SUCH_DEVICE, STATUS_NOT_IMPLEMENTED, STATUS_PENDING,
	STATUS_SUCCESS, STATUS_UNSUCCESSFUL,
};

#[repr(transparent)]
#[derive(Clone, Copy, PartialEq, Eq)]
pub struct Status(pub NTSTATUS);

pub type Result<T = ()> = core::result::Result<T, Status>;

impl Status {
	pub const SUCCESS: Self = Self(STATUS_SUCCESS);
	pub const PENDING: Self = Self(STATUS_PENDING);
	pub const UNSUCCESSFUL: Self = Self(STATUS_UNSUCCESSFUL);
	pub const NOT_IMPLEMENTED: Self = Self(STATUS_NOT_IMPLEMENTED);
	pub const INVALID_PARAMETER: Self = Self(STATUS_INVALID_PARAMETER);
	pub const NO_SUCH_DEVICE: Self = Self(STATUS_NO_SUCH_DEVICE);
	pub const INVALID_DEVICE_REQUEST: Self = Self(STATUS_INVALID_DEVICE_REQUEST);
	pub const ACCESS_DENIED: Self = Self(STATUS_ACCESS_DENIED);
	pub const BUFFER_TOO_SMALL: Self = Self(STATUS_BUFFER_TOO_SMALL);
	pub const INSUFFICIENT_RESOURCES: Self = Self(STATUS_INSUFFICIENT_RESOURCES);
	pub const DEVICE_NOT_READY: Self = Self(STATUS_DEVICE_NOT_READY);
	pub const IO_TIMEOUT: Self = Self(STATUS_IO_TIMEOUT);

	#[inline]
	#[must_use]
	pub const fn from_raw(raw: NTSTATUS) -> Self {
		Self(raw)
	}

	#[inline]
	#[must_use]
	pub const fn raw(self) -> NTSTATUS {
		self.0
	}

	#[inline]
	#[must_use]
	pub const fn is_ok(self) -> bool {
		NT_SUCCESS(self.0)
	}

	#[inline]
	#[must_use]
	pub const fn is_err(self) -> bool {
		!self.is_ok()
	}

	#[inline]
	pub const fn check(self) -> Result<()> {
		if self.is_ok() { Ok(()) } else { Err(self) }
	}
}

impl fmt::Debug for Status {
	fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
		write!(f, "Status({:#010x})", self.0 as u32)
	}
}

impl fmt::Display for Status {
	fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
		write!(f, "{:#010x}", self.0 as u32)
	}
}
