// SPDX-License-Identifier: GPL-2.0-only
//! `diag` feature: per-channel counters plus `[ide]` lines on the boot screen,
//! which the HAL's USB log also picks up. Only touch the boot display from
//! passive code, never from an ISR or the timer.
use crate::ata::DriveInfo;
use core::{
	ffi::c_void,
	fmt::{self, Write},
	ptr,
	sync::atomic::{AtomicBool, AtomicPtr, AtomicU32, Ordering::Relaxed},
};
use nt4_drv::{
	ppc,
	sys::{
		DRIVER_OBJECT, HANDLE, HalDisplayString, LARGE_INTEGER, NTSTATUS, PsCreateSystemThread,
		PsTerminateSystemThread, ZwClose,
	},
};

unsafe extern "C" {
	fn IoRegisterDriverReinitialization(
		driver: *mut DRIVER_OBJECT,
		routine: extern "C" fn(*mut DRIVER_OBJECT, *mut c_void, u32),
		context: *mut c_void,
	);
	fn ZwWaitForSingleObject(
		handle: HANDLE,
		alertable: u8,
		timeout: *const LARGE_INTEGER,
	) -> NTSTATUS;
}

struct Line([u8; 128], usize);
impl Write for Line {
	fn write_str(&mut self, s: &str) -> fmt::Result {
		let n = s.len().min(self.0.len() - 1 - self.1);
		self.0[self.1..self.1 + n].copy_from_slice(&s.as_bytes()[..n]);
		self.1 += n;
		Ok(())
	}
}
pub fn line(args: fmt::Arguments<'_>) {
	let mut buf = Line([0; 128], 0);
	let _ = write!(buf, "[ide] {args}\r\n");
	unsafe {
		HalDisplayString(buf.0.as_ptr());
	}
}

struct Counts {
	address: AtomicPtr<c_void>,
	started: AtomicU32,
	done: AtomicU32,
	interrupts: AtomicU32,
	last: AtomicU32,
	resets: AtomicU32,
	ready: AtomicBool,
	samples: AtomicU32,
	serviced: AtomicU32,
	alt: AtomicU32,
	intr: AtomicU32,
}
static CHANNELS: [Counts; 3] = [const {
	Counts {
		address: AtomicPtr::new(ptr::null_mut()),
		started: AtomicU32::new(0),
		done: AtomicU32::new(0),
		interrupts: AtomicU32::new(0),
		last: AtomicU32::new(0),
		resets: AtomicU32::new(0),
		ready: AtomicBool::new(false),
		samples: AtomicU32::new(0),
		serviced: AtomicU32::new(0),
		alt: AtomicU32::new(0),
		intr: AtomicU32::new(0),
	}
}; 3];
fn channel(address: *mut c_void) -> Option<&'static Counts> {
	CHANNELS.iter().find(|c| c.address.load(Relaxed) == address)
}
static FINISHED: AtomicBool = AtomicBool::new(false);

/// Ties a channel index to its device extension and lists what was found.
pub fn attach(index: usize, dev_ext: *mut c_void, drives: &[DriveInfo]) {
	CHANNELS[index].address.store(dev_ext, Relaxed);
	for d in drives.iter().filter(|d| d.is_present()) {
		let model = core::str::from_utf8(&d.model).unwrap_or("?").trim();
		line(format_args!(
			"ch{index} t{} {:?} {model} DMA={}",
			d.target, d.kind, d.dma_enabled
		));
	}
	line(format_args!("ch{index} returning to SCSI port"));
}

pub fn ready(dev_ext: *mut c_void) {
	if let Some(c) = channel(dev_ext) {
		c.ready.store(true, Relaxed);
	}
}
pub fn started(dev_ext: *mut c_void, target: u8, opcode: u8) {
	if let Some(c) = channel(dev_ext) {
		c.last
			.store((u32::from(target) << 8) | u32::from(opcode), Relaxed);
		c.started.fetch_add(1, Relaxed);
	}
}
pub fn completed(dev_ext: *mut c_void) {
	if let Some(c) = channel(dev_ext) {
		c.done.fetch_add(1, Relaxed);
	}
}
pub fn interrupt(dev_ext: *mut c_void) {
	if let Some(c) = channel(dev_ext) {
		c.interrupts.fetch_add(1, Relaxed);
	}
}
pub fn reset(dev_ext: *mut c_void) {
	if let Some(c) = channel(dev_ext) {
		c.resets.fetch_add(1, Relaxed);
	}
}
/// Timer sample, kept apart from `interrupt` so a poll never looks like an IRQ.
#[cfg(feature = "pio-timer")]
pub fn sampled(dev_ext: *mut c_void, alt: u8, intr: u32) {
	if let Some(c) = channel(dev_ext) {
		c.samples.fetch_add(1, Relaxed);
		c.alt.store(u32::from(alt), Relaxed);
		c.intr.store(intr, Relaxed);
	}
}
#[cfg(feature = "pio-timer")]
pub fn serviced(dev_ext: *mut c_void) {
	if let Some(c) = channel(dev_ext) {
		c.serviced.fetch_add(1, Relaxed);
	}
}
/// True until the channel has seen either a timer sample or a real interrupt.
#[cfg(feature = "pio-timer")]
pub fn quiet(dev_ext: *mut c_void) -> bool {
	channel(dev_ext)
		.is_some_and(|c| c.samples.load(Relaxed) == 0 && c.interrupts.load(Relaxed) == 0)
}

fn report() {
	for (index, c) in CHANNELS.iter().enumerate() {
		if c.address.load(Relaxed).is_null() {
			continue;
		}
		let tag = c.last.load(Relaxed);
		line(format_args!(
			"ch{index} ready={} t{} op={:02x} sent={} done={} irq={} reset={}",
			c.ready.load(Relaxed) as u8,
			tag >> 8,
			tag & 255,
			c.started.load(Relaxed),
			c.done.load(Relaxed),
			c.interrupts.load(Relaxed),
			c.resets.load(Relaxed)
		));
		line(format_args!(
			"ch{index} polls={} serviced={} alt={:02x} intr={:08x}",
			c.samples.load(Relaxed),
			c.serviced.load(Relaxed),
			c.alt.load(Relaxed),
			c.intr.load(Relaxed)
		));
	}
}
extern "C" fn observe(_context: *mut c_void) {
	// Read only VPR, destination and task priority, never the interrupt
	// acknowledge register.
	let mpic = nt4_drv::IoMapping::map_uncached(0x80050000, 0x11000).ok();
	for tick in 1..=480 {
		if FINISHED.load(Relaxed) || ppc::delay_ms(250).is_err() || FINISHED.load(Relaxed) {
			break;
		}
		if matches!(tick, 8 | 20 | 60 | 140 | 260 | 480) {
			line(format_args!("{}s, waiting for reinit", tick / 4));
			report();
			if let Some(m) = &mpic {
				line(format_args!(
					"CTP={} 19={:08x}/{} 20={:08x}/{}",
					m.read_u32(0x10080),
					m.read_u32(19 * 32),
					m.read_u32(19 * 32 + 16),
					m.read_u32(20 * 32),
					m.read_u32(20 * 32 + 16)
				));
			}
		}
	}
	drop(mpic);
	unsafe {
		PsTerminateSystemThread(0);
	}
}
extern "C" fn reinit(_driver: *mut DRIVER_OBJECT, _context: *mut c_void, _count: u32) {
	FINISHED.store(true, Relaxed);
	line(format_args!("NT reinit reached"));
	report();
}
pub fn start() -> HANDLE {
	let mut handle = ptr::null_mut();
	let status = unsafe {
		PsCreateSystemThread(
			&mut handle,
			0x100000,
			ptr::null_mut(),
			ptr::null_mut(),
			ptr::null_mut(),
			observe,
			ptr::null_mut(),
		)
	};
	if status < 0 {
		line(format_args!("observer failed {status:08x}"));
		return ptr::null_mut();
	}
	handle
}
pub fn finish(handle: HANDLE, driver: *mut DRIVER_OBJECT, status: NTSTATUS) {
	if status >= 0 {
		unsafe {
			IoRegisterDriverReinitialization(driver, reinit, ptr::null_mut());
		}
	} else {
		FINISHED.store(true, Relaxed);
		// Keep the image resident until the worker is gone on failed
		// initialization.
		if !handle.is_null() {
			unsafe {
				ZwWaitForSingleObject(handle, 0, ptr::null());
			}
		}
	}
	if !handle.is_null() {
		unsafe {
			ZwClose(handle);
		}
	}
	line(format_args!("leaving DriverEntry {status:08x}"));
}
