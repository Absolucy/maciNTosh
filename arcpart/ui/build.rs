// SPDX-License-Identifier: GPL-2.0-only
//! Bakes Liberation Sans into antialiased glyph masks so the firmware build
//! needs no font parser. Output: `faces.rs` (metrics) and `glyphs.bin` (alpha).

use fontdue::{Font, FontSettings};
use std::{env, fmt::Write, fs, path::Path};

/// (const name, file, pixel size), matching the mockup's 15 px body and
/// 14 px headers, bar labels and key hints.
const FACES: [(&str, &str, f32); 8] = [
	("REGULAR", "LiberationSans-Regular.ttf", 15.0),
	("BOLD", "LiberationSans-Bold.ttf", 15.0),
	("SMALL", "LiberationSans-Regular.ttf", 14.0),
	("SMALL_BOLD", "LiberationSans-Bold.ttf", 14.0),
	("XGA_REGULAR", "LiberationSans-Regular.ttf", 18.0),
	("XGA_BOLD", "LiberationSans-Bold.ttf", 18.0),
	("XGA_SMALL", "LiberationSans-Regular.ttf", 16.0),
	("XGA_SMALL_BOLD", "LiberationSans-Bold.ttf", 16.0),
];

/// Non-ASCII characters the screens use: middle dot and arrows.
const EXTRA: [char; 5] = ['\u{B7}', '\u{2190}', '\u{2191}', '\u{2192}', '\u{2193}'];

fn main() {
	let out_dir = env::var("OUT_DIR").expect("cargo sets OUT_DIR");
	let mut alpha = Vec::new();
	let mut code = String::new();
	for (name, file, px) in FACES {
		let path = Path::new("fonts").join(file);
		println!("cargo::rerun-if-changed={}", path.display());
		let data = fs::read(&path).expect("font file is vendored next to build.rs");
		let font = Font::from_bytes(data, FontSettings::default()).expect("valid TTF");
		let line = font.horizontal_line_metrics(px).expect("horizontal font");
		let _ = writeln!(
			code,
			"pub static {name}: Face = Face {{ ascent: {}, line_height: {}, glyphs: &[",
			line.ascent.round() as i32,
			line.new_line_size.round() as i32
		);
		for ch in (' '..='~').chain(EXTRA) {
			assert!(
				font.lookup_glyph_index(ch) != 0 || ch == ' ',
				"{file} lacks {ch:?}"
			);
			let (m, bitmap) = font.rasterize(ch, px);
			let _ = writeln!(
				code,
				"\tGlyph {{ ch: {ch:?}, advance: {}, x: {}, top: {}, w: {}, h: {}, offset: {} }},",
				m.advance_width.round() as i32,
				m.xmin,
				m.ymin + m.height as i32,
				m.width,
				m.height,
				alpha.len()
			);
			alpha.extend_from_slice(&bitmap);
		}
		code.push_str("] };\n");
	}
	fs::write(Path::new(&out_dir).join("faces.rs"), code).expect("write faces.rs");
	fs::write(Path::new(&out_dir).join("glyphs.bin"), alpha).expect("write glyphs.bin");
}
