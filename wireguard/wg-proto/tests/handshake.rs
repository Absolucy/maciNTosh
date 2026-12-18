// SPDX-License-Identifier: GPL-2.0-only
//! Host tests for `wg-proto`: config parsing, ARP framing, cryptokey routing,
//! and a live loopback UDP WireGuard handshake + encrypted IPv4 exchange.

use std::{
	net::{Ipv4Addr, SocketAddr, UdpSocket},
	time::Duration,
};
use wg_ipc::{ETH_HEADER_LEN, LOCAL_MAC, PEER_MAC};
use wg_proto::{
	ETH_TYPE_ARP, ETH_TYPE_IPV4, EthAction, PublicKey, StaticSecret, Timestamp, WgEngine,
	encode_key, parse_config, parse_eth_frame,
};
use zeroize::Zeroizing;

fn make_ipv4(src: Ipv4Addr, dst: Ipv4Addr, payload: &[u8]) -> Vec<u8> {
	let total = 20 + payload.len();
	let mut pkt = vec![0u8; total];
	pkt[0] = 0x45; // IPv4, IHL=5
	pkt[2..4].copy_from_slice(&(total as u16).to_be_bytes());
	pkt[8] = 64; // TTL
	pkt[9] = 17; // UDP
	pkt[12..16].copy_from_slice(&src.octets());
	pkt[16..20].copy_from_slice(&dst.octets());
	pkt[20..].copy_from_slice(payload);
	pkt
}

fn wrap_outbound_eth(ipv4: &[u8]) -> Vec<u8> {
	let mut frame = Vec::with_capacity(ETH_HEADER_LEN + ipv4.len());
	frame.extend_from_slice(&PEER_MAC);
	frame.extend_from_slice(&LOCAL_MAC);
	frame.extend_from_slice(&ETH_TYPE_IPV4.to_be_bytes());
	frame.extend_from_slice(ipv4);
	frame
}

fn make_arp_request(sender_ip: [u8; 4], target_ip: [u8; 4]) -> Vec<u8> {
	let mut frame = vec![0u8; ETH_HEADER_LEN + 28];
	frame[0..6].copy_from_slice(&[0xff; 6]);
	frame[6..12].copy_from_slice(&LOCAL_MAC);
	frame[12..14].copy_from_slice(&ETH_TYPE_ARP.to_be_bytes());
	let arp = &mut frame[ETH_HEADER_LEN..];
	arp[0..2].copy_from_slice(&1u16.to_be_bytes());
	arp[2..4].copy_from_slice(&ETH_TYPE_IPV4.to_be_bytes());
	arp[4] = 6;
	arp[5] = 4;
	arp[6..8].copy_from_slice(&1u16.to_be_bytes());
	arp[8..14].copy_from_slice(&LOCAL_MAC);
	arp[14..18].copy_from_slice(&sender_ip);
	arp[24..28].copy_from_slice(&target_ip);
	frame
}

#[test]
fn parse_standard_conf() {
	let priv_key = [7u8; 32];
	let peer_pub = [9u8; 32];
	let psk = [3u8; 32];
	let conf = format!(
		"# comment\n[Interface]\nPrivateKey = {}\nAddress = 10.77.0.2/24\nListenPort = 51820\nDNS \
		 = 10.77.0.1\n\n[Peer]\nPublicKey = {}\nPresharedKey = {}\nAllowedIPs = 10.77.0.1/32, \
		 192.168.50.0/24\nEndpoint = 203.0.113.10:51820\nPersistentKeepalive = 25\n",
		encode_key(&priv_key),
		encode_key(&peer_pub),
		encode_key(&psk),
	);
	let parsed = parse_config(&conf).expect("config should parse");
	assert_eq!(*parsed.private_key, priv_key);
	assert_eq!(parsed.listen_port, Some(51820));
	assert_eq!(parsed.addresses.len(), 1);
	assert_eq!(parsed.dns, vec![Ipv4Addr::new(10, 77, 0, 1)]);
	assert_eq!(parsed.peers.len(), 1);
	let peer = &parsed.peers[0];
	assert_eq!(peer.public_key, peer_pub);
	assert_eq!(peer.allowed_ips.len(), 2);
	assert_eq!(
		peer.endpoint,
		Some("203.0.113.10:51820".parse::<SocketAddr>().unwrap())
	);
	assert_eq!(peer.persistent_keepalive, Some(Duration::from_secs(25)));
	assert_eq!(peer.endpoint_host, None);

	let domain_conf = format!(
		"[Interface]\nPrivateKey = {}\n[Peer]\nPublicKey = {}\nEndpoint = wg.example.com:51820\n",
		encode_key(&priv_key),
		encode_key(&peer_pub),
	);
	let parsed_domain = parse_config(&domain_conf).expect("domain endpoint should parse");
	assert_eq!(parsed_domain.peers[0].endpoint, None);
	assert_eq!(
		parsed_domain.peers[0].endpoint_host,
		Some((String::from("wg.example.com"), 51820))
	);
}

#[test]
fn arp_request_gets_synthetic_reply_and_gratuitous_is_ignored() {
	let req = make_arp_request([10, 77, 0, 2], [10, 77, 0, 1]);
	match parse_eth_frame(&req) {
		EthAction::ArpReply(reply) => {
			assert_eq!(&reply[0..6], &LOCAL_MAC);
			assert_eq!(&reply[6..12], &PEER_MAC);
			assert_eq!(
				&reply[ETH_HEADER_LEN + 6..ETH_HEADER_LEN + 8],
				&2u16.to_be_bytes()
			);
			assert_eq!(&reply[ETH_HEADER_LEN + 8..ETH_HEADER_LEN + 14], &PEER_MAC);
			assert_eq!(&reply[ETH_HEADER_LEN + 14..ETH_HEADER_LEN + 18], &[
				10, 77, 0, 1
			]);
		}
		_ => panic!("expected synthetic ARP reply"),
	}

	let gratuitous = make_arp_request([10, 77, 0, 2], [10, 77, 0, 2]);
	assert!(matches!(parse_eth_frame(&gratuitous), EthAction::Ignore));
}

#[test]
fn loopback_udp_handshake_data_and_cryptokey_filter() {
	let now = Timestamp::from_second(1_700_000_000).unwrap();

	let alice_priv = [11u8; 32];
	let bob_priv = [22u8; 32];
	let psk = [33u8; 32];

	let alice_pub = PublicKey::from(&StaticSecret::from(Zeroizing::new(alice_priv))).to_bytes();
	let bob_pub = PublicKey::from(&StaticSecret::from(Zeroizing::new(bob_priv))).to_bytes();

	let alice_sock = UdpSocket::bind("127.0.0.1:0").unwrap();
	let bob_sock = UdpSocket::bind("127.0.0.1:0").unwrap();
	alice_sock.set_nonblocking(true).unwrap();
	bob_sock.set_nonblocking(true).unwrap();
	let alice_addr = alice_sock.local_addr().unwrap();
	let bob_addr = bob_sock.local_addr().unwrap();

	let alice_conf = parse_config(&format!(
		"[Interface]\nPrivateKey = {}\nAddress = 10.77.0.2/24\n[Peer]\nPublicKey = \
		 {}\nPresharedKey = {}\nAllowedIPs = 10.77.0.1/32\nEndpoint = {bob_addr}\n",
		encode_key(&alice_priv),
		encode_key(&bob_pub),
		encode_key(&psk),
	))
	.unwrap();

	let bob_conf = parse_config(&format!(
		"[Interface]\nPrivateKey = {}\nAddress = 10.77.0.1/24\n[Peer]\nPublicKey = \
		 {}\nPresharedKey = {}\nAllowedIPs = 10.77.0.2/32\nEndpoint = {alice_addr}\n",
		encode_key(&bob_priv),
		encode_key(&alice_pub),
		encode_key(&psk),
	))
	.unwrap();

	let mut alice = WgEngine::new(alice_conf, Zeroizing::new([0xa1; 32]), now).unwrap();
	let mut bob = WgEngine::new(bob_conf, Zeroizing::new([0xb2; 32]), now).unwrap();

	// Kick off handshake and pump both sides until connected.
	alice.initiate_all(now);
	let mut rx_buf = [0u8; 2048];
	for _ in 0..8 {
		while let Some((dst, pkt)) = alice.pop_udp_tx() {
			alice_sock.send_to(&pkt, dst).unwrap();
		}
		while let Some((dst, pkt)) = bob.pop_udp_tx() {
			bob_sock.send_to(&pkt, dst).unwrap();
		}
		std::thread::sleep(Duration::from_millis(2));
		while let Ok((n, src)) = bob_sock.recv_from(&mut rx_buf) {
			bob.handle_udp_rx(src, &rx_buf[..n], now).unwrap();
		}
		while let Ok((n, src)) = alice_sock.recv_from(&mut rx_buf) {
			alice.handle_udp_rx(src, &rx_buf[..n], now).unwrap();
		}
		if alice.is_any_connected() && bob.is_any_connected() {
			break;
		}
	}

	assert!(alice.is_any_connected(), "alice should be connected");
	assert!(bob.is_any_connected(), "bob should be connected");

	// Send an IPv4 packet wrapped in Ethernet from Alice -> Bob.
	let payload = b"hello from nt4 ppc";
	let ipv4 = make_ipv4(
		Ipv4Addr::new(10, 77, 0, 2),
		Ipv4Addr::new(10, 77, 0, 1),
		payload,
	);
	alice.handle_eth_frame(&wrap_outbound_eth(&ipv4), now);
	while let Some((dst, pkt)) = alice.pop_udp_tx() {
		alice_sock.send_to(&pkt, dst).unwrap();
	}
	std::thread::sleep(Duration::from_millis(2));
	while let Ok((n, src)) = bob_sock.recv_from(&mut rx_buf) {
		bob.handle_udp_rx(src, &rx_buf[..n], now).unwrap();
	}

	let got_frame = bob
		.pop_eth_rx()
		.expect("bob should receive decrypted frame");
	assert_eq!(&got_frame[0..6], &LOCAL_MAC);
	assert_eq!(&got_frame[6..12], &PEER_MAC);
	// Padding must be stripped using IPv4 total_len.
	assert_eq!(&got_frame[ETH_HEADER_LEN..], ipv4.as_slice());

	// Spoofed source IP outside AllowedIPs must be dropped by bob.
	let spoofed = make_ipv4(
		Ipv4Addr::new(10, 77, 0, 99),
		Ipv4Addr::new(10, 77, 0, 1),
		b"spoofed",
	);
	alice.handle_ipv4_tx(&spoofed, now);
	while let Some((dst, pkt)) = alice.pop_udp_tx() {
		alice_sock.send_to(&pkt, dst).unwrap();
	}
	std::thread::sleep(Duration::from_millis(2));
	while let Ok((n, src)) = bob_sock.recv_from(&mut rx_buf) {
		bob.handle_udp_rx(src, &rx_buf[..n], now).unwrap();
	}
	assert!(
		bob.pop_eth_rx().is_none(),
		"spoofed source IP must be dropped"
	);
}
