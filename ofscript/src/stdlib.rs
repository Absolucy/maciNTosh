// SPDX-License-Identifier: GPL-2.0-only

//! Typed firmware words. A helper definition is included once, and only
//! when a reachable function calls it.

use crate::Ty::{self, Bool, Cell, Str, Unit};

// The firmware's two lookup words have different variable-size results.
// Normalize every failure to an empty (address, length) pair.
const PROPERTY: &str = ": ofs-property
  2swap find-package if
    get-package-property if 0 0 else
      dup if
        2dup + 1- c@ 0= if decode-string 2swap 2drop else 2drop 0 0 then
      then
    then
  else 2drop 0 0 then
;";

const CELL_PROPERTY: &str = ": ofs-cell-property
  2swap find-package if
    get-package-property if 0 else
      dup d# 4 < if 2drop 0 else decode-int -rot 2drop then
    then
  else 2drop 0 then
;";

// catch restores the original arguments on throw. Consume those as well
// as the throw code, keeping success and failure paths stack-balanced.
const CAN_OPEN: &str = ": ofs-can-open
  ['] open-dev catch if 2drop false exit then
  dup if close-dev true else drop false then
;";

const BOOT: &str = r#": ofs-boot
  " $boot" $find if
    catch dup if -rot 2drop then 0=
  else 2drop 2drop false then
;"#;

const PROBE_USB: &str = r#": ofs-probe-usb
  " probe-usb" $find if catch 0= else 2drop false then
;"#;

// Clip the starting byte and count to the original string. The result
// borrows the original bytes, so no scratch space is needed.
const SLICE: &str = ": ofs-slice
  >r 0 max over min tuck - >r + r> r> 0 max min
;";

const STARTS_WITH: &str = ": ofs-starts
  rot over < if drop 2drop false else comp 0= then
;";

const ENDS_WITH: &str = ": ofs-ends
  rot over - dup 0< if 2drop 2drop false exit then
  >r rot r> + -rot comp 0=
;";

// Apple's key flushes stdout, which may still be zero during a graphical
// auto-boot. get-key can read the keyboard without a console cursor.
const READ_KEY: &str = r#": ofs-key
  " get-key" $find if begin key? until execute else 2drop key then
;"#;

// A display uses the device's drawing methods and palette, never raw VRAM.
// One 2048-byte tile fits either an 8x16 ROM glyph at 4x or a row of
// 128 indexed pixels expanded 4x horizontally and vertically.
const DISPLAY: &str = include_str!("display.fth");

type Builtin = (&'static [Ty], Ty, &'static str, Option<&'static str>);

pub(crate) fn builtin(name: &str) -> Option<Builtin> {
	Some(match name {
		"min" => (&[Cell, Cell], Cell, "min", None),
		"max" => (&[Cell, Cell], Cell, "max", None),
		"abs" => (&[Cell], Cell, "abs", None),
		"clamp" => (&[Cell, Cell, Cell], Cell, ">r max r> min", None),
		"emit" => (&[Cell], Unit, "emit", None),
		"spaces" => (&[Cell], Unit, "0 max spaces", None),
		"print_hex" => (&[Cell], Unit, ".h", None),
		"ms" => (&[Cell], Unit, "ms", None),
		"get_msecs" => (&[], Cell, "get-msecs", None),
		"key" => (&[], Cell, "key", None),
		"key_pressed" => (&[], Bool, "key?", None),
		"read_key" => (&[], Cell, "ofs-key", Some(READ_KEY)),
		"ascii_lower" => (&[Cell], Cell, "lcc", None),
		"len" => (&[Str], Cell, "nip", None),
		"byte_at" => (
			&[Str, Cell],
			Cell,
			"swap over u> if + c@ else 2drop -1 then",
			None,
		),
		"slice" => (&[Str, Cell, Cell], Str, "ofs-slice", Some(SLICE)),
		"starts_with" => (&[Str, Str], Bool, "ofs-starts", Some(STARTS_WITH)),
		"ends_with" => (&[Str, Str], Bool, "ofs-ends", Some(ENDS_WITH)),
		"has_word" => (
			&[Str],
			Bool,
			"$find if drop true else 2drop false then",
			None,
		),
		"has_node" => (
			&[Str],
			Bool,
			"find-package if drop true else false then",
			None,
		),
		"property" => (&[Str, Str], Str, "ofs-property", Some(PROPERTY)),
		"property_cell" => (&[Str, Str], Cell, "ofs-cell-property", Some(CELL_PROPERTY)),
		"can_open" => (&[Str], Bool, "ofs-can-open", Some(CAN_OPEN)),
		"probe_usb" => (&[], Bool, "ofs-probe-usb", Some(PROBE_USB)),
		"boot" => (&[Str], Bool, "ofs-boot", Some(BOOT)),
		"screen_open" => (&[], Bool, "ofs-open", Some(DISPLAY)),
		"screen_close" => (&[], Unit, "ofs-close", Some(DISPLAY)),
		"screen_width" => (&[], Cell, "ofs-width", Some(DISPLAY)),
		"screen_height" => (&[], Cell, "ofs-height", Some(DISPLAY)),
		"font_width" => (&[], Cell, "char-width", Some(DISPLAY)),
		"font_height" => (&[], Cell, "char-height", Some(DISPLAY)),
		"set_color" => (&[Cell; 4], Unit, "ofs-color", Some(DISPLAY)),
		"rect" => (&[Cell; 5], Unit, "ofs-rect", Some(DISPLAY)),
		"label" => (
			&[Str, Cell, Cell, Cell, Cell, Cell],
			Unit,
			"ofs-label",
			Some(DISPLAY),
		),
		"bitmap" => (
			&[Str, Cell, Cell, Cell, Cell],
			Unit,
			"ofs-bitmap",
			Some(DISPLAY),
		),
		_ => return None,
	})
}
