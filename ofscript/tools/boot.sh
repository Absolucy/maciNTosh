#!/bin/bash
# SPDX-License-Identifier: GPL-2.0-only
set -euo pipefail

usage() {
	cat <<'EOF'
Usage: boot.sh FILE [MAX_INSTRUCTIONS]

Boot an ofscript --chrp file in OpenPowerMac and print the serial console.
Requires parted, hfsutils, g4run and the Sawtooth PowerMacG4_34.rom.
Set OPM to the OpenPowerMac directory (default /opt/openpowermac).
The default instruction budget is 640000000. Increase it for longer programs.
EOF
}

if [[ ${1:-} == -h || ${1:-} == --help ]]; then
	usage
	exit 0
fi
max=${2-640000000}
if (( $# < 1 || $# > 2 )) || [[ ! $max =~ ^[1-9][0-9]*$ ]]; then
	usage >&2
	exit 2
fi
src=$(realpath -e -- "$1")
if [[ ! -f $src ]] || ! grep -q '^<CHRP-BOOT>' "$src"; then
	echo "Expected a boot script generated with ofscript --chrp" >&2
	exit 2
fi
opm=$(realpath -e -- "${OPM:-/opt/openpowermac}")
runner=$opm/src/build/tools/g4run/g4run
rom=$opm/roms/PowerMacG4_34.rom
if [[ ! -x $runner || ! -r $rom ]]; then
	echo "Need executable $runner and readable $rom" >&2
	exit 1
fi

# hfsutils keeps its current volume in ~/.hcwd. Isolate it along with the disk.
tmp=$(realpath -e -- "${TMPDIR:-/tmp}")
work=$(mktemp -d "$tmp/ofscript.XXXXXXXX")
trap 'rm -r -- "$work"' EXIT
cd "$work"
export HOME="$work"
truncate -s 8M disk.img
parted -s disk.img mklabel mac mkpart primary hfs 1MiB 100%
hformat -l Forth disk.img 1 >/dev/null
hmkdir :System
# The Sawtooth ROM fails to find BootX with only the System folder at the root.
hcopy -r /dev/null :mach_kernel
hcopy -r "$src" :System:BootX
hattrib -t tbxi -c UNIX :System:BootX
hattrib -b :System
humount

# Without the ATI card the firmware selects the serial console.
if ! "$runner" --rom "$rom" --hd disk.img --bench --fast-tb 4 --exc 0 \
	--serial-log console.log --max "$max" >runner.log 2>&1; then
	tail -n 20 runner.log >&2
	exit 1
fi
tr -d '\r' <console.log
