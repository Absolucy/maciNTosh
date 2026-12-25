// SPDX-License-Identifier: GPL-2.0-only

use ofscript::{Format, compile};
use std::{
	io::{self, Write},
	process::{Command, Stdio},
};
use tempfile::NamedTempFile;

const SOURCE: &str = include_str!("probe.ofs");

fn check_output(console: &str) {
	for expected in [
		"sum \"ok\" = 129",
		"early: 14 110",
		"model: PowerMac3,1 matches=true",
		"missing: true",
		"escape: </BOOT-SCRIPT> &lt;",
		"signed: -2 -1 -1 -2147483648",
		"bits: 32 true",
		"math: 17 76 7 4",
		"bytes: 117 98 -1",
		"slice: ware.",
		"matches: truetrue",
		"lookup: true0",
		"skip: truefalse",
		"depth: 0",
	] {
		assert!(
			console.contains(expected),
			"missing {expected} in {console}"
		);
	}
}

#[test]
#[ignore = "requires OpenPowerMac, the Sawtooth ROM, parted and hfsutils"]
fn run_on_sawtooth() -> io::Result<()> {
	let mut script = NamedTempFile::new()?;
	let boot = compile(SOURCE, Format::Chrp).expect("compile CHRP test program");
	script.write_all(boot.as_bytes())?;
	let output = Command::new("tools/boot.sh")
		.arg(script.path())
		.stderr(Stdio::inherit())
		.output()?;
	let console = String::from_utf8_lossy(&output.stdout);
	assert!(output.status.success(), "{}\n{console}", output.status);
	check_output(&console);
	assert!(console.contains("\n0 > "), "{console}");
	Ok(())
}

#[test]
#[ignore = "requires qemu-system-ppc with OpenBIOS and GNU timeout"]
fn run_on_openbios() -> io::Result<()> {
	let forth = compile(SOURCE, Format::Forth).expect("compile OpenBIOS test program");
	let mut qemu = Command::new("timeout")
		.args([
			"15",
			"qemu-system-ppc",
			"-M",
			"mac99",
			"-nographic",
			"-monitor",
			"none",
			"-net",
			"none",
			"-no-reboot",
			"-prom-env",
			"auto-boot?=false",
		])
		.stdin(Stdio::piped())
		.stdout(Stdio::piped())
		.spawn()?;
	writeln!(
		qemu.stdin.take().expect("piped stdin"),
		"{forth}\npower-off"
	)?;
	let output = qemu.wait_with_output()?;
	let console = String::from_utf8_lossy(&output.stdout);
	assert!(output.status.success(), "{}\n{console}", output.status);
	// The serial console echoes definitions and reports stack depth in its
	// prompt.
	assert!(!console.contains("undefined word"), "{console}");
	check_output(&console);
	assert!(console.contains("\n0 > power-off"), "{console}");
	Ok(())
}
