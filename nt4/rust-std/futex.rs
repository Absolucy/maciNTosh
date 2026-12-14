// NT4 has events but no WaitOnAddress. Each blocked thread owns an
// auto-reset event and a stack node in the queue for its address.
use crate::ptr;
use crate::sync::atomic::{
    AtomicPtr, AtomicU32,
    Ordering::{Acquire, Relaxed, Release},
};
use crate::sys::{c, dur2timeout};
use crate::time::Duration;

pub type Primitive = u32;
pub type Futex = AtomicU32;
pub type SmallPrimitive = u32;
pub type SmallFutex = AtomicU32;

windows_link::link!("kernel32.dll" "system" fn SetEvent(event: c::HANDLE) -> c::BOOL);

struct Waiter {
    word: *const Futex,
    event: c::HANDLE,
    next: *mut Waiter,
}

// A normal Mutex can itself call futex_wait. Use one atomic per bucket
// instead. Its value is either the list head or a reserved unaligned pointer.
static HEADS: [AtomicPtr<Waiter>; 64] = [const { AtomicPtr::new(ptr::null_mut()) }; 64];
const LOCKED: *mut Waiter = ptr::without_provenance_mut(1);

fn with_queue<T>(word: &Futex, f: impl FnOnce(&mut *mut Waiter) -> T) -> T {
    let bucket = &HEADS[(ptr::from_ref(word).addr() >> 2) % HEADS.len()];
    let mut head = loop {
        let old = bucket.swap(LOCKED, Acquire);
        if old != LOCKED {
            break old;
        }
        // Let a preempted lock holder run even on a single processor.
        unsafe { c::Sleep(1) };
    };
    // Only the short, non-panicking list operations below run under the lock.
    let result = f(&mut head);
    bucket.store(head, Release);
    result
}

pub fn futex_wait(word: &Futex, expected: u32, timeout: Option<Duration>) -> bool {
    if word.load(Relaxed) != expected {
        return true;
    }
    if timeout == Some(Duration::ZERO) {
        return false;
    }
    let event = unsafe { c::CreateEventW(ptr::null(), 0, 0, ptr::null()) };
    if event.is_null() {
        // Resource exhaustion: a spurious wake lets the caller retry.
        unsafe { c::Sleep(1) };
        return true;
    }
    let mut waiter = Waiter {
        word,
        event,
        next: ptr::null_mut(),
    };
    let node = &raw mut waiter;
    // SAFETY: only the bucket owner accesses the list. Nodes remain at
    // fixed addresses until removed under the same lock, even on timeout.
    let queued = with_queue(word, |mut link| unsafe {
        // Serialize the final check with wakeup to avoid missing a signal.
        if word.load(Relaxed) != expected {
            return false;
        }
        while !link.is_null() {
            link = &mut (**link).next;
        }
        *link = node;
        true
    });
    let mut woke = true;
    if queued {
        let ms = timeout.map(dur2timeout).unwrap_or(c::INFINITE);
        let delay = if timeout.is_some() {
            ms.min(c::INFINITE - 1)
        } else {
            ms
        };
        let result = unsafe { c::WaitForSingleObject(event, delay) };
        // A notifier that won the race with timeout already unlinked us.
        // Reacquire the bucket before closing the handle in either case.
        woke = with_queue(word, |mut link| unsafe {
            while !link.is_null() {
                if *link == node {
                    *link = (*node).next;
                    return result != c::WAIT_TIMEOUT || delay != ms;
                }
                link = &mut (**link).next;
            }
            true
        });
    }
    unsafe { c::CloseHandle(event) };
    woke
}

fn wake(word: &Futex, all: bool) -> bool {
    // SAFETY: waiters cannot leave their stack frame or close the event
    // until they reacquire this bucket. Unlink before waking so successive
    // notify_one calls always select distinct waiters.
    with_queue(word, |mut link| unsafe {
        let mut found = false;
        while !link.is_null() {
            let node = *link;
            if ptr::eq((*node).word, word) {
                *link = (*node).next;
                if SetEvent((*node).event) == 0 {
                    crate::process::abort();
                }
                found = true;
                if !all {
                    break;
                }
            } else {
                link = &mut (*node).next;
            }
        }
        found
    })
}

pub fn futex_wake(word: &Futex) -> bool {
    wake(word, false)
}

pub fn futex_wake_all(word: &Futex) {
    wake(word, true);
}
