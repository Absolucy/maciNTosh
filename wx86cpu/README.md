# wx86cpu

Clean-room Rust `wx86cpu.dll` drop-in replacement for Windows NT 4.0 PowerPC Wx86.

## Overview

`wx86cpu.dll` plugs behind NT 4.0 PowerPC's stock `WX86.DLL` and `WH*.DLL`/`WI*.DLL` thunk set, exporting all 44 functions required by the 1996 Wx86 ABI without depending on `MSVCRT.dll`.

- **Decoder:** [`iced-x86`](https://crates.io/crates/iced-x86) (`no_std`, `decoder` only, with `no_vex`/`no_evex`/`no_xop`/`no_d3now` enabled) plus pre-decode interception of Wx86 `0xC4 0xC4` BOP escapes.
- **Stage 1 ISA:** Full 32-bit x86 integer instruction set including Pentium/P6 instructions (`CMOVcc`, `CPUID`, `RDTSC`, `CMPXCHG`, `CMPXCHG8B`, `XADD`, `BSWAP`, `SHLD`/`SHRD`, `BT`/`BTS`/`BTR`/`BTC`, `BSF`/`BSR`), `FS:` TEB translation, `LOCK` 32-bit atomic RMW via PowerPC `lwarx`/`stwcx.`, and `REP`/`REPE`/`REPNE` string operations.
- **SEH:** `EIP` is committed only after memory operands succeed, so hardware Access Violations and software traps (`#DE`, `#BP`, `#UD`, `#OF`, `#BR`, `#DB`) unwind cleanly through `WX86.DLL` and `wintdll!KiUserExceptionDispatcher`.

## Building and testing

Run Linux host unit tests (fast `cargo nextest` suite):

```sh
cd wx86cpu
cargo nextest run
cargo clippy --all-targets
```

Build the NT 4.0 PowerPC DLL (requires `+nt-ppc` and `/opt/llvm-ppc-nt/bin`, override via `LLVM_BIN`):

```sh
make -C wx86cpu
```

This produces `wx86cpu/wx86cpu.dll` (`IMAGE_FILE_MACHINE_POWERPC`, 44 exports, importing only `KERNEL32.dll`, `ntdll.dll`, and `wx86.dll`).

## Current limits (Stage 1)

- x87 floating-point, MMX, and SSE/SSE2 instructions are not implemented yet (Stage 2).
- `CpuSuspendThread` and `CpuTerminateThread` forward directly to Win32 `SuspendThread`/`TerminateThread` without a cross-thread safe-point handshake yet (Stage 2).
- Execution is a pure interpreter; dynamic binary translation to little-endian PowerPC is planned for Stage 3.
