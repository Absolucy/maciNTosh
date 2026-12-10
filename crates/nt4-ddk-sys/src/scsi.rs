// SPDX-License-Identifier: GPL-2.0-only
use crate::types::{BOOLEAN, CCHAR, INTERFACE_TYPE, KINTERRUPT_MODE, PHYSICAL_ADDRESS};
use core::ffi::c_void;

pub type SCSI_PHYSICAL_ADDRESS = PHYSICAL_ADDRESS;

pub const SP_UNINITIALIZED_VALUE: u32 = !0u32;
pub const SP_UNTAGGED: u8 = !0u8;

// HwFindAdapter return codes
pub const SP_RETURN_NOT_FOUND: u32 = 0;
pub const SP_RETURN_FOUND: u32 = 1;
pub const SP_RETURN_ERROR: u32 = 2;
pub const SP_RETURN_BAD_CONFIG: u32 = 3;

// ScsiPortLogError codes
pub const SP_BUS_PARITY_ERROR: u32 = 0x0001;
pub const SP_UNEXPECTED_DISCONNECT: u32 = 0x0002;
pub const SP_INVALID_RESELECTION: u32 = 0x0003;
pub const SP_BUS_TIME_OUT: u32 = 0x0004;
pub const SP_PROTOCOL_ERROR: u32 = 0x0005;
pub const SP_INTERNAL_ADAPTER_ERROR: u32 = 0x0006;
pub const SP_REQUEST_TIMEOUT: u32 = 0x0007;
pub const SP_IRQ_NOT_RESPONDING: u32 = 0x0008;

// SRB functions
pub const SRB_FUNCTION_EXECUTE_SCSI: u8 = 0x00;
pub const SRB_FUNCTION_CLAIM_DEVICE: u8 = 0x01;
pub const SRB_FUNCTION_IO_CONTROL: u8 = 0x02;
pub const SRB_FUNCTION_RECEIVE_EVENT: u8 = 0x03;
pub const SRB_FUNCTION_RELEASE_QUEUE: u8 = 0x04;
pub const SRB_FUNCTION_ATTACH_DEVICE: u8 = 0x05;
pub const SRB_FUNCTION_RELEASE_DEVICE: u8 = 0x06;
pub const SRB_FUNCTION_SHUTDOWN: u8 = 0x07;
pub const SRB_FUNCTION_FLUSH: u8 = 0x08;
pub const SRB_FUNCTION_ABORT_COMMAND: u8 = 0x10;
pub const SRB_FUNCTION_RELEASE_RECOVERY: u8 = 0x11;
pub const SRB_FUNCTION_RESET_BUS: u8 = 0x12;
pub const SRB_FUNCTION_RESET_DEVICE: u8 = 0x13;
pub const SRB_FUNCTION_TERMINATE_IO: u8 = 0x14;
pub const SRB_FUNCTION_FLUSH_QUEUE: u8 = 0x15;
pub const SRB_FUNCTION_REMOVE_DEVICE: u8 = 0x16;

// SRB status codes
pub const SRB_STATUS_PENDING: u8 = 0x00;
pub const SRB_STATUS_SUCCESS: u8 = 0x01;
pub const SRB_STATUS_ABORTED: u8 = 0x02;
pub const SRB_STATUS_ABORT_FAILED: u8 = 0x03;
pub const SRB_STATUS_ERROR: u8 = 0x04;
pub const SRB_STATUS_BUSY: u8 = 0x05;
pub const SRB_STATUS_INVALID_REQUEST: u8 = 0x06;
pub const SRB_STATUS_INVALID_PATH_ID: u8 = 0x07;
pub const SRB_STATUS_NO_DEVICE: u8 = 0x08;
pub const SRB_STATUS_TIMEOUT: u8 = 0x09;
pub const SRB_STATUS_SELECTION_TIMEOUT: u8 = 0x0A;
pub const SRB_STATUS_COMMAND_TIMEOUT: u8 = 0x0B;
pub const SRB_STATUS_BUS_RESET: u8 = 0x0E;
pub const SRB_STATUS_PARITY_ERROR: u8 = 0x0F;
pub const SRB_STATUS_REQUEST_SENSE_FAILED: u8 = 0x10;
pub const SRB_STATUS_NO_HBA: u8 = 0x11;
pub const SRB_STATUS_DATA_OVERRUN: u8 = 0x12;
pub const SRB_STATUS_PHASE_SEQUENCE_FAILURE: u8 = 0x14;
pub const SRB_STATUS_INVALID_LUN: u8 = 0x20;
pub const SRB_STATUS_INVALID_TARGET_ID: u8 = 0x21;
pub const SRB_STATUS_BAD_FUNCTION: u8 = 0x22;
pub const SRB_STATUS_QUEUE_FROZEN: u8 = 0x40;
pub const SRB_STATUS_AUTOSENSE_VALID: u8 = 0x80;

// SRB flags
pub const SRB_FLAGS_DISABLE_AUTOSENSE: u32 = 0x0000_0020;
pub const SRB_FLAGS_DATA_IN: u32 = 0x0000_0040;
pub const SRB_FLAGS_DATA_OUT: u32 = 0x0000_0080;
pub const SRB_FLAGS_NO_DATA_TRANSFER: u32 = 0x0000_0000;
pub const SRB_FLAGS_UNSPECIFIED_DIRECTION: u32 = SRB_FLAGS_DATA_IN | SRB_FLAGS_DATA_OUT;

// SCSI bus status codes
pub const SCSISTAT_GOOD: u8 = 0x00;
pub const SCSISTAT_CHECK_CONDITION: u8 = 0x02;
pub const SCSISTAT_BUSY: u8 = 0x08;

// SCSI CDB opcodes
pub const SCSIOP_TEST_UNIT_READY: u8 = 0x00;
pub const SCSIOP_REZERO_UNIT: u8 = 0x01;
pub const SCSIOP_REQUEST_SENSE: u8 = 0x03;
pub const SCSIOP_FORMAT_UNIT: u8 = 0x04;
pub const SCSIOP_READ6: u8 = 0x08;
pub const SCSIOP_WRITE6: u8 = 0x0A;
pub const SCSIOP_SEEK6: u8 = 0x0B;
pub const SCSIOP_INQUIRY: u8 = 0x12;
pub const SCSIOP_MODE_SELECT: u8 = 0x15;
pub const SCSIOP_RESERVE_UNIT: u8 = 0x16;
pub const SCSIOP_RELEASE_UNIT: u8 = 0x17;
pub const SCSIOP_MODE_SENSE: u8 = 0x1A;
pub const SCSIOP_START_STOP_UNIT: u8 = 0x1B;
pub const SCSIOP_MEDIUM_REMOVAL: u8 = 0x1E;
pub const SCSIOP_READ_CAPACITY: u8 = 0x25;
pub const SCSIOP_READ: u8 = 0x28;
pub const SCSIOP_WRITE: u8 = 0x2A;
pub const SCSIOP_SEEK: u8 = 0x2B;
pub const SCSIOP_WRITE_VERIFY: u8 = 0x2E;
pub const SCSIOP_VERIFY: u8 = 0x2F;
pub const SCSIOP_SYNCHRONIZE_CACHE: u8 = 0x35;
pub const SCSIOP_READ_SUB_CHANNEL: u8 = 0x42;
pub const SCSIOP_READ_TOC: u8 = 0x43;
pub const SCSIOP_MODE_SELECT10: u8 = 0x55;
pub const SCSIOP_MODE_SENSE10: u8 = 0x5A;
pub const SCSIOP_LOAD_UNLOAD_SLOT: u8 = 0xA6;
pub const SCSIOP_MECHANISM_STATUS: u8 = 0xBD;
pub const SCSIOP_READ_CD: u8 = 0xBE;

// Inquiry device types
pub const DIRECT_ACCESS_DEVICE: u8 = 0x00;
pub const SEQUENTIAL_ACCESS_DEVICE: u8 = 0x01;
pub const WRITE_ONCE_READ_MULTIPLE_DEVICE: u8 = 0x04;
pub const READ_ONLY_DIRECT_ACCESS_DEVICE: u8 = 0x05;
pub const OPTICAL_DEVICE: u8 = 0x07;
pub const MEDIUM_CHANGER: u8 = 0x08;

// SCSI sense keys
pub const SCSI_SENSE_NO_SENSE: u8 = 0x00;
pub const SCSI_SENSE_RECOVERED_ERROR: u8 = 0x01;
pub const SCSI_SENSE_NOT_READY: u8 = 0x02;
pub const SCSI_SENSE_MEDIUM_ERROR: u8 = 0x03;
pub const SCSI_SENSE_HARDWARE_ERROR: u8 = 0x04;
pub const SCSI_SENSE_ILLEGAL_REQUEST: u8 = 0x05;
pub const SCSI_SENSE_UNIT_ATTENTION: u8 = 0x06;
pub const SCSI_SENSE_DATA_PROTECT: u8 = 0x07;
pub const SCSI_SENSE_ABORTED_COMMAND: u8 = 0x0B;

// Additional sense codes
pub const SCSI_ADSENSE_NO_SENSE: u8 = 0x00;
pub const SCSI_ADSENSE_TRACK_ERROR: u8 = 0x14;
pub const SCSI_ADSENSE_SEEK_ERROR: u8 = 0x15;
pub const SCSI_ADSENSE_ILLEGAL_COMMAND: u8 = 0x20;
pub const SCSI_ADSENSE_ILLEGAL_BLOCK: u8 = 0x21;
pub const SCSI_ADSENSE_INVALID_CDB: u8 = 0x24;
pub const SCSI_ADSENSE_INVALID_LUN: u8 = 0x25;
pub const SCSI_ADWRITE_PROTECT: u8 = 0x27;
pub const SCSI_ADSENSE_MEDIUM_CHANGED: u8 = 0x28;
pub const SCSI_ADSENSE_BUS_RESET: u8 = 0x29;
pub const SCSI_ADSENSE_NO_MEDIA_IN_DEVICE: u8 = 0x3A;

pub const INQUIRYDATABUFFERSIZE: usize = 36;
pub const SENSE_BUFFER_SIZE: usize = 18;

#[repr(i32)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DMA_WIDTH {
	Width8Bits = 0,
	Width16Bits = 1,
	Width32Bits = 2,
	MaximumDmaWidth = 3,
}

#[repr(i32)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DMA_SPEED {
	Compatible = 0,
	TypeA = 1,
	TypeB = 2,
	TypeC = 3,
	MaximumDmaSpeed = 4,
}

#[repr(i32)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SCSI_NOTIFICATION_TYPE {
	RequestComplete = 0,
	NextRequest = 1,
	NextLuRequest = 2,
	ResetDetected = 3,
	CallDisableInterrupts = 4,
	CallEnableInterrupts = 5,
	RequestTimerCall = 6,
}

// Verified against NT 4.0 PowerPC srb.h: sizeof = 16, align = 8.
#[repr(C, align(8))]
#[derive(Clone, Copy, Default)]
pub struct ACCESS_RANGE {
	pub range_start: SCSI_PHYSICAL_ADDRESS,
	pub range_length: u32,
	pub range_in_memory: BOOLEAN,
	pub _pad: [u8; 3],
}

// Verified against NT 4.0 PowerPC srb.h: sizeof = 64, align = 4.
#[repr(C)]
#[derive(Clone, Copy)]
pub struct SCSI_REQUEST_BLOCK {
	pub length: u16,
	pub function: u8,
	pub srb_status: u8,
	pub scsi_status: u8,
	pub path_id: u8,
	pub target_id: u8,
	pub lun: u8,
	pub queue_tag: u8,
	pub queue_action: u8,
	pub cdb_length: u8,
	pub sense_info_buffer_length: u8,
	pub srb_flags: u32,
	pub data_transfer_length: u32,
	pub timeout_value: u32,
	pub data_buffer: *mut c_void,
	pub sense_info_buffer: *mut c_void,
	pub next_srb: *mut SCSI_REQUEST_BLOCK,
	pub original_request: *mut c_void,
	pub srb_extension: *mut c_void,
	pub queue_sort_key: u32,
	pub cdb: [u8; 16],
}

// Verified against NT 4.0 PowerPC srb.h: sizeof = 136, align = 4.
#[repr(C)]
pub struct PORT_CONFIGURATION_INFORMATION {
	pub length: u32,
	pub system_io_bus_number: u32,
	pub adapter_interface_type: INTERFACE_TYPE,
	pub bus_interrupt_level: u32,
	pub bus_interrupt_vector: u32,
	pub interrupt_mode: KINTERRUPT_MODE,
	pub maximum_transfer_length: u32,
	pub number_of_physical_breaks: u32,
	pub dma_channel: u32,
	pub dma_port: u32,
	pub dma_width: DMA_WIDTH,
	pub dma_speed: DMA_SPEED,
	pub alignment_mask: u32,
	pub number_of_access_ranges: u32,
	pub access_ranges: *mut ACCESS_RANGE,
	pub reserved: *mut c_void,
	pub number_of_buses: u8,
	pub initiator_bus_id: [CCHAR; 8],
	pub scatter_gather: BOOLEAN,
	pub master: BOOLEAN,
	pub caches_data: BOOLEAN,
	pub adapter_scans_down: BOOLEAN,
	pub atdisk_primary_claimed: BOOLEAN,
	pub atdisk_secondary_claimed: BOOLEAN,
	pub dma_32bit_addresses: BOOLEAN,
	pub demand_mode: BOOLEAN,
	pub map_buffers: BOOLEAN,
	pub need_physical_addresses: BOOLEAN,
	pub tagged_queuing: BOOLEAN,
	pub auto_request_sense: BOOLEAN,
	pub multiple_request_per_lu: BOOLEAN,
	pub receive_event: BOOLEAN,
	pub real_mode_initialized: BOOLEAN,
	pub buffer_access_scsi_port_controlled: BOOLEAN,
	pub maximum_number_of_targets: u8,
	pub reserved_uchars: [u8; 2],
	pub slot_number: u32,
	pub bus_interrupt_level2: u32,
	pub bus_interrupt_vector2: u32,
	pub interrupt_mode2: KINTERRUPT_MODE,
	pub dma_channel2: u32,
	pub dma_port2: u32,
	pub dma_width2: DMA_WIDTH,
	pub dma_speed2: DMA_SPEED,
	pub device_extension_size: u32,
	pub specific_lu_extension_size: u32,
	pub srb_extension_size: u32,
}

pub type PHW_INITIALIZE = extern "C" fn(device_extension: *mut c_void) -> BOOLEAN;
pub type PHW_STARTIO =
	extern "C" fn(device_extension: *mut c_void, srb: *mut SCSI_REQUEST_BLOCK) -> BOOLEAN;
pub type PHW_INTERRUPT = extern "C" fn(device_extension: *mut c_void) -> BOOLEAN;
pub type PHW_TIMER = extern "C" fn(device_extension: *mut c_void);
pub type PHW_DMA_STARTED = extern "C" fn(device_extension: *mut c_void);
pub type PHW_FIND_ADAPTER = extern "C" fn(
	device_extension: *mut c_void,
	hw_context: *mut c_void,
	bus_information: *mut c_void,
	argument_string: *const u8,
	config_info: *mut PORT_CONFIGURATION_INFORMATION,
	again: *mut BOOLEAN,
) -> u32;
pub type PHW_RESET_BUS = extern "C" fn(device_extension: *mut c_void, path_id: u32) -> BOOLEAN;
pub type PHW_ADAPTER_STATE = extern "C" fn(
	device_extension: *mut c_void,
	context: *mut c_void,
	save_state: BOOLEAN,
) -> BOOLEAN;

// Verified against NT 4.0 PowerPC srb.h: sizeof = 76, align = 4.
#[repr(C)]
pub struct HW_INITIALIZATION_DATA {
	pub hw_initialization_data_size: u32,
	pub adapter_interface_type: INTERFACE_TYPE,
	pub hw_initialize: Option<PHW_INITIALIZE>,
	pub hw_start_io: Option<PHW_STARTIO>,
	pub hw_interrupt: Option<PHW_INTERRUPT>,
	pub hw_find_adapter: Option<PHW_FIND_ADAPTER>,
	pub hw_reset_bus: Option<PHW_RESET_BUS>,
	pub hw_dma_started: Option<PHW_DMA_STARTED>,
	pub hw_adapter_state: Option<PHW_ADAPTER_STATE>,
	pub device_extension_size: u32,
	pub specific_lu_extension_size: u32,
	pub srb_extension_size: u32,
	pub number_of_access_ranges: u32,
	pub reserved: *mut c_void,
	pub map_buffers: BOOLEAN,
	pub need_physical_addresses: BOOLEAN,
	pub tagged_queuing: BOOLEAN,
	pub auto_request_sense: BOOLEAN,
	pub multiple_request_per_lu: BOOLEAN,
	pub receive_event: BOOLEAN,
	pub vendor_id_length: u16,
	pub vendor_id: *const c_void,
	pub reserved_ushort: u16,
	pub device_id_length: u16,
	pub device_id: *const c_void,
}

#[cfg(target_pointer_width = "32")]
const _: () = {
	assert!(core::mem::size_of::<ACCESS_RANGE>() == 16);
	assert!(core::mem::size_of::<SCSI_REQUEST_BLOCK>() == 64);
	assert!(core::mem::size_of::<PORT_CONFIGURATION_INFORMATION>() == 136);
	assert!(core::mem::size_of::<HW_INITIALIZATION_DATA>() == 76);
};

unsafe extern "C" {
	pub fn ScsiPortInitialize(
		argument1: *mut c_void,
		argument2: *mut c_void,
		hw_initialization_data: *mut HW_INITIALIZATION_DATA,
		hw_context: *mut c_void,
	) -> u32;

	pub fn ScsiPortGetDeviceBase(
		hw_device_extension: *mut c_void,
		bus_type: INTERFACE_TYPE,
		system_io_bus_number: u32,
		io_address: SCSI_PHYSICAL_ADDRESS,
		number_of_bytes: u32,
		in_io_space: BOOLEAN,
	) -> *mut c_void;

	pub fn ScsiPortFreeDeviceBase(hw_device_extension: *mut c_void, mapped_address: *mut c_void);

	pub fn ScsiPortNotification(
		notification_type: SCSI_NOTIFICATION_TYPE,
		hw_device_extension: *mut c_void,
		...
	);

	pub fn ScsiPortCompleteRequest(
		hw_device_extension: *mut c_void,
		path_id: u8,
		target_id: u8,
		lun: u8,
		srb_status: u8,
	);

	pub fn ScsiPortLogError(
		hw_device_extension: *mut c_void,
		srb: *mut SCSI_REQUEST_BLOCK,
		path_id: u8,
		target_id: u8,
		lun: u8,
		error_code: u32,
		unique_id: u32,
	);

	pub fn ScsiPortStallExecution(delay_us: u32);
}
