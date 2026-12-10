// SPDX-License-Identifier: GPL-2.0-only
#![no_std]

extern crate alloc;

pub mod allocator;
pub mod debug;
pub mod device;
pub mod driver;
pub mod irp;
pub mod mmio;
pub mod pci;
pub mod ppc;
pub mod register;
pub mod status;
pub mod string;
pub mod sync;

pub use crate::{
	allocator::PoolAllocator,
	device::Device,
	driver::{Driver, DriverInit},
	irp::Irp,
	mmio::{DmaBuffer, IoMapping, poll_ms, poll_us},
	pci::{DeviceId, PciSlot},
	register::Register,
	status::{Result, Status},
	string::NtUnicodeString,
	sync::{SpinLock, SpinLockGuard},
};
pub use nt4_ddk_sys as sys;
pub use nt4_ddk_sys::ctl_code;
