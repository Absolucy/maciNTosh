// SPDX-License-Identifier: GPL-2.0-only
// Freestanding runtime shims for the /NODEFAULTLIB PowerPC build.
// Byte loops stay volatile so LLVM does not lower them into recursive calls.

#[unsafe(no_mangle)]
pub unsafe extern "C" fn memcpy(dst: *mut u8, src: *const u8, n: usize) -> *mut u8 {
	let mut i = 0;
	while i < n {
		// SAFETY: caller upholds memcpy contract for non-overlapping [src, src+n) and [dst, dst+n).
		unsafe { dst.add(i).write_volatile(src.add(i).read_volatile()) };
		i += 1;
	}
	dst
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn memmove(dst: *mut u8, src: *const u8, n: usize) -> *mut u8 {
	if (dst as usize) <= (src as usize) {
		let mut i = 0;
		while i < n {
			// SAFETY: copying forward is safe when dst <= src.
			unsafe { dst.add(i).write_volatile(src.add(i).read_volatile()) };
			i += 1;
		}
	} else {
		let mut i = n;
		while i > 0 {
			i -= 1;
			// SAFETY: copying backward is safe when dst > src.
			unsafe { dst.add(i).write_volatile(src.add(i).read_volatile()) };
		}
	}
	dst
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn memset(dst: *mut u8, val: i32, n: usize) -> *mut u8 {
	let byte = val as u8;
	let mut i = 0;
	while i < n {
		// SAFETY: caller upholds memset contract for [dst, dst+n).
		unsafe { dst.add(i).write_volatile(byte) };
		i += 1;
	}
	dst
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn memcmp(a: *const u8, b: *const u8, n: usize) -> i32 {
	let mut i = 0;
	while i < n {
		// SAFETY: caller upholds memcmp contract for [a, a+n) and [b, b+n).
		let x = unsafe { a.add(i).read_volatile() };
		let y = unsafe { b.add(i).read_volatile() };
		if x != y {
			return i32::from(x) - i32::from(y);
		}
		i += 1;
	}
	0
}

// compiler_builtins' .pdata references __CxxFrameHandler even under panic = "abort".
#[unsafe(no_mangle)]
pub extern "C" fn __CxxFrameHandler() -> i32 {
	panic!("unexpected unwind in arcpart");
}
