// SPDX-License-Identifier: GPL-2.0-only
//! Native NT 4.0 Macintosh Control Panel. The modal sheet owns all per-window
//! state.
#![no_std]

mod devices;
mod dialog;
mod pages;
mod usb;

#[allow(
	non_camel_case_types,
	non_snake_case,
	dead_code,
	clippy::upper_case_acronyms
)]
mod sdk {
	include!(concat!(env!("OUT_DIR"), "/bindings.rs"));
}

use crate::{
	dialog::{Dialog, Page, Sheet},
	sdk::{
		ACTION, CLASSIC, CPL_DBLCLK, CPL_GETCOUNT, CPL_INIT, CPL_INQUIRE, ENTRIES, FIRMWARE,
		GENERAL, KEYLIST, MAC_INFO, MACSND_MIXER_STATE, MONITOR, MUTED, OUTPUT, PATCHES,
		PSM_CHANGED, PSN_APPLY, SOUND, STARTUP, TESTS, USB, VALUE,
	},
};
use core::{
	cell::Cell,
	ffi::c_void,
	ptr::null_mut,
	sync::atomic::{AtomicPtr, Ordering},
};
use windows_sys::Win32::{
	Foundation::{HINSTANCE, HWND},
	System::Threading::ExitProcess,
	UI::WindowsAndMessaging::{
		BN_CLICKED, CBN_SELCHANGE, EN_CHANGE, GetParent, IsWindowVisible, LB_GETCURSEL,
		LBN_SELCHANGE, SendMessageA, WM_COMMAND, WM_DRAWITEM, WM_HSCROLL, WM_INITDIALOG, WM_NOTIFY,
		WM_TIMER,
	},
};

static INSTANCE: AtomicPtr<c_void> = AtomicPtr::new(null_mut());
const PAGE_COUNT: usize = (TESTS - GENERAL + 1) as usize;

struct Panel {
	info: MAC_INFO,
	connected: bool,
	mixer: Cell<MACSND_MIXER_STATE>,
	route: Cell<u32>,
}

// Win32 can re-enter a dialog procedure during SendMessage. Keep only shared
// references in the callbacks, with independent dirty flags for each page.
struct Context<'a> {
	panel: &'a Panel,
	id: u32,
	dirty: Cell<bool>,
}

impl Context<'_> {
	fn apply(&self, h: Dialog) -> bool {
		if !self.dirty.get() {
			return true;
		}
		let ok = match self.id {
			MONITOR => devices::gamma(h.slider(sdk::CURVE) as u8).is_some(),
			SOUND => pages::apply_sound(h, self.panel),
			STARTUP => {
				let index = h.send(ENTRIES, LB_GETCURSEL, 0, 0) as u32;
				index < self.panel.info.Firmware.Count
					&& devices::default_entry(Some(index)).is_some()
			}
			_ => true,
		};
		if ok {
			self.dirty.set(false);
		} else if self.id == STARTUP {
			h.error(c"Cannot save the ARC startup entry. Check your system environment privilege and the ARC disk.");
		} else {
			h.error(c"The driver could not apply these settings.");
		}
		ok
	}

	fn command(&self, h: Dialog, id: u32, event: u32) -> bool {
		match (self.id, id, event) {
			(USB, ACTION, BN_CLICKED) => usb::show(h),
			(TESTS, ACTION, BN_CLICKED) => pages::diagnostics(h),
			(MONITOR, ACTION, BN_CLICKED) => pages::display_properties(h),
			(SOUND, ACTION, BN_CLICKED) => pages::test_sound(h),
			(FIRMWARE, KEYLIST, CBN_SELCHANGE) => {
				pages::variable(h, &self.panel.info.Firmware.Boot)
			}
			(FIRMWARE, VALUE, EN_CHANGE) => pages::command(h),
			(SOUND, OUTPUT, CBN_SELCHANGE)
			| (SOUND, MUTED, BN_CLICKED)
			| (STARTUP, ENTRIES, LBN_SELCHANGE) => self.changed(h),
			_ => return false,
		}
		true
	}

	fn changed(&self, h: Dialog) {
		self.dirty.set(true);
		// SAFETY: the page belongs to the active modal property sheet.
		unsafe {
			SendMessageA(GetParent(h.0), PSM_CHANGED, h.0 as usize, 0);
		}
	}
}

unsafe extern "system" fn page_proc(hwnd: HWND, msg: u32, w: usize, l: isize) -> isize {
	let h = Dialog(hwnd);
	if msg == WM_INITDIALOG {
		// SAFETY: PropertySheetA passes the page descriptor with our context
		// pointer.
		let page = unsafe { &*(l as *const Page) };
		h.store_context(page.param);
	}
	// SAFETY: show() keeps the contexts alive until all page windows are
	// destroyed.
	let Some(ctx) = (unsafe { (h.context() as *const Context).as_ref() }) else {
		return 0;
	};
	match msg {
		WM_INITDIALOG => pages::init(h, ctx.id, ctx.panel),
		WM_TIMER if ctx.id == GENERAL && unsafe { IsWindowVisible(hwnd) } != 0 => {
			let mut info = MAC_INFO::default();
			devices::read_info(&mut info);
			pages::cooling(h, &info);
		}
		WM_DRAWITEM if w == PATCHES as usize && l != 0 => {
			// SAFETY: the owner-drawn static supplies a DRAWITEMSTRUCT.
			unsafe { pages::patches(&*(l as *const dialog::DrawItem)) };
		}
		WM_COMMAND => return ctx.command(h, w as u16 as u32, (w >> 16) as u16 as u32) as isize,
		WM_HSCROLL if matches!(ctx.id, MONITOR | SOUND) => {
			if ctx.id == MONITOR {
				pages::factor(h);
			}
			ctx.changed(h);
		}
		// SAFETY: WM_NOTIFY starts with NMHDR.
		WM_NOTIFY if l != 0 && unsafe { (*(l as *const dialog::Notify)).code } == PSN_APPLY => {
			h.apply_result(ctx.apply(h));
		}
		_ => return 0,
	}
	1
}

fn show(owner: HWND) -> i32 {
	let mut info = MAC_INFO::default();
	let connected = devices::read_info(&mut info);
	let panel = Panel {
		info,
		connected,
		mixer: Cell::default(),
		route: Cell::default(),
	};
	let contexts: [_; PAGE_COUNT] = core::array::from_fn(|n| Context {
		panel: &panel,
		id: GENERAL + n as u32,
		dirty: Cell::new(false),
	});
	let module = INSTANCE.load(Ordering::Relaxed);
	let pages = contexts
		.each_ref()
		.map(|ctx| Page::new(module, ctx.id, page_proc, ctx as *const _ as isize));
	// SAFETY: all pointers in the sheet stay valid for this synchronous call.
	unsafe { Sheet::show(owner, module, &pages) }
}

#[unsafe(no_mangle)]
extern "system" fn DllMain(instance: HINSTANCE, reason: u32, _reserved: *mut c_void) -> i32 {
	if reason == 1 {
		INSTANCE.store(instance, Ordering::Relaxed);
	}
	1
}

#[unsafe(no_mangle)]
unsafe extern "system" fn CPlApplet(owner: HWND, msg: u32, _index: isize, data: isize) -> i32 {
	match msg {
		CPL_INIT | CPL_GETCOUNT => return 1,
		CPL_INQUIRE if data != 0 => {
			// SAFETY: the Control Panel host provides writable CPLINFO storage.
			unsafe {
				(data as *mut dialog::AppletInfo).write(dialog::AppletInfo {
					icon: CLASSIC,
					name: 1,
					description: 2,
					data: 0,
				})
			};
		}
		CPL_DBLCLK if show(owner) < 0 => {
			Dialog(owner).error(c"Could not create Macintosh Properties.")
		}
		_ => {}
	}
	0
}

#[cfg(not(test))]
#[panic_handler]
fn panic(_: &core::panic::PanicInfo) -> ! {
	// No Rust unwinding across the Control Panel callback ABI.
	unsafe { ExitProcess(1) }
}
