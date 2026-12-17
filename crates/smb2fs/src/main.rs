// SPDX-License-Identifier: GPL-2.0-only
//! NT 4.0 PowerPC kernel-mode SMB 2/3 filesystem redirector bridge
//! (`smb2fs.sys`).
//!
//! Creates `\Device\Smb2FsCtl` for `smb2mount.exe` and dynamically creates
//! `\Device\Smb2Fs_<Letter>` (`FILE_DEVICE_NETWORK_FILE_SYSTEM`) +
//! `\DosDevices\<Letter>:` for each mounted share. All filesystem IRPs are
//! forwarded to user mode via inverted-call IOCTLs so networking and crypto
//! never touch kernel space.
#![no_std]
#![no_main]

extern crate alloc;

mod fs_dispatch;
mod mounts;
mod nt_helpers;
mod queue;

use crate::{
	mounts::{DEV_KIND_CONTROL, DEV_KIND_MOUNT, DevExt, MountTable},
	nt_helpers::{device_extension, irp_complete, irp_stack, irp_system_buffer, stack_ioctl},
	queue::RequestQueue,
};
use alloc::boxed::Box;
use core::{
	mem::size_of,
	ptr, slice,
	sync::atomic::{AtomicPtr, AtomicUsize, Ordering},
};
use nt4_drv::{
	NtUnicodeString, PoolAllocator, dbg_println,
	sys::{
		DEVICE_OBJECT, DO_BUFFERED_IO, DRIVER_DISPATCH, DRIVER_OBJECT, DRIVER_UNLOAD, IRP,
		IRP_MJ_CLEANUP, IRP_MJ_CLOSE, IRP_MJ_CREATE, IRP_MJ_DEVICE_CONTROL,
		IRP_MJ_DIRECTORY_CONTROL, IRP_MJ_FILE_SYSTEM_CONTROL, IRP_MJ_FLUSH_BUFFERS,
		IRP_MJ_QUERY_INFORMATION, IRP_MJ_QUERY_VOLUME_INFORMATION, IRP_MJ_READ,
		IRP_MJ_SET_INFORMATION, IRP_MJ_WRITE, IoCreateDevice, IoCreateSymbolicLink, IoDeleteDevice,
		IoDeleteSymbolicLink, NT_SUCCESS, NTSTATUS, OFF_DEVICE_FLAGS, OFF_DRIVER_MAJOR_FUNCTION,
		OFF_DRIVER_UNLOAD, STATUS_BUFFER_TOO_SMALL, STATUS_DEVICE_NOT_READY,
		STATUS_INVALID_DEVICE_REQUEST, STATUS_INVALID_PARAMETER, STATUS_SUCCESS, UNICODE_STRING,
	},
};
use smb2_ipc::{
	CTL_DEVICE_DOS_PATH, CTL_DEVICE_NT_PATH, FILE_DEVICE_SMB2FS, IOCTL_SMB2_GET_REQ,
	IOCTL_SMB2_MOUNT, IOCTL_SMB2_PUT_RESP, IOCTL_SMB2_SHUTDOWN, IOCTL_SMB2_UNMOUNT, MountRequest,
	MountResponse, UnmountRequest,
};

#[global_allocator]
static ALLOC: PoolAllocator = PoolAllocator::new(*b"Smb2");

#[panic_handler]
fn panic_handler(info: &core::panic::PanicInfo<'_>) -> ! {
	dbg_println!("[smb2fs] PANIC: {}", info);
	loop {
		core::hint::spin_loop();
	}
}

struct Smb2Driver {
	ctl_device: *mut DEVICE_OBJECT,
	ctl_dos_link: NtUnicodeString,
	ctl_open_count: AtomicUsize,
	queue: RequestQueue,
	mounts: MountTable,
}

unsafe impl Send for Smb2Driver {}
unsafe impl Sync for Smb2Driver {}

static DRIVER_STATE: AtomicPtr<Smb2Driver> = AtomicPtr::new(ptr::null_mut());

fn get_driver() -> Option<&'static Smb2Driver> {
	let p = DRIVER_STATE.load(Ordering::Acquire);
	if p.is_null() {
		None
	} else {
		Some(unsafe { &*p })
	}
}

unsafe fn dev_kind(dev: *mut DEVICE_OBJECT) -> u32 {
	unsafe { (*device_extension::<DevExt>(dev)).kind }
}

extern "C" fn drv_unload(_driver: *mut DRIVER_OBJECT) {
	let raw = DRIVER_STATE.swap(ptr::null_mut(), Ordering::AcqRel);
	if raw.is_null() {
		return;
	}
	let drv = unsafe { Box::from_raw(raw) };
	drv.queue.abort_all_and_shutdown();
	drv.mounts.unmount_all();
	unsafe {
		let raw = drv.ctl_dos_link.as_raw();
		IoDeleteSymbolicLink(&raw);
		IoDeleteDevice(drv.ctl_device);
	}
	dbg_println!("[smb2fs] unloaded");
}

extern "C" fn drv_create(dev: *mut DEVICE_OBJECT, irp: *mut IRP) -> NTSTATUS {
	let Some(drv) = get_driver() else {
		return unsafe { irp_complete(irp, STATUS_DEVICE_NOT_READY, 0) };
	};
	unsafe {
		match dev_kind(dev) {
			DEV_KIND_CONTROL => {
				drv.ctl_open_count.fetch_add(1, Ordering::AcqRel);
				drv.queue.mark_daemon_connected();
				irp_complete(irp, STATUS_SUCCESS, 0)
			}
			DEV_KIND_MOUNT => fs_dispatch::dispatch_create(&drv.queue, dev, irp),
			_ => irp_complete(irp, STATUS_INVALID_DEVICE_REQUEST, 0),
		}
	}
}

extern "C" fn drv_cleanup(dev: *mut DEVICE_OBJECT, irp: *mut IRP) -> NTSTATUS {
	let Some(drv) = get_driver() else {
		return unsafe { irp_complete(irp, STATUS_SUCCESS, 0) };
	};
	unsafe {
		match dev_kind(dev) {
			DEV_KIND_CONTROL => {
				// Only tear down mounts when the last control handle closes.
				if drv.ctl_open_count.fetch_sub(1, Ordering::AcqRel) == 1 {
					drv.queue.abort_all_and_shutdown();
					drv.mounts.unmount_all();
				}
				irp_complete(irp, STATUS_SUCCESS, 0)
			}
			DEV_KIND_MOUNT => fs_dispatch::dispatch_cleanup(&drv.queue, dev, irp),
			_ => irp_complete(irp, STATUS_SUCCESS, 0),
		}
	}
}

extern "C" fn drv_close(dev: *mut DEVICE_OBJECT, irp: *mut IRP) -> NTSTATUS {
	let Some(drv) = get_driver() else {
		return unsafe { irp_complete(irp, STATUS_SUCCESS, 0) };
	};
	unsafe {
		match dev_kind(dev) {
			DEV_KIND_CONTROL => irp_complete(irp, STATUS_SUCCESS, 0),
			DEV_KIND_MOUNT => fs_dispatch::dispatch_close(&drv.queue, dev, irp),
			_ => irp_complete(irp, STATUS_SUCCESS, 0),
		}
	}
}

extern "C" fn drv_read(dev: *mut DEVICE_OBJECT, irp: *mut IRP) -> NTSTATUS {
	let Some(drv) = get_driver() else {
		return unsafe { irp_complete(irp, STATUS_DEVICE_NOT_READY, 0) };
	};
	unsafe {
		if dev_kind(dev) == DEV_KIND_MOUNT {
			fs_dispatch::dispatch_read(&drv.queue, dev, irp)
		} else {
			irp_complete(irp, STATUS_INVALID_DEVICE_REQUEST, 0)
		}
	}
}

extern "C" fn drv_write(dev: *mut DEVICE_OBJECT, irp: *mut IRP) -> NTSTATUS {
	let Some(drv) = get_driver() else {
		return unsafe { irp_complete(irp, STATUS_DEVICE_NOT_READY, 0) };
	};
	unsafe {
		if dev_kind(dev) == DEV_KIND_MOUNT {
			fs_dispatch::dispatch_write(&drv.queue, dev, irp)
		} else {
			irp_complete(irp, STATUS_INVALID_DEVICE_REQUEST, 0)
		}
	}
}

extern "C" fn drv_query_dir(dev: *mut DEVICE_OBJECT, irp: *mut IRP) -> NTSTATUS {
	let Some(drv) = get_driver() else {
		return unsafe { irp_complete(irp, STATUS_DEVICE_NOT_READY, 0) };
	};
	unsafe {
		if dev_kind(dev) == DEV_KIND_MOUNT {
			fs_dispatch::dispatch_directory_control(&drv.queue, dev, irp)
		} else {
			irp_complete(irp, STATUS_INVALID_DEVICE_REQUEST, 0)
		}
	}
}

extern "C" fn drv_query_info(dev: *mut DEVICE_OBJECT, irp: *mut IRP) -> NTSTATUS {
	let Some(drv) = get_driver() else {
		return unsafe { irp_complete(irp, STATUS_DEVICE_NOT_READY, 0) };
	};
	unsafe {
		if dev_kind(dev) == DEV_KIND_MOUNT {
			fs_dispatch::dispatch_query_info(&drv.queue, dev, irp)
		} else {
			irp_complete(irp, STATUS_INVALID_DEVICE_REQUEST, 0)
		}
	}
}

extern "C" fn drv_set_info(dev: *mut DEVICE_OBJECT, irp: *mut IRP) -> NTSTATUS {
	let Some(drv) = get_driver() else {
		return unsafe { irp_complete(irp, STATUS_DEVICE_NOT_READY, 0) };
	};
	unsafe {
		if dev_kind(dev) == DEV_KIND_MOUNT {
			fs_dispatch::dispatch_set_info(&drv.queue, dev, irp)
		} else {
			irp_complete(irp, STATUS_INVALID_DEVICE_REQUEST, 0)
		}
	}
}

extern "C" fn drv_query_volume(dev: *mut DEVICE_OBJECT, irp: *mut IRP) -> NTSTATUS {
	let Some(drv) = get_driver() else {
		return unsafe { irp_complete(irp, STATUS_DEVICE_NOT_READY, 0) };
	};
	unsafe {
		if dev_kind(dev) == DEV_KIND_MOUNT {
			fs_dispatch::dispatch_query_volume(&drv.queue, dev, irp)
		} else {
			irp_complete(irp, STATUS_INVALID_DEVICE_REQUEST, 0)
		}
	}
}

extern "C" fn drv_flush(dev: *mut DEVICE_OBJECT, irp: *mut IRP) -> NTSTATUS {
	let Some(drv) = get_driver() else {
		return unsafe { irp_complete(irp, STATUS_DEVICE_NOT_READY, 0) };
	};
	unsafe {
		if dev_kind(dev) == DEV_KIND_MOUNT {
			fs_dispatch::dispatch_flush(&drv.queue, dev, irp)
		} else {
			irp_complete(irp, STATUS_INVALID_DEVICE_REQUEST, 0)
		}
	}
}

extern "C" fn drv_fsctl(dev: *mut DEVICE_OBJECT, irp: *mut IRP) -> NTSTATUS {
	unsafe { fs_dispatch::dispatch_unsupported(dev, irp) }
}

extern "C" fn drv_ioctl(dev: *mut DEVICE_OBJECT, irp: *mut IRP) -> NTSTATUS {
	let Some(drv) = get_driver() else {
		return unsafe { irp_complete(irp, STATUS_DEVICE_NOT_READY, 0) };
	};
	unsafe {
		if dev_kind(dev) != DEV_KIND_CONTROL {
			return irp_complete(irp, STATUS_INVALID_DEVICE_REQUEST, 0);
		}
		let stack = irp_stack(irp);
		let (code, in_len, out_len) = stack_ioctl(stack);
		let sys_buf = irp_system_buffer(irp);

		match code {
			IOCTL_SMB2_MOUNT => {
				if in_len < size_of::<MountRequest>()
					|| out_len < size_of::<MountResponse>()
					|| sys_buf.is_null()
				{
					return irp_complete(irp, STATUS_BUFFER_TOO_SMALL, 0);
				}
				let req: MountRequest = ptr::read_unaligned(sys_buf.cast::<MountRequest>());
				match drv.mounts.mount(&req) {
					Ok(mount_id) => {
						let resp = MountResponse { mount_id };
						ptr::write_unaligned(sys_buf.cast::<MountResponse>(), resp);
						irp_complete(irp, STATUS_SUCCESS, size_of::<MountResponse>())
					}
					Err(status) => irp_complete(irp, status, 0),
				}
			}
			IOCTL_SMB2_UNMOUNT => {
				if in_len < size_of::<UnmountRequest>() || sys_buf.is_null() {
					return irp_complete(irp, STATUS_INVALID_PARAMETER, 0);
				}
				let req: UnmountRequest = ptr::read_unaligned(sys_buf.cast::<UnmountRequest>());
				drv.queue.abort_mount(req.mount_id);
				match drv.mounts.unmount(req.mount_id) {
					Ok(()) => irp_complete(irp, STATUS_SUCCESS, 0),
					Err(status) => irp_complete(irp, status, 0),
				}
			}
			IOCTL_SMB2_GET_REQ => {
				if out_len == 0 || sys_buf.is_null() {
					return irp_complete(irp, STATUS_BUFFER_TOO_SMALL, 0);
				}
				let out_slice = slice::from_raw_parts_mut(sys_buf, out_len);
				match drv.queue.pop_into_buffer(out_slice) {
					Ok(written) => irp_complete(irp, STATUS_SUCCESS, written),
					Err(status) => irp_complete(irp, status, 0),
				}
			}
			IOCTL_SMB2_PUT_RESP => {
				if in_len == 0 || sys_buf.is_null() {
					return irp_complete(irp, STATUS_INVALID_PARAMETER, 0);
				}
				let in_slice = slice::from_raw_parts(sys_buf, in_len);
				match drv.queue.complete_from_buffer(in_slice) {
					Ok(()) => irp_complete(irp, STATUS_SUCCESS, 0),
					Err(status) => irp_complete(irp, status, 0),
				}
			}
			IOCTL_SMB2_SHUTDOWN => {
				drv.queue.abort_all_and_shutdown();
				drv.mounts.unmount_all();
				irp_complete(irp, STATUS_SUCCESS, 0)
			}
			_ => irp_complete(irp, STATUS_INVALID_DEVICE_REQUEST, 0),
		}
	}
}

#[unsafe(no_mangle)]
pub extern "C" fn DriverEntry(
	driver_object: *mut DRIVER_OBJECT,
	_registry_path: *const UNICODE_STRING,
) -> NTSTATUS {
	let ctl_nt = NtUnicodeString::from_str(CTL_DEVICE_NT_PATH);
	let ctl_dos = NtUnicodeString::from_str(CTL_DEVICE_DOS_PATH);

	let mut ctl_dev: *mut DEVICE_OBJECT = ptr::null_mut();
	let ctl_nt_raw = ctl_nt.as_raw();
	let ctl_dos_raw = ctl_dos.as_raw();
	let status = unsafe {
		IoCreateDevice(
			driver_object,
			size_of::<DevExt>() as u32,
			&ctl_nt_raw,
			FILE_DEVICE_SMB2FS,
			0,
			0,
			&mut ctl_dev,
		)
	};
	if !NT_SUCCESS(status) {
		return status;
	}

	unsafe {
		let ext = &mut *device_extension::<DevExt>(ctl_dev);
		ext.kind = DEV_KIND_CONTROL;
		let flags = ctl_dev.cast::<u8>().add(OFF_DEVICE_FLAGS).cast::<u32>();
		*flags |= DO_BUFFERED_IO;

		let link_st = IoCreateSymbolicLink(&ctl_dos_raw, &ctl_nt_raw);
		if !NT_SUCCESS(link_st) {
			IoDeleteDevice(ctl_dev);
			return link_st;
		}
	}

	let state = Box::new(Smb2Driver {
		ctl_device: ctl_dev,
		ctl_dos_link: ctl_dos,
		ctl_open_count: AtomicUsize::new(0),
		queue: RequestQueue::new(),
		mounts: MountTable::new(driver_object),
	});
	DRIVER_STATE.store(Box::into_raw(state), Ordering::Release);

	unsafe {
		let base = driver_object.cast::<u8>();
		*base.add(OFF_DRIVER_UNLOAD).cast::<DRIVER_UNLOAD>() = drv_unload;
		let major = base
			.add(OFF_DRIVER_MAJOR_FUNCTION)
			.cast::<DRIVER_DISPATCH>();
		*major.add(IRP_MJ_CREATE) = drv_create;
		*major.add(IRP_MJ_CLEANUP) = drv_cleanup;
		*major.add(IRP_MJ_CLOSE) = drv_close;
		*major.add(IRP_MJ_READ) = drv_read;
		*major.add(IRP_MJ_WRITE) = drv_write;
		*major.add(IRP_MJ_QUERY_INFORMATION) = drv_query_info;
		*major.add(IRP_MJ_SET_INFORMATION) = drv_set_info;
		*major.add(IRP_MJ_FLUSH_BUFFERS) = drv_flush;
		*major.add(IRP_MJ_QUERY_VOLUME_INFORMATION) = drv_query_volume;
		*major.add(IRP_MJ_DIRECTORY_CONTROL) = drv_query_dir;
		*major.add(IRP_MJ_FILE_SYSTEM_CONTROL) = drv_fsctl;
		*major.add(IRP_MJ_DEVICE_CONTROL) = drv_ioctl;
	}

	dbg_println!("[smb2fs] loaded");
	STATUS_SUCCESS
}
