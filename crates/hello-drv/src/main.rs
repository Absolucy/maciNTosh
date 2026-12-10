// SPDX-License-Identifier: GPL-2.0-only
#![no_std]
#![no_main]

extern crate alloc;

use alloc::{format, string::String, vec::Vec};
use core::fmt::Write;
use nt4_drv::{
	Device, DeviceId, DmaBuffer, Driver, DriverInit, Irp, Result, SpinLock, Status, ctl_code,
	dbg_println, define_driver, kdbg, pci, poll_us, ppc, register,
	sys::{DEVICE_OBJECT, FILE_ANY_ACCESS, FILE_DEVICE_UNKNOWN, METHOD_BUFFERED},
	utf16,
};

const IOCTL_HELLO_PING: u32 =
	ctl_code(FILE_DEVICE_UNKNOWN, 0x800, METHOD_BUFFERED, FILE_ANY_ACCESS);

register! {
	/// OHCI Host Controller Revision register (offset 0x00).
	pub HcRevision(u32) @ 0x00 {
		7:0 rev,
		8 legacy_support: bool,
	}
}

struct HelloDriver {
	_device: Device,
	dma: DmaBuffer,
	pci_summary: String,
	ohci_rev: Option<u32>,
	calls: SpinLock<u32>,
}

impl Driver for HelloDriver {
	fn init(ctx: &mut DriverInit) -> Result<Self> {
		let pvr = kdbg!(ppc::read_pvr());
		let _dev_w = utf16!(r"\Device\HelloRust");
		dbg_println!("[hello-drv] init on NT4 PPC! PVR={:#010x}", pvr);

		let device = ctx.create_buffered_device(r"\Device\HelloRust", r"\DosDevices\HelloRust")?;
		let dma = DmaBuffer::allocate(4096)?;

		let mut pci_devs = Vec::new();
		pci::scan_all_buses(|slot, vendor, dev| {
			pci_devs.push((slot.bus, slot.device, slot.function, vendor, dev));
		});
		let mut pci_summary = String::new();
		for (idx, (bus, dev, func, vendor, dev_id)) in pci_devs.iter().enumerate() {
			if idx > 0 {
				pci_summary.push(',');
			}
			let _ = write!(
				pci_summary,
				"{}:{:02x}.{}={:04x}:{:04x}",
				bus, dev, func, vendor, dev_id
			);
		}

		// Probe the Mac99 OHCI USB controller (PCI class 0x0C0310) via DeviceId
		// + map_bar + register!
		let ohci_filter = [DeviceId::from_class(0x0C_0310, 0xFF_FFFF)];
		let ohci_rev = pci::find_devices(&ohci_filter)
			.first()
			.and_then(|(slot, _, _)| {
				slot.enable_memory_space();
				slot.map_bar(0, 0x1000).ok()
			})
			.and_then(|mmio| {
				poll_us(|| mmio.read_reg::<HcRevision>(), |r| r.rev() != 0, 10, 100)
					.ok()
					.map(HcRevision::rev)
			});

		dbg_println!(
			"[hello-drv] dma_phys={:#x} ohci_rev={:?} pci=[{}]",
			dma.phys_addr(),
			ohci_rev,
			pci_summary
		);

		Ok(Self {
			_device: device,
			dma,
			pci_summary,
			ohci_rev,
			calls: SpinLock::new(0),
		})
	}

	fn ioctl(&self, _device: *mut DEVICE_OBJECT, irp: &mut Irp) -> Result<usize> {
		if irp.ioctl_code() != IOCTL_HELLO_PING {
			return Err(Status::INVALID_DEVICE_REQUEST);
		}

		let input = core::str::from_utf8(irp.ioctl_input()).unwrap_or("<non-utf8>");
		let count = {
			let mut guard = self.calls.lock();
			*guard += 1;
			*guard
		};

		let reply = format!(
			"hello-drv ok! pvr={:#010x} dma={:#x} ohci_rev={:#x} calls={} pci=[{}] echo=[{}]",
			ppc::read_pvr(),
			self.dma.phys_addr(),
			self.ohci_rev.unwrap_or(0),
			count,
			self.pci_summary,
			input
		);
		let bytes = reply.as_bytes();
		let out = irp.ioctl_output_mut();
		if out.len() < bytes.len() {
			return Err(Status::BUFFER_TOO_SMALL);
		}
		out[..bytes.len()].copy_from_slice(bytes);
		Ok(bytes.len())
	}
}

impl Drop for HelloDriver {
	fn drop(&mut self) {
		dbg_println!("[hello-drv] unloading");
	}
}

define_driver!(HelloDriver, tag = *b"HloR");
