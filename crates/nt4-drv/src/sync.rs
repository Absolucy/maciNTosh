// SPDX-License-Identifier: GPL-2.0-only
use core::{
	cell::UnsafeCell,
	ops::{Deref, DerefMut},
};
use nt4_ddk_sys::{KIRQL, KSPIN_LOCK, KeAcquireSpinLock, KeReleaseSpinLock};

/// NT kernel spin lock (`KSPIN_LOCK`) with RAII IRQL restoration.
pub struct SpinLock<T> {
	lock: UnsafeCell<KSPIN_LOCK>,
	data: UnsafeCell<T>,
}

unsafe impl<T: Send> Send for SpinLock<T> {}
unsafe impl<T: Send> Sync for SpinLock<T> {}

impl<T> SpinLock<T> {
	/// Creates a new unlocked `SpinLock`.
	///
	/// NT 4.0 `KeInitializeSpinLock` simply zeroes the `KSPIN_LOCK` word, so
	/// zero-initializing in a `const fn` is valid for both `static` and stack
	/// locks.
	#[must_use]
	pub const fn new(value: T) -> Self {
		Self {
			lock: UnsafeCell::new(0),
			data: UnsafeCell::new(value),
		}
	}

	#[must_use]
	pub fn lock(&self) -> SpinLockGuard<'_, T> {
		let mut old_irql: KIRQL = 0;
		unsafe {
			KeAcquireSpinLock(self.lock.get(), &mut old_irql);
		}
		SpinLockGuard {
			parent: self,
			old_irql,
		}
	}
}

pub struct SpinLockGuard<'a, T> {
	parent: &'a SpinLock<T>,
	old_irql: KIRQL,
}

impl<T> Deref for SpinLockGuard<'_, T> {
	type Target = T;

	fn deref(&self) -> &T {
		unsafe { &*self.parent.data.get() }
	}
}

impl<T> DerefMut for SpinLockGuard<'_, T> {
	fn deref_mut(&mut self) -> &mut T {
		unsafe { &mut *self.parent.data.get() }
	}
}

impl<T> Drop for SpinLockGuard<'_, T> {
	fn drop(&mut self) {
		unsafe {
			KeReleaseSpinLock(self.parent.lock.get(), self.old_irql);
		}
	}
}
