// SPDX-License-Identifier: GPL-2.0-only
//! Pure `no_std + alloc` SMB 2.0.2 - 3.1.1 client library.
#![no_std]

extern crate alloc;

pub mod client;
pub mod crypto;
pub mod error;
pub mod ntlm;
pub mod wire;

pub use crate::{
	client::{ClientConfig, CreateResult, SmbClient, Transport},
	error::{Result, SmbError},
	wire::{
		DIALECT_SMB_202, DIALECT_SMB_210, DIALECT_SMB_300, DIALECT_SMB_302, DIALECT_SMB_311,
		FileId, SMB2_0_INFO_FILE, SMB2_0_INFO_FILESYSTEM, SMB2_INDEX_SPECIFIED, SMB2_REOPEN,
		SMB2_RESTART_SCANS, SMB2_RETURN_SINGLE_ENTRY, STATUS_END_OF_FILE, STATUS_NO_MORE_FILES,
		STATUS_SUCCESS,
	},
};

#[cfg(test)]
mod tests {
	use crate::{
		crypto::{aes128_cmac, md4_hash, sp800_108_kdf_128},
		ntlm::{build_type1, unwrap_ntlm_challenge},
		wire::encode_utf16le,
	};

	#[test]
	fn nt_hash_matches_ms_nlmp_vector() {
		// MS-NLMP 4.2.4: MD4(UTF16LE("Password")) ==
		// a4f49c406510bdcab6824ee7c30fd852
		let digest = md4_hash(&encode_utf16le("Password"));
		assert_eq!(digest, [
			0xa4, 0xf4, 0x9c, 0x40, 0x65, 0x10, 0xbd, 0xca, 0xb6, 0x82, 0x4e, 0xe7, 0xc3, 0x0f,
			0xd8, 0x52,
		]);
	}

	#[test]
	fn aes128_cmac_matches_rfc4493_vector() {
		// RFC 4493 Section 4 Example 1 (empty message)
		let key = [
			0x2b, 0x7e, 0x15, 0x16, 0x28, 0xae, 0xd2, 0xa6, 0xab, 0xf7, 0x15, 0x88, 0x09, 0xcf,
			0x4f, 0x3c,
		];
		assert_eq!(aes128_cmac(&key, &[]), [
			0xbb, 0x1d, 0x69, 0x29, 0xe9, 0x59, 0x37, 0x28, 0x7f, 0xa3, 0x7d, 0x12, 0x9b, 0x75,
			0x67, 0x46,
		]);
	}

	#[test]
	fn type1_starts_with_ntlmssp_signature() {
		let raw = build_type1(false);
		let unwrapped = unwrap_ntlm_challenge(&raw).expect("raw NTLMSSP unwrap");
		assert_eq!(unwrapped, raw.as_slice());
	}

	#[test]
	fn sp800_108_kdf_is_deterministic() {
		let k1 = sp800_108_kdf_128(&[0x11; 16], b"SMB2AESCMAC\0", b"SmbSign\0");
		let k2 = sp800_108_kdf_128(&[0x11; 16], b"SMB2AESCMAC\0", b"SmbSign\0");
		assert_eq!(k1, k2);
		assert_ne!(k1, [0u8; 16]);
	}
}
