// SPDX-License-Identifier: GPL-2.0-only
#![no_std]
#![no_main]

extern crate alloc;

mod ata;
mod hw;
#[cfg(feature = "diag")]
mod probe;
mod scsi;

use crate::{
	ata::{channel_responds, probe_devices},
	hw::{ControllerKind, DbdmaEngine, IdeRegs, KAUAI_FCR_ENABLE, MAX_DMA_BYTES, REG_INTERRUPT},
	scsi::{AdapterExt, hw_initialize, hw_interrupt, hw_reset_bus, hw_start_io},
};
use core::{ffi::c_void, mem, ptr};
use nt4_drv::{
	PoolAllocator, dbg_println,
	mmio::raw_write_u32,
	pci, ppc,
	sys::{
		BOOLEAN, DRIVER_OBJECT, INTERFACE_TYPE, KINTERRUPT_MODE, NTSTATUS, PHYSICAL_ADDRESS,
		STATUS_NO_SUCH_DEVICE, UNICODE_STRING,
		scsi::{
			HW_INITIALIZATION_DATA, PORT_CONFIGURATION_INFORMATION, SP_RETURN_ERROR,
			SP_RETURN_FOUND, SP_RETURN_NOT_FOUND, ScsiPortFreeDeviceBase, ScsiPortGetDeviceBase,
			ScsiPortInitialize,
		},
	},
};

#[global_allocator]
static POOL_ALLOC: PoolAllocator = PoolAllocator::new(*b"AtpM");

#[panic_handler]
fn panic(info: &core::panic::PanicInfo<'_>) -> ! {
	dbg_println!("[atapimio] PANIC: {}", info);
	loop {
		core::hint::spin_loop();
	}
}

const APPLE_VENDOR_ID: u16 = 0x106B;
const DEV_OHARE: u16 = 0x0007;
const DEV_HEATHROW: u16 = 0x0010;
const DEV_PADDINGTON: u16 = 0x0017;
const DEV_KEYLARGO: u16 = 0x0022;
const DEV_PANGEA: u16 = 0x0025;
const DEV_INTREPID: u16 = 0x003E;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum MioChip {
	OHare,
	Heathrow,
	KeyLargo,
	Intrepid,
}

#[derive(Clone, Copy)]
struct ChannelDesc {
	tf_offset: u32,
	dbdma_offset: u32,
	irq: u32,
	kind: ControllerKind,
}

const CHANNELS_KEYLARGO_HW: &[ChannelDesc] = &[
	ChannelDesc {
		tf_offset: 0x1F000,
		dbdma_offset: 0x8A00,
		irq: 19,
		kind: ControllerKind::KeyLargoAta4,
	},
	ChannelDesc {
		tf_offset: 0x20000,
		dbdma_offset: 0x8B00,
		irq: 20,
		kind: ControllerKind::KeyLargoAta3,
	},
	ChannelDesc {
		tf_offset: 0x21000,
		dbdma_offset: 0x8C00,
		irq: 21,
		kind: ControllerKind::KeyLargoAta3,
	},
];

// QEMU mac99 maps IDE0 at +0x20000 (IRQ 13, DBDMA 0x8B00) and IDE1 at +0x21000
// (IRQ 14, DBDMA 0x8D00 - QEMU uses DBDMA channel 0x1a << 7 instead of 0x18).
const CHANNELS_KEYLARGO_QEMU: &[ChannelDesc] = &[
	ChannelDesc {
		tf_offset: 0x20000,
		dbdma_offset: 0x8B00,
		irq: 13,
		kind: ControllerKind::KeyLargoAta3,
	},
	ChannelDesc {
		tf_offset: 0x21000,
		dbdma_offset: 0x8D00,
		irq: 14,
		kind: ControllerKind::KeyLargoAta3,
	},
];

const CHANNELS_INTREPID: &[ChannelDesc] = &[ChannelDesc {
	tf_offset: 0x20000,
	dbdma_offset: 0x8800,
	irq: 24,
	kind: ControllerKind::KeyLargoAta3,
}];

const CHANNELS_HEATHROW: &[ChannelDesc] = &[
	ChannelDesc {
		tf_offset: 0x20000,
		dbdma_offset: 0x8B00,
		irq: 13,
		kind: ControllerKind::Heathrow,
	},
	ChannelDesc {
		tf_offset: 0x21000,
		dbdma_offset: 0x8C00,
		irq: 14,
		kind: ControllerKind::Heathrow,
	},
];

const CHANNELS_OHARE: &[ChannelDesc] = &[
	ChannelDesc {
		tf_offset: 0x20000,
		dbdma_offset: 0x8B00,
		irq: 13,
		kind: ControllerKind::OHare,
	},
	ChannelDesc {
		tf_offset: 0x21000,
		dbdma_offset: 0x8C00,
		irq: 14,
		kind: ControllerKind::OHare,
	},
];

struct MacIoFindCtx {
	channels: &'static [ChannelDesc],
	irq_mode: KINTERRUPT_MODE,
	next_idx: usize,
	found_count: usize,
}

struct PciAtaFindCtx {
	kind: ControllerKind,
	found: bool,
}

fn detect_mio_chip() -> Option<MioChip> {
	let mut chip = None;
	pci::scan_all_buses(|_slot, vendor, device| {
		if chip.is_some() || vendor != APPLE_VENDOR_ID {
			return;
		}
		chip = match device {
			DEV_OHARE => Some(MioChip::OHare),
			DEV_HEATHROW | DEV_PADDINGTON => Some(MioChip::Heathrow),
			DEV_KEYLARGO | DEV_PANGEA => Some(MioChip::KeyLargo),
			DEV_INTREPID => Some(MioChip::Intrepid),
			_ => None,
		};
	});
	chip
}

fn finalize_config(
	config: &mut PORT_CONFIGURATION_INFORMATION,
	irq: Option<u32>,
	irq_mode: KINTERRUPT_MODE,
	channel_index: usize,
) {
	if let Some(level) = irq {
		config.bus_interrupt_level = level;
	}
	config.interrupt_mode = irq_mode;
	config.number_of_buses = 1;
	config.maximum_number_of_targets = 2;
	config.maximum_transfer_length = MAX_DMA_BYTES as u32;
	config.map_buffers = 1;
	config.master = 0;
	config.need_physical_addresses = 0;
	config.scatter_gather = 0;
	config.alignment_mask = 0;
	if channel_index == 0 {
		config.atdisk_primary_claimed = 1;
	} else {
		config.atdisk_secondary_claimed = 1;
	}
}

extern "C" fn hw_find_macio_controller(
	dev_ext: *mut c_void,
	hw_context: *mut c_void,
	_bus_info: *mut c_void,
	_arg_string: *const u8,
	config_ptr: *mut PORT_CONFIGURATION_INFORMATION,
	again: *mut BOOLEAN,
) -> u32 {
	if dev_ext.is_null() || hw_context.is_null() || config_ptr.is_null() {
		return SP_RETURN_ERROR;
	}
	let ctx = unsafe { &mut *hw_context.cast::<MacIoFindCtx>() };
	let config = unsafe { &mut *config_ptr };

	while ctx.next_idx < ctx.channels.len() {
		let ch = ctx.channels[ctx.next_idx];
		#[cfg(feature = "diag")]
		let index = ctx.next_idx;
		#[cfg(feature = "diag")]
		probe::line(format_args!(
			"ch{index} base={:x} irq={}",
			ch.tf_offset, ch.irq
		));
		ctx.next_idx += 1;

		let tf_base = unsafe {
			ScsiPortGetDeviceBase(
				dev_ext,
				config.adapter_interface_type,
				config.system_io_bus_number,
				PHYSICAL_ADDRESS::from_u64(u64::from(ch.tf_offset)),
				0x1000,
				1,
			)
		};
		if tf_base.is_null() {
			continue;
		}

		let regs = IdeRegs {
			base: tf_base.cast::<u8>(),
			kind: ch.kind,
		};
		if !channel_responds(regs) {
			unsafe { ScsiPortFreeDeviceBase(dev_ext, tf_base) };
			continue;
		}

		// force-pio keeps DMA off the KeyLargo channels while the Sawtooth path
		// gets proven one step at a time
		let dbdma_base = if cfg!(feature = "force-pio")
			&& matches!(
				ch.kind,
				ControllerKind::KeyLargoAta3 | ControllerKind::KeyLargoAta4
			) {
			ptr::null_mut()
		} else {
			unsafe {
				ScsiPortGetDeviceBase(
					dev_ext,
					config.adapter_interface_type,
					config.system_io_bus_number,
					PHYSICAL_ADDRESS::from_u64(u64::from(ch.dbdma_offset)),
					0x100,
					1,
				)
			}
		};

		let ext = dev_ext.cast::<AdapterExt>();
		unsafe {
			ptr::write(ext, AdapterExt::empty(ch.kind));
		}
		let ext = unsafe { &mut *ext };
		ext.regs = regs;

		let dbdma_engine = if !dbdma_base.is_null() {
			DbdmaEngine::new(dbdma_base.cast::<u8>())
		} else {
			None
		};
		let has_dbdma = dbdma_engine.is_some();

		#[cfg(feature = "diag")]
		probe::line(format_args!("ch{index} identify"));
		if !probe_devices(regs, has_dbdma, &mut ext.drives) {
			drop(dbdma_engine);
			if !dbdma_base.is_null() {
				unsafe { ScsiPortFreeDeviceBase(dev_ext, dbdma_base) };
			}
			unsafe { ScsiPortFreeDeviceBase(dev_ext, tf_base) };
			continue;
		}

		ext.dbdma = dbdma_engine;
		#[cfg(feature = "diag")]
		probe::attach(index, dev_ext, &ext.drives);

		if !config.access_ranges.is_null() && config.number_of_access_ranges >= 1 {
			unsafe {
				let r0 = &mut *config.access_ranges;
				r0.range_start = PHYSICAL_ADDRESS::from_u64(u64::from(ch.tf_offset));
				r0.range_length = 0x1000;
				r0.range_in_memory = 0;
			}
		}

		finalize_config(config, Some(ch.irq), ctx.irq_mode, ctx.found_count);
		ctx.found_count += 1;

		dbg_println!(
			"[atapimio] channel {} ready: tf={:#x} dbdma={:#x} ({}) irq={} kind={:?}",
			ctx.found_count - 1,
			ch.tf_offset,
			ch.dbdma_offset,
			if has_dbdma { "DBDMA" } else { "PIO" },
			ch.irq,
			ch.kind
		);

		unsafe {
			*again = u8::from(ctx.next_idx < ctx.channels.len());
		}
		return SP_RETURN_FOUND;
	}

	unsafe {
		*again = 0;
	}
	SP_RETURN_NOT_FOUND
}

extern "C" fn hw_find_pci_controller(
	dev_ext: *mut c_void,
	hw_context: *mut c_void,
	_bus_info: *mut c_void,
	_arg_string: *const u8,
	config_ptr: *mut PORT_CONFIGURATION_INFORMATION,
	again: *mut BOOLEAN,
) -> u32 {
	if dev_ext.is_null() || hw_context.is_null() || config_ptr.is_null() {
		return SP_RETURN_ERROR;
	}
	let ctx = unsafe { &mut *hw_context.cast::<PciAtaFindCtx>() };
	let config = unsafe { &mut *config_ptr };

	unsafe {
		*again = 0;
	}
	if ctx.found || config.access_ranges.is_null() || config.number_of_access_ranges == 0 {
		return SP_RETURN_NOT_FOUND;
	}

	let bar0 = unsafe { *config.access_ranges };
	if bar0.range_in_memory == 0 || bar0.range_start.as_u64() == 0 {
		return SP_RETURN_NOT_FOUND;
	}
	let bar_phys = bar0.range_start.as_u64();

	// Enable Kauai ATA-6 cell via its local FCR at BAR0 + 0x0000.
	let fcr_base = unsafe {
		ScsiPortGetDeviceBase(
			dev_ext,
			config.adapter_interface_type,
			config.system_io_bus_number,
			PHYSICAL_ADDRESS::from_u64(bar_phys),
			0x10,
			0,
		)
	};
	if !fcr_base.is_null() {
		unsafe {
			raw_write_u32(fcr_base.cast::<u32>(), KAUAI_FCR_ENABLE);
			ScsiPortFreeDeviceBase(dev_ext, fcr_base);
		}
	}

	let tf_base = unsafe {
		ScsiPortGetDeviceBase(
			dev_ext,
			config.adapter_interface_type,
			config.system_io_bus_number,
			PHYSICAL_ADDRESS::from_u64(bar_phys + 0x2000),
			0x1000,
			0,
		)
	};
	if tf_base.is_null() {
		return SP_RETURN_NOT_FOUND;
	}

	let regs = IdeRegs {
		base: tf_base.cast::<u8>(),
		kind: ctx.kind,
	};
	// Clear Kauai interrupt register at taskfile + 0x300.
	regs.write32(REG_INTERRUPT, 0);

	if !channel_responds(regs) {
		unsafe { ScsiPortFreeDeviceBase(dev_ext, tf_base) };
		return SP_RETURN_NOT_FOUND;
	}

	let dbdma_base = unsafe {
		ScsiPortGetDeviceBase(
			dev_ext,
			config.adapter_interface_type,
			config.system_io_bus_number,
			PHYSICAL_ADDRESS::from_u64(bar_phys + 0x1000),
			0x100,
			0,
		)
	};

	let ext = dev_ext.cast::<AdapterExt>();
	unsafe {
		ptr::write(ext, AdapterExt::empty(ctx.kind));
	}
	let ext = unsafe { &mut *ext };
	ext.regs = regs;

	let dbdma_engine = if !dbdma_base.is_null() {
		DbdmaEngine::new(dbdma_base.cast::<u8>())
	} else {
		None
	};
	let has_dbdma = dbdma_engine.is_some();

	if !probe_devices(regs, has_dbdma, &mut ext.drives) {
		drop(dbdma_engine);
		if !dbdma_base.is_null() {
			unsafe { ScsiPortFreeDeviceBase(dev_ext, dbdma_base) };
		}
		unsafe { ScsiPortFreeDeviceBase(dev_ext, tf_base) };
		return SP_RETURN_NOT_FOUND;
	}

	ext.dbdma = dbdma_engine;
	ctx.found = true;
	finalize_config(config, None, KINTERRUPT_MODE::LevelSensitive, 1);

	dbg_println!(
		"[atapimio] PCI ATA-6 ready: bar0={:#x} ({}) irq={} kind={:?}",
		bar_phys,
		if has_dbdma { "DBDMA" } else { "PIO" },
		config.bus_interrupt_level,
		ctx.kind
	);

	SP_RETURN_FOUND
}

#[unsafe(no_mangle)]
pub extern "C" fn DriverEntry(
	driver_object: *mut DRIVER_OBJECT,
	registry_path: *const UNICODE_STRING,
) -> NTSTATUS {
	#[cfg(feature = "diag")]
	probe::line(format_args!("route probe, scanning PCI"));
	let Some(chip) = detect_mio_chip() else {
		#[cfg(feature = "diag")]
		probe::line(format_args!("no Mac-IO"));
		dbg_println!("[atapimio] no supported Apple Mac-IO chip found");
		return STATUS_NO_SUCH_DEVICE;
	};
	let in_emu = ppc::in_emulator();
	dbg_println!(
		"[atapimio] init: chip={:?} in_emu={} bus_le={}",
		chip,
		in_emu,
		ppc::bus_is_little_endian()
	);

	let (channels, irq_mode) = match chip {
		MioChip::KeyLargo => (
			if in_emu {
				CHANNELS_KEYLARGO_QEMU
			} else {
				CHANNELS_KEYLARGO_HW
			},
			KINTERRUPT_MODE::LevelSensitive,
		),
		MioChip::Intrepid => (CHANNELS_INTREPID, KINTERRUPT_MODE::LevelSensitive),
		MioChip::Heathrow => (CHANNELS_HEATHROW, KINTERRUPT_MODE::Latched),
		MioChip::OHare => (CHANNELS_OHARE, KINTERRUPT_MODE::Latched),
	};

	let mut init = HW_INITIALIZATION_DATA {
		hw_initialization_data_size: mem::size_of::<HW_INITIALIZATION_DATA>() as u32,
		adapter_interface_type: INTERFACE_TYPE::VmeBus,
		hw_initialize: Some(hw_initialize),
		hw_start_io: Some(hw_start_io),
		hw_interrupt: Some(hw_interrupt),
		hw_find_adapter: Some(hw_find_macio_controller),
		hw_reset_bus: Some(hw_reset_bus),
		hw_dma_started: None,
		hw_adapter_state: None,
		device_extension_size: mem::size_of::<AdapterExt>() as u32,
		specific_lu_extension_size: 0,
		srb_extension_size: 0,
		number_of_access_ranges: 2,
		reserved: ptr::null_mut(),
		map_buffers: 1,
		need_physical_addresses: 0,
		tagged_queuing: 0,
		auto_request_sense: 1,
		multiple_request_per_lu: 0,
		receive_event: 0,
		vendor_id_length: 0,
		vendor_id: ptr::null(),
		reserved_ushort: 0,
		device_id_length: 0,
		device_id: ptr::null(),
	};

	let mut mio_ctx = MacIoFindCtx {
		channels,
		irq_mode,
		next_idx: 0,
		found_count: 0,
	};

	#[cfg(feature = "diag")]
	probe::line(format_args!("{chip:?}, emu={in_emu}, starting SCSI port"));
	#[cfg(feature = "diag")]
	let observer = probe::start();
	let mut best_status = unsafe {
		ScsiPortInitialize(
			driver_object.cast::<c_void>(),
			registry_path.cast::<c_void>() as *mut c_void,
			&mut init,
			(&mut mio_ctx as *mut MacIoFindCtx).cast::<c_void>(),
		)
	};
	#[cfg(feature = "diag")]
	probe::line(format_args!(
		"Mac-IO returned {best_status:08x}, {} channels",
		mio_ctx.found_count
	));

	// Also probe Uni-North 2 / Intrepid / K2 / Shasta PCI ATA-6 controllers on
	// Mac99+.
	if matches!(chip, MioChip::KeyLargo | MioChip::Intrepid) {
		const VENDOR_APPLE: &[u8; 4] = b"106b";
		const PCI_ATA_DEVS: &[(&[u8; 4], ControllerKind)] = &[
			(b"0033", ControllerKind::KauaiAta6),
			(b"003b", ControllerKind::KauaiAta6),
			(b"0043", ControllerKind::KauaiAta6),
			(b"0050", ControllerKind::ShastaAta6),
			(b"0069", ControllerKind::KauaiAta6),
		];

		init.adapter_interface_type = INTERFACE_TYPE::PciBus;
		init.hw_find_adapter = Some(hw_find_pci_controller);
		init.number_of_access_ranges = 1;
		init.vendor_id_length = 4;
		init.vendor_id = VENDOR_APPLE.as_ptr().cast::<c_void>();
		init.device_id_length = 4;

		for &(dev_id, kind) in PCI_ATA_DEVS {
			init.device_id = dev_id.as_ptr().cast::<c_void>();
			let mut pci_ctx = PciAtaFindCtx { kind, found: false };
			let st = unsafe {
				ScsiPortInitialize(
					driver_object.cast::<c_void>(),
					registry_path.cast::<c_void>() as *mut c_void,
					&mut init,
					(&mut pci_ctx as *mut PciAtaFindCtx).cast::<c_void>(),
				)
			};
			if st == 0 {
				best_status = 0;
			}
		}
	}

	#[cfg(feature = "diag")]
	probe::finish(observer, driver_object, best_status as NTSTATUS);
	best_status as NTSTATUS
}
