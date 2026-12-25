// SPDX-License-Identifier: GPL-2.0-only

use ofscript::{Format, compile};

fn forth(src: &str) -> String {
	compile(src, Format::Forth).expect("valid script")
}

fn rejected(src: &str, message: &str) {
	let error = compile(src, Format::Forth).expect_err(src);
	assert!(error.to_string().contains(message), "{src}: {error}");
}

#[test]
fn layout_constants_fold_in_any_declaration_order() {
	let code = forth(
		"const X: cell = (WIDTH - ITEM) / 2;
		const ITEM: cell = 4 * PAD + 120;
		const PAD: cell = 8;
		const WIDTH: cell = 1024;
		fn main() { emit(X + 2 * PAD); }",
	);
	assert!(code.contains("d# 452 emit"), "{code}");
	assert!(!code.contains("sm/rem"));
}

#[test]
fn folding_respects_signed_cell_math_and_logical_right_shift() {
	for (expr, word) in [
		("10 + 0x10 * 0b100", "d# 74"),
		("0xffff_ffff + 2", "d# 1"),
		("0x7fff_ffff + 1", "h# 80000000"),
		("0x8000_0000 * 3 - 1", "d# 2147483647"),
		("-0x8000_0000", "h# 80000000"),
		("-7 / 3", "h# fffffffe"),
		("-7 % 3", "h# ffffffff"),
		("((0xff << 8) | 0x0f) ^ 0xff", "d# 65520"),
		("(!0 & 0xffff_ffff) >> 31", "d# 1"),
		("(-1 < 1) && (0x10 == 16) && (3 >= 3)", "true"),
		("!(false || 3 > 2)", "false"),
		(r#""usb" == "usb" && "A" != "a""#, "true"),
	] {
		let code = forth(&format!("fn main() {{ {expr}; }}"));
		assert!(code.contains(&format!("{word} drop")), "{expr}: {code}");
		assert_eq!(code.lines().count(), 4, "{expr}: {code}");
	}
}

#[test]
fn key_literals_are_cell_values() {
	let code = forth(
		r#"const ESC: cell = b'\x1b'; fn main() {
		emit(ESC); emit('U' + 32); emit('\r'); emit(b'\xff'); emit('λ');
	}"#,
	);
	for n in [27, 117, 13, 255, 955] {
		assert!(code.contains(&format!("d# {n} emit")), "{code}");
	}
}

#[test]
fn assignments_and_parameter_shadowing_prevent_constant_substitution() {
	let code = forth(
		"const X: cell = 20;
		fn show(X: cell) { emit(X + 3 * 4); }
		fn main() {
			{ let mut X = X + 1; X += 2 * 3; show(X); }
			show(X + 1);
		}",
	);
	assert!(code.contains("of1-show-0 d# 12 + emit"), "{code}");
	assert!(code.contains("d# 21 to of2-main-0"), "{code}");
	assert!(code.contains("of2-main-0 d# 6 + to of2-main-0"), "{code}");
	assert!(code.contains("d# 21 of1-show"), "{code}");
}

#[test]
fn calls_and_side_effects_stay_in_their_short_circuit_branches() {
	let code = forth(
		r#"extern "forth" { fn probe() -> bool; }
		fn main() {
			false && probe();
			true || { emit('!'); probe() };
			emit(key() * 0);
		}"#,
	);
	assert!(code.contains("false if probe else false then"), "{code}");
	assert!(code.contains("true if true else d# 33 emit"), "{code}");
	assert!(code.contains("key d# 0 * emit"), "{code}");
	rejected("fn main() { false && 1; }", "expected bool");
	rejected("fn main() { true || missing(); }", "unknown function");
}

#[test]
fn invalid_math_never_traps_the_host_or_evaluates_an_untaken_path() {
	for expr in ["1 / 0", "1 % 0", "0x80000000 / -1", "1 << 32", "1 >> -1"] {
		rejected(
			&format!("const X: cell = {expr}; fn main() {{}}"),
			"in constant expression",
		);
		let guarded = forth(&format!(
			"fn main() {{ if key_pressed() {{ emit({expr}); }} }}"
		));
		assert!(guarded.contains("key? if"));
		let dead = forth(&format!(
			"const SKIP: bool = true || ({expr} == 0); fn main() {{ SKIP; }}"
		));
		assert!(dead.contains("true drop"), "{dead}");
	}
}

#[test]
fn malformed_constants_are_rejected_even_if_unused() {
	rejected(
		"const A: cell = B; const B: cell = A; fn main() {}",
		"cyclic constant",
	);
	rejected("const A: cell = A + 1; fn main() {}", "cyclic constant");
	rejected("const A: cell = B; fn main() {}", "unknown constant");
	rejected(
		"const A: cell = 0; const A: cell = 1; fn main() {}",
		"duplicate constant",
	);
	rejected(
		"const A: cell = 1; fn A() {} fn main() {}",
		"duplicate or reserved",
	);
	rejected("const X: cell = key(); fn main() {}", "constant expression");
	rejected("const X: cell = 1 < 2; fn main() {}", "expected cell");
	rejected(
		"const X: bool = true || 7; fn main() {}",
		"constant expression",
	);
}
