"""Adapt an isolated copy of the +nt-ppc library to the NT4 console subset."""

import json
import shutil
import subprocess
from pathlib import Path

rustc = ["rustc", "+nt-ppc"]
root = Path(subprocess.check_output([*rustc, "--print", "sysroot"], text=True).strip())
target = json.loads(
    subprocess.check_output(
        [
            *rustc,
            "-Zunstable-options",
            "--print",
            "target-spec-json",
            "--target",
            "powerpcle-pc-windows-msvc",
        ]
    )
)
# Use TlsAlloc instead of LLVM's native Windows TLS lowering.
target["has-thread-local"] = False
Path("build/nt4.json").write_text(json.dumps(target, indent=2))

lib = Path("build/library")
shutil.copytree(root / "lib/rustlib/src/rust/library", lib, dirs_exist_ok=True)
sys = lib / "std/src/sys"
pal = sys / "pal/windows"


def replace(path, old, new):
    source = path.read_text()
    if old not in source:
        raise ValueError(f"{path} no longer contains {old!r}")
    path.write_text(source.replace(old, new))


def span(path, start, end, new):
    source = path.read_text()
    a = source.index(start)
    b = source.index(end, a)
    path.write_text(source[:a] + new + source[b:])


# Select existing no-backtrace implementation.
for module in ("lib.rs", "backtrace/mod.rs", "symbolize/mod.rs"):
    replace(
        lib / "backtrace/src" / module,
        'not(target_vendor = "uwp")',
        'not(any(target_vendor = "uwp", target_arch = "powerpc"))',
    )
replace(
    lib / "backtrace/src/lib.rs",
    'any(windows, target_os = "cygwin")',
    'target_os = "cygwin"',
)

# The hand-written ARM tail defines 32-bit WSADATA and an opaque CONTEXT.
bindings = pal / "c/windows_sys.rs"
replace(
    bindings,
    '#[cfg(target_arch = "arm")]',
    '#[cfg(any(target_arch = "arm", target_arch = "powerpc"))]',
)
# rustc cannot generate raw PowerPC import libraries. Use the kit libraries.
replace(pal / "c.rs", "link_raw_dylib!", "link_dylib!")
span(
    pal / "c.rs",
    "// Use raw-dylib to import ProcessPrng",
    'unsafe extern "system" {',
    "",
)

shutil.copyfile("futex.rs", sys / "sync/futex/windows.rs")
timer = pal / "time.rs"
replace(timer, "    use crate::sync::atomic::{AtomicI64, Ordering};", "")
span(timer, "        // Either the cached", "        let mut frequency = 0;", "")
span(
    timer,
    "        // SAFETY: According to",
    "        frequency\n",
    "        assert!(frequency > 0);\n",
)
replace(
    sys / "time/windows.rs", "GetSystemTimePreciseAsFileTime", "GetSystemTimeAsFileTime"
)

# NT4 predates AddVectoredExceptionHandler (XP) and SetThreadStackGuarantee (Vista).
(pal / "stack_overflow.rs").write_text(
    "pub fn reserve_stack() {}\npub fn init() {}\n"
)

# NT4 predates FLS. Run destructors explicitly on Rust-created threads.
tls = sys / "thread_local"
(tls / "guard/windows.rs").write_text("pub fn enable() {}\n")
replace(
    tls / "mod.rs",
    "pub(super) use windows::{Key, LazyKey, get, run_dtors, set};",
    "pub(crate) use windows::{Key, LazyKey, get, run_dtors, set};",
)
key = tls / "key/windows.rs"
replace(key, "use crate::cell::UnsafeCell;", "")
replace(key, "once: UnsafeCell<c::INIT_ONCE>", "once: AtomicU32")
replace(
    key, "once: UnsafeCell::new(c::INIT_ONCE_STATIC_INIT)", "once: AtomicU32::new(0)"
)
span(
    key,
    "            let mut pending =",
    "                // Some other thread initialized",
    """\
            // 0 = fresh, 1 = registering the destructor, 2 = published.
            if self.once.compare_exchange(0, 1, Acquire, Acquire).is_err() {
                while self.once.load(Acquire) != 2 { unsafe { c::Sleep(1) }; }
""",
)
span(
    key,
    "                let r = unsafe { c::InitOnceComplete",
    "                key\n",
    "                self.once.store(2, Release);\n",
)
thread = sys / "thread/windows.rs"
replace(thread, "c::STACK_SIZE_PARAM_IS_A_RESERVATION,", "0,")
replace(
    thread,
    "            rust_start();",
    """            rust_start();
            unsafe { crate::sys::thread_local::key::run_dtors() };
            crate::rt::thread_cleanup();""",
)
span(thread, "    fn high_precision_sleep", "    // Directly forward", "")
replace(thread, "else if high_precision_sleep(dur).is_err()", "else")
replace(thread, "c::SwitchToThread()", "c::Sleep(0)")

# Use the pre-Windows 8 console path. Do UTF-8 conversion in Rust.
stdio = sys / "stdio/windows.rs"
replace(stdio, 'target_vendor = "win7"', 'target_arch = "powerpc"')
span(
    stdio,
    "    // Fun fact: As is often",
    "\n}",
    """    let mut len = 0;
    for unit in String::from_utf8_lossy(data).encode_utf16() {
        utf16[len].write(unit);
        len += 1;
    }
    Ok(len)""",
)
terminal = sys / "io/is_terminal/windows.rs"
terminal.write_text(
    terminal.read_text().split("fn handle_is_console(")[0]
    + """\
fn handle_is_console(handle: BorrowedHandle<'_>) -> bool {
    let mut mode = 0;
    unsafe { c::GetConsoleMode(handle.as_raw_handle(), &mut mode) != 0 }
}
"""
)

# NT4 has neither reparse points nor the extended file information APIs.
fs = sys / "fs/windows.rs"
span(
    fs,
    "            // This first tries `FileAllocationInfo`",
    "\n        }",
    """\
            windows_link::link!("kernel32.dll" "system" fn SetEndOfFile(handle: c::HANDLE) -> c::BOOL);
            cvt(unsafe { SetEndOfFile(handle.as_raw_handle()) })?;""",
)
span(
    fs,
    "            let mut reparse_tag = 0;",
    "            Ok(FileAttr {",
    "            let reparse_tag = 0;\n",
)
span(
    fs,
    "        let mut result = 0;\n        Some(\n            cvt(unsafe { c::GetFileSizeEx",
    "\n    }",
    "        Some(self.file_attr().map(|attr| attr.size()))",
)

# NT4 ships Winsock 2.0 with the IPv4 hostent resolver.
replace(pal / "winsock.rs", "0x202, // version 2.2", "0x002, // version 2.0")
sockets = sys / "net/connection/socket"
span(
    sockets / "mod.rs",
    "pub struct LookupHost {",
    "pub struct TcpStream {",
    Path("lookup.rs").read_text() + "\n",
)
