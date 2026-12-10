// SPDX-License-Identifier: GPL-2.0-only
use crate::{
	device::Device,
	irp::Irp,
	status::{Result, Status},
};
use alloc::boxed::Box;
use core::{
	ptr,
	sync::atomic::{AtomicPtr, Ordering},
};
use nt4_ddk_sys::{
	DEVICE_OBJECT, DEVICE_TYPE, DRIVER_DISPATCH, DRIVER_OBJECT, DRIVER_UNLOAD, FILE_DEVICE_UNKNOWN,
	IRP, IRP_MJ_CLOSE, IRP_MJ_CREATE, IRP_MJ_DEVICE_CONTROL, IRP_MJ_READ, IRP_MJ_WRITE, NTSTATUS,
	OFF_DRIVER_MAJOR_FUNCTION, OFF_DRIVER_UNLOAD, UNICODE_STRING,
};

/// Context handed to [`Driver::init`] during `DriverEntry`.
pub struct DriverInit {
	raw: *mut DRIVER_OBJECT,
	registry_path: *const UNICODE_STRING,
}

impl DriverInit {
	/// Creates a `DriverInit` from `DriverEntry` arguments.
	///
	/// # Safety
	/// Both pointers must come directly from `DriverEntry`.
	#[must_use]
	pub unsafe fn from_raw(raw: *mut DRIVER_OBJECT, registry_path: *const UNICODE_STRING) -> Self {
		Self { raw, registry_path }
	}

	#[must_use]
	pub fn raw_driver_object(&self) -> *mut DRIVER_OBJECT {
		self.raw
	}

	#[must_use]
	pub fn raw_registry_path(&self) -> *const UNICODE_STRING {
		self.registry_path
	}

	/// Creates a `METHOD_BUFFERED` device (`FILE_DEVICE_UNKNOWN`) with a
	/// DosDevices symlink.
	pub fn create_buffered_device(
		&mut self,
		device_name: &str,
		dos_symlink: &str,
	) -> Result<Device> {
		unsafe {
			Device::create(
				self.raw,
				device_name,
				Some(dos_symlink),
				FILE_DEVICE_UNKNOWN,
				true,
			)
		}
	}

	/// Creates a device with full control over device type, symlink, and
	/// buffering mode.
	pub fn create_device(
		&mut self,
		device_name: &str,
		dos_symlink: Option<&str>,
		device_type: DEVICE_TYPE,
		buffered_io: bool,
	) -> Result<Device> {
		unsafe { Device::create(self.raw, device_name, dos_symlink, device_type, buffered_io) }
	}
}

/// Trait implemented by an NT 4.0 kernel driver.
///
/// Implementing [`Drop`] cleans up driver resources automatically on
/// `DriverUnload`.
pub trait Driver: Sized + Send + Sync + 'static {
	fn init(ctx: &mut DriverInit) -> Result<Self>;

	fn create(&self, _device: *mut DEVICE_OBJECT, _irp: &mut Irp) -> Result<usize> {
		Ok(0)
	}

	fn close(&self, _device: *mut DEVICE_OBJECT, _irp: &mut Irp) -> Result<usize> {
		Ok(0)
	}

	fn read(&self, _device: *mut DEVICE_OBJECT, _irp: &mut Irp) -> Result<usize> {
		Err(Status::INVALID_DEVICE_REQUEST)
	}

	fn write(&self, _device: *mut DEVICE_OBJECT, _irp: &mut Irp) -> Result<usize> {
		Err(Status::INVALID_DEVICE_REQUEST)
	}

	fn ioctl(&self, _device: *mut DEVICE_OBJECT, _irp: &mut Irp) -> Result<usize> {
		Err(Status::INVALID_DEVICE_REQUEST)
	}
}

/// Internal runtime glue invoked by [`define_driver!`].
pub struct DriverCell<D: Driver> {
	ptr: AtomicPtr<D>,
}

impl<D: Driver> DriverCell<D> {
	#[must_use]
	pub const fn new() -> Self {
		Self {
			ptr: AtomicPtr::new(ptr::null_mut()),
		}
	}

	/// Runs `D::init`, installs dispatch/unload handlers, and stores the boxed
	/// driver instance.
	///
	/// # Safety
	/// Must only be called once from `DriverEntry`.
	pub unsafe fn entry(
		&self,
		driver_object: *mut DRIVER_OBJECT,
		registry_path: *const UNICODE_STRING,
		unload: DRIVER_UNLOAD,
		create: DRIVER_DISPATCH,
		close: DRIVER_DISPATCH,
		read: DRIVER_DISPATCH,
		write: DRIVER_DISPATCH,
		ioctl: DRIVER_DISPATCH,
	) -> NTSTATUS {
		let mut ctx = unsafe { DriverInit::from_raw(driver_object, registry_path) };
		let drv = match D::init(&mut ctx) {
			Ok(drv) => drv,
			Err(err) => return err.raw(),
		};

		let boxed = Box::into_raw(Box::new(drv));
		self.ptr.store(boxed, Ordering::Release);

		unsafe {
			let base = driver_object.cast::<u8>();
			*base.add(OFF_DRIVER_UNLOAD).cast::<DRIVER_UNLOAD>() = unload;
			let major = base
				.add(OFF_DRIVER_MAJOR_FUNCTION)
				.cast::<DRIVER_DISPATCH>();
			*major.add(IRP_MJ_CREATE) = create;
			*major.add(IRP_MJ_CLOSE) = close;
			*major.add(IRP_MJ_READ) = read;
			*major.add(IRP_MJ_WRITE) = write;
			*major.add(IRP_MJ_DEVICE_CONTROL) = ioctl;
		}

		Status::SUCCESS.raw()
	}

	/// Drops the driver instance (and all RAII devices/mappings it owns) on
	/// `DriverUnload`.
	///
	/// # Safety
	/// Must only be called from `DriverUnload`.
	pub unsafe fn unload(&self) {
		let raw = self.ptr.swap(ptr::null_mut(), Ordering::AcqRel);
		if !raw.is_null() {
			drop(unsafe { Box::from_raw(raw) });
		}
	}

	/// Dispatches an IRP to a [`Driver`] method and completes it with the
	/// returned result.
	///
	/// # Safety
	/// Must only be called from an NT IRP dispatch callback.
	pub unsafe fn dispatch(
		&self,
		device: *mut DEVICE_OBJECT,
		raw_irp: *mut IRP,
		handler: fn(&D, *mut DEVICE_OBJECT, &mut Irp) -> Result<usize>,
	) -> NTSTATUS {
		let mut irp = unsafe { Irp::from_raw(raw_irp) };
		let raw = self.ptr.load(Ordering::Acquire);
		if raw.is_null() {
			return irp.complete(Status::DEVICE_NOT_READY, 0);
		}
		let drv = unsafe { &*raw };
		match handler(drv, device, &mut irp) {
			Ok(info) => irp.complete(Status::SUCCESS, info),
			Err(status) => irp.complete(status, 0),
		}
	}
}

/// Defines `DriverEntry`, `DriverUnload`, IRP dispatch thunks, the
/// `NonPagedPool` global allocator, and the kernel panic handler for a
/// [`Driver`] type.
#[macro_export]
macro_rules! define_driver {
	($driver_ty:ty, tag = $pool_tag:expr) => {
		#[global_allocator]
		static __NT4_POOL_ALLOC: $crate::PoolAllocator = $crate::PoolAllocator::new($pool_tag);

		static __NT4_DRIVER_CELL: $crate::driver::DriverCell<$driver_ty> =
			$crate::driver::DriverCell::new();

		#[panic_handler]
		fn __nt4_panic(info: &core::panic::PanicInfo<'_>) -> ! {
			$crate::dbg_println!("[nt4-drv] PANIC: {}", info);
			loop {
				core::hint::spin_loop();
			}
		}

		extern "C" fn __nt4_unload(_driver: *mut $crate::sys::DRIVER_OBJECT) {
			unsafe { __NT4_DRIVER_CELL.unload() };
		}

		extern "C" fn __nt4_create(
			device: *mut $crate::sys::DEVICE_OBJECT,
			irp: *mut $crate::sys::IRP,
		) -> $crate::sys::NTSTATUS {
			unsafe {
				__NT4_DRIVER_CELL.dispatch(device, irp, <$driver_ty as $crate::Driver>::create)
			}
		}

		extern "C" fn __nt4_close(
			device: *mut $crate::sys::DEVICE_OBJECT,
			irp: *mut $crate::sys::IRP,
		) -> $crate::sys::NTSTATUS {
			unsafe {
				__NT4_DRIVER_CELL.dispatch(device, irp, <$driver_ty as $crate::Driver>::close)
			}
		}

		extern "C" fn __nt4_read(
			device: *mut $crate::sys::DEVICE_OBJECT,
			irp: *mut $crate::sys::IRP,
		) -> $crate::sys::NTSTATUS {
			unsafe { __NT4_DRIVER_CELL.dispatch(device, irp, <$driver_ty as $crate::Driver>::read) }
		}

		extern "C" fn __nt4_write(
			device: *mut $crate::sys::DEVICE_OBJECT,
			irp: *mut $crate::sys::IRP,
		) -> $crate::sys::NTSTATUS {
			unsafe {
				__NT4_DRIVER_CELL.dispatch(device, irp, <$driver_ty as $crate::Driver>::write)
			}
		}

		extern "C" fn __nt4_ioctl(
			device: *mut $crate::sys::DEVICE_OBJECT,
			irp: *mut $crate::sys::IRP,
		) -> $crate::sys::NTSTATUS {
			unsafe {
				__NT4_DRIVER_CELL.dispatch(device, irp, <$driver_ty as $crate::Driver>::ioctl)
			}
		}

		#[unsafe(no_mangle)]
		pub extern "C" fn DriverEntry(
			driver_object: *mut $crate::sys::DRIVER_OBJECT,
			registry_path: *const $crate::sys::UNICODE_STRING,
		) -> $crate::sys::NTSTATUS {
			unsafe {
				__NT4_DRIVER_CELL.entry(
					driver_object,
					registry_path,
					__nt4_unload,
					__nt4_create,
					__nt4_close,
					__nt4_read,
					__nt4_write,
					__nt4_ioctl,
				)
			}
		}
	};
}
