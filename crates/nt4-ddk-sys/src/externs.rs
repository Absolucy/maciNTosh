// SPDX-License-Identifier: GPL-2.0-only
use crate::{
	status::NTSTATUS,
	types::{
		BOOLEAN, BUS_DATA_TYPE, CCHAR, DEVICE_OBJECT, DEVICE_TYPE, DRIVER_OBJECT, HANDLE,
		INTERFACE_TYPE, IRP, KAFFINITY, KEVENT, KINTERRUPT, KINTERRUPT_MODE, KIRQL, KMUTEX,
		KPROCESSOR_MODE, KSERVICE_ROUTINE, KSPIN_LOCK, KSTART_ROUTINE, LARGE_INTEGER,
		MEMORY_CACHING_TYPE, PHYSICAL_ADDRESS, POOL_TYPE, UNICODE_STRING,
	},
};
use core::ffi::c_void;

unsafe extern "C" {
	pub fn ExAllocatePoolWithTag(
		pool_type: POOL_TYPE,
		number_of_bytes: usize,
		tag: u32,
	) -> *mut c_void;
	pub fn ExFreePool(ptr: *mut c_void);
	pub fn ExInitializeResourceLite(resource: *mut crate::types::ERESOURCE) -> NTSTATUS;
	pub fn ExDeleteResourceLite(resource: *mut crate::types::ERESOURCE) -> NTSTATUS;

	pub fn RtlInitUnicodeString(dest: *mut UNICODE_STRING, source: *const u16);

	pub fn IoCreateDevice(
		driver_object: *mut DRIVER_OBJECT,
		device_extension_size: u32,
		device_name: *const UNICODE_STRING,
		device_type: DEVICE_TYPE,
		device_characteristics: u32,
		exclusive: BOOLEAN,
		device_object: *mut *mut DEVICE_OBJECT,
	) -> NTSTATUS;
	pub fn IoDeleteDevice(device_object: *mut DEVICE_OBJECT);
	pub fn IoCreateSymbolicLink(
		symbolic_link_name: *const UNICODE_STRING,
		device_name: *const UNICODE_STRING,
	) -> NTSTATUS;
	pub fn IoDeleteSymbolicLink(symbolic_link_name: *const UNICODE_STRING) -> NTSTATUS;
	pub fn IofCompleteRequest(irp: *mut IRP, priority_boost: CCHAR);

	pub fn KeInitializeSpinLock(spin_lock: *mut KSPIN_LOCK);
	pub fn KeAcquireSpinLock(spin_lock: *mut KSPIN_LOCK, old_irql: *mut KIRQL);
	pub fn KeReleaseSpinLock(spin_lock: *mut KSPIN_LOCK, new_irql: KIRQL);
	pub fn KeStallExecutionProcessor(microseconds: u32);
	pub fn KeDelayExecutionThread(
		wait_mode: KPROCESSOR_MODE,
		alertable: BOOLEAN,
		interval: *const LARGE_INTEGER,
	) -> NTSTATUS;
	pub fn KeInitializeEvent(event: *mut KEVENT, event_type: i32, state: BOOLEAN);
	pub fn KeSetEvent(event: *mut KEVENT, increment: i32, wait: BOOLEAN) -> i32;
	pub fn KeClearEvent(event: *mut KEVENT);
	pub fn KeInitializeMutex(mutex: *mut KMUTEX, level: u32);
	pub fn KeReleaseMutex(mutex: *mut KMUTEX, wait: BOOLEAN) -> i32;
	pub fn KeWaitForSingleObject(
		object: *mut c_void,
		wait_reason: i32,
		wait_mode: KPROCESSOR_MODE,
		alertable: BOOLEAN,
		timeout: *const LARGE_INTEGER,
	) -> NTSTATUS;

	pub fn MmMapIoSpace(
		physical_address: PHYSICAL_ADDRESS,
		number_of_bytes: usize,
		cache_type: MEMORY_CACHING_TYPE,
	) -> *mut c_void;
	pub fn MmUnmapIoSpace(base_address: *mut c_void, number_of_bytes: usize);
	pub fn MmAllocateNonCachedMemory(number_of_bytes: usize) -> *mut c_void;
	pub fn MmFreeNonCachedMemory(base_address: *mut c_void, number_of_bytes: usize);
	pub fn MmGetPhysicalAddress(base_address: *mut c_void) -> PHYSICAL_ADDRESS;
	pub fn MmMapLockedPages(
		memory_descriptor_list: *mut c_void,
		access_mode: KPROCESSOR_MODE,
	) -> *mut c_void;

	pub fn HalDisplayString(string: *const u8);
	pub fn HalGetBusDataByOffset(
		bus_data_type: BUS_DATA_TYPE,
		bus_number: u32,
		slot_number: u32,
		buffer: *mut c_void,
		offset: u32,
		length: u32,
	) -> u32;
	pub fn HalSetBusDataByOffset(
		bus_data_type: BUS_DATA_TYPE,
		bus_number: u32,
		slot_number: u32,
		buffer: *const c_void,
		offset: u32,
		length: u32,
	) -> u32;
	pub fn HalTranslateBusAddress(
		interface_type: INTERFACE_TYPE,
		bus_number: u32,
		bus_address: PHYSICAL_ADDRESS,
		address_space: *mut u32,
		translated_address: *mut PHYSICAL_ADDRESS,
	) -> BOOLEAN;
	pub fn HalGetInterruptVector(
		interface_type: INTERFACE_TYPE,
		bus_number: u32,
		bus_interrupt_level: u32,
		bus_interrupt_vector: u32,
		irql: *mut KIRQL,
		affinity: *mut KAFFINITY,
	) -> u32;

	pub fn IoConnectInterrupt(
		interrupt_object: *mut *mut KINTERRUPT,
		service_routine: KSERVICE_ROUTINE,
		service_context: *mut c_void,
		spin_lock: *mut KSPIN_LOCK,
		vector: u32,
		irql: KIRQL,
		synchronize_irql: KIRQL,
		interrupt_mode: KINTERRUPT_MODE,
		share_vector: BOOLEAN,
		processor_enable_mask: KAFFINITY,
		floating_save: BOOLEAN,
	) -> NTSTATUS;
	pub fn IoDisconnectInterrupt(interrupt_object: *mut KINTERRUPT);

	pub fn PsCreateSystemThread(
		thread_handle: *mut HANDLE,
		desired_access: u32,
		object_attributes: *mut c_void,
		process_handle: HANDLE,
		client_id: *mut c_void,
		start_routine: KSTART_ROUTINE,
		start_context: *mut c_void,
	) -> NTSTATUS;
	pub fn PsTerminateSystemThread(exit_status: NTSTATUS) -> NTSTATUS;
	pub fn ObReferenceObjectByHandle(
		handle: HANDLE,
		desired_access: u32,
		object_type: *mut c_void,
		access_mode: KPROCESSOR_MODE,
		object: *mut *mut c_void,
		handle_info: *mut c_void,
	) -> NTSTATUS;
	pub fn ObDereferenceObject(object: *mut c_void);
	pub fn ZwClose(handle: HANDLE) -> NTSTATUS;

	pub fn DbgPrint(format: *const u8, ...) -> u32;
}
