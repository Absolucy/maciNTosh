// SPDX-License-Identifier: GPL-2.0-only
//! Error type for `wg-proto`.

use alloc::string::String;
use core::fmt;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WgError {
	InvalidConfig(String),
	InvalidKey,
	InvalidAddress,
	MissingField(&'static str),
	Protocol(String),
}

impl fmt::Display for WgError {
	fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
		match self {
			Self::InvalidConfig(msg) => write!(f, "invalid config: {msg}"),
			Self::InvalidKey => f.write_str("invalid base64 32-byte key"),
			Self::InvalidAddress => f.write_str("invalid IPv4 address or CIDR"),
			Self::MissingField(name) => write!(f, "missing required field: {name}"),
			Self::Protocol(msg) => write!(f, "wireguard protocol error: {msg}"),
		}
	}
}

pub type Result<T> = core::result::Result<T, WgError>;
