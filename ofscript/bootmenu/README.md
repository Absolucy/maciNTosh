# Graphical Open Firmware Boot Menu

A graphical boot menu and built-in USB-to-drive installer written in OFScript (`bootmenu.ofs`) for New World PowerPC Macs (slot-loading iMac G3, PowerMac G4, etc.).

## Features

- Automatically scans the internal drive (`hd:0`) Apple Partition Map for Mac OS 9 / Mac OS X (`\\:tbxi`) and Windows NT (`\stage1.elf`), showing real partition names.
- Scans USB sticks across `usb0`, `usb1`, `usb2` (`disk@1`, `disk@2`) and `ud` for both Windows NT ARC sticks (`\stage1.elf`) and standard CHRP/Mac/Linux sticks (`\\:tbxi`).
- Press **R** at any time to run `probe-usb` and rescan for newly plugged-in USB sticks.
- Detects bootable CD/DVD media (`cd`).
- Built-in **Install Boot Menu to Internal Drive** screen when booted from the USB stick: creates an 800 KiB `Apple_Bootstrap` (`BootMenu`) partition in `Apple_Free` space (or updates an existing `BootMenu` partition in place) without touching any Mac OS or Windows NT partitions, then sets NVRAM `boot-device` automatically.
- 5-second auto-boot countdown (cancelled by any key) when running from the internal drive.
- Falls back to a text menu automatically on serial consoles.

## Controls

| Key | Action |
| --- | --- |
| Up / Down, `j`/`k`, `w`/`s` | Move selection |
| `1`-`9` | Boot numbered entry immediately |
| `Enter` / `Space` | Boot selected entry |
| `R` | Rescan USB buses (`probe-usb`) |
| `I` | Open internal-drive installer (when booted from USB) |
| `O` / `Esc` | Exit cleanly to the Open Firmware prompt (`0 >`) |
| `B` | Reboot (`reset-all`) |
| `X` | Shut down (`shut-down`) |

## Build the USB Installer Stick

Requires `parted`, `hfsutils` (`hformat`, `hmkdir`, `hcopy`, `hattrib`, `humount`), and the host Rust toolchain.

```sh
ofscript/bootmenu/build_usb.sh
```

This writes three files under `ofscript/target/bootmenu/`:

- `bootmenu.chrp` - compiled CHRP boot script (~51 KiB, within Apple OF's 64 KiB `<BOOT-SCRIPT>` limit).
- `bootmenu.img` - 800 KiB plain HFS partition image installed onto the internal drive.
- `bootmenu-usb.img` - 3 MiB bootable APM + HFS USB stick image containing both the boot menu and `bootmenu.img`.

Write `bootmenu-usb.img` to a USB flash drive (verify `/dev/sdX` with `lsblk` first):

```sh
sudo dd if=ofscript/target/bootmenu/bootmenu-usb.img of=/dev/sdX bs=4M status=progress conv=fsync
```

## Install onto a G3 or G4 Main Drive

1. Plug the USB stick directly into a built-in USB port on the Mac (not a keyboard hub).
2. Hold **Cmd + Option + O + F** at power-on to enter Open Firmware once.
3. Boot the USB stick:
   ```forth
   boot usb0/disk@1:2,\\:tbxi
   ```
   (Use `usb1/disk@1:2,\\:tbxi` or `ud:2,\\:tbxi` if the stick is on the other USB bus.)
4. In the graphical boot menu, select **Install Boot Menu to Internal Drive** (or press **I**).
5. Review the target partition (`hd:<N>`) and press **Y** to install. The installer writes the 800 KiB `BootMenu` partition, sets NVRAM `boot-device` to `hd:<N>,\\:tbxi`, and verifies it.
6. Unplug the USB stick and press **Enter** to reboot.

Your Mac will now boot straight into the graphical boot menu on every power-on. To update the boot menu later, boot a newer USB stick and run **Install Boot Menu to Internal Drive** again - it detects and updates the existing `BootMenu` partition in place.
