// SPDX-License-Identifier: GPL-2.0-only
//! WireGuard protocol engine, config parser, cryptokey routing, and Ethernet/ARP
//! framing for NT 4.0 PowerPC. Pure `#![no_std]` + `alloc` wrapping `sanstun`
//! with the RustCrypto backend.
#![no_std]

extern crate alloc;

pub mod config;
pub mod engine;
pub mod error;
pub mod eth;

pub use config::{
	InterfaceConfig,
	Ipv4Cidr,
	PeerConfig,
	decode_key,
	encode_key,
	parse_config,
	parse_ipv4,
};
pub use engine::{PeerStats, WgEngine};
pub use error::{Result, WgError};
pub use eth::{EthAction, ETH_TYPE_ARP, ETH_TYPE_IPV4, build_arp_reply, parse_eth_frame, wrap_ipv4};
pub use sanstun::{PresharedKey, PublicKey, StaticSecret, Timestamp};
