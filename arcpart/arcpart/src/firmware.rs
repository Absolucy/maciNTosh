// SPDX-License-Identifier: GPL-2.0-only
//! Calls into the ARC firmware through the system parameter block.
//!
//! Every firmware vector slot holds a pointer to an NT PPC function
//! descriptor ({code, toc}), which is exactly what a Rust fn pointer is on
//! this target, so the slots transmute straight into callable fns.
//!
//! There is deliberately no public write: the only thing arcpart writes
//! through ARC is console text, via `Console`.

use core::{ffi::c_char, mem::transmute};

const SYSTEM_BLOCK: usize = 0x8000_4000;
const SYSTEM_BLOCK_SIGNATURE: u32 = 0x5343_5241;
const FIRMWARE_VECTOR_OFFSET: usize = 0x20;
// inc/runtime.h: RUNTIME_BLOCK is 0x8000403C
const RUNTIME_POINTERS_OFFSET: usize = 0x3C;

const STDIN: u32 = 0;
const STDOUT: u32 = 1;
pub const SUCCESS: u32 = 0;

/// Slot numbers in FIRMWARE_VECTOR_TABLE (arcunin/source/arc.h).
#[derive(Clone, Copy)]
#[repr(usize)]
enum Vector {
	GetPeer = 9,
	GetChild = 10,
	GetComponent = 15,
	Open = 23,
	Close = 24,
	Read = 25,
	Write = 27,
	Seek = 28,
	GetFileInformation = 32,
}

/// A `CONFIGURATION_COMPONENT` in the firmware's device tree.
#[derive(Clone, Copy)]
pub struct Component(*const u32);

impl Component {
	/// CONFIGURATION_TYPE, the second field.
	pub fn kind(self) -> u32 {
		// SAFETY: non-null components come from the firmware tree and stay put
		unsafe { *self.0.add(1) }
	}

	pub fn key(self) -> u32 {
		// SAFETY: as above, Key is the fifth word
		unsafe { *self.0.add(4) }
	}

	pub fn child(self) -> Option<Component> {
		call_component(Vector::GetChild, self.0)
	}

	pub fn peer(self) -> Option<Component> {
		call_component(Vector::GetPeer, self.0)
	}
}

#[repr(C)]
#[derive(Default)]
struct FileInformation {
	starting_address: u64,
	ending_address: u64,
	current_position: u64,
	kind: u32,
	file_name_length: u32,
	attributes: u8,
	file_name: [u8; 32],
}

fn vector(index: Vector) -> usize {
	// SAFETY: ARC firmware owns the parameter block at this fixed address for
	// the whole lifetime of a loaded program
	unsafe {
		let table = *((SYSTEM_BLOCK + FIRMWARE_VECTOR_OFFSET) as *const usize);
		*((table + index as usize * 4) as *const usize)
	}
}

fn call_component(v: Vector, arg: *const u32) -> Option<Component> {
	// SAFETY: GetPeer and GetChild are PARC_GET_PEER/CHILD_ROUTINE
	let p = unsafe {
		let f: extern "C" fn(*const u32) -> *const u32 = transmute(vector(v));
		f(arg)
	};
	(!p.is_null()).then_some(Component(p))
}

/// Checks the parameter block signature before anything trusts it.
pub fn is_present() -> bool {
	// SAFETY: fixed firmware address, see `vector`
	unsafe { *(SYSTEM_BLOCK as *const u32) == SYSTEM_BLOCK_SIGNATURE }
}

/// Pointer `index` from the runtime pointer table (inc/runtime.h).
pub fn runtime_pointer(index: usize) -> u32 {
	// SAFETY: fixed firmware address; the table has 16 entries
	unsafe {
		let table = *((SYSTEM_BLOCK + RUNTIME_POINTERS_OFFSET) as *const usize) as *const u32;
		*table.add(index)
	}
}

/// Looks up a component by NUL-terminated ARC path.
pub fn component(path: &[u8]) -> Option<Component> {
	debug_assert_eq!(path.last(), Some(&0));
	// SAFETY: slot 15 is PARC_GET_COMPONENT_ROUTINE
	let p = unsafe {
		let f: extern "C" fn(*const c_char) -> *const u32 = transmute(vector(Vector::GetComponent));
		f(path.as_ptr().cast())
	};
	(!p.is_null()).then_some(Component(p))
}

fn console_write(bytes: &[u8]) {
	let mut count = 0u32;
	// SAFETY: slot 27 is PARC_WRITE_ROUTINE, and STDOUT is the console
	unsafe {
		let f: extern "C" fn(u32, *const u8, u32, *mut u32) -> u32 =
			transmute(vector(Vector::Write));
		f(STDOUT, bytes.as_ptr(), bytes.len() as u32, &raw mut count);
	}
}

fn read(file: u32, buffer: &mut [u8]) -> (u32, u32) {
	let mut count = 0u32;
	// SAFETY: slot 25 is PARC_READ_ROUTINE
	let status = unsafe {
		let f: extern "C" fn(u32, *mut u8, u32, *mut u32) -> u32 = transmute(vector(Vector::Read));
		f(
			file,
			buffer.as_mut_ptr(),
			buffer.len() as u32,
			&raw mut count,
		)
	};
	(status, count)
}

/// Blocks for one console byte.
pub fn read_key() -> u8 {
	let mut byte = [0u8; 1];
	loop {
		if read(STDIN, &mut byte) == (SUCCESS, 1) {
			return byte[0];
		}
	}
}

/// A device opened read-only; closed again when dropped. Read-only is the
/// only open mode arcpart ever asks for.
pub struct ReadOnly(u32);

impl ReadOnly {
	/// Opens a NUL-terminated ARC path.
	pub fn open(path: &[u8]) -> Result<Self, u32> {
		debug_assert_eq!(path.last(), Some(&0));
		const OPEN_READ_ONLY: u32 = 0;
		let mut file = 0u32;
		// SAFETY: slot 23 is PARC_OPEN_ROUTINE
		let status = unsafe {
			let f: extern "C" fn(*const c_char, u32, *mut u32) -> u32 =
				transmute(vector(Vector::Open));
			f(path.as_ptr().cast(), OPEN_READ_ONLY, &raw mut file)
		};
		match status {
			SUCCESS => Ok(Self(file)),
			error => Err(error),
		}
	}

	/// Size in bytes, from GetFileInformation's ending address.
	pub fn size(&self) -> Result<u64, u32> {
		let mut info = FileInformation::default();
		// SAFETY: slot 32 is PARC_GET_FILE_INFO_ROUTINE
		let status = unsafe {
			let f: extern "C" fn(u32, *mut FileInformation) -> u32 =
				transmute(vector(Vector::GetFileInformation));
			f(self.0, &raw mut info)
		};
		match status {
			SUCCESS => Ok(info.ending_address),
			error => Err(error),
		}
	}

	/// Reads exactly `buffer.len()` bytes at byte `offset`.
	pub fn read_at(&self, offset: u64, buffer: &mut [u8]) -> Result<(), u32> {
		let position = offset;
		// SAFETY: slot 28 is PARC_SEEK_ROUTINE; 0 is SeekAbsolute and the
		// offset is a little-endian LARGE_INTEGER, same as a u64 here
		let status = unsafe {
			let f: extern "C" fn(u32, *const u64, u32) -> u32 = transmute(vector(Vector::Seek));
			f(self.0, &raw const position, 0)
		};
		if status != SUCCESS {
			return Err(status);
		}
		match read(self.0, buffer) {
			(SUCCESS, n) if n as usize == buffer.len() => Ok(()),
			(SUCCESS, _) => Err(0),
			(error, _) => Err(error),
		}
	}
}

impl Drop for ReadOnly {
	fn drop(&mut self) {
		// SAFETY: slot 24 is PARC_CLOSE_ROUTINE
		unsafe {
			let f: extern "C" fn(u32) -> u32 = transmute(vector(Vector::Close));
			f(self.0);
		}
	}
}

/// `core::fmt` sink for the firmware console.
pub struct Console;

impl core::fmt::Write for Console {
	fn write_str(&mut self, s: &str) -> core::fmt::Result {
		console_write(s.as_bytes());
		Ok(())
	}
}

#[macro_export]
macro_rules! println {
	($($arg:tt)*) => {{
		let _ = core::fmt::Write::write_fmt(&mut $crate::firmware::Console, format_args!($($arg)*));
		let _ = core::fmt::Write::write_str(&mut $crate::firmware::Console, "\r\n");
	}};
}
