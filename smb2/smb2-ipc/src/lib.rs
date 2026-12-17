// SPDX-License-Identifier: GPL-2.0-only
//! Wire contract between `smb2fs.sys` (NT 4.0 kernel driver) and
//! `smb2mount.exe` (user-mode SMB 2/3 daemon). All structs are `#[repr(C)]`
//! little-endian POD.
#![no_std]

pub const FILE_DEVICE_SMB2FS: u32 = 0x0000_8250;

const METHOD_BUFFERED: u32 = 0;
const FILE_ANY_ACCESS: u32 = 0;

#[inline]
#[must_use]
pub const fn ctl_code(device_type: u32, function: u32) -> u32 {
	(device_type << 16) | (FILE_ANY_ACCESS << 14) | (function << 2) | METHOD_BUFFERED
}

pub const IOCTL_SMB2_MOUNT: u32 = ctl_code(FILE_DEVICE_SMB2FS, 0x800);
pub const IOCTL_SMB2_UNMOUNT: u32 = ctl_code(FILE_DEVICE_SMB2FS, 0x801);
pub const IOCTL_SMB2_GET_REQ: u32 = ctl_code(FILE_DEVICE_SMB2FS, 0x802);
pub const IOCTL_SMB2_PUT_RESP: u32 = ctl_code(FILE_DEVICE_SMB2FS, 0x803);
pub const IOCTL_SMB2_SHUTDOWN: u32 = ctl_code(FILE_DEVICE_SMB2FS, 0x804);

pub const CTL_DEVICE_NT_PATH: &str = "\\Device\\Smb2FsCtl";
pub const CTL_DEVICE_DOS_PATH: &str = "\\DosDevices\\Smb2FsCtl";
pub const CTL_DEVICE_WIN32_PATH: &str = "\\\\.\\Smb2FsCtl";

/// Max payload bytes per kernel <-> user round-trip. Larger reads/writes are
/// chunked by the kernel driver so NonPagedPool stays calm on 1990s Macs.
pub const MAX_IO_CHUNK: usize = 65536;

/// Max total message size for GET_REQ / PUT_RESP IOCTL buffers.
pub const MAX_IPC_BUFFER: usize = 128 + MAX_IO_CHUNK;

/// Operation code carried in [`KernelReqHeader::op`].
#[repr(u32)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FsOp {
	Create = 1,
	Cleanup = 2,
	Close = 3,
	Read = 4,
	Write = 5,
	QueryDirectory = 6,
	QueryInfo = 7,
	SetInfo = 8,
	QueryVolume = 9,
	Flush = 10,
}

impl FsOp {
	#[must_use]
	pub const fn from_u32(val: u32) -> Option<Self> {
		match val {
			1 => Some(Self::Create),
			2 => Some(Self::Cleanup),
			3 => Some(Self::Close),
			4 => Some(Self::Read),
			5 => Some(Self::Write),
			6 => Some(Self::QueryDirectory),
			7 => Some(Self::QueryInfo),
			8 => Some(Self::SetInfo),
			9 => Some(Self::QueryVolume),
			10 => Some(Self::Flush),
			_ => None,
		}
	}
}

/// Request payload for `IOCTL_SMB2_MOUNT`.
#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct MountRequest {
	/// ASCII uppercase drive letter `'A'..='Z'`.
	pub drive_letter: u8,
	pub _pad0: u8,
	/// Length in UTF-16 code units (not bytes) of `volume_label`.
	pub volume_label_len: u16,
	pub volume_label: [u16; 64],
}

/// Reply payload for `IOCTL_SMB2_MOUNT`.
#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct MountResponse {
	pub mount_id: u32,
}

/// Request payload for `IOCTL_SMB2_UNMOUNT`.
#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct UnmountRequest {
	pub mount_id: u32,
}

/// Fixed header returned at the start of `IOCTL_SMB2_GET_REQ`. Variable payload
/// (path UTF-16LE, write data, set-info buffer, or search pattern UTF-16LE)
/// immediately follows this header (`payload_len` bytes).
#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct KernelReqHeader {
	pub req_id: u64,
	pub mount_id: u32,
	pub op: u32,
	pub remote_handle: u64,
	/// Operation-specific 64-bit parameter:
	/// - Read/Write: byte offset
	/// - Create: `(desired_access as u64) | ((create_options as u64) << 32)`
	pub param64: u64,
	/// Operation-specific 32-bit parameter 0:
	/// - Create: `create_disposition` (0..=5)
	/// - Read/Write/QueryDirectory/QueryInfo/QueryVolume: max requested bytes
	/// - SetInfo: `file_information_class`
	pub param0: u32,
	/// Operation-specific 32-bit parameter 1:
	/// - Create: `file_attributes`
	/// - QueryDirectory/QueryInfo: `file_information_class`
	/// - QueryVolume: `fs_information_class`
	/// - SetInfo: `replace_if_exists` (0 or 1)
	pub param1: u32,
	/// Operation-specific 32-bit parameter 2:
	/// - Create: `share_access`
	/// - QueryDirectory: NT `SL_*` flags (`SL_RESTART_SCAN`,
	///   `SL_RETURN_SINGLE_ENTRY`, `SL_INDEX_SPECIFIED`)
	pub param2: u32,
	pub payload_len: u32,
}

/// Reply sent via `IOCTL_SMB2_PUT_RESP`. Variable payload immediately follows
/// (`payload_len` bytes).
#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct KernelRespHeader {
	pub req_id: u64,
	/// NTSTATUS code (`0` = `STATUS_SUCCESS`).
	pub status: i32,
	pub _pad: u32,
	/// For `Create`: `FILE_OPENED` / `FILE_CREATED` / etc.
	/// For `Read` / `Write` / `Query*`: byte count written into
	/// `Irp->IoStatus.Information`.
	pub info: u64,
	/// For `Create`: opaque handle id assigned by user-mode daemon.
	pub remote_handle: u64,
	/// For `Create` / `Write`: updated end-of-file size in bytes.
	pub file_size: u64,
	/// For `Create`: allocation size in bytes.
	pub alloc_size: u64,
	/// For `Create`: `FILE_ATTRIBUTE_*` flags.
	pub file_attrs: u32,
	/// Byte length of trailing payload.
	pub payload_len: u32,
}

// NT query-directory stack flags forwarded in `KernelReqHeader::param2`.
pub const SL_RESTART_SCAN: u32 = 0x01;
pub const SL_RETURN_SINGLE_ENTRY: u32 = 0x02;
pub const SL_INDEX_SPECIFIED: u32 = 0x04;
