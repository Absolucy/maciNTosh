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

// Apple's probe-usb resets root ports and assigns new USB addresses without
// deleting the old child nodes under each OHCI controller or clearing
// _usb-keyboard-list / /pseudo-hid/keyboard's static `usb-kbd-ihandles.
// Without deleting the old nodes first, open-dev matches the stale pre-probe
// keyboard@1 (dead USB address) instead of the newly enumerated node.
const PROBE_USB: &str = r#": ofs-clr-kids
  " delete-node" $find if
    >r begin dup child ?dup while r@ execute repeat drop r> drop
  else 2drop drop then
;
: ofs-clr-usb
  " _usb-openhci-list" $find if
    execute push-state
    begin
      ?dup while
        dup ofs-clr-kids to active-package
        " next-openhci" ['] evaluate catch if 2drop 0 then
    repeat
    pop-state
  else 2drop then
;
: ofs-probe-usb
  " probe-usb" $find if
    stdin @ ?dup if
      " remove-abort" rot ['] $call-method catch if 2drop drop then
    then
    " dev /pseudo-hid/keyboard" ['] evaluate catch if 2drop else
      " 0 to `usb-kbd-ihandles" ['] evaluate catch if 2drop then
      " device-end" ['] evaluate catch if 2drop then
    then
    " 0 to _usb-keyboard-list" ['] evaluate catch if 2drop then
    " 0 to _usb-mouse-list" ['] evaluate catch if 2drop then
    " 0 to _usb-eject-key-list" ['] evaluate catch if 2drop then
    ofs-clr-usb
    catch 0=
    " /pseudo-hid/keyboard" find-package if
      stdin @ ?dup if ihandle>phandle = else drop true then
      if
        " /pseudo-hid/keyboard" ['] input catch if 2drop else
          " stdin @ to _kbd-ihandle" ['] evaluate catch if 2drop then
        then
      then
    then
  else 2drop false then
;"#;

const DEV_OPEN: &str = ": ofs-dev-open
  ['] open-dev catch if 2drop 0 then
;";

const DEV_CLOSE: &str = ": ofs-dev-close
  dup if close-dev else drop then
;";

const DEV_SEEK: &str = r#": ofs-dev-seek
  rot >r " seek" r> ['] $call-method catch
  if 2drop 2drop drop false else 0>= then
;"#;

const DEV_READ: &str = r#": ofs-dev-read
  rot >r " read" r> ['] $call-method catch
  if 2drop 2drop drop -1 then
;"#;

const DEV_WRITE: &str = r#": ofs-dev-write
  rot >r " write" r> ['] $call-method catch
  if 2drop 2drop drop -1 then
;"#;

// Apple's $setenv expects ( value-addr value-len name-addr name-len -- ).
const SET_NVRAM: &str = r#": ofs-set-nvram
  2swap " $setenv" $find if
    catch if 2drop 2drop false else true then
  else 2drop 2drop 2drop false then
;"#;

const REBOOT: &str = r#": ofs-reboot
  " reset-all" $find if execute else 2drop then
;"#;

const SHUTDOWN: &str = r#": ofs-shutdown
  " shut-down" $find if execute else 2drop then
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
		"alloc_mem" => (&[Cell], Cell, "alloc-mem", None),
		"free_mem" => (&[Cell, Cell], Unit, "free-mem", None),
		"mem_read_u8" => (&[Cell], Cell, "c@", None),
		"mem_write_u8" => (&[Cell, Cell], Unit, "swap c!", None),
		"mem_read_u32" => (&[Cell], Cell, "l@", None),
		"mem_write_u32" => (&[Cell, Cell], Unit, "swap l!", None),
		"mem_copy" => (&[Cell, Cell, Cell], Unit, "move", None),
		"mem_fill" => (&[Cell, Cell, Cell], Unit, "fill", None),
		"str_addr" => (&[Str], Cell, "drop", None),
		"str_from_mem" => (&[Cell, Cell], Str, "0 max", None),
		"dev_open" => (&[Str], Cell, "ofs-dev-open", Some(DEV_OPEN)),
		"dev_close" => (&[Cell], Unit, "ofs-dev-close", Some(DEV_CLOSE)),
		"dev_seek" => (&[Cell, Cell, Cell], Bool, "ofs-dev-seek", Some(DEV_SEEK)),
		"dev_read" => (&[Cell, Cell, Cell], Cell, "ofs-dev-read", Some(DEV_READ)),
		"dev_write" => (&[Cell, Cell, Cell], Cell, "ofs-dev-write", Some(DEV_WRITE)),
		"set_nvram" => (&[Str, Str], Bool, "ofs-set-nvram", Some(SET_NVRAM)),
		"reboot" => (&[], Unit, "ofs-reboot", Some(REBOOT)),
		"shutdown" => (&[], Unit, "ofs-shutdown", Some(SHUTDOWN)),
		"set_output" => (&[Str], Unit, "output", None),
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
