// SPDX-License-Identifier: GPL-2.0-only
//! Filesystem IRP dispatch handlers for mounted SMB 2/3 drive devices.

use crate::{
	mounts::DevExt,
	nt_helpers::{
		SmbFcb, build_relative_path, device_extension, fo_current_offset, fo_filename_slice,
		fo_flags, fo_get_fcb, fo_related, fo_set_current_offset, fo_set_fcb, irp_complete,
		irp_flags, irp_rw_buffer, irp_stack, irp_system_buffer, stack_create_params, stack_flags,
		stack_minor, stack_qdir_params, stack_qfile_params, stack_qvol_params, stack_read_params,
		stack_sfile_params, stack_write_params, strip_nt_rename_prefix, u16_slice_as_le_bytes,
		unicode_string_slice,
	},
	queue::RequestQueue,
};
use alloc::{vec, vec::Vec};
use core::{ptr, slice};
use nt4_drv::sys::{
	DEVICE_OBJECT, FILE_DEVICE_NETWORK_FILE_SYSTEM, FILE_REMOTE_DEVICE, FO_SYNCHRONOUS_IO, IRP,
	IRP_MN_QUERY_DIRECTORY, IRP_PAGING_IO, NT_SUCCESS, NTSTATUS, STATUS_BUFFER_OVERFLOW,
	STATUS_BUFFER_TOO_SMALL, STATUS_END_OF_FILE, STATUS_INVALID_DEVICE_REQUEST,
	STATUS_INVALID_INFO_CLASS, STATUS_INVALID_PARAMETER, STATUS_NOT_SUPPORTED, STATUS_SUCCESS,
};
use smb2_ipc::{
	FsOp, KernelReqHeader, MAX_IO_CHUNK, SL_INDEX_SPECIFIED, SL_RESTART_SCAN,
	SL_RETURN_SINGLE_ENTRY,
};

// NT FileInformationClass values
const FILE_BASIC_INFORMATION: u32 = 4;
const FILE_STANDARD_INFORMATION: u32 = 5;
const FILE_INTERNAL_INFORMATION: u32 = 6;
const FILE_EA_INFORMATION: u32 = 7;
const FILE_ACCESS_INFORMATION: u32 = 8;
const FILE_NAME_INFORMATION: u32 = 9;
const FILE_RENAME_INFORMATION: u32 = 10;
const FILE_DISPOSITION_INFORMATION: u32 = 13;
const FILE_POSITION_INFORMATION: u32 = 14;
const FILE_MODE_INFORMATION: u32 = 16;
const FILE_ALIGNMENT_INFORMATION: u32 = 17;
const FILE_ALL_INFORMATION: u32 = 18;
const FILE_ALLOCATION_INFORMATION: u32 = 19;
const FILE_END_OF_FILE_INFORMATION: u32 = 20;
const FILE_NETWORK_OPEN_INFORMATION: u32 = 34;

// NT FS_INFORMATION_CLASS values
const FILE_FS_VOLUME_INFORMATION: u32 = 1;
const FILE_FS_SIZE_INFORMATION: u32 = 3;
const FILE_FS_DEVICE_INFORMATION: u32 = 4;
const FILE_FS_ATTRIBUTE_INFORMATION: u32 = 5;
const FILE_FS_FULL_SIZE_INFORMATION: u32 = 7;

const FILE_ATTRIBUTE_DIRECTORY: u32 = 0x0000_0010;
const FILE_OPENED: usize = 1;
const FILE_DIRECTORY_FILE: u32 = 0x0000_0001;
const FILE_NON_DIRECTORY_FILE: u32 = 0x0000_0040;

fn blank_req(mount_id: u32, op: FsOp, remote_handle: u64) -> KernelReqHeader {
	KernelReqHeader {
		req_id: 0,
		mount_id,
		op: op as u32,
		remote_handle,
		param64: 0,
		param0: 0,
		param1: 0,
		param2: 0,
		payload_len: 0,
	}
}

pub unsafe fn dispatch_create(
	queue: &RequestQueue,
	dev: *mut DEVICE_OBJECT,
	irp: *mut IRP,
) -> NTSTATUS {
	unsafe {
		let ext = &*device_extension::<DevExt>(dev);
		let stack = irp_stack(irp);
		let fo = crate::nt_helpers::stack_file_object(stack);
		if fo.is_null() {
			return irp_complete(irp, STATUS_INVALID_PARAMETER, 0);
		}

		let (desired_access, disposition, mut create_options, file_attrs, share_access) =
			stack_create_params(stack);
		let raw_name = fo_filename_slice(fo);
		let related_fo = fo_related(fo);
		let related_path: &[u16] = if !related_fo.is_null() {
			let rfcb = fo_get_fcb(related_fo);
			if !rfcb.is_null() {
				&(*rfcb).path_utf16
			} else {
				&[]
			}
		} else {
			&[]
		};

		// Volume open (e.g. GetDriveTypeW opening `\??\Z:` with empty
		// FileName).
		let is_volume_open = raw_name.is_empty() && related_path.is_empty();
		let rel_path = build_relative_path(related_path, raw_name);

		if is_volume_open {
			// GetDriveTypeW opens `\??\Z:` with FILE_NON_DIRECTORY_FILE first;
			// opening it locally as a lightweight volume handle lets NT query
			// FileFsDeviceInformation immediately without even hitting the
			// network, while still opening the share root on SMB2 for volume
			// size/label.
			create_options &= !FILE_NON_DIRECTORY_FILE;
			create_options |= FILE_DIRECTORY_FILE;
		} else if rel_path.is_empty() {
			// Explicit root directory `Z:\`
			create_options &= !FILE_NON_DIRECTORY_FILE;
		}

		let mut req = blank_req(ext.mount_id, FsOp::Create, 0);
		req.param64 = (desired_access as u64) | ((create_options as u64) << 32);
		req.param0 = disposition;
		req.param1 = file_attrs;
		req.param2 = share_access;
		let payload = u16_slice_as_le_bytes(&rel_path);

		match queue.submit_and_wait(req, payload) {
			Ok((resp, _)) => {
				if !NT_SUCCESS(resp.status) {
					return irp_complete(irp, resp.status, 0);
				}
				let is_dir =
					(resp.file_attrs & FILE_ATTRIBUTE_DIRECTORY) != 0 || rel_path.is_empty();
				let fcb = SmbFcb::new_raw(
					ext.mount_id,
					resp.remote_handle,
					is_dir,
					is_volume_open,
					resp.file_attrs,
					resp.file_size,
					resp.alloc_size,
					rel_path,
				);
				fo_set_fcb(fo, fcb);
				let action = if resp.info == 0 {
					FILE_OPENED
				} else {
					resp.info as usize
				};
				irp_complete(irp, STATUS_SUCCESS, action)
			}
			Err(status) => irp_complete(irp, status, 0),
		}
	}
}

pub unsafe fn dispatch_cleanup(
	queue: &RequestQueue,
	_dev: *mut DEVICE_OBJECT,
	irp: *mut IRP,
) -> NTSTATUS {
	unsafe {
		let stack = irp_stack(irp);
		let fo = crate::nt_helpers::stack_file_object(stack);
		let fcb = fo_get_fcb(fo);
		if !fcb.is_null() {
			let f = &*fcb;
			let req = blank_req(f.mount_id, FsOp::Cleanup, f.remote_handle);
			let _ = queue.submit_and_wait(req, Vec::new());
		}
		irp_complete(irp, STATUS_SUCCESS, 0)
	}
}

pub unsafe fn dispatch_close(
	queue: &RequestQueue,
	_dev: *mut DEVICE_OBJECT,
	irp: *mut IRP,
) -> NTSTATUS {
	unsafe {
		let stack = irp_stack(irp);
		let fo = crate::nt_helpers::stack_file_object(stack);
		let fcb = fo_get_fcb(fo);
		if !fcb.is_null() {
			let f = &*fcb;
			let req = blank_req(f.mount_id, FsOp::Close, f.remote_handle);
			let _ = queue.submit_and_wait(req, Vec::new());
			fo_set_fcb(fo, ptr::null_mut());
			SmbFcb::destroy_raw(fcb);
		}
		irp_complete(irp, STATUS_SUCCESS, 0)
	}
}

pub unsafe fn dispatch_read(
	queue: &RequestQueue,
	_dev: *mut DEVICE_OBJECT,
	irp: *mut IRP,
) -> NTSTATUS {
	unsafe {
		let stack = irp_stack(irp);
		let fo = crate::nt_helpers::stack_file_object(stack);
		let fcb = fo_get_fcb(fo);
		if fcb.is_null() {
			return irp_complete(irp, STATUS_INVALID_PARAMETER, 0);
		}
		let f = &*fcb;
		let (req_len, raw_off) = stack_read_params(stack);
		if req_len == 0 {
			return irp_complete(irp, STATUS_SUCCESS, 0);
		}

		let paging = (irp_flags(irp) & IRP_PAGING_IO) != 0;
		let start_off = if raw_off == -2 {
			fo_current_offset(fo).max(0) as u64
		} else if raw_off < 0 {
			return irp_complete(irp, STATUS_INVALID_PARAMETER, 0);
		} else {
			raw_off as u64
		};

		let out_ptr = irp_rw_buffer(irp);
		if out_ptr.is_null() {
			return irp_complete(irp, STATUS_INVALID_PARAMETER, 0);
		}
		let out_buf = slice::from_raw_parts_mut(out_ptr, req_len);

		let mut total = 0usize;
		while total < req_len {
			let chunk_len = (req_len - total).min(MAX_IO_CHUNK);
			let mut req = blank_req(f.mount_id, FsOp::Read, f.remote_handle);
			req.param64 = start_off + total as u64;
			req.param0 = chunk_len as u32;
			match queue.submit_and_wait(req, Vec::new()) {
				Ok((resp, data)) => {
					if resp.status == STATUS_END_OF_FILE {
						if total == 0 {
							return irp_complete(irp, STATUS_END_OF_FILE, 0);
						}
						break;
					}
					if !NT_SUCCESS(resp.status) {
						return irp_complete(irp, resp.status, total);
					}
					let n = data.len().min(chunk_len);
					out_buf[total..total + n].copy_from_slice(&data[..n]);
					total += n;
					if n < chunk_len {
						break;
					}
				}
				Err(status) => return irp_complete(irp, status, total),
			}
		}

		if !paging && (fo_flags(fo) & FO_SYNCHRONOUS_IO) != 0 {
			fo_set_current_offset(fo, (start_off + total as u64) as i64);
		}
		irp_complete(irp, STATUS_SUCCESS, total)
	}
}

pub unsafe fn dispatch_write(
	queue: &RequestQueue,
	_dev: *mut DEVICE_OBJECT,
	irp: *mut IRP,
) -> NTSTATUS {
	unsafe {
		let stack = irp_stack(irp);
		let fo = crate::nt_helpers::stack_file_object(stack);
		let fcb = fo_get_fcb(fo);
		if fcb.is_null() {
			return irp_complete(irp, STATUS_INVALID_PARAMETER, 0);
		}
		let f = &mut *fcb;
		let (req_len, raw_off) = stack_write_params(stack);
		if req_len == 0 {
			return irp_complete(irp, STATUS_SUCCESS, 0);
		}

		let paging = (irp_flags(irp) & IRP_PAGING_IO) != 0;
		let start_off = if raw_off == -1 {
			f.header.file_size.as_u64()
		} else if raw_off == -2 {
			fo_current_offset(fo).max(0) as u64
		} else if raw_off < 0 {
			return irp_complete(irp, STATUS_INVALID_PARAMETER, 0);
		} else {
			raw_off as u64
		};

		let in_ptr = irp_rw_buffer(irp);
		if in_ptr.is_null() {
			return irp_complete(irp, STATUS_INVALID_PARAMETER, 0);
		}
		let in_buf = slice::from_raw_parts(in_ptr, req_len);

		let mut total = 0usize;
		while total < req_len {
			let chunk_len = (req_len - total).min(MAX_IO_CHUNK);
			let mut req = blank_req(f.mount_id, FsOp::Write, f.remote_handle);
			req.param64 = start_off + total as u64;
			req.param0 = chunk_len as u32;
			let payload = in_buf[total..total + chunk_len].to_vec();
			match queue.submit_and_wait(req, payload) {
				Ok((resp, _)) => {
					if !NT_SUCCESS(resp.status) {
						return irp_complete(irp, resp.status, total);
					}
					let n = (resp.info as usize).min(chunk_len);
					total += n;
					let new_end = start_off + total as u64;
					if new_end > f.header.file_size.as_u64() {
						f.header.file_size = nt4_drv::sys::LARGE_INTEGER::from_u64(new_end);
						f.header.valid_data_length = f.header.file_size;
						if new_end > f.header.allocation_size.as_u64() {
							f.header.allocation_size = f.header.file_size;
						}
					}
					if n < chunk_len {
						break;
					}
				}
				Err(status) => return irp_complete(irp, status, total),
			}
		}

		if !paging && (fo_flags(fo) & FO_SYNCHRONOUS_IO) != 0 {
			fo_set_current_offset(fo, (start_off + total as u64) as i64);
		}
		irp_complete(irp, STATUS_SUCCESS, total)
	}
}

pub unsafe fn dispatch_directory_control(
	queue: &RequestQueue,
	_dev: *mut DEVICE_OBJECT,
	irp: *mut IRP,
) -> NTSTATUS {
	unsafe {
		let stack = irp_stack(irp);
		if stack_minor(stack) != IRP_MN_QUERY_DIRECTORY {
			// IRP_MN_NOTIFY_CHANGE_DIRECTORY is optional; returning
			// NOT_SUPPORTED tells Explorer to use normal polling/refresh
			// without leaking IRPs.
			return irp_complete(irp, STATUS_NOT_SUPPORTED, 0);
		}

		let fo = crate::nt_helpers::stack_file_object(stack);
		let fcb = fo_get_fcb(fo);
		if fcb.is_null() {
			return irp_complete(irp, STATUS_INVALID_PARAMETER, 0);
		}
		let f = &mut *fcb;
		let (out_len, pat_us, info_class) = stack_qdir_params(stack);
		let sl_flags = stack_flags(stack) as u32;
		let out_ptr = irp_system_buffer(irp);
		if out_ptr.is_null() || out_len == 0 {
			return irp_complete(irp, STATUS_BUFFER_TOO_SMALL, 0);
		}

		let restart = (sl_flags & SL_RESTART_SCAN) != 0 || !f.dir_started;
		let incoming_pat = unicode_string_slice(pat_us);
		if !incoming_pat.is_empty() && (!f.dir_started || (sl_flags & SL_RESTART_SCAN) != 0) {
			f.dir_pattern.clear();
			f.dir_pattern.extend_from_slice(incoming_pat);
		}
		if f.dir_pattern.is_empty() {
			f.dir_pattern.push(b'*' as u16);
		}
		f.dir_started = true;

		let mut fwd_flags = sl_flags & (SL_RETURN_SINGLE_ENTRY | SL_INDEX_SPECIFIED);
		if restart {
			fwd_flags |= SL_RESTART_SCAN;
		}

		let mut req = blank_req(f.mount_id, FsOp::QueryDirectory, f.remote_handle);
		req.param0 = out_len.min(MAX_IO_CHUNK) as u32;
		req.param1 = info_class;
		req.param2 = fwd_flags;
		let payload = u16_slice_as_le_bytes(&f.dir_pattern);

		match queue.submit_and_wait(req, payload) {
			Ok((resp, data)) => {
				if !NT_SUCCESS(resp.status) {
					return irp_complete(irp, resp.status, 0);
				}
				let n = data.len().min(out_len);
				slice::from_raw_parts_mut(out_ptr, n).copy_from_slice(&data[..n]);
				irp_complete(irp, STATUS_SUCCESS, n)
			}
			Err(status) => irp_complete(irp, status, 0),
		}
	}
}

pub unsafe fn dispatch_query_info(
	queue: &RequestQueue,
	_dev: *mut DEVICE_OBJECT,
	irp: *mut IRP,
) -> NTSTATUS {
	unsafe {
		let stack = irp_stack(irp);
		let fo = crate::nt_helpers::stack_file_object(stack);
		let fcb = fo_get_fcb(fo);
		if fcb.is_null() {
			return irp_complete(irp, STATUS_INVALID_PARAMETER, 0);
		}
		let f = &*fcb;
		let (out_len, info_class) = stack_qfile_params(stack);
		let out_ptr = irp_system_buffer(irp);
		if out_ptr.is_null() {
			return irp_complete(irp, STATUS_INVALID_PARAMETER, 0);
		}
		let out_buf = slice::from_raw_parts_mut(out_ptr, out_len);

		match info_class {
			FILE_POSITION_INFORMATION => {
				if out_len < 8 {
					return irp_complete(irp, STATUS_BUFFER_TOO_SMALL, 0);
				}
				out_buf[..8].copy_from_slice(&fo_current_offset(fo).to_le_bytes());
				return irp_complete(irp, STATUS_SUCCESS, 8);
			}
			FILE_ALIGNMENT_INFORMATION => {
				if out_len < 4 {
					return irp_complete(irp, STATUS_BUFFER_TOO_SMALL, 0);
				}
				out_buf[..4].copy_from_slice(&0u32.to_le_bytes());
				return irp_complete(irp, STATUS_SUCCESS, 4);
			}
			FILE_MODE_INFORMATION => {
				if out_len < 4 {
					return irp_complete(irp, STATUS_BUFFER_TOO_SMALL, 0);
				}
				let mode = if (fo_flags(fo) & FO_SYNCHRONOUS_IO) != 0 {
					0x0000_0020u32 // FILE_SYNCHRONOUS_IO_NONALERT
				} else {
					0
				};
				out_buf[..4].copy_from_slice(&mode.to_le_bytes());
				return irp_complete(irp, STATUS_SUCCESS, 4);
			}
			FILE_NAME_INFORMATION => {
				let (status, written) = write_file_name_info(&f.path_utf16, out_buf);
				return irp_complete(irp, status, written);
			}
			FILE_BASIC_INFORMATION
			| FILE_STANDARD_INFORMATION
			| FILE_INTERNAL_INFORMATION
			| FILE_EA_INFORMATION
			| FILE_ACCESS_INFORMATION
			| FILE_ALL_INFORMATION
			| FILE_NETWORK_OPEN_INFORMATION => {}
			_ => return irp_complete(irp, STATUS_INVALID_INFO_CLASS, 0),
		}

		let mut req = blank_req(f.mount_id, FsOp::QueryInfo, f.remote_handle);
		req.param0 = out_len.min(MAX_IO_CHUNK) as u32;
		req.param1 = info_class;
		match queue.submit_and_wait(req, Vec::new()) {
			Ok((resp, mut data)) => {
				if !NT_SUCCESS(resp.status) && resp.status != STATUS_BUFFER_OVERFLOW {
					return irp_complete(irp, resp.status, 0);
				}
				// Patch CurrentByteOffset inside FileAllInformation (offset
				// 80..88) so Win32 apps querying all-info see the local file
				// pointer.
				if info_class == FILE_ALL_INFORMATION && data.len() >= 88 {
					data[80..88].copy_from_slice(&fo_current_offset(fo).to_le_bytes());
				}
				let n = data.len().min(out_len);
				out_buf[..n].copy_from_slice(&data[..n]);
				let status = if data.len() > out_len {
					STATUS_BUFFER_OVERFLOW
				} else {
					resp.status
				};
				irp_complete(irp, status, n)
			}
			Err(status) => irp_complete(irp, status, 0),
		}
	}
}

fn write_file_name_info(rel_path: &[u16], out: &mut [u8]) -> (NTSTATUS, usize) {
	if out.len() < 4 {
		return (STATUS_BUFFER_TOO_SMALL, 0);
	}
	// NT FileNameInformation always starts with a leading `\`.
	let mut full = Vec::with_capacity((rel_path.len() + 1) * 2);
	full.extend_from_slice(&(b'\\' as u16).to_le_bytes());
	for &u in rel_path {
		full.extend_from_slice(&u.to_le_bytes());
	}
	out[..4].copy_from_slice(&(full.len() as u32).to_le_bytes());
	let avail = out.len() - 4;
	let copy_len = full.len().min(avail);
	out[4..4 + copy_len].copy_from_slice(&full[..copy_len]);
	let status = if full.len() > avail {
		STATUS_BUFFER_OVERFLOW
	} else {
		STATUS_SUCCESS
	};
	(status, 4 + copy_len)
}

pub unsafe fn dispatch_set_info(
	queue: &RequestQueue,
	_dev: *mut DEVICE_OBJECT,
	irp: *mut IRP,
) -> NTSTATUS {
	unsafe {
		let stack = irp_stack(irp);
		let fo = crate::nt_helpers::stack_file_object(stack);
		let fcb = fo_get_fcb(fo);
		if fcb.is_null() {
			return irp_complete(irp, STATUS_INVALID_PARAMETER, 0);
		}
		let f = &mut *fcb;
		let (in_len, info_class, replace_if_exists) = stack_sfile_params(stack);
		let in_ptr = irp_system_buffer(irp);
		if in_ptr.is_null() || in_len == 0 {
			return irp_complete(irp, STATUS_INVALID_PARAMETER, 0);
		}
		let in_buf = slice::from_raw_parts(in_ptr, in_len);

		if info_class == FILE_POSITION_INFORMATION {
			if in_len < 8 {
				return irp_complete(irp, STATUS_INVALID_PARAMETER, 0);
			}
			let new_pos = i64::from_le_bytes(in_buf[..8].try_into().unwrap());
			fo_set_current_offset(fo, new_pos);
			return irp_complete(irp, STATUS_SUCCESS, 0);
		}

		let (payload, flag_replace) = match info_class {
			FILE_RENAME_INFORMATION => {
				// 32-bit NT4 FILE_RENAME_INFORMATION:
				// [0] ReplaceIfExists (u8), [4..8] RootDirectory (u32),
				// [8..12] FileNameLength (u32), [12..] FileName (UTF-16LE).
				if in_len < 12 {
					return irp_complete(irp, STATUS_INVALID_PARAMETER, 0);
				}
				let rep = in_buf[0] != 0 || replace_if_exists;
				let name_bytes = u32::from_le_bytes(in_buf[8..12].try_into().unwrap()) as usize;
				if 12 + name_bytes > in_len {
					return irp_complete(irp, STATUS_INVALID_PARAMETER, 0);
				}
				let mut raw_u16 = Vec::with_capacity(name_bytes / 2);
				for chunk in in_buf[12..12 + name_bytes].chunks_exact(2) {
					raw_u16.push(u16::from_le_bytes([chunk[0], chunk[1]]));
				}
				let clean = strip_nt_rename_prefix(&raw_u16);
				(u16_slice_as_le_bytes(&clean), u32::from(rep))
			}
			FILE_BASIC_INFORMATION
			| FILE_DISPOSITION_INFORMATION
			| FILE_ALLOCATION_INFORMATION
			| FILE_END_OF_FILE_INFORMATION => (in_buf.to_vec(), 0),
			_ => return irp_complete(irp, STATUS_INVALID_INFO_CLASS, 0),
		};

		let mut req = blank_req(f.mount_id, FsOp::SetInfo, f.remote_handle);
		req.param0 = info_class;
		req.param1 = flag_replace;
		match queue.submit_and_wait(req, payload) {
			Ok((resp, _)) => {
				if NT_SUCCESS(resp.status) {
					if info_class == FILE_END_OF_FILE_INFORMATION && in_len >= 8 {
						let sz = u64::from_le_bytes(in_buf[..8].try_into().unwrap());
						f.header.file_size = nt4_drv::sys::LARGE_INTEGER::from_u64(sz);
						f.header.valid_data_length = f.header.file_size;
					} else if info_class == FILE_ALLOCATION_INFORMATION && in_len >= 8 {
						let sz = u64::from_le_bytes(in_buf[..8].try_into().unwrap());
						f.header.allocation_size = nt4_drv::sys::LARGE_INTEGER::from_u64(sz);
					}
				}
				irp_complete(irp, resp.status, 0)
			}
			Err(status) => irp_complete(irp, status, 0),
		}
	}
}

pub unsafe fn dispatch_query_volume(
	queue: &RequestQueue,
	dev: *mut DEVICE_OBJECT,
	irp: *mut IRP,
) -> NTSTATUS {
	unsafe {
		let ext = &*device_extension::<DevExt>(dev);
		let stack = irp_stack(irp);
		let fo = crate::nt_helpers::stack_file_object(stack);
		let fcb = fo_get_fcb(fo);
		let (out_len, fs_class) = stack_qvol_params(stack);
		let out_ptr = irp_system_buffer(irp);
		if out_ptr.is_null() {
			return irp_complete(irp, STATUS_INVALID_PARAMETER, 0);
		}
		let out_buf = slice::from_raw_parts_mut(out_ptr, out_len);

		if fs_class == FILE_FS_DEVICE_INFORMATION {
			if out_len < 8 {
				return irp_complete(irp, STATUS_BUFFER_TOO_SMALL, 0);
			}
			out_buf[0..4].copy_from_slice(&FILE_DEVICE_NETWORK_FILE_SYSTEM.to_le_bytes());
			out_buf[4..8].copy_from_slice(&FILE_REMOTE_DEVICE.to_le_bytes());
			return irp_complete(irp, STATUS_SUCCESS, 8);
		}

		if fcb.is_null() {
			return irp_complete(irp, STATUS_INVALID_PARAMETER, 0);
		}
		let f = &*fcb;

		match fs_class {
			FILE_FS_VOLUME_INFORMATION
			| FILE_FS_SIZE_INFORMATION
			| FILE_FS_ATTRIBUTE_INFORMATION
			| FILE_FS_FULL_SIZE_INFORMATION => {}
			_ => return irp_complete(irp, STATUS_INVALID_INFO_CLASS, 0),
		}

		let mut req = blank_req(f.mount_id, FsOp::QueryVolume, f.remote_handle);
		req.param0 = out_len.min(MAX_IO_CHUNK) as u32;
		req.param1 = fs_class;
		match queue.submit_and_wait(req, Vec::new()) {
			Ok((resp, mut data)) => {
				if !NT_SUCCESS(resp.status) && resp.status != STATUS_BUFFER_OVERFLOW {
					return irp_complete(irp, resp.status, 0);
				}
				// If server returned an empty volume label, substitute our nice
				// `share on server` label so My Computer shows a readable name.
				if fs_class == FILE_FS_VOLUME_INFORMATION
					&& data.len() >= 18
					&& u32::from_le_bytes(data[12..16].try_into().unwrap()) == 0
					&& ext.volume_label_len > 0
				{
					let label = &ext.volume_label[..ext.volume_label_len as usize];
					let label_bytes = u16_slice_as_le_bytes(label);
					let mut rebuilt = vec![0u8; 18 + label_bytes.len()];
					rebuilt[..18].copy_from_slice(&data[..18]);
					rebuilt[12..16].copy_from_slice(&(label_bytes.len() as u32).to_le_bytes());
					rebuilt[18..].copy_from_slice(&label_bytes);
					data = rebuilt;
				}
				let n = data.len().min(out_len);
				out_buf[..n].copy_from_slice(&data[..n]);
				let status = if data.len() > out_len {
					STATUS_BUFFER_OVERFLOW
				} else {
					resp.status
				};
				irp_complete(irp, status, n)
			}
			Err(status) => irp_complete(irp, status, 0),
		}
	}
}

pub unsafe fn dispatch_flush(
	queue: &RequestQueue,
	_dev: *mut DEVICE_OBJECT,
	irp: *mut IRP,
) -> NTSTATUS {
	unsafe {
		let stack = irp_stack(irp);
		let fo = crate::nt_helpers::stack_file_object(stack);
		let fcb = fo_get_fcb(fo);
		if fcb.is_null() {
			return irp_complete(irp, STATUS_SUCCESS, 0);
		}
		let f = &*fcb;
		let req = blank_req(f.mount_id, FsOp::Flush, f.remote_handle);
		let status = match queue.submit_and_wait(req, Vec::new()) {
			Ok((resp, _)) => resp.status,
			Err(st) => st,
		};
		irp_complete(irp, status, 0)
	}
}

pub unsafe fn dispatch_unsupported(_dev: *mut DEVICE_OBJECT, irp: *mut IRP) -> NTSTATUS {
	unsafe { irp_complete(irp, STATUS_INVALID_DEVICE_REQUEST, 0) }
}
