// SPDX-License-Identifier: GPL-2.0-only

#[cfg(all(
	target_arch = "powerpc",
	target_os = "windows",
	not(feature = "wowppc")
))]
pub mod exports;
#[cfg(all(
	target_arch = "powerpc",
	target_os = "windows",
	not(feature = "wowppc")
))]
pub mod imports;
#[cfg(all(
	target_arch = "powerpc",
	target_os = "windows",
	feature = "profile",
	not(feature = "wowppc")
))]
pub mod profile;

use core::ffi::c_void;

pub const WX86_TIB_SIZE: u32 = 52;
pub const TEB_VDM_OFFSET: usize = 0x0F18;

pub const CONTEXT_I386: u32 = 0x0001_0000;
pub const CONTEXT_CONTROL: u32 = CONTEXT_I386 | 0x0000_0001;
pub const CONTEXT_INTEGER: u32 = CONTEXT_I386 | 0x0000_0002;
pub const CONTEXT_SEGMENTS: u32 = CONTEXT_I386 | 0x0000_0004;
pub const CONTEXT_FLOATING_POINT: u32 = CONTEXT_I386 | 0x0000_0008;
pub const CONTEXT_DEBUG_REGISTERS: u32 = CONTEXT_I386 | 0x0000_0010;

pub const BOP_UNSIMULATE: u8 = 0xFE;
pub const BOPFL_ENDCODE: u8 = 0x01;
pub const BOPFL_DIRECTCALL: u8 = 0x02;

/// Per-thread Wx86 state pointed to by `NtCurrentTeb()->Vdm` (`r13 + 0xF18`).
#[repr(C)]
pub struct Wx86Tib {
	pub size: u32,
	pub initial_pc: u32,
	pub stack_base: *mut c_void,
	pub stack_limit: *mut c_void,
	pub deallocation_stack: *mut c_void,
	pub log_flags: u32,
	pub call_bx86_eip: *mut u32,
	pub initial_sp: u32,
	pub use_known_wx86_dll: u8,
	pub emulate_initial_pc: u8,
	pub in_cpu_simulation: u8,
	pub simulation_count: u8,
	pub ole_stub_invoked: u8,
	pub initialized: u8,
	pub _pad: [u8; 2],
	pub exception_list: *mut c_void,
	pub cpu_context: *mut c_void,
	pub initial_exception_context: *mut c_void,
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct FloatingSaveArea {
	pub control_word: u32,
	pub status_word: u32,
	pub tag_word: u32,
	pub error_offset: u32,
	pub error_selector: u32,
	pub data_offset: u32,
	pub data_selector: u32,
	pub register_area: [u8; 80],
	pub cr0_npx_state: u32,
}

impl FloatingSaveArea {
	#[must_use]
	pub const fn reset() -> Self {
		Self {
			control_word: 0x027F,
			status_word: 0,
			tag_word: 0xFFFF,
			error_offset: 0,
			error_selector: 0,
			data_offset: 0,
			data_selector: 0,
			register_area: [0; 80],
			cr0_npx_state: 0,
		}
	}
}

/// 204-byte NT 4.0 x86 CONTEXT layout expected by 1996 `WX86.DLL`.
#[repr(C)]
#[derive(Clone, Copy)]
pub struct ContextWx86 {
	pub context_flags: u32,
	pub dr0: u32,
	pub dr1: u32,
	pub dr2: u32,
	pub dr3: u32,
	pub dr6: u32,
	pub dr7: u32,
	pub float_save: FloatingSaveArea,
	pub seg_gs: u32,
	pub seg_fs: u32,
	pub seg_es: u32,
	pub seg_ds: u32,
	pub edi: u32,
	pub esi: u32,
	pub ebx: u32,
	pub edx: u32,
	pub ecx: u32,
	pub eax: u32,
	pub ebp: u32,
	pub eip: u32,
	pub seg_cs: u32,
	pub eflags: u32,
	pub esp: u32,
	pub seg_ss: u32,
}

#[repr(C, packed)]
#[derive(Clone, Copy)]
pub struct BopInstr {
	pub instr1: u8,
	pub instr2: u8,
	pub bop_num: u8,
	pub flags: u8,
	pub api_num: u16,
	pub ret_size: u8,
	pub arg_size: u8,
}

#[repr(C)]
pub struct Wx86CpuHint {
	pub hint: u32,
	pub hint2: usize,
}

const _: () = {
	#[cfg(target_pointer_width = "32")]
	assert!(core::mem::size_of::<Wx86Tib>() == 52);
	assert!(core::mem::size_of::<FloatingSaveArea>() == 112);
	assert!(core::mem::size_of::<ContextWx86>() == 204);
	assert!(core::mem::size_of::<BopInstr>() == 8);
};
