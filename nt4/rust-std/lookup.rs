pub type LookupHost = crate::vec::IntoIter<SocketAddr>;

// Winsock 2 on NT4 has no getaddrinfo. Copy the per-thread hostent before
// making another Winsock call, so the iterator owns all its addresses.
pub fn lookup_host(host: &str, port: u16) -> io::Result<LookupHost> {
    #[repr(C)]
    struct HostEnt {
        name: *const i8,
        aliases: *const *const i8,
        family: i16,
        length: i16,
        addresses: *const *const [u8; 4],
    }
    windows_link::link!("ws2_32.dll" "system" fn gethostbyname(name: *const i8) -> *const HostEnt);
    init();
    run_with_cstr(host.as_bytes(), &|name| {
        // SAFETY: Winsock returns a null-terminated list of network-order
        // addresses valid until the next lookup on this thread.
        unsafe {
            let Some(entry) = gethostbyname(name.as_ptr()).as_ref() else {
                let error = crate::sys::pal::winsock::last_error();
                if error.raw_os_error() == Some(crate::sys::c::WSAHOST_NOT_FOUND)
                    && let Some(addrs) = hosts_file(host, port)
                {
                    return Ok(addrs);
                }
                return Err(error);
            };
            if entry.family as i32 != c::AF_INET || entry.length != 4 || entry.addresses.is_null() {
                return Err(io::Error::from(ErrorKind::Unsupported));
            }
            let mut addrs = Vec::new();
            let mut cursor = entry.addresses;
            while let Some(bytes) = (*cursor).as_ref() {
                addrs.push(SocketAddr::from((*bytes, port)));
                cursor = cursor.add(1);
            }
            Ok(addrs.into_iter())
        }
    })
}

// A loopback-only NT4 installation can report WSAHOST_NOT_FOUND even
// for entries in its stock HOSTS file. Keep the Winsock error on a miss.
fn hosts_file(host: &str, port: u16) -> Option<LookupHost> {
    use crate::ffi::OsString;
    use crate::os::windows::ffi::OsStringExt;
    use crate::path::PathBuf;

    let mut path = crate::sys::pal::fill_utf16_buf(
        // SAFETY: fill_utf16_buf supplies a writable buffer of this size.
        |buf, size| unsafe { crate::sys::c::GetSystemDirectoryW(buf, size) },
        |buf| PathBuf::from(OsString::from_wide(buf)),
    )
    .ok()?;
    path.push(r"drivers\etc\hosts");
    let contents = crate::fs::read(path).ok()?;
    let mut addrs = Vec::new();
    for line in contents.split(|&b| b == b'\n') {
        let fields = line.split(|&b| b == b'#').next()?;
        let mut fields = fields
            .split(|b| b.is_ascii_whitespace())
            .filter(|s| !s.is_empty());
        let Some(ip) = fields.next() else { continue };
        if fields.any(|alias| alias.eq_ignore_ascii_case(host.as_bytes()))
            && let Some(addr) = crate::str::from_utf8(ip)
                .ok()
                .and_then(|s| s.parse::<Ipv4Addr>().ok())
        {
            addrs.push(SocketAddr::from((addr, port)));
        }
    }
    (!addrs.is_empty()).then(|| addrs.into_iter())
}
