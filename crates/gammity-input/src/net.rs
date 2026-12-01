//! Socket setup for the UDP source: unicast, multicast (IGMPv2/MLD), SSM and interface lookup.
//!
//! This is the only module of the crate that uses `unsafe`: resolving an interface name to an
//! address or index needs `getifaddrs`/`if_nametoindex` from libc, and batched receiving
//! needs `recvmmsg` ([`recv_batch`], one system call for up to 32 datagrams on Linux).
//! Everything else goes through `socket2`.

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
    set_busy_poll(&socket, gammity_core::tuning::net_busy_poll_us());
    enable_rx_timestamps(&socket);
    socket.set_nonblocking(true)?;
    Ok((socket.into(), membership))
}

/// `settings.net.busy_poll_us`: `SO_BUSY_POLL` on the socket. Best effort (it needs
/// `CAP_NET_ADMIN`); a refusal is logged once per socket.
#[cfg(target_os = "linux")]
fn set_busy_poll(socket: &Socket, us: u32) {
    if us > 0
        && let Err(e) = socket.set_busy_poll(us)
    {
        tracing::warn!("cannot set SO_BUSY_POLL to {us} µs (needs CAP_NET_ADMIN): {e}");
    }
}

/// `SO_BUSY_POLL` is Linux-only.
#[cfg(not(target_os = "linux"))]
fn set_busy_poll(_socket: &Socket, us: u32) {
    if us > 0 {
        tracing::debug!("settings.net.busy_poll_us needs Linux; ignored");
    }
}

/// Asks the kernel for the arrival time of every datagram (`SO_TIMESTAMPNS`), handed out by
/// [`recv_batch`]. With it, a datagram that waited in the socket buffer (the read window,
/// `settings.udp_read_ms`) keeps its true arrival time. Best effort: without it the arrival
/// time is the moment of the read.
#[cfg(all(target_os = "linux", target_pointer_width = "64"))]
fn enable_rx_timestamps(socket: &Socket) {
    use std::os::fd::AsRawFd;
    let on: libc::c_int = 1;
    // SAFETY: a plain setsockopt on a socket we own, with a pointer to a live `c_int` and
    // its size.
    let r = unsafe {
        libc::setsockopt(
            socket.as_raw_fd(),
            libc::SOL_SOCKET,
            libc::SO_TIMESTAMPNS,
            std::ptr::from_ref(&on).cast(),
            std::mem::size_of::<libc::c_int>() as libc::socklen_t,
        )
    };
    if r != 0 {
        tracing::debug!(
            "SO_TIMESTAMPNS refused: {}; arrival times are read times",
            io::Error::last_os_error()
        );
    }
}

/// Kernel arrival times are only taken on 64-bit Linux (where `timespec` has the layout of
/// `SO_TIMESTAMPNS`).
#[cfg(not(all(target_os = "linux", target_pointer_width = "64")))]
fn enable_rx_timestamps(_socket: &Socket) {}

/// Control buffer per message for one `SCM_TIMESTAMPNS` (a `cmsghdr` and a `timespec`), in
/// `u64`s so it is aligned for `cmsghdr`.
#[cfg(target_os = "linux")]
const CMSG_WORDS: usize = 8;

/// Datagrams read per `recvmmsg` call at most.
pub(crate) const MAX_RECV_BATCH: usize = 32;

/// Reads up to `lens.len()` datagrams that are ready on the non-blocking `socket` into the
/// spare capacity of `slab` with one `recvmmsg` call, each into a slot of `max_datagram`
/// bytes (a longer datagram is truncated, as with `recv`). The datagrams are then moved
/// together, appended to `slab` back to back, and their lengths written to `lens`. Returns
/// how many were read; fewer slots than `lens` are used when the spare capacity is smaller.
/// The kernel arrival time of each datagram goes to `stamps` (same index; `None` when the
/// socket has no `SO_TIMESTAMPNS` or `stamps` is shorter). `WouldBlock` when nothing is
/// ready.
#[cfg(target_os = "linux")]
pub(crate) fn recv_batch<S: std::os::fd::AsFd>(
    socket: &S,
    slab: &mut bytes::BytesMut,
    max_datagram: usize,
    lens: &mut [usize],
    stamps: &mut [Option<std::time::SystemTime>],
) -> io::Result<usize> {
    use std::os::fd::AsRawFd;

    let start = slab.len();
    let spare = slab.spare_capacity_mut();
    let slots = (spare.len() / max_datagram.max(1))
        .min(lens.len())
        .min(MAX_RECV_BATCH);
    if slots == 0 {
        return Err(invalid("no room for a datagram"));
    }
    let base = spare.as_mut_ptr().cast::<u8>();
    let mut iovecs = [libc::iovec {
        iov_base: std::ptr::null_mut(),
        iov_len: 0,
    }; MAX_RECV_BATCH];
    let mut controls = [[0u64; CMSG_WORDS]; MAX_RECV_BATCH];
    // SAFETY: an all-zero mmsghdr is valid (null pointers, zero lengths).
    let mut msgs: [libc::mmsghdr; MAX_RECV_BATCH] = unsafe { std::mem::zeroed() };
    for (i, ((msg, iov), control)) in msgs
        .iter_mut()
        .zip(iovecs.iter_mut())
        .zip(controls.iter_mut())
        .take(slots)
        .enumerate()
    {
        msg.msg_hdr.msg_control = control.as_mut_ptr().cast();
        msg.msg_hdr.msg_controllen = std::mem::size_of_val(control) as _;
        // `base + i * max_datagram` and the slot after it lie inside the spare capacity
        // (`slots * max_datagram <= spare.len()`); `wrapping_add` keeps this safe code.
        iov.iov_base = base.wrapping_add(i * max_datagram).cast();
        iov.iov_len = max_datagram;
        msg.msg_hdr.msg_iov = std::ptr::from_mut(iov);
        msg.msg_hdr.msg_iovlen = 1;
    }
    // SAFETY: every iovec points at its own `max_datagram`-byte slot of the slab's spare
    // capacity, which stays allocated and unaliased (we hold `&mut slab`) during the call;
    // the kernel writes received bytes there and fills in `msg_len`/`msg_flags`. The fd is
    // borrowed for the call; each control pointer points at its own `CMSG_WORDS` words with
    // that length in `msg_controllen`. No address buffers are passed.
    let got = unsafe {
        libc::recvmmsg(
            socket.as_fd().as_raw_fd(),
            msgs.as_mut_ptr(),
            slots as libc::c_uint,
            libc::MSG_DONTWAIT as _,
            std::ptr::null_mut(),
        )
    };
    if got < 0 {
        return Err(io::Error::last_os_error());
    }
    // Non-negative and at most `slots` here.
    let got = got as usize;
    let mut packed = 0usize;
    for (i, (msg, len)) in msgs.iter().zip(lens.iter_mut()).take(got).enumerate() {
        let n = (msg.msg_len as usize).min(max_datagram);
        if i > 0 && n > 0 {
            // SAFETY: the source (slot `i`, `n` bytes just written by the kernel) and the
            // destination (`packed` bytes in, below the slot since `packed <= i *
            // max_datagram`) both lie in the spare capacity; `copy` allows overlap.
            unsafe {
                std::ptr::copy(base.add(i * max_datagram), base.add(packed), n);
            }
        }
        *len = n;
        packed += n;
        if let Some(stamp) = stamps.get_mut(i) {
            *stamp = rx_timestamp(&msg.msg_hdr);
        }
    }
    // SAFETY: the first `packed` bytes of the spare capacity now hold the received datagrams
    // back to back (initialised by the kernel and moved above), and `packed` is within the
    // capacity.
    unsafe { slab.set_len(start + packed) };
    Ok(got)
}

/// The `SCM_TIMESTAMPNS` arrival time in a received message header, if there is one.
#[cfg(target_os = "linux")]
fn rx_timestamp(hdr: &libc::msghdr) -> Option<std::time::SystemTime> {
    // SAFETY: `hdr` was filled in by `recvmmsg`: `msg_control`/`msg_controllen` describe
    // the control buffer the kernel wrote (still alive in the caller), so walking it with
    // the CMSG macros stays inside it; the timestamp is read unaligned from the data of a
    // header whose length covers a `timespec`.
    unsafe {
        let mut c = libc::CMSG_FIRSTHDR(hdr);
        while !c.is_null() {
            let h = &*c;
            if h.cmsg_level == libc::SOL_SOCKET
                && h.cmsg_type == libc::SCM_TIMESTAMPNS
                && h.cmsg_len as usize
                    >= libc::CMSG_LEN(std::mem::size_of::<libc::timespec>() as u32) as usize
            {
                let ts = std::ptr::read_unaligned(libc::CMSG_DATA(c).cast::<libc::timespec>());
                let secs = u64::try_from(ts.tv_sec).ok()?;
                let nanos = u32::try_from(ts.tv_nsec).ok()?;
                return std::time::UNIX_EPOCH.checked_add(std::time::Duration::new(secs, nanos));
            }
            c = libc::CMSG_NXTHDR(hdr, c);
        }
    }
    None
}

/// One datagram per call outside Linux (development platforms).
#[cfg(not(target_os = "linux"))]
pub(crate) fn recv_batch<S: std::os::fd::AsFd>(
    socket: &S,
    slab: &mut bytes::BytesMut,
    max_datagram: usize,
    lens: &mut [usize],
    stamps: &mut [Option<std::time::SystemTime>],
) -> io::Result<usize> {
    if let Some(s) = stamps.first_mut() {
        *s = None;
    }
    if lens.is_empty() || slab.capacity() - slab.len() < max_datagram {
        return Err(invalid("no room for a datagram"));
    }
    let start = slab.len();
    let spare = &mut slab.spare_capacity_mut()[..max_datagram];
    let n = SockRef::from(socket).recv(spare)?.min(max_datagram);
    // SAFETY: `recv` initialised the first `n` bytes of the spare capacity.
    unsafe { slab.set_len(start + n) };
    lens[0] = n;
    Ok(1)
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

/// A network interface of this machine, for the dashboard's interface pickers.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NetInterface {
    /// Interface name (`eth0`).
    pub name: String,
    /// The interface is administratively up.
    pub up: bool,
    /// It is a loopback interface.
    pub loopback: bool,
    /// It can carry multicast.
    pub multicast: bool,
    /// Its IPv4 addresses.
    pub ipv4: Vec<Ipv4Addr>,
    /// Its IPv6 addresses.
    pub ipv6: Vec<std::net::Ipv6Addr>,
}

/// Lists the network interfaces with their addresses (sorted by name).
pub fn list_interfaces() -> io::Result<Vec<NetInterface>> {
    let list = IfAddrs::new()?;
    let mut out: Vec<NetInterface> = Vec::new();
    let mut cur = list.0;
    while !cur.is_null() {
        // SAFETY: `cur` is a non-null node of the list owned by `list`, which stays alive for
        // the whole loop.
        let ifa = unsafe { &*cur };
        cur = ifa.ifa_next;
        if ifa.ifa_name.is_null() {
            continue;
        }
        // SAFETY: `ifa_name` is a non-null NUL-terminated string owned by the list.
        let name = unsafe { CStr::from_ptr(ifa.ifa_name) }
            .to_string_lossy()
            .into_owned();
        let flags = ifa.ifa_flags;
        let at = match out.iter().position(|i| i.name == name) {
            Some(at) => at,
            None => {
                out.push(NetInterface {
                    name,
                    up: flags & (libc::IFF_UP as libc::c_uint) != 0,
                    loopback: flags & (libc::IFF_LOOPBACK as libc::c_uint) != 0,
                    multicast: flags & (libc::IFF_MULTICAST as libc::c_uint) != 0,
                    ipv4: Vec::new(),
                    ipv6: Vec::new(),
                });
                out.len() - 1
            }
        };
        if ifa.ifa_addr.is_null() {
            continue;
        }
        // SAFETY: `ifa_addr` is non-null and points at a sockaddr whose first field is the
        // address family.
        let family = i32::from(unsafe { (*ifa.ifa_addr).sa_family });
        if family == libc::AF_INET {
            // SAFETY: the family is `AF_INET`, so the address is a `sockaddr_in`.
            let sin = unsafe { &*ifa.ifa_addr.cast::<libc::sockaddr_in>() };
            out[at]
                .ipv4
                .push(Ipv4Addr::from(u32::from_be(sin.sin_addr.s_addr)));
        } else if family == libc::AF_INET6 {
            // SAFETY: the family is `AF_INET6`, so the address is a `sockaddr_in6`.
            let sin6 = unsafe { &*ifa.ifa_addr.cast::<libc::sockaddr_in6>() };
            out[at]
                .ipv6
                .push(std::net::Ipv6Addr::from(sin6.sin6_addr.s6_addr));
        }
    }
    out.sort_by(|a, b| a.name.cmp(&b.name));
    Ok(out)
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
    fn recv_batch_packs_datagrams_back_to_back() {
        let rx = std::net::UdpSocket::bind("127.0.0.1:0").unwrap();
        rx.set_nonblocking(true).unwrap();
        let tx = std::net::UdpSocket::bind("127.0.0.1:0").unwrap();
        tx.connect(rx.local_addr().unwrap()).unwrap();
        let sizes = [1316usize, 188, 0, 1500, 7];
        for (i, &n) in sizes.iter().enumerate() {
            tx.send(&vec![u8::try_from(i).unwrap() + 1; n]).unwrap();
        }
        std::thread::sleep(std::time::Duration::from_millis(50));
        let mut slab = bytes::BytesMut::with_capacity(64 * 1024);
        let mut lens = [0usize; MAX_RECV_BATCH];
        let mut got = Vec::new();
        while got.len() < sizes.len() {
            let n = recv_batch(&rx, &mut slab, 2048, &mut lens, &mut []).unwrap();
            assert!(n >= 1);
            for &len in &lens[..n] {
                got.push(slab.split_to(len).to_vec());
            }
        }
        assert!(slab.is_empty());
        for (i, (d, &n)) in got.iter().zip(&sizes).enumerate() {
            assert_eq!(d.len(), n, "datagram {i}");
            assert!(d.iter().all(|&b| usize::from(b) == i + 1), "datagram {i}");
        }
        // Nothing left: would block.
        let e = recv_batch(&rx, &mut slab, 2048, &mut lens, &mut []).unwrap_err();
        assert_eq!(e.kind(), io::ErrorKind::WouldBlock);
    }

    #[test]
    fn recv_batch_truncates_and_uses_only_the_room_there_is() {
        let rx = std::net::UdpSocket::bind("127.0.0.1:0").unwrap();
        rx.set_nonblocking(true).unwrap();
        let tx = std::net::UdpSocket::bind("127.0.0.1:0").unwrap();
        tx.connect(rx.local_addr().unwrap()).unwrap();
        tx.send(&[9u8; 3000]).unwrap();
        tx.send(&[8u8; 100]).unwrap();
        std::thread::sleep(std::time::Duration::from_millis(50));
        // Room for one 2048-byte slot only.
        let mut slab = bytes::BytesMut::with_capacity(3000);
        let mut lens = [0usize; MAX_RECV_BATCH];
        assert_eq!(
            recv_batch(&rx, &mut slab, 2048, &mut lens, &mut []).unwrap(),
            1
        );
        assert_eq!(lens[0], 2048, "truncated to the slot");
        assert!(slab.iter().all(|&b| b == 9));
        // Too little room for another slot.
        assert!(recv_batch(&rx, &mut slab, 2048, &mut lens, &mut []).is_err());
    }

    #[cfg(all(target_os = "linux", target_pointer_width = "64"))]
    #[test]
    fn recv_batch_hands_out_kernel_arrival_times() {
        let rx = Socket::new(Domain::IPV4, Type::DGRAM, Some(Protocol::UDP)).unwrap();
        rx.bind(&"127.0.0.1:0".parse::<SocketAddr>().unwrap().into())
            .unwrap();
        enable_rx_timestamps(&rx);
        let rx: std::net::UdpSocket = rx.into();
        rx.set_nonblocking(true).unwrap();
        let tx = std::net::UdpSocket::bind("127.0.0.1:0").unwrap();
        tx.connect(rx.local_addr().unwrap()).unwrap();
        tx.send(&[1u8; 188]).unwrap();
        std::thread::sleep(std::time::Duration::from_millis(40));
        tx.send(&[2u8; 188]).unwrap();
        std::thread::sleep(std::time::Duration::from_millis(5));
        let mut slab = bytes::BytesMut::with_capacity(64 * 1024);
        let mut lens = [0usize; MAX_RECV_BATCH];
        let mut stamps = [None; MAX_RECV_BATCH];
        let n = recv_batch(&rx, &mut slab, 2048, &mut lens, &mut stamps).unwrap();
        assert_eq!(n, 2);
        let (a, b) = (stamps[0].unwrap(), stamps[1].unwrap());
        let gap = b.duration_since(a).unwrap();
        assert!(gap >= std::time::Duration::from_millis(35), "{gap:?}");
        let age = std::time::SystemTime::now().duration_since(b).unwrap();
        assert!(age < std::time::Duration::from_secs(1), "{age:?}");
    }

    #[test]
    fn a_partial_batch_is_followed_by_would_block() {
        let rx = std::net::UdpSocket::bind("127.0.0.1:0").unwrap();
        rx.set_nonblocking(true).unwrap();
        let tx = std::net::UdpSocket::bind("127.0.0.1:0").unwrap();
        tx.connect(rx.local_addr().unwrap()).unwrap();
        for i in 0..3u8 {
            tx.send(&[i; 1316]).unwrap();
        }
        std::thread::sleep(std::time::Duration::from_millis(30));
        let mut slab = bytes::BytesMut::with_capacity(64 * 1024);
        let mut lens = [0usize; MAX_RECV_BATCH];
        let mut got = 0;
        while got < 3 {
            // Fewer than the slots on offer: the socket held no more.
            let n = recv_batch(&rx, &mut slab, 2048, &mut lens, &mut []).unwrap();
            assert!(n >= 1 && got + n <= 3);
            got += n;
        }
        assert_eq!(slab.len(), 3 * 1316);
        let e = recv_batch(&rx, &mut slab, 2048, &mut lens, &mut []).unwrap_err();
        assert_eq!(e.kind(), io::ErrorKind::WouldBlock);
        // Nothing was written for the empty read.
        assert_eq!(slab.len(), 3 * 1316);
    }

    #[cfg(all(target_os = "linux", target_pointer_width = "64"))]
    #[test]
    fn a_truncated_datagram_keeps_its_arrival_time() {
        let rx = Socket::new(Domain::IPV4, Type::DGRAM, Some(Protocol::UDP)).unwrap();
        rx.bind(&"127.0.0.1:0".parse::<SocketAddr>().unwrap().into())
            .unwrap();
        enable_rx_timestamps(&rx);
        let rx: std::net::UdpSocket = rx.into();
        rx.set_nonblocking(true).unwrap();
        let tx = std::net::UdpSocket::bind("127.0.0.1:0").unwrap();
        tx.connect(rx.local_addr().unwrap()).unwrap();
        tx.send(&[7u8; 3000]).unwrap();
        tx.send(&[8u8; 100]).unwrap();
        std::thread::sleep(std::time::Duration::from_millis(20));
        let mut slab = bytes::BytesMut::with_capacity(64 * 1024);
        let mut lens = [0usize; MAX_RECV_BATCH];
        let mut stamps = [None; MAX_RECV_BATCH];
        let n = recv_batch(&rx, &mut slab, 2048, &mut lens, &mut stamps).unwrap();
        assert_eq!(n, 2);
        assert_eq!(&lens[..2], &[2048, 100], "the long one cut to its slot");
        assert!(slab[..2048].iter().all(|&b| b == 7));
        assert!(slab[2048..].iter().all(|&b| b == 8));
        let (a, b) = (stamps[0].unwrap(), stamps[1].unwrap());
        assert!(b >= a);
        let age = std::time::SystemTime::now().duration_since(a).unwrap();
        assert!(age < std::time::Duration::from_secs(1), "{age:?}");
    }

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
