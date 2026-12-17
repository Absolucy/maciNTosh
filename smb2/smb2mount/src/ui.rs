// SPDX-License-Identifier: GPL-2.0-only
//! Native NT 4.0 Win32 dialog UI, system tray icon, and CLI argument handling.

use crate::{
	config::{
		ShareConfig, delete_share, is_startup_enabled, load_shares, save_share, set_startup_enabled,
	},
	daemon::MountDaemon,
	installer::{install_and_start_driver, uninstall_driver},
};
use alloc::{boxed::Box, format, string::String, vec::Vec};
use core::{
	mem::size_of,
	ptr,
	sync::atomic::{AtomicPtr, Ordering},
};
use windows_sys::Win32::{
	Foundation::{HINSTANCE, HWND, POINT},
	UI::WindowsAndMessaging::{
		AppendMenuA, BM_GETCHECK, BM_SETCHECK, CB_ADDSTRING, CB_GETCURSEL, CB_SETCURSEL,
		CreateDialogParamA, CreatePopupMenu, DestroyMenu, DestroyWindow, DialogBoxParamA,
		DispatchMessageA, EndDialog, GetCursorPos, GetDlgItem, GetDlgItemTextA, GetMessageA, HICON,
		IDOK, IsDialogMessageA, LB_ADDSTRING, LB_GETCURSEL, LB_RESETCONTENT, LB_SETCURSEL,
		LBN_DBLCLK, LBN_SELCHANGE, LoadIconA, MB_ICONERROR, MB_ICONINFORMATION, MB_OK, MF_STRING,
		MSG, MessageBoxA, PostQuitMessage, SW_HIDE, SW_RESTORE, SW_SHOW, SendDlgItemMessageA,
		SendMessageA, SetDlgItemTextA, SetForegroundWindow, ShowWindow, TPM_BOTTOMALIGN,
		TPM_LEFTALIGN, TrackPopupMenu, TranslateMessage, WM_APP, WM_CLOSE, WM_COMMAND, WM_DESTROY,
		WM_INITDIALOG, WM_LBUTTONDBLCLK, WM_RBUTTONUP, WM_SETICON,
	},
};

const NIM_ADD: u32 = 0;
const NIM_DELETE: u32 = 2;
const NIF_MESSAGE: u32 = 0x01;
const NIF_ICON: u32 = 0x02;
const NIF_TIP: u32 = 0x04;

unsafe extern "system" {
	fn Shell_NotifyIconA(dw_message: u32, lp_data: *const NotifyIconDataV1) -> i32;
	fn EnableWindow(hwnd: HWND, enable: i32) -> i32;
}

const IDI_NETDRIVE: u16 = 100;

const IDD_MAIN: u16 = 200;
const IDC_SHARE_LIST: i32 = 201;
const IDC_BTN_CONNECT: i32 = 202;
const IDC_BTN_DISCONNECT: i32 = 203;
const IDC_BTN_ADD: i32 = 204;
const IDC_BTN_EDIT: i32 = 205;
const IDC_BTN_REMOVE: i32 = 206;
const IDC_CHK_STARTUP: i32 = 207;
const IDC_BTN_DRIVER: i32 = 208;
const IDC_BTN_TRAY: i32 = 209;
const IDC_STATUS: i32 = 210;

const IDD_EDIT_SHARE: u16 = 300;
const IDC_COMBO_DRIVE: i32 = 301;
const IDC_EDIT_SERVER: i32 = 302;
const IDC_EDIT_SHARE: i32 = 303;
const IDC_EDIT_USER: i32 = 304;
const IDC_EDIT_PASS: i32 = 305;
const IDC_EDIT_DOMAIN: i32 = 306;
const IDC_CHK_AUTOCONNECT: i32 = 307;

const IDM_TRAY_OPEN: usize = 401;
const IDM_TRAY_EXIT: usize = 402;

const WM_TRAYICON: u32 = WM_APP + 1;
const ICON_SMALL: usize = 0;
const ICON_BIG: usize = 1;
const BST_CHECKED: usize = 1;

/// Exact NT 4.0 `NOTIFYICONDATAA` V1 layout (88 bytes). Using modern Win32's
/// larger struct causes NT 4.0 `Shell_NotifyIconA` to reject the icon.
#[repr(C)]
struct NotifyIconDataV1 {
	cb_size: u32,
	hwnd: HWND,
	uid: u32,
	flags: u32,
	callback_message: u32,
	icon: HICON,
	tip: [u8; 64],
}

#[cfg(target_pointer_width = "32")]
const _: () = {
	assert!(size_of::<NotifyIconDataV1>() == 88);
};

struct AppState {
	instance: HINSTANCE,
	main_hwnd: HWND,
	icon: HICON,
	tray_added: bool,
	shares: Vec<ShareConfig>,
	daemon: Box<MountDaemon>,
}

static APP_PTR: AtomicPtr<AppState> = AtomicPtr::new(ptr::null_mut());

fn app() -> &'static mut AppState {
	unsafe { &mut *APP_PTR.load(Ordering::Acquire) }
}

fn cstr(s: &str) -> Vec<u8> {
	let mut v = Vec::with_capacity(s.len() + 1);
	v.extend_from_slice(s.as_bytes());
	v.push(0);
	v
}

fn set_text(hwnd: HWND, id: i32, text: &str) {
	let c = cstr(text);
	unsafe {
		SetDlgItemTextA(hwnd, id, c.as_ptr());
	}
}

fn get_text(hwnd: HWND, id: i32) -> String {
	let mut buf = [0u8; 256];
	let n = unsafe { GetDlgItemTextA(hwnd, id, buf.as_mut_ptr(), buf.len() as i32) } as usize;
	String::from_utf8_lossy(&buf[..n]).trim().into()
}

fn show_msg(hwnd: HWND, title: &str, text: &str, flags: u32) {
	let t = cstr(title);
	let m = cstr(text);
	unsafe {
		MessageBoxA(hwnd, m.as_ptr(), t.as_ptr(), flags);
	}
}

fn add_tray_icon(st: &mut AppState) {
	if st.tray_added || st.main_hwnd.is_null() {
		return;
	}
	let mut nid = NotifyIconDataV1 {
		cb_size: size_of::<NotifyIconDataV1>() as u32,
		hwnd: st.main_hwnd,
		uid: 1,
		flags: NIF_ICON | NIF_MESSAGE | NIF_TIP,
		callback_message: WM_TRAYICON,
		icon: st.icon,
		tip: [0u8; 64],
	};
	let tip = b"SMB 2/3 Network Drives";
	nid.tip[..tip.len()].copy_from_slice(tip);
	unsafe {
		Shell_NotifyIconA(NIM_ADD, &nid);
	}
	st.tray_added = true;
}

fn remove_tray_icon(st: &mut AppState) {
	if !st.tray_added {
		return;
	}
	let nid = NotifyIconDataV1 {
		cb_size: size_of::<NotifyIconDataV1>() as u32,
		hwnd: st.main_hwnd,
		uid: 1,
		flags: 0,
		callback_message: 0,
		icon: ptr::null_mut(),
		tip: [0u8; 64],
	};
	unsafe {
		Shell_NotifyIconA(NIM_DELETE, &nid);
	}
	st.tray_added = false;
}

fn refresh_list(hwnd: HWND) {
	let st = app();
	let prev = unsafe { SendDlgItemMessageA(hwnd, IDC_SHARE_LIST, LB_GETCURSEL, 0, 0) } as isize;
	unsafe {
		SendDlgItemMessageA(hwnd, IDC_SHARE_LIST, LB_RESETCONTENT, 0, 0);
	}
	for share in &st.shares {
		let state = if st.daemon.is_mounted(share.drive_letter) {
			"Connected"
		} else {
			"Disconnected"
		};
		let auto = if share.auto_connect { "  [auto]" } else { "" };
		let line = format!(
			"{}:   \\\\{}\\{}   ({}){}",
			share.drive_letter as char, share.server, share.share, state, auto
		);
		let c = cstr(&line);
		unsafe {
			SendDlgItemMessageA(hwnd, IDC_SHARE_LIST, LB_ADDSTRING, 0, c.as_ptr() as isize);
		}
	}
	if !st.shares.is_empty() {
		let sel = if prev >= 0 && (prev as usize) < st.shares.len() {
			prev as usize
		} else {
			0
		};
		unsafe {
			SendDlgItemMessageA(hwnd, IDC_SHARE_LIST, LB_SETCURSEL, sel, 0);
		}
	}
	update_buttons(hwnd);
}

fn selected_index(hwnd: HWND) -> Option<usize> {
	let sel = unsafe { SendDlgItemMessageA(hwnd, IDC_SHARE_LIST, LB_GETCURSEL, 0, 0) };
	if sel < 0 { None } else { Some(sel as usize) }
}

fn update_buttons(hwnd: HWND) {
	let st = app();
	let sel = selected_index(hwnd).and_then(|i| st.shares.get(i));
	let (can_conn, can_disc, has_sel) = match sel {
		Some(s) => {
			let mounted = st.daemon.is_mounted(s.drive_letter);
			(!mounted, mounted, true)
		}
		None => (false, false, false),
	};
	unsafe {
		EnableWindow(GetDlgItem(hwnd, IDC_BTN_CONNECT), i32::from(can_conn));
		EnableWindow(GetDlgItem(hwnd, IDC_BTN_DISCONNECT), i32::from(can_disc));
		EnableWindow(GetDlgItem(hwnd, IDC_BTN_EDIT), i32::from(has_sel));
		EnableWindow(GetDlgItem(hwnd, IDC_BTN_REMOVE), i32::from(has_sel));
	}
}

fn connect_selected(hwnd: HWND) {
	let st = app();
	let Some(idx) = selected_index(hwnd) else {
		return;
	};
	let Some(cfg) = st.shares.get(idx).cloned() else {
		return;
	};
	set_text(
		hwnd,
		IDC_STATUS,
		&format!(
			"Connecting {} to {}...",
			cfg.drive_letter as char,
			cfg.unc_display()
		),
	);
	match st.daemon.mount(&cfg) {
		Ok(msg) => set_text(hwnd, IDC_STATUS, &msg),
		Err(err) => {
			set_text(hwnd, IDC_STATUS, &err);
			show_msg(hwnd, "Connect failed", &err, MB_OK | MB_ICONERROR);
		}
	}
	refresh_list(hwnd);
}

fn disconnect_selected(hwnd: HWND) {
	let st = app();
	let Some(idx) = selected_index(hwnd) else {
		return;
	};
	let Some(letter) = st.shares.get(idx).map(|s| s.drive_letter) else {
		return;
	};
	match st.daemon.unmount(letter) {
		Ok(msg) => set_text(hwnd, IDC_STATUS, &msg),
		Err(err) => set_text(hwnd, IDC_STATUS, &err),
	}
	refresh_list(hwnd);
}

struct EditDialogCtx {
	share: ShareConfig,
	accepted: bool,
}

unsafe extern "system" fn edit_dlg_proc(
	hwnd: HWND,
	msg: u32,
	wparam: usize,
	lparam: isize,
) -> isize {
	static CTX_PTR: AtomicPtr<EditDialogCtx> = AtomicPtr::new(ptr::null_mut());
	match msg {
		WM_INITDIALOG => {
			let ctx_ptr = lparam as *mut EditDialogCtx;
			CTX_PTR.store(ctx_ptr, Ordering::Release);
			let ctx = unsafe { &*ctx_ptr };

			let mut sel_idx = 22usize; // 'Z'
			for (i, letter) in (b'D'..=b'Z').enumerate() {
				let item = [letter, b':', 0];
				unsafe {
					SendDlgItemMessageA(
						hwnd,
						IDC_COMBO_DRIVE,
						CB_ADDSTRING,
						0,
						item.as_ptr() as isize,
					);
				}
				if letter == ctx.share.drive_letter.to_ascii_uppercase() {
					sel_idx = i;
				}
			}
			unsafe {
				SendDlgItemMessageA(hwnd, IDC_COMBO_DRIVE, CB_SETCURSEL, sel_idx, 0);
				SendDlgItemMessageA(
					hwnd,
					IDC_CHK_AUTOCONNECT,
					BM_SETCHECK,
					usize::from(ctx.share.auto_connect),
					0,
				);
			}
			set_text(hwnd, IDC_EDIT_SERVER, &ctx.share.server);
			set_text(hwnd, IDC_EDIT_SHARE, &ctx.share.share);
			set_text(hwnd, IDC_EDIT_USER, &ctx.share.username);
			set_text(hwnd, IDC_EDIT_PASS, &ctx.share.password);
			set_text(hwnd, IDC_EDIT_DOMAIN, &ctx.share.domain);
			1
		}
		WM_COMMAND => {
			let id = (wparam & 0xFFFF) as i32;
			if id == IDOK {
				let ctx = unsafe { &mut *CTX_PTR.load(Ordering::Acquire) };
				let sel = unsafe { SendDlgItemMessageA(hwnd, IDC_COMBO_DRIVE, CB_GETCURSEL, 0, 0) };
				let letter = if sel >= 0 && sel <= (b'Z' - b'D') as isize {
					b'D' + sel as u8
				} else {
					b'Z'
				};
				let server = get_text(hwnd, IDC_EDIT_SERVER);
				let share = get_text(hwnd, IDC_EDIT_SHARE);
				if server.is_empty() || share.is_empty() {
					show_msg(
						hwnd,
						"Missing fields",
						"Server and Share are required.",
						MB_OK | MB_ICONERROR,
					);
					return 1;
				}
				ctx.share = ShareConfig {
					drive_letter: letter,
					server: server.trim_start_matches('\\').into(),
					share: share.trim_matches('\\').into(),
					username: get_text(hwnd, IDC_EDIT_USER),
					password: get_text(hwnd, IDC_EDIT_PASS),
					domain: get_text(hwnd, IDC_EDIT_DOMAIN),
					auto_connect: unsafe {
						SendDlgItemMessageA(hwnd, IDC_CHK_AUTOCONNECT, BM_GETCHECK, 0, 0)
							== BST_CHECKED as isize
					},
				};
				ctx.accepted = true;
				unsafe {
					EndDialog(hwnd, 1);
				}
				return 1;
			}
			if id == 2 {
				unsafe {
					EndDialog(hwnd, 0);
				}
				return 1;
			}
			0
		}
		_ => 0,
	}
}

fn open_edit_dialog(hwnd: HWND, initial: ShareConfig) -> Option<ShareConfig> {
	let st = app();
	let mut ctx = EditDialogCtx {
		share: initial,
		accepted: false,
	};
	unsafe {
		DialogBoxParamA(
			st.instance,
			IDD_EDIT_SHARE as usize as *const u8,
			hwnd,
			Some(edit_dlg_proc),
			(&mut ctx as *mut EditDialogCtx) as isize,
		);
	}
	if ctx.accepted { Some(ctx.share) } else { None }
}

fn next_free_letter(shares: &[ShareConfig]) -> u8 {
	for letter in (b'D'..=b'Z').rev() {
		if !shares.iter().any(|s| s.drive_letter == letter) {
			return letter;
		}
	}
	b'Z'
}

fn show_tray_menu(hwnd: HWND) {
	let menu = unsafe { CreatePopupMenu() };
	if menu.is_null() {
		return;
	}
	unsafe {
		AppendMenuA(menu, MF_STRING, IDM_TRAY_OPEN, b"&Open\0".as_ptr());
		AppendMenuA(
			menu,
			MF_STRING,
			IDM_TRAY_EXIT,
			b"E&xit (Unmount All)\0".as_ptr(),
		);
		let mut pt = POINT { x: 0, y: 0 };
		GetCursorPos(&mut pt);
		SetForegroundWindow(hwnd);
		TrackPopupMenu(
			menu,
			TPM_LEFTALIGN | TPM_BOTTOMALIGN,
			pt.x,
			pt.y,
			0,
			hwnd,
			ptr::null(),
		);
		DestroyMenu(menu);
	}
}

unsafe extern "system" fn main_dlg_proc(
	hwnd: HWND,
	msg: u32,
	wparam: usize,
	lparam: isize,
) -> isize {
	match msg {
		WM_INITDIALOG => {
			let st = app();
			st.main_hwnd = hwnd;
			unsafe {
				SendMessageA(hwnd, WM_SETICON, ICON_BIG, st.icon as isize);
				SendMessageA(hwnd, WM_SETICON, ICON_SMALL, st.icon as isize);
				SendDlgItemMessageA(
					hwnd,
					IDC_CHK_STARTUP,
					BM_SETCHECK,
					usize::from(is_startup_enabled()),
					0,
				);
			}
			add_tray_icon(st);
			if st.daemon.is_driver_ready() {
				set_text(hwnd, IDC_STATUS, "Driver smb2fs.sys ready.");
			} else {
				set_text(
					hwnd,
					IDC_STATUS,
					"Driver not loaded - click Install Driver first.",
				);
			}
			refresh_list(hwnd);
			1
		}
		WM_TRAYICON => {
			let event = lparam as u32;
			if event == WM_LBUTTONDBLCLK {
				unsafe {
					ShowWindow(hwnd, SW_SHOW);
					ShowWindow(hwnd, SW_RESTORE);
					SetForegroundWindow(hwnd);
				}
			} else if event == WM_RBUTTONUP {
				show_tray_menu(hwnd);
			}
			1
		}
		WM_COMMAND => {
			let id = (wparam & 0xFFFF) as i32;
			let code = ((wparam >> 16) & 0xFFFF) as u32;
			match id {
				IDC_SHARE_LIST => {
					if code == LBN_SELCHANGE {
						update_buttons(hwnd);
					} else if code == LBN_DBLCLK {
						let st = app();
						if let Some(s) = selected_index(hwnd).and_then(|i| st.shares.get(i)) {
							if st.daemon.is_mounted(s.drive_letter) {
								disconnect_selected(hwnd);
							} else {
								connect_selected(hwnd);
							}
						}
					}
				}
				IDC_BTN_CONNECT => connect_selected(hwnd),
				IDC_BTN_DISCONNECT => disconnect_selected(hwnd),
				IDC_BTN_ADD => {
					let default_letter = next_free_letter(&app().shares);
					let blank = ShareConfig {
						drive_letter: default_letter,
						server: String::new(),
						share: String::new(),
						username: String::new(),
						password: String::new(),
						domain: String::new(),
						auto_connect: true,
					};
					if let Some(new_cfg) = open_edit_dialog(hwnd, blank) {
						save_share(&new_cfg);
						let st = app();
						st.shares.retain(|s| s.drive_letter != new_cfg.drive_letter);
						st.shares.push(new_cfg);
						st.shares.sort_by_key(|s| s.drive_letter);
						refresh_list(hwnd);
						set_text(hwnd, IDC_STATUS, "Share saved.");
					}
				}
				IDC_BTN_EDIT => {
					let st = app();
					let Some(idx) = selected_index(hwnd) else {
						return 1;
					};
					let Some(orig) = st.shares.get(idx).cloned() else {
						return 1;
					};
					if let Some(updated) = open_edit_dialog(hwnd, orig.clone()) {
						if updated.drive_letter != orig.drive_letter {
							let _ = st.daemon.unmount(orig.drive_letter);
							delete_share(orig.drive_letter);
						}
						save_share(&updated);
						st.shares.retain(|s| {
							s.drive_letter != orig.drive_letter
								&& s.drive_letter != updated.drive_letter
						});
						st.shares.push(updated);
						st.shares.sort_by_key(|s| s.drive_letter);
						refresh_list(hwnd);
						set_text(hwnd, IDC_STATUS, "Share updated.");
					}
				}
				IDC_BTN_REMOVE => {
					let st = app();
					let Some(idx) = selected_index(hwnd) else {
						return 1;
					};
					let letter = st.shares[idx].drive_letter;
					let _ = st.daemon.unmount(letter);
					delete_share(letter);
					st.shares.remove(idx);
					refresh_list(hwnd);
					set_text(hwnd, IDC_STATUS, &format!("Removed {}:.", letter as char));
				}
				IDC_CHK_STARTUP => {
					let checked = unsafe {
						SendDlgItemMessageA(hwnd, IDC_CHK_STARTUP, BM_GETCHECK, 0, 0)
							== BST_CHECKED as isize
					};
					set_startup_enabled(checked);
				}
				IDC_BTN_DRIVER => match install_and_start_driver() {
					Ok(msg) => {
						set_text(hwnd, IDC_STATUS, &msg);
						show_msg(hwnd, "Driver Installed", &msg, MB_OK | MB_ICONINFORMATION);
					}
					Err(err) => {
						set_text(hwnd, IDC_STATUS, &err);
						show_msg(hwnd, "Driver Install Failed", &err, MB_OK | MB_ICONERROR);
					}
				},
				IDC_BTN_TRAY => unsafe {
					ShowWindow(hwnd, SW_HIDE);
				},
				x if x == IDM_TRAY_OPEN as i32 => unsafe {
					ShowWindow(hwnd, SW_SHOW);
					ShowWindow(hwnd, SW_RESTORE);
					SetForegroundWindow(hwnd);
				},
				x if x == IDM_TRAY_EXIT as i32 => unsafe {
					DestroyWindow(hwnd);
				},
				_ => return 0,
			}
			1
		}
		WM_CLOSE => {
			// If shares are mounted, hide to tray instead of dropping open
			// Explorer files; user can always pick "Exit (Unmount All)" from
			// the tray icon.
			if app().daemon.mounted_count() > 0 {
				unsafe {
					ShowWindow(hwnd, SW_HIDE);
				}
			} else {
				unsafe {
					DestroyWindow(hwnd);
				}
			}
			1
		}
		WM_DESTROY => {
			let st = app();
			remove_tray_icon(st);
			st.daemon.shutdown();
			unsafe {
				PostQuitMessage(0);
			}
			1
		}
		_ => 0,
	}
}

/// Splits a Win32 command line into arguments (skipping argv[0]).
fn parse_args(cmdline: &str) -> Vec<String> {
	let mut args = Vec::new();
	let mut cur = String::new();
	let mut in_quotes = false;
	for ch in cmdline.chars() {
		match ch {
			'"' => in_quotes = !in_quotes,
			c if c.is_ascii_whitespace() && !in_quotes => {
				if !cur.is_empty() {
					args.push(core::mem::take(&mut cur));
				}
			}
			c => cur.push(c),
		}
	}
	if !cur.is_empty() {
		args.push(cur);
	}
	if !args.is_empty() {
		args.remove(0);
	}
	args
}

/// Parses `\\server\share` into `(server, share)`.
fn parse_unc(unc: &str) -> Option<(String, String)> {
	let trimmed = unc.trim_start_matches('\\');
	let (server, rest) = trimmed.split_once('\\')?;
	let share = rest.trim_matches('\\');
	if server.is_empty() || share.is_empty() {
		return None;
	}
	Some((server.into(), share.into()))
}

pub fn run_app(instance: HINSTANCE, cmdline: &str) -> u32 {
	let args = parse_args(cmdline);

	if let Some(first) = args.first() {
		if first.eq_ignore_ascii_case("install") {
			return match install_and_start_driver() {
				Ok(msg) => {
					show_msg(
						ptr::null_mut(),
						"smb2mount",
						&msg,
						MB_OK | MB_ICONINFORMATION,
					);
					0
				}
				Err(err) => {
					show_msg(ptr::null_mut(), "smb2mount", &err, MB_OK | MB_ICONERROR);
					1
				}
			};
		}
		if first.eq_ignore_ascii_case("uninstall") {
			return match uninstall_driver() {
				Ok(msg) => {
					show_msg(
						ptr::null_mut(),
						"smb2mount",
						&msg,
						MB_OK | MB_ICONINFORMATION,
					);
					0
				}
				Err(err) => {
					show_msg(ptr::null_mut(), "smb2mount", &err, MB_OK | MB_ICONERROR);
					1
				}
			};
		}
	}

	let start_tray = args.iter().any(|a| a.eq_ignore_ascii_case("--tray"));
	let mut shares = load_shares();
	let mut cli_connect: Option<ShareConfig> = None;

	if args
		.first()
		.is_some_and(|a| a.eq_ignore_ascii_case("connect"))
		&& args.len() >= 3
	{
		let letter = args[1]
			.as_bytes()
			.first()
			.copied()
			.unwrap_or(b'Z')
			.to_ascii_uppercase();
		if let Some((server, share)) = parse_unc(&args[2]) {
			let mut cfg = ShareConfig {
				drive_letter: letter,
				server,
				share,
				username: String::new(),
				password: String::new(),
				domain: String::new(),
				auto_connect: false,
			};
			let mut save = false;
			let mut i = 3;
			while i < args.len() {
				match args[i].as_str() {
					"-u" | "--user" if i + 1 < args.len() => {
						cfg.username = args[i + 1].clone();
						i += 2;
					}
					"-p" | "--pass" if i + 1 < args.len() => {
						cfg.password = args[i + 1].clone();
						i += 2;
					}
					"-d" | "--domain" if i + 1 < args.len() => {
						cfg.domain = args[i + 1].clone();
						i += 2;
					}
					"--save" => {
						save = true;
						cfg.auto_connect = true;
						i += 1;
					}
					_ => i += 1,
				}
			}
			if save {
				save_share(&cfg);
			}
			shares.retain(|s| s.drive_letter != cfg.drive_letter);
			shares.push(cfg.clone());
			shares.sort_by_key(|s| s.drive_letter);
			cli_connect = Some(cfg);
		}
	}

	#[cfg(feature = "smoke")]
	if shares.is_empty() {
		shares.push(ShareConfig {
			drive_letter: b'Z',
			server: String::from("192.168.1.50"),
			share: String::from("media"),
			username: String::from("lucy"),
			password: String::new(),
			domain: String::new(),
			auto_connect: true,
		});
	}

	let icon = unsafe { LoadIconA(instance, IDI_NETDRIVE as usize as *const u8) };
	let state = Box::new(AppState {
		instance,
		main_hwnd: ptr::null_mut(),
		icon,
		tray_added: false,
		shares,
		daemon: MountDaemon::new(),
	});
	let state_raw = Box::into_raw(state);
	APP_PTR.store(state_raw, Ordering::Release);

	let hwnd = unsafe {
		CreateDialogParamA(
			instance,
			IDD_MAIN as usize as *const u8,
			ptr::null_mut(),
			Some(main_dlg_proc),
			0,
		)
	};
	if hwnd.is_null() {
		return 1;
	}

	if let Some(cfg) = cli_connect {
		match app().daemon.mount(&cfg) {
			Ok(msg) => set_text(hwnd, IDC_STATUS, &msg),
			Err(err) => {
				set_text(hwnd, IDC_STATUS, &err);
				show_msg(hwnd, "Connect failed", &err, MB_OK | MB_ICONERROR);
			}
		}
		refresh_list(hwnd);
	} else if start_tray {
		let to_mount: Vec<ShareConfig> = app()
			.shares
			.iter()
			.filter(|s| s.auto_connect)
			.cloned()
			.collect();
		for cfg in to_mount {
			let _ = app().daemon.mount(&cfg);
		}
		refresh_list(hwnd);
	}

	unsafe {
		ShowWindow(hwnd, if start_tray { SW_HIDE } else { SW_SHOW });
	}

	let mut msg = MSG {
		hwnd: ptr::null_mut(),
		message: 0,
		wParam: 0,
		lParam: 0,
		time: 0,
		pt: POINT { x: 0, y: 0 },
	};
	unsafe {
		while GetMessageA(&mut msg, ptr::null_mut(), 0, 0) > 0 {
			if IsDialogMessageA(hwnd, &msg) == 0 {
				TranslateMessage(&msg);
				DispatchMessageA(&msg);
			}
		}
	}

	let raw = APP_PTR.swap(ptr::null_mut(), Ordering::AcqRel);
	if !raw.is_null() {
		drop(unsafe { Box::from_raw(raw) });
	}
	0
}
