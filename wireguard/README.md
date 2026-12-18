# WireGuard for Windows NT 4.0 PowerPC

Native Rust WireGuard virtual network adapter (`wgdrv.sys`) and user-mode helper (`wghelper.exe`) for Windows NT 4.0 PowerPC.

Protocol and cryptography are handled by [`firezone/sanstun`](https://github.com/firezone/sanstun) with the pure-Rust `rust-crypto` backend (no hand-rolled crypto and no C crypto library dependencies).

## Files

- `wgdrv.sys` - NT 4.0 PowerPC NDIS 4.0 virtual Ethernet (`802.3`) miniport driver
- `OEMSETUP.INF` - Network Control Panel installer definition for `WgDrv`
- `wghelper.exe` - User-mode WireGuard helper CLI (`genkey`, `pubkey`, `up`)

## Setup on Windows NT 4.0 PowerPC

1. Copy `wgdrv.sys`, `OEMSETUP.INF`, and `wghelper.exe` into a folder on NT 4.0 (for example `C:\Tools\WireGuard\`).
2. Open **Control Panel -> Network -> Adapters -> Add... -> Have Disk...** and point it at `C:\Tools\WireGuard\`.
3. Select **maciNTosh WireGuard Virtual Adapter** and complete installation.
4. Bind **TCP/IP Protocol** to the adapter and assign the static IPv4 address and subnet mask matching `[Interface] Address` in your `.conf` file. Reboot when prompted.
5. Generate keys if you do not have them yet:
   ```text
   wghelper genkey
   wghelper pubkey <your-private-key>
   ```
6. Put your peer configuration in a standard IPv4 WireGuard `.conf` file (for example `C:\Tools\WireGuard\wg0.conf`).
7. Run:
   ```text
   wghelper up C:\Tools\WireGuard\wg0.conf
   ```

## Limitations

- IPv4 only (`Address`, `Endpoint`, `AllowedIPs`, and `DNS` fields; NT 4.0 has no IPv6 stack). Domain names in `Endpoint` are resolved once at startup via Winsock `gethostbyname`.
- `wghelper up` updates `WgDrv*\Parameters\Tcpip` from `[Interface] Address` automatically (NT 4.0 requires one reboot after changing the adapter's static IP) and adds/removes `[Peer] AllowedIPs` routes via `route.exe` (skipping `0.0.0.0/0`).
- `wghelper.exe` runs as a console process; a tray GUI is not included yet.
- Runtime verification of `wgdrv.sys` + `wghelper.exe` with a live peer is still in progress.

## Building

```sh
make -C wireguard/wghelper dist
```

Outputs `wghelper.exe`, `wgdrv.sys`, `OEMSETUP.INF`, and `README.md` into `wireguard/dist/`.

Note on NT 4.0 driver alignment: keep default 4096-byte section alignment (do not pass `/ALIGN:0x20`). When `SectionAlignment < 4096`, NT 4.0's `MiCreateImageFileMap` rejects drivers with zero-initialized `.data` (BSS) sections with `0xC000007B`.

## Testing on Linux

```sh
cd wireguard && cargo nextest run
```

Runs host unit tests for `.conf` parsing, synthetic ARP handling, and a live loopback UDP WireGuard Noise_IKpsk2 handshake with encrypted IPv4 framing and `AllowedIPs` source filtering.
