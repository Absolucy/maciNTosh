# wx86cpu

Clean-room Rust `wx86cpu.dll` drop-in replacement for Windows NT 4.0 PowerPC Wx86.

## Overview

`wx86cpu.dll` plugs behind NT 4.0 PowerPC's stock `WX86.DLL` and `WH*.DLL`/`WI*.DLL` thunk set, exporting all 44 functions required by the 1996 Wx86 ABI without depending on `MSVCRT.dll`.

- **Decoder:** [`iced-x86`](https://crates.io/crates/iced-x86) (`no_std`, `decoder` only, with `no_vex`/`no_evex`/`no_xop`/`no_d3now` enabled) plus pre-decode interception of Wx86 `0xC4 0xC4` BOP escapes.
- **Integer ISA (Stage 1):** Full 32-bit x86 integer instruction set including Pentium/P6 instructions (`CMOVcc`, `CPUID`, `RDTSC`, `CMPXCHG`, `CMPXCHG8B`, `XADD`, `BSWAP`, `SHLD`/`SHRD`, `BT`/`BTS`/`BTR`/`BTC`, `BSF`/`BSR`), `FS:` TEB translation, `LOCK` 32-bit atomic RMW via PowerPC `lwarx`/`stwcx.`, and `REP`/`REPE`/`REPNE` string operations.
- **80-bit x87, MMX, SSE, SSE2 (Stage 2):** Exact 80-bit extended-precision x87 FPU backed by pure-Rust [`rustc_apfloat`](https://crates.io/crates/rustc_apfloat) (`X87DoubleExtended`, exact 80-bit integer `FSQRT`, `FPREM`/`FPREM1`, `FSCALE`, `FXTRACT`, `FRNDINT`, `FCMOVcc`, `FCOMI*`, `FBLD`/`FBSTP`, `FSAVE`/`FRSTOR`/`FXSAVE`/`FXRSTOR`, `FloatingSaveArea` sync, plus [`libm`](https://crates.io/crates/libm) transcendentals) and full MMX (aliased onto x87 physical registers + `EMMS`), SSE, and SSE2 (`xmm0..xmm7`, `MXCSR` rounding control). `CPUID` leaf 1 advertises `FPU`, `TSC`, `CX8`, `CMOV`, `CLFSH`, `MMX`, `FXSR`, `SSE`, and `SSE2`.
- **SEH & multithreading:** `EIP` is committed only after memory operands succeed so hardware Access Violations and software traps (`#DE`, `#BP`, `#UD`, `#OF`, `#BR`, `#DB`) unwind cleanly through `WX86.DLL` and `wintdll!KiUserExceptionDispatcher`. `CpuSuspendThread` and `CpuTerminateThread` coordinate cross-thread safe-points using Dekker-ordered atomics and lazily allocated Win32 events so `GetThreadContext`/`SetThreadContext` always observe a consistent instruction boundary.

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

This produces `wx86cpu/wx86cpu.dll` (`IMAGE_FILE_MACHINE_POWERPC`, 44 exports, importing only `KERNEL32.dll` and `wx86.dll`).

## Current limits (Stage 2)

- Execution is a pure interpreter; dynamic binary translation to little-endian PowerPC (and optional G4 AltiVec acceleration) is planned for Stage 3.
- x87 transcendentals (`FSIN`/`FCOS`/`FSINCOS`/`FPTAN`/`FPATAN`/`F2XM1`/`FYL2X`/`FYL2XP1`) evaluate via `libm` `f64` (53-bit precision) while all arithmetic, `FSQRT`, `FPREM`/`FPREM1`, `FSCALE`, `FXTRACT`, `FRNDINT`, and conversions run at full 80-bit `rustc_apfloat` precision.
