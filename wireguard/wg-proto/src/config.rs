// SPDX-License-Identifier: GPL-2.0-only
//! WireGuard `.conf` (INI) parser, base64 key helpers, and IPv4 CIDR matching.

use crate::error::{Result, WgError};
use alloc::{string::String, vec::Vec};
use base64ct::{Base64, Encoding};
use core::{
	net::{Ipv4Addr, SocketAddr, SocketAddrV4},
	time::Duration,
};
use zeroize::Zeroizing;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Ipv4Cidr {
	pub addr: Ipv4Addr,
	pub prefix_len: u8,
}

impl Ipv4Cidr {
	#[must_use]
	pub const fn new(addr: Ipv4Addr, prefix_len: u8) -> Self {
		Self { addr, prefix_len }
	}

	#[must_use]
	pub fn contains(self, ip: Ipv4Addr) -> bool {
		if self.prefix_len == 0 {
			return true;
		}
		if self.prefix_len > 32 {
			return false;
		}
		let mask = u32::MAX << (32 - self.prefix_len);
		(u32::from(self.addr) & mask) == (u32::from(ip) & mask)
	}

	pub fn parse(s: &str) -> Result<Self> {
		let s = s.trim();
		let (addr_str, prefix_len) = match s.split_once('/') {
			Some((a, p)) => {
				let len = p
					.trim()
					.parse::<u8>()
					.map_err(|_| WgError::InvalidAddress)?;
				if len > 32 {
					return Err(WgError::InvalidAddress);
				}
				(a.trim(), len)
			}
			None => (s, 32),
		};
		let addr = parse_ipv4(addr_str)?;
		Ok(Self { addr, prefix_len })
	}
}

#[derive(Clone)]
pub struct InterfaceConfig {
	pub private_key: Zeroizing<[u8; 32]>,
	pub addresses: Vec<Ipv4Cidr>,
	pub listen_port: Option<u16>,
	pub dns: Vec<Ipv4Addr>,
	pub peers: Vec<PeerConfig>,
}

#[derive(Clone)]
pub struct PeerConfig {
	pub public_key: [u8; 32],
	pub preshared_key: Option<Zeroizing<[u8; 32]>>,
	pub allowed_ips: Vec<Ipv4Cidr>,
	pub endpoint: Option<SocketAddr>,
	pub endpoint_host: Option<(String, u16)>,
	pub persistent_keepalive: Option<Duration>,
}

pub fn decode_key(s: &str) -> Result<[u8; 32]> {
	let mut out = [0u8; 32];
	let decoded = Base64::decode(s.trim(), &mut out).map_err(|_| WgError::InvalidKey)?;
	if decoded.len() != 32 {
		return Err(WgError::InvalidKey);
	}
	Ok(out)
}

#[must_use]
pub fn encode_key(key: &[u8; 32]) -> String {
	let mut buf = [0u8; 44];
	let s = Base64::encode(key, &mut buf).expect("32 bytes always fit in 44 base64 chars");
	String::from(s)
}

pub fn parse_ipv4(s: &str) -> Result<Ipv4Addr> {
	let mut octets = [0u8; 4];
	let mut count = 0;
	for part in s.trim().split('.') {
		if count >= 4 {
			return Err(WgError::InvalidAddress);
		}
		octets[count] = part.parse::<u8>().map_err(|_| WgError::InvalidAddress)?;
		count += 1;
	}
	if count != 4 {
		return Err(WgError::InvalidAddress);
	}
	Ok(Ipv4Addr::from(octets))
}

fn parse_endpoint(s: &str) -> Result<(Option<SocketAddr>, Option<(String, u16)>)> {
	let (host, port_str) = s.trim().rsplit_once(':').ok_or(WgError::InvalidAddress)?;
	let host = host.trim();
	if host.is_empty() {
		return Err(WgError::InvalidAddress);
	}
	let port = port_str
		.parse::<u16>()
		.map_err(|_| WgError::InvalidAddress)?;
	match parse_ipv4(host) {
		Ok(ip) => Ok((Some(SocketAddr::V4(SocketAddrV4::new(ip, port))), None)),
		Err(_) => Ok((None, Some((String::from(host), port)))),
	}
}

enum Section {
	None,
	Interface,
	Peer(PeerBuilder),
}

#[derive(Default)]
struct PeerBuilder {
	public_key: Option<[u8; 32]>,
	preshared_key: Option<Zeroizing<[u8; 32]>>,
	allowed_ips: Vec<Ipv4Cidr>,
	endpoint: Option<SocketAddr>,
	endpoint_host: Option<(String, u16)>,
	persistent_keepalive: Option<Duration>,
}

impl PeerBuilder {
	fn build(self) -> Result<PeerConfig> {
		Ok(PeerConfig {
			public_key: self.public_key.ok_or(WgError::MissingField("PublicKey"))?,
			preshared_key: self.preshared_key,
			allowed_ips: self.allowed_ips,
			endpoint: self.endpoint,
			endpoint_host: self.endpoint_host,
			persistent_keepalive: self.persistent_keepalive,
		})
	}
}

/// Parses a standard WireGuard INI configuration string.
/// Only IPv4 addresses and endpoints are supported on NT 4.0.
pub fn parse_config(text: &str) -> Result<InterfaceConfig> {
	let mut private_key: Option<Zeroizing<[u8; 32]>> = None;
	let mut addresses = Vec::new();
	let mut listen_port = None;
	let mut dns = Vec::new();
	let mut peers = Vec::new();
	let mut section = Section::None;

	for raw_line in text.lines() {
		let line = raw_line.split('#').next().unwrap_or("").trim();
		if line.is_empty() {
			continue;
		}
		if line.starts_with('[') && line.ends_with(']') {
			if let Section::Peer(builder) = core::mem::replace(&mut section, Section::None) {
				peers.push(builder.build()?);
			}
			let header = line[1..line.len() - 1].trim();
			if header.eq_ignore_ascii_case("Interface") {
				section = Section::Interface;
			} else if header.eq_ignore_ascii_case("Peer") {
				section = Section::Peer(PeerBuilder::default());
			} else {
				return Err(WgError::InvalidConfig(String::from(header)));
			}
			continue;
		}

		let (k, v) = line
			.split_once('=')
			.ok_or_else(|| WgError::InvalidConfig(String::from(line)))?;
		let key = k.trim();
		let val = v.trim();

		match &mut section {
			Section::None => {
				return Err(WgError::InvalidConfig(String::from("key outside section")));
			}
			Section::Interface => {
				if key.eq_ignore_ascii_case("PrivateKey") {
					private_key = Some(Zeroizing::new(decode_key(val)?));
				} else if key.eq_ignore_ascii_case("Address") {
					for item in val.split(',') {
						let item = item.trim();
						if !item.is_empty() {
							addresses.push(Ipv4Cidr::parse(item)?);
						}
					}
				} else if key.eq_ignore_ascii_case("ListenPort") {
					listen_port = Some(
						val.parse::<u16>()
							.map_err(|_| WgError::InvalidConfig(String::from("ListenPort")))?,
					);
				} else if key.eq_ignore_ascii_case("DNS") {
					for item in val.split(',') {
						let item = item.trim();
						if !item.is_empty() {
							dns.push(parse_ipv4(item)?);
						}
					}
				}
			}
			Section::Peer(peer) => {
				if key.eq_ignore_ascii_case("PublicKey") {
					peer.public_key = Some(decode_key(val)?);
				} else if key.eq_ignore_ascii_case("PresharedKey") {
					peer.preshared_key = Some(Zeroizing::new(decode_key(val)?));
				} else if key.eq_ignore_ascii_case("AllowedIPs") {
					for item in val.split(',') {
						let item = item.trim();
						if !item.is_empty() {
							peer.allowed_ips.push(Ipv4Cidr::parse(item)?);
						}
					}
				} else if key.eq_ignore_ascii_case("Endpoint") {
					let (ep, host) = parse_endpoint(val)?;
					peer.endpoint = ep;
					peer.endpoint_host = host;
				} else if key.eq_ignore_ascii_case("PersistentKeepalive") {
					let secs = val
						.parse::<u64>()
						.map_err(|_| WgError::InvalidConfig(String::from("PersistentKeepalive")))?;
					peer.persistent_keepalive = if secs > 0 {
						Some(Duration::from_secs(secs))
					} else {
						None
					};
				}
			}
		}
	}

	if let Section::Peer(builder) = section {
		peers.push(builder.build()?);
	}

	Ok(InterfaceConfig {
		private_key: private_key.ok_or(WgError::MissingField("PrivateKey"))?,
		addresses,
		listen_port,
		dns,
		peers,
	})
}
