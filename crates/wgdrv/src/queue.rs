// SPDX-License-Identifier: GPL-2.0-only
//! Fixed-size ring buffer of Ethernet frames for TX/RX between `wgdrv.sys`
//! and `wghelper.exe`. No heap allocations after init.

use wg_ipc::MAX_FRAME_SIZE;

pub const RING_SLOTS: usize = 32;

#[derive(Clone, Copy)]
pub struct FrameSlot {
	pub len: u16,
	pub data: [u8; MAX_FRAME_SIZE],
}

impl FrameSlot {
	pub const fn empty() -> Self {
		Self {
			len: 0,
			data: [0u8; MAX_FRAME_SIZE],
		}
	}
}

pub struct FrameRing {
	slots: [FrameSlot; RING_SLOTS],
	head: usize,
	tail: usize,
	count: usize,
}

impl FrameRing {
	pub const fn new() -> Self {
		Self {
			slots: [FrameSlot::empty(); RING_SLOTS],
			head: 0,
			tail: 0,
			count: 0,
		}
	}

	pub fn push(&mut self, frame: &[u8]) -> bool {
		if frame.len() > MAX_FRAME_SIZE || self.count >= RING_SLOTS {
			return false;
		}
		let slot = &mut self.slots[self.tail];
		slot.len = frame.len() as u16;
		slot.data[..frame.len()].copy_from_slice(frame);
		self.tail = (self.tail + 1) % RING_SLOTS;
		self.count += 1;
		true
	}

	pub fn pop(&mut self, out: &mut [u8]) -> Option<usize> {
		if self.count == 0 {
			return None;
		}
		let slot = &self.slots[self.head];
		let len = slot.len as usize;
		if len > out.len() {
			return None;
		}
		out[..len].copy_from_slice(&slot.data[..len]);
		self.head = (self.head + 1) % RING_SLOTS;
		self.count -= 1;
		Some(len)
	}
}
