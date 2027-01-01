// SPDX-License-Identifier: GPL-2.0-only

//! Native PowerPC fast paths for hot exports in x86 `ntdll.dll`,
//! `msvcrt.dll`, and `kernel32.dll`.
//!
//! Group A exports emit short inline PPC blocks directly into `JitCache`.
//! Group B memory and string routines emit pure-leaf PPC routines into one
//! persistent executable page (`LeafLibrary`), invoked from `JitCache` via
//! `bctrl` with `r14..r31` and `LR` preserved so bad-pointer faults unwind
//! cleanly to the x86 export entry address.
//! Group C heap exports guard XP SP1 `HEAP` invariants and dispatch through
//! `..wowppc_fast_heap` straight into native PowerPC `ntdll.dll`.

extern crate alloc;

use crate::{
	cpu::{
		CpuState, Memory,
		fpu::{FpuState, TAG_EMPTY, TAG_VALID, TAG_ZERO},
	},
	jit::{
		EXIT_INTERPRET, FaultEntry,
		compile::{CompiledBlockBuf, DispatchFixup},
		ppc::{
			BO_FALSE, BO_TRUE, CR0_EQ, CR0_GT, CR0_LT, PpcEmitter, R_CPU, R_EAX, R_EDX, R_ESP,
			R_EXIT, R_FSBASE, R_S0, R_S1, R_S2, R_S3, R_S4, R_S5, R_S6, R_S7, R_S8, R_S9, R_ZERO,
		},
	},
};
use alloc::vec::Vec;
use core::{mem::offset_of, ops::Range};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FastDll {
	Ntdll,
	Msvcrt,
	Kernel32,
}

impl FastDll {
	#[must_use]
	pub fn from_utf16_basename(name: &[u16]) -> Option<Self> {
		let eq = |lit: &[u8]| {
			name.len() == lit.len()
				&& name
					.iter()
					.zip(lit)
					.all(|(&c, &b)| c <= 0x7F && (c as u8).to_ascii_lowercase() == b)
		};
		if eq(b"ntdll.dll") {
			Some(Self::Ntdll)
		} else if eq(b"msvcrt.dll") {
			Some(Self::Msvcrt)
		} else if eq(b"kernel32.dll") {
			Some(Self::Kernel32)
		} else {
			None
		}
	}

	#[must_use]
	pub fn match_export(self, name: &[u8], include_heap: bool) -> Option<FastExport> {
		match self {
			Self::Ntdll => match name {
				b"memcpy" | b"memmove" => Some(FastExport::Memcpy),
				b"memset" => Some(FastExport::Memset),
				b"memcmp" => Some(FastExport::Memcmp),
				b"memchr" => Some(FastExport::Memchr),
				b"strlen" => Some(FastExport::Strlen),
				b"strcmp" => Some(FastExport::Strcmp),
				b"strncmp" => Some(FastExport::Strncmp),
				b"strcpy" => Some(FastExport::Strcpy),
				b"strchr" => Some(FastExport::Strchr),
				b"strrchr" => Some(FastExport::Strrchr),
				b"wcslen" => Some(FastExport::Wcslen),
				b"wcscmp" => Some(FastExport::Wcscmp),
				b"wcsncmp" => Some(FastExport::Wcsncmp),
				b"wcscpy" => Some(FastExport::Wcscpy),
				b"wcschr" => Some(FastExport::Wcschr),
				b"RtlMoveMemory" => Some(FastExport::RtlMoveMemory),
				b"RtlZeroMemory" => Some(FastExport::RtlZeroMemory),
				b"RtlFillMemory" => Some(FastExport::RtlFillMemory),
				b"RtlFillMemoryUlong" => Some(FastExport::RtlFillMemoryUlong),
				b"RtlCompareMemory" => Some(FastExport::RtlCompareMemory),
				b"RtlCompareMemoryUlong" => Some(FastExport::RtlCompareMemoryUlong),
				b"RtlGetLastWin32Error" => Some(FastExport::RtlGetLastWin32Error),
				b"RtlSetLastWin32Error" => Some(FastExport::RtlSetLastWin32Error),
				b"RtlEnterCriticalSection" => Some(FastExport::RtlEnterCriticalSection),
				b"RtlLeaveCriticalSection" => Some(FastExport::RtlLeaveCriticalSection),
				b"RtlTryEnterCriticalSection" => Some(FastExport::RtlTryEnterCriticalSection),
				b"RtlFirstEntrySList" => Some(FastExport::RtlFirstEntrySList),
				b"RtlAllocateHeap" if include_heap => Some(FastExport::RtlAllocateHeap),
				b"RtlFreeHeap" if include_heap => Some(FastExport::RtlFreeHeap),
				b"RtlReAllocateHeap" if include_heap => Some(FastExport::RtlReAllocateHeap),
				b"RtlSizeHeap" if include_heap => Some(FastExport::RtlSizeHeap),
				b"RtlLockHeap" if include_heap => Some(FastExport::RtlLockHeap),
				b"RtlUnlockHeap" if include_heap => Some(FastExport::RtlUnlockHeap),
				b"RtlGetUserInfoHeap" if include_heap => Some(FastExport::RtlGetUserInfoHeap),
				b"RtlSetUserValueHeap" if include_heap => Some(FastExport::RtlSetUserValueHeap),
				b"RtlSetUserFlagsHeap" if include_heap => Some(FastExport::RtlSetUserFlagsHeap),
				_ => None,
			},
			// Exclude locale-sensitive CRT functions like _stricmp.
			Self::Msvcrt => match name {
				b"memcpy" | b"memmove" => Some(FastExport::Memcpy),
				b"memset" => Some(FastExport::Memset),
				b"memcmp" => Some(FastExport::Memcmp),
				b"memchr" => Some(FastExport::Memchr),
				b"strlen" => Some(FastExport::Strlen),
				b"strcmp" => Some(FastExport::Strcmp),
				b"strncmp" => Some(FastExport::Strncmp),
				b"strcpy" => Some(FastExport::Strcpy),
				b"strchr" => Some(FastExport::Strchr),
				b"strrchr" => Some(FastExport::Strrchr),
				b"wcslen" => Some(FastExport::Wcslen),
				b"wcscmp" => Some(FastExport::Wcscmp),
				b"wcsncmp" => Some(FastExport::Wcsncmp),
				b"wcscpy" => Some(FastExport::Wcscpy),
				b"wcschr" => Some(FastExport::Wcschr),
				b"_ftol" => Some(FastExport::Ftol),
				_ => None,
			},
			// Forwarded exports (EnterCriticalSection, GetLastError,
			// HeapAlloc/Free/ReAlloc/Size, RtlMoveMemory, etc.) resolve
			// straight to ntdll.dll and are skipped as forwarders here.
			Self::Kernel32 => match name {
				b"GetCurrentProcessId" => Some(FastExport::GetCurrentProcessId),
				b"GetCurrentThreadId" => Some(FastExport::GetCurrentThreadId),
				b"GetProcessHeap" => Some(FastExport::GetProcessHeap),
				b"GetTickCount" => Some(FastExport::GetTickCount),
				b"TlsGetValue" => Some(FastExport::TlsGetValue),
				b"TlsSetValue" => Some(FastExport::TlsSetValue),
				b"InterlockedIncrement" => Some(FastExport::InterlockedIncrement),
				b"InterlockedDecrement" => Some(FastExport::InterlockedDecrement),
				b"InterlockedExchange" => Some(FastExport::InterlockedExchange),
				b"InterlockedExchangeAdd" => Some(FastExport::InterlockedExchangeAdd),
				b"InterlockedCompareExchange" => Some(FastExport::InterlockedCompareExchange),
				_ => None,
			},
		}
	}
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FastExport {
	// Group A: inline PPC blocks
	RtlGetLastWin32Error,
	RtlSetLastWin32Error,
	GetCurrentProcessId,
	GetCurrentThreadId,
	GetProcessHeap,
	GetTickCount,
	TlsGetValue,
	TlsSetValue,
	InterlockedIncrement,
	InterlockedDecrement,
	InterlockedExchange,
	InterlockedExchangeAdd,
	InterlockedCompareExchange,
	RtlEnterCriticalSection,
	RtlLeaveCriticalSection,
	RtlTryEnterCriticalSection,
	RtlFirstEntrySList,
	Ftol,
	// Group B: pure-leaf PPC routines called via bctrl
	Memcpy,
	Memset,
	Memcmp,
	Memchr,
	Strlen,
	Strcmp,
	Strncmp,
	Strcpy,
	Strchr,
	Strrchr,
	Wcslen,
	Wcscmp,
	Wcsncmp,
	Wcscpy,
	Wcschr,
	RtlMoveMemory,
	RtlZeroMemory,
	RtlFillMemory,
	RtlFillMemoryUlong,
	RtlCompareMemory,
	RtlCompareMemoryUlong,
	// Group C: native PowerPC ntdll.dll heap calls via ..wowppc_fast_heap
	RtlAllocateHeap,
	RtlFreeHeap,
	RtlReAllocateHeap,
	RtlSizeHeap,
	RtlLockHeap,
	RtlUnlockHeap,
	RtlGetUserInfoHeap,
	RtlSetUserValueHeap,
	RtlSetUserFlagsHeap,
	// Group D: XP SP1 msvcrt.dll CRT heap -> native PowerPC ntdll.dll heap
	MsvcrtMalloc(u32),
	MsvcrtFree(u32),
	MsvcrtCalloc(u32),
	MsvcrtRealloc(u32),
}

/// Native PowerPC bridge entry and snapped `ntdll.dll` function descriptors
/// for Group C heap exports.
#[derive(Clone, Copy)]
pub struct FastHeapAddresses {
	pub bridge_code: u32,
	pub rtl_allocate_heap: u32,
	pub rtl_free_heap: u32,
	pub rtl_reallocate_heap: u32,
	pub rtl_size_heap: u32,
	pub rtl_lock_heap: u32,
	pub rtl_unlock_heap: u32,
	pub rtl_get_user_info_heap: u32,
	pub rtl_set_user_value_heap: u32,
	pub rtl_set_user_flags_heap: u32,
}

#[derive(Clone, Copy)]
#[repr(usize)]
enum LeafId {
	Memcpy = 0,
	Memset = 1,
	FillUlong = 2,
	Memcmp = 3,
	CompareMem = 4,
	CompareUlong = 5,
	Memchr = 6,
	Strlen = 7,
	Strcmp = 8,
	Strncmp = 9,
	Strcpy = 10,
	Strchr = 11,
	Strrchr = 12,
	Wcslen = 13,
	Wcscmp = 14,
	Wcsncmp = 15,
	Wcscpy = 16,
	Wcschr = 17,
}

const LEAF_COUNT: usize = 18;

pub struct LeafLibrary {
	pub code: Vec<u32>,
	offsets: [u32; LEAF_COUNT],
}

impl LeafLibrary {
	#[must_use]
	pub fn addresses(&self, base_va: u32) -> LeafAddresses {
		let mut addrs = [0u32; LEAF_COUNT];
		for (dst, &off) in addrs.iter_mut().zip(&self.offsets) {
			*dst = base_va.wrapping_add(off);
		}
		LeafAddresses {
			addrs,
			range: base_va..base_va.wrapping_add((self.code.len() * 4) as u32),
		}
	}
}

#[derive(Clone)]
pub struct LeafAddresses {
	addrs: [u32; LEAF_COUNT],
	pub range: Range<u32>,
}

impl LeafAddresses {
	#[inline]
	fn get(&self, id: LeafId) -> u32 {
		self.addrs[id as usize]
	}
}

/// Builds all Group B pure-leaf PowerPC routines. Every routine uses only
/// volatile GPRs `r0`, `r3..r12`, `CR0`, and `CTR`, preserving `r1`, `r2`,
/// `r13..r31`, and `LR` so hardware faults unwind to the calling `bctrl`.
#[must_use]
pub fn build_leaf_library() -> LeafLibrary {
	let mut em = PpcEmitter::new();
	let mut offsets = [0u32; LEAF_COUNT];

	type LeafEmitter = (LeafId, fn(&mut PpcEmitter));
	let emitters: [LeafEmitter; LEAF_COUNT] = [
		(LeafId::Memcpy, emit_leaf_memcpy),
		(LeafId::Memset, emit_leaf_memset),
		(LeafId::FillUlong, emit_leaf_fill_ulong),
		(LeafId::Memcmp, emit_leaf_memcmp),
		(LeafId::CompareMem, emit_leaf_compare_mem),
		(LeafId::CompareUlong, emit_leaf_compare_ulong),
		(LeafId::Memchr, emit_leaf_memchr),
		(LeafId::Strlen, emit_leaf_strlen),
		(LeafId::Strcmp, emit_leaf_strcmp),
		(LeafId::Strncmp, emit_leaf_strncmp),
		(LeafId::Strcpy, emit_leaf_strcpy),
		(LeafId::Strchr, emit_leaf_strchr),
		(LeafId::Strrchr, emit_leaf_strrchr),
		(LeafId::Wcslen, emit_leaf_wcslen),
		(LeafId::Wcscmp, emit_leaf_wcscmp),
		(LeafId::Wcsncmp, emit_leaf_wcsncmp),
		(LeafId::Wcscpy, emit_leaf_wcscpy),
		(LeafId::Wcschr, emit_leaf_wcschr),
	];

	for (id, build) in emitters {
		offsets[id as usize] = em.byte_offset();
		build(&mut em);
	}
	if em.len() & 1 != 0 {
		em.nop();
	}

	LeafLibrary {
		code: em.code,
		offsets,
	}
}

/// Emits `(dst, src, len) -> dst` with overlap-safe forward/backward copy.
fn emit_leaf_memcpy(em: &mut PpcEmitter) {
	em.mr(R_S9, R_S0); // save dst for return value
	em.cmpwi(R_S2, 0);
	let zero_len = em.beq_placeholder();
	em.cmpw(R_S0, R_S1);
	let same_ptr = em.beq_placeholder();

	// Backward copy only when dst > src and (dst - src) < len (unsigned).
	em.sub(R_S3, R_S0, R_S1);
	em.cmplw(R_S3, R_S2);
	let backward = em.blt_placeholder();

	// --- Forward copy ---
	em.cmplwi(R_S2, 16);
	let fwd_bytes = em.blt_placeholder();
	em.xor(R_S3, R_S0, R_S1);
	em.andi_dot(R_S3, R_S3, 3);
	let fwd_misaligned = em.bne_placeholder();

	// Align dst (and therefore src) to 4 bytes with 0..3 head bytes.
	let fwd_head = em.len();
	em.andi_dot(R_S3, R_S0, 3);
	let fwd_aligned = em.beq_placeholder();
	em.lbz(R_S4, R_S1, 0);
	em.stb(R_S4, R_S0, 0);
	em.addi(R_S0, R_S0, 1);
	em.addi(R_S1, R_S1, 1);
	em.addi(R_S2, R_S2, -1);
	em.b_to(fwd_head);

	em.patch_here(fwd_aligned);
	// 16-byte unrolled aligned word copy.
	em.srwi(R_S3, R_S2, 4);
	em.cmpwi(R_S3, 0);
	let fwd_skip16 = em.beq_placeholder();
	em.mtctr(R_S3);
	let fwd16 = em.len();
	em.lwz(R_S4, R_S1, 0);
	em.lwz(R_S5, R_S1, 4);
	em.lwz(R_S6, R_S1, 8);
	em.lwz(R_S7, R_S1, 12);
	em.stw(R_S4, R_S0, 0);
	em.stw(R_S5, R_S0, 4);
	em.stw(R_S6, R_S0, 8);
	em.stw(R_S7, R_S0, 12);
	em.addi(R_S1, R_S1, 16);
	em.addi(R_S0, R_S0, 16);
	em.bdnz_to(fwd16);
	em.andi_dot(R_S2, R_S2, 15);

	em.patch_here(fwd_skip16);
	// Remaining 0..3 aligned words.
	em.srwi(R_S3, R_S2, 2);
	em.cmpwi(R_S3, 0);
	let fwd_skip4 = em.beq_placeholder();
	em.mtctr(R_S3);
	let fwd4 = em.len();
	em.lwz(R_S4, R_S1, 0);
	em.stw(R_S4, R_S0, 0);
	em.addi(R_S1, R_S1, 4);
	em.addi(R_S0, R_S0, 4);
	em.bdnz_to(fwd4);
	em.andi_dot(R_S2, R_S2, 3);

	em.patch_here(fwd_skip4);
	em.cmpwi(R_S2, 0);
	let fwd_done = em.beq_placeholder();

	em.patch_here(fwd_bytes);
	em.patch_here(fwd_misaligned);
	em.mtctr(R_S2);
	let fwd1 = em.len();
	em.lbz(R_S4, R_S1, 0);
	em.stb(R_S4, R_S0, 0);
	em.addi(R_S1, R_S1, 1);
	em.addi(R_S0, R_S0, 1);
	em.bdnz_to(fwd1);
	let fwd_ret = em.b_placeholder();

	// --- Backward copy ---
	em.patch_here(backward);
	em.add(R_S0, R_S0, R_S2);
	em.add(R_S1, R_S1, R_S2);
	em.cmplwi(R_S2, 16);
	let bwd_bytes = em.blt_placeholder();
	em.xor(R_S3, R_S0, R_S1);
	em.andi_dot(R_S3, R_S3, 3);
	let bwd_misaligned = em.bne_placeholder();

	let bwd_tail = em.len();
	em.andi_dot(R_S3, R_S0, 3);
	let bwd_aligned = em.beq_placeholder();
	em.addi(R_S0, R_S0, -1);
	em.addi(R_S1, R_S1, -1);
	em.lbz(R_S4, R_S1, 0);
	em.stb(R_S4, R_S0, 0);
	em.addi(R_S2, R_S2, -1);
	em.b_to(bwd_tail);

	em.patch_here(bwd_aligned);
	em.srwi(R_S3, R_S2, 4);
	em.cmpwi(R_S3, 0);
	let bwd_skip16 = em.beq_placeholder();
	em.mtctr(R_S3);
	let bwd16 = em.len();
	em.addi(R_S1, R_S1, -16);
	em.addi(R_S0, R_S0, -16);
	em.lwz(R_S4, R_S1, 12);
	em.lwz(R_S5, R_S1, 8);
	em.lwz(R_S6, R_S1, 4);
	em.lwz(R_S7, R_S1, 0);
	em.stw(R_S4, R_S0, 12);
	em.stw(R_S5, R_S0, 8);
	em.stw(R_S6, R_S0, 4);
	em.stw(R_S7, R_S0, 0);
	em.bdnz_to(bwd16);
	em.andi_dot(R_S2, R_S2, 15);

	em.patch_here(bwd_skip16);
	em.srwi(R_S3, R_S2, 2);
	em.cmpwi(R_S3, 0);
	let bwd_skip4 = em.beq_placeholder();
	em.mtctr(R_S3);
	let bwd4 = em.len();
	em.addi(R_S1, R_S1, -4);
	em.addi(R_S0, R_S0, -4);
	em.lwz(R_S4, R_S1, 0);
	em.stw(R_S4, R_S0, 0);
	em.bdnz_to(bwd4);
	em.andi_dot(R_S2, R_S2, 3);

	em.patch_here(bwd_skip4);
	em.cmpwi(R_S2, 0);
	let bwd_done = em.beq_placeholder();

	em.patch_here(bwd_bytes);
	em.patch_here(bwd_misaligned);
	em.mtctr(R_S2);
	let bwd1 = em.len();
	em.addi(R_S1, R_S1, -1);
	em.addi(R_S0, R_S0, -1);
	em.lbz(R_S4, R_S1, 0);
	em.stb(R_S4, R_S0, 0);
	em.bdnz_to(bwd1);

	em.patch_here(zero_len);
	em.patch_here(same_ptr);
	em.patch_here(fwd_done);
	em.patch_here(fwd_ret);
	em.patch_here(bwd_done);
	em.mr(R_S0, R_S9);
	em.blr();
}

/// Emits `(dst, byte_val, len) -> dst`.
fn emit_leaf_memset(em: &mut PpcEmitter) {
	em.mr(R_S9, R_S0);
	em.cmpwi(R_S2, 0);
	let zero_len = em.beq_placeholder();
	em.rlwinm(R_S1, R_S1, 0, 24, 31);
	em.cmplwi(R_S2, 16);
	let short = em.blt_placeholder();

	// Replicate byte across all 4 lanes.
	em.rlwimi(R_S1, R_S1, 8, 16, 23);
	em.rlwimi(R_S1, R_S1, 16, 0, 15);

	let head = em.len();
	em.andi_dot(R_S3, R_S0, 3);
	let aligned = em.beq_placeholder();
	em.stb(R_S1, R_S0, 0);
	em.addi(R_S0, R_S0, 1);
	em.addi(R_S2, R_S2, -1);
	em.b_to(head);

	em.patch_here(aligned);
	em.srwi(R_S3, R_S2, 4);
	em.cmpwi(R_S3, 0);
	let skip16 = em.beq_placeholder();
	em.mtctr(R_S3);
	let loop16 = em.len();
	em.stw(R_S1, R_S0, 0);
	em.stw(R_S1, R_S0, 4);
	em.stw(R_S1, R_S0, 8);
	em.stw(R_S1, R_S0, 12);
	em.addi(R_S0, R_S0, 16);
	em.bdnz_to(loop16);
	em.andi_dot(R_S2, R_S2, 15);

	em.patch_here(skip16);
	em.srwi(R_S3, R_S2, 2);
	em.cmpwi(R_S3, 0);
	let skip4 = em.beq_placeholder();
	em.mtctr(R_S3);
	let loop4 = em.len();
	em.stw(R_S1, R_S0, 0);
	em.addi(R_S0, R_S0, 4);
	em.bdnz_to(loop4);
	em.andi_dot(R_S2, R_S2, 3);

	em.patch_here(skip4);
	em.cmpwi(R_S2, 0);
	let done = em.beq_placeholder();

	em.patch_here(short);
	em.mtctr(R_S2);
	let loop1 = em.len();
	em.stb(R_S1, R_S0, 0);
	em.addi(R_S0, R_S0, 1);
	em.bdnz_to(loop1);

	em.patch_here(zero_len);
	em.patch_here(done);
	em.mr(R_S0, R_S9);
	em.blr();
}

/// Emits `RtlFillMemoryUlong(dst, len_bytes, pattern)`.
fn emit_leaf_fill_ulong(em: &mut PpcEmitter) {
	em.srwi(R_S1, R_S1, 2);
	em.cmpwi(R_S1, 0);
	let empty = em.beq_placeholder();
	em.andi_dot(R_S3, R_S0, 3);
	let unaligned = em.bne_placeholder();

	em.srwi(R_S3, R_S1, 2);
	em.cmpwi(R_S3, 0);
	let skip4 = em.beq_placeholder();
	em.mtctr(R_S3);
	let loop16 = em.len();
	em.stw(R_S2, R_S0, 0);
	em.stw(R_S2, R_S0, 4);
	em.stw(R_S2, R_S0, 8);
	em.stw(R_S2, R_S0, 12);
	em.addi(R_S0, R_S0, 16);
	em.bdnz_to(loop16);
	em.andi_dot(R_S1, R_S1, 3);

	em.patch_here(skip4);
	em.cmpwi(R_S1, 0);
	let done = em.beq_placeholder();
	em.mtctr(R_S1);
	let tail4 = em.len();
	em.stw(R_S2, R_S0, 0);
	em.addi(R_S0, R_S0, 4);
	em.bdnz_to(tail4);
	let fin = em.b_placeholder();

	em.patch_here(unaligned);
	em.srwi(R_S4, R_S2, 8);
	em.srwi(R_S5, R_S2, 16);
	em.srwi(R_S6, R_S2, 24);
	em.mtctr(R_S1);
	let loop_b = em.len();
	em.stb(R_S2, R_S0, 0);
	em.stb(R_S4, R_S0, 1);
	em.stb(R_S5, R_S0, 2);
	em.stb(R_S6, R_S0, 3);
	em.addi(R_S0, R_S0, 4);
	em.bdnz_to(loop_b);

	em.patch_here(empty);
	em.patch_here(done);
	em.patch_here(fin);
	em.blr();
}

/// Emits `memcmp(a, b, len) -> -1 | 0 | 1` (unsigned byte order).
fn emit_leaf_memcmp(em: &mut PpcEmitter) {
	em.cmpwi(R_S2, 0);
	let empty = em.beq_placeholder();
	em.cmplwi(R_S2, 8);
	let short = em.blt_placeholder();
	em.or(R_S3, R_S0, R_S1);
	em.andi_dot(R_S3, R_S3, 3);
	let unaligned = em.bne_placeholder();

	em.srwi(R_S3, R_S2, 2);
	em.mtctr(R_S3);
	let loop4 = em.len();
	em.lwz(R_S4, R_S0, 0);
	em.lwz(R_S5, R_S1, 0);
	em.cmpw(R_S4, R_S5);
	let word_diff = em.bne_placeholder();
	em.addi(R_S0, R_S0, 4);
	em.addi(R_S1, R_S1, 4);
	em.bdnz_to(loop4);
	em.andi_dot(R_S2, R_S2, 3);
	let equal_after_words = em.beq_placeholder();
	let to_bytes = em.b_placeholder();

	em.patch_here(word_diff);
	em.li(R_S2, 4);

	em.patch_here(short);
	em.patch_here(unaligned);
	em.patch_here(to_bytes);
	em.mtctr(R_S2);
	let loop1 = em.len();
	em.lbz(R_S4, R_S0, 0);
	em.lbz(R_S5, R_S1, 0);
	em.cmpw(R_S4, R_S5);
	let diff = em.bne_placeholder();
	em.addi(R_S0, R_S0, 1);
	em.addi(R_S1, R_S1, 1);
	em.bdnz_to(loop1);

	em.patch_here(empty);
	em.patch_here(equal_after_words);
	em.li(R_S0, 0);
	em.blr();

	em.patch_here(diff);
	em.cmplw(R_S4, R_S5);
	em.li(R_S0, -1);
	let lt = em.blt_placeholder();
	em.li(R_S0, 1);
	em.patch_here(lt);
	em.blr();
}

/// Emits `RtlCompareMemory(a, b, len) -> matching_prefix_bytes`.
fn emit_leaf_compare_mem(em: &mut PpcEmitter) {
	em.mr(R_S9, R_S0);
	em.cmpwi(R_S2, 0);
	let empty = em.beq_placeholder();
	em.cmplwi(R_S2, 8);
	let short = em.blt_placeholder();
	em.or(R_S3, R_S0, R_S1);
	em.andi_dot(R_S3, R_S3, 3);
	let unaligned = em.bne_placeholder();

	em.srwi(R_S3, R_S2, 2);
	em.mtctr(R_S3);
	let loop4 = em.len();
	em.lwz(R_S4, R_S0, 0);
	em.lwz(R_S5, R_S1, 0);
	em.cmpw(R_S4, R_S5);
	let word_diff = em.bne_placeholder();
	em.addi(R_S0, R_S0, 4);
	em.addi(R_S1, R_S1, 4);
	em.bdnz_to(loop4);
	em.andi_dot(R_S2, R_S2, 3);
	let done_words = em.beq_placeholder();
	let to_bytes = em.b_placeholder();

	em.patch_here(word_diff);
	em.li(R_S2, 4);

	em.patch_here(short);
	em.patch_here(unaligned);
	em.patch_here(to_bytes);
	em.mtctr(R_S2);
	let loop1 = em.len();
	em.lbz(R_S4, R_S0, 0);
	em.lbz(R_S5, R_S1, 0);
	em.cmpw(R_S4, R_S5);
	let diff = em.bne_placeholder();
	em.addi(R_S0, R_S0, 1);
	em.addi(R_S1, R_S1, 1);
	em.bdnz_to(loop1);

	em.patch_here(empty);
	em.patch_here(done_words);
	em.patch_here(diff);
	em.sub(R_S0, R_S0, R_S9);
	em.blr();
}

/// Emits `RtlCompareMemoryUlong(src, len_bytes, pattern) -> matching_bytes`.
fn emit_leaf_compare_ulong(em: &mut PpcEmitter) {
	em.mr(R_S9, R_S0);
	em.srwi(R_S1, R_S1, 2);
	em.cmpwi(R_S1, 0);
	let empty = em.beq_placeholder();
	em.mtctr(R_S1);
	em.andi_dot(R_S3, R_S0, 3);
	let unaligned = em.bne_placeholder();

	let loop4 = em.len();
	em.lwz(R_S4, R_S0, 0);
	em.cmpw(R_S4, R_S2);
	let diff_a = em.bne_placeholder();
	em.addi(R_S0, R_S0, 4);
	em.bdnz_to(loop4);
	let done_a = em.b_placeholder();

	em.patch_here(unaligned);
	let loop_u = em.len();
	em.lbz(R_S4, R_S0, 0);
	em.lbz(R_S5, R_S0, 1);
	em.rlwimi(R_S4, R_S5, 8, 16, 23);
	em.lbz(R_S5, R_S0, 2);
	em.rlwimi(R_S4, R_S5, 16, 8, 15);
	em.lbz(R_S5, R_S0, 3);
	em.rlwimi(R_S4, R_S5, 24, 0, 7);
	em.cmpw(R_S4, R_S2);
	let diff_u = em.bne_placeholder();
	em.addi(R_S0, R_S0, 4);
	em.bdnz_to(loop_u);

	em.patch_here(empty);
	em.patch_here(diff_a);
	em.patch_here(done_a);
	em.patch_here(diff_u);
	em.sub(R_S0, R_S0, R_S9);
	em.blr();
}

/// Emits `memchr(ptr, ch, len) -> ptr | 0`.
fn emit_leaf_memchr(em: &mut PpcEmitter) {
	em.cmpwi(R_S2, 0);
	let empty = em.beq_placeholder();
	em.rlwinm(R_S1, R_S1, 0, 24, 31);
	em.mtctr(R_S2);
	let scan = em.len();
	em.lbz(R_S3, R_S0, 0);
	em.cmpw(R_S3, R_S1);
	let found = em.beq_placeholder();
	em.addi(R_S0, R_S0, 1);
	em.bdnz_to(scan);

	em.patch_here(empty);
	em.li(R_S0, 0);
	em.patch_here(found);
	em.blr();
}

/// Emits `strlen(s) -> len` using a 4-byte SWAR zero-byte scan once aligned.
fn emit_leaf_strlen(em: &mut PpcEmitter) {
	em.mr(R_S9, R_S0);
	let head = em.len();
	em.andi_dot(R_S1, R_S0, 3);
	let aligned = em.beq_placeholder();
	em.lbz(R_S2, R_S0, 0);
	em.cmpwi(R_S2, 0);
	let done_head = em.beq_placeholder();
	em.addi(R_S0, R_S0, 1);
	em.b_to(head);

	em.patch_here(aligned);
	em.li32(R_S5, 0x0101_0101);
	em.li32(R_S6, 0x8080_8080);
	let word_loop = em.len();
	em.lwz(R_S2, R_S0, 0);
	em.sub(R_S3, R_S2, R_S5);
	em.andc(R_S3, R_S3, R_S2);
	em.and_dot(R_S3, R_S3, R_S6);
	let has_zero = em.bne_placeholder();
	em.addi(R_S0, R_S0, 4);
	em.b_to(word_loop);

	em.patch_here(has_zero);
	let tail = em.len();
	em.lbz(R_S2, R_S0, 0);
	em.cmpwi(R_S2, 0);
	let done_tail = em.beq_placeholder();
	em.addi(R_S0, R_S0, 1);
	em.b_to(tail);

	em.patch_here(done_head);
	em.patch_here(done_tail);
	em.sub(R_S0, R_S0, R_S9);
	em.blr();
}

/// Emits `strcmp(a, b) -> -1 | 0 | 1` (unsigned byte order).
fn emit_leaf_strcmp(em: &mut PpcEmitter) {
	em.or(R_S2, R_S0, R_S1);
	em.andi_dot(R_S2, R_S2, 3);
	let byte_path = em.bne_placeholder();

	em.li32(R_S5, 0x0101_0101);
	em.li32(R_S6, 0x8080_8080);
	let word_loop = em.len();
	em.lwz(R_S2, R_S0, 0);
	em.lwz(R_S3, R_S1, 0);
	em.cmpw(R_S2, R_S3);
	let word_diff = em.bne_placeholder();
	em.sub(R_S4, R_S2, R_S5);
	em.andc(R_S4, R_S4, R_S2);
	em.and_dot(R_S4, R_S4, R_S6);
	let word_eq_nul = em.bne_placeholder();
	em.addi(R_S0, R_S0, 4);
	em.addi(R_S1, R_S1, 4);
	em.b_to(word_loop);

	em.patch_here(byte_path);
	em.patch_here(word_diff);
	let byte_loop = em.len();
	em.lbz(R_S2, R_S0, 0);
	em.lbz(R_S3, R_S1, 0);
	em.cmpw(R_S2, R_S3);
	let diff = em.bne_placeholder();
	em.cmpwi(R_S2, 0);
	let equal = em.beq_placeholder();
	em.addi(R_S0, R_S0, 1);
	em.addi(R_S1, R_S1, 1);
	em.b_to(byte_loop);

	em.patch_here(word_eq_nul);
	em.patch_here(equal);
	em.li(R_S0, 0);
	em.blr();

	em.patch_here(diff);
	em.cmplw(R_S2, R_S3);
	em.li(R_S0, -1);
	let lt = em.blt_placeholder();
	em.li(R_S0, 1);
	em.patch_here(lt);
	em.blr();
}

/// Emits `strncmp(a, b, n) -> -1 | 0 | 1`.
fn emit_leaf_strncmp(em: &mut PpcEmitter) {
	em.cmpwi(R_S2, 0);
	let empty = em.beq_placeholder();
	em.mtctr(R_S2);
	let scan = em.len();
	em.lbz(R_S3, R_S0, 0);
	em.lbz(R_S4, R_S1, 0);
	em.cmpw(R_S3, R_S4);
	let diff = em.bne_placeholder();
	em.cmpwi(R_S3, 0);
	let nul = em.beq_placeholder();
	em.addi(R_S0, R_S0, 1);
	em.addi(R_S1, R_S1, 1);
	em.bdnz_to(scan);

	em.patch_here(empty);
	em.patch_here(nul);
	em.li(R_S0, 0);
	em.blr();

	em.patch_here(diff);
	em.cmplw(R_S3, R_S4);
	em.li(R_S0, -1);
	let lt = em.blt_placeholder();
	em.li(R_S0, 1);
	em.patch_here(lt);
	em.blr();
}

/// Emits `strcpy(dst, src) -> dst`.
fn emit_leaf_strcpy(em: &mut PpcEmitter) {
	em.mr(R_S9, R_S0);
	em.or(R_S2, R_S0, R_S1);
	em.andi_dot(R_S2, R_S2, 3);
	let byte_path = em.bne_placeholder();

	em.li32(R_S5, 0x0101_0101);
	em.li32(R_S6, 0x8080_8080);
	let word_loop = em.len();
	em.lwz(R_S2, R_S1, 0);
	em.sub(R_S3, R_S2, R_S5);
	em.andc(R_S3, R_S3, R_S2);
	em.and_dot(R_S3, R_S3, R_S6);
	let has_zero = em.bne_placeholder();
	em.stw(R_S2, R_S0, 0);
	em.addi(R_S0, R_S0, 4);
	em.addi(R_S1, R_S1, 4);
	em.b_to(word_loop);

	em.patch_here(byte_path);
	em.patch_here(has_zero);
	let byte_loop = em.len();
	em.lbz(R_S2, R_S1, 0);
	em.stb(R_S2, R_S0, 0);
	em.cmpwi(R_S2, 0);
	let done = em.beq_placeholder();
	em.addi(R_S0, R_S0, 1);
	em.addi(R_S1, R_S1, 1);
	em.b_to(byte_loop);

	em.patch_here(done);
	em.mr(R_S0, R_S9);
	em.blr();
}

/// Emits `strchr(s, ch) -> ptr | 0`.
fn emit_leaf_strchr(em: &mut PpcEmitter) {
	em.rlwinm(R_S1, R_S1, 0, 24, 31);
	let scan = em.len();
	em.lbz(R_S2, R_S0, 0);
	em.cmpw(R_S2, R_S1);
	let found = em.beq_placeholder();
	em.cmpwi(R_S2, 0);
	let not_found = em.beq_placeholder();
	em.addi(R_S0, R_S0, 1);
	em.b_to(scan);

	em.patch_here(not_found);
	em.li(R_S0, 0);
	em.patch_here(found);
	em.blr();
}

/// Emits `strrchr(s, ch) -> last_ptr | 0`.
fn emit_leaf_strrchr(em: &mut PpcEmitter) {
	em.rlwinm(R_S1, R_S1, 0, 24, 31);
	em.li(R_S3, 0);
	let scan = em.len();
	em.lbz(R_S2, R_S0, 0);
	em.cmpw(R_S2, R_S1);
	let skip = em.bne_placeholder();
	em.mr(R_S3, R_S0);
	em.patch_here(skip);
	em.cmpwi(R_S2, 0);
	let done = em.beq_placeholder();
	em.addi(R_S0, R_S0, 1);
	em.b_to(scan);

	em.patch_here(done);
	em.mr(R_S0, R_S3);
	em.blr();
}

/// Emits `wcslen(s) -> u16_count`.
fn emit_leaf_wcslen(em: &mut PpcEmitter) {
	em.mr(R_S9, R_S0);
	em.andi_dot(R_S1, R_S0, 1);
	let unaligned = em.bne_placeholder();

	let loop_a = em.len();
	em.lhz(R_S2, R_S0, 0);
	em.cmpwi(R_S2, 0);
	let done_a = em.beq_placeholder();
	em.addi(R_S0, R_S0, 2);
	em.b_to(loop_a);

	em.patch_here(unaligned);
	let loop_u = em.len();
	em.lbz(R_S2, R_S0, 0);
	em.lbz(R_S3, R_S0, 1);
	em.or_dot(R_S2, R_S2, R_S3);
	let done_u = em.beq_placeholder();
	em.addi(R_S0, R_S0, 2);
	em.b_to(loop_u);

	em.patch_here(done_a);
	em.patch_here(done_u);
	em.sub(R_S0, R_S0, R_S9);
	em.srwi(R_S0, R_S0, 1);
	em.blr();
}

/// Emits `wcscmp(a, b) -> a_ch - b_ch` (unsigned `u16` difference).
fn emit_leaf_wcscmp(em: &mut PpcEmitter) {
	em.or(R_S2, R_S0, R_S1);
	em.andi_dot(R_S2, R_S2, 1);
	let unaligned = em.bne_placeholder();

	let loop_a = em.len();
	em.lhz(R_S2, R_S0, 0);
	em.lhz(R_S3, R_S1, 0);
	em.cmpw(R_S2, R_S3);
	let diff_a = em.bne_placeholder();
	em.cmpwi(R_S2, 0);
	let eq_a = em.beq_placeholder();
	em.addi(R_S0, R_S0, 2);
	em.addi(R_S1, R_S1, 2);
	em.b_to(loop_a);

	em.patch_here(unaligned);
	let loop_u = em.len();
	em.lbz(R_S2, R_S0, 0);
	em.lbz(R_S4, R_S0, 1);
	em.rlwimi(R_S2, R_S4, 8, 16, 23);
	em.lbz(R_S3, R_S1, 0);
	em.lbz(R_S4, R_S1, 1);
	em.rlwimi(R_S3, R_S4, 8, 16, 23);
	em.cmpw(R_S2, R_S3);
	let diff_u = em.bne_placeholder();
	em.cmpwi(R_S2, 0);
	let eq_u = em.beq_placeholder();
	em.addi(R_S0, R_S0, 2);
	em.addi(R_S1, R_S1, 2);
	em.b_to(loop_u);

	em.patch_here(eq_a);
	em.patch_here(eq_u);
	em.li(R_S0, 0);
	em.blr();

	em.patch_here(diff_a);
	em.patch_here(diff_u);
	em.sub(R_S0, R_S2, R_S3);
	em.blr();
}

/// Emits `wcsncmp(a, b, n) -> a_ch - b_ch`.
fn emit_leaf_wcsncmp(em: &mut PpcEmitter) {
	em.cmpwi(R_S2, 0);
	let empty = em.beq_placeholder();
	em.mtctr(R_S2);
	em.or(R_S3, R_S0, R_S1);
	em.andi_dot(R_S3, R_S3, 1);
	let unaligned = em.bne_placeholder();

	let loop_a = em.len();
	em.lhz(R_S3, R_S0, 0);
	em.lhz(R_S4, R_S1, 0);
	em.cmpw(R_S3, R_S4);
	let diff_a = em.bne_placeholder();
	em.cmpwi(R_S3, 0);
	let eq_a = em.beq_placeholder();
	em.addi(R_S0, R_S0, 2);
	em.addi(R_S1, R_S1, 2);
	em.bdnz_to(loop_a);
	let done_a = em.b_placeholder();

	em.patch_here(unaligned);
	let loop_u = em.len();
	em.lbz(R_S3, R_S0, 0);
	em.lbz(R_S5, R_S0, 1);
	em.rlwimi(R_S3, R_S5, 8, 16, 23);
	em.lbz(R_S4, R_S1, 0);
	em.lbz(R_S5, R_S1, 1);
	em.rlwimi(R_S4, R_S5, 8, 16, 23);
	em.cmpw(R_S3, R_S4);
	let diff_u = em.bne_placeholder();
	em.cmpwi(R_S3, 0);
	let eq_u = em.beq_placeholder();
	em.addi(R_S0, R_S0, 2);
	em.addi(R_S1, R_S1, 2);
	em.bdnz_to(loop_u);

	em.patch_here(empty);
	em.patch_here(eq_a);
	em.patch_here(done_a);
	em.patch_here(eq_u);
	em.li(R_S0, 0);
	em.blr();

	em.patch_here(diff_a);
	em.patch_here(diff_u);
	em.sub(R_S0, R_S3, R_S4);
	em.blr();
}

/// Emits `wcscpy(dst, src) -> dst`.
fn emit_leaf_wcscpy(em: &mut PpcEmitter) {
	em.mr(R_S9, R_S0);
	em.or(R_S2, R_S0, R_S1);
	em.andi_dot(R_S2, R_S2, 1);
	let unaligned = em.bne_placeholder();

	let loop_a = em.len();
	em.lhz(R_S2, R_S1, 0);
	em.sth(R_S2, R_S0, 0);
	em.cmpwi(R_S2, 0);
	let done_a = em.beq_placeholder();
	em.addi(R_S0, R_S0, 2);
	em.addi(R_S1, R_S1, 2);
	em.b_to(loop_a);

	em.patch_here(unaligned);
	let loop_u = em.len();
	em.lbz(R_S2, R_S1, 0);
	em.lbz(R_S3, R_S1, 1);
	em.stb(R_S2, R_S0, 0);
	em.stb(R_S3, R_S0, 1);
	em.or_dot(R_S2, R_S2, R_S3);
	let done_u = em.beq_placeholder();
	em.addi(R_S0, R_S0, 2);
	em.addi(R_S1, R_S1, 2);
	em.b_to(loop_u);

	em.patch_here(done_a);
	em.patch_here(done_u);
	em.mr(R_S0, R_S9);
	em.blr();
}

/// Emits `wcschr(s, ch) -> ptr | 0`.
fn emit_leaf_wcschr(em: &mut PpcEmitter) {
	em.rlwinm(R_S1, R_S1, 0, 16, 31);
	em.andi_dot(R_S2, R_S0, 1);
	let unaligned = em.bne_placeholder();

	let loop_a = em.len();
	em.lhz(R_S2, R_S0, 0);
	em.cmpw(R_S2, R_S1);
	let found_a = em.beq_placeholder();
	em.cmpwi(R_S2, 0);
	let none_a = em.beq_placeholder();
	em.addi(R_S0, R_S0, 2);
	em.b_to(loop_a);

	em.patch_here(unaligned);
	let loop_u = em.len();
	em.lbz(R_S2, R_S0, 0);
	em.lbz(R_S3, R_S0, 1);
	em.rlwimi(R_S2, R_S3, 8, 16, 23);
	em.cmpw(R_S2, R_S1);
	let found_u = em.beq_placeholder();
	em.cmpwi(R_S2, 0);
	let none_u = em.beq_placeholder();
	em.addi(R_S0, R_S0, 2);
	em.b_to(loop_u);

	em.patch_here(none_a);
	em.patch_here(none_u);
	em.li(R_S0, 0);
	em.patch_here(found_a);
	em.patch_here(found_u);
	em.blr();
}

struct StubBuilder {
	entry_eip: u32,
	em: PpcEmitter,
	faults: Vec<FaultEntry>,
	cold_exits: Vec<crate::jit::ppc::BranchFixup>,
}

impl StubBuilder {
	fn new(entry_eip: u32) -> Self {
		Self {
			entry_eip,
			em: PpcEmitter::new(),
			faults: Vec::new(),
			cold_exits: Vec::new(),
		}
	}

	fn fault(&mut self) {
		self.faults.push(FaultEntry {
			ppc_pc: self.em.byte_offset(),
			x86_eip: self.entry_eip,
		});
	}

	fn guard_aligned(&mut self, reg: u8) {
		self.em.andi_dot(R_ZERO, reg, 3);
		let bail = self.em.bne_placeholder();
		self.cold_exits.push(bail);
	}

	fn finish(mut self, dispatch: DispatchFixup) -> CompiledBlockBuf {
		let cold_offset = self.em.len();
		if !self.cold_exits.is_empty() {
			for br in self.cold_exits {
				self.em.patch_here(br);
			}
			self.em.li32(R_S0, self.entry_eip);
			self.em.li(R_S1, EXIT_INTERPRET as i16);
			self.em.li(R_S2, 0);
			self.em.blr();
		}
		CompiledBlockBuf {
			entry_eip: self.entry_eip,
			end_eip: self.entry_eip.wrapping_add(1),
			code: self.em.code,
			cold_offset,
			faults: self.faults,
			chain_slots: Vec::new(),
			dispatch: Some(dispatch),
			ic_slot: None,
			carry_fixups: Vec::new(),
		}
	}

	fn emit_return(&mut self, pop_bytes: i16) -> DispatchFixup {
		self.em.addi(R_ESP, R_ESP, 4 + pop_bytes);
		let word = self.em.len();
		self.em.nop();
		DispatchFixup {
			word,
			is_return: true,
		}
	}

	/// Calls a pure-leaf routine taking `nargs` stack arguments (`1..=3`),
	/// optionally reordering `[esp+8]`/`[esp+12]` or passing a constant 0.
	fn emit_leaf_call(
		&mut self,
		target: u32,
		arg_map: LeafArgs,
		write_eax: bool,
		pop_bytes: i16,
	) -> DispatchFixup {
		self.guard_aligned(R_ESP);
		match arg_map {
			LeafArgs::One => {
				self.fault();
				self.em.lwz(R_S0, R_ESP, 4);
			}
			LeafArgs::Two => {
				self.fault();
				self.em.lwz(R_S0, R_ESP, 4);
				self.fault();
				self.em.lwz(R_S1, R_ESP, 8);
			}
			LeafArgs::Three => {
				self.fault();
				self.em.lwz(R_S0, R_ESP, 4);
				self.fault();
				self.em.lwz(R_S1, R_ESP, 8);
				self.fault();
				self.em.lwz(R_S2, R_ESP, 12);
			}
			LeafArgs::RtlZero => {
				// RtlZeroMemory(dst, len) -> leaf_memset(dst, 0, len)
				self.fault();
				self.em.lwz(R_S0, R_ESP, 4);
				self.em.li(R_S1, 0);
				self.fault();
				self.em.lwz(R_S2, R_ESP, 8);
			}
			LeafArgs::RtlFill => {
				// RtlFillMemory(dst, len, byte) -> leaf_memset(dst, byte, len)
				self.fault();
				self.em.lwz(R_S0, R_ESP, 4);
				self.fault();
				self.em.lwz(R_S2, R_ESP, 8);
				self.fault();
				self.em.lwz(R_S1, R_ESP, 12);
			}
		}
		self.em.li32(R_S8, target);
		self.em.mtctr(R_S8);
		self.fault();
		self.em.bctrl();
		self.em.mtlr(R_EXIT);
		self.fault();
		self.em.lwz(R_S1, R_ESP, 0);
		if write_eax {
			self.em.mr(R_EAX, R_S0);
		}
		self.em.mr(R_S0, R_S1);
		self.emit_return(pop_bytes)
	}

	/// Guards XP SP1 `HEAP` compatibility invariants on `R_S0` (`HeapHandle`)
	/// and `R_S1` (`Flags`, when `has_flags_arg` is true). Clobbers only
	/// `R_S5`, `R_S6`, `R_ZERO`, and `CR0`, leaving `R_S0..R_S4` intact.
	fn emit_heap_invariants(&mut self, has_flags_arg: bool) {
		// XP SP1 32-bit HEAP layout offsets (verified identical on x86 and
		// PPC):   +0x08 Signature (0xEEFFEEFF)
		//   +0x0C Flags
		//   +0x10 ForceFlags
		//   +0x38 TagEntries
		//   +0x174 PseudoTagEntries
		//   +0x57C CommitRoutine
		//   +0x586 FrontEndHeapType (0 = none, 1 = lookaside, 2 = LFH)
		// Bits 17..30 (0x7FFE_0000) cover HEAP_DEBUG_FLAGS | HEAP_TAG_MASK.
		const HEAP_SIGNATURE: u32 = 0xEEFF_EEFF;
		const HEAP_OFF_SIGNATURE: i16 = 0x08;
		const HEAP_OFF_FLAGS: i16 = 0x0C;
		const HEAP_OFF_FORCE_FLAGS: i16 = 0x10;
		const HEAP_OFF_TAG_ENTRIES: i16 = 0x38;
		const HEAP_OFF_PSEUDO_TAG_ENTRIES: i16 = 0x174;
		const HEAP_OFF_COMMIT_ROUTINE: i16 = 0x57C;
		const HEAP_OFF_FRONTEND_TYPE: i16 = 0x586;

		// Reject NULL or unaligned HeapHandle before touching heap fields.
		self.em.cmpwi(R_S0, 0);
		let null_heap = self.em.beq_placeholder();
		self.cold_exits.push(null_heap);
		self.guard_aligned(R_S0);

		// Check Signature first so bogus pointers bail before probing +0x57C.
		self.fault();
		self.em.lwz(R_S5, R_S0, HEAP_OFF_SIGNATURE);
		self.em.li32(R_S6, HEAP_SIGNATURE);
		self.em.cmpw(R_S5, R_S6);
		let bad_sig = self.em.bne_placeholder();
		self.cold_exits.push(bad_sig);

		// Bail on custom x86 CommitRoutine callbacks.
		self.fault();
		self.em.lwz(R_S5, R_S0, HEAP_OFF_COMMIT_ROUTINE);
		self.em.cmpwi(R_S5, 0);
		let has_commit = self.em.bne_placeholder();
		self.cold_exits.push(has_commit);

		// Bail on LFH (FrontEndHeapType == 2), which reads x86
		// RtlpHeapMaxAffinity.
		self.fault();
		self.em.lbz(R_S5, R_S0, HEAP_OFF_FRONTEND_TYPE);
		self.em.cmplwi(R_S5, 1);
		let is_lfh = self.em.bc_placeholder(BO_TRUE, CR0_GT);
		self.cold_exits.push(is_lfh);

		// Bail on debug, page-heap, tracing, or tagging flags.
		self.fault();
		self.em.lwz(R_S5, R_S0, HEAP_OFF_FORCE_FLAGS);
		if has_flags_arg {
			self.em.or(R_S5, R_S5, R_S1);
		} else {
			self.fault();
			self.em.lwz(R_S6, R_S0, HEAP_OFF_FLAGS);
			self.em.or(R_S5, R_S5, R_S6);
		}
		self.em.andis_dot(R_ZERO, R_S5, 0x7FFE);
		let debug_or_tag = self.em.bne_placeholder();
		self.cold_exits.push(debug_or_tag);

		// Bail when per-heap tag or pseudo-tag tables are active.
		self.fault();
		self.em.lwz(R_S5, R_S0, HEAP_OFF_TAG_ENTRIES);
		self.em.cmpwi(R_S5, 0);
		let has_tags = self.em.bne_placeholder();
		self.cold_exits.push(has_tags);

		self.fault();
		self.em.lwz(R_S5, R_S0, HEAP_OFF_PSEUDO_TAG_ENTRIES);
		self.em.cmpwi(R_S5, 0);
		let has_pseudo = self.em.bne_placeholder();
		self.cold_exits.push(has_pseudo);
	}

	/// Guards XP SP1 `HEAP` compatibility invariants and dispatches through
	/// `..wowppc_fast_heap` straight to native PPC `ntdll!Rtl*Heap`.
	///
	/// Register contract on entry to `..wowppc_fast_heap`:
	/// - `r3..r7` (`R_S0..R_S4`): up to 5 x86 stdcall arguments
	/// - `r8` (`R_S5`): native PPC `ntdll.dll` descriptor pointer
	/// - `r9` (`R_S6`): x86 `entry_eip`
	/// - `r10` (`R_S7`): low 15 bits are bytes to pop, sign bit forces EAX = 0
	/// - `r11` (`R_S8`): x86 `ret_eip` (from `[R_ESP + 0]`)
	fn emit_native_heap_call(
		&mut self,
		bridge_code: u32,
		desc_va: u32,
		argc: u8,
		has_flags_arg: bool,
		fast_case: HeapFastCase,
	) -> DispatchFixup {
		self.guard_aligned(R_ESP);

		// RtlFreeHeap(h, flags, NULL) returns TRUE and
		// RtlReAllocateHeap(h, flags, NULL, size) returns NULL without touching
		// HeapHandle. Handle arg 2 (BaseAddress) before loading Heap fields.
		let mut ret_true_branch = None;
		match fast_case {
			HeapFastCase::None | HeapFastCase::InlineSize => {}
			HeapFastCase::FreeNullTrue => {
				self.fault();
				self.em.lwz(R_S2, R_ESP, 12);
				self.em.cmpwi(R_S2, 0);
				ret_true_branch = Some(self.em.beq_placeholder());
			}
			HeapFastCase::ReallocNullBail => {
				self.fault();
				self.em.lwz(R_S2, R_ESP, 12);
				self.em.cmpwi(R_S2, 0);
				let bail = self.em.beq_placeholder();
				self.cold_exits.push(bail);
			}
		}

		// Load arg 0 (HeapHandle) and optional arg 1 (Flags).
		self.fault();
		self.em.lwz(R_S0, R_ESP, 4);
		if has_flags_arg {
			self.fault();
			self.em.lwz(R_S1, R_ESP, 8);
		}
		self.emit_heap_invariants(has_flags_arg);

		// Load remaining arguments (r5 already loaded if FreeNullTrue /
		// ReallocNullBail).
		if argc >= 3 && matches!(fast_case, HeapFastCase::None | HeapFastCase::InlineSize) {
			self.fault();
			self.em.lwz(R_S2, R_ESP, 12);
		}
		if argc >= 4 {
			self.fault();
			self.em.lwz(R_S3, R_ESP, 16);
		}
		if argc >= 5 {
			self.fault();
			self.em.lwz(R_S4, R_ESP, 20);
		}

		// RtlSizeHeap takes no lock; regular busy blocks (non-virtual, non-LFH,
		// UnusedBytes < 0xFF) compute `(Size << 3) - UnusedBytes` right here.
		let mut inline_size_done = None;
		if matches!(fast_case, HeapFastCase::InlineSize) {
			self.em.cmplwi(R_S2, 8);
			let slow_low = self.em.blt_placeholder();
			self.em.andi_dot(R_ZERO, R_S2, 7);
			let slow_align = self.em.bne_placeholder();
			self.fault();
			self.em.lbz(R_S5, R_S2, -3);
			self.em.andi_dot(R_S5, R_S5, 0x09);
			self.em.cmplwi(R_S5, 1);
			let slow_flags = self.em.bne_placeholder();
			self.fault();
			self.em.lbz(R_S5, R_S2, -4);
			self.em.cmplwi(R_S5, 0xFE);
			let slow_seg = self.em.bc_placeholder(BO_FALSE, CR0_LT);
			self.fault();
			self.em.lbz(R_S6, R_S2, -2);
			self.em.cmplwi(R_S6, 0xFF);
			let slow_unused = self.em.beq_placeholder();
			self.fault();
			self.em.lhz(R_S7, R_S2, -8);
			self.fault();
			self.em.lwz(R_S0, R_ESP, 0);
			self.em.slwi(R_S7, R_S7, 3);
			self.em.sub(R_EAX, R_S7, R_S6);
			self.em.addi(R_ESP, R_ESP, (i16::from(argc) + 1) * 4);
			inline_size_done = Some(self.em.b_placeholder());

			self.em.patch_here(slow_low);
			self.em.patch_here(slow_align);
			self.em.patch_here(slow_flags);
			self.em.patch_here(slow_seg);
			self.em.patch_here(slow_unused);
		}

		// Load return address into r11 before entering the native call bridge.
		self.fault();
		self.em.lwz(R_S8, R_ESP, 0);
		self.em.li32(R_S5, desc_va);
		self.em.li32(R_S6, self.entry_eip);
		self.em.li(R_S7, (i16::from(argc) + 1) * 4);
		self.em.li32(R_S9, bridge_code);
		self.em.mtctr(R_S9);
		self.em.bctrl();
		self.em.mtlr(R_EXIT);

		if let Some(ret_true) = ret_true_branch {
			let skip_null = self.em.b_placeholder();
			self.em.patch_here(ret_true);
			self.fault();
			self.em.lwz(R_S0, R_ESP, 0);
			self.em.li(R_EAX, 1);
			self.em.addi(R_ESP, R_ESP, (i16::from(argc) + 1) * 4);
			self.em.patch_here(skip_null);
		}
		if let Some(done) = inline_size_done {
			self.em.patch_here(done);
		}

		let word = self.em.len();
		self.em.nop();
		DispatchFixup {
			word,
			is_return: true,
		}
	}

	fn guard_msvcrt_size(&mut self, size: u8) {
		const MAX_HEAP_REQ: u32 = 0xFFFF_FFE0;
		self.em.li32(R_S5, MAX_HEAP_REQ);
		self.em.cmplw(size, R_S5);
		let too_big = self.em.bgt_placeholder();
		self.cold_exits.push(too_big);
	}

	fn emit_msvcrt_min_size(&mut self) {
		self.em.cmpwi(R_S2, 0);
		let nz = self.em.bne_placeholder();
		self.em.li(R_S2, 1);
		self.em.patch_here(nz);
	}

	/// Fast path for retail XP SP1 `msvcrt.dll` (`TimeDateStamp 0x3d6dfa27`,
	/// `SizeOfImage 0x53000`) `malloc`/`free`/`calloc`/`realloc` on the system
	/// heap with `_newmode == 0` for allocations and resizes. Bypasses
	/// `_SEH_prolog`/`_SEH_epilog` and forwards straight to
	/// `..wowppc_fast_heap` with `cdecl` `pop_bytes = 4`.
	fn emit_msvcrt_heap_call(
		&mut self,
		msvcrt_base: u32,
		heap: &FastHeapAddresses,
		op: MsvcrtHeapOp,
	) -> DispatchFixup {
		const RVA_CRTHEAP: u32 = 0x4D3AC;
		const RVA_NEWMODE: u32 = 0x4C804;
		const HEAP_ZERO_MEMORY: i16 = 8;

		self.guard_aligned(R_ESP);
		self.fault();
		self.em.lwz(R_S2, R_ESP, 4);
		self.em.li(R_S7, 4); // cdecl: pop return address only

		let mut free_null_ret = None;
		let mut skip_newmode = None;
		let desc_va = match op {
			MsvcrtHeapOp::Malloc | MsvcrtHeapOp::Calloc => {
				if matches!(op, MsvcrtHeapOp::Calloc) {
					self.fault();
					self.em.lwz(R_S3, R_ESP, 8);
					self.em.mullw(R_S2, R_S2, R_S3);
				}
				self.guard_msvcrt_size(R_S2);
				self.emit_msvcrt_min_size();
				Some(heap.rtl_allocate_heap)
			}
			MsvcrtHeapOp::Free => {
				self.em.cmpwi(R_S2, 0);
				free_null_ret = Some(self.em.beq_placeholder());
				Some(heap.rtl_free_heap)
			}
			MsvcrtHeapOp::Realloc => {
				self.fault();
				self.em.lwz(R_S3, R_ESP, 8); // size
				self.guard_msvcrt_size(R_S3);

				// realloc(NULL, n) is malloc(n), even when n == 0. Keep
				// the selected descriptor in R_S4 across the HEAP guards.
				self.em.cmpwi(R_S2, 0);
				let non_null = self.em.bne_placeholder();
				self.em.mr(R_S2, R_S3);
				self.emit_msvcrt_min_size();
				self.em.li32(R_S4, heap.rtl_allocate_heap);
				let malloc = self.em.b_placeholder();

				// realloc(p, 0) frees p and returns NULL. Force EAX in the
				// bridge since a cache flush can bypass the rest of this stub.
				self.em.patch_here(non_null);
				self.em.cmpwi(R_S3, 0);
				let resize = self.em.bne_placeholder();
				self.em.li32(R_S4, heap.rtl_free_heap);
				self.em.li(R_S7, i16::MIN | 4);
				skip_newmode = Some(self.em.b_placeholder());

				self.em.patch_here(resize);
				self.em.li32(R_S4, heap.rtl_reallocate_heap);
				self.em.patch_here(malloc);
				None
			}
		};

		if !matches!(op, MsvcrtHeapOp::Free) {
			self.em.li32(R_S6, msvcrt_base.wrapping_add(RVA_NEWMODE));
			self.fault();
			self.em.lwz(R_S6, R_S6, 0);
			self.em.cmpwi(R_S6, 0);
			let has_newmode = self.em.bne_placeholder();
			self.cold_exits.push(has_newmode);
		}
		if let Some(free) = skip_newmode {
			self.em.patch_here(free);
		}

		// Verify __active_heap (+4 from _crtheap) == 1 (__SYSTEM_HEAP).
		self.em.li32(R_S5, msvcrt_base.wrapping_add(RVA_CRTHEAP));
		self.fault();
		self.em.lwz(R_S6, R_S5, 4);
		self.em.cmpwi(R_S6, 1);
		let not_sys_heap = self.em.bne_placeholder();
		self.cold_exits.push(not_sys_heap);

		self.fault();
		self.em.lwz(R_S0, R_S5, 0);
		let flags = if matches!(op, MsvcrtHeapOp::Calloc) {
			HEAP_ZERO_MEMORY
		} else {
			0
		};
		self.em.li(R_S1, flags);
		self.emit_heap_invariants(true);

		self.fault();
		self.em.lwz(R_S8, R_ESP, 0);
		if let Some(desc) = desc_va {
			self.em.li32(R_S5, desc);
		} else {
			self.em.mr(R_S5, R_S4);
		}
		self.em.li32(R_S6, self.entry_eip);
		self.em.li32(R_S9, heap.bridge_code);
		self.em.mtctr(R_S9);
		self.em.bctrl();
		self.em.mtlr(R_EXIT);

		if let Some(null_ret) = free_null_ret {
			let skip = self.em.b_placeholder();
			self.em.patch_here(null_ret);
			self.fault();
			self.em.lwz(R_S0, R_ESP, 0);
			self.em.addi(R_ESP, R_ESP, 4);
			self.em.patch_here(skip);
		}

		let word = self.em.len();
		self.em.nop();
		DispatchFixup {
			word,
			is_return: true,
		}
	}
}

#[derive(Clone, Copy)]
enum MsvcrtHeapOp {
	Malloc,
	Free,
	Calloc,
	Realloc,
}

#[derive(Clone, Copy)]
enum HeapFastCase {
	None,
	FreeNullTrue,
	ReallocNullBail,
	InlineSize,
}

#[derive(Clone, Copy)]
enum LeafArgs {
	One,
	Two,
	Three,
	RtlZero,
	RtlFill,
}

/// Emits a `JitCache` block implementing `kind` natively in PowerPC.
#[must_use]
pub fn compile_fast_export(
	entry_eip: u32,
	kind: FastExport,
	leaves: &LeafAddresses,
	heap: Option<&FastHeapAddresses>,
) -> CompiledBlockBuf {
	let mut s = StubBuilder::new(entry_eip);
	let dispatch = match kind {
		FastExport::RtlGetLastWin32Error => {
			s.guard_aligned(R_ESP);
			s.fault();
			s.em.lwz(R_S0, R_ESP, 0);
			s.em.lwz(R_EAX, R_FSBASE, 0x34);
			s.emit_return(0)
		}
		FastExport::RtlSetLastWin32Error => {
			s.guard_aligned(R_ESP);
			s.fault();
			s.em.lwz(R_S0, R_ESP, 0);
			s.fault();
			s.em.lwz(R_S1, R_ESP, 4);
			s.em.stw(R_S1, R_FSBASE, 0x34);
			s.emit_return(4)
		}
		FastExport::GetCurrentProcessId => {
			s.guard_aligned(R_ESP);
			s.fault();
			s.em.lwz(R_S0, R_ESP, 0);
			s.em.lwz(R_EAX, R_FSBASE, 0x20);
			s.emit_return(0)
		}
		FastExport::GetCurrentThreadId => {
			s.guard_aligned(R_ESP);
			s.fault();
			s.em.lwz(R_S0, R_ESP, 0);
			s.em.lwz(R_EAX, R_FSBASE, 0x24);
			s.emit_return(0)
		}
		FastExport::GetProcessHeap => {
			s.guard_aligned(R_ESP);
			s.fault();
			s.em.lwz(R_S0, R_ESP, 0);
			s.em.lwz(R_S1, R_FSBASE, 0x30); // TEB->ProcessEnvironmentBlock
			s.em.lwz(R_EAX, R_S1, 0x18); // PEB->ProcessHeap
			s.emit_return(0)
		}
		FastExport::GetTickCount => {
			// Read TickCountLow (0xFFFFE000) and TickCountMultiplier
			// (0xFFFFE004) directly from PPC KUSER_SHARED_DATA, avoiding two
			// 0x7FFE0000 page faults and the Tier-0 SHRD fallback on every
			// call.
			s.guard_aligned(R_ESP);
			s.fault();
			s.em.lwz(R_S0, R_ESP, 0);
			s.em.lwz(R_S1, 0, -0x2000);
			s.em.lwz(R_S2, 0, -0x1FFC);
			s.em.mullw(R_S3, R_S1, R_S2);
			s.em.mulhwu(R_S4, R_S1, R_S2);
			s.em.rlwinm(R_EAX, R_S3, 8, 24, 31);
			s.em.rlwimi(R_EAX, R_S4, 8, 0, 23);
			s.emit_return(0)
		}
		FastExport::TlsGetValue => {
			s.guard_aligned(R_ESP);
			s.fault();
			s.em.lwz(R_S1, R_ESP, 4);
			s.em.cmplwi(R_S1, 64);
			let slow = s.em.bge_placeholder();
			s.cold_exits.push(slow);
			s.fault();
			s.em.lwz(R_S0, R_ESP, 0);
			s.em.li(R_S2, 0);
			s.em.stw(R_S2, R_FSBASE, 0x34); // TlsGetValue clears LastError on hit
			s.em.slwi(R_S1, R_S1, 2);
			s.em.add(R_S1, R_FSBASE, R_S1);
			s.em.lwz(R_EAX, R_S1, 0x0E10);
			s.emit_return(4)
		}
		FastExport::TlsSetValue => {
			s.guard_aligned(R_ESP);
			s.fault();
			s.em.lwz(R_S1, R_ESP, 4);
			s.em.cmplwi(R_S1, 64);
			let slow = s.em.bge_placeholder();
			s.cold_exits.push(slow);
			s.fault();
			s.em.lwz(R_S2, R_ESP, 8);
			s.fault();
			s.em.lwz(R_S0, R_ESP, 0);
			s.em.slwi(R_S1, R_S1, 2);
			s.em.add(R_S1, R_FSBASE, R_S1);
			s.em.stw(R_S2, R_S1, 0x0E10);
			s.em.li(R_EAX, 1);
			s.emit_return(8)
		}
		FastExport::InterlockedIncrement | FastExport::InterlockedDecrement => {
			let delta = if kind == FastExport::InterlockedIncrement {
				1i16
			} else {
				-1i16
			};
			s.guard_aligned(R_ESP);
			s.fault();
			s.em.lwz(R_S1, R_ESP, 4);
			s.guard_aligned(R_S1);
			s.em.sync();
			let retry = s.em.len();
			s.fault();
			s.em.lwarx(R_S2, 0, R_S1);
			s.em.addi(R_S2, R_S2, delta);
			s.fault();
			s.em.stwcx_dot(R_S2, 0, R_S1);
			s.em.bc_to(BO_FALSE, CR0_EQ, retry);
			s.em.isync();
			s.fault();
			s.em.lwz(R_S0, R_ESP, 0);
			s.em.mr(R_EAX, R_S2);
			s.emit_return(4)
		}
		FastExport::InterlockedExchange => {
			s.guard_aligned(R_ESP);
			s.fault();
			s.em.lwz(R_S1, R_ESP, 4);
			s.guard_aligned(R_S1);
			s.fault();
			s.em.lwz(R_S2, R_ESP, 8);
			s.em.sync();
			let retry = s.em.len();
			s.fault();
			s.em.lwarx(R_S3, 0, R_S1);
			s.fault();
			s.em.stwcx_dot(R_S2, 0, R_S1);
			s.em.bc_to(BO_FALSE, CR0_EQ, retry);
			s.em.isync();
			s.fault();
			s.em.lwz(R_S0, R_ESP, 0);
			s.em.mr(R_EAX, R_S3);
			s.emit_return(8)
		}
		FastExport::InterlockedExchangeAdd => {
			s.guard_aligned(R_ESP);
			s.fault();
			s.em.lwz(R_S1, R_ESP, 4);
			s.guard_aligned(R_S1);
			s.fault();
			s.em.lwz(R_S2, R_ESP, 8);
			s.em.sync();
			let retry = s.em.len();
			s.fault();
			s.em.lwarx(R_S3, 0, R_S1);
			s.em.add(R_S4, R_S3, R_S2);
			s.fault();
			s.em.stwcx_dot(R_S4, 0, R_S1);
			s.em.bc_to(BO_FALSE, CR0_EQ, retry);
			s.em.isync();
			s.fault();
			s.em.lwz(R_S0, R_ESP, 0);
			s.em.mr(R_EAX, R_S3);
			s.emit_return(8)
		}
		FastExport::InterlockedCompareExchange => {
			// (Destination, Exchange, Comperand) -> old value
			s.guard_aligned(R_ESP);
			s.fault();
			s.em.lwz(R_S1, R_ESP, 4);
			s.guard_aligned(R_S1);
			s.fault();
			s.em.lwz(R_S2, R_ESP, 8);
			s.fault();
			s.em.lwz(R_S3, R_ESP, 12);
			s.em.sync();
			let retry = s.em.len();
			s.fault();
			s.em.lwarx(R_S4, 0, R_S1);
			s.em.cmpw(R_S4, R_S3);
			let miss = s.em.bne_placeholder();
			s.fault();
			s.em.stwcx_dot(R_S2, 0, R_S1);
			s.em.bc_to(BO_FALSE, CR0_EQ, retry);
			s.em.isync();
			s.em.patch_here(miss);
			s.fault();
			s.em.lwz(R_S0, R_ESP, 0);
			s.em.mr(R_EAX, R_S4);
			s.emit_return(12)
		}
		FastExport::RtlEnterCriticalSection => {
			s.guard_aligned(R_ESP);
			s.fault();
			s.em.lwz(R_S1, R_ESP, 4);
			s.guard_aligned(R_S1);
			s.em.addi(R_S2, R_S1, 4); // &cs->LockCount
			s.em.lwz(R_S3, R_FSBASE, 0x24); // UniqueThread
			let retry = s.em.len();
			s.fault();
			s.em.lwarx(R_S4, 0, R_S2);
			s.em.cmpwi(R_S4, -1);
			let check_rec = s.em.bne_placeholder();
			s.em.li(R_S5, 0);
			s.fault();
			s.em.stwcx_dot(R_S5, 0, R_S2);
			s.em.bc_to(BO_FALSE, CR0_EQ, retry);
			s.em.isync();
			s.fault();
			s.em.stw(R_S3, R_S1, 12); // OwningThread
			s.em.li(R_S5, 1);
			s.fault();
			s.em.stw(R_S5, R_S1, 8); // RecursionCount
			let done_fresh = s.em.b_placeholder();

			s.em.patch_here(check_rec);
			s.fault();
			s.em.lwz(R_S5, R_S1, 12);
			s.em.cmpw(R_S5, R_S3);
			let contended = s.em.bne_placeholder();
			s.cold_exits.push(contended);
			let rec_retry = s.em.len();
			s.fault();
			s.em.lwarx(R_S4, 0, R_S2);
			s.em.addi(R_S4, R_S4, 1);
			s.fault();
			s.em.stwcx_dot(R_S4, 0, R_S2);
			s.em.bc_to(BO_FALSE, CR0_EQ, rec_retry);
			s.fault();
			s.em.lwz(R_S5, R_S1, 8);
			s.em.addi(R_S5, R_S5, 1);
			s.fault();
			s.em.stw(R_S5, R_S1, 8);

			s.em.patch_here(done_fresh);
			s.fault();
			s.em.lwz(R_S0, R_ESP, 0);
			s.em.li(R_EAX, 0);
			s.emit_return(4)
		}
		FastExport::RtlLeaveCriticalSection => {
			s.guard_aligned(R_ESP);
			s.fault();
			s.em.lwz(R_S1, R_ESP, 4);
			s.guard_aligned(R_S1);
			s.fault();
			s.em.lwz(R_S3, R_S1, 8); // RecursionCount
			s.em.cmpwi(R_S3, 1);
			let not_owned = s.em.bc_placeholder(BO_TRUE, CR0_LT);
			s.cold_exits.push(not_owned);
			s.em.addi(R_S2, R_S1, 4); // &cs->LockCount
			let recursive = s.em.bc_placeholder(BO_TRUE, CR0_GT);

			// Final release (RecursionCount == 1): bail before modifying if
			// already contended; if a waiter arrives between clearing Owner and
			// stwcx., restore Owner/RecursionCount and fall back to x86.
			s.fault();
			s.em.lwz(R_S4, R_S1, 4);
			s.em.cmpwi(R_S4, 0);
			let contended = s.em.bne_placeholder();
			s.cold_exits.push(contended);
			s.fault();
			s.em.lwz(R_S6, R_S1, 12); // save original OwningThread
			s.em.li(R_S5, 0);
			s.fault();
			s.em.stw(R_S5, R_S1, 8);
			s.fault();
			s.em.stw(R_S5, R_S1, 12);
			s.em.sync();
			let rel_retry = s.em.len();
			s.fault();
			s.em.lwarx(R_S4, 0, R_S2);
			s.em.cmpwi(R_S4, 0);
			let raced = s.em.bne_placeholder();
			s.em.li(R_S5, -1);
			s.fault();
			s.em.stwcx_dot(R_S5, 0, R_S2);
			s.em.bc_to(BO_FALSE, CR0_EQ, rel_retry);
			let done_rel = s.em.b_placeholder();

			s.em.patch_here(raced);
			s.em.stw(R_S6, R_S1, 12);
			s.em.li(R_S5, 1);
			s.em.stw(R_S5, R_S1, 8);
			let raced_bail = s.em.b_placeholder();
			s.cold_exits.push(raced_bail);

			s.em.patch_here(recursive);
			s.em.addi(R_S3, R_S3, -1);
			s.fault();
			s.em.stw(R_S3, R_S1, 8);
			let rec_retry = s.em.len();
			s.fault();
			s.em.lwarx(R_S4, 0, R_S2);
			s.em.addi(R_S4, R_S4, -1);
			s.fault();
			s.em.stwcx_dot(R_S4, 0, R_S2);
			s.em.bc_to(BO_FALSE, CR0_EQ, rec_retry);

			s.em.patch_here(done_rel);
			s.fault();
			s.em.lwz(R_S0, R_ESP, 0);
			s.em.li(R_EAX, 0);
			s.emit_return(4)
		}
		FastExport::RtlTryEnterCriticalSection => {
			s.guard_aligned(R_ESP);
			s.fault();
			s.em.lwz(R_S1, R_ESP, 4);
			s.guard_aligned(R_S1);
			s.em.addi(R_S2, R_S1, 4);
			s.em.lwz(R_S3, R_FSBASE, 0x24);
			let retry = s.em.len();
			s.fault();
			s.em.lwarx(R_S4, 0, R_S2);
			s.em.cmpwi(R_S4, -1);
			let check_rec = s.em.bne_placeholder();
			s.em.li(R_S5, 0);
			s.fault();
			s.em.stwcx_dot(R_S5, 0, R_S2);
			s.em.bc_to(BO_FALSE, CR0_EQ, retry);
			s.em.isync();
			s.fault();
			s.em.stw(R_S3, R_S1, 12);
			s.em.li(R_S5, 1);
			s.fault();
			s.em.stw(R_S5, R_S1, 8);
			s.em.li(R_S6, 1);
			let done_fresh = s.em.b_placeholder();

			s.em.patch_here(check_rec);
			s.fault();
			s.em.lwz(R_S5, R_S1, 12);
			s.em.cmpw(R_S5, R_S3);
			let busy = s.em.bne_placeholder();
			let rec_retry = s.em.len();
			s.fault();
			s.em.lwarx(R_S4, 0, R_S2);
			s.em.addi(R_S4, R_S4, 1);
			s.fault();
			s.em.stwcx_dot(R_S4, 0, R_S2);
			s.em.bc_to(BO_FALSE, CR0_EQ, rec_retry);
			s.fault();
			s.em.lwz(R_S5, R_S1, 8);
			s.em.addi(R_S5, R_S5, 1);
			s.fault();
			s.em.stw(R_S5, R_S1, 8);
			s.em.li(R_S6, 1);
			let done_rec = s.em.b_placeholder();

			s.em.patch_here(busy);
			s.em.li(R_S6, 0);

			s.em.patch_here(done_fresh);
			s.em.patch_here(done_rec);
			s.fault();
			s.em.lwz(R_S0, R_ESP, 0);
			s.em.mr(R_EAX, R_S6);
			s.emit_return(4)
		}
		FastExport::RtlFirstEntrySList => {
			s.guard_aligned(R_ESP);
			s.fault();
			s.em.lwz(R_S1, R_ESP, 4);
			s.guard_aligned(R_S1);
			s.fault();
			s.em.lwz(R_S2, R_S1, 0);
			s.fault();
			s.em.lwz(R_S0, R_ESP, 0);
			s.em.mr(R_EAX, R_S2);
			s.emit_return(4)
		}
		FastExport::Ftol => {
			// `msvcrt!_ftol`: truncate ST(0) toward zero into signed 64-bit
			// EDX:EAX and pop ST(0). Pure-integer fast path covers |x| < 2^32
			// when all x87 exceptions are masked; bails to x86 _ftol otherwise.
			const FPU: i16 = offset_of!(CpuState, fpu) as i16;
			const TAGS: i16 = FPU + offset_of!(FpuState, tags) as i16;
			const CW: i16 = FPU + offset_of!(FpuState, cw) as i16;
			const TOP: i16 = FPU + offset_of!(FpuState, top) as i16;

			s.guard_aligned(R_ESP);
			s.em.lhz(R_S1, R_CPU, CW);
			s.em.andi_dot(R_S1, R_S1, 0x3F);
			s.em.cmplwi(R_S1, 0x3F);
			let unmasked = s.em.bne_placeholder();
			s.cold_exits.push(unmasked);

			s.em.lbz(R_S1, R_CPU, TOP);
			s.em.add(R_S2, R_CPU, R_S1);
			s.em.lbz(R_S3, R_S2, TAGS);

			// Load return address before mutating FPU or guest registers.
			s.fault();
			s.em.lwz(R_S0, R_ESP, 0);

			s.em.cmpwi(R_S3, TAG_ZERO as i16);
			let is_zero = s.em.beq_placeholder();
			s.em.cmpwi(R_S3, TAG_VALID as i16);
			let not_valid = s.em.bne_placeholder();
			s.cold_exits.push(not_valid);

			s.em.slwi(R_S4, R_S1, 4);
			s.em.add(R_S4, R_CPU, R_S4);
			s.em.lhz(R_S3, R_S4, FPU + 8); // sign | exp
			s.em.andi_dot(R_S5, R_S3, 0x7FFF);
			s.em.addi(R_S5, R_S5, -16383);
			s.em.cmpwi(R_S5, 0);
			let frac_only = s.em.blt_placeholder();
			s.em.cmplwi(R_S5, 31);
			let too_big = s.em.bgt_placeholder();
			s.cold_exits.push(too_big);

			s.em.lwz(R_S6, R_S4, FPU + 4); // sig_hi
			s.em.cmpwi(R_S6, 0);
			let unnormal = s.em.bge_placeholder();
			s.cold_exits.push(unnormal);

			s.em.subfic(R_S5, R_S5, 31);
			s.em.srw(R_S6, R_S6, R_S5);
			s.em.andi_dot(R_ZERO, R_S3, 0x8000);
			let neg_val = s.em.bne_placeholder();
			s.em.mr(R_EAX, R_S6);
			s.em.li(R_EDX, 0);
			let pos_done = s.em.b_placeholder();

			s.em.patch_here(neg_val);
			s.em.neg(R_EAX, R_S6);
			s.em.li(R_EDX, -1);
			let neg_done = s.em.b_placeholder();

			s.em.patch_here(is_zero);
			s.em.patch_here(frac_only);
			s.em.li(R_EAX, 0);
			s.em.li(R_EDX, 0);

			s.em.patch_here(pos_done);
			s.em.patch_here(neg_done);
			// Pop ST(0): TAGS[TOP] = TAG_EMPTY; TOP = (TOP + 1) & 7.
			s.em.li(R_S7, TAG_EMPTY as i16);
			s.em.stb(R_S7, R_S2, TAGS);
			s.em.addi(R_S1, R_S1, 1);
			s.em.andi_dot(R_S1, R_S1, 7);
			s.em.stb(R_S1, R_CPU, TOP);
			s.emit_return(0)
		}

		// Group B: cdecl / stdcall leaf helper calls
		FastExport::Memcpy => {
			s.emit_leaf_call(leaves.get(LeafId::Memcpy), LeafArgs::Three, true, 0)
		}
		FastExport::Memset => {
			s.emit_leaf_call(leaves.get(LeafId::Memset), LeafArgs::Three, true, 0)
		}
		FastExport::Memcmp => {
			s.emit_leaf_call(leaves.get(LeafId::Memcmp), LeafArgs::Three, true, 0)
		}
		FastExport::Memchr => {
			s.emit_leaf_call(leaves.get(LeafId::Memchr), LeafArgs::Three, true, 0)
		}
		FastExport::Strlen => s.emit_leaf_call(leaves.get(LeafId::Strlen), LeafArgs::One, true, 0),
		FastExport::Strcmp => s.emit_leaf_call(leaves.get(LeafId::Strcmp), LeafArgs::Two, true, 0),
		FastExport::Strncmp => {
			s.emit_leaf_call(leaves.get(LeafId::Strncmp), LeafArgs::Three, true, 0)
		}
		FastExport::Strcpy => s.emit_leaf_call(leaves.get(LeafId::Strcpy), LeafArgs::Two, true, 0),
		FastExport::Strchr => s.emit_leaf_call(leaves.get(LeafId::Strchr), LeafArgs::Two, true, 0),
		FastExport::Strrchr => {
			s.emit_leaf_call(leaves.get(LeafId::Strrchr), LeafArgs::Two, true, 0)
		}
		FastExport::Wcslen => s.emit_leaf_call(leaves.get(LeafId::Wcslen), LeafArgs::One, true, 0),
		FastExport::Wcscmp => s.emit_leaf_call(leaves.get(LeafId::Wcscmp), LeafArgs::Two, true, 0),
		FastExport::Wcsncmp => {
			s.emit_leaf_call(leaves.get(LeafId::Wcsncmp), LeafArgs::Three, true, 0)
		}
		FastExport::Wcscpy => s.emit_leaf_call(leaves.get(LeafId::Wcscpy), LeafArgs::Two, true, 0),
		FastExport::Wcschr => s.emit_leaf_call(leaves.get(LeafId::Wcschr), LeafArgs::Two, true, 0),
		FastExport::RtlMoveMemory => {
			s.emit_leaf_call(leaves.get(LeafId::Memcpy), LeafArgs::Three, false, 12)
		}
		FastExport::RtlZeroMemory => {
			s.emit_leaf_call(leaves.get(LeafId::Memset), LeafArgs::RtlZero, false, 8)
		}
		FastExport::RtlFillMemory => {
			s.emit_leaf_call(leaves.get(LeafId::Memset), LeafArgs::RtlFill, false, 12)
		}
		FastExport::RtlFillMemoryUlong => {
			s.emit_leaf_call(leaves.get(LeafId::FillUlong), LeafArgs::Three, false, 12)
		}
		FastExport::RtlCompareMemory => {
			s.emit_leaf_call(leaves.get(LeafId::CompareMem), LeafArgs::Three, true, 12)
		}
		FastExport::RtlCompareMemoryUlong => {
			s.emit_leaf_call(leaves.get(LeafId::CompareUlong), LeafArgs::Three, true, 12)
		}

		// Group C: native PowerPC ntdll.dll heap calls
		FastExport::RtlAllocateHeap
		| FastExport::RtlFreeHeap
		| FastExport::RtlReAllocateHeap
		| FastExport::RtlSizeHeap
		| FastExport::RtlLockHeap
		| FastExport::RtlUnlockHeap
		| FastExport::RtlGetUserInfoHeap
		| FastExport::RtlSetUserValueHeap
		| FastExport::RtlSetUserFlagsHeap => {
			let Some(heap) = heap else {
				let cold_offset = s.em.len();
				s.em.li32(R_S0, entry_eip);
				s.em.li(R_S1, EXIT_INTERPRET as i16);
				s.em.li(R_S2, 0);
				s.em.blr();
				return CompiledBlockBuf {
					entry_eip,
					end_eip: entry_eip.wrapping_add(1),
					code: s.em.code,
					cold_offset,
					faults: s.faults,
					chain_slots: Vec::new(),
					dispatch: None,
					ic_slot: None,
					carry_fixups: Vec::new(),
				};
			};
			let (desc, argc, has_flags, fast_case) = match kind {
				FastExport::RtlAllocateHeap => {
					(heap.rtl_allocate_heap, 3, true, HeapFastCase::None)
				}
				FastExport::RtlFreeHeap => {
					(heap.rtl_free_heap, 3, true, HeapFastCase::FreeNullTrue)
				}
				FastExport::RtlReAllocateHeap => (
					heap.rtl_reallocate_heap,
					4,
					true,
					HeapFastCase::ReallocNullBail,
				),
				FastExport::RtlSizeHeap => (heap.rtl_size_heap, 3, true, HeapFastCase::InlineSize),
				FastExport::RtlLockHeap => (heap.rtl_lock_heap, 1, false, HeapFastCase::None),
				FastExport::RtlUnlockHeap => (heap.rtl_unlock_heap, 1, false, HeapFastCase::None),
				FastExport::RtlGetUserInfoHeap => {
					(heap.rtl_get_user_info_heap, 5, true, HeapFastCase::None)
				}
				FastExport::RtlSetUserValueHeap => {
					(heap.rtl_set_user_value_heap, 4, true, HeapFastCase::None)
				}
				FastExport::RtlSetUserFlagsHeap => {
					(heap.rtl_set_user_flags_heap, 5, true, HeapFastCase::None)
				}
				_ => unreachable!(),
			};
			s.emit_native_heap_call(heap.bridge_code, desc, argc, has_flags, fast_case)
		}

		// Group D: XP SP1 msvcrt.dll CRT heap -> native PowerPC ntdll.dll heap
		FastExport::MsvcrtMalloc(base)
		| FastExport::MsvcrtFree(base)
		| FastExport::MsvcrtCalloc(base)
		| FastExport::MsvcrtRealloc(base) => {
			let Some(heap) = heap else {
				let cold_offset = s.em.len();
				s.em.li32(R_S0, entry_eip);
				s.em.li(R_S1, EXIT_INTERPRET as i16);
				s.em.li(R_S2, 0);
				s.em.blr();
				return CompiledBlockBuf {
					entry_eip,
					end_eip: entry_eip.wrapping_add(1),
					code: s.em.code,
					cold_offset,
					faults: s.faults,
					chain_slots: Vec::new(),
					dispatch: None,
					ic_slot: None,
					carry_fixups: Vec::new(),
				};
			};
			let op = match kind {
				FastExport::MsvcrtMalloc(_) => MsvcrtHeapOp::Malloc,
				FastExport::MsvcrtFree(_) => MsvcrtHeapOp::Free,
				FastExport::MsvcrtCalloc(_) => MsvcrtHeapOp::Calloc,
				FastExport::MsvcrtRealloc(_) => MsvcrtHeapOp::Realloc,
				_ => unreachable!(),
			};
			s.emit_msvcrt_heap_call(base, heap, op)
		}
	};
	s.finish(dispatch)
}

/// Maps mapped x86 export entry VAs in `ntdll.dll`, `msvcrt.dll`, and
/// `kernel32.dll` to their native fast-path stub kind.
pub struct FastExportTable {
	min_eip: u32,
	max_eip: u32,
	entries: Vec<(u32, FastExport)>,
}

impl Default for FastExportTable {
	fn default() -> Self {
		Self::new()
	}
}

impl FastExportTable {
	#[must_use]
	pub const fn new() -> Self {
		Self {
			min_eip: u32::MAX,
			max_eip: 0,
			entries: Vec::new(),
		}
	}

	#[inline]
	#[must_use]
	pub fn lookup(&self, eip: u32) -> Option<FastExport> {
		if eip < self.min_eip || eip > self.max_eip {
			return None;
		}
		let idx = self
			.entries
			.binary_search_by_key(&eip, |&(va, _)| va)
			.ok()?;
		Some(self.entries[idx].1)
	}

	#[cfg(test)]
	#[must_use]
	pub fn len(&self) -> usize {
		self.entries.len()
	}

	#[must_use]
	pub fn is_empty(&self) -> bool {
		self.entries.is_empty()
	}

	#[cfg(test)]
	pub fn insert(&mut self, eip: u32, kind: FastExport) {
		match self.entries.binary_search_by_key(&eip, |&(va, _)| va) {
			Ok(idx) => self.entries[idx].1 = kind,
			Err(idx) => self.entries.insert(idx, (eip, kind)),
		}
		self.recompute_bounds();
	}

	pub fn extend(&mut self, other: Self) {
		if other.entries.is_empty() {
			return;
		}
		self.entries.extend(other.entries);
		self.entries.sort_unstable_by_key(|&(va, _)| va);
		self.entries.dedup_by_key(|&mut (va, _)| va);
		self.recompute_bounds();
	}

	/// Scans a mapped PE32 image's export directory and registers all matching
	/// non-forwarded fast exports for `dll`. Returns the number added/updated.
	pub fn register_pe_exports(
		&mut self,
		mem: &impl Memory,
		base: u32,
		dll: FastDll,
		include_heap: bool,
	) -> usize {
		if base < 0x0001_0000 || mem.read_u16(base) != 0x5A4D {
			return 0;
		}
		let e_lfanew = mem.read_u32(base.wrapping_add(0x3C));
		if e_lfanew >= 0x1000 || mem.read_u32(base.wrapping_add(e_lfanew)) != 0x0000_4550 {
			return 0;
		}
		let opt = base.wrapping_add(e_lfanew).wrapping_add(24);
		if mem.read_u16(opt) != 0x010B || mem.read_u32(opt.wrapping_add(92)) == 0 {
			return 0;
		}
		let exp_rva = mem.read_u32(opt.wrapping_add(96));
		let exp_size = mem.read_u32(opt.wrapping_add(100));
		if exp_rva == 0 {
			return 0;
		}
		let exp = base.wrapping_add(exp_rva);
		let num_names = mem.read_u32(exp.wrapping_add(24));
		let funcs = base.wrapping_add(mem.read_u32(exp.wrapping_add(28)));
		let names = base.wrapping_add(mem.read_u32(exp.wrapping_add(32)));
		let ords = base.wrapping_add(mem.read_u32(exp.wrapping_add(36)));
		let exp_end = exp_rva.saturating_add(exp_size);

		// Match retail XP SP1 msvcrt.dll before redirecting CRT heap exports
		// using its fixed global RVAs (_crtheap, __active_heap, _newmode).
		const MSVCRT_XP_SP1_STAMP: u32 = 0x3D6D_FA27;
		const MSVCRT_XP_SP1_SIZE: u32 = 0x0005_3000;
		let xp_sp1_msvcrt_heap = dll == FastDll::Msvcrt
			&& include_heap
			&& mem.read_u32(base.wrapping_add(e_lfanew).wrapping_add(8)) == MSVCRT_XP_SP1_STAMP
			&& mem.read_u32(opt.wrapping_add(56)) == MSVCRT_XP_SP1_SIZE;

		let mut added = 0usize;
		let mut name_buf = [0u8; 64];
		for i in 0..num_names {
			let name_rva = mem.read_u32(names.wrapping_add(i.wrapping_mul(4)));
			let ptr = base.wrapping_add(name_rva);
			let mut len = 0usize;
			while len < name_buf.len() {
				let b = mem.read_u8(ptr.wrapping_add(len as u32));
				if b == 0 {
					break;
				}
				name_buf[len] = b;
				len += 1;
			}
			if len == name_buf.len() {
				continue;
			}
			let name = &name_buf[..len];
			let kind = if xp_sp1_msvcrt_heap {
				match name {
					b"malloc" => Some(FastExport::MsvcrtMalloc(base)),
					b"free" => Some(FastExport::MsvcrtFree(base)),
					b"calloc" => Some(FastExport::MsvcrtCalloc(base)),
					b"realloc" => Some(FastExport::MsvcrtRealloc(base)),
					_ => dll.match_export(name, include_heap),
				}
			} else {
				dll.match_export(name, include_heap)
			};
			let Some(kind) = kind else {
				continue;
			};
			let ord = u32::from(mem.read_u16(ords.wrapping_add(i.wrapping_mul(2))));
			let func_rva = mem.read_u32(funcs.wrapping_add(ord.wrapping_mul(4)));
			// Skip export forwarder strings inside the export directory.
			if func_rva == 0 || (func_rva >= exp_rva && func_rva < exp_end) {
				continue;
			}
			self.entries.push((base.wrapping_add(func_rva), kind));
			added += 1;
		}
		if added > 0 {
			self.entries.sort_unstable_by_key(|&(va, _)| va);
			self.entries.dedup_by_key(|&mut (va, _)| va);
			self.recompute_bounds();
		}
		added
	}

	/// Drops fast-export entries overlapping `[base, base + len)` when a module
	/// is unmapped. Ignores full-cache flush sentinels (`base == 0` or
	/// `len == u32::MAX`) so `NtFlushInstructionCache(0, 0)` never loses system
	/// DLL registrations.
	pub fn remove_range(&mut self, base: u32, len: u32) {
		if base == 0 || len == 0 || len == u32::MAX || self.entries.is_empty() {
			return;
		}
		let end = base.saturating_add(len);
		if end <= self.min_eip || base > self.max_eip {
			return;
		}
		let before = self.entries.len();
		self.entries.retain(|&(va, _)| va < base || va >= end);
		if self.entries.len() != before {
			self.recompute_bounds();
		}
	}

	fn recompute_bounds(&mut self) {
		if let (Some(&(first, _)), Some(&(last, _))) = (self.entries.first(), self.entries.last()) {
			self.min_eip = first;
			self.max_eip = last;
		} else {
			self.min_eip = u32::MAX;
			self.max_eip = 0;
		}
	}
}
