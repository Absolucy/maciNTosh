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

/// Exact 32-bit argument counts for syscalls intercepted by `wowppc::syscall`.
/// Returning `None` means the syscall needs no WOWPPC translation and can take
/// the direct JIT/AOT `sc` fast path.
#[inline]
pub(crate) const fn intercepted_syscall_words(num: u32) -> Option<u32> {
	Some(match num {
		0x0014 => 3,  // NtCallbackReturn
		0x0019 => 1,  // NtClose (synthetic KsecDD handle)
		0x001F => 8,  // NtConnectPort
		0x0020 => 2,  // NtContinue
		0x0023 => 5,  // NtCreateEvent (SCM startup guard)
		0x0025 => 11, // NtCreateFile
		0x0035 => 8,  // NtCreateThread
		0x0042 => 10, // NtDeviceIoControlFile
		0x004E => 3,  // NtFlushInstructionCache
		0x0053 => 4,  // NtFreeVirtualMemory
		0x0055 => 2,  // NtGetContextThread
		0x006C => 10, // NtMapViewOfSection
		0x0071 => 3,  // NtOpenDirectoryObject
		0x0074 => 6,  // NtOpenFile
		0x007D => 3,  // NtOpenSection
		0x008B => 2,  // NtQueryAttributesFile
		0x0091 => 11, // NtQueryDirectoryFile
		0x0095 => 2,  // NtQueryFullAttributesFile
		0x0097 => 5,  // NtQueryInformationFile
		0x00AD => 4,  // NtQuerySystemInformation
		0x00B3 => 5,  // NtQueryVolumeInformationFile
		0x00B5 => 3,  // NtRaiseException
		0x00C8 => 3,  // NtRequestWaitReplyPort
		0x00D2 => 9,  // NtSecureConnectPort
		0x00D5 => 2,  // NtSetContextThread
		0x00E0 => 5,  // NtSetInformationFile
		0x00F8 => 5,  // NtSetVolumeInformationFile
		0x0101 => 2,  // NtTerminateProcess (profile checkpoint)
		0x0102 => 2,  // NtTerminateThread (profile checkpoint)
		0x010B => 2,  // NtUnmapViewOfSection
		0x1183 => 5,  // NtUserGetClassInfo
		0x118E => 3,  // NtUserGetCPD
		0x11BF => 4,  // NtUserInitializeClientPfnArrays
		0x11CC => 7,  // NtUserMessageCall
		0x11E8 => 7,  // NtUserRegisterClassExWOW
		0x11FA => 4,  // NtUserSetClassLong
		0x1220 => 4,  // NtUserSetWindowLong
		_ => return None,
	})
}

/// True when `num` is a valid XP SP1 NT (`0..=0x11B`) or Win32k
/// (`0x1000..=0x129A`) service that passes straight through to the kernel.
#[inline]
pub(crate) const fn is_passthrough_syscall(num: u32) -> bool {
	(num <= 0x011B || (num >= 0x1000 && num <= 0x129A)) && intercepted_syscall_words(num).is_none()
}
