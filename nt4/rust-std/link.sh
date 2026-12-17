#!/bin/bash
set -eu
dir=$(dirname "$0")
args=()
for arg do
    case "$arg" in
        -flavor|link|/DEBUG|/defaultlib:msvcrt|kernel32.lib|ntdll.lib|userenv.lib|ws2_32.lib|dbghelp.lib|synchronization.lib) continue ;;
    esac
    args+=("$arg")
done
exec "$LLVM_BIN/lld-link" "${args[@]}" /nodefaultlib /entry:start /subsystem:console,4.0 /stack:2097152,2097152 /errorlimit:0 "$dir"/../lib/{KERNEL32,NTDLL,ADVAPI32}.LIB "$dir/build/runtime.obj" "$dir/build/ws2_32.lib" "$dir/build/msvcrt.lib"
