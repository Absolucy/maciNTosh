// SPDX-License-Identifier: GPL-2.0-only
//! Sans-I/O WireGuard engine wrapping `sanstun`.
//!
//! Handles cryptokey routing (`AllowedIPs`), Ethernet/ARP bridging, peer
//! endpoint roaming (only updated after authenticated acceptance), handshake
//! retries, keepalives, and IPv4 length validation.

use alloc::{collections::VecDeque, format, string::String, vec, vec::Vec};
use core::{
	net::{Ipv4Addr, SocketAddr},
	num::NonZeroUsize,
};

use sanstun::{
	Committed,
	Event,
	Interface,
	PresharedKey,
	PublicKey,
	Received,
	ReceivedMessage,
	StaticSecret,
	Timestamp,
	Tunnel,
	TunnelConfig,
	TunnelId,
};
use zeroize::Zeroizing;

use crate::{
	config::{InterfaceConfig, Ipv4Cidr, PeerConfig},
	error::{Result, WgError},
	eth::{EthAction, parse_eth_frame, wrap_ipv4},
};

const DATA_OVERHEAD: usize = 32;
const MAX_QUEUED_TX: usize = 64;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PeerStats {
	pub public_key: [u8; 32],
	pub endpoint: Option<SocketAddr>,
	pub connected: bool,
	pub tx_bytes: u64,
	pub rx_bytes: u64,
}

struct PeerState {
	public_key: PublicKey,
	preshared_key: Option<Zeroizing<[u8; 32]>>,
	persistent_keepalive: Option<core::time::Duration>,
	allowed_ips: Vec<Ipv4Cidr>,
	endpoint: Option<SocketAddr>,
	tunnel: Tunnel,
	connected: bool,
	tx_bytes: u64,
	rx_bytes: u64,
	pending_ipv4: VecDeque<Vec<u8>>,
}

impl PeerState {
	fn tunnel_config(&self) -> TunnelConfig {
		let mut cfg = TunnelConfig::default();
		if let Some(psk) = &self.preshared_key {
			cfg = cfg.with_preshared_key(PresharedKey::from(psk.clone()));
		}
		if let Some(keepalive) = self.persistent_keepalive {
			cfg = cfg.with_persistent_keepalive(keepalive);
		}
		cfg
	}

	fn allows_ip(&self, ip: Ipv4Addr) -> bool {
		self.allowed_ips.iter().any(|cidr| cidr.contains(ip))
	}

	fn best_prefix_match(&self, ip: Ipv4Addr) -> Option<u8> {
		self.allowed_ips
			.iter()
			.filter(|cidr| cidr.contains(ip))
			.map(|cidr| cidr.prefix_len)
			.max()
	}

	fn queue_ipv4(&mut self, packet: Vec<u8>) {
		if self.pending_ipv4.len() >= MAX_QUEUED_TX {
			self.pending_ipv4.pop_front();
		}
		self.pending_ipv4.push_back(packet);
	}
}

pub struct WgEngine {
	interface: Interface,
	peers: Vec<PeerState>,
	udp_tx: VecDeque<(SocketAddr, Vec<u8>)>,
	eth_rx: VecDeque<Vec<u8>>,
}

impl WgEngine {
	/// Builds a new engine from parsed config. `rng_seed` must come from a CSPRNG
	/// (never reuse across restarts) and `now` must be current Unix time.
	pub fn new(
		config: InterfaceConfig,
		rng_seed: Zeroizing<[u8; 32]>,
		now: Timestamp,
	) -> Result<Self> {
		let mut interface = Interface::new(rng_seed, now)
			.with_static_private(StaticSecret::from(config.private_key));
		let mut peers = Vec::with_capacity(config.peers.len());
		for peer_cfg in config.peers {
			peers.push(make_peer_state(&mut interface, peer_cfg, now)?);
		}
		Ok(Self {
			interface,
			peers,
			udp_tx: VecDeque::new(),
			eth_rx: VecDeque::new(),
		})
	}

	/// Initiates handshakes for every configured peer with a known endpoint.
	pub fn initiate_all(&mut self, now: Timestamp) {
		for peer in &mut self.peers {
			if let (Some(endpoint), Some(datagram)) =
				(peer.endpoint, peer.tunnel.initiate_handshake(now))
			{
				self.udp_tx.push_back((endpoint, datagram.to_vec()));
			}
		}
	}

	/// Handles an outbound Ethernet frame from NT 4.0 `TCPIP.SYS`.
	pub fn handle_eth_frame(&mut self, frame: &[u8], now: Timestamp) {
		match parse_eth_frame(frame) {
			EthAction::Ipv4(pkt) => self.handle_ipv4_tx(pkt, now),
			EthAction::ArpReply(reply) => {
				self.eth_rx.push_back(reply.to_vec());
			}
			EthAction::Ignore => {}
		}
	}

	/// Routes and encrypts an outbound IPv4 packet via longest-prefix `AllowedIPs`.
	pub fn handle_ipv4_tx(&mut self, packet: &[u8], now: Timestamp) {
		let Some(dst_ip) = ipv4_dst(packet) else {
			return;
		};
		let Some(idx) = self.route_peer(dst_ip) else {
			return;
		};
		self.send_ipv4_to_peer(idx, packet, now);
	}

	fn send_ipv4_to_peer(&mut self, idx: usize, packet: &[u8], now: Timestamp) {
		let peer = &mut self.peers[idx];
		let Some(endpoint) = peer.endpoint else {
			return;
		};

		let padded_len = (packet.len() + 15) & !15;
		let mut buf = vec![0u8; DATA_OVERHEAD + padded_len];

		let pending = match peer.tunnel.begin_encapsulate(now) {
			Ok(enc) => match enc.finish(NonZeroUsize::MIN) {
				Ok(p) => p,
				Err(_) => {
					peer.queue_ipv4(packet.to_vec());
					self.drain_peer_events(idx, now);
					return;
				}
			},
			Err(_) => {
				peer.queue_ipv4(packet.to_vec());
				if let Some(init) = peer.tunnel.initiate_handshake(now) {
					self.udp_tx.push_back((endpoint, init.to_vec()));
				}
				return;
			}
		};

		let encrypted_len = pending
			.encrypt([(packet, buf.as_mut_slice())])
			.next()
			.and_then(|res| res.ok())
			.map(|data| data.len());
		if let Some(len) = encrypted_len {
			buf.truncate(len);
			peer.tx_bytes += packet.len() as u64;
			self.udp_tx.push_back((endpoint, buf));
		}
		self.drain_peer_events(idx, now);
	}

	/// Processes an incoming UDP datagram from `src`.
	///
	/// Errors must only be logged locally and never sent back to peers.
	pub fn handle_udp_rx(&mut self, src: SocketAddr, datagram: &[u8], now: Timestamp) -> Result<()> {
		let received = self
			.interface
			.receive(src, datagram, now)
			.map_err(|e| WgError::Protocol(format!("receive: {e:?}")))?;

		match received {
			Received::SendCookieReply(reply) => {
				self.udp_tx.push_back((src, reply.to_vec()));
			}
			Received::Message(ReceivedMessage::HandshakeInitiation(msg)) => {
				let pk = msg.peer_static_public();
				let Some(idx) = self.find_peer_by_pubkey(pk) else {
					return Err(WgError::Protocol(format!("unknown peer {pk:?}")));
				};
				let resp = self.peers[idx]
					.tunnel
					.handle_handshake_initiation(msg, now)
					.map_err(|e| WgError::Protocol(format!("init: {e:?}")))?;
				// Only update endpoint after handshake initiation is accepted.
				self.peers[idx].endpoint = Some(src);
				self.udp_tx.push_back((src, resp.to_vec()));
				self.drain_peer_events(idx, now);
			}
			Received::Message(ReceivedMessage::HandshakeResponse(msg)) => {
				let Some(idx) = self.find_peer_by_tunnel_id(msg.tunnel_id()) else {
					return Err(WgError::Protocol(String::from("unknown tunnel for response")));
				};
				let keepalive = self.peers[idx]
					.tunnel
					.handle_handshake_response(msg, now)
					.map_err(|e| WgError::Protocol(format!("resp: {e:?}")))?;
				self.peers[idx].endpoint = Some(src);
				self.peers[idx].connected = true;
				self.udp_tx.push_back((src, keepalive.to_vec()));
				self.drain_peer_events(idx, now);
				self.flush_pending_tx(idx, now);
			}
			Received::Message(ReceivedMessage::CookieReply(msg)) => {
				let Some(idx) = self.find_peer_by_tunnel_id(msg.tunnel_id()) else {
					return Ok(());
				};
				let _ = self.peers[idx].tunnel.handle_cookie_reply(msg, now);
			}
			Received::Message(ReceivedMessage::TransportData(msg)) => {
				let Some(idx) = self.find_peer_by_tunnel_id(msg.tunnel_id()) else {
					return Ok(());
				};
				let begin = self.peers[idx]
					.tunnel
					.begin_decapsulate(msg, now)
					.map_err(|e| WgError::Protocol(format!("begin_decap: {e:?}")))?;
				let out_buf = vec![0u8; datagram.len()];
				let decrypted = begin.finish().decrypt([(datagram, out_buf)]);
				let committed = self.peers[idx]
					.tunnel
					.commit_decapsulate(decrypted, now)
					.map_err(|e| WgError::Protocol(format!("commit_decap: {e:?}")))?;

				let mut accepted = false;
				for item in committed {
					match item {
						Ok(Committed::Keepalive) => {
							accepted = true;
						}
						Ok(Committed::Data { buffer, len }) => {
							accepted = true;
							let Some(ipv4) = validate_ipv4(&buffer[..len]) else {
								continue;
							};
							let Some(src_ip) = ipv4_src(ipv4) else {
								continue;
							};
							// Cryptokey routing: drop packets whose source IP is not allowed for this peer.
							if !self.peers[idx].allows_ip(src_ip) {
								continue;
							}
							self.peers[idx].rx_bytes += ipv4.len() as u64;
							self.eth_rx.push_back(wrap_ipv4(ipv4));
						}
						Err(_) => {}
					}
				}
				if accepted {
					self.peers[idx].endpoint = Some(src);
					self.peers[idx].connected = true;
					self.drain_peer_events(idx, now);
					self.flush_pending_tx(idx, now);
				}
			}
		}
		Ok(())
	}

	/// Advances protocol timers for all peers.
	pub fn handle_timeout(&mut self, now: Timestamp) {
		for idx in 0..self.peers.len() {
			self.peers[idx].tunnel.handle_timeout(now);
			self.drain_peer_events(idx, now);
		}
	}

	/// Returns the earliest deadline across all peers, if any.
	#[must_use]
	pub fn poll_timeout(&self) -> Option<Timestamp> {
		self.peers
			.iter()
			.filter_map(|p| p.tunnel.poll_timeout())
			.min()
	}

	pub fn pop_udp_tx(&mut self) -> Option<(SocketAddr, Vec<u8>)> {
		self.udp_tx.pop_front()
	}

	pub fn pop_eth_rx(&mut self) -> Option<Vec<u8>> {
		self.eth_rx.pop_front()
	}

	#[must_use]
	pub fn is_any_connected(&self) -> bool {
		self.peers.iter().any(|p| p.connected)
	}

	#[must_use]
	pub fn peer_stats(&self) -> Vec<PeerStats> {
		self.peers
			.iter()
			.map(|p| PeerStats {
				public_key: p.public_key.to_bytes(),
				endpoint: p.endpoint,
				connected: p.connected,
				tx_bytes: p.tx_bytes,
				rx_bytes: p.rx_bytes,
			})
			.collect()
	}

	fn drain_peer_events(&mut self, idx: usize, now: Timestamp) {
		loop {
			let event = self.peers[idx].tunnel.poll_event();
			match event {
				Some(Event::SendHandshakeInitiation(d)) | Some(Event::SendKeepalive(d)) => {
					if let Some(ep) = self.peers[idx].endpoint {
						self.udp_tx.push_back((ep, d.to_vec()));
					}
				}
				Some(Event::Established { .. }) => {
					self.peers[idx].connected = true;
				}
				Some(Event::ConnectionExpired) => {
					self.peers[idx].connected = false;
					let pk = self.peers[idx].public_key;
					let cfg = self.peers[idx].tunnel_config();
					if let Ok(new_tunnel) = self.interface.new_tunnel(pk, cfg, now) {
						self.peers[idx].tunnel = new_tunnel;
					}
				}
				None => break,
			}
		}
	}

	fn flush_pending_tx(&mut self, idx: usize, now: Timestamp) {
		while let Some(pkt) = self.peers[idx].pending_ipv4.pop_front() {
			self.send_ipv4_to_peer(idx, &pkt, now);
		}
	}

	fn route_peer(&self, dst_ip: Ipv4Addr) -> Option<usize> {
		self.peers
			.iter()
			.enumerate()
			.filter_map(|(i, p)| p.best_prefix_match(dst_ip).map(|len| (len, i)))
			.max_by_key(|(len, _)| *len)
			.map(|(_, i)| i)
	}

	fn find_peer_by_pubkey(&self, pk: PublicKey) -> Option<usize> {
		self.peers.iter().position(|p| p.public_key == pk)
	}

	fn find_peer_by_tunnel_id(&self, id: TunnelId) -> Option<usize> {
		self.peers.iter().position(|p| p.tunnel.id() == id)
	}
}

fn make_peer_state(
	interface: &mut Interface,
	cfg: PeerConfig,
	now: Timestamp,
) -> Result<PeerState> {
	let public_key = PublicKey::from(cfg.public_key);
	let mut tunnel_cfg = TunnelConfig::default();
	if let Some(psk) = &cfg.preshared_key {
		tunnel_cfg = tunnel_cfg.with_preshared_key(PresharedKey::from(psk.clone()));
	}
	if let Some(keepalive) = cfg.persistent_keepalive {
		tunnel_cfg = tunnel_cfg.with_persistent_keepalive(keepalive);
	}
	let tunnel = interface
		.new_tunnel(public_key, tunnel_cfg, now)
		.map_err(|e| WgError::Protocol(format!("{e:?}")))?;
	Ok(PeerState {
		public_key,
		preshared_key: cfg.preshared_key,
		persistent_keepalive: cfg.persistent_keepalive,
		allowed_ips: cfg.allowed_ips,
		endpoint: cfg.endpoint,
		tunnel,
		connected: false,
		tx_bytes: 0,
		rx_bytes: 0,
		pending_ipv4: VecDeque::new(),
	})
}

fn validate_ipv4(buf: &[u8]) -> Option<&[u8]> {
	if buf.len() < 20 {
		return None;
	}
	if buf[0] >> 4 != 4 {
		return None;
	}
	let ihl = ((buf[0] & 0x0f) as usize) * 4;
	let total_len = u16::from_be_bytes([buf[2], buf[3]]) as usize;
	if ihl < 20 || total_len < ihl || total_len > buf.len() {
		return None;
	}
	Some(&buf[..total_len])
}

fn ipv4_src(pkt: &[u8]) -> Option<Ipv4Addr> {
	if pkt.len() < 20 || pkt[0] >> 4 != 4 {
		return None;
	}
	Some(Ipv4Addr::new(pkt[12], pkt[13], pkt[14], pkt[15]))
}

fn ipv4_dst(pkt: &[u8]) -> Option<Ipv4Addr> {
	if pkt.len() < 20 || pkt[0] >> 4 != 4 {
		return None;
	}
	Some(Ipv4Addr::new(pkt[16], pkt[17], pkt[18], pkt[19]))
}
