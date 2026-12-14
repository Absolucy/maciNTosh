// SPDX-License-Identifier: GPL-2.0-only
//! Fixed-size buffered driver requests and the single ARC boot preference.
use crate::sdk::{
	GET_MIXER, GET_ROUTE, MAC_ENTRIES, MAC_GAMMA, MAC_INFO, MAC_TREE, MACSND_MIX_MASTER_MUTE,
	MACSND_MIX_MASTER_VOL, MACSND_MIXER_STATE, QUERY_INFO, QUERY_USB, SET_MIXER, SET_ROUTE,
};
use core::{
	ffi::{CStr, c_void},
	mem::size_of,
	ptr::{NonNull, null, null_mut},
};
use windows_sys::Win32::Graphics::Gdi::{GetDC, HDC, ReleaseDC};
#[cfg(not(feature = "smoke"))]
use windows_sys::Win32::{
	Foundation::{CloseHandle, GENERIC_READ, GENERIC_WRITE, HANDLE, INVALID_HANDLE_VALUE},
	Storage::FileSystem::{CreateFileA, FILE_SHARE_READ, FILE_SHARE_WRITE, OPEN_EXISTING},
	System::IO::DeviceIoControl,
};

const _: () = {
	assert!(size_of::<MAC_INFO>() == 1124);
	assert!(size_of::<MAC_TREE>() == 9736);
	assert!(size_of::<MACSND_MIXER_STATE>() == 32);
};

#[cfg(not(feature = "smoke"))]
struct File(HANDLE);
#[cfg(not(feature = "smoke"))]
impl Drop for File {
	fn drop(&mut self) {
		unsafe {
			CloseHandle(self.0);
		}
	}
}

#[cfg(feature = "smoke")]
unsafe extern "C" {
	fn Fixture(
		code: u32,
		input: *const c_void,
		out: *mut c_void,
		size: u32,
		returned: *mut u32,
	) -> i32;
	fn EscapeFixture(input: *const u8) -> i32;
}

// Only plain integer/byte records from the shared IOCTL headers cross this
// boundary.
unsafe fn request(
	path: &CStr,
	code: u32,
	input: *const c_void,
	in_bytes: u32,
	out: *mut c_void,
	size: u32,
) -> bool {
	let mut returned = 0;
	#[cfg(feature = "smoke")]
	let ok = unsafe {
		let _ = (path, in_bytes);
		Fixture(code, input, out, size, &mut returned)
	};
	#[cfg(not(feature = "smoke"))]
	let ok = unsafe {
		let access = if in_bytes == 0 {
			GENERIC_READ
		} else {
			GENERIC_READ | GENERIC_WRITE
		};
		let file = CreateFileA(
			path.as_ptr().cast(),
			access,
			FILE_SHARE_READ | FILE_SHARE_WRITE,
			null(),
			OPEN_EXISTING,
			0,
			null_mut(),
		);
		if file == INVALID_HANDLE_VALUE {
			return false;
		}
		let file = File(file);
		DeviceIoControl(
			file.0,
			code,
			input,
			in_bytes,
			out,
			size,
			&mut returned,
			null_mut(),
		)
	};
	ok != 0 && returned == size
}

pub fn read_info(info: &mut MAC_INFO) -> bool {
	let ok = unsafe {
		request(
			c"\\\\.\\MacInfo",
			QUERY_INFO,
			null(),
			0,
			(&raw mut *info).cast(),
			size_of::<MAC_INFO>() as u32,
		)
	};
	if !ok || info.Firmware.Count > MAC_ENTRIES {
		*info = MAC_INFO::default();
		return false;
	}
	true
}

unsafe extern "system" {
	fn LocalAlloc(flags: u32, size: usize) -> *mut c_void;
	fn LocalFree(memory: *mut c_void) -> *mut c_void;
	#[cfg(not(feature = "smoke"))]
	fn ExtEscape(
		dc: HDC,
		code: i32,
		len: i32,
		input: *const u8,
		out_len: i32,
		output: *mut u8,
	) -> i32;
}

/// Keep the 9 KB USB snapshot and diagnostic scratch block off the PPC stack.
pub struct Buffer(NonNull<c_void>);
impl Buffer {
	fn allocate(size: usize) -> Option<Self> {
		NonNull::new(unsafe { LocalAlloc(0x40, size) }).map(Self)
	}
	pub fn memory_test() -> &'static str {
		let Some(block) = Self::allocate(256 * 1024) else {
			return "Skipped (allocation failed)";
		};
		let ptr = block.0.cast::<u32>().as_ptr();
		// SAFETY: the allocation contains exactly 65536 aligned words.
		unsafe {
			for bits in [0x55555555, 0xaaaaaaaa] {
				for i in 0..65536 {
					ptr.add(i).write_volatile(bits ^ i as u32);
				}
				for i in 0..65536 {
					if ptr.add(i).read_volatile() != bits ^ i as u32 {
						return "Data mismatch";
					}
				}
			}
		}
		"Passed"
	}
}
impl Drop for Buffer {
	fn drop(&mut self) {
		unsafe {
			LocalFree(self.0.as_ptr());
		}
	}
}

pub struct Tree(Buffer);
impl Tree {
	pub fn read() -> Option<Self> {
		let buf = Buffer::allocate(size_of::<MAC_TREE>())?;
		if !unsafe {
			request(
				c"\\\\.\\MacUsbTree",
				QUERY_USB,
				null(),
				0,
				buf.0.as_ptr(),
				size_of::<MAC_TREE>() as u32,
			)
		} {
			return None;
		}
		let tree = Self(buf);
		(tree.data().Count as usize <= tree.data().Nodes.len()).then_some(tree)
	}
	pub fn data(&self) -> &MAC_TREE {
		// SAFETY: read() fully initializes an aligned buffer owned by this
		// tree.
		unsafe { self.0.0.cast::<MAC_TREE>().as_ref() }
	}
}

const SOUND: &CStr = c"\\\\.\\MacSnd0";
pub fn mixer() -> Option<MACSND_MIXER_STATE> {
	let mut value = MACSND_MIXER_STATE::default();
	unsafe {
		request(
			SOUND,
			GET_MIXER,
			null(),
			0,
			(&raw mut value).cast(),
			size_of::<MACSND_MIXER_STATE>() as u32,
		)
	}
	.then_some(value)
}

pub fn route() -> Option<u32> {
	let mut value = 0u32;
	unsafe { request(SOUND, GET_ROUTE, null(), 0, (&raw mut value).cast(), 4) }.then_some(value)
}

pub fn set_mixer(mut value: MACSND_MIXER_STATE) -> bool {
	value.Mask = MACSND_MIX_MASTER_VOL | MACSND_MIX_MASTER_MUTE;
	unsafe {
		request(
			SOUND,
			SET_MIXER,
			(&raw const value).cast(),
			size_of::<MACSND_MIXER_STATE>() as u32,
			null_mut(),
			0,
		)
	}
}

pub fn set_route(value: u32) -> bool {
	unsafe {
		request(
			SOUND,
			SET_ROUTE,
			(&raw const value).cast(),
			4,
			null_mut(),
			0,
		)
	}
}

pub struct Screen(pub HDC);
impl Screen {
	pub fn get() -> Self {
		Self(unsafe { GetDC(null_mut()) })
	}
}
impl Drop for Screen {
	fn drop(&mut self) {
		unsafe {
			ReleaseDC(null_mut(), self.0);
		}
	}
}

pub fn gamma(factor: u8) -> Option<u32> {
	let input = if factor == 0 {
		null()
	} else {
		&raw const factor
	};
	#[cfg(feature = "smoke")]
	let result = unsafe {
		let _ = MAC_GAMMA;
		EscapeFixture(input)
	};
	#[cfg(not(feature = "smoke"))]
	let result = unsafe {
		ExtEscape(
			Screen::get().0,
			MAC_GAMMA as i32,
			(factor != 0).into(),
			input,
			0,
			null_mut(),
		)
	};
	(7..=15).contains(&result).then_some(result as u32)
}

#[repr(C)]
struct NativeString {
	length: u16,
	capacity: u16,
	data: *const u16,
}
unsafe extern "system" {
	#[cfg_attr(feature = "smoke", link_name = "FakePrivilege")]
	fn RtlAdjustPrivilege(id: u32, enable: u8, thread: u8, previous: *mut u8) -> i32;
	#[cfg_attr(feature = "smoke", link_name = "FakeQuery")]
	fn NtQuerySystemEnvironmentValue(
		key: *const NativeString,
		buf: *mut u16,
		capacity: u16,
		bytes: *mut u16,
	) -> i32;
	#[cfg_attr(feature = "smoke", link_name = "FakeSet")]
	fn NtSetSystemEnvironmentValue(key: *const NativeString, value: *const NativeString) -> i32;
}

const SYSTEM_ENVIRONMENT: u32 = 22;
struct Privilege(u8);
impl Drop for Privilege {
	fn drop(&mut self) {
		unsafe {
			RtlAdjustPrivilege(SYSTEM_ENVIRONMENT, self.0, 0, &mut 0);
		}
	}
}

pub fn default_entry(write: Option<u32>) -> Option<u32> {
	let mut previous = 0;
	if unsafe { RtlAdjustPrivilege(SYSTEM_ENVIRONMENT, 1, 0, &mut previous) } < 0 {
		return None;
	}
	let _guard = Privilege(previous);
	let name = windows_sys::w!("MACDEFAULT");
	let key = NativeString {
		length: 20,
		capacity: 22,
		data: name,
	};
	// SAFETY: NT counts UTF-16 bytes, excluding the terminator. Buffers
	// remain live for the synchronous calls. Never write another ARC key.
	if let Some(index) = write {
		if index >= MAC_ENTRIES {
			return None;
		}
		let digit = [b'0' as u16 + index as u16, 0];
		let value = NativeString {
			length: 2,
			capacity: 4,
			data: digit.as_ptr(),
		};
		return (unsafe { NtSetSystemEnvironmentValue(&key, &value) } >= 0).then_some(index);
	}
	let mut value = [0u16; 4];
	let mut bytes = 0;
	if unsafe { NtQuerySystemEnvironmentValue(&key, value.as_mut_ptr(), 8, &mut bytes) } < 0
		|| bytes < 2
	{
		return None;
	}
	let index = u32::from(value[0]).checked_sub('0' as u32)?;
	(index < MAC_ENTRIES).then_some(index)
}
