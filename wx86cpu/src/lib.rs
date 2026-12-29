// SPDX-License-Identifier: GPL-2.0-only
#![cfg_attr(all(target_arch = "powerpc", target_os = "windows"), no_std)]

pub mod aot;
pub mod cpu;
pub mod jit;
pub mod nt4;
#[cfg(feature = "wowppc")]
pub mod wowppc;

#[cfg(all(
	target_arch = "powerpc",
	target_os = "windows",
	not(feature = "wowppc")
))]
#[panic_handler]
fn panic(_info: &core::panic::PanicInfo<'_>) -> ! {
	unsafe {
		nt4::imports::ExitError(c"wx86cpu: rust panic\n".as_ptr().cast::<u8>());
	}
	loop {
		core::hint::spin_loop();
	}
}
