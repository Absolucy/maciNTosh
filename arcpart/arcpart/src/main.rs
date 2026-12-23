// SPDX-License-Identifier: GPL-2.0-only
//! arcpart.exe: a read-only partition viewer and planner launched from ARC
//! firmware.

#![no_std]
#![no_main]

mod disks;
mod firmware;
mod handoff;
#[cfg(feature = "handoff-test")]
mod handoff_test;
#[cfg(target_os = "windows")]
mod rt;
mod screen;

use core::{fmt::Write, panic::PanicInfo};
use disk::{Disk, ReadError};
use ui::{
	key::Decoder,
	surface::{HEIGHT, Surface, WIDTH},
	text::Text,
	viewer::{Action, Shown, Viewer},
};

// big buffers live in .bss so nothing needs a heap; the loader zero-fills them
static mut SCREEN: [u32; WIDTH * HEIGHT] = [0; WIDTH * HEIGHT];
static mut VIEWER: core::mem::MaybeUninit<Viewer> = core::mem::MaybeUninit::uninit();
static mut DISK: Disk = Disk::new();

/// ARC's clear-screen sequence (ArcClearScreen in arcunin/source/arc.h).
const CLEAR_SCREEN: &str = "\u{9B}2J";

#[unsafe(no_mangle)]
pub extern "C" fn arcpart_main(argc: u32, argv: *const u32, _envp: *const u32) -> u32 {
	if !firmware::is_present() {
		return 1;
	}
	let mut request = handoff::from_args(argc, argv);

	let fb = match screen::info() {
		Ok(fb) => fb,
		Err(e) => {
			println!("arcpart: framebuffer unusable ({e:?}), press a key");
			firmware::read_key();
			return 1;
		}
	};
	let list = disks::scan();
	if list.len == 0 {
		println!("arcpart: no disks found, press a key");
		firmware::read_key();
		return 0;
	}

	// SAFETY: one thread, and arcpart_main is the only code touching these
	let (pixels, disk) = unsafe { (&mut *(&raw mut SCREEN), &mut *(&raw mut DISK)) };
	let mut index = 0;
	let mut loaded = load(&list, index, disk);
	// SAFETY: same single owner as SCREEN and DISK.
	let viewer = unsafe { (&mut *(&raw mut VIEWER)).write(Viewer::new(request.is_some())) };
	let mut decoder = Decoder::default();
	let mut redraw = true;
	loop {
		if redraw {
			let entry = list.entries[index].expect("index stays below list.len");
			let mut detail = Text::<64>::new();
			let _ = write!(
				detail,
				"{} {}",
				entry.bus,
				entry.path.as_str().trim_end_matches('\0')
			);
			let shown = Shown {
				name: entry.name.as_str(),
				detail: detail.as_str(),
				disk: loaded.map(|()| &*disk),
				index,
				count: list.len,
				fb: Some(&fb),
			};
			let (w, h) = fb.screen_size();
			viewer.render(&shown, &mut Surface::new(pixels, w, h));
			screen::show(&pixels[..w * h], &fb);
		}
		let key = loop {
			if let Some(k) = decoder.feed(firmware::read_key()) {
				break k;
			}
		};
		#[cfg(feature = "handoff-test")]
		if viewer.viewing_disk()
			&& let (Some(req), ui::key::Key::Char(k), Ok(())) =
				(request.as_deref_mut(), key, loaded)
		{
			let entry = list.entries[index].expect("index stays below list.len");
			let path = entry.path.as_str().trim_end_matches('\0').as_bytes();
			if handoff_test::send(k, req, disk, path) {
				break;
			}
		}
		redraw = match viewer.key(key, loaded.ok().map(|()| &*disk)) {
			Action::NextDisk => {
				index = (index + 1) % list.len;
				loaded = load(&list, index, disk);
				viewer.reset();
				true
			}
			Action::Exit => break,
			Action::Submit => {
				let entry = list.entries[index].expect("index stays below list.len");
				let path = entry.path.as_str().trim_end_matches('\0').as_bytes();
				if let Some(req) = request.as_deref_mut()
					&& viewer.submit(req, disk, path)
				{
					break;
				}
				viewer.reset();
				true
			}
			Action::Redraw => true,
			Action::Nothing => false,
		};
	}
	let _ = firmware::Console.write_str(CLEAR_SCREEN);
	0
}

fn load(list: &disks::List, index: usize, disk: &mut Disk) -> Result<(), ReadError> {
	let entry = list.entries[index].expect("index stays below list.len");
	let mut src = disks::Source::open(&entry)?;
	disk.read(&mut src)
}

#[panic_handler]
fn panic(info: &PanicInfo) -> ! {
	println!("arcpart panic: {info}");
	loop {}
}
