// SPDX-License-Identifier: GPL-2.0-only

use crate::nt4::imports::{CreateFileA, GetCurrentProcessId, GetTickCount, WriteFile};
use core::{
	ffi::c_void,
	fmt::{self, Write},
	ptr::null_mut,
	sync::atomic::{AtomicPtr, AtomicU32, Ordering},
};

const FILE_APPEND_DATA: u32 = 0x0000_0004;
const FILE_SHARE_READ_WRITE: u32 = 3;
const OPEN_ALWAYS: u32 = 4;
const FILE_FLAG_WRITE_THROUGH: u32 = 0x8000_0000;
const INVALID_HANDLE_VALUE: usize = usize::MAX;

static COM_HANDLE: AtomicPtr<c_void> = AtomicPtr::new(null_mut());
static LAST_DUMP_MS: AtomicU32 = AtomicU32::new(0);
static TICK_MOD: AtomicU32 = AtomicU32::new(0);

pub static AOT_ENT: AtomicU32 = AtomicU32::new(0);
pub static AOT_RET: AtomicU32 = AtomicU32::new(0);
pub static AOT_BGT: AtomicU32 = AtomicU32::new(0);
pub static AOT_BOP: AtomicU32 = AtomicU32::new(0);
pub static AOT_INT: AtomicU32 = AtomicU32::new(0);
pub static JIT_ENT: AtomicU32 = AtomicU32::new(0);
pub static JIT_CMP: AtomicU32 = AtomicU32::new(0);
pub static JIT_BOP: AtomicU32 = AtomicU32::new(0);
pub static JIT_INT: AtomicU32 = AtomicU32::new(0);
pub static JIT_CHN: AtomicU32 = AtomicU32::new(0);
pub static JIT_BGT: AtomicU32 = AtomicU32::new(0);
pub static T0_STEPS: AtomicU32 = AtomicU32::new(0);
pub static LOCK_R_Y: AtomicU32 = AtomicU32::new(0);
pub static LOCK_W_Y: AtomicU32 = AtomicU32::new(0);
pub static BOP_FAST: AtomicU32 = AtomicU32::new(0);
pub static BOP_SLOW: AtomicU32 = AtomicU32::new(0);

const HIST_LEN: usize = 64;
static HIST_EIP: [AtomicU32; HIST_LEN] = [const { AtomicU32::new(0) }; HIST_LEN];
static HIST_CNT: [AtomicU32; HIST_LEN] = [const { AtomicU32::new(0) }; HIST_LEN];

struct StackBuf<const N: usize> {
	buf: [u8; N],
	len: usize,
}

impl<const N: usize> StackBuf<N> {
	const fn new() -> Self {
		Self {
			buf: [0; N],
			len: 0,
		}
	}

	fn as_bytes(&self) -> &[u8] {
		&self.buf[..self.len]
	}
}

impl<const N: usize> Write for StackBuf<N> {
	fn write_str(&mut self, s: &str) -> fmt::Result {
		let rem = N.saturating_sub(self.len);
		let n = s.len().min(rem);
		self.buf[self.len..self.len + n].copy_from_slice(&s.as_bytes()[..n]);
		self.len += n;
		Ok(())
	}
}

fn write_com(bytes: &[u8]) {
	unsafe {
		let mut h = COM_HANDLE.load(Ordering::Acquire);
		if h.is_null() {
			let opened = CreateFileA(
				c"C:\\byond\\prof.log".as_ptr().cast::<u8>(),
				FILE_APPEND_DATA,
				FILE_SHARE_READ_WRITE,
				null_mut(),
				OPEN_ALWAYS,
				FILE_FLAG_WRITE_THROUGH,
				null_mut(),
			);
			if opened as usize == INVALID_HANDLE_VALUE || opened.is_null() {
				return;
			}
			if COM_HANDLE
				.compare_exchange(null_mut(), opened, Ordering::AcqRel, Ordering::Acquire)
				.is_ok()
			{
				h = opened;
			} else {
				h = COM_HANDLE.load(Ordering::Acquire);
			}
		}
		let mut written = 0u32;
		WriteFile(
			h,
			bytes.as_ptr(),
			bytes.len() as u32,
			&mut written,
			null_mut(),
		);
	}
}

#[inline]
pub fn sample_eip(eip: u32) {
	let idx = ((eip.wrapping_mul(0x9E37_79B1)) >> 26) as usize & (HIST_LEN - 1);
	let cur = HIST_EIP[idx].load(Ordering::Relaxed);
	if cur == eip {
		HIST_CNT[idx].fetch_add(1, Ordering::Relaxed);
	} else if cur == 0 {
		HIST_EIP[idx].store(eip, Ordering::Relaxed);
		HIST_CNT[idx].store(1, Ordering::Relaxed);
	} else {
		let c = HIST_CNT[idx].load(Ordering::Relaxed);
		if c <= 1 {
			HIST_EIP[idx].store(eip, Ordering::Relaxed);
			HIST_CNT[idx].store(1, Ordering::Relaxed);
		} else {
			HIST_CNT[idx].fetch_sub(1, Ordering::Relaxed);
		}
	}
}

pub fn log_aot_event(tag: &str, path: &[u8], alloc_base: u32, extra: u32) {
	let mut sb = StackBuf::<320>::new();
	let end = path.iter().position(|&b| b == 0).unwrap_or(path.len());
	let pstr = core::str::from_utf8(&path[..end]).unwrap_or("?");
	let pid = unsafe { GetCurrentProcessId() };
	let ms = unsafe { GetTickCount() };
	let _ = writeln!(
		sb,
		"[PROF pid={pid} t={ms}] {tag} base={alloc_base:08x} extra={extra:08x} path={pstr}\r"
	);
	write_com(sb.as_bytes());
}

#[inline]
pub fn maybe_dump() {
	let n = TICK_MOD.fetch_add(1, Ordering::Relaxed);
	if (n & 0x0FFF) != 0 {
		return;
	}
	let now = unsafe { GetTickCount() };
	let prev = LAST_DUMP_MS.load(Ordering::Relaxed);
	if now.wrapping_sub(prev) < 1000 {
		return;
	}
	if LAST_DUMP_MS
		.compare_exchange(prev, now, Ordering::AcqRel, Ordering::Relaxed)
		.is_err()
	{
		return;
	}
	dump_now(now);
}

pub fn dump_now(now: u32) {
	let mut top = [(0u32, 0u32); 4];
	for i in 0..HIST_LEN {
		let c = HIST_CNT[i].swap(0, Ordering::Relaxed);
		let e = HIST_EIP[i].load(Ordering::Relaxed);
		if c > top[3].1 {
			top[3] = (e, c);
			let mut k = 3;
			while k > 0 && top[k].1 > top[k - 1].1 {
				top.swap(k, k - 1);
				k -= 1;
			}
		}
	}
	let pid = unsafe { GetCurrentProcessId() };
	let mut sb = StackBuf::<512>::new();
	let _ = writeln!(
		sb,
		"[PROF pid={pid} t={now}] AOT(ent={} ret={} bgt={} bop={} int={}) JIT(ent={} cmp={} \
		 bop={} int={} chn={} bgt={}) T0={} LOCK(ry={} wy={}) BOP(f={} s={}) TOP={:08x}:{} \
		 {:08x}:{} {:08x}:{} {:08x}:{}\r",
		AOT_ENT.swap(0, Ordering::Relaxed),
		AOT_RET.swap(0, Ordering::Relaxed),
		AOT_BGT.swap(0, Ordering::Relaxed),
		AOT_BOP.swap(0, Ordering::Relaxed),
		AOT_INT.swap(0, Ordering::Relaxed),
		JIT_ENT.swap(0, Ordering::Relaxed),
		JIT_CMP.swap(0, Ordering::Relaxed),
		JIT_BOP.swap(0, Ordering::Relaxed),
		JIT_INT.swap(0, Ordering::Relaxed),
		JIT_CHN.swap(0, Ordering::Relaxed),
		JIT_BGT.swap(0, Ordering::Relaxed),
		T0_STEPS.swap(0, Ordering::Relaxed),
		LOCK_R_Y.swap(0, Ordering::Relaxed),
		LOCK_W_Y.swap(0, Ordering::Relaxed),
		BOP_FAST.swap(0, Ordering::Relaxed),
		BOP_SLOW.swap(0, Ordering::Relaxed),
		top[0].0,
		top[0].1,
		top[1].0,
		top[1].1,
		top[2].0,
		top[2].1,
		top[3].0,
		top[3].1,
	);
	write_com(sb.as_bytes());
}
