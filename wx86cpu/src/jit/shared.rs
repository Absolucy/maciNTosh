// SPDX-License-Identifier: GPL-2.0-only

// XP SP1 stubs call 0x7FFE0300 directly. Skip the return addresses from
// both the application and the syscall stub to find the first argument.
#[inline]
pub(crate) fn x86_shared_byte(offset: usize) -> Option<u8> {
	const GATE: [u8; 7] = [
		0x8D, 0x54, 0x24, 0x08, // lea edx, [esp + 8]
		0xCD, 0x2E, // int 0x2e
		0xC3, // ret
	];
	match offset {
		0x2C..=0x2F => Some([0x4C, 0x01, 0x4C, 0x01][offset - 0x2C]), // ImageNumberLow/High = I386
		0x300.. => GATE.get(offset - 0x300).copied(),
		_ => None,
	}
}
