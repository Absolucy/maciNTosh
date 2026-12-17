// SPDX-License-Identifier: GPL-2.0-only
//! NTLMv2 authentication and minimal SPNEGO framing for SMB 2/3
//! `SESSION_SETUP`.
use crate::{
	crypto::{hmac_md5, md4_hash, rc4_apply},
	error::{Result, SmbError},
	wire::{encode_utf16le, put_u16_le, put_u32_le, put_u64_le, read_u16_le, read_u32_le},
};
use alloc::{string::String, vec::Vec};

const NTLMSSP_SIG: &[u8; 8] = b"NTLMSSP\0";

// Negotiate flags (MS-NLMP 2.2.2.5)
const FLAG_UNICODE: u32 = 0x0000_0001;
const FLAG_REQUEST_TARGET: u32 = 0x0000_0004;
const FLAG_SIGN: u32 = 0x0000_0010;
const FLAG_NTLM: u32 = 0x0000_0200;
const FLAG_ANONYMOUS: u32 = 0x0000_0800;
const FLAG_ALWAYS_SIGN: u32 = 0x0000_8000;
const FLAG_EXTENDED_SESSIONSECURITY: u32 = 0x0008_0000;
const FLAG_TARGET_INFO: u32 = 0x0080_0000;
const FLAG_VERSION: u32 = 0x0200_0000;
const FLAG_128: u32 = 0x2000_0000;
const FLAG_KEY_EXCH: u32 = 0x4000_0000;
const FLAG_56: u32 = 0x8000_0000;

// AV_PAIR IDs
const MSV_AV_EOL: u16 = 0x0000;
const MSV_AV_FLAGS: u16 = 0x0006;
const MSV_AV_TIMESTAMP: u16 = 0x0007;

/// Parsed fields from an NTLMSSP `CHALLENGE_MESSAGE` (Type 2).
#[derive(Debug, Clone)]
pub struct NtlmChallenge {
	pub flags: u32,
	pub server_challenge: [u8; 8],
	pub target_info: Vec<u8>,
	pub server_timestamp: Option<u64>,
}

/// Output of building an NTLMSSP `AUTHENTICATE_MESSAGE` (Type 3).
#[derive(Debug, Clone)]
pub struct NtlmAuthenticate {
	/// Raw NTLMSSP Type 3 message.
	pub ntlm_message: Vec<u8>,
	/// 16-byte exported session key (`None` for anonymous/guest).
	pub session_key: Option<[u8; 16]>,
}

/// Extracts the raw `NTLMSSP\0` Type 2 payload from either a raw NTLMSSP buffer
/// or a SPNEGO wrapper.
pub fn unwrap_ntlm_challenge(blob: &[u8]) -> Result<&[u8]> {
	if blob.starts_with(NTLMSSP_SIG) {
		return Ok(blob);
	}
	let pos = blob
		.windows(NTLMSSP_SIG.len())
		.position(|w| w == NTLMSSP_SIG)
		.ok_or(SmbError::Protocol(
			"NTLMSSP challenge not found in security buffer",
		))?;
	Ok(&blob[pos..])
}

/// Builds a raw NTLMSSP `NEGOTIATE_MESSAGE` (Type 1).
#[must_use]
pub fn build_type1(anonymous: bool) -> Vec<u8> {
	let mut flags = FLAG_UNICODE
		| FLAG_REQUEST_TARGET
		| FLAG_NTLM
		| FLAG_ALWAYS_SIGN
		| FLAG_EXTENDED_SESSIONSECURITY
		| FLAG_VERSION
		| FLAG_128
		| FLAG_56;
	if anonymous {
		flags |= FLAG_ANONYMOUS;
	} else {
		flags |= FLAG_SIGN | FLAG_KEY_EXCH;
	}
	let mut msg = Vec::with_capacity(40);
	msg.extend_from_slice(NTLMSSP_SIG);
	put_u32_le(&mut msg, 1); // MessageType = NEGOTIATE
	put_u32_le(&mut msg, flags);
	msg.extend_from_slice(&[0u8; 16]);
	msg.extend_from_slice(&[4, 0, 0x65, 0x05, 0, 0, 0, 15]);
	msg
}

/// Parses an NTLMSSP `CHALLENGE_MESSAGE` (Type 2).
pub fn parse_type2(msg: &[u8]) -> Result<NtlmChallenge> {
	if msg.len() < 32 || &msg[0..8] != NTLMSSP_SIG {
		return Err(SmbError::Protocol("invalid NTLMSSP Type 2 signature"));
	}
	if read_u32_le(msg, 8)? != 2 {
		return Err(SmbError::Protocol("expected NTLMSSP Type 2 message"));
	}
	let flags = read_u32_le(msg, 20)?;
	let mut server_challenge = [0u8; 8];
	server_challenge.copy_from_slice(&msg[24..32]);

	let mut target_info = Vec::new();
	let mut server_timestamp = None;
	if flags & FLAG_TARGET_INFO != 0 && msg.len() >= 48 {
		let ti_len = read_u16_le(msg, 40)? as usize;
		let ti_off = read_u32_le(msg, 44)? as usize;
		let slice = msg
			.get(ti_off..ti_off + ti_len)
			.ok_or(SmbError::Protocol("NTLMSSP TargetInfo out of bounds"))?;
		target_info.extend_from_slice(slice);
		server_timestamp = find_av_timestamp(slice);
	}

	Ok(NtlmChallenge {
		flags,
		server_challenge,
		target_info,
		server_timestamp,
	})
}

fn find_av_timestamp(target_info: &[u8]) -> Option<u64> {
	let mut off = 0usize;
	while off + 4 <= target_info.len() {
		let av_id = u16::from_le_bytes([target_info[off], target_info[off + 1]]);
		let av_len = u16::from_le_bytes([target_info[off + 2], target_info[off + 3]]) as usize;
		off += 4;
		if av_id == MSV_AV_EOL {
			break;
		}
		if off + av_len > target_info.len() {
			break;
		}
		if av_id == MSV_AV_TIMESTAMP && av_len == 8 {
			return Some(u64::from_le_bytes(
				target_info[off..off + 8].try_into().unwrap(),
			));
		}
		off += av_len;
	}
	None
}

/// Copies the server's `AV_PAIR` list and inserts/sets `MsvAvFlags =
/// 0x00000002` (MIC present) before `MsvAvEOL`.
fn patch_av_pairs_with_mic(target_info: &[u8]) -> Vec<u8> {
	let mut out = Vec::with_capacity(target_info.len() + 12);
	let mut off = 0usize;
	let mut saw_flags = false;
	while off + 4 <= target_info.len() {
		let av_id = u16::from_le_bytes([target_info[off], target_info[off + 1]]);
		let av_len = u16::from_le_bytes([target_info[off + 2], target_info[off + 3]]) as usize;
		off += 4;
		if av_id == MSV_AV_EOL {
			break;
		}
		if off + av_len > target_info.len() {
			break;
		}
		if av_id == MSV_AV_FLAGS && av_len == 4 {
			let cur = u32::from_le_bytes(target_info[off..off + 4].try_into().unwrap());
			put_u16_le(&mut out, MSV_AV_FLAGS);
			put_u16_le(&mut out, 4);
			put_u32_le(&mut out, cur | 0x0000_0002);
			saw_flags = true;
		} else {
			put_u16_le(&mut out, av_id);
			put_u16_le(&mut out, av_len as u16);
			out.extend_from_slice(&target_info[off..off + av_len]);
		}
		off += av_len;
	}
	if !saw_flags {
		put_u16_le(&mut out, MSV_AV_FLAGS);
		put_u16_le(&mut out, 4);
		put_u32_le(&mut out, 0x0000_0002);
	}
	// MsvAvEOL
	put_u16_le(&mut out, MSV_AV_EOL);
	put_u16_le(&mut out, 0);
	out
}

/// Builds an NTLMSSP `AUTHENTICATE_MESSAGE` (Type 3) using NTLMv2 + MIC.
///
/// `client_challenge` and `random_session_key` come from the caller's entropy
/// source (e.g. `GetTickCount` + stack/counter mix on NT4, or OS random in
/// tests). `fallback_filetime` is used only if the server omitted
/// `MsvAvTimestamp`.
#[allow(clippy::too_many_arguments)]
#[must_use]
pub fn build_type3(
	type1_raw: &[u8],
	type2_raw: &[u8],
	challenge: &NtlmChallenge,
	username: &str,
	password: &str,
	domain: &str,
	workstation: &str,
	client_challenge: [u8; 8],
	random_session_key: [u8; 16],
	fallback_filetime: u64,
) -> NtlmAuthenticate {
	let anonymous = username.is_empty();
	let domain_u16 = encode_utf16le(domain);
	let user_u16 = encode_utf16le(username);
	let ws_u16 = encode_utf16le(workstation);

	let (lm_resp, nt_resp, enc_session_key, session_key, flags, has_mic) = if anonymous {
		let flags = FLAG_UNICODE
			| FLAG_NTLM
			| FLAG_ANONYMOUS
			| FLAG_EXTENDED_SESSIONSECURITY
			| FLAG_VERSION
			| FLAG_128
			| FLAG_56;
		(Vec::new(), Vec::new(), Vec::new(), None, flags, false)
	} else {
		// NTOWFv2(Passwd, User, UserDom) = HMAC-MD5(MD4(UTF16LE(Passwd)),
		// UTF16LE(UPPER(User) + UserDom))
		let nt_hash = md4_hash(&encode_utf16le(password));
		let mut user_upper = String::with_capacity(username.len() + domain.len());
		for ch in username.chars() {
			for u in ch.to_uppercase() {
				user_upper.push(u);
			}
		}
		user_upper.push_str(domain);
		let response_key_nt = hmac_md5(&nt_hash, &[&encode_utf16le(&user_upper)]);

		let timestamp = challenge.server_timestamp.unwrap_or(fallback_filetime);
		let av_pairs = patch_av_pairs_with_mic(&challenge.target_info);

		// NTLMv2_CLIENT_CHALLENGE ("temp")
		let mut temp = Vec::with_capacity(32 + av_pairs.len());
		temp.push(0x01); // RespType
		temp.push(0x01); // HiRespType
		put_u16_le(&mut temp, 0);
		put_u32_le(&mut temp, 0);
		put_u64_le(&mut temp, timestamp);
		temp.extend_from_slice(&client_challenge);
		put_u32_le(&mut temp, 0);
		temp.extend_from_slice(&av_pairs);
		put_u32_le(&mut temp, 0);

		let nt_proof = hmac_md5(&response_key_nt, &[&challenge.server_challenge, &temp]);
		let mut nt_resp = Vec::with_capacity(16 + temp.len());
		nt_resp.extend_from_slice(&nt_proof);
		nt_resp.extend_from_slice(&temp);

		// Per MS-NLMP 3.1.5.1.2, LmChallengeResponse is 24 zero bytes when
		// MsvAvTimestamp is present.
		let lm_resp = if challenge.server_timestamp.is_some() {
			alloc::vec![0u8; 24]
		} else {
			let lm_hash = hmac_md5(&response_key_nt, &[
				&challenge.server_challenge,
				&client_challenge,
			]);
			let mut v = Vec::with_capacity(24);
			v.extend_from_slice(&lm_hash);
			v.extend_from_slice(&client_challenge);
			v
		};

		let session_base_key = hmac_md5(&response_key_nt, &[&nt_proof]);
		let use_key_exch = challenge.flags & FLAG_KEY_EXCH != 0;
		let (exported_key, enc_key) = if use_key_exch {
			let mut encrypted = random_session_key;
			rc4_apply(&session_base_key, &mut encrypted);
			(random_session_key, encrypted.to_vec())
		} else {
			(session_base_key, Vec::new())
		};

		let mut flags = FLAG_UNICODE
			| FLAG_REQUEST_TARGET
			| FLAG_SIGN
			| FLAG_NTLM
			| FLAG_ALWAYS_SIGN
			| FLAG_EXTENDED_SESSIONSECURITY
			| FLAG_VERSION
			| FLAG_128
			| FLAG_56;
		if use_key_exch {
			flags |= FLAG_KEY_EXCH;
		}
		if !challenge.target_info.is_empty() {
			flags |= FLAG_TARGET_INFO;
		}
		(lm_resp, nt_resp, enc_key, Some(exported_key), flags, true)
	};

	// Header is 64 bytes + 8-byte Version + 16-byte MIC = 88 bytes when MIC is
	// included (72 bytes without MIC).
	let header_len = if has_mic { 88 } else { 72 };
	let mut off = header_len;
	let lm_off = off;
	off += lm_resp.len();
	let nt_off = off;
	off += nt_resp.len();
	let dom_off = off;
	off += domain_u16.len();
	let user_off = off;
	off += user_u16.len();
	let ws_off = off;
	off += ws_u16.len();
	let sk_off = off;
	off += enc_session_key.len();

	let mut msg = Vec::with_capacity(off);
	msg.extend_from_slice(NTLMSSP_SIG);
	put_u32_le(&mut msg, 3); // MessageType = AUTHENTICATE
	put_sec_buf(&mut msg, lm_resp.len(), lm_off);
	put_sec_buf(&mut msg, nt_resp.len(), nt_off);
	put_sec_buf(&mut msg, domain_u16.len(), dom_off);
	put_sec_buf(&mut msg, user_u16.len(), user_off);
	put_sec_buf(&mut msg, ws_u16.len(), ws_off);
	put_sec_buf(&mut msg, enc_session_key.len(), sk_off);
	put_u32_le(&mut msg, flags);
	// Version (8 bytes, NT 4.0 style: major 4, minor 0, build 1381,
	// NTLMRevisionCurrent 15)
	msg.extend_from_slice(&[4, 0, 0x65, 0x05, 0, 0, 0, 15]);
	if has_mic {
		// 16-byte MIC placeholder at offset 72..88
		msg.extend_from_slice(&[0u8; 16]);
	}
	msg.extend_from_slice(&lm_resp);
	msg.extend_from_slice(&nt_resp);
	msg.extend_from_slice(&domain_u16);
	msg.extend_from_slice(&user_u16);
	msg.extend_from_slice(&ws_u16);
	msg.extend_from_slice(&enc_session_key);

	if has_mic && let Some(key) = session_key {
		let mic = hmac_md5(&key, &[type1_raw, type2_raw, &msg]);
		msg[72..88].copy_from_slice(&mic);
	}

	NtlmAuthenticate {
		ntlm_message: msg,
		session_key,
	}
}

fn put_sec_buf(out: &mut Vec<u8>, len: usize, offset: usize) {
	put_u16_le(out, len as u16);
	put_u16_le(out, len as u16);
	put_u32_le(out, offset as u32);
}
