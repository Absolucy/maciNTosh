// SPDX-License-Identifier: GPL-2.0-only
//! OS CSPRNG wrapper using NT 4.0 CryptoAPI (`ADVAPI32.LIB`).

use core::ptr;

const PROV_RSA_FULL: u32 = 1;
const CRYPT_VERIFYCONTEXT: u32 = 0xF000_0000;

unsafe extern "system" {
	fn CryptAcquireContextA(
		ph_prov: *mut usize,
		psz_container: *const u8,
		psz_provider: *const u8,
		dw_prov_type: u32,
		dw_flags: u32,
	) -> i32;
	fn CryptGenRandom(h_prov: usize, dw_len: u32, pb_buffer: *mut u8) -> i32;
	fn CryptReleaseContext(h_prov: usize, dw_flags: u32) -> i32;
}

/// Fills `buf` with cryptographically strong random bytes from NT 4.0 CryptoAPI.
pub fn fill_random(buf: &mut [u8]) -> bool {
	let mut prov: usize = 0;
	let ok = unsafe {
		CryptAcquireContextA(
			&mut prov,
			ptr::null(),
			ptr::null(),
			PROV_RSA_FULL,
			CRYPT_VERIFYCONTEXT,
		)
	};
	if ok == 0 {
		return false;
	}
	let rand_ok = unsafe { CryptGenRandom(prov, buf.len() as u32, buf.as_mut_ptr()) } != 0;
	unsafe { CryptReleaseContext(prov, 0) };
	rand_ok
}
