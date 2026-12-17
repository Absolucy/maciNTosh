// SPDX-License-Identifier: GPL-2.0-only
//! Pure `no_std` crypto helpers for NTLMv2 and SMB 2/3 message signing.
use aes::Aes128;
use cmac::Cmac;
use digest::{Digest, KeyInit, Mac};
use hmac::Hmac;
use md4::Md4;
use md5::Md5;
use sha2::{Sha256, Sha512};

type HmacMd5 = Hmac<Md5>;
type HmacSha256 = Hmac<Sha256>;
type Aes128Cmac = Cmac<Aes128>;

#[must_use]
pub fn md4_hash(data: &[u8]) -> [u8; 16] {
	let mut h = Md4::new();
	h.update(data);
	let res = h.finalize();
	let mut out = [0u8; 16];
	out.copy_from_slice(&res);
	out
}

#[must_use]
pub fn hmac_md5(key: &[u8], chunks: &[&[u8]]) -> [u8; 16] {
	let mut mac = <HmacMd5 as KeyInit>::new_from_slice(key).expect("HMAC accepts any key size");
	for c in chunks {
		mac.update(c);
	}
	let res = mac.finalize().into_bytes();
	let mut out = [0u8; 16];
	out.copy_from_slice(&res);
	out
}

#[must_use]
pub fn hmac_sha256(key: &[u8], chunks: &[&[u8]]) -> [u8; 32] {
	let mut mac = <HmacSha256 as KeyInit>::new_from_slice(key).expect("HMAC accepts any key size");
	for c in chunks {
		mac.update(c);
	}
	let res = mac.finalize().into_bytes();
	let mut out = [0u8; 32];
	out.copy_from_slice(&res);
	out
}

#[must_use]
pub fn aes128_cmac(key: &[u8; 16], data: &[u8]) -> [u8; 16] {
	let mut mac = <Aes128Cmac as KeyInit>::new_from_slice(key).expect("16-byte AES-128 key");
	mac.update(data);
	let res = mac.finalize().into_bytes();
	let mut out = [0u8; 16];
	out.copy_from_slice(&res);
	out
}

/// Chains `hash = SHA-512(hash || msg)` for SMB 3.1.1 preauth integrity.
pub fn preauth_sha512_chain(hash: &mut [u8; 64], msg: &[u8]) {
	let mut h = Sha512::new();
	h.update(*hash);
	h.update(msg);
	let res = h.finalize();
	hash.copy_from_slice(&res);
}

/// NIST SP800-108 KDF in Counter Mode (HMAC-SHA256, L = 128 bits) per MS-SMB2
/// section 3.1.4.2.
#[must_use]
pub fn sp800_108_kdf_128(ki: &[u8], label: &[u8], context: &[u8]) -> [u8; 16] {
	let counter = 1u32.to_be_bytes();
	let zero = [0u8; 1];
	let l_bits = 128u32.to_be_bytes();
	let digest = hmac_sha256(ki, &[&counter, label, &zero, context, &l_bits]);
	let mut out = [0u8; 16];
	out.copy_from_slice(&digest[0..16]);
	out
}

/// Minimal RC4 used solely for NTLMSSP `EncryptedRandomSessionKey` when
/// `NTLMSSP_NEGOTIATE_KEY_EXCH` is negotiated.
pub fn rc4_apply(key: &[u8], data: &mut [u8]) {
	let mut s = [0u8; 256];
	for (i, slot) in s.iter_mut().enumerate() {
		*slot = i as u8;
	}
	let mut j = 0u8;
	for i in 0..256 {
		j = j.wrapping_add(s[i]).wrapping_add(key[i % key.len()]);
		s.swap(i, j as usize);
	}
	let mut i = 0u8;
	let mut j = 0u8;
	for byte in data.iter_mut() {
		i = i.wrapping_add(1);
		j = j.wrapping_add(s[i as usize]);
		s.swap(i as usize, j as usize);
		let k = s[(s[i as usize].wrapping_add(s[j as usize])) as usize];
		*byte ^= k;
	}
}

/// Signs an SMB2 message in-place (sets `FLAGS_SIGNED` and fills bytes 48..64).
pub fn sign_smb2_message(dialect: u16, signing_key: &[u8; 16], msg: &mut [u8]) {
	if msg.len() < 64 {
		return;
	}
	let flags =
		u32::from_le_bytes([msg[16], msg[17], msg[18], msg[19]]) | crate::wire::FLAGS_SIGNED;
	msg[16..20].copy_from_slice(&flags.to_le_bytes());
	msg[48..64].fill(0);
	let sig = if dialect >= crate::wire::DIALECT_SMB_300 {
		aes128_cmac(signing_key, msg)
	} else {
		let full = hmac_sha256(signing_key, &[msg]);
		let mut out = [0u8; 16];
		out.copy_from_slice(&full[0..16]);
		out
	};
	msg[48..64].copy_from_slice(&sig);
}
