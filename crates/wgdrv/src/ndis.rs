// SPDX-License-Identifier: GPL-2.0-only
//! Minimal NT 4.0 PowerPC NDIS 4.0 miniport bindings.
//!
//! Struct layouts and offsets are verified against `nt4/ddk/ndis.h` with
//! `/opt/llvm-ppc-nt/bin/clang --target=powerpcle-pc-windows-msvc`.

use core::ffi::c_void;
use nt4_ddk_sys::{
	status::NTSTATUS,
	types::{DRIVER_OBJECT, UNICODE_STRING},
};

pub type NdisStatus = i32;
pub type NdisHandle = *mut c_void;
pub type NdisMedium = u32;
pub type NdisOid = u32;

pub const NDIS_MEDIUM_802_3: NdisMedium = 0;

pub const NDIS_STATUS_SUCCESS: NdisStatus = 0;
pub const NDIS_STATUS_FAILURE: NdisStatus = -1073741823; // 0xC0000001
pub const NDIS_STATUS_INVALID_OID: NdisStatus = -1073676265; // 0xC0010017
pub const NDIS_STATUS_INVALID_LENGTH: NdisStatus = -1073676268; // 0xC0010014
pub const NDIS_STATUS_MEDIA_CONNECT: NdisStatus = 0x4001_000B;
pub const NDIS_STATUS_MEDIA_DISCONNECT: NdisStatus = 0x4001_000C;

pub const NDIS_MAC_OPTION_COPY_LOOKAHEAD_DATA: u32 = 1;
pub const NDIS_MAC_OPTION_RECEIVE_SERIALIZED: u32 = 2;
pub const NDIS_MAC_OPTION_TRANSFERS_NOT_PEND: u32 = 4;
pub const NDIS_MAC_OPTION_NO_LOOPBACK: u32 = 8;

/// `offsetof(NDIS_MINIPORT_BLOCK, EthDB)` on NT 4.0 PowerPC.
pub const MINIPORT_ETH_DB_OFFSET: usize = 216;
/// `offsetof(NDIS_PACKET, Private.Head)` on NT 4.0 PowerPC.
pub const PACKET_HEAD_OFFSET: usize = 8;

// General OIDs
pub const OID_GEN_SUPPORTED_LIST: NdisOid = 0x0001_0101;
pub const OID_GEN_HARDWARE_STATUS: NdisOid = 0x0001_0102;
pub const OID_GEN_MEDIA_SUPPORTED: NdisOid = 0x0001_0103;
pub const OID_GEN_MEDIA_IN_USE: NdisOid = 0x0001_0104;
pub const OID_GEN_MAXIMUM_LOOKAHEAD: NdisOid = 0x0001_0105;
pub const OID_GEN_MAXIMUM_FRAME_SIZE: NdisOid = 0x0001_0106;
pub const OID_GEN_LINK_SPEED: NdisOid = 0x0001_0107;
pub const OID_GEN_TRANSMIT_BUFFER_SPACE: NdisOid = 0x0001_0108;
pub const OID_GEN_RECEIVE_BUFFER_SPACE: NdisOid = 0x0001_0109;
pub const OID_GEN_TRANSMIT_BLOCK_SIZE: NdisOid = 0x0001_010A;
pub const OID_GEN_RECEIVE_BLOCK_SIZE: NdisOid = 0x0001_010B;
pub const OID_GEN_VENDOR_ID: NdisOid = 0x0001_010C;
pub const OID_GEN_VENDOR_DESCRIPTION: NdisOid = 0x0001_010D;
pub const OID_GEN_CURRENT_PACKET_FILTER: NdisOid = 0x0001_010E;
pub const OID_GEN_CURRENT_LOOKAHEAD: NdisOid = 0x0001_010F;
pub const OID_GEN_DRIVER_VERSION: NdisOid = 0x0001_0110;
pub const OID_GEN_MAXIMUM_TOTAL_SIZE: NdisOid = 0x0001_0111;
pub const OID_GEN_MAC_OPTIONS: NdisOid = 0x0001_0113;
pub const OID_GEN_MEDIA_CONNECT_STATUS: NdisOid = 0x0001_0114;
pub const OID_GEN_MAXIMUM_SEND_PACKETS: NdisOid = 0x0001_0115;
pub const OID_GEN_VENDOR_DRIVER_VERSION: NdisOid = 0x0001_0116;

// General statistics OIDs
pub const OID_GEN_XMIT_OK: NdisOid = 0x0002_0101;
pub const OID_GEN_RCV_OK: NdisOid = 0x0002_0102;
pub const OID_GEN_XMIT_ERROR: NdisOid = 0x0002_0103;
pub const OID_GEN_RCV_ERROR: NdisOid = 0x0002_0104;
pub const OID_GEN_RCV_NO_BUFFER: NdisOid = 0x0002_0105;

// 802.3 OIDs
pub const OID_802_3_PERMANENT_ADDRESS: NdisOid = 0x0101_0101;
pub const OID_802_3_CURRENT_ADDRESS: NdisOid = 0x0101_0102;
pub const OID_802_3_MULTICAST_LIST: NdisOid = 0x0101_0103;
pub const OID_802_3_MAXIMUM_LIST_SIZE: NdisOid = 0x0101_0104;
pub const OID_802_3_RCV_ERROR_ALIGNMENT: NdisOid = 0x0102_0101;
pub const OID_802_3_XMIT_ONE_COLLISION: NdisOid = 0x0102_0102;
pub const OID_802_3_XMIT_MORE_COLLISIONS: NdisOid = 0x0102_0103;

pub type CheckForHangHandler = Option<unsafe extern "system" fn(NdisHandle) -> u8>;
pub type DisableInterruptHandler = Option<unsafe extern "system" fn(NdisHandle)>;
pub type EnableInterruptHandler = Option<unsafe extern "system" fn(NdisHandle)>;
pub type HaltHandler = Option<unsafe extern "system" fn(NdisHandle)>;
pub type HandleInterruptHandler = Option<unsafe extern "system" fn(NdisHandle)>;
pub type InitializeHandler = Option<
	unsafe extern "system" fn(
		open_error_status: *mut NdisStatus,
		selected_medium_index: *mut u32,
		medium_array: *const NdisMedium,
		medium_array_size: u32,
		miniport_adapter_handle: NdisHandle,
		wrapper_configuration_context: NdisHandle,
	) -> NdisStatus,
>;
pub type IsrHandler = Option<unsafe extern "system" fn(*mut u8, *mut u8, NdisHandle)>;
pub type QueryInfoHandler = Option<
	unsafe extern "system" fn(
		miniport_adapter_context: NdisHandle,
		oid: NdisOid,
		information_buffer: *mut c_void,
		information_buffer_length: u32,
		bytes_written: *mut u32,
		bytes_needed: *mut u32,
	) -> NdisStatus,
>;
pub type ReconfigureHandler =
	Option<unsafe extern "system" fn(*mut NdisStatus, NdisHandle, NdisHandle) -> NdisStatus>;
pub type ResetHandler = Option<unsafe extern "system" fn(*mut u8, NdisHandle) -> NdisStatus>;
pub type SendHandler =
	Option<unsafe extern "system" fn(NdisHandle, *mut c_void, u32) -> NdisStatus>;
pub type SetInfoHandler = Option<
	unsafe extern "system" fn(
		miniport_adapter_context: NdisHandle,
		oid: NdisOid,
		information_buffer: *const c_void,
		information_buffer_length: u32,
		bytes_read: *mut u32,
		bytes_needed: *mut u32,
	) -> NdisStatus,
>;
pub type TransferDataHandler = Option<
	unsafe extern "system" fn(
		packet: *mut c_void,
		bytes_transferred: *mut u32,
		miniport_adapter_context: NdisHandle,
		miniport_receive_context: NdisHandle,
		byte_offset: u32,
		bytes_to_transfer: u32,
	) -> NdisStatus,
>;
pub type ReturnPacketHandler = Option<unsafe extern "system" fn(NdisHandle, *mut c_void)>;
pub type SendPacketsHandler = Option<unsafe extern "system" fn(NdisHandle, *mut *mut c_void, u32)>;
pub type AllocateCompleteHandler =
	Option<unsafe extern "system" fn(NdisHandle, *mut c_void, *mut c_void, u32, *mut c_void)>;
pub type TimerFunction =
	Option<unsafe extern "system" fn(*mut c_void, *mut c_void, *mut c_void, *mut c_void)>;

/// Exact layout of `NDIS40_MINIPORT_CHARACTERISTICS` (72 bytes on PPC NT4).
#[repr(C)]
pub struct Ndis40MiniportCharacteristics {
	pub major_ndis_version: u8,
	pub minor_ndis_version: u8,
	pub reserved: u32,
	pub check_for_hang_handler: CheckForHangHandler,
	pub disable_interrupt_handler: DisableInterruptHandler,
	pub enable_interrupt_handler: EnableInterruptHandler,
	pub halt_handler: HaltHandler,
	pub handle_interrupt_handler: HandleInterruptHandler,
	pub initialize_handler: InitializeHandler,
	pub isr_handler: IsrHandler,
	pub query_information_handler: QueryInfoHandler,
	pub reconfigure_handler: ReconfigureHandler,
	pub reset_handler: ResetHandler,
	pub send_handler: SendHandler,
	pub set_information_handler: SetInfoHandler,
	pub transfer_data_handler: TransferDataHandler,
	pub return_packet_handler: ReturnPacketHandler,
	pub send_packets_handler: SendPacketsHandler,
	pub allocate_complete_handler: AllocateCompleteHandler,
}

const _: () = assert!(core::mem::size_of::<Ndis40MiniportCharacteristics>() == 72);

#[repr(C, align(8))]
pub struct NdisMiniportTimer {
	pub opaque: [u8; 88],
}

impl NdisMiniportTimer {
	pub const fn zeroed() -> Self {
		Self { opaque: [0u8; 88] }
	}
}

#[repr(C, align(4))]
pub struct NdisSpinLock {
	pub opaque: [u8; 8],
}

impl NdisSpinLock {
	pub const fn zeroed() -> Self {
		Self { opaque: [0u8; 8] }
	}
}

unsafe extern "system" {
	pub fn NdisInitializeWrapper(
		wrapper_handle: *mut NdisHandle,
		system_specific1: *mut DRIVER_OBJECT,
		system_specific2: *const UNICODE_STRING,
		system_specific3: *mut c_void,
	);
	pub fn NdisMRegisterMiniport(
		wrapper_handle: NdisHandle,
		characteristics: *const Ndis40MiniportCharacteristics,
		characteristics_length: u32,
	) -> NdisStatus;
	pub fn NdisMSetAttributes(
		miniport_adapter_handle: NdisHandle,
		miniport_adapter_context: NdisHandle,
		bus_master: u8,
		adapter_type: u32,
	);
	pub fn NdisMIndicateStatus(
		miniport_adapter_handle: NdisHandle,
		general_status: NdisStatus,
		status_buffer: *mut c_void,
		status_buffer_size: u32,
	);
	pub fn NdisMIndicateStatusComplete(miniport_adapter_handle: NdisHandle);
	pub fn NdisMInitializeTimer(
		timer: *mut NdisMiniportTimer,
		miniport_adapter_handle: NdisHandle,
		timer_function: TimerFunction,
		function_context: *mut c_void,
	);
	pub fn NdisMSetPeriodicTimer(timer: *mut NdisMiniportTimer, milliseconds_period: u32);
	pub fn NdisMCancelTimer(timer: *mut NdisMiniportTimer, timer_cancelled: *mut u8);
	pub fn NdisAllocateSpinLock(spin_lock: *mut NdisSpinLock);
	pub fn NdisAcquireSpinLock(spin_lock: *mut NdisSpinLock);
	pub fn NdisReleaseSpinLock(spin_lock: *mut NdisSpinLock);
	pub fn NdisQueryBuffer(
		buffer: *mut c_void,
		virtual_address: *mut *mut c_void,
		length: *mut u32,
	);
	pub fn EthFilterDprIndicateReceive(
		filter: *mut c_void,
		mac_receive_context: NdisHandle,
		address: *const u8,
		header_buffer: *const u8,
		header_buffer_size: u32,
		lookahead_buffer: *const u8,
		lookahead_buffer_size: u32,
		packet_size: u32,
	);
	pub fn EthFilterDprIndicateReceiveComplete(filter: *mut c_void);
}

/// Copies all bytes from an `NDIS_PACKET` buffer chain into `dst`, returning
/// total bytes copied.
///
/// # Safety
/// `packet` must be a valid `PNDIS_PACKET` passed to `MiniportSend`.
pub unsafe fn copy_packet_to_buf(packet: *mut c_void, dst: &mut [u8]) -> usize {
	let base = packet.cast::<u8>();
	let mut buf =
		unsafe { core::ptr::read_unaligned(base.add(PACKET_HEAD_OFFSET).cast::<*mut c_void>()) };
	let mut copied = 0usize;

	while !buf.is_null() && copied < dst.len() {
		let mut va: *mut c_void = core::ptr::null_mut();
		let mut len: u32 = 0;
		unsafe { NdisQueryBuffer(buf, &mut va, &mut len) };
		let take = (len as usize).min(dst.len() - copied);
		if !va.is_null() && take > 0 {
			unsafe {
				core::ptr::copy_nonoverlapping(va.cast::<u8>(), dst.as_mut_ptr().add(copied), take);
			}
			copied += take;
		}
		// In NT 4.0 DDK, MDL->Next is at offset 0 of MDL (= NDIS_BUFFER).
		buf = unsafe { core::ptr::read(buf.cast::<*mut c_void>()) };
	}
	copied
}

/// Reads `EthDB` from `NDIS_MINIPORT_BLOCK` (offset 216 on PPC NT4).
///
/// # Safety
/// `miniport_handle` must be a valid `NDIS_HANDLE` from `MiniportInitialize`.
#[inline]
pub unsafe fn miniport_eth_db(miniport_handle: NdisHandle) -> *mut c_void {
	unsafe {
		core::ptr::read(
			miniport_handle
				.cast::<u8>()
				.add(MINIPORT_ETH_DB_OFFSET)
				.cast::<*mut c_void>(),
		)
	}
}

/// Helper to suppress unused import warning if needed for status codes.
pub const fn ndis_to_ntstatus(status: NdisStatus) -> NTSTATUS {
	status
}
