// SPDX-License-Identifier: GPL-2.0-only
//! Registry persistence for saved SMB 2/3 shares and Windows startup autostart.

use alloc::{format, string::String, vec, vec::Vec};
use core::ptr;
use windows_sys::Win32::{
	Foundation::ERROR_SUCCESS,
	System::{
		LibraryLoader::GetModuleFileNameA,
		Registry::{
			HKEY, HKEY_CURRENT_USER, KEY_READ, KEY_WRITE, REG_BINARY, REG_DWORD, REG_SZ,
			RegCloseKey, RegCreateKeyExA, RegDeleteKeyA, RegDeleteValueA, RegEnumKeyExA,
			RegOpenKeyExA, RegQueryValueExA, RegSetValueExA,
		},
	},
};

const SHARES_ROOT_KEY: &[u8] = b"Software\\maciNTosh\\Smb2Mount\\Shares\0";
const RUN_KEY: &[u8] = b"Software\\Microsoft\\Windows\\CurrentVersion\\Run\0";
const RUN_VALUE: &[u8] = b"Smb2Mount\0";

// Simple local obfuscation key so passwords are not casually legible in
// regedit.
const PASS_MASK: &[u8] = b"maciNTosh-smb2-local-mask!";

#[derive(Clone, Debug)]
pub struct ShareConfig {
	pub drive_letter: u8,
	pub server: String,
	pub share: String,
	pub username: String,
	pub password: String,
	pub domain: String,
	pub auto_connect: bool,
}

impl ShareConfig {
	#[must_use]
	pub fn unc_display(&self) -> String {
		format!("\\\\{}\\{}", self.server, self.share)
	}
}

fn cstr(s: &str) -> Vec<u8> {
	let mut v = Vec::with_capacity(s.len() + 1);
	v.extend_from_slice(s.as_bytes());
	v.push(0);
	v
}

fn xor_mask(input: &[u8]) -> Vec<u8> {
	input
		.iter()
		.enumerate()
		.map(|(i, &b)| b ^ PASS_MASK[i % PASS_MASK.len()])
		.collect()
}

fn open_shares_root(write: bool) -> Option<HKEY> {
	let mut hkey: HKEY = ptr::null_mut();
	let rc = if write {
		unsafe {
			RegCreateKeyExA(
				HKEY_CURRENT_USER,
				SHARES_ROOT_KEY.as_ptr(),
				0,
				ptr::null_mut(),
				0,
				KEY_READ | KEY_WRITE,
				ptr::null(),
				&mut hkey,
				ptr::null_mut(),
			)
		}
	} else {
		unsafe {
			RegOpenKeyExA(
				HKEY_CURRENT_USER,
				SHARES_ROOT_KEY.as_ptr(),
				0,
				KEY_READ,
				&mut hkey,
			)
		}
	};
	if rc == ERROR_SUCCESS {
		Some(hkey)
	} else {
		None
	}
}

fn reg_write_str(hkey: HKEY, name: &[u8], val: &str) {
	let bytes = cstr(val);
	unsafe {
		RegSetValueExA(
			hkey,
			name.as_ptr(),
			0,
			REG_SZ,
			bytes.as_ptr(),
			bytes.len() as u32,
		);
	}
}

fn reg_read_str(hkey: HKEY, name: &[u8]) -> String {
	let mut ty = 0u32;
	let mut len = 0u32;
	let rc = unsafe {
		RegQueryValueExA(
			hkey,
			name.as_ptr(),
			ptr::null_mut(),
			&mut ty,
			ptr::null_mut(),
			&mut len,
		)
	};
	if rc != ERROR_SUCCESS || ty != REG_SZ || len == 0 {
		return String::new();
	}
	let mut buf = vec![0u8; len as usize];
	let rc2 = unsafe {
		RegQueryValueExA(
			hkey,
			name.as_ptr(),
			ptr::null_mut(),
			&mut ty,
			buf.as_mut_ptr(),
			&mut len,
		)
	};
	if rc2 != ERROR_SUCCESS {
		return String::new();
	}
	while buf.last() == Some(&0) {
		buf.pop();
	}
	String::from_utf8_lossy(&buf).into_owned()
}

fn reg_read_bin(hkey: HKEY, name: &[u8]) -> Vec<u8> {
	let mut ty = 0u32;
	let mut len = 0u32;
	let rc = unsafe {
		RegQueryValueExA(
			hkey,
			name.as_ptr(),
			ptr::null_mut(),
			&mut ty,
			ptr::null_mut(),
			&mut len,
		)
	};
	if rc != ERROR_SUCCESS || ty != REG_BINARY || len == 0 {
		return Vec::new();
	}
	let mut buf = vec![0u8; len as usize];
	let rc2 = unsafe {
		RegQueryValueExA(
			hkey,
			name.as_ptr(),
			ptr::null_mut(),
			&mut ty,
			buf.as_mut_ptr(),
			&mut len,
		)
	};
	if rc2 != ERROR_SUCCESS {
		return Vec::new();
	}
	buf.truncate(len as usize);
	buf
}

fn reg_read_dword(hkey: HKEY, name: &[u8]) -> u32 {
	let mut ty = 0u32;
	let mut val = 0u32;
	let mut len = 4u32;
	let rc = unsafe {
		RegQueryValueExA(
			hkey,
			name.as_ptr(),
			ptr::null_mut(),
			&mut ty,
			(&mut val as *mut u32).cast(),
			&mut len,
		)
	};
	if rc == ERROR_SUCCESS && ty == REG_DWORD {
		val
	} else {
		0
	}
}

pub fn load_shares() -> Vec<ShareConfig> {
	let Some(root) = open_shares_root(false) else {
		return Vec::new();
	};
	let mut out = Vec::new();
	let mut idx = 0u32;
	loop {
		let mut name_buf = [0u8; 32];
		let mut name_len = name_buf.len() as u32;
		let rc = unsafe {
			RegEnumKeyExA(
				root,
				idx,
				name_buf.as_mut_ptr(),
				&mut name_len,
				ptr::null_mut(),
				ptr::null_mut(),
				ptr::null_mut(),
				ptr::null_mut(),
			)
		};
		if rc != ERROR_SUCCESS {
			break;
		}
		idx += 1;
		if name_len == 0 {
			continue;
		}
		let letter = name_buf[0].to_ascii_uppercase();
		if !letter.is_ascii_uppercase() {
			continue;
		}
		let mut sub: HKEY = ptr::null_mut();
		if unsafe { RegOpenKeyExA(root, name_buf.as_ptr(), 0, KEY_READ, &mut sub) } != ERROR_SUCCESS
		{
			continue;
		}
		let server = reg_read_str(sub, b"Server\0");
		let share = reg_read_str(sub, b"Share\0");
		let username = reg_read_str(sub, b"Username\0");
		let pass_raw = xor_mask(&reg_read_bin(sub, b"Password\0"));
		let password = String::from_utf8_lossy(&pass_raw).into_owned();
		let domain = reg_read_str(sub, b"Domain\0");
		let auto_connect = reg_read_dword(sub, b"AutoConnect\0") != 0;
		unsafe {
			RegCloseKey(sub);
		}
		if !server.is_empty() && !share.is_empty() {
			out.push(ShareConfig {
				drive_letter: letter,
				server,
				share,
				username,
				password,
				domain,
				auto_connect,
			});
		}
	}
	unsafe {
		RegCloseKey(root);
	}
	out.sort_by_key(|s| s.drive_letter);
	out
}

pub fn save_share(cfg: &ShareConfig) -> bool {
	let Some(root) = open_shares_root(true) else {
		return false;
	};
	let sub_name = [cfg.drive_letter.to_ascii_uppercase(), 0];
	let mut sub: HKEY = ptr::null_mut();
	let rc = unsafe {
		RegCreateKeyExA(
			root,
			sub_name.as_ptr(),
			0,
			ptr::null_mut(),
			0,
			KEY_WRITE,
			ptr::null(),
			&mut sub,
			ptr::null_mut(),
		)
	};
	if rc != ERROR_SUCCESS {
		unsafe {
			RegCloseKey(root);
		}
		return false;
	}
	reg_write_str(sub, b"Server\0", &cfg.server);
	reg_write_str(sub, b"Share\0", &cfg.share);
	reg_write_str(sub, b"Username\0", &cfg.username);
	reg_write_str(sub, b"Domain\0", &cfg.domain);
	let enc_pass = xor_mask(cfg.password.as_bytes());
	unsafe {
		RegSetValueExA(
			sub,
			b"Password\0".as_ptr(),
			0,
			REG_BINARY,
			enc_pass.as_ptr(),
			enc_pass.len() as u32,
		);
		let auto_dw = u32::from(cfg.auto_connect);
		RegSetValueExA(
			sub,
			b"AutoConnect\0".as_ptr(),
			0,
			REG_DWORD,
			(&auto_dw as *const u32).cast(),
			4,
		);
		RegCloseKey(sub);
		RegCloseKey(root);
	}
	true
}

pub fn delete_share(letter: u8) {
	let Some(root) = open_shares_root(true) else {
		return;
	};
	let sub_name = [letter.to_ascii_uppercase(), 0];
	unsafe {
		RegDeleteKeyA(root, sub_name.as_ptr());
		RegCloseKey(root);
	}
}

pub fn is_startup_enabled() -> bool {
	let mut hkey: HKEY = ptr::null_mut();
	if unsafe { RegOpenKeyExA(HKEY_CURRENT_USER, RUN_KEY.as_ptr(), 0, KEY_READ, &mut hkey) }
		!= ERROR_SUCCESS
	{
		return false;
	}
	let mut ty = 0u32;
	let mut len = 0u32;
	let ok = unsafe {
		RegQueryValueExA(
			hkey,
			RUN_VALUE.as_ptr(),
			ptr::null_mut(),
			&mut ty,
			ptr::null_mut(),
			&mut len,
		) == ERROR_SUCCESS
	};
	unsafe {
		RegCloseKey(hkey);
	}
	ok
}

pub fn set_startup_enabled(enable: bool) -> bool {
	let mut hkey: HKEY = ptr::null_mut();
	let rc = unsafe {
		RegCreateKeyExA(
			HKEY_CURRENT_USER,
			RUN_KEY.as_ptr(),
			0,
			ptr::null_mut(),
			0,
			KEY_WRITE,
			ptr::null(),
			&mut hkey,
			ptr::null_mut(),
		)
	};
	if rc != ERROR_SUCCESS {
		return false;
	}
	let ok = if enable {
		let mut exe_buf = [0u8; 260];
		let n = unsafe { GetModuleFileNameA(ptr::null_mut(), exe_buf.as_mut_ptr(), 260) } as usize;
		if n == 0 {
			false
		} else {
			let exe = String::from_utf8_lossy(&exe_buf[..n]);
			let cmd = format!("\"{exe}\" --tray");
			reg_write_str(hkey, RUN_VALUE, &cmd);
			true
		}
	} else {
		unsafe { RegDeleteValueA(hkey, RUN_VALUE.as_ptr()) };
		true
	};
	unsafe {
		RegCloseKey(hkey);
	}
	ok
}
