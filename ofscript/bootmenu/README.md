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

## PowerXP NetFlash SSD

The PowerXP harness builds this script as `hd:4,\xp-menu` on the recovery volume. This path selects a two-entry menu with a five-second countdown to Windows XP. Press **1** for XP, **2** for Ethernet Recovery or **O** for Open Firmware. The regular USB scanner and installer stay disabled in this mode. When launching Ethernet Recovery from graphics, the menu closes its drawing handle and selects `screen` as the firmware console. This prevents a blank white screen while Linux runs in the background. Serial boot keeps its existing console.

Use the PowerXP harness's `netflash/build.sh` and its recovery USB stick for this layout. The generic boot menu installer below targets a separate partition. The NetFlash menu lives alongside the recovery loader, so replacing XP leaves the menu intact.

To update Ethernet Recovery, run `python3 netflash/serve.py HOST_IP --update-recovery` in the PowerXP harness and choose **2** on the SSD menu. The client runs from RAM, saves a rollback copy there and replaces only the HFS recovery volume. Keep a recovery stick available in case of power loss.

Both FAT16 and NTFS installations keep recovery at `hd:4`. To replace the FAT16 Windows installation on a stock NetFlash SSD with the split NTFS image, back up all XP files and use `--ntfs --switch-layout`. Later XP updates use `--ntfs` alone. The loader on MBR partition 1 detects the marker and starts Windows on NTFS partition 2.

NetFlash sets `boot-device` and `auto-boot?` after verifying a USB-based recovery installation or update. SSD self-updates and XP-only flashes leave them alone. If automatic configuration fails, test `boot hd:4,\xp-menu` in Open Firmware, then press **O**. Record the old value with `printenv boot-device` before setting the startup path.

```forth
setenv boot-device hd:4,\xp-menu
setenv auto-boot? true
reset-all
```

The XP option launches the Mac99 stage 1 named `xp.elf` on partition 4. This filename tells stage 2 to try the first disk's first MBR partition for the XP loader once, then fall back to the ARC menu if it returns. Use `boot hd:2,\System\BootX` for the original ARC path or `boot hd:4,\flash` for direct recovery. To bypass the menu permanently, restore the previous `boot-device` value.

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
