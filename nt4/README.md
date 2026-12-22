# NT4 PowerPC build dependencies

The HAL, drivers and control panel use this subset of the NT4 development
kits. They build without a separate entii-for-workcubes checkout. The C
builds use LLVM from `/opt/llvm-ppc-nt/bin` by default. The Rust drivers
build with `cargo +nt-ppc build --release` from `crates/`.

The headers and resource includes in `crt/`, `ddk/`, `hal/` and `sdk/`
come from the corresponding [Wack0/entii-for-workcubes NT4 directories](https://github.com/Wack0/entii-for-workcubes/tree/1619ca6763ba931f6453c438727a247f1220777b/nt4).
This preserves the header changes used by that project. The selection
covers the current C sources, resource scripts and macpanel bindgen input.
New components may need additional headers.

The import libraries in `lib/` came from the local entii-for-workcubes
build environment. They match the NT4 DDK's `ddk/lib/ppc/free/` files
byte for byte. These are Microsoft kit files supplied separately from
the upstream Git checkout. The original notices and kit terms apply.

## Kernel build experiments

Two files under `kernel/` came from the local `Downloads/other-crap`
collection. Both are preserved as received, separate from the driver
and HAL build paths.

- For kernel compile tests, put `nt4/kernel/include` ahead of
  `winnt4/public/sdk/inc` in the include search path. Its `ntdbg.h`
  bypasses damaged declarations in the NT4 tree. It substitutes `ULONG`
  for several pointer and callback types. Verify those declarations
  before relying on them at runtime.
- `kernel/reference/MAKEFILE.DEF` documents a modified DDK build with
  hard-coded Windows paths. It is for comparison with
  `winnt4/public/oak/bin/makefile.def`.
- `kernel/patches/` holds the unified patches applied to the NT4 source
  tree by `kernel/build.py` (Clang/PASM compatibility fixes and
  user-mode AltiVec support).
- `kernel/build.py` prepares the patched NT4 tree, generates
  `build.ninja` and `compile_commands.json` (via `ninja_syntax`), and
  runs `ninja` to compile and link `ntkrnlmp.exe` with
  `/opt/llvm-ppc-nt/bin`. Scratch sources and build outputs stay outside
  the repo (`NT4_KERNEL_OUT`, defaulting to
  `~/Code/compiler-stuff/nt4-kernel-build/out`).

## Rust standard library

[The NT4 PowerPC console probe](rust-std/README.md) builds Rust's standard
library for user-mode programs from Lucy's Rust checkout. Run
`make -C nt4/rust-std check` from the repository root.

## DLL patches

- `patch_comctl32.py`: patches NT 4.0 PowerPC `COMCTL32.dll` (4.70 RTM and
  SP2) so `TVM_GETNEXTITEM` with `TVGN_CHILD` treats `hItem == TVI_ROOT`
  (`0xFFFF0000`) the same as `NULL`, matching ComCtl32 4.71+ / NT5. Fixes
  access violations in TreeView apps such as BYOND 334 Dream Maker. Usage:
  `python3 nt4/patch_comctl32.py COMCTL32.dll [OUT.dll]`.
- `patch_byond334.py` makes a copy of the original x86 BYOND 334
  `byond.dll` with the offline timer fix for busy worlds. It checks the
  input and output hashes and refuses to overwrite an existing file.
  [Rebuild the matching sidecar](../wx86cpu/README.md#byond-334) from
  the patched copy.
