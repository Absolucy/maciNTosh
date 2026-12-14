// SPDX-License-Identifier: GPL-2.0-only
//! Replays keys through the shared viewer and saves what it drew.

use color_eyre::eyre::{Result, WrapErr, bail};
use disk::{Disk, ReadError};
use std::{fs::File, io::BufWriter, path::Path};
use ui::{
	framebuffer::Info,
	key::Key,
	surface::Surface,
	viewer::{Action, Shown, Viewer},
};

/// A framebuffer like the ones ARC reports: QEMU's 800x600, or the
/// Sawtooth's 640x480 with rows padded to 768 pixels.
#[must_use]
pub fn fake_fb(width: u32, height: u32) -> Info {
	let stride = if width == 640 { 3072 } else { width * 4 };
	Info {
		physical: 0x8100_0000,
		length: stride * height,
		width,
		height,
		stride,
	}
}

/// "down,down,enter,m" style key names, as typed on the command line.
pub fn parse_keys(spec: &str) -> Result<Vec<Key>> {
	spec.split(',')
		.filter(|k| !k.is_empty())
		.map(|k| {
			Ok(match k {
				"up" => Key::Up,
				"down" => Key::Down,
				"left" => Key::Left,
				"right" => Key::Right,
				"home" => Key::Home,
				"end" => Key::End,
				"pgup" => Key::PageUp,
				"pgdn" => Key::PageDown,
				"enter" => Key::Enter,
				"esc" => Key::Esc,
				"tab" => Key::Tab,
				"space" => Key::Char(b' '),
				"backspace" => Key::Char(8),
				one if one.len() == 1 => Key::Char(one.as_bytes()[0]),
				other => bail!("unknown key {other:?}"),
			})
		})
		.collect()
}

/// (name, detail, what reading it gave) for each image.
pub type Loaded = (String, String, Result<Box<Disk>, ReadError>);

/// Renders the viewer for `disks` after `keys`, switching disks on Tab the
/// same way arcpart.exe does. Returns the final pixels (at `fb.screen_size()`)
/// and whether Esc exited.
pub fn run(disks: &[Loaded], keys: &[Key], fb: &Info) -> (Vec<u32>, bool) {
	let mut viewer = Viewer::default();
	let mut index = 0;
	let mut exited = false;
	for &key in keys {
		let disk = disks[index].2.as_deref().ok();
		match viewer.key(key, disk) {
			Action::NextDisk => {
				index = (index + 1) % disks.len();
				viewer.reset();
			}
			Action::Exit => {
				exited = true;
				break;
			}
			Action::Submit => unreachable!("standalone simulation"),
			Action::Redraw | Action::Nothing => {}
		}
	}
	let (w, h) = fb.screen_size();
	let mut pixels = vec![0u32; w * h];
	let (name, detail, disk) = &disks[index];
	let shown = Shown {
		name,
		detail,
		disk: disk.as_deref().map_err(|e| *e),
		index,
		count: disks.len(),
		fb: Some(fb),
	};
	viewer.render(&shown, &mut Surface::new(&mut pixels, w, h));
	(pixels, exited)
}

pub fn save_png(pixels: &[u32], (w, h): (usize, usize), path: &Path) -> Result<()> {
	let file =
		File::create(path).wrap_err_with(|| format!("failed to create {}", path.display()))?;
	let mut encoder = png::Encoder::new(BufWriter::new(file), w as u32, h as u32);
	encoder.set_color(png::ColorType::Rgb);
	encoder.set_depth(png::BitDepth::Eight);
	let rgb: Vec<u8> = pixels
		.iter()
		.flat_map(|p| [(p >> 16) as u8, (p >> 8) as u8, *p as u8])
		.collect();
	encoder.write_header()?.write_image_data(&rgb)?;
	Ok(())
}
