# Macintosh Properties for Windows NT 4.0 PowerPC

This is a test build for the Mac99 port. The native Control Panel applet
opens even when the optional drivers are absent. It uses NT 4.0 common
controls, MS Sans Serif and three original 16-color Macintosh icons.

## Installation

1. Keep a working boot disk and copies of the old drivers. Start with a
   spare Mac99 boot volume. Replace stage1.elf and stage2.elf together
   with the files in firmware. On a fixed-size boot.img, use the project's
   normal boot image update procedure. Do not copy the ELFs over raw sectors.
2. In Windows NT, sign in as an administrator. Copy macintosh.cpl into
   %SystemRoot%\System32 and macinfo.sys into %SystemRoot%\System32\drivers.
   Import macinfo.reg with REGEDIT. This adds the MacInfo system driver.
3. The drivers folder contains updates for existing installations only.
   macusb.sys adds the USB tree and macsnd.sys adds output routing. Both
   go in System32\drivers. The updated r128disp.dll goes in System32
   alongside the installed Rage 128 driver stack. Keep the matching
   r128mp.sys miniport. Replace active files from an offline installation.
   Leave unrelated display and input drivers alone.
4. Restart Windows. Open Control Panel and double-click Macintosh, or run
   control.exe macintosh.cpl. Choose Tests and click Run tests.

To remove the applet, close Control Panel and remove macintosh.cpl.
Disable MacInfo in Control Panel under Devices, restart, then remove
macinfo.sys and the MacInfo service key installed by macinfo.reg.
Restore saved peripheral drivers and firmware as a set if needed.

## Controls

* General shows the first CPU's firmware clock and L1 caches, the current
  processor version register and available L2 information. The firmware
  clock is a nominal frequency. The panel checks cooling every five seconds
  while General is visible. Temperature is an approximate reading on an
  idle 750, 7400 or 7410 thermal assist unit. Fan RPM requires an ADT7460
  or ADT7467 directly on Mac-IO Keywest channel zero with standard register
  spacing and an active first tachometer. The driver leaves fan control
  to the hardware. Missing readings are normal on many machines.
* Monitor opens NT Display Properties for resolution, depth and refresh.
  Apply changes the Rage 128 DAC gamma curve in 16- or 32-bit mode. Set
  1.0 for the original ramp. A mode reset also restores the original ramp.
* Sound controls MacSnd master volume, mute and speaker or headphone
  routing. Choose Automatic to restore jack detection. Apply before
  testing. Test sound plays through the current Windows default device.
  Routing changes last until the driver is restarted.
* Startup lists up to five entries recorded by ARC at boot. Apply saves
  the zero-based position as MACDEFAULT using the NT system environment
  privilege and the halunin disk-backed ARC environment. It does not
  reorder the NT loader variables or enable AutoLoad. Recheck this setting
  after adding or reordering boot entries. Selecting the first entry
  restores the usual default. Use the ARC menu to override it at boot.
* Firmware shows five Open Firmware /options values as of startup.
  Editing a value prepares a setenv command. Enter it yourself at the
  Open Firmware prompt to change NVRAM. Apply never programs the flash.
  Record the old value first. An incorrect boot-device can prevent boot.
* USB displays MacUsb's most recent enumeration, including controller,
  hub, port, HID functions, vendor and product IDs and negotiated speed.
  Use Refresh after connecting or disconnecting hardware.
* Tests writes and verifies two patterns in 256 KB of private virtual
  memory, checks the performance counter and queries the device drivers.
  It cannot certify all physical RAM or determine whether a speaker,
  monitor or fan is mechanically working.

## Building from the repository root

    make -C macpanel
    make -C macpanel kit

The applet is a no_std Rust static library linked into macintosh.cpl
with the original dialogs and icons. Use the +nt-ppc Rust toolchain,
the bindgen CLI, libclang and the project's NT4 headers and import
libraries. LLVM still builds macinfo.sys in C and links the PowerPC
applet. Headers and libraries live in ../nt4. Override LLVM_BIN if needed.

The kit target also uses DEVKITPPC, the project's
built firmware libraries, Python 3 and zip. Its output is
macpanel/build/Macintosh-NT4-PPC.zip. Run python3 icons.py inside macpanel
to regenerate the checked-in ICO files.

Run make -C macpanel smoke-ppc with Python pefile, devkitPPC and
qemu-system-ppc-nt to test the relocated PowerPC applet entry points.
This checks process attachment and Control Panel metadata before any
Win32 calls.

For the UI test install the stable Rust x86_64-pc-windows-gnu target
and MinGW-w64. Run make -C macpanel smoke and then run
wine macpanel/build/smoke.exe in a graphical session. This C harness links
the Rust applet with simulated driver calls and exercises the property
pages with devices present and absent.
An extra argument opens the interactive sample. No test fixtures are
linked into the PowerPC applet.

The physical sensors, DAC, audio outputs and NT driver loading still need
testing on a PowerPC Macintosh. Keep a bootable fallback.

## Automatic installation with fresh NT4 PowerPC Setup

Start from a Mac99 installer image with the paired firmware, updated
MacUsb ramdisk and the extracted kit in the FAT16 volume's MACPANEL
directory. With mtools and the Python hivex bindings installed, run

    python3 macpanel/installer.py macpanel.img macpanel-auto.img

The script creates a new image and refuses to overwrite an existing one.
It uses the applet and driver from MACPANEL, so update that directory
before packaging a new build. Setup copies PPC/MACPANEL.CPL to
System32/macintosh.cpl and PPC/MACINFO.SYS to System32/drivers/macinfo.sys.
The installed SYSTEM hive template registers MacInfo for system start.
The temporary Setup hive, ARC recovery area and boot files stay unchanged.
hivex gives new keys XP-style "lh" subkey lists, which NT4 refuses to
load, so the script rewrites them as NT4 "lf" lists and checks each edited
hive with `nt4hive.py` before using it. Run `python3 macpanel/nt4hive.py
HIVE...` to check a hive by hand, or add `--fix` to repair one in place.

This path targets fresh installs. Skip the manual applet copy and registry
import above when using it. Continue selecting the appropriate HAL and
storage drivers in Setup. Audio and display driver installation remains
hardware-specific. Verify MacInfo in Devices and Macintosh in Control Panel
after the first boot. A full NT4 installation test is still pending.

## Fresh installs with the Mac99 driver set

Use these profiles on the Mac99 USB installer for machines with Mac-IO
IDE, OHCI USB, GMAC Ethernet and AWACS/Screamer audio. The two profiles
differ in the installed display service. Start with the same unmodified
input image for each command.

    make -C macpanel kit
    python3 macpanel/installer.py --mac99 framebuffer macpanel.img mac99-fb.img
    python3 macpanel/installer.py --mac99 rage128 macpanel.img mac99-r128.img

In addition to mtools and Python hivex, these builds need hfsutils,
cabextract, the built gmacdrv/gmacdrv.sys and gmacdrv/OEMSETUP.INF.
The source image needs the SOUND and RAGE128 folders from the kit
under MACPANEL. The script reads the existing HAL, USB, IDE and
framebuffer files from its HFS drivers.img. It leaves that ramdisk
available for manual recovery.

Both profiles map Mac99 to halunin, OHCI to MacUsb and FRAME_BUF to
offrmbuf in text-mode Setup. Mac-IO IDE loads through DiskDrivers.Load
because ARC exposes it as a multifunction adapter. The profiles retain
the USB installer's existing source disk number. Boot from the USB stick
with no other USB storage connected. The older ADB input driver stays on
the OEM disk so it does not compete with MacUsb.

Use framebuffer first unless you have a supported Rage 128. The Rage 128
profile still uses the firmware framebuffer in text Setup, then enables
r128mp and r128disp in the installed OS. Both video stacks are copied.
Only one is enabled in the template. This choice does not probe the GPU.

The profiles register MacSnd with WinMM and add the first GMAC adapter
and NDIS binding rules. Network protocol selection and IP configuration
remain part of NT network setup. The profiles assume the listed hardware.
They do not install a codec driver for DACA, Tumbler or Snapper.

After setup, check the display mode, keyboard and mouse, sound playback,
and the GMAC adapter and protocol bindings in Network. Keep a separate
copy of the original installer until the installed system has booted.

In the QEMU Mac99 test, the framebuffer image reached the NT4 license
agreement without an OEM disk prompt. The storage confirmation screen
listed MacUsb alone. The loader had already loaded Mac I/O IDE separately.
USB keyboard input worked. The installed OS, including WinMM, GMAC
protocol binding and accelerated display, still needs a first-boot test.
