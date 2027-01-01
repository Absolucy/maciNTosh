# wx86cpu

The Rust x86 interpreter, PowerPC JIT and offline compiler are shared by NT 4.0 Wx86 and PowerXP's WOWPPC. Both support G3 and G4 without AltiVec.

## Overview

`wx86cpu.dll` plugs behind NT 4.0 PowerPC's stock `WX86.DLL` and `WH*.DLL`/`WI*.DLL` thunk set, exporting all 44 functions required by the 1996 Wx86 ABI without depending on `MSVCRT.dll`.

- **Decoder:** [`iced-x86`](https://crates.io/crates/iced-x86) (`no_std`, `decoder` only, with `no_vex`/`no_evex`/`no_xop`/`no_d3now` enabled) plus pre-decode interception of Wx86 `0xC4 0xC4` BOP escapes.
- **Integer ISA (Stage 1):** Full 32-bit x86 integer instruction set including Pentium/P6 instructions (`CMOVcc`, `CPUID`, `RDTSC`, `CMPXCHG`, `CMPXCHG8B`, `XADD`, `BSWAP`, `SHLD`/`SHRD`, `BT`/`BTS`/`BTR`/`BTC`, `BSF`/`BSR`), `FS:` TEB translation, `LOCK` 32-bit atomic RMW via PowerPC `lwarx`/`stwcx.`, and `REP`/`REPE`/`REPNE` string operations.
- **80-bit x87, MMX, SSE, SSE2 (Stage 2):** Exact 80-bit extended-precision x87 FPU backed by pure-Rust [`rustc_apfloat`](https://crates.io/crates/rustc_apfloat) (`X87DoubleExtended`, exact 80-bit integer `FSQRT`, `FPREM`/`FPREM1`, `FSCALE`, `FXTRACT`, `FRNDINT`, `FCMOVcc`, `FCOMI*`, `FBLD`/`FBSTP`, `FSAVE`/`FRSTOR`/`FXSAVE`/`FXRSTOR`, `FloatingSaveArea` sync, plus [`libm`](https://crates.io/crates/libm) transcendentals) and full MMX (aliased onto x87 physical registers + `EMMS`), SSE, and SSE2 (`xmm0..xmm7`, `MXCSR` rounding control). `CPUID` leaf 1 advertises `FPU`, `TSC`, `CX8`, `CMOV`, `CLFSH`, `MMX`, `FXSR`, `SSE`, and `SSE2`.
- **Little-endian PowerPC JIT (Stage 3a):** Runtime basic-block dynamic binary translator targeting base 32-bit PowerPC (`MPC604`/`G3`/`G4`, no 64-bit, `fsqrt`, `isel`, or `popcntb`) into an RWX code cache (4 MiB on NT 4.0, up to 12 MiB on XP) synchronized with a multi-reader single-writer spinlock (`MrswLock`, falling back to `Sleep(1)` after 16 yields to avoid NT4 single-CPU priority-inversion livelock) and explicit `dcbst`/`sync`/`icbi`/`sync`/`isync` cache maintenance. Pins x86 GPRs in `r14..r21`, `CpuState*` in `r22`, `EFLAGS` in `r23`, `FS:` base in `r24`, lazy flags in `r25..r28`, block budget in `r29`, the shared block index in `r30`, and the `.pdata`-unwound trampoline landing pad in `r31`/`LR`. Includes backward dead-flag liveness, direct conditional branches from saved 8/16/32-bit comparison operands, patchable direct block chaining, guarded 32-bit register and memory `DIV`/`IDIV`, forward repeated byte scans and comparisons, single byte, word and dword string copies, repeated byte and dword copies and fills, aligned fast-path + byte-by-byte unaligned memory accesses (avoiding NT4 `KiEmulateReference` traps and QEMU LE-munge issues), hardware `lwarx`/`stwcx.` 32-bit `LOCK` atomics (`INC`/`DEC`/`ADD`/`SUB`/`XADD`/`CMPXCHG`/`XCHG`), memory-operand `BT`/`BTS`/`BTR`/`BTC`, `GetDirectCallInfo` BOP fast-path, and hardware PowerPC FPU acceleration for scalar SSE/SSE2 (`*ss`/`*sd`, bailing to Tier 0 when non-default `MXCSR` rounding/FTZ/DAZ bits are set). PowerXP also [compiles x87 instructions](#x87-on-powerxp). NT 4.0 retains the x87 interpreter.
- **PowerXP block AOT.** `wx86-aot --wowppc` compiles x86 instructions into PowerPC basic blocks offline. The runtime installs these on demand in the same code cache as live JIT blocks. See [PowerXP ahead-of-time translation](#powerxp-ahead-of-time-translation).
- **LLVM function AOT (NT 4.0 default, optional on XP).** Offline `wx86-aot` CLI parses 32-bit x86 PE `.exe`/`.dll` images with `pelite`, discovers functions and resume points statically (entry point, exports, TLS callbacks, `.reloc` code pointers, `.rdata` vtable/prologue targets, `imm32` callbacks, and jump/function-pointer tables), lifts core integer, control-flow, 32-bit `LOCK` atomics (`atomicrmw`/`cmpxchg`), fast 32-bit hardware `DIV`/`IDIV`, forward `REP MOVSB`/`MOVSD`/`STOSB`/`STOSD`/`REPNE SCASB`, VC6 `FS:[0]` SEH frames (with `--skip-seh` available as an opt-out), and scalar SSE/SSE2 code into sharded LLVM IR with outlined cold unaligned memory slow paths, and compiles a zero-import, relocatable native PowerPC sidecar `<module>.aot.dll` via `/opt/llvm-ppc-nt/bin/clang -O2 -mno-altivec` + `lld-link` (choosing hash-based 32 MiB-aligned `/base` slots in `0x20000000..=0x5A000000`, overrideable via `--base`). Relocatable DLLs (`AOT_VERSION = 2`) key their entry table by RVA and apply runtime `base_delta` to `IMAGE_REL_BASED_HIGHLOW` operands so colliding `0x10000000` DLLs work cleanly when rebased by NT 4.0. At runtime, `wx86cpu.dll` caches probed address ranges (avoiding repeat `VirtualQuery` syscalls), loads `<module>.aot.dll` via `LoadLibraryA`, verifies its PE fingerprint (`image_base`, `size_of_image`, `time_date_stamp`, `entry_point_rva`, and IAT + `HIGHLOW`-reloc-excluded executable section hash), and dispatches a 3-tier execution ladder (Tier 2 AOT with per-thread 256-entry L1 lookup cache and 64-call cross-DLL chaining -> Tier 1 JIT -> Tier 0 interpreter) with mid-function resume after external Win32 calls, loop budgets, and Tier 0 fallbacks.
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

The native `wowppc.dll` links only against `ntdll.dll` and exports `WowPpcLdrpInitialize`, `WowPpcPrepareForException`, `WowPpcUserCallback` and `WowPpcUserApc`. It runs matching ahead-of-time (AOT) translations first, then uses the PowerPC JIT and interpreter for uncovered code.

Use the XP SP1 x86 CD (`en_windows_xp_sp1.iso`) for `C:\WINDOWS\SysWOW32`. The SP1 stubs call code at `0x7FFE0300` directly. WOWPPC supplies that code in the guest's shared page. The x86 loader needs `ntdll.dll` at `0x77F50000`, so PowerXP links its native copy at `0x7C900000`.

When moving from the SP3 setup, rebuild the PowerXP kernel, user-mode loader, `win32k`, `win32gui` and this DLL together. Rebuild the disk or USB image to pick up the original SP1 window layouts and the x86 Winsock forwarder. To check GUI input, open Run in Explorer, launch `C:\WINDOWS\SysWOW32\notepad.exe` and type in the edit control.

### XP image and data section mappings

Update `wowppc.dll` for x86 programs that use transacted OLE compound files. Retail XP SP1 `ole32.dll` reserves address space while creating a document. Reading the first page before it was committed used to raise an access violation at the shared syscall gate (`0x7FFE0306`). The `NtMapViewOfSection` handler now checks the target process's mapping type and protection before examining any PE fields. Only committed, accessible image views need machine-type translation. Reserved pages and data files keep the kernel's original result.

The PowerXP COM test creates a transacted file with `StgCreateDocfile`, writes a stream, commits the file and reopens it to verify the bytes. This passed on a QEMU 7400 with both the native PowerPC and retail x86 OLE libraries. Existing AOT sidecars need no rebuild for this fix.

### XP guest heap reuse

Build `wowppc.dll` normally and replace the native copy under `C:\WINDOWS\system32` offline, or rebuild the PowerXP image. The change works with existing AOT sidecars and live JIT code. Keep the original x86 `SysWOW32\ntdll.dll`. For profiling, use the new `build/wowppc.dll` and keep its matching link map.

When an x86 heap returns pages in the middle of a segment, XP SP1 can lose its shortcut to the last heap entry. The next growth request can then walk millions of entries. The G4 Dream Daemon capture attributed 30.85% of sampled PCs to three blocks in that walk (`ntdll.dll` RVAs `0x6b34`, `0x6b45`, `0x6b4f` on XP SP1 5.1.2600.1106).

During the initial x86 loader handoff, WOWPPC changes the process's default thresholds for returning free heap pages to the OS. The total-free threshold goes from 64 KiB to 8 MiB and the individual block threshold from 4 KiB to 128 KiB. Both stock values must match. Raising just the total still lets XP evict oversized cached blocks. The guest retains more committed memory for reuse and the optional large-block index can cost roughly 64 KiB more per indexed heap. These thresholds are neither upfront allocations nor caps on retained memory.

The guest's heap structures remain standard XP SP1 layouts shared by x86 and native PowerPC `ntdll.dll`. Explicit `RtlCreateHeap` parameters take precedence. The PowerPC runtime's private heap, native processes and NT 4.0 Wx86 are unaffected.

On QEMU 7400 with 768 MiB RAM, Direct USB NTFS and BYOND 506.1251 hosting the prebuilt tgstation world below, the three heap blocks fell from 155,963 of 758,777 samples to zero of 785,426 in the first 15 minutes. The guest clock from launching Dream Daemon to the game's first `Starting up` diary entry went from 21 min 39 s to 14 min 53 s. This marker precedes subsystem initialization. These single runs overlapped on the host and include prompt time. Physical G4 results with the change are pending.

### PowerXP ahead-of-time translation

Build the Linux compiler from the maciNTosh root. Pass `--wowppc` for **each XP input**. The default target is NT 4.0 Wx86.

```sh
cargo build --manifest-path wx86cpu/Cargo.toml --release --bin wx86-aot
aot=wx86cpu/target/release/wx86-aot
"$aot" --wowppc --mcpu 750 path/to/app.exe
"$aot" --wowppc --mcpu 750 path/to/helper.dll
```

Install the rebuilt `wowppc.dll` in `C:\WINDOWS\system32` and put `app.exe.aot.dll` and `helper.dll.aot.dll` beside the corresponding x86 files. Block sidecars use the same instruction set on G3 and G4. For system DLLs, compile the exact retail XP SP1 x86 files and install the translations in `C:\WINDOWS\SysWOW32`. PowerXP's `--syswow32-dir` image option includes adjacent sidecars. Its default CD cache stages only the original file list.

**Update the runtime before installing new XP block sidecars.** The compiler emits v9 blocks. The DLL accepts v4 through v9 blocks together. Rebuild each x86 module to enable compact 3-word direct exits, the shared pure-PPC carry stub, inline monomorphic caches on all indirect `JMP` and `CALL` instructions, and [integer x87 comparisons and conversions](#x87-on-powerxp) in AOT code. In BYOND 506.1251, the VM is in `byondcore.dll`. Older runtimes reject v9 because they expect 7-word inline direct exits and cannot patch `bl 0` carry fixups. The format retains v8 deferred x87 fault recovery, v6 hot/cold splitting, and `BLOCK_VERSION = 9` wire compatibility across v9 and v10 sidecars. LLVM function sidecars still use the v2 ABI. To generate one for comparison, pass `--wowppc --llvm-functions`. The LLVM tuning and sharding options apply to function code generation.

The compiler limits each executable section to bytes backed by the PE file. The loader can populate the zero-filled tail with new code. That code runs through the live JIT. In particular, regenerate old FMOD Ex sidecars or remove them from the BYOND bin directory before starting Dream Seeker.

The default XP sidecar stores PowerPC code, guest relocation fixups, fault locations and branch targets in independently compressed LZ4 chunks. On first use WOWPPC opens the sidecar for the actual mapped file, including redirected SysWOW32 paths. It maps the archive as read-only data and checks the guest PE fingerprint. A cache miss unpacks the relevant chunk, fixes up addresses and installs the requested block. Up to 16 chunks of 32 KiB each are cached per module. The JIT compiles uncovered blocks and the interpreter handles unsupported instructions.

The generated code keeps x86 registers live across calls to JIT blocks and uses their fault recovery path. WOWPPC handles the SP1 syscall gate at `0x7FFE0300` outside the translation lock.

Only install sidecars you trust. The fingerprint checks the guest build and the sidecar supplies native code. Missing, stale or unsupported sidecars fall back to normal emulation. To disable a translation, remove or rename its sidecar and restart the application.

The original LLVM function backend was tested on QEMU 750 and 7400 with an EXE, two DLLs, worker threads, shared data, instruction cache flushes, guest and native rebasing, DLL address reuse and missing, stale and wrong-target sidecars. With the block backend on the 750, retail x86 Notepad accepted keyboard input with both Notepad and the SP1 x86 ntdll sidecars active.

### x87 on PowerXP

The [live JIT and block compiler](src/jit/compile/x87/mod.rs) share the interpreter’s eight 80-bit registers and physical tags. They compile floating-point and integer loads and stores, register stack operations, arithmetic, comparisons, conditional moves, status and control words, and special functions. The generated code performs guest memory accesses with fault entries, including unaligned and ten-byte operands. A failed store leaves the previous status, stack and instruction pointers intact.

The live JIT and block AOT compiler recognize these sequences within one translated block on G3 and G4. They match x86 instructions and operands without depending on a particular module or the value of a constant in guest memory.

- [Binary32 comparisons](src/jit/compile/x87/compare.rs) starting with `FLD m32` followed by `FCOM m32` or `FCOMP m32` use integer registers for normal values and signed zeros. One intervening 32-bit `LEA` or register-to-register `MOV` is allowed. An immediately following `FNSTSW AX` can consume the computed status directly. A terminal `TEST r8, imm8` followed by `JE` or `JNE` branches on the PowerPC mask result. Both paths retain the guest flags. NaNs, infinities, subnormals and stack overflow use the x87 helpers, including the unordered result for NaN.
- [Conversions and copies](src/jit/compile/x87/convert.rs) from `FILD m32` or `FLD m32` to `FSTP m32` can include one `PUSH r32`. Exact integer conversions work in all rounding modes. The integer fast path also handles inexact conversions under round-to-nearest-even. Ordinary binary32 copies preserve the sign of zero.
- Adjacent `FLD m32` and `FMUL`, `FADD`, `FSUB` or `FSUBR` with a binary32 memory operand keep the first float in a PowerPC floating-point register. The emitter checks that a binary64 result is exact at the selected x87 precision.

Balanced pairs avoid temporary changes to TOP and the tag word. The physical register still receives the extended value for MMX and saved contexts. During a later faultable access in a fused pair, the high half of `r25` identifies the pending load and `r5` and `r6` hold its address and original bits. [Fault recovery](src/jit/mod.rs) commits that load without reading guest memory again, even if a push overwrote the source. The ordinary flag operation stays in the low half of `r25`.

Other cases call [native helpers](src/cpu/fpu/block.rs) with predecoded operands and keep the x86 integer registers pinned. [Finite arithmetic](src/cpu/fpu/fast.rs) uses the extended exponent range and rounds once to 24, 53 or 64 significant bits. Division uses a hardware estimate and checks the integer remainder. Exceptional inputs can use `rustc_apfloat` inside the block.

For [square root](src/cpu/fpu/sqrt.rs), the MPC750 and MPC7400 provide `frsqrte`. Three Newton–Raphson iterations refine the reciprocal square root of a normalized operand. An integer correction recovers the low bits of the root, and a check against the original radicand proves the floor before rounding. The full integer square root remains available if the estimate misses. This works for inputs outside the binary64 exponent range.

#### Fused pairs on PowerXP

The following times compare the v7.1 runtime (`8551706`) with the v8 emitter in isolated QEMU Mac99 guests with 512 MiB and networking disabled. Each cell gives the median of three passes in milliseconds for 4,194,304 iterations per pass, measured by guest `GetTickCount` at 10 ms granularity. Each configuration used a fresh boot. The truth test compares positive and negative numbers and both signed zeros against zero, then tests C3. The `LEA` loop tests C0 with an address calculation between the load and comparison. The last two loops convert alternating integers 0 and 1 into binary32. These are synthetic loop timings. Physical hardware and whole-application gains remain unmeasured.

| CPU | Mode | Truth | Compare with LEA | FILD / FSTP | FILD / PUSH / FSTP |
|---|---|---:|---:|---:|---:|
| 750 | JIT | 350 → 230 | 1830 → 170 | 200 → 110 | 220 → 120 |
| 750 | Block AOT | 360 → 230 | 1810 → 160 | 200 → 100 | 220 → 120 |
| 7400 | JIT | 360 → 240 | 1840 → 160 | 210 → 110 | 220 → 120 |
| 7400 | Block AOT | 350 → 230 | 1770 → 160 | 200 → 100 | 220 → 120 |

All four updated configurations matched 8,000 native x87 reference cases each. The baseline had 128 status-word mismatches per run. When ST(0) is NaN, `FCOM` and `FCOMP` now report invalid without also setting a new denormal-operand flag for a subnormal memory argument. QEMU 7400 also passed 4,608 copy and conversion cases and 28 guest SEH checks each with JIT and AOT, including faults across page boundaries.

#### Earlier arithmetic and square-root benchmarks

The [guest benchmark](tools/x87bench.c) runs six loops of 524,288 iterations each. Build it with the MinGW command in the source, run it as the shell on a disposable PowerXP SP1 image, and collect the `[x87]` lines on serial. For AOT, place the matching `wx86-aot --wowppc` sidecar next to the EXE.

Against `ca354ef`, the following times are medians of three complete passes per fresh PowerXP SP1 IDE boot with 512 MiB and networking disabled. The square-root column times `FLD m64`, `FSQRT`, `FSTP m64` and the loop counter separately within each pass. These microbenchmarks measure QEMU. Physical G3 and G4 performance remains unmeasured.

| QEMU CPU | Translation | Six loops before | Six loops after | Speedup | Square-root loop before → after |
|---|---|---:|---:|---:|---:|
| 750 | JIT | 11.30 s | 2.15 s | 5.26× | 2.47 → 0.68 s |
| 750 | Block AOT | 9.87 s | 2.18 s | 4.53× | 2.46 → 0.68 s |
| 7400 | JIT | 11.47 s | 2.18 s | 5.26× | 2.50 → 0.66 s |
| 7400 | Block AOT | 9.91 s | 2.22 s | 4.46× | 2.49 → 0.69 s |

Separate guest runs compared 301,800 cases per configuration against native x87 on an x86-64 host. QEMU 750 with the live JIT and QEMU 7400 with a v3 block sidecar matched on result bits, stack TOP, C1 and exception flags. The cases included extended arithmetic, square roots, binary32 comparisons and arithmetic with unaligned and subnormal inputs, real and integer stores, and `FRNDINT` across the three precisions and four rounding directions.

### Shared PowerPC emitter

The live JIT and XP block compiler use the same [instruction selector](src/jit/compile/scalar.rs). Byte and word moves can use a single `rlwimi`, and masks with contiguous bits can use `rlwinm`. Register-only carry pairs use the PowerPC carry bit between adjacent operations. Within `REP` loops, CTR limits the work per dispatch while guest ECX still tracks every completed element.

For [integer memory transfers](src/jit/compile/memory.rs), a signed displacement that preserves alignment can go directly in a PowerPC load or store. Direct `FS:` TEB transfers fold into a single `lwz`/`stw` against `r24`, aligned absolute globals (including `KUSER_SHARED_DATA`) fold into one or two instructions without alignment checks, and per-block 4-byte GPR alignment tracking propagates proven alignment from stack guards through `MOV`/`LEA`/`ADD`/`SUB`/`AND`/`SHL` across both live JIT and offline block AOT. Unproven accesses fall straight through the aligned path while cold interpreter guards, cold direct-exit tails, and unaligned byte loops live after the block's `cold_offset`. In caches of at least 32 KiB, `JitCache` divides memory into 32 KiB super-chunks (5 hot pages + 3 cold pages) and relocates hot/cold branches plus separate sorted hot/cold fault tables so cold stubs never pollute hot L1I lines or ITLB entries. Single `MOVSB`, `MOVSW` and `MOVSD` advance both pointers according to DF after a successful store and leave ECX unchanged.

The [condition emitter](src/jit/compile/conditions.rs) can test a saved result or compare saved operands without unpacking EFLAGS. It uses CR5 for the result and CR6 and CR7 for signed and unsigned comparisons, including signed branches after `INC` and `DEC`. Alignment guards can use CR0 without destroying those conditions. A new flag producer or a native helper invalidates the cached comparisons. The saved lazy operands remain available for fault recovery and the next chained block. For carry-preserving `INC`/`DEC` and carry-consuming `ADC`/`SBB`, PowerXP replaces the 38-word inline unknown-carry sequence with a 2-word `bl`/`mtlr` call to one shared pure-PPC carry stub in `JitCache` (profiled under `CARY`) that handles all 25 `LAZY_*` opcodes without calling `jit_materialize_flags` or mutating `R_LAZY_*`. Non-zero `SHL`/`SHR`/`SAR` plus `MUL`/`IMUL` clear their architecturally undefined flags instead of materializing prior state. Unhandled conditions such as parity still use the full flags helper.

Two consecutive conditional jumps can share a comparison in one block. An unsigned branch reached from another block can also reuse a pending 32-bit subtraction after checking for an incoming borrow. The runtime patches nearby direct links to decrement the block budget and use one conditional branch (setting PowerPC's `y=1` taken hint `bgt+` on forward links, and scheduling `mtctr` ahead of `cmpw` + `beqctr+` in shared indirect dispatch). Longer links keep the two-branch sequence. Existing sidecars get the shorter links and branch hints when loaded by the updated runtime. Rebuild them for the v6 hot/cold split and emitter changes.

The [list walker](src/jit/compile/walk.rs) recognizes a 32-bit field comparison and conditional exit followed by an optional LEA of the link address, a next-pointer load, TEST and JNE back to the comparison. It accepts signed, unsigned and equality branches with either operand order. The complete loop must fit on one guest page. The two loads retain separate x86 fault PCs, and the PowerPC count register limits traversal to the remaining block budget even for cyclic lists.

In BYOND 506.1251 this covers the suspended-proc queue search at `byondcore.dll+0xdc599`. The aligned loop takes 14 PowerPC instructions per continuing node, down from 22 with both nearby links patched. Update `wowppc.dll` for live translation. Regenerate `byondcore.dll.aot.dll` with `wx86-aot --wowppc` to use the optimization offline.

### Block dispatch on PowerXP

WOWPPC checks the chain budget every 1,024 transitions. The [trampoline](src/jit/trampoline.rs) keeps the x86 registers and deferred flags live across a refill when the next PC hits its first dispatch slot, the cache has no waiting writer and the thread has no suspension request. A miss, a pending request or the fourth budget expiry sends control back to the dispatcher. NT 4.0 retains the 256-transition budget.

Direct links on PowerXP take three PowerPC instructions in hot code plus a four-word cold stub (`lis`/`ori` target EIP, `li EXIT_CHAIN`, `blr`) on the cold pages, down from seven hot words in v5..v8 and ten in v4/NT4. When the runtime patches a compact link, the budget countdown and branch overwrite the original slot ID in hot code, and the cold stub flips `EXIT_CHAIN` to `EXIT_BUDGET` (keeping `b cold_exit` at +2 for near links, or branching `ble cold_exit` over `b target` for far links). Existing v4..v8 inline sidecars remain supported at install and patch time. Each code-cache generation creates [shared lookup code](src/jit/dispatch.rs) on demand for indirect jumps and calls, a separate path for returns, and the shared carry stub. RET still reads the x86 stack at the original fault site. All shared stubs start on a 32-byte boundary, and both dispatch probes overlap the index calculation with the budget check. A thread keeps a 2-way set-associative return table with 512 sets (1,024 entries, 8 KiB, 16-byte aligned so both ways share one 32-byte MPC7400 L1D cache line) and a direct-mapped 256-entry indirect table (2 KiB). The low bits of the guest address select a set or slot, and a hit requires a full address match. On a return miss, a global lookup demotes way 0 to way 1 and installs the new entry in way 0. Indirect `JMP` and `CALL` sites also emit inline monomorphic caches (ICs) that latch the first target into hot code; repeated misses to a second or third distinct target freeze the cold miss path to `INDR` without evicting the dominant target, while a fourth distinct target (megamorphic dispatch such as a wide switch) overwrites the hot IC entry directly with a branch to `INDR` to avoid cold-page hops. The runtime invalidates both tables before re-entering a new cache generation.

On a miss, the shared probes search a 65,536-slot process-wide block index (512 KiB). Each collision advances by an odd number of slots derived from the guest address. This visits every slot even if several DLLs use the same initial bucket. NT 4.0 keeps its original 32,768 slots and linear probing.

At 49,152 indexed blocks (75% load), the next insertion sorts the existing block records by guest address and clears the index. Direct links and per-thread predictions remain valid. A later dispatch can find the original code by binary search and restore its index entry under the writer lock. Each XP block record uses four extra bytes for the native address. The code cache still holds up to 65,536 translations in 12 MiB, with 8 MiB and 4 MiB allocation fallbacks.

The JIT and block compiler also handle `DIV` and `IDIV` with 32-bit memory divisors, including unaligned sources. A fault fetching the divisor takes priority over divide errors. A native helper handles wide dividends. Division by zero and quotient overflow restart in the interpreter.

### Kernel-assisted CMPXCHG8B on PowerXP

32-bit PowerPC lacks a 64-bit `lwarx`/`stwcx.` pair, so WOWPPC routes `CMPXCHG8B` and `LOCK CMPXCHG8B` across Tier 0, Tier 1 JIT, and v4/v5 packed block AOT through PowerXP's kernel-owned user helper at `0xFFFFEC40` (discovered via the `PXPH` header at `0xFFFFEC00` in `KIPCR2`).

- **Fast path (8-byte aligned on UP):** Runs in user mode inside a kernel-monitored Restartable Atomic Sequence (`sync`, `lwz`/`lwz`, compare, raw 64-bit `lfd`/`stfd` commit with Intel-required writeback on mismatch, `sync`). Async user interrupts and recoverable page faults (COW, demand-zero, page-in) inside the sequence rewind `IAR` back to the start of the sequence in `real0.s`.
- **Syscall path (unaligned, page-crossing, SMP, or `/NOPOWERXPRAS`):** Enters PowerXP's unused Table 3 extension syscall `0x3000` (`NtPowerXpCompareExchange64`), which locks each spanned user page separately, executes an indivisible 64-bit CAS (parking other CPUs via IPI on SMP), and raises a standard NT exception on fault when `POWERXP_CAS64_RAISE_ON_FAULT` is set.
- **SEH and fallback:** `WowPpcPrepareForException` recognizes faults originating inside `[0xFFFFEC40, HelperEnd)` and rolls back to the faulting x86 `CMPXCHG8B` instruction via `LR - 4`, preserving all guest registers and non-`ZF` flags. Older kernels without the `PXPH` header fall back to an in-process non-atomic helper. NT 4.0 Wx86 is unchanged and continues to execute `CMPXCHG8B` in Tier 0.

### Fast syscalls and system DLL exports on PowerXP

WOWPPC accelerates retail XP SP1 system calls and hot stateless exports from x86 `ntdll.dll`, `kernel32.dll`, and `msvcrt.dll` directly inside `JitCache` without modifying guest PE images or the PowerXP kernel. NT 4.0 Wx86 is unchanged.

- **Direct pass-through syscalls:** The shared JIT and block AOT compiler recognizes the 13-to-15-byte XP SP1 syscall stub (`mov eax, <num>; mov edx, 0x7FFE0300; call edx; ret [N]`) for pass-through NT (`0x0000..=0x011B`) and Win32k (`0x1000..=0x129A`) services outside the 37 WOWPPC-intercepted services. Instead of exiting to the dispatcher, stepping the `0x7FFE0300` gate, and copying a fixed 16 stack words, the fused block calls `..wowppc_fast_syscall`, reads only the exact `N / 4` argument words while holding `JIT_LOCK`, syncs `CpuState`, unlocks `JIT_LOCK` around the PowerPC `sc` instruction, relocks with a cache-generation and suspend check, and returns straight through the shared `RETN` predictor. Intercepted syscalls remain on `dispatch_int2e` with exact argument word counts. Recompile `SysWOW32` sidecars with `wx86-aot --wowppc` to fuse pass-through stubs offline; existing v4 through v7 sidecars keep working.
- **Native system DLL exports:** On startup (for `ntdll.dll`) and on first image probe (for `kernel32.dll` and `msvcrt.dll`), WOWPPC scans each DLL's PE32 export directory (skipping forwarders and cleaning up entries on unmap) and installs native PowerPC blocks for 38 stateless/inline exports. Seventeen inline blocks handle `GetProcessHeap` (`TEB->PEB->ProcessHeap`), `GetTickCount` (reading `0xFFFFE000`/`0xFFFFE004` directly without shared-page faults or Tier 0 `shrd`), TEB getters (`RtlGetLastWin32Error`, `RtlSetLastWin32Error`, `GetCurrentProcessId`, `GetCurrentThreadId`), `TlsGetValue`/`TlsSetValue` (slots `< 64`), `Interlocked*`, `RtlFirstEntrySList`, and uncontended/recursive `RtlEnterCriticalSection`/`RtlLeaveCriticalSection`/`RtlTryEnterCriticalSection`. Twenty-one memory and string exports (`memcpy`, `memmove`, `RtlMoveMemory`, `memset`, `RtlZeroMemory`, `RtlFillMemory`, `RtlFillMemoryUlong`, `memcmp`, `RtlCompareMemory`, `RtlCompareMemoryUlong`, `memchr`, `strlen`, `strcmp`, `strncmp`, `strcpy`, `strchr`, `strrchr`, `wcslen`, `wcscmp`, `wcsncmp`, `wcscpy`, `wcschr`) call 18 pure-leaf PowerPC routines in a single `PAGE_EXECUTE_READ` page using 16-byte unrolled copies/fills and 4-byte SWAR scans.
- **Native PowerPC heap:** Because PowerXP's native PowerPC `ntdll.dll` and retail x86 XP SP1 `ntdll.dll` share identical 32-bit `HEAP`, `HEAP_ENTRY`, `HEAP_LOOKASIDE`, `SLIST_HEADER`, and `RTL_CRITICAL_SECTION` layouts, WOWPPC redirects nine hot x86 `ntdll.dll` heap exports (`RtlAllocateHeap`, `RtlFreeHeap`, `RtlReAllocateHeap`, `RtlSizeHeap`, `RtlLockHeap`, `RtlUnlockHeap`, `RtlGetUserInfoHeap`, `RtlSetUserValueHeap`, `RtlSetUserFlagsHeap`) directly to native PowerPC `ntdll.dll` through the `.pdata`-unwound `..wowppc_fast_heap` bridge. Regular busy blocks in `RtlSizeHeap` compute `(Size << 3) - UnusedBytes` inline without unlocking `JIT_LOCK`, and `RtlFreeHeap(..., NULL)` short-circuits to `TRUE`. Heap lifecycle APIs (`RtlCreateHeap`, `RtlDestroyHeap`, `RtlSetHeapInformation`, tag management) remain in x86 `ntdll.dll`, and compatibility guards bail cleanly to x86 when `CommitRoutine != NULL`, `FrontEndHeapType > 1` (LFH), debug/page-heap/tag flags (`0x7FFE_0000`), or heap tag tables are active. During a native heap call, `..wowppc_fast_heap` swaps `TEB->StackBase`/`StackLimit` to the thread's native PowerPC stack and sets `in_native_call = 1` so internal native `ntdll` `__try`/`__except` handlers run first; escaping exceptions (`HEAP_GENERATE_EXCEPTIONS` OOM, `RtlSizeHeap(NULL)`, `RtlReAllocateHeap(bad_ptr)`) are caught by `wowppc_fast_heap_handler`, unwound with native `RtlUnwind` so inner `__finally` blocks release `Heap->LockVariable`, and forwarded to x86 `FS:[0]` SEH via `EXIT_NATIVE_EXC`. This path requires an updated PowerXP `ntdll.dll` whose `RtlPcToFileHeader` resolves `NtDllBase` and `WowPpcHandle` while `UseWowPpc != 0` (rebuild `libcntpr.lib` and `ntdll.dll` in `nt5-kernel-build` to also pick up word-aligned `memset`/`memcpy`/`memmove` and heap prologue optimization). On older unpatched `ntdll.dll` builds, startup `RtlPcToFileHeader` probing disables the native heap redirect automatically and falls back to x86 `ntdll.dll`.
- **XP SP1 CRT heap.** The runtime checks the retail `msvcrt.dll` image fingerprint, system heap mode and native heap guards before redirecting `malloc`, `calloc`, `realloc` and `free`. Allocation and resize require `_newmode == 0` and a request no larger than `0xffffffe0`. `realloc(NULL, n)` follows `malloc(n)`, including a one-byte request for zero. For a non-null pointer, `realloc(p, 0)` frees the allocation even when `_newmode` is set. The native bridge commits a null result and pops just the return address before checking for suspension or a cache flush.
- **Fallback and SEH:** Contended critical sections, uninitialized critical sections, TLS slots `>= 64`, LFH/debug/tagged heaps, and `RtlReAllocateHeap(..., NULL, ...)` bail cleanly to x86 code via `EXIT_INTERPRET` without losing state. Hardware faults inside `..wowppc_fast_syscall` argument loads, inline `RtlSizeHeap` header probes, or the native leaf page roll back through `LR - 4` in `WowPpcPrepareForException` to the guest export or stub entry point for normal x86 `FS:[0]` SEH delivery.

Verified on single untraced PowerXP SP1 IDE boots in QEMU 7400 (512 MiB, networking disabled, JIT only, one VM at a time) against the previous `wowppc.dll`. The live x86 test harness also verified contended cross-thread critical sections, blocking `WaitForSingleObject`, Win32k `SendMessageA` nested `WowPpcUserCallback`, and x86 SEH recovery from `strlen(NULL)` in both `ntdll.dll` and `msvcrt.dll` (rolling `EIP` back to each export's entry point). Physical G3 and G4 timings remain unmeasured.

| Microbenchmark (guest `GetTickCount`) | Before | After | Speedup |
|---|---:|---:|---:|
| 100k `NtQueryPerformanceCounter` (2-arg syscall) | 1,210 ms | 880 ms | 1.38x |
| 100k `NtYieldExecution` (0-arg syscall) | 1,380 ms | 1,070 ms | 1.29x |
| 50k `GetTickCount` | 5,020 ms | 10 ms | ~500x |
| 200k uncontended `Enter`/`TryEnter`/2x `LeaveCriticalSection` | 80 ms | 60 ms | 1.33x |
| 200k `TlsGetValue` + `InterlockedIncrement` + `InterlockedCompareExchange` | 30 ms | 20 ms | 1.50x |
| 40k x 1 KiB `ntdll` `memcpy` + `strlen` + `memcmp` | 930 ms | 90 ms | 10.3x |
| 40k x 1 KiB `msvcrt` `memcpy` + `strlen` + `memcmp` | 920 ms | 90 ms | 10.2x |

A separate PowerXP SP1 QEMU 7400 heap harness compared the same `wowppc.dll` on an unpatched `ntdll.dll` (automatic x86 heap fallback) against the updated PowerXP `ntdll.dll` + `libcntpr.lib` (native PowerPC heap active) across two sequential passes per fresh boot (512 MiB, networking disabled, JIT only, 10 ms `GetTickCount` granularity). All 12 functional checks passed on both boots: `GetProcessHeap`, 0 B to 600 KiB alloc/size/grow/shrink/free, growable/`HEAP_NO_SERIALIZE`/fixed private heaps, `LocalAlloc`/`LocalReAlloc` + `Rtl*User*Heap`/`HeapLock`/`HeapUnlock`, `msvcrt` `malloc`/`calloc`/`realloc`/`_msize`/`free`, internal native SEH recovery on `HeapFree(h, 0, 0xDEADBEEF)`, escaping SEH delivery + post-unwind cross-thread lock checks on `HEAP_GENERATE_EXCEPTIONS` OOM and invalid pointers, LFH fallback (`FrontEndHeapType == 2`), and a 4-thread 6,000-op stress test. End-to-end BYOND and physical G3/G4 heap timings remain unmeasured.

| Heap microbenchmark (pass 1 / pass 2, guest `GetTickCount`) | x86 fallback heap | Native PPC heap | Speedup |
|---|---:|---:|---:|
| 200k 64 B `HeapAlloc` + `HeapFree` (lookaside) | 250 / 240 ms | 170 / 160 ms | 1.47x - 1.50x |
| 40k `HeapAlloc` + `HeapSize` + `HeapReAlloc` + `HeapFree` | 160 / 170 ms | 90 / 90 ms | 1.78x - 1.89x |
| 50k 512-slot working set (`24 B..4 KiB`, `HEAP_ZERO_MEMORY`) | 190 / 190 ms | 80 / 80 ms | 2.38x |
| 20k 4 KiB `HEAP_ZERO_MEMORY` `HeapAlloc` + `HeapFree` | 100 / 100 ms | 40 / 40 ms | 2.50x |
| 100k `msvcrt` `malloc` + `free` (64 B) | 180 / 180 ms | 120 / 100 ms | 1.50x - 1.80x |

### NT 4.0 ahead-of-time translation

Pre-translate a 32-bit x86 `.exe` or `.dll` on Linux into a sidecar PowerPC `.aot.dll` (drop it next to the PE on NT 4.0 PowerPC):

```sh
cargo build --manifest-path wx86cpu/Cargo.toml --release --bin wx86-aot
wx86cpu/target/release/wx86-aot path/to/app.exe              # writes path/to/app.exe.aot.dll (base 604)
wx86cpu/target/release/wx86-aot --mcpu 7400 path/to/app.dll  # tuned for Sawtooth G4 (MPC7400, -mno-altivec)
wx86cpu/target/release/wx86-aot --skip-seh path/to/app.exe   # route FS:[0] SEH functions to Tier 1 JIT
```

## BYOND 506.1251 on PowerXP

The PowerXP USB builder accepts the Windows `506.1251_byond.zip`. Build the runtime and compiler from the maciNTosh root, then assemble the image from a built PowerXP tree. The builder needs the XP SP1 x86 CD or a complete SysWOW32 tree and a Wine installation that can run the 32-bit `dm.exe`.

```sh
make -C wx86cpu wowppc.dll
cargo build --manifest-path wx86cpu/Cargo.toml --release --bin wx86-aot
cd ~/Code/compiler-stuff/nt5-kernel-build
python3 -P qemu_boot/build_usb.py --byond506 ~/Documents/References/other-crap/506.1251_byond.zip
```

The 196 MiB `out/xp_usb.img` includes ten `--wowppc --mcpu 750` translations alongside the original programs and DLLs. Open **BYOND 506 Demo** on the desktop to play offline. QEMU 750 and 7400 both rendered Floppy Meadow, handled movement and displayed local HTML in a separate `browse()` test. A 7400 guest also compiled the demo and connected Dream Seeker to Dream Daemon over loopback. The pager can wait at "Loading game information..." offline. Physical G3/G4 testing is still pending.

### Compiling tgstation

With the 2015 snapshot `cf46c8a8a5089d94acbba928e094aff06cff73cc`, extract the tree to a writable IDE volume and run the command-line compiler in the folder containing `tgstation.dme`. Use the actual volume letter in place of `D:`.

```bat
cd /d D:\tg
"C:\Program Files\BYOND\bin\dm.exe" tgstation.dme
```

Most of this work is in `byondcore.dll`. If updating just the compiler, include `byondcore.dll.aot.dll` next to that DLL. The line `loading interface\skin.dmf` can remain on screen for several minutes after the 41,230,484-byte RSC has finished growing. During that interval a QEMU 750 guest was still scanning and comparing records in translated code. The next visible progress was the first map. A clean build creates a 12,489,410-byte DMB. For a server test, keep the matching DMB and RSC with the source tree, including `bin\bygex.dll` and the configuration files.

On PowerXP SP1 in QEMU Mac99 (750, 768 MiB, Direct USB, no NIC), a clean IDE build went from 17 min 20.22 s at `412c0cf` to 15 min 29.65 s with the rebuilt runtime and ten sidecars. These are single guest clock measurements. VMs overlapped and sampling differed, so the difference is approximate. Both builds completed without errors or warnings. Their DMBs matched the same Windows compiler under Wine byte for byte (SHA-256 `42010c665a8b52885a40a8301b1d7143bc041f94d4d3b270ab9943f3ffdee403`). All 1,431 RSC records matched except for the two timestamps per record. The ten updated sidecars, including the FMOD fix, require about 1 MiB more disk space in total.

**FMOD Ex compatibility.** Older `fmodex.dll.aot.dll` files include translations of the empty UPX0 section. FMOD fills this region at load time. In the original G3 guest Dream Seeker exited with `0xC06D007E` while loading `fmodex.dll` for `FMOD_System_Create`. The lobby rendered both after removing that sidecar and after installing its corrected replacement in the original guest. I could not verify entering the map with Observe. The updated compiler generates a 7,680-byte sidecar for the original 506.1251 FMOD DLL and leaves unpacked code to the JIT. Keep `fmodex.dll` itself in place.

The stock archive has no `.git/logs/HEAD`. Its revision helper can report that file missing when Dream Daemon starts. Both 750 guests loaded extended mode and completed subsystem initialization. The game reported a map warning about 193 active turfs. The original runtime also logged a BYOND 506 guest login from Dream Seeker over loopback. A public hub reachability warning is expected on an isolated guest.

## BYOND 334

### Profiling WOWPPC on a G4

Build a separate diagnostic runtime and keep its generated `build/wowppc.map` with the captures. From the maciNTosh root, with PowerXP already built, run the following commands.

```sh
make -C wx86cpu wowppc-profile
dll="$PWD/wx86cpu/build/wowppc.dll"
cd ~/Code/compiler-stuff/nt5-kernel-build
python3 -P build.py --link
python3 -P qemu_boot/build_usb.py --ntfs --wowppc-dll "$dll" --byond506 ~/Documents/References/other-crap/506.1251_byond.zip out/xp-profile.img
```

Use Direct USB or a persistent IDE installation. The rebuilt Mac99 HAL delivers ProfileTime interrupts from the decrementer and the kernel handles multiple profile objects and exclusive end addresses. Older HALs can produce empty histograms even when NtStartProfile succeeds. A normal `make -C wx86cpu wowppc.dll` excludes the instrumentation. The separate `profile` feature only logs AOT registration and loads on XP.

Run the x86 program normally. Each process creates `C:\WP<pid>-<time>.WPF` with a 16 MiB cap and takes two NT profile slots (eight system-wide). Budget about 4 MiB of locked cache counters plus the runtime histogram per process. Collect a minute or more of representative work and close the program normally. Copy the files before reinstalling. Checkpoints run approximately every five seconds during active dispatch and on termination calls. An idle or blocked program can delay a checkpoint. Hard resets can lose buffered writes.

```sh
python3 wx86cpu/tools/wpf.py --map wx86cpu/build/wowppc.map --timeline captures/*.WPF
python3 wx86cpu/tools/wpf.py --since 30 --until 90 --offsets --top 30 captures/*.WPF
```

The reader uses Python 3.10+ and optionally GNU `c++filt` for Rust names. Time filters select whole batches by their ending time. Process CPU times are cumulative through the last checkpoint. Compare elapsed time with user and kernel CPU time before interpreting the PC percentages. Use a separate uninstrumented run for speed comparisons.

- **AOT and JIT** identify the installed block containing the interrupted PC, even in a mixed chain. The address is the x86 block entry relative to the guest module. `--offsets` adds the 8-byte PowerPC bucket within the block. Cache flushes drain samples before addresses get reused.
- **RETN** and **INDR** count PC samples in the shared return and indirect transfer code. **CARY** counts samples in the shared pure-PPC carry stub. The budget exit count covers full returns to the dispatcher. Lightweight refills stay inside the trampoline.
- **Sampled dispatch edges (`hw-profile` only):** When built with `hw-profile`, `RETN`, `INDR`, and frozen IC misses enter via `bl` so `LR` identifies the source block, and a per-thread countdown samples every 2,039th transfer into a lock-free edge table. Captures record outcome counters (`ERL1`/`ER2H`/`ERGL` for 2-way `RETN`, `EIL1`/`EIGL` for `INDR`, `EICM` for cold IC misses, `ELOS` for dropped entries) and `(source, target)` edge tables (`EDGR`, `EDGI`, `EDGC`). `wpf.py` reports hit-rate breakdowns, RET site top-1 dominance, and ranked hot edges. Normal `wowppc.dll` builds omit the sampling prologue and emit plain `b` branches.
- **NAT** covers the native WOWPPC image, including compiler, interpreter, helpers and profiling overhead. Function names use the nearest preceding symbol. Percentages cover captured PCs only. Kernel, wait time, other DLLs and legacy LLVM sidecar bodies are outside these ranges. Timer sampling can alias periodic loops. Hardware events come from the optional driver below.
- **PROB, SIDE, CHNK, MISS** count image probes, registrations, cold chunk fetch attempts and packed lookups that fell through to JIT. **AINS/JINS** count new installs, **ABYT/JBYT** padded bytes. **LLVM** counts legacy function-chain entries.
- **COMP, SKIP, LINK, RACE, FAIL** count compile attempts, interpreter-only results, patched links, stale installs and failed installs. **INVA, FLSH, FULL** distinguish invalidation requests, actual cache resets and capacity resets. **RYLD/WYLD** count reader/writer wait callbacks.
- **FALL** counts fallback entries, which can each handle multiple instructions. **LOST** counts entries omitted from the bounded site table. **FORC, FAUL, RETR** count forced single steps, native exception recoveries and shared-page retries. Site counts use the guest address and can conflate mappings reused within a checkpoint.
- **Dispatch** reports peak resident translations and the mean and longest number of slots examined per new install across the selected checkpoints. **RIDX** counts index rebuilds and **REST** counts restored mappings. A rebuild retains translated code and does not increment **FULL**. The peak includes blocks retained across checkpoints and excludes shared stubs.
- **Wall ms** totals time-base deltas across threads. Probe, packed lookup and installation include lock waits, and probe and lookup can include I/O. The totals can overlap. The 32-bit interval counters wrap after about 172 accumulated seconds at 25 MHz. Exit reasons count returns to the dispatcher, so linked transitions within a chain are invisible to these counts.

### Polling the G4 performance monitor

Build the diagnostic DLL and PowerXP kernel/HAL as above. For a profiling USB image, add the following in `nt5-kernel-build` with `dll` set to the absolute path of `wx86cpu/build/wowppc.dll`.

```sh
python3 -P drivers/build_drivers.py g4pmu
python3 -P qemu_boot/build_usb.py --ntfs --g4-pmu --wowppc-dll "$dll" --byond506 ~/Documents/References/other-crap/506.1251_byond.zip out/xp-pmu.img
```

The profiler opens `\Device\G4Pmu` and takes a baseline on process startup. Run `python3 wx86cpu/tools/wpf.py --timeline captures/*.WPF` with the matching native map. The PVR line identifies the processor. QEMU, unsupported CPUs, occupied monitors, missing drivers and access failures leave timer sampling available. Ordinary builds never open the device.

**Scope and interpretation.** The PMU counts user-mode work on the entire CPU, including other applications. Overlapping readers share the same counters. Avoid adding their totals or assigning an interval's misses to a particular guest PC. Close unrelated applications, measure an idle baseline and compare repeated runs with consistent inputs. Samples and counters include profiler overhead. The four groups rotate at a nominal 10 ms. The reader displays observed counts for each group's actual time window without extrapolating. Group duration includes time in the kernel even though the counters exclude it. Wait for several rotations before interpreting ratios.

| Group | Four counters in register order |
|---|---|
| General | cycles, L1 data misses, completed PPC instructions, mispredicted branches |
| Fetch | L1 instruction miss fetches, L1 instruction reloads, completed PPC instructions, cycles |
| MMU | cycles, instruction TLB misses, data TLB misses, completed PPC instructions |
| Atomics | cycles, load-reserve, store-conditional, successful store-conditional |

IPC and misses per thousand instructions (MPKI) use only simultaneous counts from the same group. Completed PPC instructions exclude folded branches. L1 data misses include touches. A rejected interval means the poll was too late or a counter reached its high bit. Short runs can show unavailable ratios. See the [MPC7410/MPC7400 manual, chapter 11](https://www.nxp.com/docs/en/reference-manual/MPC7410UM.pdf#page=513).

WPF1 stores a `PMU1` row (PVR, device status or NTSTATUS, current reader count) followed on success by 28 `PMC ` rows. Each contains `group * 8 + field` and a cumulative unsigned 64-bit total, low word first. Fields 0–3 follow the table, then time-base ticks, accepted intervals and rejected intervals. The reader subtracts the preceding snapshot before applying the time filter. Old WPF files still work.

### PowerXP performance

#### Dream Daemon on the Sawtooth G4

BYOND 506.1251 initialized tgstation `cf46c8a8` on a physical MPC7400 running PowerXP SP1. Both runs used the same v7 sidecars and the profiling DLL with one PMU reader. The baseline excludes the initial trusted-mode prompt. The updated run starts at process launch. Times are approximate because the profiler checkpoints about every five seconds. The two runs issued 162,567 and 162,571 `NtSetInformationFile` calls, respectively.

| Initialization metric | v7 (`9338022`) | Updated runtime |
|---|---:|---:|
| Elapsed time | 22 min 48 s | 22 min 26 s |
| `msvcrt!realloc` interpreter fallbacks | 1,436,890 | 0 |
| Return dispatch PC samples | 94,932 | 82,436 |
| Indirect dispatch PC samples | 31,410 | 26,289 |
| Capacity flushes | 0 | 0 |
| IPC | 0.618 | 0.607 |
| ITLB misses in the MMU sampling intervals | 41.72 million | 50.44 million |

The first 512 KiB build used linear probing and flushed all code at 49,152 blocks. Its longest insertion took 3,920 probes. With the odd stride and one index rebuild, the updated runtime retained 56,118 blocks at peak during initialization. New installs averaged 1.72 probes with a maximum of 25. The remaining ITLB and IPC regressions are visible despite the shorter elapsed time. These are single profiled runs.

#### BYOND 334 on QEMU

To reproduce the block translation, run the following command on the timer-fixed BYOND 334 DLL. Install the new `wowppc.dll` and the resulting `byond.dll.aot.dll` together. The `--base` value sets the PE preference for comparison with the original sidecar. The block loader can map its data anywhere.

```sh
wx86cpu/target/release/wx86-aot --wowppc --mcpu 750 --base 0x2a000000 path/to/byond.dll
```

#### Block dispatch and memory division

These results compare the list-walk build with 1,024-transition safepoints, shared dispatch, return prediction and memory-operand division enabled together. Each row uses three fresh PowerXP SP1 IDE boots on QEMU 7400 with 512 MiB and networking disabled. Only one VM was timed at a time. Each AOT run used the corresponding translation of the timer-fixed BYOND 334 DLL. All 12 runs compiled the late-2003 `cellautomata.dme` without errors or warnings, reproduced the 154,533-byte reference DMB byte for byte and initialized the server. Physical G4 performance is unmeasured.

| Median guest time | JIT before | JIT after | Block AOT before | Block AOT after |
|---|---:|---:|---:|---:|
| Load BYOND and dependencies | 2.38 s | 2.46 s | 2.57 s | 2.51 s |
| Compile the world | 6.67 s | 6.23 s | 6.64 s | 6.28 s |
| Initialize the server | 20.92 s | 18.11 s | 19.66 s | 16.88 s |
| Total per run | 29.98 s | 26.60 s | 28.91 s | 25.69 s |

Totals are medians of the three per-boot sums. Both compilers generated 80,548 BYOND 334 blocks. Their uncompressed PowerPC code fell from 13,475,192 to 10,420,344 bytes. The BYOND 506.1251 core went from 27,613,516 to 21,839,720 bytes for the same 165,871 entries. These figures exclude padding and the two shared routines generated when installing blocks.

#### Scalar instructions and lazy flags

Compared with `cb27f6d`, median time fell by 6.2% with live JIT compilation and 11.5% with the BYOND sidecar. Each column covers three untraced, fresh PowerXP SP1 Direct USB boots on QEMU 750 with 512 MiB and networking disabled. One VM ran at a time. The AOT runs used only the timer-fixed BYOND 334 DLL's matching translation. All 12 runs compiled the late-2003 `cellautomata.dme` without errors or warnings, matched the 154,533-byte reference DMB byte for byte and initialized the server successfully.

| Median guest time | JIT before | JIT after | AOT before | AOT after |
| --- | ---: | ---: | ---: | ---: |
| Load BYOND and dependencies | 7.65 s | 7.61 s | 8.04 s | 8.03 s |
| Compile the world | 13.36 s | 12.55 s | 14.20 s | 13.20 s |
| Initialize the server | 36.00 s | 33.56 s | 32.68 s | 27.36 s |
| Total per run | 57.32 s | 53.74 s | 54.90 s | 48.59 s |

Totals are medians of the per-run sums of the three guest `GetTickCount` intervals. They exclude OS boot and offline translation. Optimized totals ranged from 53.60 to 53.81 seconds for JIT and 48.27 to 48.90 seconds for AOT. These are emulator results. Physical G3 and G4 timings remain unmeasured.

Both BYOND sidecars cover the same 81,852 blocks. The PowerPC instruction count fell from 3,706,282 to 3,396,895 and flag helper call sites fell from 9,566 to 3,293. These are static counts. The block at guest address `0x10088822` shrank from 80 to 65 words, including a copy, zero and mask sequence that dropped from 12 to four words.

#### Earlier LLVM function and block comparison

The original LLVM function sidecar was 23.0 MiB. During a separate instrumented run, the compiler workload returned from JIT code into BYOND 1.74 million times. Server initialization did so 7.38 million times. Each boundary could spill guest registers, materialize flags and go through the dispatcher. Indirect calls to imported functions also searched the 44,327-entry local table.

The first block sidecar was 5.29 MiB and contained 81,852 precompiled blocks. They share the JIT's register assignment, branch linking and fault tables. On a separate instrumented boot, opening and mapping this archive as a read-only file took 10 ms versus 3.92 s as an executable image. The guest copy and fingerprint check took about 50 ms. The read-only mapping defers some I/O until a block is requested.

Each column below is a separate untraced PowerXP SP1 Direct USB boot on QEMU 750 with 512 MiB and networking off. One VM ran at a time. The AOT runs used only the timer-fixed `byond.dll` sidecar. The same x86 harness compiled the late-2003 `cellautomata.dme` with zero errors and warnings on all four runs, produced the same 154,533-byte reference DMB and called `InitServer` successfully.

| Direct USB, guest GetTickCount | Earlier JIT | LLVM functions | JIT at `cb27f6d` | Block AOT at `cb27f6d` |
| --- | ---: | ---: | ---: | ---: |
| Load BYOND and dependencies | 8.60 s | 17.54 s | 7.63 s | 7.98 s |
| Compile the world | 16.16 s | 18.10 s | 13.48 s | 14.10 s |
| Initialize the server | 39.81 s | 60.32 s | 37.34 s | 32.25 s |
| Sum of the three phases | 64.57 s | 95.96 s | 58.45 s | 54.33 s |

The totals sum the three guest timers. They exclude OS startup and offline translation. These are single runs and small timing differences can vary. Physical G3 and G4 performance remains unmeasured.

#### Earlier JIT comparison

The XP SP1 build measured here also translated the x86 system DLLs. It requested 8 MiB of code space per process and retried with 4 MiB if the allocation failed. The block index had 65,536 slots on XP and 32,768 on NT 4.0. Indirect calls, jumps and returns probed this index in generated code so colliding targets could keep the guest registers live. Consecutive stack operations could share an alignment check. The interpreter handled misaligned stacks and could batch up to eight adjacent x87 operations after an interpreter exit.

The following JIT-only timings are from two clean PowerXP SP1 boots with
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

Run `python3 -P win32gui/build_win32_gui.py` in `nt5-kernel-build` and rebuild the XP image, or replace `C:\WINDOWS\system32\user32.dll` offline with `out/user32.dll`. Keep the x86 copy in `SysWOW32`. Updating `wowppc.dll` alone cannot resolve this collision. These gameplay measurements used the JIT and interpreter with no sidecars.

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

- Self-modifying code needs an explicit instruction cache flush. NT 4.0 `CpuFlushInstructionCache` and XP guest `NtFlushInstructionCache` invalidate overlapping JIT blocks and sidecars. WOWPPC also drops translations on view unmap and virtual memory release.
- The LLVM function backend lifts VC6 C++ `FS:[0]` SEH frames by default (flushing `CpuState` on every `FS:` write and before every `BOP` call such as `RaiseException` / `_CxxThrowException`). An unexpected raw hardware fault (such as a null-pointer Access Violation caught by `__except`) inside an LLVM AOT function releases the translation lock and reports the last synced `CpuState`. Mid-loop register values may be stale. Pass `--skip-seh` for binaries that intentionally recover from raw hardware faults via `__try`/`__except` so those functions stay on Tier 1 JIT.
- Packed SIMD (`*ps`/`*pd`/integer vector ops) runs on the Tier 0 interpreter. `wx86-aot` intentionally passes `-mno-altivec` even with `--mcpu 7400` because LLVM auto-vectorization emits unswizzled `lvx`/`stvx` instructions that ignore PowerPC `MSR[LE]=1` address swizzling on NT 4.0; explicit swizzle-aware G4 AltiVec (`VMX`) SIMD acceleration is deferred for later.
- x87 transcendentals (`FSIN`/`FCOS`/`FSINCOS`/`FPTAN`/`FPATAN`/`F2XM1`/`FYL2X`/`FYL2XP1`) evaluate via `libm` `f64` (53-bit precision) in both the interpreter and compiled blocks. BCD and environment save/restore instructions still use the interpreter. Tests cover masked floating-point exceptions. Delivery of unmasked x87 traps remains unimplemented.
- NT 4.0 PowerPC's stock 1996 `COMCTL32.dll` (4.70 RTM/SP2) crashes when apps pass `TVI_ROOT` (`0xFFFF0000`) to `TVM_GETNEXTITEM(TVGN_CHILD)` (for example VC6/MFC `CTreeCtrl::GetChildItem(TVI_ROOT)` in BYOND 334 Dream Maker); patch `C:\WINNT\System32\COMCTL32.dll` with `python3 nt4/patch_comctl32.py`.
