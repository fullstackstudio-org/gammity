//! Interface lookup for the UDP output (name or IP address to an IPv4 address or an index).
//!
//! This is the only module of the crate that uses `unsafe` besides the pacer's `sys`:
//! resolving an interface name needs `getifaddrs`/`if_nametoindex` from libc. It mirrors the
//! helper of `gammity-input` on purpose (the two crates do not depend on each other). It also
//! asks the kernel over rtnetlink (safe code) which interface a destination is routed through
//! and which qdiscs that interface has, for kernel pacing (`settings.net.txtime`).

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

/// A qdisc that sends a datagram at its `SO_TXTIME` transmit time.
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum PacingQdisc {
    /// `fq` (earliest departure time, `CLOCK_MONOTONIC`).
    Fq,
    /// `etf` (earliest txtime first, `CLOCK_TAI`).
    Etf,
}

#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
impl PacingQdisc {
    /// The qdisc that honours transmit times among the qdisc `kinds` of one interface
    /// (`etf` before `fq`); `None` when there is none (`fq_codel`, `pfifo_fast`, `noqueue`).
    pub(crate) fn among<'a>(kinds: impl IntoIterator<Item = &'a str>) -> Option<Self> {
        let mut found = None;
        for kind in kinds {
            match kind {
                "etf" => return Some(Self::Etf),
                "fq" => found = Some(Self::Fq),
                _ => {}
            }
        }
        found
    }

    /// The qdisc name.
    pub(crate) fn name(self) -> &'static str {
        match self {
            Self::Fq => "fq",
            Self::Etf => "etf",
        }
    }
}

/// The interface the kernel routes `dest` through (`ip route get`).
#[cfg(target_os = "linux")]
pub(crate) fn route_interface(dest: IpAddr) -> io::Result<u32> {
    rtnl::route_oif(dest)
}

/// The interface that has the local address `ip`.
#[cfg(target_os = "linux")]
pub(crate) fn address_interface(ip: IpAddr) -> io::Result<u32> {
    rtnl::addr_index(ip)?.ok_or_else(|| {
        io::Error::new(
            io::ErrorKind::NotFound,
            format!("no interface has the address {ip}"),
        )
    })
}

/// The kinds of every qdisc of interface `index` (root and children).
#[cfg(target_os = "linux")]
pub(crate) fn qdisc_kinds(index: u32) -> io::Result<Vec<String>> {
    Ok(rtnl::qdiscs()?
        .into_iter()
        .filter(|(i, _)| *i == index)
        .map(|(_, kind)| kind)
        .collect())
}

/// The name of interface `index`.
#[cfg(target_os = "linux")]
pub(crate) fn interface_name(index: u32) -> Option<String> {
    rtnl::links()
        .ok()?
        .into_iter()
        .find(|(i, _)| *i == index)
        .map(|(_, name)| name)
}

/// Every interface by name with the kinds of its qdiscs (root and children), read over
/// rtnetlink without privileges. For the read-only checks of `gammity doctor net`.
#[cfg(target_os = "linux")]
pub fn interface_qdiscs() -> io::Result<Vec<(String, Vec<String>)>> {
    let qdiscs = rtnl::qdiscs()?;
    Ok(rtnl::links()?
        .into_iter()
        .map(|(index, name)| {
            let kinds = qdiscs
                .iter()
                .filter(|(i, _)| *i == index)
                .map(|(_, k)| k.clone())
                .collect();
            (name, kinds)
        })
        .collect())
}

/// The interfaces (by name) whose qdiscs honour transmit times.
#[cfg(target_os = "linux")]
pub(crate) fn pacing_interfaces() -> io::Result<Vec<(String, PacingQdisc)>> {
    let qdiscs = rtnl::qdiscs()?;
    let mut out = Vec::new();
    for (index, name) in rtnl::links()? {
        let kinds = qdiscs
            .iter()
            .filter(|(i, _)| *i == index)
            .map(|(_, k)| k.as_str());
        if let Some(q) = PacingQdisc::among(kinds) {
            out.push((name, q));
        }
    }
    Ok(out)
}

/// Route and qdisc lookups over rtnetlink (`NETLINK_ROUTE`), the same requests `ip route get`
/// and `tc qdisc show` make. Plain sockets through socket2 and byte-level message encoding:
/// no `unsafe` here.
#[cfg(target_os = "linux")]
mod rtnl {
    use std::io::{self, Read};
    use std::net::IpAddr;
    use std::time::Duration;

    use socket2::{Domain, Protocol, Socket, Type};

    const NLMSG_HDRLEN: usize = 16;
    const NLM_F_REQUEST: u16 = 0x1;
    const NLM_F_DUMP: u16 = 0x300;
    const NLMSG_ERROR: u16 = 2;
    const NLMSG_DONE: u16 = 3;
    const RTM_GETLINK: u16 = 18;
    const RTM_GETADDR: u16 = 22;
    const RTM_GETROUTE: u16 = 26;
    const RTM_GETQDISC: u16 = 38;
    const IFLA_IFNAME: u16 = 3;
    const IFA_ADDRESS: u16 = 1;
    const IFA_LOCAL: u16 = 2;
    const RTA_DST: u16 = 1;
    const RTA_OIF: u16 = 4;
    const TCA_KIND: u16 = 1;
    /// `sizeof(struct ifinfomsg)`, `ifaddrmsg`, `rtmsg`, `tcmsg`.
    const IFINFOMSG_LEN: usize = 16;
    const IFADDRMSG_LEN: usize = 8;
    const RTMSG_LEN: usize = 12;
    const TCMSG_LEN: usize = 20;

    fn align4(n: usize) -> usize {
        (n + 3) & !3
    }

    fn u32_at(b: &[u8], at: usize) -> Option<u32> {
        Some(u32::from_ne_bytes(b.get(at..at + 4)?.try_into().ok()?))
    }

    fn u16_at(b: &[u8], at: usize) -> Option<u16> {
        Some(u16::from_ne_bytes(b.get(at..at + 2)?.try_into().ok()?))
    }

    /// The attributes (`rtattr`: length, type, value) in `data`.
    pub(super) fn attrs(mut data: &[u8]) -> impl Iterator<Item = (u16, &[u8])> {
        std::iter::from_fn(move || {
            let len = usize::from(u16_at(data, 0)?);
            let kind = u16_at(data, 2)?;
            if len < 4 || len > data.len() {
                return None;
            }
            let value = &data[4..len];
            data = data.get(align4(len)..).unwrap_or(&[]);
            Some((kind & 0x3FFF, value))
        })
    }

    /// One attribute, encoded.
    pub(super) fn attr(kind: u16, value: &[u8]) -> Vec<u8> {
        let len = u16::try_from(4 + value.len()).unwrap_or(u16::MAX);
        let mut out = Vec::with_capacity(align4(usize::from(len)));
        out.extend_from_slice(&len.to_ne_bytes());
        out.extend_from_slice(&kind.to_ne_bytes());
        out.extend_from_slice(value);
        out.resize(align4(out.len()), 0);
        out
    }

    /// Encodes a request message.
    pub(super) fn message(kind: u16, dump: bool, body: &[u8]) -> Vec<u8> {
        let len = NLMSG_HDRLEN + align4(body.len());
        let flags = NLM_F_REQUEST | if dump { NLM_F_DUMP } else { 0 };
        let mut msg = Vec::with_capacity(len);
        msg.extend_from_slice(&u32::try_from(len).unwrap_or(u32::MAX).to_ne_bytes());
        msg.extend_from_slice(&kind.to_ne_bytes());
        msg.extend_from_slice(&flags.to_ne_bytes());
        msg.extend_from_slice(&1u32.to_ne_bytes()); // sequence number
        msg.extend_from_slice(&0u32.to_ne_bytes()); // port id: the kernel assigns one
        msg.extend_from_slice(body);
        msg.resize(len, 0);
        msg
    }

    /// What one received buffer held.
    #[derive(Debug, PartialEq, Eq)]
    pub(super) enum Parsed {
        /// More messages follow (a dump continues in the next buffer).
        More,
        /// The reply is complete.
        Done,
    }

    /// Splits a received buffer into message payloads (appended to `out`). An error message
    /// becomes the error; an acknowledgement or `NLMSG_DONE` ends the reply, and so does the
    /// first message of a reply that is not a dump.
    pub(super) fn parse(buf: &[u8], dump: bool, out: &mut Vec<Vec<u8>>) -> io::Result<Parsed> {
        let mut at = 0;
        while let (Some(len), Some(kind)) = (u32_at(buf, at), u16_at(buf, at + 4)) {
            let len = len as usize;
            if len < NLMSG_HDRLEN || at + len > buf.len() {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "malformed netlink message",
                ));
            }
            let payload = &buf[at + NLMSG_HDRLEN..at + len];
            match kind {
                NLMSG_DONE => return Ok(Parsed::Done),
                NLMSG_ERROR => {
                    let errno = u32_at(payload, 0).map_or(0, |e| e.cast_signed());
                    if errno == 0 {
                        return Ok(Parsed::Done);
                    }
                    return Err(io::Error::from_raw_os_error(-errno));
                }
                _ => {
                    out.push(payload.to_vec());
                    if !dump {
                        return Ok(Parsed::Done);
                    }
                }
            }
            at += align4(len);
        }
        Ok(Parsed::More)
    }

    /// Sends one request to the kernel and collects the payloads of the reply.
    fn request(kind: u16, dump: bool, body: &[u8]) -> io::Result<Vec<Vec<u8>>> {
        let socket = Socket::new(
            Domain::from(libc::AF_NETLINK),
            Type::RAW,
            Some(Protocol::from(libc::NETLINK_ROUTE)),
        )?;
        socket.set_read_timeout(Some(Duration::from_secs(2)))?;
        // An unconnected netlink socket sends to the kernel.
        socket.send(&message(kind, dump, body))?;
        let mut out = Vec::new();
        let mut buf = vec![0u8; 64 * 1024];
        loop {
            let n = (&socket).read(&mut buf)?;
            if n == 0 || parse(&buf[..n], dump, &mut out)? == Parsed::Done {
                return Ok(out);
            }
        }
    }

    fn family(ip: IpAddr) -> u8 {
        match ip {
            IpAddr::V4(_) => libc::AF_INET as u8,
            IpAddr::V6(_) => libc::AF_INET6 as u8,
        }
    }

    fn octets(ip: IpAddr) -> Vec<u8> {
        match ip {
            IpAddr::V4(v4) => v4.octets().to_vec(),
            IpAddr::V6(v6) => v6.octets().to_vec(),
        }
    }

    /// `RTM_GETROUTE` for `dest`: the output interface index.
    pub(super) fn route_oif(dest: IpAddr) -> io::Result<u32> {
        let addr = octets(dest);
        let mut body = vec![0u8; RTMSG_LEN];
        body[0] = family(dest);
        body[1] = u8::try_from(addr.len() * 8).unwrap_or(128); // rtm_dst_len
        body.extend(attr(RTA_DST, &addr));
        let reply = request(RTM_GETROUTE, false, &body)?;
        reply
            .iter()
            .filter_map(|p| p.get(RTMSG_LEN..))
            .flat_map(attrs)
            .find(|(k, _)| *k == RTA_OIF)
            .and_then(|(_, v)| u32_at(v, 0))
            .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, format!("no route to {dest}")))
    }

    /// `RTM_GETADDR` dump: the index of the interface that has `ip`.
    pub(super) fn addr_index(ip: IpAddr) -> io::Result<Option<u32>> {
        let want = octets(ip);
        let mut body = vec![0u8; IFADDRMSG_LEN];
        body[0] = family(ip);
        for p in request(RTM_GETADDR, true, &body)? {
            let Some(index) = u32_at(&p, 4) else { continue };
            let found = p
                .get(IFADDRMSG_LEN..)
                .into_iter()
                .flat_map(attrs)
                .any(|(k, v)| (k == IFA_LOCAL || k == IFA_ADDRESS) && v == want.as_slice());
            if found {
                return Ok(Some(index));
            }
        }
        Ok(None)
    }

    /// `RTM_GETQDISC` dump: `(interface index, kind)` of every qdisc.
    pub(super) fn qdiscs() -> io::Result<Vec<(u32, String)>> {
        let body = [0u8; TCMSG_LEN];
        let mut out = Vec::new();
        for p in request(RTM_GETQDISC, true, &body)? {
            let Some(index) = u32_at(&p, 4) else { continue };
            if let Some((_, kind)) = p
                .get(TCMSG_LEN..)
                .into_iter()
                .flat_map(attrs)
                .find(|(k, _)| *k == TCA_KIND)
            {
                out.push((index, c_string(kind)));
            }
        }
        Ok(out)
    }

    /// `RTM_GETLINK` dump: `(index, name)` of every interface.
    pub(super) fn links() -> io::Result<Vec<(u32, String)>> {
        let body = [0u8; IFINFOMSG_LEN];
        let mut out = Vec::new();
        for p in request(RTM_GETLINK, true, &body)? {
            let Some(index) = u32_at(&p, 4) else { continue };
            if let Some((_, name)) = p
                .get(IFINFOMSG_LEN..)
                .into_iter()
                .flat_map(attrs)
                .find(|(k, _)| *k == IFLA_IFNAME)
            {
                out.push((index, c_string(name)));
            }
        }
        Ok(out)
    }

    fn c_string(b: &[u8]) -> String {
        let end = b.iter().position(|&c| c == 0).unwrap_or(b.len());
        String::from_utf8_lossy(&b[..end]).into_owned()
    }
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
    fn pacing_qdisc_is_fq_or_etf() {
        assert_eq!(PacingQdisc::among(["fq"]), Some(PacingQdisc::Fq));
        assert_eq!(
            PacingQdisc::among(["mq", "fq", "fq"]),
            Some(PacingQdisc::Fq)
        );
        assert_eq!(
            PacingQdisc::among(["mqprio", "etf", "fq"]),
            Some(PacingQdisc::Etf)
        );
        assert_eq!(PacingQdisc::among(["fq_codel"]), None);
        assert_eq!(PacingQdisc::among(["mq", "pfifo_fast"]), None);
        assert_eq!(PacingQdisc::among(["noqueue"]), None);
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn netlink_messages_round_trip() {
        let a = rtnl::attr(4, &7u32.to_ne_bytes());
        assert_eq!(a.len(), 8);
        let b = rtnl::attr(1, b"fq\0");
        assert_eq!(b.len(), 8, "padded to 4 bytes");
        let joined = [a, b].concat();
        let parsed: Vec<_> = rtnl::attrs(&joined).collect();
        assert_eq!(
            parsed,
            vec![(4, &7u32.to_ne_bytes()[..]), (1, &b"fq\0"[..])]
        );

        let msg = rtnl::message(38, true, &[0u8; 20]);
        assert_eq!(msg.len(), 36);
        assert_eq!(u32::from_ne_bytes(msg[0..4].try_into().unwrap()), 36);
        // Two replies of a dump, then DONE.
        let mut buf = rtnl::message(36, false, &[1u8; 4]);
        buf.extend(rtnl::message(36, false, &[2u8; 4]));
        let mut out = Vec::new();
        assert_eq!(
            rtnl::parse(&buf, true, &mut out).unwrap(),
            rtnl::Parsed::More
        );
        buf.extend(rtnl::message(3, false, &[0u8; 4]));
        out.clear();
        assert_eq!(
            rtnl::parse(&buf, true, &mut out).unwrap(),
            rtnl::Parsed::Done
        );
        assert_eq!(out, vec![vec![1u8; 4], vec![2u8; 4]]);
        // An error message carries a negative errno.
        let err = rtnl::message(2, false, &(-libc::ENODEV).to_ne_bytes());
        let e = rtnl::parse(&err, false, &mut out).unwrap_err();
        assert_eq!(e.raw_os_error(), Some(libc::ENODEV));
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn loopback_route_and_qdiscs_are_found() {
        let lo = interface_index("lo").unwrap();
        assert_eq!(route_interface("127.0.0.1".parse().unwrap()).unwrap(), lo);
        assert_eq!(address_interface("127.0.0.1".parse().unwrap()).unwrap(), lo);
        // Loopback has `noqueue` (or a qdisc someone added); the dump itself must work.
        qdisc_kinds(lo).unwrap();
        pacing_interfaces().unwrap();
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
