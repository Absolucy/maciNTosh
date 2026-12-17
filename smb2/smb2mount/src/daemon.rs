// SPDX-License-Identifier: GPL-2.0-only
//! User-mode daemon bridging `smb2fs.sys` IOCTLs to live `smb2-proto` sessions.

use crate::{
	config::ShareConfig,
	net::{WinsockTransport, make_client_config},
};
use alloc::{collections::BTreeMap, format, string::String, vec, vec::Vec};
use core::{
	cell::UnsafeCell,
	ffi::c_void,
	mem::{MaybeUninit, size_of},
	ptr,
	sync::atomic::{AtomicBool, Ordering},
};
use smb2_ipc::{
	CTL_DEVICE_WIN32_PATH, FsOp, IOCTL_SMB2_GET_REQ, IOCTL_SMB2_MOUNT, IOCTL_SMB2_PUT_RESP,
	IOCTL_SMB2_SHUTDOWN, IOCTL_SMB2_UNMOUNT, KernelReqHeader, KernelRespHeader, MAX_IPC_BUFFER,
	MountRequest, MountResponse, SL_INDEX_SPECIFIED, SL_RESTART_SCAN, SL_RETURN_SINGLE_ENTRY,
	UnmountRequest,
};
use smb2_proto::{
	FileId, SMB2_INDEX_SPECIFIED, SMB2_RESTART_SCANS, SMB2_RETURN_SINGLE_ENTRY, SmbClient, SmbError,
};
use windows_sys::Win32::{
	Foundation::{CloseHandle, GetLastError, HANDLE, INVALID_HANDLE_VALUE},
	Storage::FileSystem::{
		CreateFileA, FILE_ATTRIBUTE_NORMAL, FILE_SHARE_READ, FILE_SHARE_WRITE, OPEN_EXISTING,
	},
	System::{
		IO::DeviceIoControl,
		Threading::{CreateThread, WaitForSingleObject},
	},
	UI::WindowsAndMessaging::{
		HWND_BROADCAST, SMTO_ABORTIFHUNG, SendMessageTimeoutA, WM_DEVICECHANGE,
	},
};

const GENERIC_READ: u32 = 0x8000_0000;
const GENERIC_WRITE: u32 = 0x4000_0000;
const STATUS_SUCCESS: i32 = 0;
const STATUS_INVALID_HANDLE: i32 = 0xC000_0008_u32 as i32;
const STATUS_NETWORK_NAME_DELETED: i32 = 0xC000_00C9_u32 as i32;
const STATUS_NOT_SUPPORTED: i32 = 0xC000_00BB_u32 as i32;

const DBT_DEVICEARRIVAL: usize = 0x8000;
const DBT_DEVICEREMOVECOMPLETE: usize = 0x8004;
const DBT_DEVTYP_VOLUME: u32 = 2;
const DBTF_NET: u16 = 2;

#[repr(C)]
struct DevBroadcastVolume {
	size: u32,
	device_type: u32,
	reserved: u32,
	unit_mask: u32,
	flags: u16,
}

fn broadcast_drive_change(letter: u8, arrived: bool) {
	let idx = letter.to_ascii_uppercase().saturating_sub(b'A');
	if idx >= 26 {
		return;
	}
	let dbv = DevBroadcastVolume {
		size: size_of::<DevBroadcastVolume>() as u32,
		device_type: DBT_DEVTYP_VOLUME,
		reserved: 0,
		unit_mask: 1u32 << idx,
		flags: DBTF_NET,
	};
	let event = if arrived {
		DBT_DEVICEARRIVAL
	} else {
		DBT_DEVICEREMOVECOMPLETE
	};
	let mut res: usize = 0;
	unsafe {
		SendMessageTimeoutA(
			HWND_BROADCAST,
			WM_DEVICECHANGE,
			event,
			(&dbv as *const DevBroadcastVolume) as isize,
			SMTO_ABORTIFHUNG,
			1000,
			&mut res,
		);
	}
}

#[repr(C)]
struct CriticalSection {
	// RTL_CRITICAL_SECTION is 24 bytes on 32-bit NT4 and 40 bytes on 64-bit.
	_storage: [usize; 6],
}

unsafe extern "system" {
	fn InitializeCriticalSection(cs: *mut CriticalSection);
	fn DeleteCriticalSection(cs: *mut CriticalSection);
	fn EnterCriticalSection(cs: *mut CriticalSection);
	fn LeaveCriticalSection(cs: *mut CriticalSection);
}

/// Thin Win32 `CRITICAL_SECTION`-backed mutex for `no_std`.
struct WinMutex<T> {
	cs: UnsafeCell<CriticalSection>,
	val: UnsafeCell<T>,
}

unsafe impl<T: Send> Send for WinMutex<T> {}
unsafe impl<T: Send> Sync for WinMutex<T> {}

impl<T> WinMutex<T> {
	fn new(val: T) -> alloc::boxed::Box<Self> {
		let b = alloc::boxed::Box::new(Self {
			cs: UnsafeCell::new(unsafe { MaybeUninit::zeroed().assume_init() }),
			val: UnsafeCell::new(val),
		});
		unsafe {
			InitializeCriticalSection(b.cs.get());
		}
		b
	}

	fn lock(&self) -> WinMutexGuard<'_, T> {
		unsafe {
			EnterCriticalSection(self.cs.get());
		}
		WinMutexGuard { mutex: self }
	}
}

impl<T> Drop for WinMutex<T> {
	fn drop(&mut self) {
		unsafe {
			DeleteCriticalSection(self.cs.get());
		}
	}
}

struct WinMutexGuard<'a, T> {
	mutex: &'a WinMutex<T>,
}

impl<T> core::ops::Deref for WinMutexGuard<'_, T> {
	type Target = T;
	fn deref(&self) -> &Self::Target {
		unsafe { &*self.mutex.val.get() }
	}
}

impl<T> core::ops::DerefMut for WinMutexGuard<'_, T> {
	fn deref_mut(&mut self) -> &mut Self::Target {
		unsafe { &mut *self.mutex.val.get() }
	}
}

impl<T> Drop for WinMutexGuard<'_, T> {
	fn drop(&mut self) {
		unsafe {
			LeaveCriticalSection(self.mutex.cs.get());
		}
	}
}

struct MountedShare {
	config: ShareConfig,
	client: SmbClient<WinsockTransport>,
	handles: BTreeMap<u64, FileId>,
	next_handle: u64,
}

impl MountedShare {
	fn reconnect(&mut self) -> Result<(), SmbError> {
		let tcp = WinsockTransport::connect(&self.config.server, 445)
			.map_err(|_| SmbError::Transport("reconnect tcp failed"))?;
		let client_cfg = make_client_config(&self.config);
		let new_client = SmbClient::connect(tcp, &client_cfg)?;
		self.client = new_client;
		self.handles.clear();
		Ok(())
	}
}

struct DaemonInner {
	ctl_handle: HANDLE,
	worker_thread: HANDLE,
	mounts: BTreeMap<u32, MountedShare>,
	letter_to_mount: BTreeMap<u8, u32>,
}

unsafe impl Send for DaemonInner {}

pub struct MountDaemon {
	inner: alloc::boxed::Box<WinMutex<DaemonInner>>,
	stopping: AtomicBool,
}

unsafe impl Send for MountDaemon {}
unsafe impl Sync for MountDaemon {}

fn open_ctl_handle() -> Result<HANDLE, String> {
	let mut path = Vec::with_capacity(CTL_DEVICE_WIN32_PATH.len() + 1);
	path.extend_from_slice(CTL_DEVICE_WIN32_PATH.as_bytes());
	path.push(0);
	let h = unsafe {
		CreateFileA(
			path.as_ptr(),
			GENERIC_READ | GENERIC_WRITE,
			FILE_SHARE_READ | FILE_SHARE_WRITE,
			ptr::null(),
			OPEN_EXISTING,
			FILE_ATTRIBUTE_NORMAL,
			ptr::null_mut(),
		)
	};
	if h == INVALID_HANDLE_VALUE || h.is_null() {
		let err = unsafe { GetLastError() };
		return Err(format!(
			"cannot open smb2fs.sys driver (error {err}) - click Install Driver first"
		));
	}
	Ok(h)
}

impl MountDaemon {
	#[must_use]
	pub fn new() -> alloc::boxed::Box<Self> {
		alloc::boxed::Box::new(Self {
			inner: WinMutex::new(DaemonInner {
				ctl_handle: INVALID_HANDLE_VALUE,
				worker_thread: ptr::null_mut(),
				mounts: BTreeMap::new(),
				letter_to_mount: BTreeMap::new(),
			}),
			stopping: AtomicBool::new(false),
		})
	}

	pub fn is_driver_ready(&self) -> bool {
		if cfg!(feature = "smoke") {
			return true;
		}
		let guard = self.inner.lock();
		if guard.ctl_handle != INVALID_HANDLE_VALUE && !guard.ctl_handle.is_null() {
			return true;
		}
		drop(guard);
		if let Ok(h) = open_ctl_handle() {
			unsafe {
				CloseHandle(h);
			}
			true
		} else {
			false
		}
	}

	pub fn is_mounted(&self, letter: u8) -> bool {
		self.inner
			.lock()
			.letter_to_mount
			.contains_key(&letter.to_ascii_uppercase())
	}

	pub fn mounted_count(&self) -> usize {
		self.inner.lock().mounts.len()
	}

	/// Connects to the SMB 2/3 share over Winsock and mounts it as a drive
	/// letter through `smb2fs.sys`.
	pub fn mount(&self, cfg: &ShareConfig) -> Result<String, String> {
		let letter = cfg.drive_letter.to_ascii_uppercase();
		if self.is_mounted(letter) {
			return Err(format!("{}: is already mounted", letter as char));
		}

		let tcp = WinsockTransport::connect(&cfg.server, 445)?;
		let client_cfg = make_client_config(cfg);
		let client = SmbClient::connect(tcp, &client_cfg)
			.map_err(|e| format!("SMB login/tree connect failed: {e}"))?;
		let dialect = client.dialect();

		let ctl = self.ensure_driver_and_worker()?;

		let label_text = format!("{} on {}", cfg.share, cfg.server);
		let mut mount_req = MountRequest {
			drive_letter: letter,
			_pad0: 0,
			volume_label_len: 0,
			volume_label: [0u16; 64],
		};
		for (dst, u) in mount_req
			.volume_label
			.iter_mut()
			.zip(label_text.encode_utf16())
		{
			*dst = u;
			mount_req.volume_label_len += 1;
		}

		let mut mount_resp = MountResponse { mount_id: 0 };
		let mut bytes_ret = 0u32;
		let ok = unsafe {
			DeviceIoControl(
				ctl,
				IOCTL_SMB2_MOUNT,
				(&mount_req as *const MountRequest).cast(),
				size_of::<MountRequest>() as u32,
				(&mut mount_resp as *mut MountResponse).cast(),
				size_of::<MountResponse>() as u32,
				&mut bytes_ret,
				ptr::null_mut(),
			)
		};
		if ok == 0 {
			let err = unsafe { GetLastError() };
			let _ = client.disconnect();
			return Err(format!(
				"smb2fs.sys failed to mount {}: (error {err})",
				letter as char
			));
		}

		{
			let mut guard = self.inner.lock();
			guard.letter_to_mount.insert(letter, mount_resp.mount_id);
			guard.mounts.insert(mount_resp.mount_id, MountedShare {
				config: cfg.clone(),
				client,
				handles: BTreeMap::new(),
				next_handle: 1,
			});
		}

		broadcast_drive_change(letter, true);
		Ok(format!(
			"Mounted {}: -> \\\\{}\\{} (SMB {:x}.{:x})",
			letter as char,
			cfg.server,
			cfg.share,
			dialect >> 8,
			dialect & 0xFF
		))
	}

	pub fn unmount(&self, letter: u8) -> Result<String, String> {
		let letter = letter.to_ascii_uppercase();
		let (ctl, removed) = {
			let mut guard = self.inner.lock();
			let Some(mount_id) = guard.letter_to_mount.remove(&letter) else {
				return Err(format!("{}: is not mounted", letter as char));
			};
			let share = guard.mounts.remove(&mount_id);
			(guard.ctl_handle, share.map(|s| (mount_id, s)))
		};

		if let Some((mount_id, share)) = removed {
			if ctl != INVALID_HANDLE_VALUE && !ctl.is_null() {
				let req = UnmountRequest { mount_id };
				let mut bytes_ret = 0u32;
				unsafe {
					DeviceIoControl(
						ctl,
						IOCTL_SMB2_UNMOUNT,
						(&req as *const UnmountRequest).cast(),
						size_of::<UnmountRequest>() as u32,
						ptr::null_mut(),
						0,
						&mut bytes_ret,
						ptr::null_mut(),
					);
				}
			}
			let _ = share.client.disconnect();
			broadcast_drive_change(letter, false);
		}
		Ok(format!("Disconnected {}:", letter as char))
	}

	pub fn shutdown(&self) {
		self.stopping.store(true, Ordering::Release);
		let letters: Vec<u8> = self.inner.lock().letter_to_mount.keys().copied().collect();
		for l in letters {
			let _ = self.unmount(l);
		}

		let (ctl, worker) = {
			let mut guard = self.inner.lock();
			let c = core::mem::replace(&mut guard.ctl_handle, INVALID_HANDLE_VALUE);
			let w = core::mem::replace(&mut guard.worker_thread, ptr::null_mut());
			(c, w)
		};

		if ctl != INVALID_HANDLE_VALUE && !ctl.is_null() {
			let mut bytes_ret = 0u32;
			unsafe {
				DeviceIoControl(
					ctl,
					IOCTL_SMB2_SHUTDOWN,
					ptr::null(),
					0,
					ptr::null_mut(),
					0,
					&mut bytes_ret,
					ptr::null_mut(),
				);
				CloseHandle(ctl);
			}
		}
		if !worker.is_null() {
			unsafe {
				WaitForSingleObject(worker, 3000);
				CloseHandle(worker);
			}
		}
	}

	fn ensure_driver_and_worker(&self) -> Result<HANDLE, String> {
		let mut guard = self.inner.lock();
		if guard.ctl_handle != INVALID_HANDLE_VALUE && !guard.ctl_handle.is_null() {
			return Ok(guard.ctl_handle);
		}
		let ctl = open_ctl_handle()?;
		self.stopping.store(false, Ordering::Release);
		guard.ctl_handle = ctl;

		let self_ptr = (self as *const Self).cast::<c_void>() as *mut c_void;
		let mut tid = 0u32;
		let thread = unsafe {
			CreateThread(
				ptr::null(),
				256 * 1024,
				Some(worker_thread_entry),
				self_ptr,
				0,
				&mut tid,
			)
		};
		if thread.is_null() {
			unsafe {
				CloseHandle(ctl);
			}
			guard.ctl_handle = INVALID_HANDLE_VALUE;
			return Err(String::from("CreateThread for SMB2 worker failed"));
		}
		guard.worker_thread = thread;
		Ok(ctl)
	}

	fn run_worker_loop(&self) {
		let Ok(worker_ctl) = open_ctl_handle() else {
			return;
		};
		let mut req_buf = vec![0u8; MAX_IPC_BUFFER];
		let mut resp_buf = vec![0u8; MAX_IPC_BUFFER];

		while !self.stopping.load(Ordering::Acquire) {
			let mut bytes_ret = 0u32;
			let ok = unsafe {
				DeviceIoControl(
					worker_ctl,
					IOCTL_SMB2_GET_REQ,
					ptr::null(),
					0,
					req_buf.as_mut_ptr().cast(),
					req_buf.len() as u32,
					&mut bytes_ret,
					ptr::null_mut(),
				)
			};
			if ok == 0 {
				break;
			}
			let n = bytes_ret as usize;
			let hdr_len = size_of::<KernelReqHeader>();
			if n < hdr_len {
				continue;
			}
			let req_hdr: KernelReqHeader =
				unsafe { ptr::read_unaligned(req_buf.as_ptr().cast::<KernelReqHeader>()) };
			let payload_len = (req_hdr.payload_len as usize).min(n - hdr_len);
			let payload = &req_buf[hdr_len..hdr_len + payload_len];

			let (resp_hdr, resp_payload) = self.handle_request(&req_hdr, payload);

			let resp_hdr_len = size_of::<KernelRespHeader>();
			let copy_len = resp_payload.len().min(resp_buf.len() - resp_hdr_len);
			let mut final_hdr = resp_hdr;
			final_hdr.payload_len = copy_len as u32;
			unsafe {
				ptr::write_unaligned(resp_buf.as_mut_ptr().cast::<KernelRespHeader>(), final_hdr);
			}
			resp_buf[resp_hdr_len..resp_hdr_len + copy_len]
				.copy_from_slice(&resp_payload[..copy_len]);

			let mut put_ret = 0u32;
			unsafe {
				DeviceIoControl(
					worker_ctl,
					IOCTL_SMB2_PUT_RESP,
					resp_buf.as_ptr().cast(),
					(resp_hdr_len + copy_len) as u32,
					ptr::null_mut(),
					0,
					&mut put_ret,
					ptr::null_mut(),
				);
			}
		}

		unsafe {
			CloseHandle(worker_ctl);
		}
	}

	fn handle_request(&self, req: &KernelReqHeader, payload: &[u8]) -> (KernelRespHeader, Vec<u8>) {
		let mut resp = KernelRespHeader {
			req_id: req.req_id,
			status: STATUS_SUCCESS,
			_pad: 0,
			info: 0,
			remote_handle: 0,
			file_size: 0,
			alloc_size: 0,
			file_attrs: 0,
			payload_len: 0,
		};

		let Some(op) = FsOp::from_u32(req.op) else {
			resp.status = STATUS_NOT_SUPPORTED;
			return (resp, Vec::new());
		};

		let mut guard = self.inner.lock();
		let Some(share) = guard.mounts.get_mut(&req.mount_id) else {
			resp.status = STATUS_NETWORK_NAME_DELETED;
			return (resp, Vec::new());
		};

		match op {
			FsOp::Create => {
				let path = bytes_to_u16_vec(payload);
				let desired_access = (req.param64 & 0xFFFF_FFFF) as u32;
				let create_options = (req.param64 >> 32) as u32;
				let disposition = req.param0;
				let file_attrs = req.param1;
				let share_access = req.param2;

				// Ensure at least FILE_READ_ATTRIBUTES when NT sends 0 access.
				let access = if desired_access == 0 {
					0x0000_0080
				} else {
					desired_access
				};
				let mut res = share.client.create(
					&path,
					access,
					file_attrs,
					share_access,
					disposition,
					create_options,
				);
				if matches!(res, Err(SmbError::Transport(_))) && share.reconnect().is_ok() {
					res = share.client.create(
						&path,
						access,
						file_attrs,
						share_access,
						disposition,
						create_options,
					);
				}
				match res {
					Ok(cr) => {
						let hid = share.next_handle;
						share.next_handle += 1;
						share.handles.insert(hid, cr.file_id);
						resp.info = cr.create_action as u64;
						resp.remote_handle = hid;
						resp.file_size = cr.end_of_file;
						resp.alloc_size = cr.allocation_size;
						resp.file_attrs = cr.file_attributes;
						(resp, Vec::new())
					}
					Err(e) => {
						resp.status = e.to_ntstatus();
						(resp, Vec::new())
					}
				}
			}
			FsOp::Cleanup => {
				// Nothing mandatory on cleanup; SMB2 closes handle on Close.
				(resp, Vec::new())
			}
			FsOp::Close => {
				if let Some(fid) = share.handles.remove(&req.remote_handle) {
					let _ = share.client.close(fid);
				}
				(resp, Vec::new())
			}
			FsOp::Read => {
				let Some(&fid) = share.handles.get(&req.remote_handle) else {
					resp.status = STATUS_INVALID_HANDLE;
					return (resp, Vec::new());
				};
				match share.client.read(fid, req.param64, req.param0) {
					Ok(data) => {
						resp.info = data.len() as u64;
						(resp, data)
					}
					Err(e) => {
						resp.status = e.to_ntstatus();
						(resp, Vec::new())
					}
				}
			}
			FsOp::Write => {
				let Some(&fid) = share.handles.get(&req.remote_handle) else {
					resp.status = STATUS_INVALID_HANDLE;
					return (resp, Vec::new());
				};
				match share.client.write(fid, req.param64, payload) {
					Ok(written) => {
						resp.info = written as u64;
						(resp, Vec::new())
					}
					Err(e) => {
						resp.status = e.to_ntstatus();
						(resp, Vec::new())
					}
				}
			}
			FsOp::QueryDirectory => {
				let Some(&fid) = share.handles.get(&req.remote_handle) else {
					resp.status = STATUS_INVALID_HANDLE;
					return (resp, Vec::new());
				};
				let pat = bytes_to_u16_vec(payload);
				let mut smb_flags = 0u8;
				if req.param2 & SL_RESTART_SCAN != 0 {
					smb_flags |= SMB2_RESTART_SCANS;
				}
				if req.param2 & SL_RETURN_SINGLE_ENTRY != 0 {
					smb_flags |= SMB2_RETURN_SINGLE_ENTRY;
				}
				if req.param2 & SL_INDEX_SPECIFIED != 0 {
					smb_flags |= SMB2_INDEX_SPECIFIED;
				}
				match share.client.query_directory(
					fid,
					req.param1 as u8,
					smb_flags,
					&pat,
					req.param0,
				) {
					Ok(data) => {
						resp.info = data.len() as u64;
						(resp, data)
					}
					Err(e) => {
						resp.status = e.to_ntstatus();
						(resp, Vec::new())
					}
				}
			}
			FsOp::QueryInfo => {
				let Some(&fid) = share.handles.get(&req.remote_handle) else {
					resp.status = STATUS_INVALID_HANDLE;
					return (resp, Vec::new());
				};
				match share
					.client
					.query_file_info(fid, req.param1 as u8, req.param0)
				{
					Ok(data) => {
						resp.info = data.len() as u64;
						(resp, data)
					}
					Err(e) => {
						resp.status = e.to_ntstatus();
						(resp, Vec::new())
					}
				}
			}
			FsOp::SetInfo => {
				let Some(&fid) = share.handles.get(&req.remote_handle) else {
					resp.status = STATUS_INVALID_HANDLE;
					return (resp, Vec::new());
				};
				let info_class = req.param0 as u8;
				let res = if info_class == 10 {
					// FileRenameInformation: payload is share-relative UTF-16LE
					// path.
					let new_path = bytes_to_u16_vec(payload);
					share.client.rename_file(fid, req.param1 != 0, &new_path)
				} else {
					share.client.set_file_info(fid, info_class, payload)
				};
				if let Err(e) = res {
					resp.status = e.to_ntstatus();
				}
				(resp, Vec::new())
			}
			FsOp::QueryVolume => {
				let Some(&fid) = share.handles.get(&req.remote_handle) else {
					resp.status = STATUS_INVALID_HANDLE;
					return (resp, Vec::new());
				};
				match share
					.client
					.query_fs_info(fid, req.param1 as u8, req.param0)
				{
					Ok(data) => {
						resp.info = data.len() as u64;
						(resp, data)
					}
					Err(e) => {
						resp.status = e.to_ntstatus();
						(resp, Vec::new())
					}
				}
			}
			FsOp::Flush => {
				let Some(&fid) = share.handles.get(&req.remote_handle) else {
					resp.status = STATUS_INVALID_HANDLE;
					return (resp, Vec::new());
				};
				if let Err(e) = share.client.flush(fid) {
					resp.status = e.to_ntstatus();
				}
				(resp, Vec::new())
			}
		}
	}
}

unsafe extern "system" fn worker_thread_entry(param: *mut c_void) -> u32 {
	if !param.is_null() {
		let daemon = unsafe { &*param.cast::<MountDaemon>() };
		daemon.run_worker_loop();
	}
	0
}

fn bytes_to_u16_vec(bytes: &[u8]) -> Vec<u16> {
	let mut out = Vec::with_capacity(bytes.len() / 2);
	for chunk in bytes.chunks_exact(2) {
		out.push(u16::from_le_bytes([chunk[0], chunk[1]]));
	}
	out
}
