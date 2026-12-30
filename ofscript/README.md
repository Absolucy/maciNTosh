# OFScript

Write a small program with Rust syntax and run it in the Open Firmware interpreter on a Power Mac. The host compiler emits plain text. The Mac needs no extra runtime, Rust toolchain or FCode tokenizer.

```rust
fn main() {
	let model = property("/", "model");
	println("Model: ", model);
	if model == "PowerMac3,1" {
		println("Found a Sawtooth.");
	}
}
```

## Try it

From the repository root, use the host Rust toolchain.

```sh
cd ofscript
cargo build --release --locked
target/release/ofscript examples/count.ofs
target/release/ofscript --chrp examples/machine.ofs -o target/machine.chrp
tools/boot.sh target/machine.chrp
```

The first compiler invocation prints Forth for [count.ofs](examples/count.ofs). Enter the lines in order at an Open Firmware prompt. The last line calls the entry point and prints the sum of 1 through 10. Use `-o target/count.fth` to save the text.

The second invocation packages [machine.ofs](examples/machine.ofs) as a CHRP boot script. [boot.sh](tools/boot.sh) creates a disposable HFS disk, puts the script in its blessed System folder as `BootX`, boots OpenPowerMac and prints the serial console. It uses `parted`, `hfsutils`, and the following files under `$OPM` (default `/opt/openpowermac`).

- `src/build/tools/g4run/g4run`
- `roms/PowerMacG4_34.rom`

The emulated Sawtooth with Apple BootROM 4.2.8f1 printed the following lines.

```text
Model: PowerMac3,1
Boot path: /pci@f2000000/@d/mac-io@7/ata-4@1f000/disk@0:2,\\:tbxi
Open Firmware: OpenFirmware 3
```

After a diagnostic script returns, the ROM reports `try-$boot succeeded but returned anyway` and drops to the prompt. This is expected because the script finishes without loading an OS. The emulator also reports fresh NVRAM initialization at startup. The optional second argument to `boot.sh` sets the instruction budget, which defaults to 640000000.

## Run a file from the Mac's prompt

Copy `target/machine.chrp` as a binary file to the root of a firmware-readable HFS volume. On a New World Mac, hold Command-Option-O-F during startup to enter Open Firmware. Use `devalias` to identify the disk and `dir` to check the partition and filename. For the test image, the disk was `hd` and the HFS partition was 2.

```forth
dir hd:2,\
boot hd:2,\machine.chrp
```

Adjust the disk and partition for your machine. The named-file boot command worked at the emulated G4's prompt without replacing the existing `BootX` or changing a persistent boot setting. The script prints the device tree information and returns to the prompt.

## Language

The compiler uses `syn` 3 to parse the file and type-checks a subset of the syntax. Examples use the `.ofs` extension. A program has one `fn main()` with no parameters or result. Functions can appear in any order.

- Use `cell` for 32-bit integers, `bool` for flags, `&str` for address/length pairs and `()` for no result. Write unsuffixed integers in decimal, hexadecimal, binary or octal. Character and byte literals such as `'A'` and `b'\r'` are cells. The generated code uses explicit numeric bases.
- Declare constants with `const LIMIT: cell = 5 * 2;`. Use `let` and `let mut` with initializers. Local type annotations are optional. Blocks introduce scopes and can shadow bindings.
- Use `if`/`else` expressions, `while` loops, `return`, or a final expression without a semicolon. A semicolon discards the result, including both cells of a string.
- Arithmetic, bitwise operators and their compound assignments work on cells. Comparisons are signed, `>>` fills with zeros, division truncates toward zero and the remainder follows the dividend. Guard against division by zero and out-of-range shifts. There are no overflow checks.
- `&&` and `||` short-circuit. `!` negates a flag or inverts the bits of a cell. `==` and `!=` compare strings by byte content, including case.
- String literals use Rust escapes or raw string syntax. UTF-8 bytes pass through to the firmware. Use ASCII for predictable display on the Mac console. Generated lines stay within 78 bytes, including any escapes. Split longer literals across arguments to `print` or `println`.
- Each function compiles to a Forth word with static `value` slots for parameters and locals. The compiler rejects direct and indirect recursion. The words are non-reentrant. Redefining a program at the prompt uses more dictionary space.

## Optimizations

The compiler folds pure expressions involving literals and named constants, even within larger runtime expressions. For example, `emit('A' + 2 * 3)` becomes `d# 71 emit`. Constants may refer to later constants. Cycles, invalid shifts and invalid division in a required constant expression are errors. Ordinary runtime expressions retain the firmware operations when folding would fault. Calls and local bindings stay dynamic.

Only functions reachable from `main`, their storage and the required helper definitions are emitted. Unused functions still undergo type and recursion checks. Display functions share one block of Forth.

## Standard helpers

| Call | Effect |
| --- | --- |
| `min(a, b)`, `max(a, b)`, `abs(n)`, `clamp(n, low, high)` | Signed cell operations. Use ordered bounds for `clamp`. |
| `ascii_lower(n)` | Lowercase an ASCII character code. |
| `len(text)`, `byte_at(text, i)` | Byte length or zero-based byte value. Out-of-bounds reads return `-1`. |
| `slice(text, start, count)` | Borrow a range of bytes clipped to the string. Negative arguments are treated as zero. |
| `starts_with(text, prefix)`, `ends_with(text, suffix)` | Case-sensitive byte comparisons. |

## Firmware calls

| Call | Effect |
| --- | --- |
| `print(a, b, ...)`, `println(...)` | Print each argument in order. `println` adds a console newline. Cells print as signed decimal with a trailing space. |
| `print_hex(n)`, `emit(n)`, `spaces(n)` | Print a hexadecimal cell, a single character or a run of spaces. |
| `key_pressed()`, `key()`, `read_key()` | Check for input or block for a character. `read_key` prefers Apple's `get-key` to avoid flushing an unopened graphical console. |
| `get_msecs()`, `ms(n)` | Read the firmware millisecond counter or wait for a number of milliseconds. |
| `has_word(name)`, `has_node(path)` | Look up a firmware word or an absolute device-tree path. |
| `property(path, name)` | Read the first string of a NUL-terminated string property. Missing nodes, missing properties and empty values yield `""`. Use this for text properties only. |
| `property_cell(path, name)` | Decode the first 32-bit cell. A missing or short property returns zero. |
| `can_open(path)` | Try opening a device or file, close a successful handle and return a flag. |
| `probe_usb()` | Request a USB rescan if the ROM provides `probe-usb`. Success means the command ran. |
| `set_output(path)` | Select the Open Firmware console output device. Use `set_output("screen")` after closing a graphical menu to give Linux a display console during automatic startup. |
| `boot(path)` | Pass a device specifier to Apple's `$boot`. A successful OS handoff normally never returns. Returns false if the word is absent or throws, true if it returns normally. |
| `alloc_mem(len)`, `free_mem(addr, len)` | Allocate or free firmware scratch memory (`alloc-mem` / `free-mem`). |
| `mem_read_u8(addr)`, `mem_write_u8(addr, val)`, `mem_read_u32(addr)`, `mem_write_u32(addr, val)`, `mem_copy(src, dst, len)`, `mem_fill(addr, len, val)` | Byte/32-bit memory access and block copy/fill. |
| `str_addr(text)`, `str_from_mem(addr, len)` | Convert between `&str` and `(addr, len)` memory slices. |
| `dev_open(path)`, `dev_close(ih)`, `dev_seek(ih, lo, hi)`, `dev_read(ih, addr, len)`, `dev_write(ih, addr, len)` | Exception-safe Open Firmware device I/O (`open-dev`, `close-dev`, `seek`, `read`, `write`). |
| `set_nvram(name, value)` | Update an Open Firmware NVRAM variable via Apple's `$setenv`. |
| `reboot()`, `shutdown()` | Invoke `reset-all` or `shut-down` if present. |

To use another firmware word, declare its stack effect as a function signature. For example, the unsigned comparison word `u<` takes two cells and leaves one flag.

```rust
extern "forth" {
	#[link_name = "u<"]
	fn below(a: cell, b: cell) -> bool;
}

fn main() {
	println(below(1, 0xffff_ffff));
}
```

The compiler pushes arguments left to right, with the length on top for each string. Without `#[link_name]` it uses the function name verbatim. Only declare ordinary words with a fixed stack effect. The compiler trusts the declaration and cannot verify the firmware dictionary, account for a word that parses more input or prevent side effects.

## Indexed graphics

`screen_open()` opens and clears the display, returning true for a supported 8-bit indexed mode with a ROM font up to 8×16. Check the flag before drawing and call `screen_close()` when done. The helpers use the display driver's methods. They were exercised with an emulated Rage 128 Pro. Palette changes can persist after closing the screen.

| Call | Effect |
| --- | --- |
| `screen_width()`, `screen_height()`, `font_width()`, `font_height()` | Display and character dimensions in pixels. |
| `set_color(index, r, g, b)` | Set a palette entry. Use values from 0 to 255. |
| `rect(x, y, width, height, index)` | Fill a rectangle with a palette index. |
| `label(text, x, y, scale, ink, paper)` | Draw ROM glyphs with foreground and background palette indices. |
| `bitmap(data, x, y, width, scale)` | Draw complete rows of byte-sized palette indices. Width is measured before scaling, from 1 to 128. |

Coordinates start at the top left. Scaling is limited to 1–4. Out-of-bounds rectangles, glyphs and bitmap rows are skipped.

## Verification

```sh
cargo test --locked
cargo test --locked --test firmware -- --ignored
```

The second command runs [the same test program](tests/probe.ofs) as plain Forth under QEMU OpenBIOS and as a CHRP file under the Apple G4 ROM. It also checks the final stack depth. QEMU needs `qemu-system-ppc` and GNU `timeout`. To run just the Apple test, add `run_on_sawtooth` after `--ignored`.

The CHRP wrapper follows the [PowerPC CHRP binding, section 3.1.6](https://mirrors.apple2.org.za/www.bitsavers.org/pdf/apple/powerpc/CHRP/chrp1_7a.pdf#page=20) and the Mac compatibility list in [the existing BootX script](../boot_files_unin/System/BootX). It escapes comparison words for the boot parser and temporarily enables console output on ROMs with `ignore-output?`. Existing ARC boot files are unaffected. Physical Macs and other Apple ROM revisions remain untested.
