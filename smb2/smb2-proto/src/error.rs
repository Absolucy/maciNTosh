// SPDX-License-Identifier: GPL-2.0-only
use core::fmt;

/// Errors returned by [`crate::SmbClient`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SmbError {
	/// Underlying TCP transport failed (EOF, reset, timeout, winsock error).
	Transport(&'static str),
	/// Server returned a malformed or truncated SMB2/NTLMSSP frame.
	Protocol(&'static str),
	/// Server returned a failing NTSTATUS code.
	NtStatus(u32),
	/// Server requires SMB 3.x transport encryption which is not enabled.
	EncryptionRequired,
	/// Server did not select a supported SMB 2/3 dialect.
	UnsupportedDialect(u16),
}

impl SmbError {
	/// Maps an `SmbError` into an NT 4.0 `NTSTATUS` value for kernel IRPs.
	#[must_use]
	pub const fn to_ntstatus(&self) -> i32 {
		match self {
			Self::NtStatus(code) => *code as i32,
			// STATUS_UNEXPECTED_NETWORK_ERROR
			Self::Transport(_) => 0xC000_00C4_u32 as i32,
			// STATUS_INVALID_NETWORK_RESPONSE
			Self::Protocol(_) => 0xC000_00C3_u32 as i32,
			// STATUS_ACCESS_DENIED
			Self::EncryptionRequired => 0xC000_0022_u32 as i32,
			// STATUS_NOT_SUPPORTED
			Self::UnsupportedDialect(_) => 0xC000_00BB_u32 as i32,
		}
	}
}

impl fmt::Display for SmbError {
	fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
		match self {
			Self::Transport(msg) => write!(f, "transport error: {msg}"),
			Self::Protocol(msg) => write!(f, "protocol error: {msg}"),
			Self::NtStatus(code) => write!(f, "server NTSTATUS 0x{code:08x}"),
			Self::EncryptionRequired => write!(f, "server requires SMB3 transport encryption"),
			Self::UnsupportedDialect(d) => write!(f, "unsupported SMB dialect 0x{d:04x}"),
		}
	}
}

pub type Result<T> = core::result::Result<T, SmbError>;
