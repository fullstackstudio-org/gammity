//! The IPv4 addresses of a network interface, for SRT listeners that bind every address of an
//! interface (like Astra does with `srt://eno1@:port`).

use std::ffi::CStr;
use std::io;
use std::net::Ipv4Addr;

/// Every `(interface name, IPv4 address)` pair of this machine.
pub(crate) fn ipv4_list() -> io::Result<Vec<(String, Ipv4Addr)>> {
    let mut head: *mut libc::ifaddrs = std::ptr::null_mut();
    // SAFETY: `head` is a valid out-pointer; on success it receives a list that is freed
    // below, on failure it is left untouched and never dereferenced.
    if unsafe { libc::getifaddrs(&mut head) } != 0 {
        return Err(io::Error::last_os_error());
    }
    let mut out = Vec::new();
    let mut cur = head;
    while !cur.is_null() {
        // SAFETY: `cur` is a non-null node of the list obtained above, which stays alive
        // until `freeifaddrs` at the end of this function.
        let ifa = unsafe { &*cur };
        cur = ifa.ifa_next;
        if ifa.ifa_name.is_null() || ifa.ifa_addr.is_null() {
            continue;
        }
        // SAFETY: `ifa_addr` is non-null and points at a sockaddr whose first field is the
        // address family.
        let family = i32::from(unsafe { (*ifa.ifa_addr).sa_family });
        if family != libc::AF_INET {
            continue;
        }
        // SAFETY: `ifa_name` is a non-null NUL-terminated string owned by the list.
        let name = unsafe { CStr::from_ptr(ifa.ifa_name) }
            .to_string_lossy()
            .into_owned();
        // SAFETY: the family is `AF_INET`, so the address is a `sockaddr_in`.
        let sin = unsafe { &*ifa.ifa_addr.cast::<libc::sockaddr_in>() };
        out.push((name, Ipv4Addr::from(u32::from_be(sin.sin_addr.s_addr))));
    }
    // SAFETY: `head` came from a successful `getifaddrs` and is freed exactly once; nothing
    // borrowed from the list is used afterwards (names were copied).
    unsafe { libc::freeifaddrs(head) };
    Ok(out)
}
