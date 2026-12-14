// SPDX-License-Identifier: GPL-2.0-only
fn main() {
	let scsiport = concat!(env!("CARGO_MANIFEST_DIR"), "/../../nt4/lib/SCSIPORT.LIB");
	println!("cargo:rerun-if-changed={scsiport}");
	println!("cargo:rustc-link-arg-bins={scsiport}");
}
