// SPDX-License-Identifier: GPL-2.0-only
//! Applies WireGuard `.conf` IPv4 settings to NT 4.0:
//! - Writes `[Interface] Address` to `WgDrv*\Parameters\Tcpip` (if changed).
//! - Adds/removes `[Peer] AllowedIPs` routes via `route.exe`.

use alloc::{format, string::String, vec::Vec};
use core::{
	ffi::c_void,
	net::Ipv4Addr,
	ptr,
};

use wg_proto::{Ipv4Cidr, PeerConfig};
use windows_sys::Win32::Foundation::CloseHandle;

const HKEY_LOCAL_MACHINE: isize = 0x8000_0002u32 as i32 as isize;
const KEY_READ: u32 = 0x0002_0019;
const KEY_SET_VALUE: u32 = 0x0000_0002;
const REG_DWORD: u32 = 4;
const REG_MULTI_SZ: u32 = 7;
const INFINITE: u32 = 0xFFFF_FFFF;

#[repr(C)]
struct StartupInfoA {
	cb: u32,
	reserved: *mut u8,
	desktop: *mut u8,
	title: *mut u8,
	x: u32,
	y: u32,
	x_size: u32,
	y_size: u32,
	x_count_chars: u32,
	y_count_chars: u32,
	fill_attribute: u32,
	flags: u32,
	show_window: u16,
	cb_reserved2: u16,
	lp_reserved2: *mut u8,
	std_input: *mut c_void,
	std_output: *mut c_void,
	std_error: *mut c_void,
}

#[repr(C)]
struct ProcessInformation {
	process: *mut c_void,
	thread: *mut c_void,
	process_id: u32,
	thread_id: u32,
}

unsafe extern "system" {
	fn RegOpenKeyExA(
		hkey: isize,
		sub_key: *const u8,
		options: u32,
		sam_desired: u32,
		phk_result: *mut isize,
	) -> i32;
	fn RegEnumKeyExA(
		hkey: isize,
		index: u32,
		name: *mut u8,
		cch_name: *mut u32,
		reserved: *mut u32,
		class: *mut u8,
		cch_class: *mut u32,
		last_write: *mut c_void,
	) -> i32;
	fn RegQueryValueExA(
		hkey: isize,
		value_name: *const u8,
		reserved: *mut u32,
		ty: *mut u32,
		data: *mut u8,
		cb_data: *mut u32,
	) -> i32;
	fn RegSetValueExA(
		hkey: isize,
		value_name: *const u8,
		reserved: u32,
		ty: u32,
		data: *const u8,
		cb_data: u32,
	) -> i32;
	fn RegCloseKey(hkey: isize) -> i32;
	fn CreateProcessA(
		app_name: *const u8,
		cmd_line: *mut u8,
		proc_attrs: *const c_void,
		thread_attrs: *const c_void,
		inherit_handles: i32,
		creation_flags: u32,
		env: *const c_void,
		cur_dir: *const u8,
		startup_info: *const StartupInfoA,
		proc_info: *mut ProcessInformation,
	) -> i32;
	fn WaitForSingleObject(handle: *mut c_void, millis: u32) -> u32;
}

fn cstr(s: &str) -> Vec<u8> {
	let mut v = Vec::with_capacity(s.len() + 1);
	v.extend_from_slice(s.as_bytes());
	v.push(0);
	v
}

fn multi_sz(s: &str) -> Vec<u8> {
	let mut v = Vec::with_capacity(s.len() + 2);
	v.extend_from_slice(s.as_bytes());
	v.push(0);
	v.push(0);
	v
}

#[must_use]
pub fn cidr_mask(prefix_len: u8) -> Ipv4Addr {
	if prefix_len == 0 {
		Ipv4Addr::UNSPECIFIED
	} else if prefix_len >= 32 {
		Ipv4Addr::BROADCAST
	} else {
		Ipv4Addr::from(u32::MAX << (32 - prefix_len))
	}
}

#[must_use]
pub fn cidr_network(cidr: Ipv4Cidr) -> Ipv4Addr {
	let mask = u32::from(cidr_mask(cidr.prefix_len));
	Ipv4Addr::from(u32::from(cidr.addr) & mask)
}

fn read_first_multi_sz(hkey: isize, name: &str) -> Option<String> {
	let cname = cstr(name);
	let mut buf = [0u8; 64];
	let mut len = buf.len() as u32;
	let mut ty = 0u32;
	let rc = unsafe { RegQueryValueExA(hkey, cname.as_ptr(), ptr::null_mut(), &mut ty, buf.as_mut_ptr(), &mut len) };
	if rc != 0 || len == 0 {
		return None;
	}
	let slice = &buf[..len as usize];
	let end = slice.iter().position(|&b| b == 0).unwrap_or(slice.len());
	String::from_utf8(slice[..end].to_vec()).ok()
}

/// Finds `HKLM\SYSTEM\CurrentControlSet\Services\WgDrv*\Parameters\Tcpip`.
fn find_wgdrv_tcpip_key() -> Option<String> {
	let base = cstr("SYSTEM\\CurrentControlSet\\Services");
	let mut h_services: isize = 0;
	if unsafe { RegOpenKeyExA(HKEY_LOCAL_MACHINE, base.as_ptr(), 0, KEY_READ, &mut h_services) } != 0 {
		return None;
	}
	let mut found = None;
	let mut idx = 0u32;
	loop {
		let mut name = [0u8; 64];
		let mut name_len = name.len() as u32;
		let rc = unsafe {
			RegEnumKeyExA(
				h_services,
				idx,
				name.as_mut_ptr(),
				&mut name_len,
				ptr::null_mut(),
				ptr::null_mut(),
				ptr::null_mut(),
				ptr::null_mut(),
			)
		};
		if rc != 0 {
			break;
		}
		idx += 1;
		if let Ok(key_name) = core::str::from_utf8(&name[..name_len as usize])
			&& key_name.len() > 5
			&& key_name[..5].eq_ignore_ascii_case("WgDrv")
		{
			let candidate = format!("SYSTEM\\CurrentControlSet\\Services\\{key_name}\\Parameters\\Tcpip");
			let c_cand = cstr(&candidate);
			let mut h_test: isize = 0;
			if unsafe { RegOpenKeyExA(HKEY_LOCAL_MACHINE, c_cand.as_ptr(), 0, KEY_READ, &mut h_test) } == 0 {
				unsafe { RegCloseKey(h_test) };
				found = Some(candidate);
				break;
			}
		}
	}
	unsafe { RegCloseKey(h_services) };
	found
}

/// Updates the `WgDrv*` adapter's static IPv4 address & subnet mask in the
/// NT 4.0 registry if it differs from `[Interface] Address`.
/// Returns `true` if the registry was changed (reboot needed once for `TCPIP.SYS`).
pub fn apply_interface_address(cidr: Ipv4Cidr) -> Option<bool> {
	let subkey = find_wgdrv_tcpip_key()?;
	let c_sub = cstr(&subkey);
	let mut hkey: isize = 0;
	if unsafe { RegOpenKeyExA(HKEY_LOCAL_MACHINE, c_sub.as_ptr(), 0, KEY_READ | KEY_SET_VALUE, &mut hkey) } != 0 {
		return None;
	}

	let ip_str = format!("{}", cidr.addr);
	let mask_str = format!("{}", cidr_mask(cidr.prefix_len));
	let cur_ip = read_first_multi_sz(hkey, "IPAddress");
	let cur_mask = read_first_multi_sz(hkey, "SubnetMask");

	if cur_ip.as_deref() == Some(ip_str.as_str()) && cur_mask.as_deref() == Some(mask_str.as_str()) {
		unsafe { RegCloseKey(hkey) };
		return Some(false);
	}

	let dhcp = 0u32.to_le_bytes();
	let ip_msz = multi_sz(&ip_str);
	let mask_msz = multi_sz(&mask_str);
	unsafe {
		RegSetValueExA(hkey, cstr("EnableDHCP").as_ptr(), 0, REG_DWORD, dhcp.as_ptr(), 4);
		RegSetValueExA(hkey, cstr("IPAddress").as_ptr(), 0, REG_MULTI_SZ, ip_msz.as_ptr(), ip_msz.len() as u32);
		RegSetValueExA(hkey, cstr("SubnetMask").as_ptr(), 0, REG_MULTI_SZ, mask_msz.as_ptr(), mask_msz.len() as u32);
		RegCloseKey(hkey);
	}
	Some(true)
}

fn run_command(cmdline: &str) -> bool {
	let mut buf = cstr(cmdline);
	let si = StartupInfoA {
		cb: core::mem::size_of::<StartupInfoA>() as u32,
		reserved: ptr::null_mut(),
		desktop: ptr::null_mut(),
		title: ptr::null_mut(),
		x: 0,
		y: 0,
		x_size: 0,
		y_size: 0,
		x_count_chars: 0,
		y_count_chars: 0,
		fill_attribute: 0,
		flags: 0,
		show_window: 0,
		cb_reserved2: 0,
		lp_reserved2: ptr::null_mut(),
		std_input: ptr::null_mut(),
		std_output: ptr::null_mut(),
		std_error: ptr::null_mut(),
	};
	let mut pi = ProcessInformation {
		process: ptr::null_mut(),
		thread: ptr::null_mut(),
		process_id: 0,
		thread_id: 0,
	};
	let ok = unsafe {
		CreateProcessA(
			ptr::null(),
			buf.as_mut_ptr(),
			ptr::null(),
			ptr::null(),
			0,
			0,
			ptr::null(),
			ptr::null(),
			&si,
			&mut pi,
		)
	};
	if ok == 0 {
		return false;
	}
	unsafe {
		WaitForSingleObject(pi.process, INFINITE);
		CloseHandle(pi.thread);
		CloseHandle(pi.process);
	}
	true
}

/// Adds temporary IPv4 routes for each peer's `AllowedIPs` via `route.exe`.
/// Skips `0.0.0.0/0` so the physical LAN route to the peer endpoint stays intact.
pub fn add_allowed_routes(local_cidr: Option<Ipv4Cidr>, peers: &[PeerConfig]) -> Vec<Ipv4Cidr> {
	let Some(local) = local_cidr else {
		return Vec::new();
	};
	let gw = local.addr;
	let mut added = Vec::new();
	for peer in peers {
		for &cidr in &peer.allowed_ips {
			if cidr.prefix_len == 0 {
				continue;
			}
			// Skip the subnet already directly attached to our adapter.
			if local.prefix_len > 0 && local.prefix_len == cidr.prefix_len && cidr_network(local) == cidr_network(cidr) {
				continue;
			}
			let net = cidr_network(cidr);
			let mask = cidr_mask(cidr.prefix_len);
			let cmd = format!("route add {net} mask {mask} {gw}");
			if run_command(&cmd) {
				added.push(cidr);
			}
		}
	}
	added
}

pub fn remove_routes(routes: &[Ipv4Cidr]) {
	for &cidr in routes {
		let net = cidr_network(cidr);
		let mask = cidr_mask(cidr.prefix_len);
		let cmd = format!("route delete {net} mask {mask}");
		let _ = run_command(&cmd);
	}
}
