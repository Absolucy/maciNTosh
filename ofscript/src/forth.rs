// SPDX-License-Identifier: GPL-2.0-only

use crate::fold::Value;
use proc_macro2::Span;
use std::fmt::Write;
use syn::{Error, Result};

// OpenBIOS silently truncates serial input at 80 characters.
pub(crate) const LINE_LIMIT: usize = 78;

/// Keep each group (e.g. a quoted string or "to name") on one console line.
pub(crate) struct Forth {
	pub text: String,
	column: usize,
	pub indent: usize,
	chrp: bool,
}

impl Forth {
	pub fn new(format: crate::Format) -> Self {
		Self {
			text: String::new(),
			column: 0,
			indent: 0,
			chrp: format == crate::Format::Chrp,
		}
	}

	pub fn push(&mut self, words: &str) {
		// Apple parses even standalone < and > as markup in BOOT-SCRIPT.
		// Escape before wrapping so the on-disk line is short enough too.
		let encoded;
		let words = if self.chrp && words.contains(['<', '>']) {
			encoded = words.replace('<', "&lt;").replace('>', "&gt;");
			&encoded
		} else {
			words
		};
		if self.column + words.len() + 1 > LINE_LIMIT {
			self.newline();
		}
		if self.column == 0 {
			self.column = (self.indent * 2).min(LINE_LIMIT.saturating_sub(words.len()));
			self.text.extend(std::iter::repeat_n(' ', self.column));
		} else {
			self.text.push(' ');
			self.column += 1;
		}
		self.text.push_str(words);
		self.column += words.len();
	}

	pub fn newline(&mut self) {
		if self.column != 0 {
			self.text.push('\n');
			self.column = 0;
		}
	}
}

pub(crate) fn literal(value: &Value, span: Span) -> Result<String> {
	match value {
		Value::Cell { bits, hex } => {
			if *bits < 0 || *hex {
				Ok(format!("h# {:x}", *bits as u32))
			} else {
				Ok(format!("d# {bits}"))
			}
		}
		Value::Bool(flag) => Ok(flag.to_string()),
		Value::Str(text) => {
			// IEEE 1275 " supports embedded hex bytes. Keep CHRP delimiters and
			// entities out of the text seen by the bootinfo parser as well.
			let mut words = String::from("\" ");
			for byte in text.bytes() {
				match byte {
					b'"' | b'<' | b'>' | b'&' | 0..=31 | 127.. => {
						write!(words, "\"({byte:02x})").expect("writing to String");
					}
					_ => words.push(char::from(byte)),
				}
			}
			words.push('"');
			if words.len() > LINE_LIMIT {
				return Err(Error::new(
					span,
					"string exceeds the firmware line limit after escaping, split it into shorter \
					 literals",
				));
			}
			Ok(words)
		}
	}
}

// The Sawtooth ROM prints .d as unsigned. Print the sign separately,
// including for the cell whose unsigned magnitude is 0x80000000.
pub(crate) const DECIMAL: &str = ": ofs-dec
  dup 0< if d# 45 emit negate then
  base @ swap decimal u. base !
;";

// ( addr1 len1 addr2 len2 -- equal? ), comp takes one length.
pub(crate) const STR_EQ: &str = ": ofs-str=
  rot over = if comp 0= else drop 2drop false then
;";
