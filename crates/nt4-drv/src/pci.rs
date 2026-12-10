// SPDX-License-Identifier: GPL-2.0-only
use crate::{
	mmio::IoMapping,
	status::{Result, Status},
};
use alloc::vec::Vec;
use core::ffi::c_void;
use nt4_ddk_sys::{
	BUS_DATA_TYPE, HalGetBusDataByOffset, HalSetBusDataByOffset, HalTranslateBusAddress,
	INTERFACE_TYPE, PHYSICAL_ADDRESS,
};

/// PCI match filter by vendor/device ID and/or 24-bit class code (`0xCCSSPP`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DeviceId {
	pub vendor: Option<u16>,
	pub device: Option<u16>,
	pub class_code: Option<u32>,
	pub class_mask: u32,
}

impl DeviceId {
	#[must_use]
	pub const fn from_vendor_device(vendor: u16, device: u16) -> Self {
		Self {
			vendor: Some(vendor),
			device: Some(device),
			class_code: None,
			class_mask: 0,
		}
	}

	/// Matches by 24-bit class code (`base << 16 | sub << 8 | prog_if`) masked
	/// by `class_mask`.
	#[must_use]
	pub const fn from_class(class_code: u32, class_mask: u32) -> Self {
		Self {
			vendor: None,
			device: None,
			class_code: Some(class_code),
			class_mask,
		}
	}

	#[must_use]
	pub const fn matches(self, vendor: u16, device: u16, class_code: u32) -> bool {
		if let Some(v) = self.vendor
			&& v != vendor
		{
			return false;
		}
		if let Some(d) = self.device
			&& d != device
		{
			return false;
		}
		if let Some(c) = self.class_code
			&& (class_code & self.class_mask) != (c & self.class_mask)
		{
			return false;
		}
		true
	}
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PciSlot {
	pub bus: u32,
	pub device: u8,
	pub function: u8,
}

impl PciSlot {
	#[must_use]
	pub const fn new(bus: u32, device: u8, function: u8) -> Self {
		Self {
			bus,
			device,
			function,
		}
	}

	#[inline]
	#[must_use]
	pub const fn raw_slot(self) -> u32 {
		((self.device as u32) & 0x1F) | (((self.function as u32) & 0x07) << 5)
	}

	#[must_use]
	pub fn read_u8(self, offset: u32) -> Option<u8> {
		let mut val = 0u8;
		let n = unsafe {
			HalGetBusDataByOffset(
				BUS_DATA_TYPE::PciConfiguration,
				self.bus,
				self.raw_slot(),
				(&mut val as *mut u8).cast::<c_void>(),
				offset,
				1,
			)
		};
		(n == 1).then_some(val)
	}

	#[must_use]
	pub fn read_u16(self, offset: u32) -> Option<u16> {
		let mut val = 0u16;
		let n = unsafe {
			HalGetBusDataByOffset(
				BUS_DATA_TYPE::PciConfiguration,
				self.bus,
				self.raw_slot(),
				(&mut val as *mut u16).cast::<c_void>(),
				offset,
				2,
			)
		};
		(n == 2).then_some(val)
	}

	#[must_use]
	pub fn read_u32(self, offset: u32) -> Option<u32> {
		let mut val = 0u32;
		let n = unsafe {
			HalGetBusDataByOffset(
				BUS_DATA_TYPE::PciConfiguration,
				self.bus,
				self.raw_slot(),
				(&mut val as *mut u32).cast::<c_void>(),
				offset,
				4,
			)
		};
		(n == 4).then_some(val)
	}

	pub fn write_u16(self, offset: u32, val: u16) -> bool {
		let n = unsafe {
			HalSetBusDataByOffset(
				BUS_DATA_TYPE::PciConfiguration,
				self.bus,
				self.raw_slot(),
				(&val as *const u16).cast::<c_void>(),
				offset,
				2,
			)
		};
		n == 2
	}

	pub fn write_u32(self, offset: u32, val: u32) -> bool {
		let n = unsafe {
			HalSetBusDataByOffset(
				BUS_DATA_TYPE::PciConfiguration,
				self.bus,
				self.raw_slot(),
				(&val as *const u32).cast::<c_void>(),
				offset,
				4,
			)
		};
		n == 4
	}

	/// Returns `(vendor_id, device_id)` if a PCI function is present in this
	/// slot.
	#[must_use]
	pub fn vendor_device(self) -> Option<(u16, u16)> {
		let id = self.read_u32(0x00)?;
		let vendor = (id & 0xFFFF) as u16;
		let device = (id >> 16) as u16;
		if vendor == 0xFFFF || vendor == 0x0000 {
			return None;
		}
		Some((vendor, device))
	}

	/// Reads Base Address Register `index` (`0..=5`).
	#[must_use]
	pub fn bar(self, index: u8) -> Option<u32> {
		if index >= 6 {
			return None;
		}
		self.read_u32(0x10 + (index as u32) * 4)
	}

	/// Reads the 24-bit PCI class code (`(base << 16) | (subclass << 8) |
	/// prog_if`).
	#[must_use]
	pub fn class_code(self) -> Option<u32> {
		Some(self.read_u32(0x08)? >> 8)
	}

	/// Translates a PCI bus address into a CPU physical address via
	/// `HalTranslateBusAddress`. Returns `(translated_phys_addr,
	/// address_space)`.
	#[must_use]
	pub fn translate_address(self, bus_addr: u64, mut addr_space: u32) -> Option<(u64, u32)> {
		let mut out = PHYSICAL_ADDRESS::default();
		let ok = unsafe {
			HalTranslateBusAddress(
				INTERFACE_TYPE::PciBus,
				self.bus,
				PHYSICAL_ADDRESS::from_u64(bus_addr),
				&mut addr_space,
				&mut out,
			)
		};
		(ok != 0).then_some((out.as_u64(), addr_space))
	}

	/// Sets `Memory Space Enable` (bit 1) in the PCI Command register (`0x04`).
	pub fn enable_memory_space(self) -> bool {
		let Some(cmd) = self.read_u16(0x04) else {
			return false;
		};
		if (cmd & 0x0002) != 0 {
			return true;
		}
		self.write_u16(0x04, cmd | 0x0002)
	}

	/// Sets `Memory Space Enable` (bit 1) and `Bus Master` (bit 2) in the PCI
	/// Command register (`0x04`).
	pub fn enable_memory_and_bus_master(self) -> bool {
		let Some(cmd) = self.read_u16(0x04) else {
			return false;
		};
		if (cmd & 0x0006) == 0x0006 {
			return true;
		}
		self.write_u16(0x04, cmd | 0x0006)
	}

	/// Reads memory BAR `index` (`0..=5`), translates it via
	/// `HalTranslateBusAddress` (falling back to identity mapping if the HAL
	/// declines translation, as Mac99's Uni-North HAL does on some buses), and
	/// maps `size` bytes of uncached MMIO space.
	pub fn map_bar(self, index: u8, size: usize) -> Result<IoMapping> {
		let bar = self.bar(index).ok_or(Status::NO_SUCH_DEVICE)?;
		// Bit 0 = 1 marks an I/O port BAR rather than a memory BAR.
		if (bar & 1) != 0 {
			return Err(Status::INVALID_PARAMETER);
		}
		let phys_bus = u64::from(bar & !0xF);
		if phys_bus == 0 {
			return Err(Status::NO_SUCH_DEVICE);
		}
		let phys_cpu = self
			.translate_address(phys_bus, 0)
			.map_or(phys_bus, |(addr, _)| addr);
		IoMapping::map_uncached(phys_cpu, size)
	}
}

/// Scans all 32 devices (and multi-function headers) on a single PCI bus.
///
/// Returns `false` if the bus does not exist according to the HAL.
pub fn scan_bus(bus: u32, mut visit: impl FnMut(PciSlot, u16, u16)) -> bool {
	let mut probe = 0u32;
	let probe_ret = unsafe {
		HalGetBusDataByOffset(
			BUS_DATA_TYPE::PciConfiguration,
			bus,
			0,
			(&mut probe as *mut u32).cast::<c_void>(),
			0,
			4,
		)
	};
	if probe_ret == 0 {
		return false;
	}

	for dev in 0..32u8 {
		let slot0 = PciSlot::new(bus, dev, 0);
		let Some((vendor, device)) = slot0.vendor_device() else {
			continue;
		};
		visit(slot0, vendor, device);

		let header_type = slot0.read_u8(0x0E).unwrap_or(0);
		if (header_type & 0x80) == 0 {
			continue;
		}
		for func in 1..8u8 {
			let slot = PciSlot::new(bus, dev, func);
			if let Some((v, d)) = slot.vendor_device() {
				visit(slot, v, d);
			}
		}
	}
	true
}

/// Scans every PCI bus reported by the HAL until it encounters a non-existent
/// bus.
pub fn scan_all_buses(mut visit: impl FnMut(PciSlot, u16, u16)) {
	for bus in 0..256u32 {
		if !scan_bus(bus, &mut visit) {
			break;
		}
	}
}

/// Returns all PCI slots matching any entry in `ids`.
#[must_use]
pub fn find_devices(ids: &[DeviceId]) -> Vec<(PciSlot, u16, u16)> {
	let mut found = Vec::new();
	scan_all_buses(|slot, vendor, device| {
		let class_code = slot.class_code().unwrap_or(0);
		if ids.iter().any(|id| id.matches(vendor, device, class_code)) {
			found.push((slot, vendor, device));
		}
	});
	found
}
