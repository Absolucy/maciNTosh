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
	/def:"$dir/wx86cpu.def" /subsystem:windows,4.00 /base:0x60010000 \
	"$dir/build/wx86.lib" "$dir/../nt4/lib/KERNEL32.LIB" "$dir/../nt4/lib/NTDLL.LIB"
