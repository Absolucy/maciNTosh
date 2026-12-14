#!/bin/bash
# builds stage2 + arcpart.exe and packs them into a fresh copy of the local
# boot iso. never touches the release files, everything lands in $1.
#
# usage: tools/stage.sh <out-dir>
# ARCPART_FEATURES=handoff-test builds the test-only request generator in.
set -euo pipefail

out=${1:?usage: stage.sh <out-dir>}
here=$(cd "$(dirname "$0")/.." && pwd)
repo=$(cd "$here/.." && pwd)
base_iso=$HOME/Documents/maciNTosh-releases/local/nt_arcfw_mac99_local.iso

firmware=$repo/arcunin
if [[ ${ARCPART_QEMU_TEST:-0} == 1 || ${ARCPART_RECOVERY_TEST:-0} == 1 ]]; then
	flag=ARCPART_QEMU_TEST
	if [[ ${ARCPART_RECOVERY_TEST:-0} == 1 ]]; then flag=ARCPART_RECOVERY_TEST; fi
	# Never leave test objects in the normal firmware build.
	tmp=$(mktemp -d)
	trap 'rm -rf "$tmp"' EXIT
	ln -s "$repo/baselibc" "$repo/inc" "$tmp/"
	mkdir "$tmp/arcunin"
	ln -s "$firmware"/{Makefile,of.ld,baselibc,gccle,source} "$tmp/arcunin/"
	firmware=$tmp/arcunin
	make -C "$firmware" -j4 -f Makefile -f - <<<"DEFINES += -D$flag" >/dev/null
else
	make -C "$firmware" >/dev/null
fi
make -C "$repo/arcloader_unin" >/dev/null
(cd "$here" && cargo +nt-ppc build -p arcpart --target powerpcle-pc-windows-msvc --release \
	${ARCPART_FEATURES:+--features "$ARCPART_FEATURES"})
exe=$here/target/powerpcle-pc-windows-msvc/release/arcpart.exe

rm -rf "$out/iso"
mkdir -p "$out/iso"
xorriso -osirrox on -indev "$base_iso" -extract / "$out/iso" 2>/dev/null
chmod -R u+w "$out/iso"
cp "$firmware/stage2.elf" "$out/iso/stage2.elf"
cp "$repo/arcloader_unin/stage1.elf" "$out/iso/stage1.elf"
mcopy -o -i "$out/iso/drivers.img" "$exe" ::/arcpart.exe
echo "drivers.img:$(mdir -i "$out/iso/drivers.img" :: | grep 'bytes free')"

xorriso -as mkisofs -V NT_arcfw -J -r -hfsplus -hfs-bless-by p /System \
	-hfsplus-file-creator-type UNIX tbxi /System/BootX \
	-hfsplus-file-creator-type ddsk DDim /boot.img \
	-hfsplus-file-creator-type ddsk DDim /drivers.img \
	-o "$out/boot.iso" "$out/iso" 2>/dev/null
echo "staged $out/boot.iso"
