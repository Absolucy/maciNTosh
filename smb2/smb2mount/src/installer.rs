// SPDX-License-Identifier: GPL-2.0-only
//! Copies `smb2fs.sys` into `System32\drivers\` and manages its NT kernel
//! driver service via Service Control Manager.

use alloc::{format, string::String, vec::Vec};
use core::ptr;
use windows_sys::Win32::{
	Foundation::{ERROR_SERVICE_ALREADY_RUNNING, ERROR_SERVICE_EXISTS, GetLastError},
	Storage::FileSystem::CopyFileA,
	System::{
		LibraryLoader::GetModuleFileNameA,
		Services::{
			CloseServiceHandle, ControlService, CreateServiceA, DeleteService, OpenSCManagerA,
			OpenServiceA, SC_MANAGER_ALL_ACCESS, SERVICE_ALL_ACCESS, SERVICE_AUTO_START,
			SERVICE_CONTROL_STOP, SERVICE_ERROR_NORMAL, SERVICE_KERNEL_DRIVER, SERVICE_STATUS,
			StartServiceA,
		},
		SystemInformation::GetSystemDirectoryA,
	},
};

const SVC_NAME: &[u8] = b"Smb2Fs\0";
const SVC_DISPLAY: &[u8] = b"SMB 2/3 Filesystem Driver\0";

fn cstr(s: &str) -> Vec<u8> {
	let mut v = Vec::with_capacity(s.len() + 1);
	v.extend_from_slice(s.as_bytes());
	v.push(0);
	v
}

pub fn install_and_start_driver() -> Result<String, String> {
	let mut exe_buf = [0u8; 260];
	let exe_len =
		unsafe { GetModuleFileNameA(ptr::null_mut(), exe_buf.as_mut_ptr(), 260) } as usize;
	if exe_len == 0 {
		return Err(String::from("GetModuleFileNameA failed"));
	}
	let exe_path = String::from_utf8_lossy(&exe_buf[..exe_len]);
	let dir = match exe_path.rfind('\\') {
		Some(idx) => &exe_path[..idx],
		None => ".",
	};
	let src_sys = format!("{dir}\\smb2fs.sys");

	let mut sys_buf = [0u8; 260];
	let sys_len = unsafe { GetSystemDirectoryA(sys_buf.as_mut_ptr(), 260) } as usize;
	if sys_len == 0 {
		return Err(String::from("GetSystemDirectoryA failed"));
	}
	let sys_dir = String::from_utf8_lossy(&sys_buf[..sys_len]);
	let dst_sys = format!("{sys_dir}\\drivers\\smb2fs.sys");

	let src_c = cstr(&src_sys);
	let dst_c = cstr(&dst_sys);
	if unsafe { CopyFileA(src_c.as_ptr(), dst_c.as_ptr(), 0) } == 0 {
		let err = unsafe { GetLastError() };
		return Err(format!(
			"failed to copy {src_sys} to {dst_sys} (error {err})"
		));
	}

	let scm = unsafe { OpenSCManagerA(ptr::null(), ptr::null(), SC_MANAGER_ALL_ACCESS) };
	if scm.is_null() {
		let err = unsafe { GetLastError() };
		return Err(format!(
			"OpenSCManager failed (error {err}) - log in as Administrator"
		));
	}

	let mut svc = unsafe {
		CreateServiceA(
			scm,
			SVC_NAME.as_ptr(),
			SVC_DISPLAY.as_ptr(),
			SERVICE_ALL_ACCESS,
			SERVICE_KERNEL_DRIVER,
			SERVICE_AUTO_START,
			SERVICE_ERROR_NORMAL,
			dst_c.as_ptr(),
			ptr::null(),
			ptr::null_mut(),
			ptr::null(),
			ptr::null(),
			ptr::null(),
		)
	};
	if svc.is_null() {
		let err = unsafe { GetLastError() };
		if err == ERROR_SERVICE_EXISTS {
			svc = unsafe { OpenServiceA(scm, SVC_NAME.as_ptr(), SERVICE_ALL_ACCESS) };
		}
		if svc.is_null() {
			unsafe {
				CloseServiceHandle(scm);
			}
			return Err(format!("CreateService/OpenService failed (error {err})"));
		}
	}

	let started = unsafe { StartServiceA(svc, 0, ptr::null()) };
	let start_err = if started == 0 {
		unsafe { GetLastError() }
	} else {
		0
	};
	unsafe {
		CloseServiceHandle(svc);
		CloseServiceHandle(scm);
	}

	if started != 0 || start_err == ERROR_SERVICE_ALREADY_RUNNING {
		Ok(String::from("Driver smb2fs.sys installed and running."))
	} else {
		Err(format!(
			"Driver installed, but StartService failed (error {start_err})"
		))
	}
}

pub fn uninstall_driver() -> Result<String, String> {
	let scm = unsafe { OpenSCManagerA(ptr::null(), ptr::null(), SC_MANAGER_ALL_ACCESS) };
	if scm.is_null() {
		return Err(format!("OpenSCManager failed (error {})", unsafe {
			GetLastError()
		}));
	}
	let svc = unsafe { OpenServiceA(scm, SVC_NAME.as_ptr(), SERVICE_ALL_ACCESS) };
	if svc.is_null() {
		unsafe {
			CloseServiceHandle(scm);
		}
		return Err(String::from("Smb2Fs service is not installed"));
	}
	let mut status = SERVICE_STATUS {
		dwServiceType: 0,
		dwCurrentState: 0,
		dwControlsAccepted: 0,
		dwWin32ExitCode: 0,
		dwServiceSpecificExitCode: 0,
		dwCheckPoint: 0,
		dwWaitHint: 0,
	};
	unsafe {
		ControlService(svc, SERVICE_CONTROL_STOP, &mut status);
		let del_ok = DeleteService(svc) != 0;
		CloseServiceHandle(svc);
		CloseServiceHandle(scm);
		if del_ok {
			Ok(String::from("Driver service Smb2Fs removed."))
		} else {
			Err(format!("DeleteService failed (error {})", GetLastError()))
		}
	}
}
