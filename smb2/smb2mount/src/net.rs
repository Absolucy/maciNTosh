// SPDX-License-Identifier: GPL-2.0-only
//! Winsock2 TCP transport for `smb2-proto` on Windows NT 4.0.

use crate::config::ShareConfig;
use alloc::{format, string::String, vec::Vec};
use core::{
	ffi::c_void,
	mem::size_of,
	ptr,
	sync::atomic::{AtomicU32, Ordering},
};
use smb2_proto::{ClientConfig, Result as SmbResult, SmbError, Transport};
use windows_sys::Win32::{
	Foundation::FILETIME,
	System::{
		SystemInformation::{GetSystemTimeAsFileTime, GetTickCount},
		Threading::{GetCurrentProcessId, GetCurrentThreadId},
	},
};

type Socket = usize;
const INVALID_SOCKET: Socket = !0usize;
const SOCKET_ERROR: i32 = -1;
const AF_INET: u16 = 2;
const SOCK_STREAM: i32 = 1;
const IPPROTO_TCP: i32 = 6;
const SOL_SOCKET: i32 = 0xFFFF;
const SO_SNDTIMEO: i32 = 0x1005;
const SO_RCVTIMEO: i32 = 0x1006;
const TCP_NODELAY: i32 = 0x0001;
const INADDR_NONE: u32 = 0xFFFF_FFFF;

#[repr(C)]
struct SockAddrIn {
	sin_family: u16,
	sin_port: u16,
	sin_addr: u32,
	sin_zero: [u8; 8],
}

#[repr(C)]
struct HostEnt {
	h_name: *mut u8,
	h_aliases: *mut *mut u8,
	h_addrtype: i16,
	h_length: i16,
	h_addr_list: *mut *mut u8,
}

unsafe extern "system" {
	fn WSAStartup(version_requested: u16, wsa_data: *mut u8) -> i32;
	fn socket(af: i32, sock_type: i32, protocol: i32) -> Socket;
	fn connect(s: Socket, name: *const SockAddrIn, namelen: i32) -> i32;
	fn send(s: Socket, buf: *const u8, len: i32, flags: i32) -> i32;
	fn recv(s: Socket, buf: *mut u8, len: i32, flags: i32) -> i32;
	fn closesocket(s: Socket) -> i32;
	fn setsockopt(s: Socket, level: i32, optname: i32, optval: *const u8, optlen: i32) -> i32;
	fn htons(hostshort: u16) -> u16;
	fn inet_addr(cp: *const u8) -> u32;
	fn gethostbyname(name: *const u8) -> *mut HostEnt;
}

static ENTROPY_COUNTER: AtomicU32 = AtomicU32::new(1);

pub fn init_winsock() -> bool {
	// WSADATA is 400 bytes on 32-bit Windows and 408 bytes on 64-bit Windows.
	let mut data = [0u8; 512];
	unsafe { WSAStartup(0x0202, data.as_mut_ptr()) == 0 }
}

/// Blocking TCP stream over NT 4.0 Winsock2.
pub struct WinsockTransport {
	sock: Socket,
}

impl WinsockTransport {
	pub fn connect(host: &str, port: u16) -> Result<Self, String> {
		let mut c_host = Vec::with_capacity(host.len() + 1);
		c_host.extend_from_slice(host.as_bytes());
		c_host.push(0);

		let ipv4 =
			resolve_ipv4(&c_host).ok_or_else(|| format!("could not resolve host '{host}'"))?;

		let sock = unsafe { socket(AF_INET as i32, SOCK_STREAM, IPPROTO_TCP) };
		if sock == INVALID_SOCKET {
			return Err(String::from("socket() failed"));
		}

		let nodelay: i32 = 1;
		let timeout_ms: u32 = 15_000;
		unsafe {
			setsockopt(
				sock,
				IPPROTO_TCP,
				TCP_NODELAY,
				(&nodelay as *const i32).cast(),
				size_of::<i32>() as i32,
			);
			setsockopt(
				sock,
				SOL_SOCKET,
				SO_RCVTIMEO,
				(&timeout_ms as *const u32).cast(),
				size_of::<u32>() as i32,
			);
			setsockopt(
				sock,
				SOL_SOCKET,
				SO_SNDTIMEO,
				(&timeout_ms as *const u32).cast(),
				size_of::<u32>() as i32,
			);
		}

		let addr = SockAddrIn {
			sin_family: AF_INET,
			sin_port: unsafe { htons(port) },
			sin_addr: ipv4,
			sin_zero: [0; 8],
		};

		let rc = unsafe { connect(sock, &addr, size_of::<SockAddrIn>() as i32) };
		if rc == SOCKET_ERROR {
			unsafe {
				closesocket(sock);
			}
			return Err(format!("could not connect to {host}:{port}"));
		}
		Ok(Self { sock })
	}
}

impl Drop for WinsockTransport {
	fn drop(&mut self) {
		if self.sock != INVALID_SOCKET {
			unsafe {
				closesocket(self.sock);
			}
		}
	}
}

impl Transport for WinsockTransport {
	fn write_all(&mut self, mut buf: &[u8]) -> SmbResult<()> {
		while !buf.is_empty() {
			let n = unsafe { send(self.sock, buf.as_ptr(), buf.len() as i32, 0) };
			if n <= 0 {
				return Err(SmbError::Transport("winsock send failed"));
			}
			buf = &buf[n as usize..];
		}
		Ok(())
	}

	fn read_exact(&mut self, mut buf: &mut [u8]) -> SmbResult<()> {
		while !buf.is_empty() {
			let n = unsafe { recv(self.sock, buf.as_mut_ptr(), buf.len() as i32, 0) };
			if n <= 0 {
				return Err(SmbError::Transport("winsock recv failed"));
			}
			buf = &mut buf[n as usize..];
		}
		Ok(())
	}
}

fn resolve_ipv4(c_host: &[u8]) -> Option<u32> {
	unsafe {
		let addr = inet_addr(c_host.as_ptr());
		if addr != INADDR_NONE {
			return Some(addr);
		}
		let he = gethostbyname(c_host.as_ptr());
		if he.is_null() {
			return None;
		}
		let list = (*he).h_addr_list;
		if list.is_null() || (*list).is_null() {
			return None;
		}
		let first = (*list) as *const c_void as *const u32;
		Some(ptr::read_unaligned(first))
	}
}

fn fill_entropy(out: &mut [u8]) {
	let mut ft = FILETIME {
		dwLowDateTime: 0,
		dwHighDateTime: 0,
	};
	unsafe {
		GetSystemTimeAsFileTime(&mut ft);
	}
	let mut state: u64 = ((ft.dwHighDateTime as u64) << 32)
		| (ft.dwLowDateTime as u64)
			^ ((unsafe { GetTickCount() } as u64) << 17)
			^ ((unsafe { GetCurrentProcessId() } as u64) << 33)
			^ (unsafe { GetCurrentThreadId() } as u64)
			^ ((ENTROPY_COUNTER.fetch_add(1, Ordering::Relaxed) as u64)
				.wrapping_mul(0x9E37_79B9_7F4A_7C15));
	for chunk in out.chunks_mut(8) {
		state = state.wrapping_add(0x9E37_79B9_7F4A_7C15);
		let mut z = state;
		z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
		z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
		z ^= z >> 31;
		let bytes = z.to_le_bytes();
		chunk.copy_from_slice(&bytes[..chunk.len()]);
	}
}

#[must_use]
pub fn make_client_config(cfg: &ShareConfig) -> ClientConfig {
	let mut client_guid = [0u8; 16];
	let mut preauth_salt = [0u8; 32];
	let mut client_challenge = [0u8; 8];
	let mut random_session_key = [0u8; 16];
	fill_entropy(&mut client_guid);
	fill_entropy(&mut preauth_salt);
	fill_entropy(&mut client_challenge);
	fill_entropy(&mut random_session_key);

	let mut ft = FILETIME {
		dwLowDateTime: 0,
		dwHighDateTime: 0,
	};
	unsafe {
		GetSystemTimeAsFileTime(&mut ft);
	}
	let fallback_filetime = ((ft.dwHighDateTime as u64) << 32) | (ft.dwLowDateTime as u64);

	ClientConfig {
		server: cfg.server.clone(),
		share: cfg.share.clone(),
		username: cfg.username.clone(),
		password: cfg.password.clone(),
		domain: cfg.domain.clone(),
		workstation: String::from("NT4PPC"),
		client_guid,
		preauth_salt,
		client_challenge,
		random_session_key,
		fallback_filetime,
	}
}
