//! Socket setup for the UDP source: unicast, multicast (IGMPv2/MLD), SSM and interface lookup.
//!
//! This is the only module of the crate that uses `unsafe`: resolving an interface name to an
//! address or index needs `getifaddrs`/`if_nametoindex` from libc. Everything else goes
//! through `socket2`.

use std::ffi::{CStr, CString};
use std::io;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};

use socket2::{Domain, Protocol, SockRef, Socket, Type};

/// Receive buffer requested when the config does not set one. The kernel clamps it to
/// `net.core.rmem_max`.
const DEFAULT_RCVBUF_KB: u32 = 2048;

/// Everything needed to open the receiving socket of one UDP source.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct UdpParams {
    pub addr: IpAddr,
    pub port: u16,
    /// Interface for the multicast join: a name (`eth0`) or an IP address.
    pub interface: Option<String>,
    /// Source address for SSM.
    pub source: Option<IpAddr>,
    pub buffer_kb: Option<u32>,
}

/// The multicast membership of an open socket, kept to renew it later.
#[derive(Debug)]
pub(crate) enum Membership {
    /// Unicast: nothing to join.
    None,
    V4 {
        group: Ipv4Addr,
        interface: Ipv4Addr,
        source: Option<Ipv4Addr>,
    },
    V6 {
        group: Ipv6Addr,
        index: u32,
    },
}

impl Membership {
    /// Sends the join again so routers and snooping switches keep forwarding the group.
    ///
    /// Joining a group the socket already joined fails with `EADDRINUSE`, so this leaves and
    /// joins again; the window in between is a few microseconds.
    pub(crate) fn renew(&self, sock: &SockRef<'_>) -> io::Result<()> {
        match *self {
            Self::None => Ok(()),
            Self::V4 {
                group,
                interface,
                source: None,
            } => {
                let _ = sock.leave_multicast_v4(&group, &interface);
                sock.join_multicast_v4(&group, &interface)
            }
            Self::V4 {
                group,
                interface,
                source: Some(source),
            } => {
                let _ = sock.leave_ssm_v4(&source, &group, &interface);
                sock.join_ssm_v4(&source, &group, &interface)
            }
            Self::V6 { group, index } => {
                let _ = sock.leave_multicast_v6(&group, index);
                sock.join_multicast_v6(&group, index)
            }
        }
    }
}

/// Opens, configures and binds the (non-blocking) socket, and joins the multicast group.
pub(crate) fn open_udp(p: &UdpParams) -> io::Result<(std::net::UdpSocket, Membership)> {
    let domain = if p.addr.is_ipv4() {
        Domain::IPV4
    } else {
        Domain::IPV6
    };
    let socket = Socket::new(domain, Type::DGRAM, Some(Protocol::UDP))?;
    socket.set_reuse_address(true)?;
    if p.addr.is_ipv6() {
        socket.set_only_v6(true)?;
    }
    set_recv_buffer(&socket, p.buffer_kb);

    // A multicast socket binds to the group address itself: the kernel then only delivers
    // datagrams for that group, so two groups on the same port never mix.
    socket.bind(&SocketAddr::new(p.addr, p.port).into())?;

    let membership = join(&socket, p)?;
    socket.set_nonblocking(true)?;
    Ok((socket.into(), membership))
}

fn join(socket: &Socket, p: &UdpParams) -> io::Result<Membership> {
    if !p.addr.is_multicast() {
        return Ok(Membership::None);
    }
    match p.addr {
        IpAddr::V4(group) => {
            let interface = match p.interface.as_deref() {
                Some(spec) => interface_ipv4(spec)?,
                None => Ipv4Addr::UNSPECIFIED,
            };
            let source = match p.source {
                None => None,
                Some(IpAddr::V4(s)) => Some(s),
                Some(IpAddr::V6(_)) => {
                    return Err(invalid("source address family differs from the group"));
                }
            };
            match source {
                Some(s) => socket.join_ssm_v4(&s, &group, &interface)?,
                None => socket.join_multicast_v4(&group, &interface)?,
            }
            Ok(Membership::V4 {
                group,
                interface,
                source,
            })
        }
        IpAddr::V6(group) => {
            if p.source.is_some() {
                return Err(io::Error::new(
                    io::ErrorKind::Unsupported,
                    "source-specific multicast is only supported for IPv4",
                ));
            }
            let index = match p.interface.as_deref() {
                Some(spec) => interface_index(spec)?,
                None => 0,
            };
            socket.join_multicast_v6(&group, index)?;
            Ok(Membership::V6 { group, index })
        }
    }
}

/// Asks for the configured (or default) receive buffer. Best effort: the kernel clamps the
/// value, so a warning is logged when far less than requested was granted.
fn set_recv_buffer(socket: &Socket, kb: Option<u32>) {
    let wanted = kb.unwrap_or(DEFAULT_RCVBUF_KB) as usize * 1024;
    if let Err(e) = socket.set_recv_buffer_size(wanted) {
        tracing::warn!("cannot set the receive buffer to {wanted} bytes: {e}");
        return;
    }
    // Linux reports twice the requested size (bookkeeping overhead), so compare with half.
    match socket.recv_buffer_size() {
        Ok(got) if kb.is_some() && got / 2 < wanted / 2 => tracing::warn!(
            "receive buffer is {got} bytes, less than the {wanted} requested; raise net.core.rmem_max"
        ),
        _ => {}
    }
}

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

/// Resolves an interface given by name to its index. An IP address is not accepted for IPv6.
pub(crate) fn interface_index(spec: &str) -> io::Result<u32> {
    if spec.parse::<IpAddr>().is_ok() {
        return Err(invalid(
            "for IPv6 multicast the interface must be given by name",
        ));
    }
    name_to_index(spec)
}

fn name_to_index(name: &str) -> io::Result<u32> {
    let c = CString::new(name).map_err(|_| invalid("interface name contains a NUL byte"))?;
    // SAFETY: `c` is a valid NUL-terminated string that outlives the call; `if_nametoindex`
    // only reads it.
    let index = unsafe { libc::if_nametoindex(c.as_ptr()) };
    if index == 0 {
        Err(io::Error::new(
            io::ErrorKind::NotFound,
            format!("network interface `{name}` not found"),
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

/// Used by the key normalisation: an interface IP written in any spelling gets one form.
pub(crate) fn normalise_interface(spec: &str) -> String {
    spec.parse::<IpAddr>()
        .map_or_else(|_| spec.to_owned(), |ip| ip.to_string())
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

    #[test]
    fn normalises_interface_spelling() {
        assert_eq!(normalise_interface("::0001"), "::1");
        assert_eq!(normalise_interface("eth0"), "eth0");
    }
}
