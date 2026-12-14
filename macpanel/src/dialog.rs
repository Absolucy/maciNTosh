// SPDX-License-Identifier: GPL-2.0-only
//! Common controls v4 layouts. Modern property sheets append fields NT4 lacks.
use crate::sdk::{CLASSIC, PSH_PROPSHEETPAGE, PSH_USEICONID, TBM_GETPOS, TBM_SETPOS, TBM_SETRANGE};
use core::{
	ffi::{CStr, c_char},
	fmt::{self, Write},
	mem::size_of,
};
use windows_sys::Win32::{
	Foundation::{HINSTANCE, HWND, RECT},
	Graphics::Gdi::HDC,
	UI::WindowsAndMessaging::{
		GetDlgItem, GetDlgItemTextA, MB_ICONEXCLAMATION, MessageBoxA, SendDlgItemMessageA,
		SetDlgItemTextA,
	},
};

#[repr(C)]
pub struct AppletInfo {
	pub icon: u32,
	pub name: u32,
	pub description: u32,
	pub data: isize,
}

type Proc = unsafe extern "system" fn(HWND, u32, usize, isize) -> isize;
#[repr(C)]
pub struct Page {
	size: u32,
	flags: u32,
	module: HINSTANCE,
	template: usize,
	icon: usize,
	title: usize,
	proc: Proc,
	pub param: isize,
	callback: usize,
	parent: usize,
}
impl Page {
	pub fn new(module: HINSTANCE, id: u32, proc: Proc, param: isize) -> Self {
		Self {
			size: size_of::<Self>() as u32,
			flags: 0,
			module,
			template: id as usize,
			icon: 0,
			title: 0,
			proc,
			param,
			callback: 0,
			parent: 0,
		}
	}
}

#[repr(C)]
pub struct Sheet {
	size: u32,
	flags: u32,
	owner: HWND,
	module: HINSTANCE,
	icon: usize,
	caption: *const c_char,
	count: u32,
	start: usize,
	pages: *const Page,
	callback: usize,
}

#[repr(C)]
pub struct Notify {
	from: HWND,
	id: usize,
	pub code: i32,
}

#[repr(C)]
pub struct DrawItem {
	header: [u32; 5],
	item: HWND,
	pub dc: HDC,
	pub rect: RECT,
	data: usize,
}

#[cfg(target_pointer_width = "32")]
const _: () = {
	assert!(size_of::<Page>() == crate::sdk::ABI_PAGE as usize);
	assert!(size_of::<Sheet>() == crate::sdk::ABI_SHEET as usize);
	assert!(size_of::<DrawItem>() == crate::sdk::ABI_DRAW as usize);
	assert!(size_of::<AppletInfo>() == crate::sdk::ABI_CPL as usize);
};

unsafe extern "system" {
	fn InitCommonControls();
	fn PropertySheetA(sheet: *const Sheet) -> isize;
	fn EnableWindow(window: HWND, enable: i32) -> i32;
	#[cfg_attr(target_pointer_width = "32", link_name = "SetWindowLongA")]
	fn SetWindowLongPtrA(window: HWND, index: i32, value: isize) -> isize;
	#[cfg_attr(target_pointer_width = "32", link_name = "GetWindowLongA")]
	fn GetWindowLongPtrA(window: HWND, index: i32) -> isize;
}

impl Sheet {
	pub unsafe fn show(owner: HWND, module: HINSTANCE, pages: &[Page]) -> i32 {
		let sheet = Self {
			size: size_of::<Self>() as u32,
			flags: PSH_PROPSHEETPAGE | PSH_USEICONID,
			owner,
			module,
			icon: CLASSIC as usize,
			caption: c"Macintosh Properties".as_ptr(),
			count: pages.len() as u32,
			start: 0,
			pages: pages.as_ptr(),
			callback: 0,
		};
		// SAFETY: caller supplies live page descriptors for the modal lifetime.
		unsafe {
			InitCommonControls();
			PropertySheetA(&sheet) as i32
		}
	}
}

// Driver strings are bounded ANSI byte arrays and may lack a terminator.
pub fn bytes(input: &[c_char]) -> &[u8] {
	// SAFETY: Windows char and u8 have identical layout and all bit patterns
	// are valid.
	let raw = unsafe { core::slice::from_raw_parts(input.as_ptr().cast::<u8>(), input.len()) };
	raw.split(|&b| b == 0).next().unwrap_or_default()
}

/// Fixed-size ANSI buffer with a reserved trailing zero.
pub struct Text<const N: usize = 512> {
	buf: [u8; N],
	len: usize,
}
impl<const N: usize> Text<N> {
	pub fn new() -> Self {
		Self {
			buf: [0; N],
			len: 0,
		}
	}
	pub fn push(&mut self, bytes: &[u8]) {
		let n = bytes.len().min(N - 1 - self.len);
		self.buf[self.len..self.len + n].copy_from_slice(&bytes[..n]);
		self.len += n;
	}
	pub fn ptr(&self) -> *const u8 {
		self.buf.as_ptr()
	}
}
impl<const N: usize> Write for Text<N> {
	fn write_str(&mut self, s: &str) -> fmt::Result {
		self.push(s.as_bytes());
		Ok(())
	}
}

const USER_OFFSET: i32 = (2 * size_of::<isize>()) as i32;

#[derive(Clone, Copy)]
#[repr(transparent)]
pub struct Dialog(pub HWND);
impl Dialog {
	pub fn store_context(self, ctx: isize) {
		unsafe {
			SetWindowLongPtrA(self.0, USER_OFFSET, ctx);
		}
	}
	pub fn context(self) -> isize {
		unsafe { GetWindowLongPtrA(self.0, USER_OFFSET) }
	}
	pub fn apply_result(self, ok: bool) {
		unsafe {
			SetWindowLongPtrA(self.0, 0, (!ok) as isize);
		}
	}
	pub fn error(self, message: &CStr) {
		unsafe {
			MessageBoxA(
				self.0,
				message.as_ptr().cast(),
				c"Macintosh".as_ptr().cast(),
				MB_ICONEXCLAMATION,
			);
		}
	}
	pub fn send(self, id: u32, msg: u32, w: usize, l: isize) -> isize {
		unsafe { SendDlgItemMessageA(self.0, id as i32, msg, w, l) }
	}
	pub fn add(self, id: u32, msg: u32, s: &[u8]) {
		let mut buf = Text::<160>::new();
		buf.push(s);
		self.send(id, msg, 0, buf.ptr() as isize);
	}
	pub fn enable(self, id: u32, enabled: bool) {
		unsafe {
			EnableWindow(GetDlgItem(self.0, id as i32), enabled.into());
		}
	}
	pub fn slider(self, id: u32) -> u32 {
		self.send(id, TBM_GETPOS, 0, 0) as u32
	}
	pub fn range(self, id: u32, low: u16, high: u16, value: u32) {
		self.send(id, TBM_SETRANGE, 1, low as isize | ((high as isize) << 16));
		self.send(id, TBM_SETPOS, 1, value as isize);
	}
	pub fn text(self, id: u32, s: &str) {
		self.raw(id, s.as_bytes())
	}
	pub fn raw(self, id: u32, s: &[u8]) {
		let mut buf = Text::<512>::new();
		buf.push(s);
		unsafe {
			SetDlgItemTextA(self.0, id as i32, buf.ptr());
		}
	}
	pub fn format(self, id: u32, args: fmt::Arguments) {
		let mut buf = Text::<512>::new();
		let _ = buf.write_fmt(args);
		unsafe {
			SetDlgItemTextA(self.0, id as i32, buf.ptr());
		}
	}
	pub fn input(self, id: u32, buf: &mut [u8]) -> &[u8] {
		let n = unsafe { GetDlgItemTextA(self.0, id as i32, buf.as_mut_ptr(), buf.len() as i32) };
		&buf[..n as usize]
	}
}
