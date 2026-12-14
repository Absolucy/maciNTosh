// SPDX-License-Identifier: GPL-2.0-only
//! Linux test harness: runs the same parser and screens as arcpart.exe
//! against disk image files, always read-only.

mod image;
mod inspect;
mod render;

use clap::{Parser, Subcommand};
use color_eyre::eyre::{Result, eyre};
use disk::{Disk, ReadError};
use image::ImageFile;
use std::path::{Path, PathBuf};

#[derive(Parser)]
struct Cli {
	#[command(subcommand)]
	command: Command,
}

#[derive(Subcommand)]
enum Command {
	/// Print both raw maps and the derived regions.
	Inspect { image: PathBuf },
	/// Replay keys through the viewer and save the screen as a PNG.
	Render {
		/// Where to write the rendered PNG.
		#[arg(short, long)]
		out: PathBuf,
		/// Comma-separated keys: up, down, enter, tab, esc, m, ...
		#[arg(short, long, default_value = "")]
		keys: String,
		/// Header detail for the first image, to match a firmware screenshot.
		#[arg(long)]
		detail: Option<String>,
		/// Framebuffer size to draw for: 1024x768, 800x600 or 640x480.
		#[arg(long, default_value = "800x600")]
		size: String,
		/// Disk images, shown in order; Tab cycles through them.
		#[arg(required = true)]
		images: Vec<PathBuf>,
	},
}

fn load(path: &Path) -> Result<Result<Box<Disk>, ReadError>> {
	let mut src = ImageFile::open(path)?;
	let mut disk = Box::new(Disk::new());
	Ok(disk.read(&mut src).map(|()| disk))
}

fn main() -> Result<()> {
	color_eyre::install()?;
	match Cli::parse().command {
		Command::Inspect { image } => {
			let disk = load(&image)?
				.map_err(|e| eyre!("read failed at sector {} (code {})", e.lba, e.code))?;
			print!("{}", inspect::report(&disk));
		}
		Command::Render {
			out,
			keys,
			detail,
			size,
			images,
		} => {
			let mut disks = images
				.iter()
				.enumerate()
				.map(|(i, path)| {
					let name = format!("hd{i:02}");
					let detail = path
						.file_name()
						.map_or_else(String::new, |n| n.to_string_lossy().into_owned());
					Ok((name, detail, load(path)?))
				})
				.collect::<Result<Vec<_>>>()?;
			if let Some(detail) = detail {
				disks[0].1 = detail;
			}
			let (w, h) = size
				.split_once('x')
				.and_then(|(w, h)| Some((w.parse().ok()?, h.parse().ok()?)))
				.ok_or_else(|| eyre!("--size wants WIDTHxHEIGHT, got {size:?}"))?;
			let fb = render::fake_fb(w, h);
			fb.validate().map_err(|e| eyre!("bad size: {e:?}"))?;
			let (pixels, exited) = render::run(&disks, &render::parse_keys(&keys)?, &fb);
			render::save_png(&pixels, fb.screen_size(), &out)?;
			if exited {
				println!("viewer exited on Esc");
			}
		}
	}
	Ok(())
}
