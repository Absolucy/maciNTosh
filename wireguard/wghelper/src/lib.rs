// SPDX-License-Identifier: GPL-2.0-only
//! User-mode WireGuard helper CLI for Windows NT 4.0 PowerPC (`wghelper.exe`).
//!
//! Commands:
//! - `wghelper genkey`
//! - `wghelper pubkey <base64-private-key>`
//! - `wghelper up <path-to-wireguard.conf>`
#![no_std]

extern crate alloc;

mod alloc_win;
mod console;
mod net;
mod netcfg;
mod rng;

use alloc::{format, vec, vec::Vec};
use core::{
	ffi::CStr,
	mem::size_of,
	ptr,
	sync::atomic::{AtomicBool, Ordering},
};

use wg_ipc::{
	CTL_DEVICE_WIN32_PATH, IOCTL_WG_READ_FRAME, IOCTL_WG_SET_LINK_STATUS, IOCTL_WG_WRITE_FRAME,
	MAX_FRAME_SIZE, WgLinkStatus,
};
use wg_proto::{PublicKey, StaticSecret, Timestamp, WgEngine, decode_key, encode_key, parse_config};
use windows_sys::Win32::{
	Foundation::{CloseHandle, FILETIME, GENERIC_READ, GENERIC_WRITE, INVALID_HANDLE_VALUE},
	Storage::FileSystem::{CreateFileA, FILE_ATTRIBUTE_NORMAL, OPEN_EXISTING},
	System::{
		IO::DeviceIoControl,
		SystemInformation::GetSystemTimeAsFileTime,
		Threading::{ExitProcess, Sleep},
	},
};
use zeroize::Zeroizing;

use crate::{
	alloc_win::WinHeapAllocator,
	console::{println, read_text_file},
	net::{UdpSocket, cleanup_winsock, init_winsock, resolve_ipv4},
	netcfg::{add_allowed_routes, apply_interface_address, cidr_mask, remove_routes},
	rng::fill_random,
};

unsafe extern "system" {
	fn GetCommandLineA() -> *const u8;
	fn SetConsoleCtrlHandler(
		handler: Option<unsafe extern "system" fn(u32) -> i32>,
		add: i32,
	) -> i32;
}

#[global_allocator]
static ALLOC: WinHeapAllocator = WinHeapAllocator;

static STOP: AtomicBool = AtomicBool::new(false);

unsafe extern "system" fn ctrl_handler(_ctrl_type: u32) -> i32 {
	STOP.store(true, Ordering::Release);
	1
}

#[cfg(not(test))]
#[panic_handler]
fn panic(_info: &core::panic::PanicInfo<'_>) -> ! {
	unsafe { ExitProcess(1) }
}

/// Converts NT `FILETIME` (100 ns intervals since 1601-01-01) to Unix `Timestamp`.
fn now_timestamp() -> Timestamp {
	let mut ft = FILETIME {
		dwLowDateTime: 0,
		dwHighDateTime: 0,
	};
	unsafe { GetSystemTimeAsFileTime(&mut ft) };
	let ticks_100ns = (u64::from(ft.dwHighDateTime) << 32) | u64::from(ft.dwLowDateTime);
	// Seconds between 1601-01-01 and 1970-01-01.
	const EPOCH_DIFF_SECS: i64 = 11_644_473_600;
	let secs = (ticks_100ns / 10_000_000) as i64 - EPOCH_DIFF_SECS;
	let nanos = ((ticks_100ns % 10_000_000) * 100) as i32;
	Timestamp::new(secs, nanos).unwrap_or(Timestamp::UNIX_EPOCH)
}

fn split_args(cmdline: &str) -> Vec<&str> {
	let mut args = Vec::new();
	let mut rest = cmdline.trim();
	while !rest.is_empty() {
		let (tok, tail) = if let Some(after_quote) = rest.strip_prefix('"') {
			match after_quote.split_once('"') {
				Some((q, t)) => (q, t.trim_start()),
				None => (after_quote, ""),
			}
		} else {
			match rest.split_once(|c: char| c.is_ascii_whitespace()) {
				Some((w, t)) => (w, t.trim_start()),
				None => (rest, ""),
			}
		};
		if !tok.is_empty() {
			args.push(tok);
		}
		rest = tail;
	}
	args
}

struct DriverHandle(*mut core::ffi::c_void);

impl DriverHandle {
	fn open() -> Option<Self> {
		let mut path = Vec::with_capacity(CTL_DEVICE_WIN32_PATH.len() + 1);
		path.extend_from_slice(CTL_DEVICE_WIN32_PATH.as_bytes());
		path.push(0);
		let h = unsafe {
			CreateFileA(
				path.as_ptr(),
				GENERIC_READ | GENERIC_WRITE,
				0,
				ptr::null(),
				OPEN_EXISTING,
				FILE_ATTRIBUTE_NORMAL,
				ptr::null_mut(),
			)
		};
		if h == INVALID_HANDLE_VALUE {
			None
		} else {
			Some(Self(h))
		}
	}

	fn read_frame(&self, buf: &mut [u8]) -> usize {
		let mut bytes_returned = 0u32;
		let ok = unsafe {
			DeviceIoControl(
				self.0,
				IOCTL_WG_READ_FRAME,
				ptr::null(),
				0,
				buf.as_mut_ptr().cast(),
				buf.len() as u32,
				&mut bytes_returned,
				ptr::null_mut(),
			)
		};
		if ok == 0 { 0 } else { bytes_returned as usize }
	}

	fn write_frame(&self, frame: &[u8]) -> bool {
		let mut bytes_returned = 0u32;
		let ok = unsafe {
			DeviceIoControl(
				self.0,
				IOCTL_WG_WRITE_FRAME,
				frame.as_ptr().cast(),
				frame.len() as u32,
				ptr::null_mut(),
				0,
				&mut bytes_returned,
				ptr::null_mut(),
			)
		};
		ok != 0
	}

	fn set_link_status(&self, connected: bool) {
		let status = WgLinkStatus {
			connected: u32::from(connected),
		};
		let mut bytes_returned = 0u32;
		unsafe {
			DeviceIoControl(
				self.0,
				IOCTL_WG_SET_LINK_STATUS,
				(&status as *const WgLinkStatus).cast(),
				size_of::<WgLinkStatus>() as u32,
				ptr::null_mut(),
				0,
				&mut bytes_returned,
				ptr::null_mut(),
			);
		}
	}
}

impl Drop for DriverHandle {
	fn drop(&mut self) {
		self.set_link_status(false);
		unsafe { CloseHandle(self.0) };
	}
}

fn cmd_genkey() -> u32 {
	let mut key = Zeroizing::new([0u8; 32]);
	if !fill_random(&mut *key) {
		println("wghelper: CryptGenRandom failed");
		return 1;
	}
	// Standard WireGuard Curve25519 clamping.
	key[0] &= 248;
	key[31] &= 127;
	key[31] |= 64;
	println(&encode_key(&key));
	0
}

fn cmd_pubkey(priv_b64: &str) -> u32 {
	let Ok(bytes) = decode_key(priv_b64) else {
		println("wghelper: invalid base64 private key");
		return 1;
	};
	let pub_key = PublicKey::from(&StaticSecret::from(Zeroizing::new(bytes)));
	println(&encode_key(&pub_key.to_bytes()));
	0
}

fn cmd_up(conf_path: &str) -> u32 {
	let Some(conf_text) = read_text_file(conf_path) else {
		println(&format!("wghelper: failed to read {conf_path}"));
		return 1;
	};
	let mut config = match parse_config(&conf_text) {
		Ok(c) => c,
		Err(e) => {
			println(&format!("wghelper: {e}"));
			return 1;
		}
	};
	let listen_port = config.listen_port.unwrap_or(0);
	let local_cidr = config.addresses.first().copied();
	if let Some(cidr) = local_cidr {
		match apply_interface_address(cidr) {
			Some(true) => println(&format!(
				"wghelper: set WgDrv IP to {} mask {} (reboot once if NT4 was not using it yet)",
				cidr.addr,
				cidr_mask(cidr.prefix_len)
			)),
			Some(false) => {}
			None => println("wghelper: note - could not update WgDrv Tcpip registry key"),
		}
	}

	if !init_winsock() {
		println("wghelper: WSAStartup failed");
		return 1;
	}
	for peer in &mut config.peers {
		if let Some((host, port)) = &peer.endpoint_host {
			match resolve_ipv4(host) {
				Some(ip) => {
					println(&format!("wghelper: resolved {host} -> {ip}:{port}"));
					peer.endpoint = Some(core::net::SocketAddr::V4(core::net::SocketAddrV4::new(ip, *port)));
				}
				None => {
					println(&format!("wghelper: failed to resolve endpoint {host}"));
					cleanup_winsock();
					return 1;
				}
			}
		}
	}
	let peers_for_routes = config.peers.clone();
	let Some(udp) = UdpSocket::bind_v4(listen_port) else {
		println(&format!("wghelper: failed to bind UDP port {listen_port}"));
		cleanup_winsock();
		return 1;
	};
	let Some(drv) = DriverHandle::open() else {
		println("wghelper: failed to open \\\\.\\WireGuard (is wgdrv.sys installed and started?)");
		cleanup_winsock();
		return 1;
	};

	let mut rng_seed = Zeroizing::new([0u8; 32]);
	if !fill_random(&mut *rng_seed) {
		println("wghelper: CryptGenRandom failed");
		cleanup_winsock();
		return 1;
	}

	let now = now_timestamp();
	let mut engine = match WgEngine::new(config, rng_seed, now) {
		Ok(e) => e,
		Err(e) => {
			println(&format!("wghelper: {e}"));
			cleanup_winsock();
			return 1;
		}
	};

	unsafe { SetConsoleCtrlHandler(Some(ctrl_handler), 1) };
	let added_routes = add_allowed_routes(local_cidr, &peers_for_routes);
	if !added_routes.is_empty() {
		println(&format!("wghelper: added {} route(s) from AllowedIPs", added_routes.len()));
	}
	println("wghelper: tunnel up, press Ctrl+C to stop");

	engine.initiate_all(now);
	let mut was_connected = false;
	let mut eth_buf = vec![0u8; MAX_FRAME_SIZE];
	let mut udp_buf = vec![0u8; 2048];

	while !STOP.load(Ordering::Acquire) {
		let now = now_timestamp();
		let mut did_work = false;

		// Pump outbound Ethernet frames from TCPIP.SYS -> WireGuard -> UDP.
		for _ in 0..8 {
			let n = drv.read_frame(&mut eth_buf);
			if n == 0 {
				break;
			}
			did_work = true;
			engine.handle_eth_frame(&eth_buf[..n], now);
		}

		// Pump inbound UDP datagrams -> WireGuard -> TCPIP.SYS.
		for _ in 0..16 {
			let Some((n, src)) = udp.recv_from(&mut udp_buf) else {
				break;
			};
			did_work = true;
			let _ = engine.handle_udp_rx(src, &udp_buf[..n], now);
		}

		if let Some(deadline) = engine.poll_timeout()
			&& now >= deadline
		{
			engine.handle_timeout(now);
		}

		while let Some((dst, pkt)) = engine.pop_udp_tx() {
			did_work = true;
			udp.send_to(dst, &pkt);
		}

		while let Some(frame) = engine.pop_eth_rx() {
			did_work = true;
			drv.write_frame(&frame);
		}

		let connected = engine.is_any_connected();
		if connected != was_connected {
			was_connected = connected;
			drv.set_link_status(connected);
			if connected {
				println("wghelper: handshake complete, link connected");
			} else {
				println("wghelper: link disconnected");
			}
		}

		if !did_work {
			unsafe { Sleep(10) };
		}
	}

	println("wghelper: shutting down");
	if !added_routes.is_empty() {
		remove_routes(&added_routes);
	}
	cleanup_winsock();
	0
}

#[unsafe(no_mangle)]
pub extern "C" fn mainCRTStartup() -> ! {
	let cmd_ptr = unsafe { GetCommandLineA() };
	let cmdline = if cmd_ptr.is_null() {
		""
	} else {
		unsafe { CStr::from_ptr(cmd_ptr.cast()).to_str().unwrap_or("") }
	};
	let args = split_args(cmdline);
	let code = match args.get(1).copied() {
		Some("genkey") => cmd_genkey(),
		Some("pubkey") => match args.get(2) {
			Some(k) => cmd_pubkey(k),
			None => {
				println("usage: wghelper pubkey <base64-private-key>");
				1
			}
		},
		Some("up") => match args.get(2) {
			Some(path) => cmd_up(path),
			None => {
				println("usage: wghelper up <path-to-wireguard.conf>");
				1
			}
		},
		_ => {
			println("usage:");
			println("  wghelper genkey");
			println("  wghelper pubkey <base64-private-key>");
			println("  wghelper up <path-to-wireguard.conf>");
			1
		}
	};
	unsafe { ExitProcess(code) }
}
