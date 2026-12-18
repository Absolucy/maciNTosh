// SPDX-License-Identifier: GPL-2.0-only
//! Non-blocking IPv4 UDP socket wrapper over Winsock 2.0 (`WS2_32.LIB`).

use alloc::vec::Vec;
use core::{
	mem::size_of,
	net::{Ipv4Addr, SocketAddr, SocketAddrV4},
};

pub type Socket = usize;
pub const INVALID_SOCKET: Socket = !0usize;
const SOCKET_ERROR: i32 = -1;
const AF_INET: u16 = 2;
const SOCK_DGRAM: i32 = 2;
const IPPROTO_UDP: i32 = 17;
const FIONBIO: i32 = -2147195266; // 0x8004_667E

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
	fn WSACleanup() -> i32;
	fn gethostbyname(name: *const u8) -> *mut HostEnt;
	fn socket(af: i32, sock_type: i32, protocol: i32) -> Socket;
	fn bind(s: Socket, name: *const SockAddrIn, namelen: i32) -> i32;
	fn ioctlsocket(s: Socket, cmd: i32, argp: *mut u32) -> i32;
	fn sendto(
		s: Socket,
		buf: *const u8,
		len: i32,
		flags: i32,
		to: *const SockAddrIn,
		tolen: i32,
	) -> i32;
	fn recvfrom(
		s: Socket,
		buf: *mut u8,
		len: i32,
		flags: i32,
		from: *mut SockAddrIn,
		fromlen: *mut i32,
	) -> i32;
	fn closesocket(s: Socket) -> i32;
}

pub fn init_winsock() -> bool {
	let mut wsa = [0u8; 512];
	unsafe { WSAStartup(0x0202, wsa.as_mut_ptr()) == 0 }
}

pub fn cleanup_winsock() {
	unsafe {
		WSACleanup();
	}
}

/// Resolves an IPv4 hostname via Winsock 2.0 `gethostbyname`.
pub fn resolve_ipv4(host: &str) -> Option<Ipv4Addr> {
	let mut cname = Vec::with_capacity(host.len() + 1);
	cname.extend_from_slice(host.as_bytes());
	cname.push(0);
	unsafe {
		let he = gethostbyname(cname.as_ptr());
		if he.is_null() || (*he).h_length != 4 || (*he).h_addr_list.is_null() {
			return None;
		}
		let first = *(*he).h_addr_list;
		if first.is_null() {
			return None;
		}
		let b = core::slice::from_raw_parts(first, 4);
		Some(Ipv4Addr::new(b[0], b[1], b[2], b[3]))
	}
}

pub struct UdpSocket {
	sock: Socket,
}

impl UdpSocket {
	pub fn bind_v4(port: u16) -> Option<Self> {
		let s = unsafe { socket(AF_INET as i32, SOCK_DGRAM, IPPROTO_UDP) };
		if s == INVALID_SOCKET {
			return None;
		}
		let addr = SockAddrIn {
			sin_family: AF_INET,
			sin_port: port.to_be(),
			sin_addr: 0, // INADDR_ANY
			sin_zero: [0u8; 8],
		};
		if unsafe { bind(s, &addr, size_of::<SockAddrIn>() as i32) } == SOCKET_ERROR {
			unsafe { closesocket(s) };
			return None;
		}
		let mut nonblocking = 1u32;
		if unsafe { ioctlsocket(s, FIONBIO, &mut nonblocking) } == SOCKET_ERROR {
			unsafe { closesocket(s) };
			return None;
		}
		Some(Self { sock: s })
	}

	pub fn send_to(&self, dst: SocketAddr, data: &[u8]) -> bool {
		let SocketAddr::V4(v4) = dst else {
			return false;
		};
		let addr = SockAddrIn {
			sin_family: AF_INET,
			sin_port: v4.port().to_be(),
			sin_addr: u32::from_ne_bytes(v4.ip().octets()),
			sin_zero: [0u8; 8],
		};
		let sent = unsafe {
			sendto(
				self.sock,
				data.as_ptr(),
				data.len() as i32,
				0,
				&addr,
				size_of::<SockAddrIn>() as i32,
			)
		};
		sent >= 0
	}

	pub fn recv_from(&self, buf: &mut [u8]) -> Option<(usize, SocketAddr)> {
		let mut from = SockAddrIn {
			sin_family: 0,
			sin_port: 0,
			sin_addr: 0,
			sin_zero: [0u8; 8],
		};
		let mut from_len = size_of::<SockAddrIn>() as i32;
		let n = unsafe {
			recvfrom(
				self.sock,
				buf.as_mut_ptr(),
				buf.len() as i32,
				0,
				&mut from,
				&mut from_len,
			)
		};
		if n <= 0 {
			return None;
		}
		let ip = Ipv4Addr::from(from.sin_addr.to_ne_bytes());
		let port = u16::from_be(from.sin_port);
		Some((n as usize, SocketAddr::V4(SocketAddrV4::new(ip, port))))
	}
}

impl Drop for UdpSocket {
	fn drop(&mut self) {
		unsafe {
			closesocket(self.sock);
		}
	}
}
