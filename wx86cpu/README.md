# wx86cpu

The Rust x86 interpreter and PowerPC JIT are shared by NT 4.0 Wx86 and PowerXP's WOWPPC. Both support G3 and G4 without AltiVec.

## Overview

`wx86cpu.dll` plugs behind NT 4.0 PowerPC's stock `WX86.DLL` and `WH*.DLL`/`WI*.DLL` thunk set, exporting all 44 functions required by the 1996 Wx86 ABI without depending on `MSVCRT.dll`.

- **Decoder:** [`iced-x86`](https://crates.io/crates/iced-x86) (`no_std`, `decoder` only, with `no_vex`/`no_evex`/`no_xop`/`no_d3now` enabled) plus pre-decode interception of Wx86 `0xC4 0xC4` BOP escapes.
- **Integer ISA (Stage 1):** Full 32-bit x86 integer instruction set including Pentium/P6 instructions (`CMOVcc`, `CPUID`, `RDTSC`, `CMPXCHG`, `CMPXCHG8B`, `XADD`, `BSWAP`, `SHLD`/`SHRD`, `BT`/`BTS`/`BTR`/`BTC`, `BSF`/`BSR`), `FS:` TEB translation, `LOCK` 32-bit atomic RMW via PowerPC `lwarx`/`stwcx.`, and `REP`/`REPE`/`REPNE` string operations.
- **80-bit x87, MMX, SSE, SSE2 (Stage 2):** Exact 80-bit extended-precision x87 FPU backed by pure-Rust [`rustc_apfloat`](https://crates.io/crates/rustc_apfloat) (`X87DoubleExtended`, exact 80-bit integer `FSQRT`, `FPREM`/`FPREM1`, `FSCALE`, `FXTRACT`, `FRNDINT`, `FCMOVcc`, `FCOMI*`, `FBLD`/`FBSTP`, `FSAVE`/`FRSTOR`/`FXSAVE`/`FXRSTOR`, `FloatingSaveArea` sync, plus [`libm`](https://crates.io/crates/libm) transcendentals) and full MMX (aliased onto x87 physical registers + `EMMS`), SSE, and SSE2 (`xmm0..xmm7`, `MXCSR` rounding control). `CPUID` leaf 1 advertises `FPU`, `TSC`, `CX8`, `CMOV`, `CLFSH`, `MMX`, `FXSR`, `SSE`, and `SSE2`.
- **Little-endian PowerPC JIT (Stage 3a):** Runtime basic-block dynamic binary translator targeting base 32-bit PowerPC (`MPC604`/`G3`/`G4`, no 64-bit, `fsqrt`, `isel`, or `popcntb`) into an RWX code cache (4 MiB on NT 4.0, up to 8 MiB on XP) synchronized with a multi-reader single-writer spinlock (`MrswLock`, falling back to `Sleep(1)` after 16 yields to avoid NT4 single-CPU priority-inversion livelock) and explicit `dcbst`/`sync`/`icbi`/`sync`/`isync` cache maintenance. Pins x86 GPRs in `r14..r21`, `CpuState*` in `r22`, `EFLAGS` in `r23`, `FS:` base in `r24`, lazy flags in `r25..r28`, block budget in `r29`, the shared block index in `r30`, and the `.pdata`-unwound trampoline landing pad in `r31`/`LR`. Includes backward dead-flag liveness, 8/16/32-bit `CMP`/`TEST`+`Jcc` fusion, patchable direct block chaining, guarded 32-bit register `DIV`/`IDIV`, forward repeated byte scans and comparisons, byte and dword copies and fills, aligned fast-path + byte-by-byte unaligned memory accesses (avoiding NT4 `KiEmulateReference` traps and QEMU LE-munge issues), hardware `lwarx`/`stwcx.` 32-bit `LOCK` atomics (`INC`/`DEC`/`ADD`/`SUB`/`XADD`/`CMPXCHG`/`XCHG`), memory-operand `BT`/`BTS`/`BTR`/`BTC`, `GetDirectCallInfo` BOP fast-path, and hardware PowerPC FPU acceleration for scalar SSE/SSE2 (`*ss`/`*sd`, bailing to Tier 0 when non-default `MXCSR` rounding/FTZ/DAZ bits are set). Unimplemented opcodes and exact 80-bit x87 fall back cleanly to the Stage 2 Tier 0 interpreter.
- **LLVM-backed AOT compiler and runtime loader (Stage 3b):** Offline `wx86-aot` CLI parses 32-bit x86 PE `.exe`/`.dll` images with `pelite`, discovers functions and resume points statically (entry point, exports, TLS callbacks, `.reloc` code pointers, `.rdata` vtable/prologue targets, `imm32` callbacks, and jump/function-pointer tables), lifts core integer, control-flow, 32-bit `LOCK` atomics (`atomicrmw`/`cmpxchg`), fast 32-bit hardware `DIV`/`IDIV`, forward `REP MOVSB`/`MOVSD`/`STOSB`/`STOSD`/`REPNE SCASB`, VC6 `FS:[0]` SEH frames (with `--skip-seh` available as an opt-out), and scalar SSE/SSE2 code into sharded LLVM IR with outlined cold unaligned memory slow paths, and compiles a zero-import, relocatable native NT 4.0 PowerPC sidecar `<module>.aot.dll` via `/opt/llvm-ppc-nt/bin/clang -O2 -mno-altivec` + `lld-link` (auto-assigning non-colliding 32 MiB-aligned `/base` slots in `0x20000000..=0x5A000000`, overrideable via `--base`). Relocatable DLLs (`AOT_VERSION = 2`) key their entry table by RVA and apply runtime `base_delta` to `IMAGE_REL_BASED_HIGHLOW` operands so colliding `0x10000000` DLLs work cleanly when rebased by NT 4.0. At runtime, `wx86cpu.dll` caches probed address ranges (avoiding repeat `VirtualQuery` syscalls), loads `<module>.aot.dll` via `LoadLibraryA`, verifies its PE fingerprint (`image_base`, `size_of_image`, `time_date_stamp`, `entry_point_rva`, and IAT + `HIGHLOW`-reloc-excluded executable section hash), and dispatches a 3-tier execution ladder (Tier 2 AOT with per-thread 256-entry L1 lookup cache and 64-call cross-DLL chaining -> Tier 1 JIT -> Tier 0 interpreter) with mid-function resume after external Win32 calls, loop budgets, and Tier 0 fallbacks.
- **SEH & multithreading:** Translated JIT blocks record a sorted `(ppc_pc, x86_eip)` fault table and keep `LR` pointing into the `.pdata`-covered trampoline (`jit_enter_ppc_raw`) so hardware Access Violations unwind through NT4 PPC leaf-function SEH into `CpuResetToConsistentState`, which reconstructs exact x86 registers, lazy `EFLAGS`, and faulting `EIP` from `ExceptionPointers->ContextRecord` before releasing the JIT reader lock. Block budgets return periodically to poll `suspend_req`, so `CpuSuspendThread`/`CpuTerminateThread` and `GetThreadContext`/`SetThreadContext` always observe a consistent instruction boundary.

## Building and testing

Run Linux host unit tests (fast `cargo nextest` suite, including a built-in PPC32 LE VM verifying JIT code, plus host `clang -O2` lockstep execution and PPC32 `.aot.dll` build tests):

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

### WOWPPC for Windows XP SP1

Build PowerXP's native `ntdll.lib` with `python3 -P usermode/build_usermode.py` in `nt5-kernel-build` first. Then run these commands from the maciNTosh root.

```sh
make -C wx86cpu wowppc.dll
cargo nextest run --manifest-path wx86cpu/Cargo.toml --features wowppc
```

The native `wowppc.dll` links only against `ntdll.dll` and exports `WowPpcLdrpInitialize`, `WowPpcPrepareForException`, `WowPpcUserCallback` and `WowPpcUserApc`. It runs x86 code through the PowerPC JIT and interpreter.

Use the XP SP1 x86 CD (`en_windows_xp_sp1.iso`) for `C:\WINDOWS\SysWOW32`. The SP1 stubs call code at `0x7FFE0300` directly. WOWPPC supplies that code in the guest's shared page. The x86 loader needs `ntdll.dll` at `0x77F50000`, so PowerXP links its native copy at `0x7C900000`.

When moving from the SP3 setup, rebuild the PowerXP kernel, user-mode loader, `win32k`, `win32gui` and this DLL together. Rebuild the disk or USB image to pick up the original SP1 window layouts and the x86 Winsock forwarder. To check GUI input, open Run in Explorer, launch `C:\WINDOWS\SysWOW32\notepad.exe` and type in the edit control.

### NT 4.0 ahead-of-time translation

Pre-translate a 32-bit x86 `.exe` or `.dll` on Linux into a sidecar PowerPC `.aot.dll` (drop it next to the PE on NT 4.0 PowerPC):

```sh
cargo build --manifest-path wx86cpu/Cargo.toml --release --bin wx86-aot
wx86cpu/target/release/wx86-aot path/to/app.exe              # writes path/to/app.exe.aot.dll (base 604)
wx86cpu/target/release/wx86-aot --mcpu 7400 path/to/app.dll  # tuned for Sawtooth G4 (MPC7400, -mno-altivec)
wx86cpu/target/release/wx86-aot --skip-seh path/to/app.exe   # route FS:[0] SEH functions to Tier 1 JIT
```

## BYOND 334

### PowerXP performance

On XP SP1 the JIT also translates the x86 system DLLs. It requests 8 MiB
of code space per process and retries with 4 MiB if the allocation fails.
The block index has 65,536 slots on XP and 32,768 on NT 4.0. Indirect
calls, jumps and returns probe this index in generated code, so colliding
targets can keep the guest registers live. Consecutive stack operations
can share an alignment check. The interpreter handles misaligned stacks
and batches up to eight adjacent x87 operations with the same 80-bit state.

The following timings are from two clean PowerXP SP1 boots with
`qemu-system-ppc-nt -cpu 750`, 512 MiB RAM and networking disabled.
An x86 harness called the same timer-fixed BYOND 334 DLL in both runs.
It compiled the late-2003 `cellautomata.dme` and called `InitServer` on
the result. The old and new DLLs both produced a byte-identical match
to the 154,533-byte reference DMB with zero errors or warnings.

| Guest GetTickCount | Previous WOWPPC | Updated WOWPPC |
| --- | ---: | ---: |
| Load BYOND and dependencies | 2.67 s | 2.50 s |
| Compile the world | 26.02 s | 8.45 s |
| Initialize the server | 137.22 s | 35.78 s |

With the same updated DLL, QEMU's 7400 model compiled in 8.25 s and
initialized the server in 36.06 s. It also matched the reference DMB.
These are QEMU startup timings. Physical G3/G4 performance remains unmeasured.

### Dream Seeker on XP

PowerXP's native `user32.dll` must be linked at its new base, `0x7C700000`. The old layout put a PowerPC callback descriptor at `0x77D6072C`, a branch target inside the XP SP1 x86 button procedure. Updating the Host controls sent that branch to the wrong routine. Dream Seeker stayed at "Connecting" before loading the map.

Run `python3 -P win32gui/build_win32_gui.py` in `nt5-kernel-build` and rebuild the XP image, or replace `C:\WINDOWS\system32\user32.dll` offline with `out/user32.dll`. Keep the x86 copy in `SysWOW32`. Updating `wowppc.dll` alone cannot resolve this collision. XP uses no AOT sidecars.

Verified in QEMU with the 750 model, the same timer-fixed BYOND 334 DLL and the late-2003 world. Open the local DMB, cancel key creation and choose Guest. The station rendered in single-user mode and responded to arrow keys.

On a 512 MiB QEMU Mac99 with the 750 CPU model, the local world advanced 149 ticks in 60.30 seconds (2.47 ticks/s, target 10). It averaged 1.99 ticks/s from tick 51 to tick 156, after the cellular simulation started. A Direct USB boot with Explorer running gave 2.33 ticks/s for the full minute and 1.98 ticks/s after tick 50. A separate test alternated 12 left/right keypresses 3.5 seconds apart. All 12 moved the camera, with a median delay of 2.19 seconds to the first visible shift of a room landmark. QEMU screen capture can affect the timing. The tick counter measures simulation progress, not rendered frames or physical G3 speed.

### NT 4.0 setup

Rebuild old sidecars, including those for the system DLLs. The AOT ABI is
still v2, so the loader can accept an older translation that skips stack
probes. Dream Seeker allocates a 0x47b8-byte startup frame. MSVC's
`_chkstk` reads each page with `TEST [ecx], eax` and immediately overwrites
the flags. LLVM used to drop those reads and skip past NT's guard page.
The lifter now makes guest loads and stores volatile while keeping register
state optimizable. Memory `XCHG` with a 32-bit operand also uses an atomic
exchange without an explicit `LOCK` prefix. Use the default SEH settings.

Two delays can look alike in the 2003 `cellautomata.dmb` world.

- While Dream Daemon loads the map it can show **Public** and an empty
  log for over a minute in QEMU. Wait for **Invisible** to return and
  the red Stop button to appear.
- If the clock then sticks at four seconds, the world's background work
  can starve the message loop. This also happens with all sidecars removed.
  BYOND 334's `TimeLib::Backlogged` skips the active timer even when it is
  the only eligible timer. The optional fix below lets that timer count
  toward the existing half-second limit. It follows the `host334v3` workaround
  in the `space2003-bitperfect` archive.

From the repository root, with `bin` pointing to a local copy of the x86
BYOND installation, prepare a separate output directory for the patched
DLL and its translations. The example uses the G4 target.

```sh
bin="/path/to/BYOND/bin"
out=$(mktemp -d)
aot=wx86cpu/target/release/wx86-aot
python3 nt4/patch_byond334.py "$bin/byond.dll" "$out/byond.dll"
"$aot" --mcpu 7400 --base 0x26000000 "$out/byond.dll"
"$aot" --mcpu 7400 --base 0x22000000 "$bin/dreamseeker.exe" -o "$out/dreamseeker.exe.aot.dll"
"$aot" --mcpu 7400 --base 0x24000000 "$bin/dreamdaemon.exe" -o "$out/dreamdaemon.exe.aot.dll"
```

Back up the originals and install the contents of `$out` in BYOND's
`bin` directory. Keep `byond.dll` and `byond.dll.aot.dll` together. The
patch changes the code fingerprint, so the original sidecar will fail
validation. Rebuild other sidecars from the exact x86 DLLs installed on
the target, including the app-local VC6 `mfc42.dll` and the Wx86 copy of
`msvcrt.dll` in `WINNT\system32\Wx86`.

Verified on NT 4.0 PowerPC in QEMU with the 2003 world and Guest login.
Open the DMB directly in Dream Seeker for single-user play. For a local
server, select the DMB in Dream Daemon, set port 5000 and visibility
**Invisible**, and press **Go**. In Dream Seeker, cancel key creation,
choose **Guest** and use **File → Open Location** (`Ctrl+O`) with
`127.0.0.1:5000`. Both modes rendered the station and responded to
movement. Performance on the physical G4 remains unmeasured.

## Current limits (Stage 3b)

- Self-modifying code invalidation relies on `CpuFlushInstructionCache` (no page write-protection trapping for unannounced self-modifying writes yet; `CpuFlushInstructionCache` invalidates both overlapping JIT blocks and loaded `.aot.dll` modules).
- `wx86-aot` lifts VC6 C++ `FS:[0]` SEH frames by default (flushing `CpuState` on every `FS:` write and before every `BOP` call such as `RaiseException` / `_CxxThrowException`). An unexpected raw hardware fault (such as a null-pointer Access Violation caught by `__except`) inside an LLVM AOT function unwinds safely through `.pdata` and releases `JIT_LOCK`, but reports the last synced `CpuState` rather than exact mid-loop register values; pass `--skip-seh` for binaries that intentionally recover from raw hardware faults via `__try`/`__except` so those functions stay on Tier 1 JIT.
- Packed SIMD (`*ps`/`*pd`/integer vector ops) runs on the Tier 0 interpreter. `wx86-aot` intentionally passes `-mno-altivec` even with `--mcpu 7400` because LLVM auto-vectorization emits unswizzled `lvx`/`stvx` instructions that ignore PowerPC `MSR[LE]=1` address swizzling on NT 4.0; explicit swizzle-aware G4 AltiVec (`VMX`) SIMD acceleration is deferred for later.
- x87 transcendentals (`FSIN`/`FCOS`/`FSINCOS`/`FPTAN`/`FPATAN`/`F2XM1`/`FYL2X`/`FYL2XP1`) evaluate via `libm` `f64` (53-bit precision) while all arithmetic, `FSQRT`, `FPREM`/`FPREM1`, `FSCALE`, `FXTRACT`, `FRNDINT`, and conversions run at full 80-bit `rustc_apfloat` precision on Tier 0.
- NT 4.0 PowerPC's stock 1996 `COMCTL32.dll` (4.70 RTM/SP2) crashes when apps pass `TVI_ROOT` (`0xFFFF0000`) to `TVM_GETNEXTITEM(TVGN_CHILD)` (for example VC6/MFC `CTreeCtrl::GetChildItem(TVI_ROOT)` in BYOND 334 Dream Maker); patch `C:\WINNT\System32\COMCTL32.dll` with `python3 nt4/patch_comctl32.py`.
