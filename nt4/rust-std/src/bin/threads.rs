use std::cell::Cell;
use std::sync::atomic::{AtomicUsize, Ordering::SeqCst};
use std::sync::{Arc, Barrier, Condvar, Mutex, OnceLock, RwLock, mpsc};
use std::thread;
use std::time::Duration;

const WORKERS: usize = 4;
const ROUNDS: usize = 1000;
static DROPS: AtomicUsize = AtomicUsize::new(0);

struct Local(Cell<usize>);

impl Drop for Local {
    fn drop(&mut self) {
        DROPS.fetch_add(1, SeqCst);
    }
}

thread_local! {
    static LOCAL: Local = const { Local(Cell::new(0)) };
}

fn workers() {
    let start = Arc::new(Barrier::new(WORKERS + 1));
    let total = Arc::new(Mutex::new(0));
    let first = Arc::new(OnceLock::new());
    let mut handles = Vec::new();
    for id in 1..=WORKERS {
        let (start, total, first) = (start.clone(), total.clone(), first.clone());
        let worker = thread::Builder::new()
            .name(format!("worker-{id}"))
            .spawn(move || {
                LOCAL.with(|local| assert_eq!(local.0.replace(id), 0));
                start.wait();
                let winner = *first.get_or_init(|| id);
                for i in 0..ROUNDS {
                    *total.lock().unwrap() += 1;
                    if i % 100 == 0 {
                        thread::yield_now();
                    }
                }
                LOCAL.with(|local| assert_eq!(local.0.get(), id));
                (thread::current().id(), winner)
            })
            .unwrap();
        handles.push(worker);
    }

    // Hold the mutex while releasing the barrier to exercise contended waits.
    let guard = total.lock().unwrap();
    start.wait();
    thread::sleep(Duration::from_millis(40));
    drop(guard);
    for worker in handles {
        let expected = worker.thread().id();
        let (id, winner) = worker.join().unwrap();
        assert_eq!(id, expected);
        assert_eq!(Some(&winner), first.get());
    }
    assert_eq!(*total.lock().unwrap(), WORKERS * ROUNDS);
    assert_eq!(DROPS.load(SeqCst), WORKERS);
    println!(
        "{WORKERS} workers, {} increments, {WORKERS} TLS drops OK",
        WORKERS * ROUNDS
    );
}

fn signaling() {
    let ready = Mutex::new(false);
    let changed = Condvar::new();
    let (tx, rx) = mpsc::channel();
    let values = RwLock::new(Vec::new());
    thread::scope(|scope| {
        for id in 0..WORKERS {
            let tx = tx.clone();
            let (ready, changed, values) = (&ready, &changed, &values);
            scope.spawn(move || {
                let guard = ready.lock().unwrap();
                tx.send(id).unwrap();
                let guard = changed.wait_while(guard, |go| !*go).unwrap();
                drop(guard);
                values.write().unwrap().push(id);
            });
        }
        for _ in 0..WORKERS {
            rx.recv_timeout(Duration::from_secs(5)).unwrap();
        }
        *ready.lock().unwrap() = true;
        changed.notify_all();
    });
    assert_eq!(values.read().unwrap().len(), WORKERS);
    let (_guard, timeout) = changed
        .wait_timeout_while(ready.lock().unwrap(), Duration::from_millis(30), |_| true)
        .unwrap();
    assert!(timeout.timed_out());
}

fn main() {
    println!("NT4 Rust threads");
    workers();
    signaling();
    println!("scope, channel, rwlock, notify_all and timeout OK");
    let (tx, rx) = mpsc::sync_channel(0);
    let worker = thread::spawn(move || {
        tx.send(()).unwrap();
        thread::park();
        42
    });
    rx.recv().unwrap();
    worker.thread().unpark();
    assert_eq!(worker.join().unwrap(), 42);
    println!("park/unpark and join OK");
}
