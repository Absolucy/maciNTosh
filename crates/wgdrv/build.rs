// SPDX-License-Identifier: GPL-2.0-only
fn main() {
	let lib = concat!(env!("CARGO_MANIFEST_DIR"), "/../../nt4/lib");
	println!("cargo:rustc-link-search=native={lib}");
	println!("cargo:rerun-if-changed={lib}/NDIS.LIB");
	println!("cargo:rustc-link-lib=dylib:+verbatim=NDIS.LIB");
}
