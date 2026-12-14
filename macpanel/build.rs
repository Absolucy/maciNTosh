// SPDX-License-Identifier: GPL-2.0-only
use std::{env, path::PathBuf, process::Command};

fn main() {
	for path in [
		"bindings.h",
		"ids.h",
		"../inc/macinfo.h",
		"../macsnddrv/inc/macsnd_ioctl.h",
	] {
		println!("cargo:rerun-if-changed={path}");
	}
	println!("cargo:rerun-if-env-changed=ENTII_DIR");
	let sdk = PathBuf::from(
		env::var_os("ENTII_DIR")
			.unwrap_or_else(|| "/home/lucy/Code/sources/misc/entii-for-workcubes".into()),
	)
	.join("nt4");
	let out = PathBuf::from(env::var_os("OUT_DIR").expect("cargo output directory"));
	// System libclang has no NT PPC frontend. Use its Win32 data model only
	// for constants and pointer-free driver records. Never import callbacks
	// or native handles from this parse.
	let constants = [
		"ABI_.*",
		"EM_LIMITTEXT",
		"QUERY_(INFO|USB)",
		"(GET|SET)_(MIXER|ROUTE)",
		"MAC_(GAMMA|ENTRIES)",
		"MACSND_MIX_MASTER_.*",
		"PSN_APPLY",
		"PSM_CHANGED",
		"PSH_(USEICONID|PROPSHEETPAGE)",
		"TVM_(INSERTITEMA|EXPAND|DELETEITEM)",
		"TBM_(SETRANGE|GETPOS|SETPOS)",
		"TVIF_TEXT",
		"TVE_EXPAND",
		"CPL_(INIT|GETCOUNT|INQUIRE|DBLCLK)",
	];
	let result = Command::new("bindgen")
		.args([
			"bindings.h",
			"--use-core",
			"--no-layout-tests",
			"--no-doc-comments",
			"--formatter",
			"none",
			"--allowlist-file",
			".*ids.h",
			"--with-derive-default",
			"--allowlist-type",
			"MAC_(INFO|TREE)|MACSND_MIXER_STATE",
			"--allowlist-var",
		])
		.arg(constants.join("|"))
		.arg("--output")
		.arg(out.join("bindings.rs"))
		.args([
			"--",
			"--target=i686-pc-windows-msvc",
			"-D_WIN32_WINNT=0x0400",
			"-D_PPC_",
			"-DWIN32",
			"-fms-extensions",
			"-Wno-pragma-pack",
			"-Wno-ignored-attributes",
		])
		.arg("-I")
		.arg(sdk.join("sdk"))
		.arg("-I")
		.arg(sdk.join("crt"))
		.status()
		.expect("bindgen CLI");
	assert!(result.success(), "NT4 bindings");
}
