// SPDX-License-Identifier: GPL-2.0-only
use crate::{
	devices::Tree,
	dialog::{Dialog, Text, bytes},
	sdk::{
		DEVICES, STATUSLINE, TVE_EXPAND, TVIF_TEXT, TVM_DELETEITEM, TVM_EXPAND, TVM_INSERTITEMA,
	},
};
use core::fmt::Write;
use windows_sys::Win32::{
	Foundation::HWND,
	UI::WindowsAndMessaging::{GetDlgItem, SendMessageA},
};

const ROOT: isize = -65536;
const LAST: isize = -65534;

#[repr(C)]
struct Insert {
	parent: isize,
	after: isize,
	// NT4 TV_ITEMA
	mask: u32,
	handle: isize,
	state: u32,
	state_mask: u32,
	text: *const u8,
	length: i32,
	image: i32,
	selected_image: i32,
	children: i32,
	param: isize,
}

#[cfg(target_pointer_width = "32")]
const _: () = assert!(core::mem::size_of::<Insert>() == crate::sdk::ABI_INSERT as usize);

fn item(view: HWND, parent: isize, name: &Text<200>) -> isize {
	let insert = Insert {
		parent,
		after: LAST,
		mask: TVIF_TEXT,
		handle: 0,
		state: 0,
		state_mask: 0,
		text: name.ptr(),
		length: 0,
		image: 0,
		selected_image: 0,
		children: 0,
		param: 0,
	};
	// SAFETY: TreeView copies text synchronously during TVM_INSERTITEMA.
	unsafe { SendMessageA(view, TVM_INSERTITEMA, 0, &raw const insert as isize) }
}

pub fn show(h: Dialog) {
	let view = unsafe { GetDlgItem(h.0, DEVICES as i32) };
	unsafe {
		SendMessageA(view, TVM_DELETEITEM, 0, ROOT);
	}
	let Some(tree) = Tree::read() else {
		h.text(
			STATUSLINE,
			"Install the updated MacUsb driver and restart Windows.",
		);
		return;
	};
	let data = tree.data();
	let nodes = &data.Nodes[..data.Count as usize];
	for controller in 0..4 {
		if data.Active & (1 << controller) == 0 {
			continue;
		}
		let mut items = [0isize; 32];
		let mut name = Text::new();
		let _ = write!(name, "OHCI controller {}", controller + 1);
		items[0] = item(view, ROOT, &name);
		// A hub may have a higher address than a child after hotplug.
		for _ in 0..items.len() {
			let mut added = false;
			for n in nodes {
				let addr = n.Address as usize;
				let Some(&parent) = items.get(n.Parent as usize) else {
					continue;
				};
				if n.Controller != controller
					|| addr == 0
					|| addr >= items.len()
					|| items[addr] != 0
					|| parent == 0
				{
					continue;
				}
				let mut name = Text::new();
				let _ = write!(name, "Port {}: ", n.Port);
				let product = bytes(&n.Name);
				if !product.is_empty() {
					name.push(product);
				} else if n.Hub != 0 {
					name.push(b"Hub");
				} else {
					name.push(b"USB device");
				}
				if n.Keyboard != 0 {
					name.push(b" (keyboard)");
				}
				if n.Mouse != 0 {
					name.push(b" (mouse)");
				}
				if n.Hub != 0 && !product.is_empty() {
					name.push(b" (hub)");
				}
				let speed = if n.LowSpeed != 0 { "1.5" } else { "12" };
				let _ = write!(name, "  [{:04X}:{:04X}]  {speed} Mbps", n.Vendor, n.Product);
				items[addr] = item(view, parent, &name);
				unsafe {
					SendMessageA(view, TVM_EXPAND, TVE_EXPAND as usize, parent);
				}
				added |= items[addr] != 0;
			}
			if !added {
				break;
			}
		}
	}
	if data.Active == 0 {
		h.text(STATUSLINE, "No active USB controllers.");
	} else {
		h.format(
			STATUSLINE,
			format_args!(
				"{} USB device{} connected.",
				data.Count,
				if data.Count == 1 { "" } else { "s" }
			),
		);
	}
}
