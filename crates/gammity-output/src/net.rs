//! Interface lookup for the UDP output (name or IP address to an IPv4 address or an index).
//!
//! This is the only module of the crate that uses `unsafe`: resolving an interface name needs
//! `getifaddrs`/`if_nametoindex` from libc. It mirrors the helper of `gammity-input` on
//! purpose (the two crates do not depend on each other).

use std::ffi::{CStr, CString};
use std::io;
use std::net::{IpAddr, Ipv4Addr};

fn invalid(msg: &str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidInput, msg.to_owned())
}

/// Resolves an interface given as IPv4 address or name to its IPv4 address.
pub(crate) fn interface_ipv4(spec: &str) -> io::Result<Ipv4Addr> {
    match spec.parse::<IpAddr>() {
        Ok(IpAddr::V4(ip)) => Ok(ip),
        Ok(IpAddr::V6(_)) => Err(invalid("an IPv6 interface address cannot be used for IPv4")),
        Err(_) => name_to_ipv4(spec),
    }
}

/// Resolves an interface given by name to its index. An IP address is not accepted.
pub(crate) fn interface_index(spec: &str) -> io::Result<u32> {
    if spec.parse::<IpAddr>().is_ok() {
        return Err(invalid("for IPv6 the interface must be given by name"));
    }
    let c = CString::new(spec).map_err(|_| invalid("interface name contains a NUL byte"))?;
    // SAFETY: `c` is a valid NUL-terminated string that outlives the call; `if_nametoindex`
    // only reads it.
    let index = unsafe { libc::if_nametoindex(c.as_ptr()) };
    if index == 0 {
        Err(io::Error::new(
            io::ErrorKind::NotFound,
            format!("network interface `{spec}` not found"),
        ))
    } else {
        Ok(index)
    }
}

/// Owner of the list returned by `getifaddrs`; frees it on drop.
struct IfAddrs(*mut libc::ifaddrs);

impl IfAddrs {
    fn new() -> io::Result<Self> {
        let mut head: *mut libc::ifaddrs = std::ptr::null_mut();
        // SAFETY: `head` is a valid out-pointer; on success it receives a list that we free
        // in `Drop`, on failure it is left untouched and never dereferenced.
        if unsafe { libc::getifaddrs(&mut head) } != 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(Self(head))
    }

    /// First IPv4 address of the interface called `name`.
    fn ipv4_of(&self, name: &str) -> Option<Ipv4Addr> {
        let mut cur = self.0;
        while !cur.is_null() {
            // SAFETY: `cur` is a non-null node of the list owned by `self`, which stays alive
            // for the duration of this borrow.
            let ifa = unsafe { &*cur };
            cur = ifa.ifa_next;
            if ifa.ifa_name.is_null() || ifa.ifa_addr.is_null() {
                continue;
            }
            // SAFETY: `ifa_name` is a non-null NUL-terminated string owned by the list.
            let ifname = unsafe { CStr::from_ptr(ifa.ifa_name) };
            if ifname.to_bytes() != name.as_bytes() {
                continue;
            }
            // SAFETY: `ifa_addr` is non-null and points at a sockaddr whose first field is the
            // address family.
            let family = i32::from(unsafe { (*ifa.ifa_addr).sa_family });
            if family != libc::AF_INET {
                continue;
            }
            // SAFETY: the family is `AF_INET`, so the address is a `sockaddr_in`.
            let sin = unsafe { &*ifa.ifa_addr.cast::<libc::sockaddr_in>() };
            return Some(Ipv4Addr::from(u32::from_be(sin.sin_addr.s_addr)));
        }
        None
    }
}

impl Drop for IfAddrs {
    fn drop(&mut self) {
        // SAFETY: the pointer came from a successful `getifaddrs` and is freed exactly once.
        unsafe { libc::freeifaddrs(self.0) };
    }
}

fn name_to_ipv4(name: &str) -> io::Result<Ipv4Addr> {
    IfAddrs::new()?.ipv4_of(name).ok_or_else(|| {
        io::Error::new(
            io::ErrorKind::NotFound,
            format!("network interface `{name}` not found or has no IPv4 address"),
        )
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn interface_by_ip_needs_no_lookup() {
        assert_eq!(
            interface_ipv4("127.0.0.1").unwrap(),
            Ipv4Addr::new(127, 0, 0, 1)
        );
        assert!(interface_ipv4("::1").is_err());
        assert!(interface_index("::1").is_err());
        assert!(interface_ipv4("no-such-if0").is_err());
    }

    #[test]
    fn loopback_name_resolves() {
        let name = if cfg!(target_os = "linux") {
            "lo"
        } else {
            "lo0"
        };
        assert_eq!(interface_ipv4(name).unwrap(), Ipv4Addr::new(127, 0, 0, 1));
        assert!(interface_index(name).unwrap() > 0);
    }
}
