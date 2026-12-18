// SPDX-License-Identifier: GPL-2.0-only
//! NT 4.0 PowerPC NDIS 4.0 virtual Ethernet miniport driver for WireGuard
//! (`wgdrv.sys`).
//!
//! Exposes a standard `802.3` network adapter to `TCPIP.SYS` and a buffered
//! control device (`\Device\WireGuard` / `\DosDevices\WireGuard`) to
//! `wghelper.exe`. All WireGuard cryptography and UDP networking stay in user
//! mode.
#![no_std]
#![no_main]

extern crate alloc;

mod ndis;
mod queue;

use alloc::boxed::Box;
use core::{
	cell::UnsafeCell,
	ffi::c_void,
	mem::size_of,
	ptr, slice,
	sync::atomic::{AtomicBool, AtomicPtr, AtomicU32, Ordering},
};

use nt4_drv::{
	NtUnicodeString, PoolAllocator, dbg_println,
	sys::{
		DEVICE_OBJECT, DO_BUFFERED_IO, DRIVER_DISPATCH, DRIVER_OBJECT, IO_NO_INCREMENT,
		IO_STATUS_BLOCK, IRP, IRP_MJ_CLOSE, IRP_MJ_CREATE, IRP_MJ_DEVICE_CONTROL, IoCreateDevice,
		IoCreateSymbolicLink, IoDeleteDevice, IoDeleteSymbolicLink, IofCompleteRequest, NT_SUCCESS,
		NTSTATUS, OFF_DEVICE_FLAGS, OFF_DRIVER_MAJOR_FUNCTION, OFF_IOSTACK_IOCTL_CODE,
		OFF_IOSTACK_IOCTL_IN_LEN, OFF_IOSTACK_IOCTL_OUT_LEN, OFF_IRP_CUR_STACK, OFF_IRP_IO_STATUS,
		OFF_IRP_SYSTEM_BUFFER, STATUS_BUFFER_TOO_SMALL, STATUS_INVALID_DEVICE_REQUEST,
		STATUS_INVALID_PARAMETER, STATUS_SUCCESS, UNICODE_STRING,
	},
};
use wg_ipc::{
	CTL_DEVICE_DOS_PATH, CTL_DEVICE_NT_PATH, ETH_HEADER_LEN, FILE_DEVICE_WIREGUARD,
	IOCTL_WG_GET_STATS, IOCTL_WG_READ_FRAME, IOCTL_WG_SET_LINK_STATUS, IOCTL_WG_WRITE_FRAME,
	LOCAL_MAC, MAX_FRAME_SIZE, WG_MTU, WgLinkStatus, WgStats,
};

use crate::{
	ndis::{
		EthFilterDprIndicateReceive, EthFilterDprIndicateReceiveComplete,
		NDIS_MAC_OPTION_COPY_LOOKAHEAD_DATA, NDIS_MAC_OPTION_NO_LOOPBACK,
		NDIS_MAC_OPTION_RECEIVE_SERIALIZED, NDIS_MAC_OPTION_TRANSFERS_NOT_PEND, NDIS_MEDIUM_802_3,
		NDIS_STATUS_FAILURE, NDIS_STATUS_INVALID_LENGTH, NDIS_STATUS_INVALID_OID,
		NDIS_STATUS_MEDIA_CONNECT, NDIS_STATUS_MEDIA_DISCONNECT, NDIS_STATUS_SUCCESS,
		Ndis40MiniportCharacteristics, NdisAcquireSpinLock, NdisAllocateSpinLock, NdisHandle,
		NdisInitializeWrapper, NdisMCancelTimer, NdisMIndicateStatus, NdisMIndicateStatusComplete,
		NdisMInitializeTimer, NdisMRegisterMiniport, NdisMSetAttributes, NdisMSetPeriodicTimer,
		NdisMedium, NdisMiniportTimer, NdisOid, NdisReleaseSpinLock, NdisSpinLock, NdisStatus,
		OID_802_3_CURRENT_ADDRESS, OID_802_3_MAXIMUM_LIST_SIZE, OID_802_3_MULTICAST_LIST,
		OID_802_3_PERMANENT_ADDRESS, OID_802_3_RCV_ERROR_ALIGNMENT, OID_802_3_XMIT_MORE_COLLISIONS,
		OID_802_3_XMIT_ONE_COLLISION, OID_GEN_CURRENT_LOOKAHEAD, OID_GEN_CURRENT_PACKET_FILTER,
		OID_GEN_DRIVER_VERSION, OID_GEN_HARDWARE_STATUS, OID_GEN_LINK_SPEED, OID_GEN_MAC_OPTIONS,
		OID_GEN_MAXIMUM_FRAME_SIZE, OID_GEN_MAXIMUM_LOOKAHEAD, OID_GEN_MAXIMUM_SEND_PACKETS,
		OID_GEN_MAXIMUM_TOTAL_SIZE, OID_GEN_MEDIA_CONNECT_STATUS, OID_GEN_MEDIA_IN_USE,
		OID_GEN_MEDIA_SUPPORTED, OID_GEN_RCV_ERROR, OID_GEN_RCV_NO_BUFFER, OID_GEN_RCV_OK,
		OID_GEN_RECEIVE_BLOCK_SIZE, OID_GEN_RECEIVE_BUFFER_SPACE, OID_GEN_SUPPORTED_LIST,
		OID_GEN_TRANSMIT_BLOCK_SIZE, OID_GEN_TRANSMIT_BUFFER_SPACE, OID_GEN_VENDOR_DESCRIPTION,
		OID_GEN_VENDOR_DRIVER_VERSION, OID_GEN_VENDOR_ID, OID_GEN_XMIT_ERROR, OID_GEN_XMIT_OK,
		copy_packet_to_buf, miniport_eth_db, ndis_to_ntstatus,
	},
	queue::FrameRing,
};

#[global_allocator]
static ALLOC: PoolAllocator = PoolAllocator::new(*b"WgDr");

#[panic_handler]
fn panic_handler(info: &core::panic::PanicInfo<'_>) -> ! {
	dbg_println!("[wgdrv] PANIC: {}", info);
	loop {
		core::hint::spin_loop();
	}
}

const SUPPORTED_OIDS: &[NdisOid] = &[
	OID_GEN_SUPPORTED_LIST,
	OID_GEN_HARDWARE_STATUS,
	OID_GEN_MEDIA_SUPPORTED,
	OID_GEN_MEDIA_IN_USE,
	OID_GEN_MAXIMUM_LOOKAHEAD,
	OID_GEN_MAXIMUM_FRAME_SIZE,
	OID_GEN_LINK_SPEED,
	OID_GEN_TRANSMIT_BUFFER_SPACE,
	OID_GEN_RECEIVE_BUFFER_SPACE,
	OID_GEN_TRANSMIT_BLOCK_SIZE,
	OID_GEN_RECEIVE_BLOCK_SIZE,
	OID_GEN_VENDOR_ID,
	OID_GEN_VENDOR_DESCRIPTION,
	OID_GEN_CURRENT_PACKET_FILTER,
	OID_GEN_CURRENT_LOOKAHEAD,
	OID_GEN_DRIVER_VERSION,
	OID_GEN_MAXIMUM_TOTAL_SIZE,
	OID_GEN_MAC_OPTIONS,
	OID_GEN_MEDIA_CONNECT_STATUS,
	OID_GEN_MAXIMUM_SEND_PACKETS,
	OID_GEN_VENDOR_DRIVER_VERSION,
	OID_GEN_XMIT_OK,
	OID_GEN_RCV_OK,
	OID_GEN_XMIT_ERROR,
	OID_GEN_RCV_ERROR,
	OID_GEN_RCV_NO_BUFFER,
	OID_802_3_PERMANENT_ADDRESS,
	OID_802_3_CURRENT_ADDRESS,
	OID_802_3_MULTICAST_LIST,
	OID_802_3_MAXIMUM_LIST_SIZE,
	OID_802_3_RCV_ERROR_ALIGNMENT,
	OID_802_3_XMIT_ONE_COLLISION,
	OID_802_3_XMIT_MORE_COLLISIONS,
];

const VENDOR_DESC: &[u8] = b"maciNTosh WireGuard Virtual Adapter\0";

struct WgAdapter {
	miniport_handle: AtomicPtr<c_void>,
	ctl_device: AtomicPtr<DEVICE_OBJECT>,
	ctl_dos_link: UnsafeCell<Option<NtUnicodeString>>,
	rx_timer: UnsafeCell<NdisMiniportTimer>,
	rx_timer_active: AtomicBool,
	tx_lock: UnsafeCell<NdisSpinLock>,
	rx_lock: UnsafeCell<NdisSpinLock>,
	tx_queue: UnsafeCell<FrameRing>,
	rx_queue: UnsafeCell<FrameRing>,
	packet_filter: AtomicU32,
	lookahead: AtomicU32,
	connected: AtomicBool,
	tx_frames: AtomicU32,
	rx_frames: AtomicU32,
	tx_dropped: AtomicU32,
	rx_dropped: AtomicU32,
}

unsafe impl Send for WgAdapter {}
unsafe impl Sync for WgAdapter {}

static ADAPTER_STATE: AtomicPtr<WgAdapter> = AtomicPtr::new(ptr::null_mut());

fn adapter() -> Option<&'static WgAdapter> {
	let p = ADAPTER_STATE.load(Ordering::Acquire);
	if p.is_null() {
		None
	} else {
		Some(unsafe { &*p })
	}
}

#[inline]
unsafe fn irp_complete(irp: *mut IRP, status: NTSTATUS, info: usize) {
	unsafe {
		let iosb = irp.cast::<u8>().add(OFF_IRP_IO_STATUS).cast::<IO_STATUS_BLOCK>();
		(*iosb).status = status;
		(*iosb).information = info;
		IofCompleteRequest(irp, IO_NO_INCREMENT);
	}
}

#[inline]
unsafe fn irp_stack(irp: *mut IRP) -> *mut u8 {
	unsafe { core::ptr::read(irp.cast::<u8>().add(OFF_IRP_CUR_STACK).cast::<*mut u8>()) }
}

#[inline]
unsafe fn irp_system_buffer(irp: *mut IRP) -> *mut u8 {
	unsafe { core::ptr::read(irp.cast::<u8>().add(OFF_IRP_SYSTEM_BUFFER).cast::<*mut u8>()) }
}

unsafe extern "system" fn mp_check_for_hang(_ctx: NdisHandle) -> u8 {
	0
}

unsafe extern "system" fn mp_disable_interrupt(_ctx: NdisHandle) {}
unsafe extern "system" fn mp_enable_interrupt(_ctx: NdisHandle) {}
unsafe extern "system" fn mp_handle_interrupt(_ctx: NdisHandle) {}

unsafe extern "system" fn mp_isr(
	recognized: *mut u8,
	queue_dpc: *mut u8,
	_ctx: NdisHandle,
) {
	unsafe {
		*recognized = 0;
		*queue_dpc = 0;
	}
}

unsafe extern "system" fn mp_reset(addressing_reset: *mut u8, _ctx: NdisHandle) -> NdisStatus {
	unsafe { *addressing_reset = 0 };
	NDIS_STATUS_SUCCESS
}

unsafe extern "system" fn mp_transfer_data(
	_packet: *mut c_void,
	bytes_transferred: *mut u32,
	_ctx: NdisHandle,
	_rx_ctx: NdisHandle,
	_byte_offset: u32,
	_bytes_to_transfer: u32,
) -> NdisStatus {
	unsafe { *bytes_transferred = 0 };
	NDIS_STATUS_SUCCESS
}

unsafe extern "system" fn rx_timer_dpc(
	_dpc: *mut c_void,
	ctx: *mut c_void,
	_arg1: *mut c_void,
	_arg2: *mut c_void,
) {
	let Some(state) = adapter() else { return };
	let _ = ctx;
	let handle = state.miniport_handle.load(Ordering::Acquire);
	if handle.is_null() {
		return;
	}
	let eth_db = unsafe { miniport_eth_db(handle) };
	if eth_db.is_null() {
		return;
	}

	let mut frame = [0u8; MAX_FRAME_SIZE];
	let mut indicated = false;
	for _ in 0..8 {
		let len = unsafe {
			NdisAcquireSpinLock(state.rx_lock.get());
			let res = (*state.rx_queue.get()).pop(&mut frame);
			NdisReleaseSpinLock(state.rx_lock.get());
			res
		};
		let Some(len) = len else { break };
		if len < ETH_HEADER_LEN {
			continue;
		}
		indicated = true;
		let payload_len = (len - ETH_HEADER_LEN) as u32;
		unsafe {
			EthFilterDprIndicateReceive(
				eth_db,
				handle,
				frame.as_ptr(),
				frame.as_ptr(),
				ETH_HEADER_LEN as u32,
				frame.as_ptr().add(ETH_HEADER_LEN),
				payload_len,
				payload_len,
			);
		}
	}
	if indicated {
		unsafe { EthFilterDprIndicateReceiveComplete(eth_db) };
	}
}

unsafe extern "system" fn mp_initialize(
	open_error_status: *mut NdisStatus,
	selected_medium_index: *mut u32,
	medium_array: *const NdisMedium,
	medium_array_size: u32,
	miniport_adapter_handle: NdisHandle,
	_config_ctx: NdisHandle,
) -> NdisStatus {
	let Some(state) = adapter() else {
		return NDIS_STATUS_FAILURE;
	};
	let media = unsafe { slice::from_raw_parts(medium_array, medium_array_size as usize) };
	let Some(idx) = media.iter().position(|&m| m == NDIS_MEDIUM_802_3) else {
		unsafe { *open_error_status = NDIS_STATUS_FAILURE };
		return NDIS_STATUS_FAILURE;
	};
	unsafe { *selected_medium_index = idx as u32 };

	state.miniport_handle.store(miniport_adapter_handle, Ordering::Release);
	unsafe {
		NdisMSetAttributes(
			miniport_adapter_handle,
			(state as *const WgAdapter).cast_mut().cast(),
			0, // not bus master
			0, // NdisInterfaceInternal
		);
		NdisMInitializeTimer(
			state.rx_timer.get(),
			miniport_adapter_handle,
			Some(rx_timer_dpc),
			(state as *const WgAdapter).cast_mut().cast(),
		);
		NdisMSetPeriodicTimer(state.rx_timer.get(), 10);
	}
	state.rx_timer_active.store(true, Ordering::Release);
	dbg_println!("[wgdrv] MiniportInitialize complete");
	NDIS_STATUS_SUCCESS
}

unsafe extern "system" fn mp_halt(_ctx: NdisHandle) {
	if let Some(state) = adapter() {
		if state.rx_timer_active.swap(false, Ordering::AcqRel) {
			let mut cancelled = 0u8;
			unsafe { NdisMCancelTimer(state.rx_timer.get(), &mut cancelled) };
		}
		state.miniport_handle.store(ptr::null_mut(), Ordering::Release);
		if let Some(link) = unsafe { (*state.ctl_dos_link.get()).take() } {
			let raw = link.as_raw();
			unsafe { IoDeleteSymbolicLink(&raw) };
		}
		let dev = state.ctl_device.swap(ptr::null_mut(), Ordering::AcqRel);
		if !dev.is_null() {
			unsafe { IoDeleteDevice(dev) };
		}
	}
	dbg_println!("[wgdrv] MiniportHalt complete");
}

unsafe extern "system" fn mp_send(_ctx: NdisHandle, packet: *mut c_void, _flags: u32) -> NdisStatus {
	let Some(state) = adapter() else {
		return NDIS_STATUS_FAILURE;
	};
	let mut frame = [0u8; MAX_FRAME_SIZE];
	let len = unsafe { copy_packet_to_buf(packet, &mut frame) };
	if len < ETH_HEADER_LEN {
		state.tx_dropped.fetch_add(1, Ordering::Relaxed);
		return NDIS_STATUS_SUCCESS;
	}
	let pushed = unsafe {
		NdisAcquireSpinLock(state.tx_lock.get());
		let ok = (*state.tx_queue.get()).push(&frame[..len]);
		NdisReleaseSpinLock(state.tx_lock.get());
		ok
	};
	if pushed {
		state.tx_frames.fetch_add(1, Ordering::Relaxed);
	} else {
		state.tx_dropped.fetch_add(1, Ordering::Relaxed);
	}
	NDIS_STATUS_SUCCESS
}

unsafe fn write_oid_bytes(
	src: &[u8],
	dst: *mut c_void,
	dst_len: u32,
	bytes_written: *mut u32,
	bytes_needed: *mut u32,
) -> NdisStatus {
	if (dst_len as usize) < src.len() {
		unsafe {
			*bytes_needed = src.len() as u32;
			*bytes_written = 0;
		}
		return NDIS_STATUS_INVALID_LENGTH;
	}
	unsafe {
		ptr::copy_nonoverlapping(src.as_ptr(), dst.cast::<u8>(), src.len());
		*bytes_written = src.len() as u32;
		*bytes_needed = 0;
	}
	NDIS_STATUS_SUCCESS
}

unsafe extern "system" fn mp_query_info(
	_ctx: NdisHandle,
	oid: NdisOid,
	buf: *mut c_void,
	buf_len: u32,
	bytes_written: *mut u32,
	bytes_needed: *mut u32,
) -> NdisStatus {
	let Some(state) = adapter() else {
		return NDIS_STATUS_FAILURE;
	};
	let u32_val = |v: u32| v.to_le_bytes();
	let write_u32 = |v: u32| unsafe {
		write_oid_bytes(&u32_val(v), buf, buf_len, bytes_written, bytes_needed)
	};

	match oid {
		OID_GEN_SUPPORTED_LIST => {
			let bytes = unsafe {
				slice::from_raw_parts(
					SUPPORTED_OIDS.as_ptr().cast::<u8>(),
					size_of::<NdisOid>() * SUPPORTED_OIDS.len(),
				)
			};
			unsafe { write_oid_bytes(bytes, buf, buf_len, bytes_written, bytes_needed) }
		}
		OID_GEN_HARDWARE_STATUS => write_u32(0), // NdisHardwareStatusReady
		OID_GEN_MEDIA_SUPPORTED | OID_GEN_MEDIA_IN_USE => write_u32(NDIS_MEDIUM_802_3),
		OID_GEN_MAXIMUM_LOOKAHEAD | OID_GEN_MAXIMUM_FRAME_SIZE => write_u32(WG_MTU as u32),
		OID_GEN_TRANSMIT_BLOCK_SIZE | OID_GEN_RECEIVE_BLOCK_SIZE => write_u32(MAX_FRAME_SIZE as u32),
		OID_GEN_MAXIMUM_TOTAL_SIZE => write_u32((ETH_HEADER_LEN + WG_MTU) as u32),
		OID_GEN_TRANSMIT_BUFFER_SPACE | OID_GEN_RECEIVE_BUFFER_SPACE => {
			write_u32((MAX_FRAME_SIZE * 16) as u32)
		}
		OID_GEN_LINK_SPEED => write_u32(1_000_000), // 100 Mbps nominal (units of 100 bps)
		OID_GEN_VENDOR_ID => unsafe {
			write_oid_bytes(&[0x02, 0x57, 0x47, 0x00], buf, buf_len, bytes_written, bytes_needed)
		},
		OID_GEN_VENDOR_DESCRIPTION => unsafe {
			write_oid_bytes(VENDOR_DESC, buf, buf_len, bytes_written, bytes_needed)
		},
		OID_GEN_CURRENT_PACKET_FILTER => write_u32(state.packet_filter.load(Ordering::Relaxed)),
		OID_GEN_CURRENT_LOOKAHEAD => write_u32(state.lookahead.load(Ordering::Relaxed)),
		OID_GEN_DRIVER_VERSION => unsafe {
			let v = 0x0400u16.to_le_bytes();
			write_oid_bytes(&v, buf, buf_len, bytes_written, bytes_needed)
		},
		OID_GEN_MAC_OPTIONS => write_u32(
			NDIS_MAC_OPTION_COPY_LOOKAHEAD_DATA
				| NDIS_MAC_OPTION_RECEIVE_SERIALIZED
				| NDIS_MAC_OPTION_TRANSFERS_NOT_PEND
				| NDIS_MAC_OPTION_NO_LOOPBACK,
		),
		OID_GEN_MEDIA_CONNECT_STATUS => write_u32(u32::from(!state.connected.load(Ordering::Relaxed))),
		OID_GEN_MAXIMUM_SEND_PACKETS => write_u32(1),
		OID_GEN_VENDOR_DRIVER_VERSION => write_u32(0x0001_0000),
		OID_GEN_XMIT_OK => write_u32(state.tx_frames.load(Ordering::Relaxed)),
		OID_GEN_RCV_OK => write_u32(state.rx_frames.load(Ordering::Relaxed)),
		OID_GEN_XMIT_ERROR => write_u32(state.tx_dropped.load(Ordering::Relaxed)),
		OID_GEN_RCV_ERROR | OID_GEN_RCV_NO_BUFFER => write_u32(state.rx_dropped.load(Ordering::Relaxed)),
		OID_802_3_PERMANENT_ADDRESS | OID_802_3_CURRENT_ADDRESS => unsafe {
			write_oid_bytes(&LOCAL_MAC, buf, buf_len, bytes_written, bytes_needed)
		},
		OID_802_3_MAXIMUM_LIST_SIZE => write_u32(32),
		OID_802_3_RCV_ERROR_ALIGNMENT
		| OID_802_3_XMIT_ONE_COLLISION
		| OID_802_3_XMIT_MORE_COLLISIONS => write_u32(0),
		_ => NDIS_STATUS_INVALID_OID,
	}
}

unsafe extern "system" fn mp_set_info(
	_ctx: NdisHandle,
	oid: NdisOid,
	buf: *const c_void,
	buf_len: u32,
	bytes_read: *mut u32,
	bytes_needed: *mut u32,
) -> NdisStatus {
	let Some(state) = adapter() else {
		return NDIS_STATUS_FAILURE;
	};
	match oid {
		OID_GEN_CURRENT_PACKET_FILTER => {
			if buf_len < 4 {
				unsafe { *bytes_needed = 4 };
				return NDIS_STATUS_INVALID_LENGTH;
			}
			let val = unsafe { ptr::read_unaligned(buf.cast::<u32>()) };
			state.packet_filter.store(val, Ordering::Relaxed);
			unsafe { *bytes_read = 4 };
			NDIS_STATUS_SUCCESS
		}
		OID_GEN_CURRENT_LOOKAHEAD => {
			if buf_len < 4 {
				unsafe { *bytes_needed = 4 };
				return NDIS_STATUS_INVALID_LENGTH;
			}
			let val = unsafe { ptr::read_unaligned(buf.cast::<u32>()) };
			state.lookahead.store(val, Ordering::Relaxed);
			unsafe { *bytes_read = 4 };
			NDIS_STATUS_SUCCESS
		}
		OID_802_3_MULTICAST_LIST => {
			unsafe { *bytes_read = buf_len };
			NDIS_STATUS_SUCCESS
		}
		_ => NDIS_STATUS_INVALID_OID,
	}
}

extern "C" fn ctl_create_close(_dev: *mut DEVICE_OBJECT, irp: *mut IRP) -> NTSTATUS {
	unsafe { irp_complete(irp, STATUS_SUCCESS, 0) };
	STATUS_SUCCESS
}

extern "C" fn ctl_device_control(_dev: *mut DEVICE_OBJECT, irp: *mut IRP) -> NTSTATUS {
	let Some(state) = adapter() else {
		unsafe { irp_complete(irp, STATUS_INVALID_DEVICE_REQUEST, 0) };
		return STATUS_INVALID_DEVICE_REQUEST;
	};
	let stack = unsafe { irp_stack(irp) };
	let ioctl = unsafe { ptr::read_unaligned(stack.add(OFF_IOSTACK_IOCTL_CODE).cast::<u32>()) };
	let in_len = unsafe { ptr::read_unaligned(stack.add(OFF_IOSTACK_IOCTL_IN_LEN).cast::<u32>()) } as usize;
	let out_len = unsafe { ptr::read_unaligned(stack.add(OFF_IOSTACK_IOCTL_OUT_LEN).cast::<u32>()) } as usize;
	let sys_buf = unsafe { irp_system_buffer(irp) };

	let (status, info) = match ioctl {
		IOCTL_WG_READ_FRAME => {
			if out_len < MAX_FRAME_SIZE || sys_buf.is_null() {
				(STATUS_BUFFER_TOO_SMALL, 0)
			} else {
				let out = unsafe { slice::from_raw_parts_mut(sys_buf, out_len) };
				let n = unsafe {
					NdisAcquireSpinLock(state.tx_lock.get());
					let popped = (*state.tx_queue.get()).pop(out).unwrap_or(0);
					NdisReleaseSpinLock(state.tx_lock.get());
					popped
				};
				(STATUS_SUCCESS, n)
			}
		}
		IOCTL_WG_WRITE_FRAME => {
			if !(ETH_HEADER_LEN..=MAX_FRAME_SIZE).contains(&in_len) || sys_buf.is_null() {
				(STATUS_INVALID_PARAMETER, 0)
			} else {
				let frame = unsafe { slice::from_raw_parts(sys_buf, in_len) };
				let pushed = unsafe {
					NdisAcquireSpinLock(state.rx_lock.get());
					let ok = (*state.rx_queue.get()).push(frame);
					NdisReleaseSpinLock(state.rx_lock.get());
					ok
				};
				if pushed {
					state.rx_frames.fetch_add(1, Ordering::Relaxed);
				} else {
					state.rx_dropped.fetch_add(1, Ordering::Relaxed);
				}
				(STATUS_SUCCESS, 0)
			}
		}
		IOCTL_WG_SET_LINK_STATUS => {
			if in_len < size_of::<WgLinkStatus>() || sys_buf.is_null() {
				(STATUS_BUFFER_TOO_SMALL, 0)
			} else {
				let st = unsafe { ptr::read_unaligned(sys_buf.cast::<WgLinkStatus>()) };
				let connected = st.connected != 0;
				state.connected.store(connected, Ordering::Release);
				let handle = state.miniport_handle.load(Ordering::Acquire);
				if !handle.is_null() {
					let ind = if connected {
						NDIS_STATUS_MEDIA_CONNECT
					} else {
						NDIS_STATUS_MEDIA_DISCONNECT
					};
					unsafe {
						NdisMIndicateStatus(handle, ind, ptr::null_mut(), 0);
						NdisMIndicateStatusComplete(handle);
					}
				}
				(STATUS_SUCCESS, 0)
			}
		}
		IOCTL_WG_GET_STATS => {
			if out_len < size_of::<WgStats>() || sys_buf.is_null() {
				(STATUS_BUFFER_TOO_SMALL, 0)
			} else {
				let stats = WgStats {
					tx_frames: state.tx_frames.load(Ordering::Relaxed),
					rx_frames: state.rx_frames.load(Ordering::Relaxed),
					tx_dropped: state.tx_dropped.load(Ordering::Relaxed),
					rx_dropped: state.rx_dropped.load(Ordering::Relaxed),
				};
				unsafe { ptr::write_unaligned(sys_buf.cast::<WgStats>(), stats) };
				(STATUS_SUCCESS, size_of::<WgStats>())
			}
		}
		_ => (STATUS_INVALID_DEVICE_REQUEST, 0),
	};

	unsafe { irp_complete(irp, status, info) };
	status
}

#[unsafe(no_mangle)]
pub unsafe extern "system" fn DriverEntry(
	driver_object: *mut DRIVER_OBJECT,
	registry_path: *const UNICODE_STRING,
) -> NTSTATUS {
	dbg_println!("[wgdrv] DriverEntry");
	let state = Box::leak(Box::new(WgAdapter {
		miniport_handle: AtomicPtr::new(ptr::null_mut()),
		ctl_device: AtomicPtr::new(ptr::null_mut()),
		ctl_dos_link: UnsafeCell::new(None),
		rx_timer: UnsafeCell::new(NdisMiniportTimer::zeroed()),
		rx_timer_active: AtomicBool::new(false),
		tx_lock: UnsafeCell::new(NdisSpinLock::zeroed()),
		rx_lock: UnsafeCell::new(NdisSpinLock::zeroed()),
		tx_queue: UnsafeCell::new(FrameRing::new()),
		rx_queue: UnsafeCell::new(FrameRing::new()),
		packet_filter: AtomicU32::new(0),
		lookahead: AtomicU32::new(WG_MTU as u32),
		connected: AtomicBool::new(false),
		tx_frames: AtomicU32::new(0),
		rx_frames: AtomicU32::new(0),
		tx_dropped: AtomicU32::new(0),
		rx_dropped: AtomicU32::new(0),
	}));
	unsafe {
		NdisAllocateSpinLock(state.tx_lock.get());
		NdisAllocateSpinLock(state.rx_lock.get());
	}
	ADAPTER_STATE.store(state, Ordering::Release);

	let mut wrapper: NdisHandle = ptr::null_mut();
	unsafe { NdisInitializeWrapper(&mut wrapper, driver_object, registry_path, ptr::null_mut()) };

	let chars = Ndis40MiniportCharacteristics {
		major_ndis_version: 4,
		minor_ndis_version: 0,
		reserved: 0,
		check_for_hang_handler: Some(mp_check_for_hang),
		disable_interrupt_handler: Some(mp_disable_interrupt),
		enable_interrupt_handler: Some(mp_enable_interrupt),
		halt_handler: Some(mp_halt),
		handle_interrupt_handler: Some(mp_handle_interrupt),
		initialize_handler: Some(mp_initialize),
		isr_handler: Some(mp_isr),
		query_information_handler: Some(mp_query_info),
		reconfigure_handler: None,
		reset_handler: Some(mp_reset),
		send_handler: Some(mp_send),
		set_information_handler: Some(mp_set_info),
		transfer_data_handler: Some(mp_transfer_data),
		return_packet_handler: None,
		send_packets_handler: None,
		allocate_complete_handler: None,
	};

	let ndis_status = unsafe {
		NdisMRegisterMiniport(wrapper, &chars, size_of::<Ndis40MiniportCharacteristics>() as u32)
	};
	if ndis_status != NDIS_STATUS_SUCCESS {
		dbg_println!("[wgdrv] NdisMRegisterMiniport failed: 0x{:08x}", ndis_status as u32);
		return ndis_to_ntstatus(ndis_status);
	}

	// Register our control device AFTER NdisMRegisterMiniport, since NDIS
	// replaces DriverObject->MajorFunction[].
	let nt_name = NtUnicodeString::from_str(CTL_DEVICE_NT_PATH);
	let dos_name = NtUnicodeString::from_str(CTL_DEVICE_DOS_PATH);
	let nt_raw = nt_name.as_raw();
	let dos_raw = dos_name.as_raw();
	let mut ctl_dev: *mut DEVICE_OBJECT = ptr::null_mut();
	let st = unsafe {
		IoCreateDevice(
			driver_object,
			0,
			&nt_raw,
			FILE_DEVICE_WIREGUARD,
			0,
			0,
			&mut ctl_dev,
		)
	};
	if !NT_SUCCESS(st) {
		dbg_println!("[wgdrv] IoCreateDevice failed: 0x{:08x}", st as u32);
		return st;
	}
	unsafe {
		let flags_ptr = ctl_dev.cast::<u8>().add(OFF_DEVICE_FLAGS).cast::<u32>();
		*flags_ptr |= DO_BUFFERED_IO;
	}
	let st = unsafe { IoCreateSymbolicLink(&dos_raw, &nt_raw) };
	if !NT_SUCCESS(st) {
		unsafe { IoDeleteDevice(ctl_dev) };
		dbg_println!("[wgdrv] IoCreateSymbolicLink failed: 0x{:08x}", st as u32);
		return st;
	}
	state.ctl_device.store(ctl_dev, Ordering::Release);
	unsafe { *state.ctl_dos_link.get() = Some(dos_name) };

	unsafe {
		let mj = driver_object.cast::<u8>().add(OFF_DRIVER_MAJOR_FUNCTION).cast::<DRIVER_DISPATCH>();
		*mj.add(IRP_MJ_CREATE) = ctl_create_close;
		*mj.add(IRP_MJ_CLOSE) = ctl_create_close;
		*mj.add(IRP_MJ_DEVICE_CONTROL) = ctl_device_control;
	}

	dbg_println!("[wgdrv] ready");
	STATUS_SUCCESS
}
