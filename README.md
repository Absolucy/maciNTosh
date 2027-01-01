# Windows NT for Power Macintosh (maciNTosh)

ARC firmware, stage 1 bootloaders, Windows NT 4.0 PowerPC HAL and device drivers, partitioning tools, and cross-build infrastructure for running Windows NT on PowerPC Macintosh hardware. This repository is a personal fork of [Wack0/maciNTosh](https://github.com/Wack0/maciNTosh) focused primarily on Mac99 (Uni-North / KeyLargo) systems and NT 4.0 PowerPC.

## Table of Contents

- [Windows NT for Power Macintosh (maciNTosh)](#windows-nt-for-power-macintosh-macintosh)
  - [Table of Contents](#table-of-contents)
  - [Supported hardware](#supported-hardware)
    - [Mac99 (Uni-North)](#mac99-uni-north)
    - [Gossamer (Grackle)](#gossamer-grackle)
    - [OS compatibility](#os-compatibility)
  - [Repository layout](#repository-layout)
  - [Firmware and driver features](#firmware-and-driver-features)
    - [ARC firmware](#arc-firmware)
    - [Windows NT 4.0 drivers in this repository](#windows-nt-40-drivers-in-this-repository)
  - [Installing Windows NT](#installing-windows-nt)
    - [Partitioning](#partitioning)
    - [Installing on Mac99 (USB or CD)](#installing-on-mac99-usb-or-cd)
    - [Manual and Gossamer CD installation](#manual-and-gossamer-cd-installation)
    - [Dual-booting Mac OS 8/9 and Mac OS X](#dual-booting-mac-os-89-and-mac-os-x)
  - [Building](#building)
    - [Building ARC firmware](#building-arc-firmware)
    - [C drivers and HAL (NT 4.0)](#c-drivers-and-hal-nt-40)
    - [Rust kernel drivers (NT 4.0)](#rust-kernel-drivers-nt-40)
    - [Tools, utilities, and Rust std](#tools-utilities-and-rust-std)
  - [Known issues](#known-issues)
    - [Mac99](#mac99)
    - [Gossamer / Grackle](#gossamer--grackle)
  - [License and acknowledgements](#license-and-acknowledgements)

## Supported hardware

### Mac99 (Uni-North)

> [!NOTE]
> Mac99 is the primary target of this fork/repo, as it's what I have (iMac G3 and PowerMac G4 Sawtooth - I do not have any Grackle devices) ~Absolucy

Systems using the Uni-North memory controller / PCI host and KeyLargo super-I/O chip, as well as later derivatives such as Pangea and Intrepid:

- Power Macintosh G4 (AGP "Sawtooth" and later) - verified booting installed Windows NT 4.0 Workstation to the desktop on real Sawtooth hardware with the full driver stack (`halunin`, `atapimio`, `macusb`, `r128mp`/`r128disp`, `macsnd`, `gmacdrv`)
- iMac G3 (slot-loading) and iMac G4
- PowerBook G3 FireWire ("Pismo")
- iBook G3 and iBook G4
- PowerBook G4

Mac99 systems with USB-only input (desktops, iMacs, and 2005+ laptops) are supported through the OHCI USB driver (`macusb.sys`). Hardware outside the verified Sawtooth configuration (especially non-AWACS/Screamer audio codecs and non-Rage 128 GPUs) may have quirks or fall back to basic drivers.

### Gossamer (Grackle)

Systems using the MPC106 "Grackle" memory controller / PCI host and Heathrow or Paddington super-I/O chip:

- Power Macintosh G3 (beige)
- PowerBook G3 Series ("Wallstreet", "PDQ")
- iMac G3 (tray-loading)
- Power Macintosh G3 (Blue & White "Yosemite")
- PowerBook G3 Bronze Keyboard ("Lombard")
- Power Macintosh G4 PCI ("Yikes!")

Gossamer firmware and loaders are retained from upstream. The newer Mac99 drivers and tools in this fork target Mac99 / NT 4.0.

### OS compatibility

- **Windows NT 4.0 PowerPC:** Primary target for all drivers, `macpanel`, `smb2`, `wireguard`, and Rust toolchain work in this fork.
- **Windows NT 3.51 PowerPC:** Supported by the ARC firmware for RTM and later builds. NT 3.51 betas (build 944 and below) need kernel patches for processor detection. The NT 4.0 drivers in this fork (`halunin`, `macusb`, `r128`, `macsnd`, `gmacdrv`, `atapimio`, `smb2fs`, `wgdrv`) target NT 4.0.
- **Windows NT 3.5:** Unsupported (PowerPC 601 only).

## Repository layout

| Path | Description | Details |
| :--- | :--- | :--- |
| `arcloader_unin/`, `arcunin/` | Mac99 stage 1 Open Firmware loader and stage 2 ARC firmware | C, devkitPPC |
| `arcloader_grackle/`, `arcgrackle/` | Gossamer/Grackle New World stage 1 loader and stage 2 ARC firmware | C, devkitPPC |
| `arcloaderold_grackle/` | Gossamer/Grackle Old World stage 1 bootloader | Retro68; see [readme.md](arcloaderold_grackle/readme.md) |
| `OldWorldIsoBuilder/` | Hybrid APM/ISO-9660 builder for Old World boot media | C; see [readme.md](OldWorldIsoBuilder/readme.md) |
| `ofscript/` | Host compiler for Rust-like scripts that run in Apple Open Firmware as Forth or CHRP boot scripts | Rust, see [ofscript/README.md](ofscript/README.md) |
| `baselibc/` | Freestanding C library for big-endian stage 1 loaders (`arc*/baselibc/` holds little-endian builds) | C |
| `arcpart/` | Keyboard-driven Rust (`no_std`) partition viewer, planner, and Mac-preserving layout tool for Mac99 ARC | Rust; see [arcpart/README.md](arcpart/README.md) |
| `halunin/` | Mac99/Uni-North Windows NT 4.0 HAL (`halunin.dll`) | C, LLVM |
| `crates/` | Rust NT 4.0 kernel driver workspace (`nt4-ddk-sys`, `nt4-drv`, `atapimio`, `smb2fs`, `wgdrv`, `hello-drv`) | Rust (`+nt-ppc`) |
| `macusbdrv/` | Mac99 OHCI USB driver (`macusb.sys`): hubs, HID keyboard/mouse, hot-plug mass storage, setup ramdisk | C, LLVM |
| `r128drv/`, `r128disp/` | ATI Rage 128 / Pro / Mobility NT 4.0 video miniport (`r128mp.sys`) and 2D GDI display driver (`r128disp.dll`) | C, LLVM |
| `macsnddrv/` | Apple AWACS/Screamer DAVBus kernel audio driver (`macsnd.sys`) and WinMM wave/mixer DLL (`macsnd.dll`) | C, LLVM |
| `gmacdrv/` | Apple GMAC (SunGEM) Ethernet NDIS 4 miniport (`gmacdrv.sys`) | C, LLVM |
| `macpanel/` | Native NT 4.0 "Macintosh Properties" Control Panel applet (`macintosh.cpl`), `macinfo.sys`, and USB installer packager | Rust + C; see [macpanel/README.md](macpanel/README.md) |
| `smb2/` | Native Rust SMB 2.0.2 - 3.1.1 user-mode client, GUI/tray manager, and CLI (`smb2mount.exe`) for `smb2fs.sys` | Rust (`+nt-ppc`); see [smb2/README.md](smb2/README.md) |
| `wireguard/` | Native Rust WireGuard user-mode helper (`wghelper.exe`) and protocol crate (`wg-proto`) wrapping `firezone/sanstun` for `wgdrv.sys` | Rust (`+nt-ppc`); see [wireguard/README.md](wireguard/README.md) |
| `wx86cpu/` | Shared x86 interpreter, PowerPC JIT and offline `wx86-aot` compiler for NT 4.0 Wx86 (`wx86cpu.dll`) and XP SP1 (`wowppc.dll`) | Rust (`+nt-ppc`); see [wx86cpu/README.md](wx86cpu/README.md) |
| `nt4/` | NT 4.0 PowerPC SDK/DDK/HAL/CRT headers, import libraries, and experimental Rust `std` support | See [nt4/README.md](nt4/README.md) and [nt4/rust-std/README.md](nt4/rust-std/README.md) |
| `boot_files/`, `boot_files_unin/` | HFS boot volume templates (`boot.img`, `System`) for Gossamer and Mac99 | Assets |
| `inc/` | Shared C headers used across firmware and NT drivers | C |

## Firmware and driver features

### ARC firmware

- **Cuda and PMU:** ADB keyboard input and system control.
- **Video framebuffer:** Flat 32bpp framebuffer configured by the stage 1 loader on ATI and Nvidia hardware (some Nvidia GPUs do not work).
- **Internal IDE:** Mac I/O IDE and ATA-6 (Intrepid, U2) controllers forked from OpenBIOS. Supports LBA48 past 128 GiB up to 4,294,967,295 sectors (just under 2 TiB at 512 bytes/sector). The NT boot partition still has an 8030 MiB CHS limit. PCI IDE controllers are not supported.
- **SCSI (pre-Mac99):** MESH SCSI controller on Gossamer systems.
- **USB OHCI (Mac99):** Keyboard and USB mass storage support in `arcunin` (broken and disabled on pre-Mac99 systems).
- **Mac99 firmware additions:** Standard PE image loading (for `arcpart.exe`), off-target partition metadata backup and verification, and a `Start Windows NT Setup` menu entry that locates `\ppc\setupldr` or `\xp\osloader.exe` on USB or optical media.

### Windows NT 4.0 drivers in this repository

- **`halunin.dll` (`halunin/`):** Mac99/Uni-North HAL with boot framebuffer, MPIC interrupt controller, all three Uni-North PCI buses (AGP in PCI mode), PMU/ADB, serial kernel debugging, disk-backed ARC environment variables, and bugcheck diagnostics.
- **`atapimio.sys` (`crates/atapimio/`):** Open-source Rust Mac-IO IDE / ATA-6 SCSI miniport driver with DBDMA and LBA48 support.
- **`macusb.sys` (`macusbdrv/`):** OHCI USB stack supporting multiple controllers, USB hubs, HID keyboards and mice, hot-plug and media-swap USB mass storage, USB topology reporting for `macpanel`, and the text-mode setup ramdisk. If a device fails to enumerate, the driver resets its port and makes up to four attempts on both root and external hubs. This lets a keyboard and mouse receiver recover from a transient boot failure without a replug.
- **`r128mp.sys` and `r128disp.dll` (`r128drv/`, `r128disp/`):** ATI Rage 128, Rage 128 Pro, and Rage 128 Mobility M3/M4 miniport and display driver with 2D hardware acceleration, hardware cursor, mode switching, and DAC gamma ramp control.
- **`macsnd.sys` and `macsnd.dll` (`macsnddrv/`):** Apple KeyLargo/Heathrow DAVBus audio driver for AWACS/Screamer codecs, exposing WinMM wave playback, master/wave mixer controls, and speaker/headphone jack routing.
- **`gmacdrv.sys` (`gmacdrv/`):** Apple GMAC (SunGEM) Ethernet NDIS 4 miniport driver.
- **`macinfo.sys` and `macintosh.cpl` (`macpanel/`):** Native NT 4.0 Control Panel applet and companion driver showing CPU/cache/thermal/fan readings, Rage 128 gamma, MacSnd volume/routing, ARC default boot selection, Open Firmware `/options` NVRAM values, live USB device tree, and hardware checks.
- **`smb2fs.sys` and `smb2mount.exe` (`crates/smb2fs/`, `smb2/`):** Native Rust SMB 2.0.2 - 3.1.1 network drive client and kernel filesystem bridge supporting direct TCP/445, NTLMv2 and guest auth, and HMAC-SHA256 / AES-128-CMAC signing.
- **`wgdrv.sys` and `wghelper.exe` (`crates/wgdrv/`, `wireguard/`):** Native Rust WireGuard NDIS 4.0 virtual Ethernet miniport and user-mode CLI helper using `firezone/sanstun` (`rust-crypto`).

> [!NOTE]
> Gossamer HAL (`halgoss`), the Open Firmware flat framebuffer miniport (`offrmbuf`), and the legacy ADB HID/ramdisk driver are not rebuilt from this tree and continue to come from the release/ramdisk images when needed on Gossamer or as Setup fallbacks.

## Installing Windows NT

### Partitioning

- **Mac99 (recommended): `arcpart` Partition Editor.** Boot the Mac99 USB stick from Open Firmware (for example `probe-usb multi-boot` or booting `BootX` from the USB device) and open `Run firmware setup` -> `Partition editor`. `arcpart` can either keep existing `Apple_HFS`/`Apple_HFSX` volumes while allocating NT space ahead of them, or plan a full replacement with optional Mac OS 9, Mac OS X, Linux, and OpenBSD/macppc partitions. ARC writes an off-target metadata backup to the USB stick and verifies written sectors before reboot. See [arcpart/README.md](arcpart/README.md) for the full workflow and safety checks.
- **Legacy firmware repartitioner (Gossamer and Mac99):** Under `Run firmware setup` -> `Repartition disk for NT installation`, choose an NT partition size up to 8030 MiB (16383x16x63 CHS minus 32 MiB ARC System and 1 MiB boot/metadata overhead) and optionally add Mac partitions, then choose `Finish partitioning and install` and reboot.
  - NT partitions over 2 GiB are formatted as NTFS by ARC. In upstream releases prior to 2024-11-11, this NTFS version is incompatible with NT 3.51; keep the NT partition at 2 GiB or smaller for NT 3.51.

### Installing on Mac99 (USB or CD)

1. **Automated Mac99 USB installer (NT 4.0):** You can package a Mac99 USB installer image with `macpanel/installer.py --mac99 framebuffer` or `--mac99 rage128` to pre-configure `halunin`, `macusb`, `atapimio`, `macsnd`, `gmacdrv`, `macpanel`, and the selected display stack so text-mode Setup does not require manual OEM disk prompts. See [macpanel/README.md](macpanel/README.md#fresh-installs-with-the-mac99-driver-set) for prerequisites and exact commands.
2. **Starting Setup from USB:** With an installer partition on the USB stick, choose `Start Windows NT Setup` in the ARC menu (ARC launches the first `\ppc\setupldr` it finds on hard disk partitions, then optical drives), or pick a specific partition via `Run a program` (for example `hd01p1:\ppc\setupldr`). Keep the USB stick connected throughout Setup.
3. **Starting Setup from CD:** Use `Run firmware setup` to eject the firmware disc, insert the NT 4.0 PowerPC CD, and choose `Start Windows NT Setup` or `Run a program` with `cd:\ppc\setupldr` (or `cd01:`, `cd02:` when multiple optical drives are present).

### Manual and Gossamer CD installation

For Gossamer systems (burn `nt_arcfw_grackle_ow.iso` for Old World or `nt_arcfw_grackle.iso` for New World) or manual OEM-disk installs:

1. On Gossamer, confirm ARC shows `drivers.img ramdisk loaded` (otherwise run `Run firmware setup` -> `Load driver ramdisk`).
2. Swap to the NT CD and run `cd:\ppc\setupldr` from `Run a program`. If ARC reports `The file or device does not exist`, retry from `Run a program`.
3. When prompted for computer type, choose `Other`, press `Enter` for the hardware support disk, and pick your system to load `halgoss` (Gossamer) or `halunin` (Mac99).
4. When prompted for mass storage drivers, press `S`, select `Other`, and add `Mac I/O IDE Controller`. Repeat to add `PowerMac General HID & Storage` (or `MacUsb` on Mac99 USB ramdisks), then press `Enter` to continue.
5. When prompted for the video adapter, choose `Other`, press `Enter`, and select `Open Firmware Frame Buffer` (NT 4.0) or `Open Firmware Frame Buffer (NT 3.x)` (NT 3.51). On Mac99 with a Rage 128, you can install `r128mp.sys` + `r128disp.dll` after Setup or use the `--mac99 rage128` installer profile.
6. In text-mode Setup under detected hardware, set `Keyboard` to `XT, AT or Enhanced Keyboard (83-104 keys)` and `Pointing Device` to `No Mouse or Other Pointing Device` unless your driver image handles input detection automatically.
7. Select `C:` from the partition list. Partitions of 2 GiB or smaller must be formatted in Setup. Partitions larger than 2 GiB (pre-formatted as NTFS by ARC) trigger a disk examination error and reboot on the first pass; boot back into ARC and re-run Setup to proceed past examination.
8. Complete text-mode and graphical Setup as normal.

### Dual-booting Mac OS 8/9 and Mac OS X

- Additional Mac partitions created by ARC are unformatted HFS entries. Format the volumes (not the whole disk) in Mac OS X 10.1+ Disk Utility, or boot Mac OS 9 (releases after 2024-11-11) and let it offer to initialize each unformatted volume.
- The Mac OS X installer and Mac OS 8/9 booters reject disks with a valid MBR. Use `Run firmware setup` -> `Reboot to OSX install or OS8/OS9` in ARC to hide the MBR before booting those environments. Booting back into ARC restores the MBR automatically.
- Releases after 2024-11-11 patch the on-disk Mac OS 8/9 driver partitions so ordinary OS 8/9 boots do not require hiding the MBR, unless another tool overwrites those driver partitions. Formatting HFS partitions inside Mac OS X 10.2/10.3 still requires hiding the MBR first.

## Building

Each C component declares its targets in a local `build.toml` manifest (`nt-sys`, `nt-dll`, `arc-lib`, or `arc-elf`). The top-level [build.py](build.py) discovers all `*/build.toml` manifests (using Python's `tomllib` and `ninja_syntax`), generates `build.ninja` and `compile_commands.json` at the repo root, and runs `ninja` (which automatically regenerates `build.ninja` when any `build.toml` changes):

```sh
python3 build.py          # configure build.ninja + build all C drivers, HAL, and ARC firmware
ninja                     # fast incremental rebuild after edits
python3 build.py --clean  # wipe outputs and rebuild from scratch
```

### Building ARC firmware

Requires `devkitPPC` (set `DEVKITPPC`, defaulting to `/opt/devkitpro/devkitPPC`) and a little-endian `powerpcle` `libgcc.a` placed in `arcunin/gccle/libgcc.a` (for Mac99) and/or `arcgrackle/gccle/libgcc.a` (for Gossamer). One source for `libgcc.a` is Void Linux's `cross-powerpcle-linux-gnu` package (`usr/lib/gcc/powerpcle-linux-gnu/<ver>/libgcc.a`).

```sh
python3 build.py arcloader_unin arcunin   # Mac99
python3 build.py arcloader_grackle arcgrackle   # Gossamer/Grackle
python3 build.py arc                      # all ARC targets
```

Size limits for the 256 KB HFS `boot.img` volume: `stage1.elf` must not exceed 16 KB (enforced during the `arcloader_unin` link step) and `stage2.elf` must not exceed 224 KB. Replace `stage1.elf` and `stage2.elf` in the boot image (making sure the `System` folder is blessed and `BootX` has type `tbxi` when creating hybrid HFS+ISO media).

For Old World Gossamer images, see [arcloaderold_grackle/readme.md](arcloaderold_grackle/readme.md) and [OldWorldIsoBuilder/readme.md](OldWorldIsoBuilder/readme.md).

### C drivers and HAL (NT 4.0)

All C drivers and `halunin` cross-compile on Linux using Clang, `llvm-rc`, and `lld-link` targeting `powerpcle-pc-windows-msvc` against the bundled headers and import libraries in [nt4/](nt4/README.md). `build.py` defaults `LLVM_BIN` to `/opt/llvm-ppc-nt/bin`:

```sh
python3 build.py drivers                                    # all NT4 C drivers + HAL
python3 build.py halunin macusb r128mp r128disp macsnd gmacdrv
```

Override `LLVM_BIN=/path/to/llvm/bin` if your NT PowerPC LLVM toolchain lives elsewhere. Pass `-D HAL_DIAG` or `-D USB_DIAG` to enable diagnostic builds.

### Rust kernel drivers (NT 4.0)

Requires the custom `+nt-ppc` Rust toolchain targeting `powerpcle-pc-windows-msvc` and `lld-link` from `LLVM_BIN`:

```sh
cd crates
cargo +nt-ppc build --release
```

This builds `atapimio.sys`, `smb2fs.sys`, and `hello-drv` under `crates/target/powerpcle-pc-windows-msvc/release/`. `crates/.cargo/config.toml` keeps the default 4096-byte PE section alignment required by NT 4.0's `MiCreateImageFileMap` (passing `/ALIGN:0x20` causes `StartService` to fail with `0xC000007B` on drivers with a BSS section).

### Tools, utilities, and Rust std

- **OFScript** compiles scripts for the Open Firmware prompt or a New World Mac boot volume. Run `cargo run --manifest-path ofscript/Cargo.toml -- ofscript/examples/machine.ofs` to print the Forth, or `ofscript/bootmenu/build_usb.sh` to build the graphical Open Firmware boot menu and USB installer stick. The PowerXP NetFlash installer configures Open Firmware after checking the installed recovery volume. The SSD uses the same menu at `hd:4,\xp-menu` with a five-second XP default and an Ethernet recovery option. The menu selects the display console before starting Linux recovery to avoid a white screen after graphical auto-boot. Its dedicated `xp.elf` launcher starts `\xp\osloader.exe` on `hd00p1:` directly. The standard `stage1.elf` path still opens ARC. See [ofscript/README.md](ofscript/README.md) and [ofscript/bootmenu/README.md](ofscript/bootmenu/README.md).
- **Arcpart (`arcpart/`):** `cargo nextest run` for Linux host/unit tests, `cargo +nt-ppc build -p arcpart --target powerpcle-pc-windows-msvc --release` for `arcpart.exe`, and `arcpart/tools/boot_usb.py` to build a Mac99 boot stick. See [arcpart/README.md](arcpart/README.md).
- **Macintosh Properties (`macpanel/`):** `make -C macpanel` builds `macintosh.cpl` and `macinfo.sys`; `make -C macpanel kit` packages `macpanel/build/Macintosh-NT4-PPC.zip`. See [macpanel/README.md](macpanel/README.md).
- **SMB 2/3 client (`smb2/`):** `make -C smb2/smb2mount dist` builds `smb2mount.exe` and `smb2fs.sys` into `smb2/dist/`. Run `cd smb2 && cargo nextest run` for unit and Samba integration tests on Linux. See [smb2/README.md](smb2/README.md).
- **WireGuard (`wireguard/`):** `make -C wireguard/wghelper dist` builds `wghelper.exe`, `wgdrv.sys`, and `OEMSETUP.INF` into `wireguard/dist/`. Run `cd wireguard && cargo nextest run` for unit and loopback UDP handshake tests on Linux. See [wireguard/README.md](wireguard/README.md).
- **Wx86 CPU emulator (`wx86cpu/`)** — `make -C wx86cpu` builds the clean-room Rust `wx86cpu.dll` for NT 4.0 PowerPC Wx86. `cargo build --manifest-path wx86cpu/Cargo.toml --release --bin wx86-aot` builds the offline AOT compiler. Rebuild older sidecars to preserve MSVC stack probes. See the [build and test instructions](wx86cpu/README.md) and [BYOND 334 setup](wx86cpu/README.md#byond-334) for the separate offline timer fix and the QEMU gameplay test.
- **Live PowerXP testing.** From the separate `nt5-kernel-build` checkout, run `qemu_boot/live.py start out/xp_disk_ntfs.img --cpu 7400 --ati` with a built disk. Use `qemu_boot/live.py shot` to inspect the running VM, `key meta_l-r` to open Run, and `quit` to discard the session. Its README covers paused USB boots and serial waits.
- **PowerXP storage.** The separate `nt5-kernel-build` harness builds native XP PowerPC NTFS and Mount Manager drivers. Pass `--ntfs` to its `qemu_boot/build_disk.py --profile gui` or `qemu_boot/build_usb.py` for NTFS Windows with a FAT16 ARC loader. The split USB image boots directly. [NetFlash](ofscript/bootmenu/README.md#powerxp-netflash-ssd) accepts the split image with `--ntfs`. A physical iMac G3 booted XP from the SSD after the layout switch and reported NTFS on `C:`. QEMU Mac99 verified persistence across two boots on IDE and USB.
- **WOWPPC for Windows XP SP1.** `make -C wx86cpu wowppc.dll` builds the x86 runtime for PowerXP. Use [`wx86-aot --wowppc`](wx86cpu/README.md#powerxp-ahead-of-time-translation) to precompile x86 applications or SysWOW32 DLLs. The live JIT and v8 block sidecars support [x87 arithmetic, integer comparisons of binary32 values and fused conversions](wx86cpu/README.md#x87-on-powerxp), [kernel-assisted CMPXCHG8B](wx86cpu/README.md#kernel-assisted-cmpxchg8b-on-powerxp), [direct pass-through syscalls, native system DLL exports, and native PowerPC heap calls](wx86cpu/README.md#fast-syscalls-and-system-dll-exports-on-powerxp) (native heap calls require an updated PowerXP `ntdll.dll` and fall back automatically on older builds), and [linked-list searches](wx86cpu/README.md#shared-powerpc-emitter) on G3 and G4. Update `wowppc.dll` alone for [OLE compound file support](wx86cpu/README.md#xp-image-and-data-section-mappings), the XP SP1 CRT `realloc` fixes and [shared dispatch changes](wx86cpu/README.md#block-dispatch-on-powerxp). The runtime loads v4 through v8 blocks. Install the updated runtime before using v8 sidecars. Recompile XP sidecars for the new x87 optimizations and fault recovery. The runtime links these blocks directly to JIT code on G3 and G4 without AltiVec. Updating the runtime alone also enables [guest heap reuse](wx86cpu/README.md#xp-guest-heap-reuse) for allocation-heavy x86 programs such as Dream Daemon. [Dream Seeker on XP](wx86cpu/README.md#dream-seeker-on-xp) needs the updated native PowerXP `user32.dll` to open local worlds. The [BYOND 506.1251 USB build](wx86cpu/README.md#byond-5061251-on-powerxp) includes the translated tools and a playable desktop demo. Rebuild or remove older `fmodex.dll.aot.dll` files before [opening tgstation](wx86cpu/README.md#compiling-tgstation). See the [BYOND 334 measurements](wx86cpu/README.md#powerxp-performance) and use the [matching XP SP1 x86 DLLs and native builds](wx86cpu/README.md#wowppc-for-windows-xp-sp1) when assembling the image. Use the [G4 sampling profiler](wx86cpu/README.md#profiling-wowppc-on-a-g4) to locate hot x86 blocks and native runtime functions on PowerXP. The optional [G4 performance counters](wx86cpu/README.md#polling-the-g4-performance-monitor) measure CPU-wide user-mode activity on MPC7400 and MPC7410.
- **Experimental Rust `std` (`nt4/rust-std/`):** `make -C nt4/rust-std check` builds and checks the user-mode console, threading, IPv4 networking, and SEH unwind probes. See [nt4/rust-std/README.md](nt4/rust-std/README.md).

## Known issues

### Mac99

- `macsnd` only supports AWACS/Screamer codecs; newer Mac99 audio codecs (DACA, Tumbler, Snapper) are not implemented.
- Accelerated display support is limited to ATI Rage 128 / Rage 128 Pro / Mobility; other GPUs use the unaccelerated Open Firmware framebuffer driver.
- AGP on Uni-North is used in PCI mode only.
- `smb2mount` supports standard and signed SMB 2.0.2 - 3.1.1 shares (including TrueNAS default `smb encrypt = default`), but shares requiring mandatory SMB3 transport encryption are not yet supported.
- Physical hardware verification has centered on the Power Macintosh G4 Sawtooth; other Mac99 models and physical `arcpart` write/recovery flows on spare drives may still uncover machine-specific issues.

### Gossamer / Grackle

- USB OHCI in ARC firmware is non-functional and disabled on pre-Mac99 systems.
- The NT driver set for Gossamer remains minimal compared to the Mac99 stack in this fork.
- On some laptops (such as Lombard), powering off after a bugcheck requires a PMU reset or removing the battery and AC power.
- Occasional PMU hard shutdowns on NT boot have been observed upstream and require a PMU reset to recover.
- On Old World systems, hold `Esc` at boot to skip ARC firmware devices if you need to boot another OS.

## License and acknowledgements

This project is licensed under the GNU General Public License v2.0 (see [COPYING](COPYING)). The Microsoft NT 4.0 DDK import libraries under `nt4/lib/` retain their original kit terms; see [nt4/README.md](nt4/README.md).

- Upstream project: [Wack0/maciNTosh](https://github.com/Wack0/maciNTosh) and [Wack0/entii-for-workcubes](https://github.com/Wack0/entii-for-workcubes)
- Freestanding libc: [baselibc](https://github.com/PetteriAimonen/Baselibc)
- ELF loader and Makefiles adapted from [The Homebrew Channel](https://github.com/fail0verflow/hbc)
- Low-level PowerPC routines, ARC framebuffer console, and font adapted from [libogc](https://github.com/devkitPro/libogc)
- ARC IDE and USB OHCI drivers adapted from [OpenBIOS](https://github.com/openbios/openbios) (USB originally from [coreboot](https://github.com/coreboot/coreboot))
- ARC ISO-9660 filesystem: [lib9660](https://github.com/erincandescent/lib9660) with modifications
- ARC FAT filesystem: [Petit FatFs](http://elm-chan.org/fsw/ff/00index_p.html) with modifications
