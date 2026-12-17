// SPDX-License-Identifier: GPL-2.0-only
//! Inverted-call request/response queue bridging kernel filesystem IRPs to
//! user-mode `smb2mount.exe` worker threads.

use crate::nt_helpers::KernelEvent;
use alloc::{
	boxed::Box,
	collections::{BTreeMap, VecDeque},
	sync::Arc,
	vec::Vec,
};
use core::mem::size_of;
use nt4_drv::{
	SpinLock,
	sys::{
		NTSTATUS, STATUS_BUFFER_TOO_SMALL, STATUS_CANCELLED, STATUS_IO_TIMEOUT,
		STATUS_NETWORK_NAME_DELETED, STATUS_SUCCESS,
	},
};
use smb2_ipc::{KernelReqHeader, KernelRespHeader};

/// Single in-flight filesystem operation waiting for user mode to reply.
pub struct InflightReq {
	pub req_id: u64,
	pub mount_id: u32,
	pub header: KernelReqHeader,
	pub payload: Vec<u8>,
	done_event: Box<KernelEvent>,
	reply: SpinLock<Option<(KernelRespHeader, Vec<u8>)>>,
}

struct QueueState {
	next_req_id: u64,
	daemon_active: bool,
	pending: VecDeque<Arc<InflightReq>>,
	inflight: BTreeMap<u64, Arc<InflightReq>>,
}

pub struct RequestQueue {
	state: SpinLock<QueueState>,
	req_available: Box<KernelEvent>,
}

impl RequestQueue {
	#[must_use]
	pub fn new() -> Self {
		Self {
			state: SpinLock::new(QueueState {
				next_req_id: 1,
				daemon_active: false,
				pending: VecDeque::new(),
				inflight: BTreeMap::new(),
			}),
			req_available: KernelEvent::new_boxed(false),
		}
	}

	pub fn mark_daemon_connected(&self) {
		let mut st = self.state.lock();
		st.daemon_active = true;
		if st.pending.is_empty() {
			self.req_available.clear();
		}
	}

	/// Submits a filesystem request to user mode and blocks until the reply
	/// arrives, the mount aborts, or the 30-second safety timeout expires.
	pub fn submit_and_wait(
		&self,
		mut header: KernelReqHeader,
		payload: Vec<u8>,
	) -> Result<(KernelRespHeader, Vec<u8>), NTSTATUS> {
		let req = {
			let mut st = self.state.lock();
			if !st.daemon_active {
				return Err(STATUS_NETWORK_NAME_DELETED);
			}
			let req_id = st.next_req_id;
			st.next_req_id += 1;
			header.req_id = req_id;
			header.payload_len = payload.len() as u32;
			let req = Arc::new(InflightReq {
				req_id,
				mount_id: header.mount_id,
				header,
				payload,
				done_event: KernelEvent::new_boxed(false),
				reply: SpinLock::new(None),
			});
			st.inflight.insert(req_id, Arc::clone(&req));
			st.pending.push_back(Arc::clone(&req));
			self.req_available.set();
			req
		};

		// Wait outside the spinlock (safe at PASSIVE_LEVEL and APC_LEVEL).
		let wait_status = req.done_event.wait_ms(Some(30_000));
		if wait_status != STATUS_SUCCESS {
			let mut st = self.state.lock();
			st.inflight.remove(&req.req_id);
			return Err(STATUS_IO_TIMEOUT);
		}

		let reply = req.reply.lock().take();
		reply.ok_or(STATUS_NETWORK_NAME_DELETED)
	}

	/// Called by `IOCTL_SMB2_GET_REQ`: blocks until a kernel IRP needs service,
	/// then serializes `KernelReqHeader` + payload into `out_buf`.
	pub fn pop_into_buffer(&self, out_buf: &mut [u8]) -> Result<usize, NTSTATUS> {
		loop {
			let popped = {
				let mut st = self.state.lock();
				if !st.daemon_active {
					return Err(STATUS_CANCELLED);
				}
				if let Some(req) = st.pending.pop_front() {
					if st.pending.is_empty() {
						self.req_available.clear();
					}
					Some(req)
				} else {
					self.req_available.clear();
					None
				}
			};

			if let Some(req) = popped {
				let hdr_len = size_of::<KernelReqHeader>();
				let total = hdr_len + req.payload.len();
				if out_buf.len() < total {
					// Put it back at the front so we don't drop the IRP.
					let mut st = self.state.lock();
					st.pending.push_front(req);
					self.req_available.set();
					return Err(STATUS_BUFFER_TOO_SMALL);
				}
				unsafe {
					core::ptr::copy_nonoverlapping(
						(&req.header as *const KernelReqHeader).cast::<u8>(),
						out_buf.as_mut_ptr(),
						hdr_len,
					);
				}
				out_buf[hdr_len..total].copy_from_slice(&req.payload);
				return Ok(total);
			}

			// Wait in 500 ms slices so daemon shutdown or unload wakes
			// promptly.
			let _ = self.req_available.wait_ms(Some(500));
		}
	}

	/// Called by `IOCTL_SMB2_PUT_RESP`: delivers user-mode's reply and wakes
	/// the waiting kernel IRP.
	pub fn complete_from_buffer(&self, in_buf: &[u8]) -> Result<(), NTSTATUS> {
		let hdr_len = size_of::<KernelRespHeader>();
		if in_buf.len() < hdr_len {
			return Err(STATUS_BUFFER_TOO_SMALL);
		}
		let hdr: KernelRespHeader =
			unsafe { core::ptr::read_unaligned(in_buf.as_ptr().cast::<KernelRespHeader>()) };
		let payload_len = hdr.payload_len as usize;
		if in_buf.len() < hdr_len + payload_len {
			return Err(STATUS_BUFFER_TOO_SMALL);
		}
		let payload = in_buf[hdr_len..hdr_len + payload_len].to_vec();

		let req = {
			let mut st = self.state.lock();
			st.inflight.remove(&hdr.req_id)
		};
		if let Some(req) = req {
			*req.reply.lock() = Some((hdr, payload));
			req.done_event.set();
		}
		Ok(())
	}

	/// Fails every in-flight IRP belonging to `mount_id` (used during unmount).
	pub fn abort_mount(&self, mount_id: u32) {
		let victims: Vec<Arc<InflightReq>> = {
			let mut st = self.state.lock();
			st.pending.retain(|r| r.mount_id != mount_id);
			let ids: Vec<u64> = st
				.inflight
				.iter()
				.filter(|(_, r)| r.mount_id == mount_id)
				.map(|(&id, _)| id)
				.collect();
			ids.into_iter()
				.filter_map(|id| st.inflight.remove(&id))
				.collect()
		};
		for req in victims {
			*req.reply.lock() = None;
			req.done_event.set();
		}
	}

	/// Marks the daemon disconnected, wakes all `GET_REQ` waiters, and fails
	/// every in-flight IRP so NT4 can never hang if `smb2mount.exe` exits.
	pub fn abort_all_and_shutdown(&self) {
		let victims: Vec<Arc<InflightReq>> = {
			let mut st = self.state.lock();
			st.daemon_active = false;
			st.pending.clear();
			let all: Vec<Arc<InflightReq>> = st.inflight.values().cloned().collect();
			st.inflight.clear();
			all
		};
		self.req_available.set();
		for req in victims {
			*req.reply.lock() = None;
			req.done_event.set();
		}
	}
}
