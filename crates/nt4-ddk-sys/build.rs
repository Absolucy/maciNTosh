// SPDX-License-Identifier: GPL-2.0-only
fn main() {
	let lib = concat!(env!("CARGO_MANIFEST_DIR"), "/../../nt4/lib");
	println!("cargo:rustc-link-search=native={lib}");
	for name in ["NTOSKRNL.LIB", "HAL.LIB"] {
		println!("cargo:rerun-if-changed={lib}/{name}");
		println!("cargo:rustc-link-lib=dylib:+verbatim={name}");
	}
}
