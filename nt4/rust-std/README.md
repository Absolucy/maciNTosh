# Rust console programs on NT4 PowerPC

This is an experimental user-mode build of Rust's standard library. The
NT4 support lives in the `+nt-ppc` toolchain's own library sources, gated on
`target_arch = "powerpc"`. The sample uses an ordinary Rust `fn main()`.

From the repository root run `make -C nt4/rust-std check`. All four executables
are in `nt4/rust-std/build/out/powerpcle-pc-windows-msvc/release/`. On NT4 run
`probe.exe C:\hello.txt` with an existing file. With no filename it only
prints the argument count and sorted vector.

## Threads and synchronization

Run `threads.exe` on NT4. The probe creates four named Rust workers,
checks their IDs and return values, and verifies that each thread has
its own local storage and runs its destructor before `join` returns.
It also exercises scoped threads, channel delivery, condition variables,
timeouts, parking and unparking. The test needs no network configuration.

The port uses NT4's `CreateThread` with a committed stack size and
`WaitForSingleObject` for joining. In `futex.rs`, threads waiting on an
atomic word queue under its address and block on individual auto-reset
events. The final value check and queue insertion happen under the same
lock as notification. This prevents a wakeup from getting lost during
registration. The waiter removes itself on timeout before closing its
event. Short bucket-lock contention and event allocation failures can
still cause a one-millisecond sleep.

## IPv4 networking

Run `netprobe.exe` in an NT4 installation with TCP/IP and its Winsock
providers installed. The probe binds only to IPv4 loopback, with Windows
choosing the ports. It checks a TCP echo, a UDP datagram and its sender
address, and `localhost` resolution with port preservation. A failure
prints the error and sets a nonzero exit code. No external host is needed.

Applications use the usual `std::net` types. The build generates a PowerPC
import library from `ws2_32.def` with `llvm-lib`. NT4 exports the socket
APIs but lacks `getaddrinfo` and `freeaddrinfo`. The port requests
Winsock 2.0 and uses `gethostbyname` to copy IPv4 addresses into an owned
iterator. On `WSAHOST_NOT_FOUND` (11001), the resolver also looks for
IPv4 entries and aliases in the default `System32\drivers\etc\hosts`
file. This fallback uses the system directory and does not follow a
custom TCP/IP `DataBasePath`. IPv6 and Unicode hostname conversion are
unsupported.

## Requirements and checks

- `make` uses the local `+nt-ppc` compiler with matching library sources,
  nightly Cargo, Python 3, the import libraries in `../lib` and
  `LLVM_BIN` (default `/opt/llvm-ppc-nt/bin`). The toolchain is a stage1
  build of Lucy's Rust checkout (`~/Code/rust`, branch `ppc-nt-oh-god-why`)
  linked as `+nt-ppc`. Its `rust-src` points at that checkout, so
  `-Zbuild-std` compiles the NT4 library changes in place. Cargo does not
  notice edits to those sources, so run `make -B` after changing them.
- `make imports` checks the PE headers and resolves every named import
  against the PowerPC DLLs from the NT4 Workstation CD. It needs
  `pefile`, `7z` and the ISO (override `ISO` to change the path).
- `make smoke` runs the relocated `probe.exe` in little-endian mode under
  `qemu-system-ppc-nt` with devkitPPC and `pefile`. It supplies mock
  imports for one thread, a quoted path and a three-byte file. It checks
  the UTF-16 console output and exit code. This test runs without Windows.
  Run the network and thread probes separately in NT4.
- `make check` runs both checks. LLD may warn about old CodeView
  `.debug$S` records in the kit libraries. The checks use the release image.

## Scope

The builtin `powerpcle-pc-windows-msvc` target uses OS-managed TLS
(`TlsAlloc`) and SEH unwinding. Rust's Windows library code picks
NT4-compatible paths on that target. The linker uses a small CRT-free
entry point, commits the full 2 MiB main stack, and imports
`_CxxThrowException` and `__CxxFrameHandler` from `MSVCRT.dll` via
`msvcrt.def`. The build uses ThinLTO and `panic_unwind`
(without backtraces or XP/Vista stack-overflow handlers). Missing newer
Windows APIs can still cause link failures as more code becomes reachable.

TLS cleanup is explicit for Rust-created worker threads. Foreign threads
and the main thread have no automatic destructor callback. Process
creation, random seeding for the default `HashMap`, advanced file
operations and multiprocessor execution are outside the tested subset.

## Guest test on 2026-12-14

Windows NT Workstation 4.0 for PowerPC ran the release EXE under
`qemu-system-ppc-nt` with `mac99,via=pmu-adb` and 512 MiB RAM.
The VM booted a disposable copy of `nt4disk.img` via
`nt_arcfw_mac99_local.iso`. The copy contained `C:\probe.exe` and
`C:\hello.txt` (the nine ASCII bytes `Hello NT4`, no newline).
The command below used the guest's own DLLs and console.

```text
C:\>probe.exe C:\hello.txt
NT4 Rust std: 2 args, [1, 2, 3, 4]
Read 9 bytes
```

The batch file reached its pause without taking the `if errorlevel 1`
branch. This exercises an uncontended mutex, heap allocations, argument
parsing, console output and a small file read. Physical Macs remain untested.

### Networking guest test

The base disk had Winsock DLLs but no TCP/IP driver or registered
protocols. On a disposable copy, I added the NT4 CD's TCP/IP files,
started Tcpip and Afd, registered the Winsock transport and name
providers, and used the CD's HOSTS file. The probe itself makes no
system configuration changes. On that loopback-only guest it printed

```text
NT4 Rust std::net
TCP OK
UDP OK
localhost OK
```

The guest's own `ping localhost` and the original Winsock-only lookup
both failed to resolve the name. The passing lookup exercises the HOSTS
fallback. External DNS, traffic through a network adapter and physical
hardware remain untested.

### Thread guest test

On a fresh copy of the base NT4 disk, `threads.exe` printed

```text
NT4 Rust threads
4 workers, 4000 increments, 4 TLS drops OK
scope, channel, rwlock, notify_all and timeout OK
park/unpark and join OK
```

The probe uses a barrier to release workers while the main thread holds
their shared mutex. The scoped workers signal readiness before waiting
on the condition variable. Separate checks exercise a timed wait without
a notification and a synchronous channel followed by a park/unpark pair.
In a second test, all 30 invocations reached the final success line.
To repeat it in the NT4 command prompt with a fresh log file, run

```bat
for /l %i in (1,1,30) do threads >> log.txt
find /c "join" log.txt
```

The guest used a single emulated CPU. This checks concurrent scheduling
and synchronization, without testing simultaneous execution on multiple CPUs.
