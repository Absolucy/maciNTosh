// SPDX-License-Identifier: GPL-2.0-only

extern crate alloc;
use super::{BUCKET, Record, Recording};
use crate::wowppc::{
	CURRENT_PROCESS, FILE_SHARE_READ, FILE_SYNCHRONOUS_IO_NONALERT, IoStatusBlock,
	OBJ_CASE_INSENSITIVE, ObjectAttributes, SYNCHRONIZE, UnicodeString, image,
	nt::{NtClose, log_hex, nt_current_teb},
};
use alloc::{format, vec::Vec};
use core::{
	arch::asm,
	ffi::c_void,
	mem::size_of_val,
	ptr::{null, null_mut},
	sync::atomic::{AtomicBool, AtomicU32, Ordering},
};

type Handle = *mut c_void;
const MAX_BYTES: u32 = 16 * 1024 * 1024;
static FILE: AtomicU32 = AtomicU32::new(0);
static BYTES: AtomicU32 = AtomicU32::new(0);
static PERIOD: AtomicU32 = AtomicU32::new(0);
static LAST: AtomicU32 = AtomicU32::new(0);
static BUSY: AtomicBool = AtomicBool::new(false);

unsafe extern "C" {
	fn NtCreateProfile(
		handle: *mut Handle,
		process: Handle,
		base: u32,
		size: u32,
		shift: u32,
		buffer: *mut AtomicU32,
		bytes: usize,
		source: u32,
		affinity: u32,
	) -> i32;
	fn NtStartProfile(handle: Handle) -> i32;
	fn NtQueryInformationProcess(
		process: Handle,
		class: u32,
		info: *mut u64,
		bytes: usize,
		returned: *mut usize,
	) -> i32;
	fn NtQueryPerformanceCounter(value: *mut u64, frequency: *mut u64) -> i32;
	fn NtCreateFile(
		handle: *mut Handle,
		access: u32,
		oa: *mut ObjectAttributes,
		iosb: *mut IoStatusBlock,
		size: *const i64,
		attributes: u32,
		share: u32,
		disposition: u32,
		options: u32,
		ea: *const c_void,
		ea_len: u32,
	) -> i32;
	fn NtWriteFile(
		handle: Handle,
		event: Handle,
		apc: Handle,
		context: Handle,
		iosb: *mut IoStatusBlock,
		buf: *const Record,
		bytes: usize,
		offset: *const i64,
		key: *const u32,
	) -> i32;
}

#[inline]
pub fn ticks() -> u32 {
	let value;
	unsafe { asm!("mftb {}", out(reg) value, options(nostack, preserves_flags)) };
	value
}

// ProcessTimes reports cumulative kernel and user times in 100 ns units.
// Call outside JIT_LOCK so no native query can stall translated threads.
pub fn cpu_ms() -> Option<(u32, u32)> {
	let mut times = [0u64; 4];
	let st = unsafe {
		NtQueryInformationProcess(
			CURRENT_PROCESS,
			4,
			times.as_mut_ptr(),
			size_of_val(&times),
			null_mut(),
		)
	};
	(st >= 0).then(|| ((times[2] / 10_000) as u32, (times[3] / 10_000) as u32))
}

fn create(pid: u32, stamp: u32) -> Result<Handle, i32> {
	let mut path: Vec<u16> = format!(r"\??\C:\WP{pid:04X}-{stamp:08X}.WPF")
		.encode_utf16()
		.collect();
	let len = (path.len() * 2) as u16;
	let mut name = UnicodeString {
		length: len,
		maximum_length: len,
		buffer: path.as_mut_ptr(),
	};
	let mut oa = ObjectAttributes {
		length: size_of::<ObjectAttributes>() as u32,
		root_directory: null_mut(),
		object_name: &mut name,
		attributes: OBJ_CASE_INSENSITIVE,
		security_descriptor: null_mut(),
		security_quality_of_service: null_mut(),
	};
	let mut iosb = IoStatusBlock {
		status: 0,
		information: 0,
	};
	let mut h = null_mut();
	// FILE_CREATE avoids truncating captures from an earlier boot.
	let status = unsafe {
		NtCreateFile(
			&mut h,
			SYNCHRONIZE | 2,
			&mut oa,
			&mut iosb,
			null(),
			0x80,
			FILE_SHARE_READ,
			2,
			FILE_SYNCHRONOUS_IO_NONALERT | 0x40,
			null(),
			0,
		)
	};
	if status < 0 { Err(status) } else { Ok(h) }
}

// The process owns the handles and the JIT cache until teardown. Never
// resize or release a live profile's buffer, even after hitting the file cap.
fn sample(base: u32, size: usize, slots: &mut Vec<AtomicU32>) -> i32 {
	let count = size.div_ceil(BUCKET);
	if slots.try_reserve_exact(count).is_err() {
		return 0xc0000017u32 as i32;
	}
	slots.resize_with(count, || AtomicU32::new(0));
	let mut h = null_mut();
	let mut status = unsafe {
		NtCreateProfile(
			&mut h,
			CURRENT_PROCESS,
			base,
			size as u32,
			BUCKET.trailing_zeros(),
			slots.as_mut_ptr(),
			count * 4,
			0,
			1,
		)
	};
	if status >= 0 {
		status = unsafe { NtStartProfile(h) };
		if status < 0 {
			unsafe { NtClose(h) };
		}
	}
	if status < 0 {
		*slots = Vec::new();
	}
	status
}

pub fn start(base: u32, size: usize, exe: u32) -> Option<Recording> {
	let mut now = 0;
	let mut hz = 0;
	if unsafe { NtQueryPerformanceCounter(&mut now, &mut hz) } < 0 || hz == 0 {
		return None;
	}
	let pid = unsafe { nt_current_teb().add(0x20).cast::<u32>().read() };
	let h = create(pid, now as u32)
		.map_err(|st| log_hex("[wowppc] profile file error", &[st as u32]))
		.ok()?;
	let mut p = Recording {
		code_base_va: base,
		..Recording::default()
	};
	let cache_status = sample(base, size, &mut p.cache);
	let native = image::allocation(start as *const () as u32);
	let native_status = native
		.as_ref()
		.map_or(-1, |range| sample(range.start, range.len(), &mut p.native));
	p.batch.push(b"WPF1", pid, exe, hz as u32);
	p.batch.push(
		b"INIT",
		cache_status as u32,
		native_status as u32,
		size as u32,
	);
	if let Some(range) = native {
		// Our own mapped PE header, including the timestamp printed by LLD
		// /map.
		let base = range.start as *const u8;
		let pe = unsafe { base.add(0x3c).cast::<u32>().read_unaligned() } as usize;
		if pe + 12 <= range.len() {
			let timestamp = unsafe { base.add(pe + 8).cast::<u32>().read_unaligned() };
			p.batch.push(b"MAP ", timestamp, range.start, range.end);
		}
	}
	super::pmu::open().append(&mut p.batch);
	p.batch.push(b"TIME", now as u32, (now >> 32) as u32, 0);
	FILE.store(h as u32, Ordering::Release);
	PERIOD.store((hz * 5) as u32, Ordering::Relaxed);
	LAST.store(now as u32, Ordering::Relaxed);
	write(&p.batch.rows);
	p.batch.rows.clear();
	Some(p)
}

// Called only outside the translation lock. One writer serializes batches
// without blocking another thread on a filesystem operation.
pub fn begin(force: bool) -> Option<u64> {
	if FILE.load(Ordering::Acquire) == 0
		|| (!force
			&& ticks().wrapping_sub(LAST.load(Ordering::Relaxed)) < PERIOD.load(Ordering::Relaxed))
	{
		return None;
	}
	if BUSY.swap(true, Ordering::Acquire) {
		return None;
	}
	let mut now = 0;
	if unsafe { NtQueryPerformanceCounter(&mut now, null_mut()) } < 0 {
		BUSY.store(false, Ordering::Release);
		return None;
	}
	LAST.store(now as u32, Ordering::Relaxed);
	Some(now)
}

pub fn write(rows: &[Record]) {
	let h = FILE.load(Ordering::Acquire) as Handle;
	let mut iosb = IoStatusBlock {
		status: 0,
		information: 0,
	};
	let len = size_of_val(rows);
	if !h.is_null() && len > 0 {
		if len as u32 > MAX_BYTES - BYTES.load(Ordering::Relaxed) {
			super::pmu::close();
			FILE.store(0, Ordering::Release);
			unsafe { NtClose(h) };
			BUSY.store(false, Ordering::Release);
			return;
		}
		let status = unsafe {
			NtWriteFile(
				h,
				null_mut(),
				null_mut(),
				null_mut(),
				&mut iosb,
				rows.as_ptr(),
				len,
				null(),
				null(),
			)
		};
		if status < 0
			|| iosb.information != len
			|| BYTES.fetch_add(len as u32, Ordering::Relaxed) + len as u32 >= MAX_BYTES
		{
			log_hex("[wowppc] profile capture stopped", &[
				status as u32,
				iosb.information as u32,
			]);
			super::pmu::close();
			FILE.store(0, Ordering::Release);
			unsafe { NtClose(h) };
		}
	}
	BUSY.store(false, Ordering::Release);
}
