// SPDX-License-Identifier: GPL-2.0-only
use crate::status::NTSTATUS;
use core::ffi::c_void;

pub type BOOLEAN = u8;
pub type CCHAR = i8;
pub type KIRQL = u8;
pub type KPROCESSOR_MODE = i8;
pub type KSPIN_LOCK = usize;
pub type KAFFINITY = u32;
pub type DEVICE_TYPE = u32;
pub type HANDLE = *mut c_void;

pub const IO_NO_INCREMENT: CCHAR = 0;

pub const DO_BUFFERED_IO: u32 = 0x0000_0004;
pub const DO_DIRECT_IO: u32 = 0x0000_0010;
pub const DO_DEVICE_INITIALIZING: u32 = 0x0000_0080;

pub const FILE_DEVICE_NETWORK_FILE_SYSTEM: DEVICE_TYPE = 0x0000_0014;
pub const FILE_DEVICE_UNKNOWN: DEVICE_TYPE = 0x0000_0022;
pub const FILE_REMOTE_DEVICE: u32 = 0x0000_0010;

pub const IRP_NOCACHE: u32 = 0x0000_0001;
pub const IRP_PAGING_IO: u32 = 0x0000_0002;
pub const FO_SYNCHRONOUS_IO: u32 = 0x0000_0002;
pub const FO_DELETE_ON_CLOSE: u32 = 0x0000_1000;

pub const MDL_MAPPED_TO_SYSTEM_VA: u16 = 0x0001;
pub const MDL_SOURCE_IS_NONPAGED_POOL: u16 = 0x0004;

pub const METHOD_BUFFERED: u32 = 0;
pub const METHOD_IN_DIRECT: u32 = 1;
pub const METHOD_OUT_DIRECT: u32 = 2;
pub const METHOD_NEITHER: u32 = 3;

pub const FILE_ANY_ACCESS: u32 = 0;
pub const FILE_READ_ACCESS: u32 = 1;
pub const FILE_WRITE_ACCESS: u32 = 2;

pub const IRP_MJ_CREATE: usize = 0;
pub const IRP_MJ_CLOSE: usize = 2;
pub const IRP_MJ_READ: usize = 3;
pub const IRP_MJ_WRITE: usize = 4;
pub const IRP_MJ_QUERY_INFORMATION: usize = 5;
pub const IRP_MJ_SET_INFORMATION: usize = 6;
pub const IRP_MJ_FLUSH_BUFFERS: usize = 9;
pub const IRP_MJ_QUERY_VOLUME_INFORMATION: usize = 10;
pub const IRP_MJ_DIRECTORY_CONTROL: usize = 12;
pub const IRP_MJ_FILE_SYSTEM_CONTROL: usize = 13;
pub const IRP_MJ_DEVICE_CONTROL: usize = 14;
pub const IRP_MJ_CLEANUP: usize = 18;
pub const IRP_MJ_MAXIMUM_FUNCTION: usize = 27;

pub const IRP_MN_QUERY_DIRECTORY: u8 = 1;

// Field offsets verified against NT 4.0 PowerPC ntddk.h via clang
// --target=powerpcle-pc-windows-msvc.
pub const OFF_DRIVER_UNLOAD: usize = 52;
pub const OFF_DRIVER_MAJOR_FUNCTION: usize = 56;
pub const OFF_DEVICE_FLAGS: usize = 28;
pub const OFF_DEVICE_CHARACTERISTICS: usize = 32;
pub const OFF_DEVICE_EXTENSION: usize = 40;
pub const OFF_DEVICE_STACK_SIZE: usize = 48;
pub const OFF_DEVICE_SECTOR_SIZE: usize = 172;
pub const OFF_IRP_MDL_ADDRESS: usize = 4;
pub const OFF_IRP_FLAGS: usize = 8;
pub const OFF_IRP_SYSTEM_BUFFER: usize = 12;
pub const OFF_IRP_IO_STATUS: usize = 24;
pub const OFF_IRP_USER_BUFFER: usize = 60;
pub const OFF_IRP_CUR_STACK: usize = 96;
pub const OFF_IOSTACK_MAJOR_FUNCTION: usize = 0;
pub const OFF_IOSTACK_MINOR_FUNCTION: usize = 1;
pub const OFF_IOSTACK_FLAGS: usize = 2;
pub const OFF_IOSTACK_CREATE_SEC_CTX: usize = 4;
pub const OFF_IOSTACK_CREATE_OPTIONS: usize = 8;
pub const OFF_IOSTACK_CREATE_FILE_ATTRS: usize = 12;
pub const OFF_IOSTACK_CREATE_SHARE_ACCESS: usize = 14;
pub const OFF_IOSTACK_READ_LEN: usize = 4;
pub const OFF_IOSTACK_READ_OFFSET: usize = 12;
pub const OFF_IOSTACK_WRITE_LEN: usize = 4;
pub const OFF_IOSTACK_WRITE_OFFSET: usize = 12;
pub const OFF_IOSTACK_QFILE_LEN: usize = 4;
pub const OFF_IOSTACK_QFILE_CLASS: usize = 8;
pub const OFF_IOSTACK_SFILE_LEN: usize = 4;
pub const OFF_IOSTACK_SFILE_CLASS: usize = 8;
pub const OFF_IOSTACK_SFILE_REPLACE: usize = 16;
pub const OFF_IOSTACK_QVOL_LEN: usize = 4;
pub const OFF_IOSTACK_QVOL_CLASS: usize = 8;
pub const OFF_IOSTACK_QDIR_LEN: usize = 4;
pub const OFF_IOSTACK_QDIR_FILENAME: usize = 8;
pub const OFF_IOSTACK_QDIR_CLASS: usize = 12;
pub const OFF_IOSTACK_QDIR_INDEX: usize = 16;
pub const OFF_IOSTACK_IOCTL_OUT_LEN: usize = 4;
pub const OFF_IOSTACK_IOCTL_IN_LEN: usize = 8;
pub const OFF_IOSTACK_IOCTL_CODE: usize = 12;
pub const OFF_IOSTACK_FILE_OBJECT: usize = 24;
pub const OFF_SECCTX_DESIRED_ACCESS: usize = 8;
pub const OFF_FILEOBJ_FS_CONTEXT: usize = 12;
pub const OFF_FILEOBJ_FS_CONTEXT2: usize = 16;
pub const OFF_FILEOBJ_SECTION_PTR: usize = 20;
pub const OFF_FILEOBJ_RELATED_FO: usize = 32;
pub const OFF_FILEOBJ_FLAGS: usize = 44;
pub const OFF_FILEOBJ_FILENAME: usize = 48;
pub const OFF_FILEOBJ_CURRENT_OFFSET: usize = 56;
pub const OFF_MDL_FLAGS: usize = 6;
pub const OFF_MDL_MAPPED_SYSTEM_VA: usize = 12;
pub const OFF_MDL_BYTE_COUNT: usize = 20;

#[inline]
#[must_use]
pub const fn ctl_code(device_type: u32, function: u32, method: u32, access: u32) -> u32 {
	(device_type << 16) | (access << 14) | (function << 2) | method
}

// LARGE_INTEGER / PHYSICAL_ADDRESS is an 8-byte aligned aggregate in NT 4.0
// ntddk.h. Keeping it as a #[repr(C, align(8))] struct preserves byval-align-8
// and sret ABI with ntoskrnl/hal.
#[repr(C, align(8))]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct LARGE_INTEGER {
	pub low_part: u32,
	pub high_part: i32,
}

impl LARGE_INTEGER {
	#[inline]
	#[must_use]
	pub const fn from_u64(val: u64) -> Self {
		Self {
			low_part: val as u32,
			high_part: (val >> 32) as i32,
		}
	}

	#[inline]
	#[must_use]
	pub const fn from_i64(val: i64) -> Self {
		Self {
			low_part: val as u32,
			high_part: (val >> 32) as i32,
		}
	}

	#[inline]
	#[must_use]
	pub const fn as_u64(self) -> u64 {
		(self.low_part as u64) | (((self.high_part as u32) as u64) << 32)
	}

	#[inline]
	#[must_use]
	pub const fn as_i64(self) -> i64 {
		self.as_u64() as i64
	}
}

pub type PHYSICAL_ADDRESS = LARGE_INTEGER;

#[repr(C)]
#[derive(Clone, Copy)]
pub struct UNICODE_STRING {
	pub length: u16,
	pub maximum_length: u16,
	pub buffer: *mut u16,
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct IO_STATUS_BLOCK {
	pub status: NTSTATUS,
	pub information: usize,
}

#[repr(C)]
pub struct DRIVER_OBJECT {
	_opaque: [u8; 0],
}

#[repr(C)]
pub struct DEVICE_OBJECT {
	_opaque: [u8; 0],
}

#[repr(C)]
pub struct IRP {
	_opaque: [u8; 0],
}

#[repr(C)]
pub struct IO_STACK_LOCATION {
	_opaque: [u8; 0],
}

#[repr(C)]
pub struct KINTERRUPT {
	_opaque: [u8; 0],
}

// Verified sizes in NT 4.0 PowerPC ntddk.h: sizeof(KEVENT) = 16, sizeof(KMUTEX)
// = 32.
#[repr(C, align(4))]
pub struct KEVENT {
	_storage: [u8; 16],
}

#[repr(C, align(4))]
pub struct KMUTEX {
	_storage: [u8; 32],
}

// Verified sizes in NT 4.0 PowerPC ntddk.h: sizeof(ERESOURCE) = 56,
// sizeof(SECTION_OBJECT_POINTERS) = 12.
#[repr(C, align(4))]
pub struct ERESOURCE {
	_storage: [u8; 56],
}

#[repr(C)]
pub struct SECTION_OBJECT_POINTERS {
	pub data_section_object: *mut c_void,
	pub shared_cache_map: *mut c_void,
	pub image_section_object: *mut c_void,
}

#[repr(C)]
pub struct FSRTL_COMMON_FCB_HEADER {
	pub node_type_code: i16,
	pub node_byte_size: i16,
	pub flags: u8,
	pub is_fast_io_possible: u8,
	pub flags2: u8,
	pub reserved: u8,
	pub resource: *mut ERESOURCE,
	pub paging_io_resource: *mut ERESOURCE,
	pub allocation_size: LARGE_INTEGER,
	pub file_size: LARGE_INTEGER,
	pub valid_data_length: LARGE_INTEGER,
}

#[repr(i32)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum POOL_TYPE {
	NonPagedPool = 0,
	PagedPool = 1,
	NonPagedPoolMustSucceed = 2,
	NonPagedPoolCacheAligned = 4,
	PagedPoolCacheAligned = 5,
}

#[repr(i32)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MEMORY_CACHING_TYPE {
	MmNonCached = 0,
	MmCached = 1,
	MmWriteCombined = 2,
}

#[repr(i32)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum INTERFACE_TYPE {
	Internal = 0,
	Isa = 1,
	Eisa = 2,
	MicroChannel = 3,
	TurboChannel = 4,
	PciBus = 5,
	VmeBus = 6,
}

#[repr(i32)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BUS_DATA_TYPE {
	Cmos = 0,
	EisaConfiguration = 1,
	Pos = 2,
	CbusConfiguration = 3,
	PciConfiguration = 4,
}

#[repr(i32)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum KINTERRUPT_MODE {
	LevelSensitive = 0,
	Latched = 1,
}

pub type DRIVER_UNLOAD = extern "C" fn(driver_object: *mut DRIVER_OBJECT);
pub type DRIVER_DISPATCH =
	extern "C" fn(device_object: *mut DEVICE_OBJECT, irp: *mut IRP) -> NTSTATUS;
pub type KSERVICE_ROUTINE =
	extern "C" fn(interrupt: *mut KINTERRUPT, service_context: *mut c_void) -> BOOLEAN;
pub type KSTART_ROUTINE = extern "C" fn(start_context: *mut c_void);
