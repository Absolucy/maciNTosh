// SPDX-License-Identifier: GPL-2.0-only
//! Wire contract between `wgdrv.sys` (NT 4.0 NDIS 4 virtual Ethernet miniport)
//! and `wghelper.exe` (user-mode WireGuard helper). All structs are
//! `#[repr(C)]` little-endian POD.
#![no_std]

pub const FILE_DEVICE_WIREGUARD: u32 = 0x0000_8251;

const METHOD_BUFFERED: u32 = 0;
const FILE_ANY_ACCESS: u32 = 0;

#[inline]
#[must_use]
pub const fn ctl_code(device_type: u32, function: u32) -> u32 {
	(device_type << 16) | (FILE_ANY_ACCESS << 14) | (function << 2) | METHOD_BUFFERED
}

/// Reads the next Ethernet frame queued by `MiniportSend`.
/// Output buffer must be at least [`MAX_FRAME_SIZE`] bytes.
/// Returns 0 bytes if no frame is currently queued.
pub const IOCTL_WG_READ_FRAME: u32 = ctl_code(FILE_DEVICE_WIREGUARD, 0x800);

/// Injects an Ethernet frame into `TCPIP.SYS` via `NdisMEthIndicateReceive`.
/// Input buffer holds the raw Ethernet frame (14..=[`MAX_FRAME_SIZE`] bytes).
pub const IOCTL_WG_WRITE_FRAME: u32 = ctl_code(FILE_DEVICE_WIREGUARD, 0x801);

/// Updates virtual link state (input: [`WgLinkStatus`]).
pub const IOCTL_WG_SET_LINK_STATUS: u32 = ctl_code(FILE_DEVICE_WIREGUARD, 0x802);

/// Returns cumulative frame counters (output: [`WgStats`]).
pub const IOCTL_WG_GET_STATS: u32 = ctl_code(FILE_DEVICE_WIREGUARD, 0x803);

pub const CTL_DEVICE_NT_PATH: &str = "\\Device\\WireGuard";
pub const CTL_DEVICE_DOS_PATH: &str = "\\DosDevices\\WireGuard";
pub const CTL_DEVICE_WIN32_PATH: &str = "\\\\.\\WireGuard";

/// Standard Ethernet header size (dst[6] + src[6] + ethertype[2]).
pub const ETH_HEADER_LEN: usize = 14;

/// Default WireGuard tunnel MTU (fits inside IPv4 1500 minus WireGuard overhead).
pub const WG_MTU: usize = 1420;

/// Max Ethernet frame size accepted by the virtual adapter.
pub const MAX_FRAME_SIZE: usize = ETH_HEADER_LEN + 1500;

/// Locally administered MAC reported as the NT adapter's own address.
pub const LOCAL_MAC: [u8; 6] = [0x02, 0x57, 0x47, 0x00, 0x00, 0x01];

/// Synthetic MAC used for ARP replies and inbound WireGuard IPv4 frames.
pub const PEER_MAC: [u8; 6] = [0x02, 0x57, 0x47, 0x00, 0x00, 0x02];

#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct WgLinkStatus {
	/// Non-zero when the tunnel reports `NDIS_STATUS_MEDIA_CONNECT`.
	pub connected: u32,
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct WgStats {
	pub tx_frames: u32,
	pub rx_frames: u32,
	pub tx_dropped: u32,
	pub rx_dropped: u32,
}
