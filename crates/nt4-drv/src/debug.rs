// SPDX-License-Identifier: GPL-2.0-only
use core::fmt::{self, Write};
use nt4_ddk_sys::{DbgPrint, HalDisplayString};

struct FlushBuf<const N: usize> {
	buf: [u8; N],
	len: usize,
}

impl<const N: usize> FlushBuf<N> {
	const fn new() -> Self {
		Self {
			buf: [0; N],
			len: 0,
		}
	}

	fn flush(&mut self) {
		if self.len == 0 {
			return;
		}
		self.buf[self.len] = 0;
		unsafe {
			DbgPrint(b"%s\0".as_ptr(), self.buf.as_ptr());
		}
		self.len = 0;
	}
}

impl<const N: usize> Write for FlushBuf<N> {
	fn write_str(&mut self, mut s: &str) -> fmt::Result {
		let cap = N - 1;
		while !s.is_empty() {
			let avail = cap - self.len;
			if avail == 0 {
				self.flush();
				continue;
			}
			let mut split = s.len().min(avail);
			// Walk back to a UTF-8 char boundary so a multi-byte char never
			// splits across flushes.
			while split > 0 && !s.is_char_boundary(split) {
				split -= 1;
			}
			if split == 0 {
				self.flush();
				continue;
			}
			self.buf[self.len..self.len + split].copy_from_slice(&s.as_bytes()[..split]);
			self.len += split;
			s = &s[split..];
		}
		Ok(())
	}
}

/// Prints formatted text to the NT kernel debugger (`DbgPrint`), automatically
/// flushing in 511-byte chunks so long messages are never truncated.
pub fn dbg_print_args(args: fmt::Arguments<'_>) {
	let mut out = FlushBuf::<512>::new();
	let _ = out.write_fmt(args);
	out.flush();
}

/// Writes a string to the NT boot display via `HalDisplayString` (truncated at
/// 255 bytes).
pub fn hal_display_str(s: &str) {
	let mut buf = [0u8; 256];
	let mut copy_len = s.len().min(buf.len() - 1);
	while copy_len > 0 && !s.is_char_boundary(copy_len) {
		copy_len -= 1;
	}
	buf[..copy_len].copy_from_slice(&s.as_bytes()[..copy_len]);
	buf[copy_len] = 0;
	unsafe {
		HalDisplayString(buf.as_ptr());
	}
}

#[macro_export]
macro_rules! dbg_print {
	($($arg:tt)*) => {
		$crate::debug::dbg_print_args(core::format_args!($($arg)*))
	};
}

#[macro_export]
macro_rules! dbg_println {
	() => {
		$crate::debug::dbg_print_args(core::format_args!("\n"))
	};
	($($arg:tt)*) => {
		$crate::debug::dbg_print_args(core::format_args!("{}\n", core::format_args!($($arg)*)))
	};
}

/// Kernel `dbg!` equivalent that logs `[file:line] expr = {:#?}` via `DbgPrint`
/// and returns the expression's value.
#[macro_export]
macro_rules! kdbg {
	() => {
		$crate::dbg_println!("[{}:{}:{}]", core::file!(), core::line!(), core::column!())
	};
	($val:expr $(,)?) => {
		match $val {
			tmp => {
				$crate::dbg_println!(
					"[{}:{}:{}] {} = {:#?}",
					core::file!(),
					core::line!(),
					core::column!(),
					core::stringify!($val),
					&&tmp as &dyn core::fmt::Debug,
				);
				tmp
			}
		}
	};
	($($val:expr),+ $(,)?) => {
		($($crate::kdbg!($val)),+,)
	};
}
