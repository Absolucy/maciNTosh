// SPDX-License-Identifier: GPL-2.0-only
use crate::{
	INSTANCE, Panel,
	devices::{self, Buffer, Screen, Tree},
	dialog::{Dialog, DrawItem, bytes},
	sdk::{
		ACTION, CACHE, CLASSIC, CLOCK, COMMAND, CPU, CURVE, EM_LIMITTEXT, ENTRIES, FAN, FIRMWARE,
		GENERAL, IMAC, KEYLIST, LEFTVOL, LEVEL2, MAC_BOOT, MAC_FIRMWARE, MAC_INFO, MACHINE, MEMORY,
		MODEL, MONITOR, MUTED, OUTPUT, REPORT, RIGHTVOL, SOUND, STARTUP, STATUSLINE, TEMP, TESTS,
		TOWER, USB, VALUE,
	},
	usb,
};
use core::{
	ffi::c_void,
	mem::{size_of, zeroed},
	ptr::{null, null_mut},
	sync::atomic::Ordering,
};
use windows_sys::Win32::{
	Foundation::HWND,
	Graphics::Gdi::{
		BF_ADJUST, BF_RECT, BITSPIXEL, CreateSolidBrush, DeleteObject, DrawEdge, EDGE_SUNKEN,
		FillRect, GetDeviceCaps, HORZRES, PLANES, VERTRES, VREFRESH,
	},
	System::{
		Performance::QueryPerformanceCounter,
		Registry::{
			HKEY, HKEY_LOCAL_MACHINE, KEY_QUERY_VALUE, REG_DWORD, REG_SZ, RegCloseKey,
			RegOpenKeyExA, RegQueryValueExA,
		},
		SystemInformation::{
			GetSystemDirectoryA, GetVersionExA, GlobalMemoryStatus, MEMORYSTATUS, OSVERSIONINFOA,
		},
		Threading::{Sleep, WinExec},
	},
	UI::WindowsAndMessaging::{
		CB_ADDSTRING, CB_GETCURSEL, CB_SETCURSEL, LB_ADDSTRING, LB_SETCURSEL,
		LB_SETHORIZONTALEXTENT, LoadIconA, STM_SETICON, SW_SHOW, SetTimer,
	},
};

unsafe extern "system" {
	fn CheckDlgButton(h: HWND, id: i32, state: u32) -> i32;
	fn IsDlgButtonChecked(h: HWND, id: i32) -> u32;
	fn PlaySoundA(sound: *const u8, module: *mut c_void, flags: u32) -> i32;
}

pub fn init(h: Dialog, id: u32, p: &Panel) {
	match id {
		GENERAL => general(h, p),
		MONITOR => monitor(h),
		SOUND => sound(h, p),
		STARTUP => startup(h, &p.info.Firmware),
		FIRMWARE => {
			for key in KEYS {
				h.add(KEYLIST, CB_ADDSTRING, key.as_bytes());
			}
			h.send(KEYLIST, CB_SETCURSEL, 0, 0);
			h.send(VALUE, EM_LIMITTEXT, 159, 0);
			variable(h, &p.info.Firmware.Boot);
		}
		USB => usb::show(h),
		TESTS => h.text(REPORT, "Select Run tests to begin."),
		_ => {}
	}
}

struct Key(HKEY);
impl Drop for Key {
	fn drop(&mut self) {
		unsafe {
			RegCloseKey(self.0);
		}
	}
}

fn registry(h: Dialog, connected: bool) -> u32 {
	let mut handle = null_mut();
	let path = c"HARDWARE\\DESCRIPTION\\System\\CentralProcessor\\0";
	// SAFETY: both registry queries use byte lengths matching the destination
	// buffers.
	unsafe {
		if RegOpenKeyExA(
			HKEY_LOCAL_MACHINE,
			path.as_ptr().cast(),
			0,
			KEY_QUERY_VALUE,
			&mut handle,
		) != 0
		{
			return 0;
		}
		let key = Key(handle);
		let mut kind = 0;
		if !connected {
			let mut id = [0u8; 256];
			let mut len = id.len() as u32;
			if RegQueryValueExA(
				key.0,
				c"Identifier".as_ptr().cast(),
				null(),
				&mut kind,
				id.as_mut_ptr(),
				&mut len,
			) == 0
				&& kind == REG_SZ
			{
				h.raw(CPU, &id);
			}
		}
		let mut mhz = 0u32;
		let mut len = 4;
		if RegQueryValueExA(
			key.0,
			c"~MHz".as_ptr().cast(),
			null(),
			&mut kind,
			(&raw mut mhz).cast(),
			&mut len,
		) == 0
			&& kind == REG_DWORD
			&& len == 4
		{
			mhz
		} else {
			0
		}
	}
}

pub fn cooling(h: Dialog, info: &MAC_INFO) {
	if info.Temperature > 0 {
		h.format(
			TEMP,
			format_args!("About {} C  (thermal assist unit)", info.Temperature),
		);
	} else {
		h.text(TEMP, "No reading available");
	}
	if info.FanPresent != 0 {
		h.format(FAN, format_args!("{} RPM", info.FanRpm));
	} else {
		h.text(FAN, "No tachometer data");
	}
}

fn system(h: Dialog, connected: bool, magic: u32) {
	// Both Win32 records start with their structure size.
	let mut mem: MEMORYSTATUS = unsafe { zeroed() };
	mem.dwLength = size_of::<MEMORYSTATUS>() as u32;
	unsafe {
		GlobalMemoryStatus(&mut mem);
	}
	let mut version: OSVERSIONINFOA = unsafe { zeroed() };
	version.dwOSVersionInfoSize = size_of::<OSVERSIONINFOA>() as u32;
	let found = unsafe { GetVersionExA(&mut version) } != 0;
	#[cfg(feature = "smoke")]
	{
		mem.dwTotalPhys = 512 << 20;
		version.dwMajorVersion = 4;
		version.dwMinorVersion = 0;
		version.dwBuildNumber = 1381;
	}
	h.format(
		MEMORY,
		format_args!("{} MB of RAM", mem.dwTotalPhys.saturating_add(524288) >> 20),
	);
	if !connected {
		h.text(
			STATUSLINE,
			"Install and start the MacInfo driver for hardware details.",
		);
	} else if magic == 0 {
		h.text(
			STATUSLINE,
			"Start with updated Mac99 firmware for additional details.",
		);
	} else if found {
		h.format(
			STATUSLINE,
			format_args!(
				"Windows NT {}.{}    (Build {})",
				version.dwMajorVersion,
				version.dwMinorVersion,
				version.dwBuildNumber & 0xffff
			),
		);
	} else {
		h.text(STATUSLINE, "Windows NT");
	}
}

fn general(h: Dialog, p: &Panel) {
	let info = &p.info;
	let boot = &info.Firmware.Boot;
	let model = bytes(&boot.Model);
	let (title, icon) = match model {
		b"PowerMac3,1" => ("Power Mac G4 (AGP Graphics)", TOWER),
		b"PowerMac2,1" | b"PowerMac2,2" | b"PowerMac4,1" => ("iMac G3 (Slot Loading)", IMAC),
		_ => ("Power Macintosh", CLASSIC),
	};
	let image = unsafe { LoadIconA(INSTANCE.load(Ordering::Relaxed), icon as *const u8) };
	h.send(MODEL, STM_SETICON, image as usize, 0);
	h.format(
		MACHINE,
		format_args!(
			"{title}    {}",
			core::str::from_utf8(model).unwrap_or_default()
		),
	);
	system(h, p.connected, boot.Magic);
	let family = info.Pvr >> 16;
	let cpu = match family {
		8 => "PowerPC 750 (G3)",
		0x7000 => "PowerPC 750FX (G3)",
		12 => "PowerPC 7400 (G4)",
		0x800c => "PowerPC 7410 (G4)",
		0x8000 => "PowerPC 7450 (G4)",
		0x8001 => "PowerPC 7455 (G4)",
		0x8002 => "PowerPC 7447/7457 (G4)",
		_ => "PowerPC",
	};
	if p.connected {
		h.format(CPU, format_args!("{cpu}    PVR {:08X}", info.Pvr));
	} else {
		h.text(CPU, "Unavailable");
	}
	let fallback = registry(h, p.connected);
	let mhz = if boot.Clock == 0 {
		fallback
	} else {
		boot.Clock.saturating_add(500000) / 1000000
	};
	if mhz == 0 {
		h.text(CLOCK, "Not reported");
	} else {
		h.format(CLOCK, format_args!("{mhz} MHz"));
	}
	if boot.ICache == 0 || boot.DCache == 0 {
		h.text(CACHE, "Not reported");
	} else {
		h.format(
			CACHE,
			format_args!(
				"{} KB instruction, {} KB data",
				boot.ICache / 1024,
				boot.DCache / 1024
			),
		);
	}
	let mut l2 = boot.L2 / 1024;
	let mut suffix = "";
	if matches!(family, 8 | 12 | 0x800c) {
		let enabled = info.L2Control & 0x80000000 != 0;
		let size = (info.L2Control >> 28) & 3;
		if l2 == 0 && enabled && size > 0 {
			l2 = 128 << size;
		}
		suffix = if enabled {
			"  (enabled)"
		} else {
			"  (disabled)"
		};
	}
	if l2 == 0 {
		h.text(LEVEL2, "Not reported");
	} else {
		h.format(LEVEL2, format_args!("{l2} KB{suffix}"));
	}
	cooling(h, info);
	if boot.Magic != 0 {
		unsafe {
			SetTimer(h.0, 1, 5000, None);
		}
	}
}

pub fn factor(h: Dialog) {
	let value = h.slider(CURVE);
	h.format(
		VALUE,
		format_args!("Gamma factor   {}.{}", value / 10, value % 10),
	);
}

fn monitor(h: Dialog) {
	let dc = Screen::get();
	let caps = |i: u32| unsafe { GetDeviceCaps(dc.0, i as i32) };
	let (x, y, depth, hz) = (
		caps(HORZRES),
		caps(VERTRES),
		caps(BITSPIXEL) * caps(PLANES),
		caps(VREFRESH),
	);
	if hz > 1 {
		h.format(
			STATUSLINE,
			format_args!("{x} by {y} pixels,  {depth} bits per pixel,  {hz} Hz"),
		);
	} else {
		h.format(
			STATUSLINE,
			format_args!("{x} by {y} pixels,  {depth} bits per pixel"),
		);
	}
	let current = devices::gamma(0);
	h.range(CURVE, 7, 15, current.unwrap_or(10));
	h.enable(CURVE, current.is_some());
	if current.is_some() {
		factor(h);
		h.text(
			COMMAND,
			"Choose 1.0 for normal brightness. The setting lasts until the display mode changes.",
		);
	} else {
		h.text(
			COMMAND,
			"Gamma requires the updated Rage 128 display driver in 16-bit or 32-bit color.",
		);
	}
}

pub fn display_properties(h: Dialog) {
	let mut command = [0u8; 292];
	command[0] = b'"';
	let len = unsafe { GetSystemDirectoryA(command[1..].as_mut_ptr(), 260) } as usize;
	if (1..260).contains(&len) {
		let args = b"\\control.exe\" desk.cpl\0";
		command[1 + len..1 + len + args.len()].copy_from_slice(args);
		if unsafe { WinExec(command.as_ptr(), SW_SHOW as u32) } > 31 {
			return;
		}
	}
	h.error(c"Cannot open Display Properties.");
}

pub fn patches(d: &DrawItem) {
	let mut r = d.rect;
	// The owner-draw DC is borrowed from the static control.
	unsafe {
		DrawEdge(d.dc, &mut r, EDGE_SUNKEN, BF_RECT | BF_ADJUST);
	}
	for i in 0..16 {
		let mut rect = r;
		rect.left = r.left + (r.right - r.left) * i / 16;
		rect.right = r.left + (r.right - r.left) * (i + 1) / 16;
		unsafe {
			let brush = CreateSolidBrush(i as u32 * 0x111111);
			if !brush.is_null() {
				FillRect(d.dc, &rect, brush);
				DeleteObject(brush);
			}
		}
	}
}

fn sound(h: Dialog, p: &Panel) {
	let current = devices::mixer();
	let route = current.and_then(|_| devices::route()).filter(|&r| r <= 2);
	let mixer = current.unwrap_or_default();
	p.route.set(route.unwrap_or(0));
	p.mixer.set(mixer);
	for name in [
		"Automatic (use jack detection)",
		"Internal speaker only",
		"Headphones or line out only",
	] {
		h.add(OUTPUT, CB_ADDSTRING, name.as_bytes());
	}
	h.send(OUTPUT, CB_SETCURSEL, p.route.get() as usize, 0);
	h.enable(OUTPUT, route.is_some());
	for id in [LEFTVOL, RIGHTVOL, MUTED, ACTION] {
		h.enable(id, current.is_some());
	}
	h.text(STATUSLINE, match (current, route) {
		(None, _) => "The MacSnd driver is unavailable.",
		(_, None) => "Update MacSnd for manual output selection.",
		_ if mixer.HeadphonePlugged != 0 => "Headphones or line out connected.",
		_ => "Headphone jack empty.",
	});
	h.range(
		LEFTVOL,
		0,
		15,
		(mixer.MasterVolLeft.min(65535) + 2184) / 4369,
	);
	h.range(
		RIGHTVOL,
		0,
		15,
		(mixer.MasterVolRight.min(65535) + 2184) / 4369,
	);
	unsafe {
		CheckDlgButton(h.0, MUTED as i32, mixer.MasterMute);
	}
}

pub fn apply_sound(h: Dialog, p: &Panel) -> bool {
	let mut mixer = p.mixer.get();
	let route = h.send(OUTPUT, CB_GETCURSEL, 0, 0) as u32;
	mixer.MasterVolLeft = h.slider(LEFTVOL) * 4369;
	mixer.MasterVolRight = h.slider(RIGHTVOL) * 4369;
	mixer.MasterMute = unsafe { IsDlgButtonChecked(h.0, MUTED as i32) };
	if route > 2 || !devices::set_mixer(mixer) {
		return false;
	}
	if route != p.route.get() && !devices::set_route(route) {
		devices::set_mixer(p.mixer.get());
		return false;
	}
	p.route.set(route);
	p.mixer.set(mixer);
	true
}

pub fn test_sound(h: Dialog) {
	const ASYNC_ALIAS: u32 = 0x10001;
	if unsafe { PlaySoundA(c"SystemAsterisk".as_ptr().cast(), null_mut(), ASYNC_ALIAS) } == 0 {
		h.error(c"Windows could not play the test sound.");
	}
}

fn startup(h: Dialog, fw: &MAC_FIRMWARE) {
	for entry in fw.Entries.iter().take(fw.Count as usize) {
		h.add(ENTRIES, LB_ADDSTRING, bytes(entry));
	}
	if fw.Count > 0 {
		let initial = devices::default_entry(None).unwrap_or(fw.Selected);
		h.send(
			ENTRIES,
			LB_SETCURSEL,
			if initial < fw.Count {
				initial as usize
			} else {
				0
			},
			0,
		);
	}
	h.send(ENTRIES, LB_SETHORIZONTALEXTENT, 850, 0);
	h.enable(ENTRIES, fw.Count > 1);
	h.text(STATUSLINE, match fw.Count {
		_ if fw.Boot.Magic == 0 => "Requires MacInfo and the updated Mac99 boot files.",
		0 => "ARC reported no installed startup entries.",
		1 => "There is only one startup entry.",
		_ => "Changes take effect at the next ARC startup. Administrator privileges are required.",
	});
}

const KEYS: [&str; 5] = [
	"boot-device",
	"boot-file",
	"auto-boot?",
	"input-device",
	"output-device",
];

pub fn variable(h: Dialog, b: &MAC_BOOT) {
	let values = [
		bytes(&b.BootDevice),
		bytes(&b.BootFile),
		bytes(&b.AutoBoot),
		bytes(&b.Input),
		bytes(&b.Output),
	];
	if let Some(&value) = values.get(h.send(KEYLIST, CB_GETCURSEL, 0, 0) as usize) {
		if !value.is_empty() {
			h.raw(STATUSLINE, value);
		} else if b.Magic == 0 {
			h.text(STATUSLINE, "(no firmware data)");
		} else {
			h.text(STATUSLINE, "(empty or unavailable)");
		}
		h.raw(VALUE, value);
	}
}

pub fn command(h: Dialog) {
	let Some(&key) = KEYS.get(h.send(KEYLIST, CB_GETCURSEL, 0, 0) as usize) else {
		return;
	};
	let mut input = [0u8; 160];
	match h.input(VALUE, &mut input) {
		b"" => h.text(COMMAND, ""),
		v if key == "auto-boot?" && !matches!(v, b"true" | b"false") => {
			h.text(COMMAND, "Enter true or false.")
		}
		v => match core::str::from_utf8(v) {
			Ok(value) if value.is_ascii() => {
				h.format(COMMAND, format_args!("setenv {key} {value}"))
			}
			_ => h.text(COMMAND, "Use ASCII characters for Open Firmware."),
		},
	}
}

pub fn diagnostics(h: Dialog) {
	let (mut first, mut last) = (0i64, 0i64);
	let advancing = unsafe {
		let start = QueryPerformanceCounter(&mut first);
		Sleep(30);
		start != 0 && QueryPerformanceCounter(&mut last) != 0 && last > first
	};
	let mut info = MAC_INFO::default();
	let cpu = devices::read_info(&mut info);
	let usb = Tree::read().is_some_and(|tree| tree.data().Active != 0);
	let status = |ok: bool, s| if ok { s } else { "Unavailable" };
	h.format(
		REPORT,
		format_args!(
			"Memory pattern (256 KB):  {}\r\nPerformance counter:  {}\r\nProcessor ID:  \
			 {}\r\nMac99 firmware:  {}\r\nUSB controller:  {}\r\nAudio mixer:  {}\r\nDisplay \
			 gamma:  {}",
			Buffer::memory_test(),
			if advancing {
				"Advancing"
			} else {
				"Check failed"
			},
			status(cpu && info.Pvr != 0, "Read"),
			status(cpu && info.Firmware.Boot.Magic != 0, "Present"),
			status(usb, "Active"),
			status(devices::mixer().is_some(), "Responding"),
			status(devices::gamma(0).is_some(), "Supported")
		),
	);
	h.text(STATUSLINE, "Tests complete.");
}
