// SPDX-License-Identifier: GPL-2.0-only

use ofscript::{Format, compile, compile_chrp};
use std::{fs, io, process::Command};

fn forth(src: &str) -> String {
	compile(src, Format::Forth).expect("valid script")
}

fn rejects(src: &str, msg: &str) {
	let error = compile(src, Format::Forth).expect_err(src);
	assert!(error.to_string().contains(msg), "{src}: {error}");
}

#[test]
fn prompt_program_is_self_contained() {
	assert_eq!(
		forth(r#"fn main() { println("Hello, Mac!"); }"#),
		": of0-main\n  \" Hello, Mac!\" type cr\n;\nof0-main\n"
	);
}

#[test]
fn functions_precede_callers_and_names_survive_case_folding() {
	let code = forth("fn main() { f(); F(); } fn f() { F(); } fn F() {}").to_lowercase();
	let definitions: Vec<_> = code.lines().filter(|l| l.starts_with(": ")).collect();
	assert_eq!(definitions, [": of2-f", ": of1-f", ": of0-main"]);
}

#[test]
fn unused_functions_and_their_helpers_are_omitted_but_checked() {
	let code = forth("fn main() { emit(65); } fn unused() { screen_open(); boot(\"foo\"); }");
	assert_eq!(code, forth("fn main() { emit(65); }"));
	rejects(
		"fn main() {} fn unused() { min(true, 2); }",
		"expected cell",
	);
	rejects("fn main() {} fn unused() { unused(); }", "recursive");
}

#[test]
fn helpers_are_shared_and_respect_the_firmware_line_limit() {
	let boot = compile(
		r#"fn main() {
		if screen_open() {
			rect(0, 0, screen_width(), screen_height(), 0);
			label("Test", 1, 1, 2, 255, 0);
			bitmap("abcd", 1, 32, 2, 1);
			screen_close();
		}
	}"#,
		Format::Chrp,
	)
	.expect("compile display calls");
	assert_eq!(boot.matches(": ofs-open\n").count(), 1);
	assert!(boot.lines().all(|line| line.len() <= 78));
	assert!(!boot.contains("ofs-boot"));
}

#[test]
fn recovery_selects_the_console_before_booting() {
	let code = compile(include_str!("../bootmenu/bootmenu.ofs"), Format::Chrp)
		.expect("compile the PowerXP menu");
	let (before, after) = code
		.split_once(r#"" screen" output"#)
		.expect("restore stdout");
	let (_, branch) = before.rsplit_once("ofs-close").expect("close menu display");
	assert!(branch.contains(r#"" hd:4,\flash""#));
	assert!(after.contains("ofs-boot"));
}

#[test]
fn numeric_literals_ignore_the_prompt_base() {
	let code = forth("fn main() { 10; 0x10; 0b100; 4_294_967_295; }");
	assert!(code.contains("d# 10 drop"));
	assert!(code.contains("h# 10 drop"));
	assert!(code.contains("d# 4 drop"));
	assert!(code.contains("h# ffffffff drop"));
	rejects("fn main() { 4294967296; }", "too large");
	rejects("fn main() { 42u64; }", "unsuffixed");
}

#[test]
fn local_shadowing_and_discards_preserve_stack_widths() {
	let code = forth(
		r#"fn main() {
		let x = "outer";
		{ let x = len(x); x; }
		x;
	}"#,
	);
	assert!(code.contains("of0-main-0 of0-main-0-n nip to of0-main-1"));
	assert!(code.contains("of0-main-1 drop"));
	assert!(code.contains("of0-main-0 of0-main-0-n 2drop"));
	rejects("fn main() { { let x = 1; } x; }", "unknown binding");
	rejects("fn main() { let x = 1; x += 1; }", "immutable");
}

#[test]
fn invalid_calls_and_recursive_functions_fail_before_emission() {
	rejects("", "missing fn main");
	rejects("fn main(x: cell) {}", "no arguments");
	rejects("fn main() { other(); }", "unknown function");
	rejects("fn main() { ms(1,2); }", "expected 1 argument");
	rejects("fn main() { ms(true); }", "expected cell");
	rejects("fn main() {} fn main() {}", "duplicate");
	rejects("fn main() { main(); }", "recursive");
	rejects("fn main() { f(); } fn f() { main(); }", "recursive");
	rejects("unsafe fn main() {}", "plain fn");
	rejects("fn main() { #[cfg(test)] ms(1); }", "unsupported attribute");
}

#[test]
fn branches_must_agree_on_stack_effect() {
	rejects("fn main() { if 1 { } }", "expected bool");
	rejects(
		"fn main() { if true { 1 } else { false }; }",
		"expected bool",
	);
	rejects("fn main() { return 1; }", "expected ()");
	rejects("fn main() {} fn x() -> cell { 1; }", "expected cell");
	rejects("fn main() { while true { 42 } }", "expected ()");
	let code = forth(include_str!("probe.ofs"));
	assert!(code.contains("drop drop drop d# 12 exit"));
}

#[test]
fn external_calls_require_a_single_word_and_a_declared_stack_effect() {
	let code = forth(
		r#"extern "forth" { #[link_name = "c@"] fn byte(p: cell) -> cell; }
		fn main() { byte(0x1234); }"#,
	);
	assert!(code.contains("h# 1234 c@ drop"));
	rejects(
		r#"extern "forth" { #[link_name = "dup +"] fn twice(); }
		fn main() {}"#,
		"one ASCII firmware word",
	);
	rejects(
		r#"extern "forth" { fn foo(p: cell); } fn main() { foo("x"); }"#,
		"expected cell",
	);
}

#[test]
fn strings_cannot_terminate_a_boot_script() {
	let source =
		r#"fn main() { let x = key(); println("\"\n</BOOT-SCRIPT>&lt;", x < 2 && x > 2); }"#;
	let boot = compile(source, Format::Chrp).expect("valid CHRP");
	assert!(boot.starts_with("<CHRP-BOOT>\n"));
	assert!(boot.ends_with("</BOOT-SCRIPT>\n</CHRP-BOOT>\n"));
	assert_eq!(boot.matches("</BOOT-SCRIPT>").count(), 1);
	assert!(boot.contains(r#""(22)"(0a)"(3c)/BOOT-SCRIPT"(3e)"(26)lt;"#));
	assert!(boot.contains("&lt; if"));
	assert!(boot.contains("&gt; else"));
	assert!(forth(source).contains("< if"));
}

#[test]
fn firmware_lines_are_bounded_even_after_escaping() {
	for src in [
		include_str!("probe.ofs"),
		include_str!("../examples/machine.ofs"),
		include_str!("../examples/count.ofs"),
		include_str!("../bootmenu/bootmenu.ofs"),
	] {
		for format in [Format::Forth, Format::Chrp] {
			let output = compile(src, format).expect("compile example");
			if format == Format::Chrp {
				assert!(
					output.len() < 65536,
					"CHRP script exceeds Apple OF 64 KiB limit: {} bytes",
					output.len()
				);
			}
			for line in output.lines() {
				assert!(line.is_ascii() && line.len() <= 78, "{line:?}");
			}
		}
	}
	rejects(
		&format!("fn main() {{ print(\"{}\"); }}", "x".repeat(76)),
		"line limit",
	);
}

#[test]
fn cli_reports_source_location_and_preserves_files_on_error() -> io::Result<()> {
	let dir = tempfile::tempdir()?;
	let input = dir.path().join("example.ofs");
	let output = dir.path().join("output.of");
	let run = || {
		Command::new(env!("CARGO_BIN_EXE_ofscript"))
			.arg(&input)
			.arg("-o")
			.arg(&output)
			.output()
	};
	fs::write(&input, "fn main() {\n    unknown();\n}")?;
	fs::write(&output, "previous")?;
	let failed = run()?;
	assert!(!failed.status.success());
	assert!(String::from_utf8_lossy(&failed.stderr).contains("example.ofs:2:5: unknown function"));
	assert_eq!(fs::read_to_string(&output)?, "previous");

	let valid = "fn main() {}";
	fs::write(&input, valid)?;
	assert!(run()?.status.success());
	assert_eq!(fs::read_to_string(&output)?, forth(valid));
	fs::remove_file(&output)?;
	fs::hard_link(&input, &output)?;
	assert!(!run()?.status.success());
	assert_eq!(fs::read_to_string(&input)?, valid);
	Ok(())
}

#[test]
fn chrp_custom_description_and_io_builtins() {
	let src = r#"
fn main() {
	let buf = alloc_mem(64);
	mem_fill(buf, 64, 0);
	mem_write_u8(buf, 0x50);
	mem_write_u32(buf + 4, 1);
	let ih = dev_open("hd:0");
	if ih != 0 {
		let _ok = dev_seek(ih, 512, 0);
		let _r = dev_read(ih, buf, 512);
		let _w = dev_write(ih, buf, 512);
		dev_close(ih);
	}
	let _nv = set_nvram("boot-device", str_from_mem(buf, 1));
	free_mem(buf, 64);
}
"#;
	let out = compile_chrp(src, "Boot Menu").expect("compile custom CHRP");
	assert!(out.contains("<DESCRIPTION>\nBoot Menu\n</DESCRIPTION>"));
	assert!(out.contains("ofs-dev-open"));
	assert!(out.contains("ofs-set-nvram"));
	assert!(compile_chrp("fn main() {}", "Bad<Tag>").is_err());
}
