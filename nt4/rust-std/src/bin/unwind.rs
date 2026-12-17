use std::cell::RefCell;
use std::hint::black_box;
use std::panic::{AssertUnwindSafe, catch_unwind, panic_any, resume_unwind};
use std::sync::atomic::{AtomicUsize, Ordering::SeqCst};
use std::sync::{Arc, Mutex};
use std::thread;

struct Guard<'a> {
    tag: char,
    log: &'a Mutex<String>,
    expect_panicking: bool,
}

impl Drop for Guard<'_> {
    fn drop(&mut self) {
        assert_eq!(thread::panicking(), self.expect_panicking);
        self.log.lock().unwrap().push(self.tag);
    }
}

#[inline(never)]
fn inner_panic(log: &Mutex<String>, msg: String) -> ! {
    let _g = Guard { tag: 'C', log, expect_panicking: true };
    log.lock().unwrap().push('c');
    panic!("{msg}");
}

#[inline(never)]
fn middle_frame(log: &Mutex<String>, msg: String) -> ! {
    let _g = Guard { tag: 'B', log, expect_panicking: true };
    log.lock().unwrap().push('b');
    inner_panic(log, msg);
}

#[inline(never)]
fn outer_frame(log: &Mutex<String>, msg: String) -> ! {
    let _g = Guard { tag: 'A', log, expect_panicking: true };
    log.lock().unwrap().push('a');
    middle_frame(log, msg);
}

#[inline(never)]
fn check_regs_preserved() {
    let a = black_box(0x1234_5678u32);
    let b = black_box(0x9abc_def0u32);
    let f = black_box(3.25f64);
    let g = black_box(-7.5f64);
    let res = catch_unwind(|| {
        panic_any(42u32);
    });
    let payload = res.unwrap_err();
    assert_eq!(payload.downcast_ref::<u32>(), Some(&42));
    assert_eq!(a, 0x1234_5678);
    assert_eq!(b, 0x9abc_def0);
    assert_eq!(f, 3.25);
    assert_eq!(g, -7.5);
}

static TLS_DROPS: AtomicUsize = AtomicUsize::new(0);

struct TlsGuard;

impl Drop for TlsGuard {
    fn drop(&mut self) {
        TLS_DROPS.fetch_add(1, SeqCst);
    }
}

thread_local! {
    static TLS_GUARD: RefCell<Option<TlsGuard>> = const { RefCell::new(None) };
}

fn main() {
    // Silence default panic output during expected catches.
    std::panic::set_hook(Box::new(|_| {}));

    println!("NT4 Rust unwind");

    // Normal Ok path + normal Drop (panicking() == false).
    let log = Mutex::new(String::new());
    let ok = catch_unwind(AssertUnwindSafe(|| {
        let _g = Guard { tag: 'N', log: &log, expect_panicking: false };
        123
    }));
    assert_eq!(ok.unwrap(), 123);
    assert_eq!(log.lock().unwrap().as_str(), "N");
    log.lock().unwrap().clear();

    // Multi-frame Drop ordering + formatted String payload.
    let err = catch_unwind(AssertUnwindSafe(|| {
        outer_frame(&log, format!("boom-{}", 99));
    }))
    .unwrap_err();
    assert_eq!(err.downcast_ref::<String>().map(String::as_str), Some("boom-99"));
    assert_eq!(log.lock().unwrap().as_str(), "abcCBA");
    println!("multi-frame Drop order OK");

    // Callee-saved GPR/FPR survival + typed payload.
    check_regs_preserved();
    println!("registers and typed payload OK");

    // Nested catch_unwind + resume_unwind.
    let rethrown = catch_unwind(|| {
        let inner = catch_unwind(|| panic!("rethrow-me"));
        resume_unwind(inner.unwrap_err());
    })
    .unwrap_err();
    assert_eq!(rethrown.downcast_ref::<&str>(), Some(&"rethrow-me"));
    println!("nested catch and resume_unwind OK");

    // Mutex poisoning on unwind.
    let lock = Arc::new(Mutex::new(10u32));
    let lock2 = lock.clone();
    assert!(catch_unwind(move || {
        let mut guard = lock2.lock().unwrap();
        *guard = 20;
        panic!("poison");
    })
    .is_err());
    let poisoned = lock.lock().unwrap_err();
    assert_eq!(*poisoned.into_inner(), 20);
    println!("mutex poison OK");

    // Worker thread panic caught by join() with TLS destructor still running.
    let worker = thread::spawn(|| {
        TLS_GUARD.with(|cell| *cell.borrow_mut() = Some(TlsGuard));
        panic!("worker-boom");
    });
    let thread_err = worker.join().unwrap_err();
    assert_eq!(thread_err.downcast_ref::<&str>(), Some(&"worker-boom"));
    assert_eq!(TLS_DROPS.load(SeqCst), 1);
    println!("thread join panic and TLS drop OK");
}
