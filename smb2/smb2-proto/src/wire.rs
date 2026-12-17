// SPDX-License-Identifier: GPL-2.0-only
//! SMB 2/3 wire framing, header codec, and protocol constants (MS-SMB2).
use crate::error::{Result, SmbError};
use alloc::vec::Vec;

pub const SMB2_MAGIC: [u8; 4] = [0xFE, b'S', b'M', b'B'];
pub const SMB2_HEADER_LEN: usize = 64;

// Dialects
pub const DIALECT_SMB_202: u16 = 0x0202;
pub const DIALECT_SMB_210: u16 = 0x0210;
pub const DIALECT_SMB_300: u16 = 0x0300;
pub const DIALECT_SMB_302: u16 = 0x0302;
pub const DIALECT_SMB_311: u16 = 0x0311;

// Commands
pub const CMD_NEGOTIATE: u16 = 0x0000;
pub const CMD_SESSION_SETUP: u16 = 0x0001;
pub const CMD_LOGOFF: u16 = 0x0002;
pub const CMD_TREE_CONNECT: u16 = 0x0003;
pub const CMD_TREE_DISCONNECT: u16 = 0x0004;
pub const CMD_CREATE: u16 = 0x0005;
pub const CMD_CLOSE: u16 = 0x0006;
pub const CMD_FLUSH: u16 = 0x0007;
pub const CMD_READ: u16 = 0x0008;
pub const CMD_WRITE: u16 = 0x0009;
pub const CMD_ECHO: u16 = 0x000D;
pub const CMD_QUERY_DIRECTORY: u16 = 0x000E;
pub const CMD_QUERY_INFO: u16 = 0x0010;
pub const CMD_SET_INFO: u16 = 0x0011;

// Header flags
pub const FLAGS_SERVER_TO_REDIR: u32 = 0x0000_0001;
pub const FLAGS_ASYNC_COMMAND: u32 = 0x0000_0002;
pub const FLAGS_SIGNED: u32 = 0x0000_0008;

// Security mode bits
pub const NEGOTIATE_SIGNING_ENABLED: u16 = 0x0001;
pub const NEGOTIATE_SIGNING_REQUIRED: u16 = 0x0002;

// Session flags
pub const SESSION_FLAG_IS_GUEST: u16 = 0x0001;
pub const SESSION_FLAG_IS_NULL: u16 = 0x0002;
pub const SESSION_FLAG_ENCRYPT_DATA: u16 = 0x0004;

// Share flags
pub const SHAREFLAG_ENCRYPT_DATA: u32 = 0x0000_0800;

// SMB 3.1.1 negotiate context types
pub const CTX_PREAUTH_INTEGRITY_CAPABILITIES: u16 = 0x0001;
pub const HASH_ALG_SHA512: u16 = 0x0001;

// Query/Set Info types
pub const SMB2_0_INFO_FILE: u8 = 0x01;
pub const SMB2_0_INFO_FILESYSTEM: u8 = 0x02;

// QueryDirectory flags
pub const SMB2_RESTART_SCANS: u8 = 0x01;
pub const SMB2_RETURN_SINGLE_ENTRY: u8 = 0x02;
pub const SMB2_INDEX_SPECIFIED: u8 = 0x04;
pub const SMB2_REOPEN: u8 = 0x10;

// Key NTSTATUS codes
pub const STATUS_SUCCESS: u32 = 0x0000_0000;
pub const STATUS_PENDING: u32 = 0x0000_0103;
pub const STATUS_MORE_PROCESSING_REQUIRED: u32 = 0xC000_0016;
pub const STATUS_NO_MORE_FILES: u32 = 0x8000_0006;
pub const STATUS_END_OF_FILE: u32 = 0xC000_0011;
pub const STATUS_BUFFER_OVERFLOW: u32 = 0x8000_0005;

/// Opaque 16-byte SMB2 file identifier (`persistent || volatile`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct FileId {
	pub persistent: u64,
	pub volatile: u64,
}

impl FileId {
	pub fn write_to(&self, out: &mut Vec<u8>) {
		out.extend_from_slice(&self.persistent.to_le_bytes());
		out.extend_from_slice(&self.volatile.to_le_bytes());
	}

	pub fn read_from(buf: &[u8]) -> Result<Self> {
		if buf.len() < 16 {
			return Err(SmbError::Protocol("truncated FileId"));
		}
		Ok(Self {
			persistent: u64::from_le_bytes(buf[0..8].try_into().unwrap()),
			volatile: u64::from_le_bytes(buf[8..16].try_into().unwrap()),
		})
	}
}

/// Decoded 64-byte SMB2 packet header (sync or async form).
#[derive(Clone, Copy, Debug)]
pub struct Smb2Header {
	pub credit_charge: u16,
	pub status: u32,
	pub command: u16,
	pub credits: u16,
	pub flags: u32,
	pub next_command: u32,
	pub message_id: u64,
	pub tree_id: u32,
	pub session_id: u64,
	pub signature: [u8; 16],
}

impl Smb2Header {
	#[must_use]
	pub fn request(
		command: u16,
		message_id: u64,
		session_id: u64,
		tree_id: u32,
		credit_charge: u16,
		credit_request: u16,
	) -> Self {
		Self {
			credit_charge,
			status: 0,
			command,
			credits: credit_request,
			flags: 0,
			next_command: 0,
			message_id,
			tree_id,
			session_id,
			signature: [0u8; 16],
		}
	}

	pub fn encode(&self, out: &mut Vec<u8>) {
		out.extend_from_slice(&SMB2_MAGIC);
		out.extend_from_slice(&(SMB2_HEADER_LEN as u16).to_le_bytes());
		out.extend_from_slice(&self.credit_charge.to_le_bytes());
		out.extend_from_slice(&self.status.to_le_bytes());
		out.extend_from_slice(&self.command.to_le_bytes());
		out.extend_from_slice(&self.credits.to_le_bytes());
		out.extend_from_slice(&self.flags.to_le_bytes());
		out.extend_from_slice(&self.next_command.to_le_bytes());
		out.extend_from_slice(&self.message_id.to_le_bytes());
		out.extend_from_slice(&0u32.to_le_bytes()); // Reserved / ProcessId
		out.extend_from_slice(&self.tree_id.to_le_bytes());
		out.extend_from_slice(&self.session_id.to_le_bytes());
		out.extend_from_slice(&self.signature);
	}

	pub fn decode(buf: &[u8]) -> Result<Self> {
		if buf.len() < SMB2_HEADER_LEN {
			return Err(SmbError::Protocol("SMB2 header shorter than 64 bytes"));
		}
		if buf[0..4] != SMB2_MAGIC {
			return Err(SmbError::Protocol("bad SMB2 magic"));
		}
		let struct_size = u16::from_le_bytes([buf[4], buf[5]]);
		if struct_size != SMB2_HEADER_LEN as u16 {
			return Err(SmbError::Protocol("unexpected SMB2 header size"));
		}
		let flags = u32::from_le_bytes(buf[16..20].try_into().unwrap());
		let tree_id = if flags & FLAGS_ASYNC_COMMAND != 0 {
			0
		} else {
			u32::from_le_bytes(buf[36..40].try_into().unwrap())
		};
		let mut signature = [0u8; 16];
		signature.copy_from_slice(&buf[48..64]);
		Ok(Self {
			credit_charge: u16::from_le_bytes([buf[6], buf[7]]),
			status: u32::from_le_bytes(buf[8..12].try_into().unwrap()),
			command: u16::from_le_bytes([buf[12], buf[13]]),
			credits: u16::from_le_bytes([buf[14], buf[15]]),
			flags,
			next_command: u32::from_le_bytes(buf[20..24].try_into().unwrap()),
			message_id: u64::from_le_bytes(buf[24..32].try_into().unwrap()),
			tree_id,
			session_id: u64::from_le_bytes(buf[40..48].try_into().unwrap()),
			signature,
		})
	}
}

#[inline]
pub fn read_u16_le(buf: &[u8], off: usize) -> Result<u16> {
	let slice = buf
		.get(off..off + 2)
		.ok_or(SmbError::Protocol("truncated u16"))?;
	Ok(u16::from_le_bytes([slice[0], slice[1]]))
}

#[inline]
pub fn read_u32_le(buf: &[u8], off: usize) -> Result<u32> {
	let slice = buf
		.get(off..off + 4)
		.ok_or(SmbError::Protocol("truncated u32"))?;
	Ok(u32::from_le_bytes([slice[0], slice[1], slice[2], slice[3]]))
}

#[inline]
pub fn read_u64_le(buf: &[u8], off: usize) -> Result<u64> {
	let slice = buf
		.get(off..off + 8)
		.ok_or(SmbError::Protocol("truncated u64"))?;
	Ok(u64::from_le_bytes(slice.try_into().unwrap()))
}

#[inline]
pub fn put_u16_le(out: &mut Vec<u8>, v: u16) {
	out.extend_from_slice(&v.to_le_bytes());
}

#[inline]
pub fn put_u32_le(out: &mut Vec<u8>, v: u32) {
	out.extend_from_slice(&v.to_le_bytes());
}

#[inline]
pub fn put_u64_le(out: &mut Vec<u8>, v: u64) {
	out.extend_from_slice(&v.to_le_bytes());
}

/// Encodes a Rust UTF-8 string into UTF-16LE bytes (no NUL terminator).
#[must_use]
pub fn encode_utf16le(s: &str) -> Vec<u8> {
	let mut out = Vec::with_capacity(s.len() * 2);
	for unit in s.encode_utf16() {
		out.extend_from_slice(&unit.to_le_bytes());
	}
	out
}

/// Encodes a UTF-16 code unit slice into UTF-16LE bytes.
#[must_use]
pub fn utf16_slice_to_le(units: &[u16]) -> Vec<u8> {
	let mut out = Vec::with_capacity(units.len() * 2);
	for &u in units {
		out.extend_from_slice(&u.to_le_bytes());
	}
	out
}
