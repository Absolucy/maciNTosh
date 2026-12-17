# SMB 2/3 Network Drives for Windows NT 4.0 PowerPC

Native Rust SMB 2.0.2 - 3.1.1 client and filesystem redirector for Windows NT 4.0 PowerPC. Mounted shares appear as normal network drives (`Z:\`, `Y:\`, etc.) in My Computer, Windows Explorer, `cmd.exe`, and Win32 apps.

## Files

- `smb2fs.sys` - NT 4.0 PowerPC kernel filesystem bridge driver
- `smb2mount.exe` - User-mode SMB 2/3 client, tray app, GUI manager, and driver installer

## Setup on Windows NT 4.0 PowerPC

1. Copy `smb2mount.exe` and `smb2fs.sys` into the same folder on NT 4.0 (for example `C:\Tools\Smb2\`).
2. Log in as Administrator and run `smb2mount.exe` (or run `smb2mount install` from a command prompt).
3. Click **Install Driver**. This copies `smb2fs.sys` into `%SystemRoot%\System32\drivers\` and registers/starts the `Smb2Fs` kernel driver service (`AUTO_START`).
4. Click **Add...**, enter your drive letter, server IP/hostname, share name, username, and password (leave username blank for guest access), and click **OK**.
5. Click **Connect**. Your drive immediately appears in My Computer / Explorer.
6. Check **Start with Windows (tray)** if you want saved shares with **Reconnect automatically** enabled to mount on logon.

## Command-line usage

- `smb2mount install` - Install and start `smb2fs.sys`
- `smb2mount uninstall` - Stop and remove the `Smb2Fs` driver service
- `smb2mount --tray` - Start minimized in the system tray and auto-connect saved shares
- `smb2mount connect Z: \\192.168.1.50\media -u lucy -p secret --save` - Connect a share directly

## Settings storage

Saved shares live under `HKCU\Software\maciNTosh\Smb2Mount\Shares\<DriveLetter>`.
Autostart lives under `HKCU\Software\Microsoft\Windows\CurrentVersion\Run\Smb2Mount`.

## Supported protocol features

- Direct TCP on port 445 (no NetBIOS or SMB1 required)
- SMB 2.0.2, 2.1, 3.0, 3.0.2, and 3.1.1 (including SHA-512 preauth integrity)
- NTLMv2 authentication with MIC, plus guest/anonymous sessions
- Message signing (HMAC-SHA256 for SMB 2.x, AES-128-CMAC for SMB 3.x)
- Compatible with TrueNAS default transport encryption (`smb encrypt = default`); shares with mandatory SMB3 transport encryption are not yet supported.

## Building

```sh
make -C smb2/smb2mount dist
```

Outputs `smb2mount.exe`, `smb2fs.sys`, and `README.md` into `smb2/dist/`.

Note on NT 4.0 driver alignment: keep default 4096-byte section alignment (do not pass `/ALIGN:0x20`). When `SectionAlignment < 4096`, NT 4.0's `MiCreateImageFileMap` rejects any driver with a zero-initialized `.data` (BSS) section with `0xC000007B` (`STATUS_INVALID_IMAGE_FORMAT`) on `StartService`.

## Testing on Linux

```sh
cd smb2 && cargo nextest run
```

Runs unit tests plus live integration tests against a local unprivileged Samba (`smbd`) server across SMB 2.1, 3.0.2, 3.1.1, and guest shares.
