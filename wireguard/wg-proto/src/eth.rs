// SPDX-License-Identifier: GPL-2.0-only
//! Minimal Ethernet <-> IPv4 framing and synthetic ARP responder for the
//! virtual NDIS 4.0 `802.3` adapter.

use alloc::vec::Vec;
use wg_ipc::{ETH_HEADER_LEN, LOCAL_MAC, PEER_MAC};

pub const ETH_TYPE_IPV4: u16 = 0x0800;
pub const ETH_TYPE_ARP: u16 = 0x0806;

const ARP_LEN: usize = 28;
const ARP_OP_REQUEST: u16 = 1;
const ARP_OP_REPLY: u16 = 2;

pub enum EthAction<'a> {
	Ipv4(&'a [u8]),
	ArpReply([u8; ETH_HEADER_LEN + ARP_LEN]),
	Ignore,
}

/// Inspects an outbound Ethernet frame from NT 4.0 `TCPIP.SYS`.
/// IPv4 frames are passed through for encryption; IPv4 ARP requests get an
/// immediate synthetic reply claiming [`PEER_MAC`].
#[must_use]
pub fn parse_eth_frame(frame: &[u8]) -> EthAction<'_> {
	if frame.len() < ETH_HEADER_LEN {
		return EthAction::Ignore;
	}
	let eth_type = u16::from_be_bytes([frame[12], frame[13]]);
	let payload = &frame[ETH_HEADER_LEN..];

	match eth_type {
		ETH_TYPE_IPV4 => {
			if payload.len() < 20 {
				EthAction::Ignore
			} else {
				EthAction::Ipv4(payload)
			}
		}
		ETH_TYPE_ARP => match parse_arp_request(payload) {
			Some((sender_mac, sender_ip, target_ip)) => {
				EthAction::ArpReply(build_arp_reply(sender_mac, sender_ip, target_ip))
			}
			None => EthAction::Ignore,
		},
		_ => EthAction::Ignore,
	}
}

fn parse_arp_request(payload: &[u8]) -> Option<([u8; 6], [u8; 4], [u8; 4])> {
	if payload.len() < ARP_LEN {
		return None;
	}
	let htype = u16::from_be_bytes([payload[0], payload[1]]);
	let ptype = u16::from_be_bytes([payload[2], payload[3]]);
	let hlen = payload[4];
	let plen = payload[5];
	let oper = u16::from_be_bytes([payload[6], payload[7]]);
	if htype != 1 || ptype != ETH_TYPE_IPV4 || hlen != 6 || plen != 4 || oper != ARP_OP_REQUEST {
		return None;
	}
	let sender_mac = [
		payload[8],
		payload[9],
		payload[10],
		payload[11],
		payload[12],
		payload[13],
	];
	let sender_ip = [payload[14], payload[15], payload[16], payload[17]];
	let target_ip = [payload[24], payload[25], payload[26], payload[27]];
	// Don't answer gratuitous ARP probes for our own IP.
	if sender_ip == target_ip {
		return None;
	}
	Some((sender_mac, sender_ip, target_ip))
}

#[must_use]
pub fn build_arp_reply(
	requester_mac: [u8; 6],
	requester_ip: [u8; 4],
	target_ip: [u8; 4],
) -> [u8; ETH_HEADER_LEN + ARP_LEN] {
	let mut out = [0u8; ETH_HEADER_LEN + ARP_LEN];
	// Ethernet header.
	out[0..6].copy_from_slice(&requester_mac);
	out[6..12].copy_from_slice(&PEER_MAC);
	out[12..14].copy_from_slice(&ETH_TYPE_ARP.to_be_bytes());
	// ARP reply payload.
	let arp = &mut out[ETH_HEADER_LEN..];
	arp[0..2].copy_from_slice(&1u16.to_be_bytes());
	arp[2..4].copy_from_slice(&ETH_TYPE_IPV4.to_be_bytes());
	arp[4] = 6;
	arp[5] = 4;
	arp[6..8].copy_from_slice(&ARP_OP_REPLY.to_be_bytes());
	arp[8..14].copy_from_slice(&PEER_MAC);
	arp[14..18].copy_from_slice(&target_ip);
	arp[18..24].copy_from_slice(&requester_mac);
	arp[24..28].copy_from_slice(&requester_ip);
	out
}

/// Wraps a decrypted IPv4 packet in an Ethernet header for `TCPIP.SYS`.
#[must_use]
pub fn wrap_ipv4(packet: &[u8]) -> Vec<u8> {
	let mut out = Vec::with_capacity(ETH_HEADER_LEN + packet.len());
	out.extend_from_slice(&LOCAL_MAC);
	out.extend_from_slice(&PEER_MAC);
	out.extend_from_slice(&ETH_TYPE_IPV4.to_be_bytes());
	out.extend_from_slice(packet);
	out
}
