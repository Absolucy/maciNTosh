#!/bin/bash
# SPDX-License-Identifier: GPL-2.0-only
set -euo pipefail

# Build bootmenu.chrp, bootmenu.img (800 KiB HFS partition image), and
# bootmenu-usb.img (bootable APM+HFS USB stick image with built-in installer).
#
# Usage: build_usb.sh [OUTPUT_DIR]
# Requires: parted, hfsutils (hformat, hmkdir, hcopy, hattrib, humount), cargo.

script_dir=$(cd -- "$(dirname -- "$0")" && pwd)
ofscript_dir=$(cd -- "$script_dir/.." && pwd)
out_dir=${1:-"$ofscript_dir/target/bootmenu"}
mkdir -p "$out_dir"
out_dir=$(realpath -e -- "$out_dir")

bin="$ofscript_dir/target/release/ofscript"
if [[ ! -x $bin ]]; then
	cargo build --manifest-path "$ofscript_dir/Cargo.toml" --release --locked
fi

chrp="$out_dir/bootmenu.chrp"
part_img="$out_dir/bootmenu.img"
usb_img="$out_dir/bootmenu-usb.img"

"$bin" --chrp --description "Boot Menu" "$script_dir/bootmenu.ofs" -o "$chrp"

# Isolate hfsutils's ~/.hcwd state in a temp home directory.
tmp=$(realpath -e -- "${TMPDIR:-/tmp}")
work=$(mktemp -d "$tmp/bootmenu-build.XXXXXXXX")
trap 'rm -rf -- "$work"' EXIT
export HOME="$work"

# 1. Build the 800 KiB (1600 sectors) raw HFS partition image installed onto hd:0.
rm -f "$part_img"
truncate -s 819200 "$part_img"
hformat -l BootMenu "$part_img" >/dev/null
hmkdir :System
# Sawtooth BootROM needs a sibling root entry alongside :System to find BootX.
hcopy -r /dev/null :mach_kernel
hcopy -r "$chrp" :System:BootX
hattrib -t tbxi -c UNIX :System:BootX
hattrib -b :System
humount

# 2. Build the 3 MiB bootable APM + HFS USB stick image.
rm -f "$usb_img"
truncate -s 3M "$usb_img"
parted -s "$usb_img" mklabel mac mkpart BootMenuUSB hfs 64s 100%
hformat -l BootMenuUSB "$usb_img" 1 >/dev/null
hmkdir :System
hcopy -r /dev/null :mach_kernel
hcopy -r "$chrp" :System:BootX
hcopy -r "$chrp" :bootmenu.chrp
hcopy -r "$part_img" :bootmenu.img
hattrib -t tbxi -c UNIX :System:BootX
hattrib -b :System
humount

echo "Built:"
ls -lh "$chrp" "$part_img" "$usb_img"
