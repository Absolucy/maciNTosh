#!/bin/bash
set -eu
dir=$(dirname "$0")
args=()
for arg do
	case "$arg" in
		-flavor|link|/DEBUG|/defaultlib:*|*.def|kernel32.lib|ntdll.lib) continue ;;
		/IMPLIB:*|/DEF:*) continue ;;
	esac
	args+=("$arg")
done
exec "${LLVM_BIN:-/opt/llvm-ppc-nt/bin}/lld-link" "${args[@]}" \
	/dll /machine:ppc /noentry /noimplib /nodefaultlib \
	/def:"$dir/wowppc.def" /subsystem:native,5.01 /base:0x60100000 \
	/home/lucy/Code/compiler-stuff/nt5-kernel-build/out/lib/ntdll.lib
