// SPDX-License-Identifier: GPL-2.0-only
//! Low-level NT 4.0 kernel helpers for `IRP`, `FILE_OBJECT`, `MDL`, `KEVENT`,
//! `SmbFcb`, and UTF-16 path normalization.

use alloc::vec::Vec;
use core::{cell::UnsafeCell, ffi::c_void, mem::MaybeUninit, ptr, slice};
use nt4_drv::sys::{
	DEVICE_OBJECT, ERESOURCE, ExDeleteResourceLite, ExInitializeResourceLite,
	FSRTL_COMMON_FCB_HEADER, IO_NO_INCREMENT, IO_STATUS_BLOCK, IRP, IofCompleteRequest, KEVENT,
	KeClearEvent, KeInitializeEvent, KeSetEvent, KeWaitForSingleObject, LARGE_INTEGER,
	MDL_MAPPED_TO_SYSTEM_VA, MDL_SOURCE_IS_NONPAGED_POOL, MmMapLockedPages, NTSTATUS,
	OFF_FILEOBJ_CURRENT_OFFSET, OFF_FILEOBJ_FILENAME, OFF_FILEOBJ_FLAGS, OFF_FILEOBJ_FS_CONTEXT,
	OFF_FILEOBJ_RELATED_FO, OFF_FILEOBJ_SECTION_PTR, OFF_IOSTACK_CREATE_FILE_ATTRS,
	OFF_IOSTACK_CREATE_OPTIONS, OFF_IOSTACK_CREATE_SEC_CTX, OFF_IOSTACK_CREATE_SHARE_ACCESS,
	OFF_IOSTACK_FILE_OBJECT, OFF_IOSTACK_FLAGS, OFF_IOSTACK_IOCTL_CODE, OFF_IOSTACK_IOCTL_IN_LEN,
	OFF_IOSTACK_IOCTL_OUT_LEN, OFF_IOSTACK_MINOR_FUNCTION, OFF_IOSTACK_QDIR_CLASS,
	OFF_IOSTACK_QDIR_FILENAME, OFF_IOSTACK_QDIR_LEN, OFF_IOSTACK_QFILE_CLASS,
	OFF_IOSTACK_QFILE_LEN, OFF_IOSTACK_QVOL_CLASS, OFF_IOSTACK_QVOL_LEN, OFF_IOSTACK_READ_LEN,
	OFF_IOSTACK_READ_OFFSET, OFF_IOSTACK_SFILE_CLASS, OFF_IOSTACK_SFILE_LEN,
	OFF_IOSTACK_SFILE_REPLACE, OFF_IOSTACK_WRITE_LEN, OFF_IOSTACK_WRITE_OFFSET, OFF_IRP_CUR_STACK,
	OFF_IRP_FLAGS, OFF_IRP_IO_STATUS, OFF_IRP_MDL_ADDRESS, OFF_IRP_SYSTEM_BUFFER, OFF_MDL_FLAGS,
	OFF_MDL_MAPPED_SYSTEM_VA, OFF_SECCTX_DESIRED_ACCESS, SECTION_OBJECT_POINTERS, UNICODE_STRING,
};

/// Notification-event wrapper (`KEVENT` in NT kernel memory).
pub struct KernelEvent {
	inner: UnsafeCell<KEVENT>,
}

unsafe impl Send for KernelEvent {}
unsafe impl Sync for KernelEvent {}

impl KernelEvent {
	/// Allocates a notification event on the heap so its address never moves
	/// after `KeInitializeEvent`.
	#[must_use]
	pub fn new_boxed(signaled: bool) -> alloc::boxed::Box<Self> {
		let b = alloc::boxed::Box::new(Self {
			inner: UnsafeCell::new(unsafe { MaybeUninit::zeroed().assume_init() }),
		});
		unsafe {
			// NotificationEvent = 0
			KeInitializeEvent(b.inner.get(), 0, u8::from(signaled));
		}
		b
	}

	pub fn set(&self) {
		unsafe {
			KeSetEvent(self.inner.get(), 0, 0);
		}
	}

	pub fn clear(&self) {
		unsafe {
			KeClearEvent(self.inner.get());
		}
	}

	/// Waits at `KernelMode` (non-alertable) with an optional relative timeout
	/// in milliseconds.
	pub fn wait_ms(&self, timeout_ms: Option<u32>) -> NTSTATUS {
		let li = timeout_ms.map(|ms| LARGE_INTEGER::from_i64(-(ms as i64) * 10_000));
		let ptr = match &li {
			Some(v) => v as *const LARGE_INTEGER,
			None => ptr::null(),
		};
		unsafe { KeWaitForSingleObject(self.inner.get().cast(), 0, 0, 0, ptr) }
	}
}

/// Per-open-file context stored in `FILE_OBJECT->FsContext`.
///
/// `header` MUST be the first field (`#[repr(C)]`) because NT's Memory Manager
/// (`FsRtlAcquireFileExclusive`) casts `FileObject->FsContext` straight to
/// `PFSRTL_COMMON_FCB_HEADER` when creating image/data sections.
#[repr(C)]
pub struct SmbFcb {
	pub header: FSRTL_COMMON_FCB_HEADER,
	pub resource: ERESOURCE,
	pub paging_resource: ERESOURCE,
	pub section_ptrs: SECTION_OBJECT_POINTERS,
	pub mount_id: u32,
	pub remote_handle: u64,
	pub is_dir: bool,
	pub is_volume: bool,
	pub file_attrs: u32,
	pub path_utf16: Vec<u16>,
	pub dir_pattern: Vec<u16>,
	pub dir_started: bool,
}

impl SmbFcb {
	/// Allocates a pinned heap `SmbFcb`, initializes its NT `ERESOURCE`s, and
	/// wires `header.resource` / `header.paging_io_resource` to its stable
	/// address.
	#[must_use]
	pub fn new_raw(
		mount_id: u32,
		remote_handle: u64,
		is_dir: bool,
		is_volume: bool,
		file_attrs: u32,
		file_size: u64,
		alloc_size: u64,
		path_utf16: Vec<u16>,
	) -> *mut Self {
		let raw = alloc::boxed::Box::into_raw(alloc::boxed::Box::new(Self {
			header: FSRTL_COMMON_FCB_HEADER {
				node_type_code: 0x0502,
				node_byte_size: core::mem::size_of::<FSRTL_COMMON_FCB_HEADER>() as i16,
				flags: 0,
				is_fast_io_possible: 0,
				flags2: 0,
				reserved: 0,
				resource: ptr::null_mut(),
				paging_io_resource: ptr::null_mut(),
				allocation_size: LARGE_INTEGER::from_u64(alloc_size),
				file_size: LARGE_INTEGER::from_u64(file_size),
				valid_data_length: LARGE_INTEGER::from_u64(file_size),
			},
			resource: unsafe { MaybeUninit::zeroed().assume_init() },
			paging_resource: unsafe { MaybeUninit::zeroed().assume_init() },
			section_ptrs: SECTION_OBJECT_POINTERS {
				data_section_object: ptr::null_mut(),
				shared_cache_map: ptr::null_mut(),
				image_section_object: ptr::null_mut(),
			},
			mount_id,
			remote_handle,
			is_dir,
			is_volume,
			file_attrs,
			path_utf16,
			dir_pattern: Vec::new(),
			dir_started: false,
		}));
		unsafe {
			let fcb = &mut *raw;
			ExInitializeResourceLite(&mut fcb.resource);
			ExInitializeResourceLite(&mut fcb.paging_resource);
			fcb.header.resource = &mut fcb.resource;
			fcb.header.paging_io_resource = &mut fcb.paging_resource;
		}
		raw
	}

	/// Destroys the NT resources and frees the `SmbFcb`.
	///
	/// # Safety
	/// `raw` must have come from [`Self::new_raw`] and no longer be referenced
	/// by any `FILE_OBJECT`.
	pub unsafe fn destroy_raw(raw: *mut Self) {
		if raw.is_null() {
			return;
		}
		unsafe {
			let fcb = &mut *raw;
			ExDeleteResourceLite(&mut fcb.resource);
			ExDeleteResourceLite(&mut fcb.paging_resource);
			drop(alloc::boxed::Box::from_raw(raw));
		}
	}
}

#[inline]
pub unsafe fn irp_stack(irp: *mut IRP) -> *const u8 {
	unsafe { *irp.cast::<u8>().add(OFF_IRP_CUR_STACK).cast::<*const u8>() }
}

#[inline]
pub unsafe fn irp_flags(irp: *mut IRP) -> u32 {
	unsafe { *irp.cast::<u8>().add(OFF_IRP_FLAGS).cast::<u32>() }
}

#[inline]
pub unsafe fn irp_system_buffer(irp: *mut IRP) -> *mut u8 {
	unsafe {
		*irp.cast::<u8>()
			.add(OFF_IRP_SYSTEM_BUFFER)
			.cast::<*mut u8>()
	}
}

#[inline]
pub unsafe fn irp_mdl(irp: *mut IRP) -> *mut c_void {
	unsafe {
		*irp.cast::<u8>()
			.add(OFF_IRP_MDL_ADDRESS)
			.cast::<*mut c_void>()
	}
}

/// Returns a kernel-accessible data pointer for `IRP_MJ_READ` / `IRP_MJ_WRITE`,
/// handling both `DO_BUFFERED_IO` (`SystemBuffer`) and Memory Manager paging
/// I/O (`MdlAddress`).
pub unsafe fn irp_rw_buffer(irp: *mut IRP) -> *mut u8 {
	unsafe {
		let mdl = irp_mdl(irp);
		if !mdl.is_null() {
			let flags = *mdl.cast::<u8>().add(OFF_MDL_FLAGS).cast::<u16>();
			if flags & (MDL_MAPPED_TO_SYSTEM_VA | MDL_SOURCE_IS_NONPAGED_POOL) != 0 {
				return *mdl
					.cast::<u8>()
					.add(OFF_MDL_MAPPED_SYSTEM_VA)
					.cast::<*mut u8>();
			}
			// KernelMode = 0
			return MmMapLockedPages(mdl, 0).cast::<u8>();
		}
		irp_system_buffer(irp)
	}
}

#[inline]
pub unsafe fn irp_complete(irp: *mut IRP, status: NTSTATUS, info: usize) -> NTSTATUS {
	unsafe {
		let iosb = &mut *irp
			.cast::<u8>()
			.add(OFF_IRP_IO_STATUS)
			.cast::<IO_STATUS_BLOCK>();
		iosb.status = status;
		iosb.information = info;
		IofCompleteRequest(irp, IO_NO_INCREMENT);
	}
	status
}

#[inline]
pub unsafe fn stack_minor(stack: *const u8) -> u8 {
	unsafe { *stack.add(OFF_IOSTACK_MINOR_FUNCTION) }
}

#[inline]
pub unsafe fn stack_flags(stack: *const u8) -> u8 {
	unsafe { *stack.add(OFF_IOSTACK_FLAGS) }
}

#[inline]
pub unsafe fn stack_file_object(stack: *const u8) -> *mut u8 {
	unsafe { *stack.add(OFF_IOSTACK_FILE_OBJECT).cast::<*mut u8>() }
}

#[inline]
pub unsafe fn stack_ioctl(stack: *const u8) -> (u32, usize, usize) {
	unsafe {
		let code = *stack.add(OFF_IOSTACK_IOCTL_CODE).cast::<u32>();
		let in_len = *stack.add(OFF_IOSTACK_IOCTL_IN_LEN).cast::<u32>() as usize;
		let out_len = *stack.add(OFF_IOSTACK_IOCTL_OUT_LEN).cast::<u32>() as usize;
		(code, in_len, out_len)
	}
}

#[inline]
pub unsafe fn stack_create_params(stack: *const u8) -> (u32, u32, u32, u32, u32) {
	unsafe {
		let sec_ctx = *stack.add(OFF_IOSTACK_CREATE_SEC_CTX).cast::<*const u8>();
		let desired_access = if sec_ctx.is_null() {
			0
		} else {
			*sec_ctx.add(OFF_SECCTX_DESIRED_ACCESS).cast::<u32>()
		};
		let options_raw = *stack.add(OFF_IOSTACK_CREATE_OPTIONS).cast::<u32>();
		let disposition = (options_raw >> 24) & 0xFF;
		let create_options = options_raw & 0x00FF_FFFF;
		let file_attrs = *stack.add(OFF_IOSTACK_CREATE_FILE_ATTRS).cast::<u16>() as u32;
		let share_access = *stack.add(OFF_IOSTACK_CREATE_SHARE_ACCESS).cast::<u16>() as u32;
		(
			desired_access,
			disposition,
			create_options,
			file_attrs,
			share_access,
		)
	}
}

#[inline]
pub unsafe fn stack_read_params(stack: *const u8) -> (usize, i64) {
	unsafe {
		let len = *stack.add(OFF_IOSTACK_READ_LEN).cast::<u32>() as usize;
		let off = *stack.add(OFF_IOSTACK_READ_OFFSET).cast::<i64>();
		(len, off)
	}
}

#[inline]
pub unsafe fn stack_write_params(stack: *const u8) -> (usize, i64) {
	unsafe {
		let len = *stack.add(OFF_IOSTACK_WRITE_LEN).cast::<u32>() as usize;
		let off = *stack.add(OFF_IOSTACK_WRITE_OFFSET).cast::<i64>();
		(len, off)
	}
}

#[inline]
pub unsafe fn stack_qfile_params(stack: *const u8) -> (usize, u32) {
	unsafe {
		let len = *stack.add(OFF_IOSTACK_QFILE_LEN).cast::<u32>() as usize;
		let cls = *stack.add(OFF_IOSTACK_QFILE_CLASS).cast::<u32>();
		(len, cls)
	}
}

#[inline]
pub unsafe fn stack_sfile_params(stack: *const u8) -> (usize, u32, bool) {
	unsafe {
		let len = *stack.add(OFF_IOSTACK_SFILE_LEN).cast::<u32>() as usize;
		let cls = *stack.add(OFF_IOSTACK_SFILE_CLASS).cast::<u32>();
		let replace = *stack.add(OFF_IOSTACK_SFILE_REPLACE) != 0;
		(len, cls, replace)
	}
}

#[inline]
pub unsafe fn stack_qvol_params(stack: *const u8) -> (usize, u32) {
	unsafe {
		let len = *stack.add(OFF_IOSTACK_QVOL_LEN).cast::<u32>() as usize;
		let cls = *stack.add(OFF_IOSTACK_QVOL_CLASS).cast::<u32>();
		(len, cls)
	}
}

#[inline]
pub unsafe fn stack_qdir_params(stack: *const u8) -> (usize, *const UNICODE_STRING, u32) {
	unsafe {
		let len = *stack.add(OFF_IOSTACK_QDIR_LEN).cast::<u32>() as usize;
		let fname = *stack
			.add(OFF_IOSTACK_QDIR_FILENAME)
			.cast::<*const UNICODE_STRING>();
		let cls = *stack.add(OFF_IOSTACK_QDIR_CLASS).cast::<u32>();
		(len, fname, cls)
	}
}

#[inline]
pub unsafe fn fo_get_fcb(fo: *mut u8) -> *mut SmbFcb {
	if fo.is_null() {
		return ptr::null_mut();
	}
	unsafe { *fo.add(OFF_FILEOBJ_FS_CONTEXT).cast::<*mut SmbFcb>() }
}

#[inline]
pub unsafe fn fo_set_fcb(fo: *mut u8, fcb: *mut SmbFcb) {
	unsafe {
		*fo.add(OFF_FILEOBJ_FS_CONTEXT).cast::<*mut SmbFcb>() = fcb;
		*fo.add(OFF_FILEOBJ_SECTION_PTR)
			.cast::<*mut SECTION_OBJECT_POINTERS>() = if fcb.is_null() {
			ptr::null_mut()
		} else {
			&mut (*fcb).section_ptrs
		};
	}
}

#[inline]
pub unsafe fn fo_flags(fo: *mut u8) -> u32 {
	unsafe { *fo.add(OFF_FILEOBJ_FLAGS).cast::<u32>() }
}

#[inline]
pub unsafe fn fo_current_offset(fo: *mut u8) -> i64 {
	unsafe { *fo.add(OFF_FILEOBJ_CURRENT_OFFSET).cast::<i64>() }
}

#[inline]
pub unsafe fn fo_set_current_offset(fo: *mut u8, val: i64) {
	unsafe {
		*fo.add(OFF_FILEOBJ_CURRENT_OFFSET).cast::<i64>() = val;
	}
}

#[inline]
pub unsafe fn fo_related(fo: *mut u8) -> *mut u8 {
	unsafe { *fo.add(OFF_FILEOBJ_RELATED_FO).cast::<*mut u8>() }
}

#[inline]
pub unsafe fn unicode_string_slice<'a>(us: *const UNICODE_STRING) -> &'a [u16] {
	if us.is_null() {
		return &[];
	}
	unsafe {
		let u = &*us;
		if u.buffer.is_null() || u.length < 2 {
			return &[];
		}
		slice::from_raw_parts(u.buffer, (u.length as usize) / 2)
	}
}

#[inline]
pub unsafe fn fo_filename_slice<'a>(fo: *mut u8) -> &'a [u16] {
	if fo.is_null() {
		return &[];
	}
	unsafe { unicode_string_slice(fo.add(OFF_FILEOBJ_FILENAME).cast::<UNICODE_STRING>()) }
}

fn push_path_part(out: &mut Vec<u16>, part: &[u16]) {
	for &ch in part {
		let c = if ch == b'/' as u16 { b'\\' as u16 } else { ch };
		if c == b'\\' as u16 {
			if !out.is_empty() && *out.last().unwrap() != b'\\' as u16 {
				out.push(c);
			}
		} else if c != 0 {
			out.push(c);
		}
	}
}

/// Joins an optional `RelatedFileObject` path with `FileObject->FileName` into
/// a clean share-relative UTF-16 path (no leading or trailing backslash).
pub fn build_relative_path(related_path: &[u16], name: &[u16]) -> Vec<u16> {
	let mut out = Vec::with_capacity(related_path.len() + name.len() + 1);
	if !related_path.is_empty() && !name.starts_with(&[b'\\' as u16]) {
		push_path_part(&mut out, related_path);
		if !out.is_empty() && !name.is_empty() && *out.last().unwrap() != b'\\' as u16 {
			out.push(b'\\' as u16);
		}
	}
	push_path_part(&mut out, name);
	while out.last() == Some(&(b'\\' as u16)) {
		out.pop();
	}
	out
}

/// Strips Win32/NT drive prefixes (`\??\Z:\...` or `\Device\Smb2Fs_Z\...`) that
/// `MoveFileW` puts inside `FILE_RENAME_INFORMATION.FileName`.
pub fn strip_nt_rename_prefix(raw: &[u16]) -> Vec<u16> {
	// Look for `\??\X:\`
	let mut s = raw;
	if s.len() >= 6
		&& s[0] == b'\\' as u16
		&& s[1] == b'?' as u16
		&& s[2] == b'?' as u16
		&& s[3] == b'\\' as u16
		&& s[5] == b':' as u16
	{
		s = &s[6..];
	} else if s.len() >= 16 && starts_with_ascii_ci(s, b"\\Device\\Smb2Fs_") {
		// Skip `\Device\Smb2Fs_<L>`
		s = &s[16..];
	}
	build_relative_path(&[], s)
}

fn starts_with_ascii_ci(hay: &[u16], needle: &[u8]) -> bool {
	if hay.len() < needle.len() {
		return false;
	}
	for (&u, &b) in hay.iter().zip(needle.iter()) {
		if u > 0x7F || (u as u8).to_ascii_lowercase() != b.to_ascii_lowercase() {
			return false;
		}
	}
	true
}

#[inline]
pub fn u16_slice_as_le_bytes(units: &[u16]) -> Vec<u8> {
	let mut out = Vec::with_capacity(units.len() * 2);
	for &u in units {
		out.extend_from_slice(&u.to_le_bytes());
	}
	out
}

#[inline]
pub unsafe fn device_extension<T>(dev: *mut DEVICE_OBJECT) -> *mut T {
	unsafe {
		*dev.cast::<u8>()
			.add(nt4_drv::sys::OFF_DEVICE_EXTENSION)
			.cast::<*mut T>()
	}
}
