//! Operating-system helpers of the pacer: batched sends, kernel pacing and thread tuning.
//!
//! This module uses `unsafe` for libc calls that std and socket2 do not offer: `sendmmsg`
//! (one system call for a batch of datagrams, optionally with a control message per
//! message), `setsockopt(SO_TXTIME)`, `clock_gettime`, `prctl(PR_SET_TIMERSLACK)` and
//! `sched_setscheduler(SCHED_FIFO)`. Everything is Linux-only; other Unix systems (macOS for
//! development) fall back to one `send` per datagram, have no kernel pacing or GSO and skip
//! the tuning. The UDP output without CBR uses the same batched send ([`send_some`], or
//! [`send_some_gso`] for unicast).
//!
//! # Control messages
//!
//! Kernel pacing attaches `SCM_TXTIME` (a `u64` transmit time in nanoseconds of the socket's
//! `SO_TXTIME` clock) to every datagram; UDP GSO attaches `UDP_SEGMENT` (a `u16` segment size)
//! to a message that carries several datagrams of the same size, which the kernel splits
//! into datagrams again. Both are encoded as `Cmsg`: a `cmsghdr` followed by the value, laid
//! out exactly as `CMSG_SPACE` describes (checked at compile time and in the tests).

use std::io;
use std::net::UdpSocket;
use std::os::fd::AsFd;

/// Result of sending one batch.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub(crate) struct BatchResult {
    /// Datagrams handed to the kernel.
    pub sent: usize,
    /// Datagrams dropped because the send buffer was full (`EAGAIN`).
    pub would_block: usize,
    /// Datagrams refused by the peer (ICMP port unreachable, `ECONNREFUSED`).
    pub refused: usize,
    /// Datagrams lost to other errors.
    pub errors: usize,
    /// The last other error, for logging.
    pub last_error: Option<io::ErrorKind>,
}

impl BatchResult {
    fn record(&mut self, e: &io::Error, remaining: usize) -> usize {
        match e.kind() {
            // A full send buffer: the rest of the batch would fail too; drop it.
            io::ErrorKind::WouldBlock => {
                self.would_block += remaining;
                remaining
            }
            io::ErrorKind::ConnectionRefused => {
                self.refused += 1;
                1
            }
            kind => {
                self.errors += 1;
                self.last_error = Some(kind);
                1
            }
        }
    }
}

/// Datagrams handed to the kernel per system call at most.
pub(crate) const MAX_BATCH: usize = 64;

/// Sends `datagrams` in order on the connected, non-blocking `socket`. Errors are counted
/// and skipped (a full send buffer drops the rest of the batch); it never waits.
pub(crate) fn send_batch(socket: &UdpSocket, datagrams: &[&[u8]]) -> BatchResult {
    send_batch_at(socket, datagrams, None)
}

/// [`send_batch`] with a transmit time per datagram (`txtimes[i]` for `datagrams[i]`, in
/// nanoseconds of the socket's `SO_TXTIME` clock) when `txtimes` is given.
pub(crate) fn send_batch_at(
    socket: &UdpSocket,
    datagrams: &[&[u8]],
    txtimes: Option<&[u64]>,
) -> BatchResult {
    let mut result = BatchResult::default();
    let mut done = 0;
    while done < datagrams.len() {
        let sent = match txtimes {
            Some(t) => send_some_at(socket, &datagrams[done..], &t[done..]),
            None => send_some(socket, &datagrams[done..]),
        };
        match sent {
            Ok(n) => {
                result.sent += n;
                done += n;
            }
            Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
            Err(e) => done += result.record(&e, datagrams.len() - done),
        }
    }
    result
}

/// One system call: sends the front of `datagrams` (at most [`MAX_BATCH`] of them) on the
/// connected, non-blocking `socket` with `sendmmsg`. Returns how many were sent (at least
/// one unless `datagrams` is empty), or the error of the first datagram.
#[cfg(any(target_os = "linux", target_os = "android"))]
pub(crate) fn send_some<S: AsFd>(socket: &S, datagrams: &[&[u8]]) -> io::Result<usize> {
    let n = datagrams.len().min(MAX_BATCH);
    let mut iovecs = iovecs(&datagrams[..n]);
    // SAFETY: an all-zero mmsghdr is valid (null pointers, zero lengths).
    let mut msgs: [libc::mmsghdr; MAX_BATCH] = unsafe { std::mem::zeroed() };
    for (msg, iov) in msgs.iter_mut().zip(iovecs.iter_mut()).take(n) {
        msg.msg_hdr.msg_iov = std::ptr::from_mut(iov);
        msg.msg_hdr.msg_iovlen = 1;
    }
    sendmmsg(socket, &mut msgs[..n])
}

/// One `send` per call outside Linux (development platforms): sends the first datagram.
#[cfg(not(any(target_os = "linux", target_os = "android")))]
pub(crate) fn send_some<S: AsFd>(socket: &S, datagrams: &[&[u8]]) -> io::Result<usize> {
    let Some(first) = datagrams.first() else {
        return Ok(0);
    };
    socket2::SockRef::from(socket).send(first)?;
    Ok(1)
}

/// [`send_some`] with an `SCM_TXTIME` control message per datagram: `txtimes[i]` is the
/// transmit time of `datagrams[i]` in nanoseconds of the clock given to [`enable_txtime`].
#[cfg(any(target_os = "linux", target_os = "android"))]
pub(crate) fn send_some_at<S: AsFd>(
    socket: &S,
    datagrams: &[&[u8]],
    txtimes: &[u64],
) -> io::Result<usize> {
    let n = datagrams.len().min(txtimes.len()).min(MAX_BATCH);
    let mut iovecs = iovecs(&datagrams[..n]);
    let mut cmsgs = [Cmsg::txtime(0); MAX_BATCH];
    // SAFETY: an all-zero mmsghdr is valid (null pointers, zero lengths).
    let mut msgs: [libc::mmsghdr; MAX_BATCH] = unsafe { std::mem::zeroed() };
    for (((msg, iov), cmsg), &at) in msgs
        .iter_mut()
        .zip(iovecs.iter_mut())
        .zip(cmsgs.iter_mut())
        .zip(txtimes)
        .take(n)
    {
        *cmsg = Cmsg::txtime(at);
        msg.msg_hdr.msg_iov = std::ptr::from_mut(iov);
        msg.msg_hdr.msg_iovlen = 1;
        msg.msg_hdr.msg_control = std::ptr::from_mut(cmsg).cast();
        msg.msg_hdr.msg_controllen = std::mem::size_of::<Cmsg<u64>>() as _;
    }
    sendmmsg(socket, &mut msgs[..n])
}

/// No control messages outside Linux: plain sends (kernel pacing is never enabled there).
#[cfg(not(any(target_os = "linux", target_os = "android")))]
pub(crate) fn send_some_at<S: AsFd>(
    socket: &S,
    datagrams: &[&[u8]],
    _txtimes: &[u64],
) -> io::Result<usize> {
    send_some(socket, datagrams)
}

/// Largest UDP payload of one GSO message (below the IPv4 limit of 65507 bytes).
#[cfg_attr(not(any(target_os = "linux", target_os = "android")), allow(dead_code))]
pub(crate) const GSO_MAX_BYTES: usize = 65_000;
/// Most datagrams per GSO message (the kernel's `UDP_MAX_SEGMENTS` is at least 64).
#[cfg_attr(not(any(target_os = "linux", target_os = "android")), allow(dead_code))]
pub(crate) const GSO_MAX_SEGMENTS: usize = 64;

/// Groups the front of `datagrams` (at most [`MAX_BATCH`]) into GSO messages: a run of
/// datagrams of the same size, optionally ended by one shorter datagram (the kernel allows a
/// short last segment), of at most `max_bytes` and `max_segments`. Returns `(datagrams,
/// segment size)` per message.
#[cfg_attr(not(any(target_os = "linux", target_os = "android")), allow(dead_code))]
pub(crate) fn gso_runs(
    datagrams: &[&[u8]],
    max_bytes: usize,
    max_segments: usize,
) -> Vec<(usize, usize)> {
    let datagrams = &datagrams[..datagrams.len().min(MAX_BATCH)];
    let mut runs = Vec::new();
    let mut i = 0;
    while i < datagrams.len() {
        let seg = datagrams[i].len();
        let mut k = 1;
        let mut bytes = seg;
        while seg > 0 && i + k < datagrams.len() && k < max_segments {
            let len = datagrams[i + k].len();
            if len == 0 || len > seg || bytes + len > max_bytes {
                break;
            }
            k += 1;
            bytes += len;
            if len < seg {
                // A shorter datagram can only be the last segment.
                break;
            }
        }
        runs.push((k, seg));
        i += k;
    }
    runs
}

/// One system call for unicast: sends the front of `datagrams` with `sendmmsg`, where every
/// run of same-size datagrams travels as one message with a `UDP_SEGMENT` control message
/// (UDP GSO: the kernel splits it again, so the stack is traversed once per run). The
/// datagrams on the wire are the same as with [`send_some`]. Returns how many datagrams were
/// sent, or the error of the first message; `EIO`/`EINVAL` mean the path cannot do GSO (the
/// caller then falls back to [`send_some`]).
#[cfg(any(target_os = "linux", target_os = "android"))]
pub(crate) fn send_some_gso<S: AsFd>(socket: &S, datagrams: &[&[u8]]) -> io::Result<usize> {
    let n = datagrams.len().min(MAX_BATCH);
    let runs = gso_runs(&datagrams[..n], GSO_MAX_BYTES, GSO_MAX_SEGMENTS);
    let mut iovecs = iovecs(&datagrams[..n]);
    let mut cmsgs = [Cmsg::udp_segment(0); MAX_BATCH];
    // SAFETY: an all-zero mmsghdr is valid (null pointers, zero lengths).
    let mut msgs: [libc::mmsghdr; MAX_BATCH] = unsafe { std::mem::zeroed() };
    let mut first = 0;
    for ((msg, cmsg), &(k, seg)) in msgs.iter_mut().zip(cmsgs.iter_mut()).zip(&runs) {
        msg.msg_hdr.msg_iov = std::ptr::from_mut(&mut iovecs[first]);
        msg.msg_hdr.msg_iovlen = k as _;
        if k > 1 {
            // Runs only form below GSO_MAX_BYTES, so the segment size fits.
            *cmsg = Cmsg::udp_segment(u16::try_from(seg).unwrap_or(u16::MAX));
            msg.msg_hdr.msg_control = std::ptr::from_mut(cmsg).cast();
            msg.msg_hdr.msg_controllen = std::mem::size_of::<Cmsg<u16>>() as _;
        }
        first += k;
    }
    let sent = sendmmsg(socket, &mut msgs[..runs.len()])?;
    Ok(runs[..sent].iter().map(|&(k, _)| k).sum())
}

/// Outside Linux there is no GSO: the same as [`send_some`].
#[cfg(not(any(target_os = "linux", target_os = "android")))]
pub(crate) fn send_some_gso<S: AsFd>(socket: &S, datagrams: &[&[u8]]) -> io::Result<usize> {
    send_some(socket, datagrams)
}

/// One iovec per datagram (unused entries empty).
#[cfg(any(target_os = "linux", target_os = "android"))]
fn iovecs(datagrams: &[&[u8]]) -> [libc::iovec; MAX_BATCH] {
    let mut iovecs = [libc::iovec {
        iov_base: std::ptr::null_mut(),
        iov_len: 0,
    }; MAX_BATCH];
    for (iov, d) in iovecs.iter_mut().zip(datagrams) {
        iov.iov_base = d.as_ptr().cast_mut().cast();
        iov.iov_len = d.len();
    }
    iovecs
}

/// The `sendmmsg` call shared by the senders above.
#[cfg(any(target_os = "linux", target_os = "android"))]
fn sendmmsg<S: AsFd>(socket: &S, msgs: &mut [libc::mmsghdr]) -> io::Result<usize> {
    use std::os::fd::AsRawFd;

    if msgs.is_empty() {
        return Ok(0);
    }
    // At most MAX_BATCH messages, so it fits.
    let len = msgs.len() as libc::c_uint;
    // SAFETY: `msgs` holds initialised mmsghdr structs whose iovecs (and control buffers, if
    // any) point at memory the caller keeps alive for the duration of the call; the kernel
    // only reads them (and writes `msg_len`). The socket fd is borrowed for the call.
    let sent = unsafe {
        libc::sendmmsg(
            socket.as_fd().as_raw_fd(),
            msgs.as_mut_ptr(),
            len,
            libc::MSG_DONTWAIT as _,
        )
    };
    if sent < 0 {
        return Err(io::Error::last_os_error());
    }
    // Non-negative and at most `len` here. Zero (nothing sent, no error) is counted as an
    // error by the callers through `Other`, so they never spin.
    match sent as usize {
        0 => Err(io::Error::other("sendmmsg sent nothing")),
        k => Ok(k),
    }
}

/// `SO_TXTIME`, also the `SCM_TXTIME` message type (asm-generic value, used by x86 and arm).
#[cfg(any(target_os = "linux", target_os = "android"))]
const SO_TXTIME: libc::c_int = 61;
/// `SOL_UDP`.
#[cfg(any(target_os = "linux", target_os = "android"))]
const SOL_UDP: libc::c_int = 17;

/// A control message: a `cmsghdr` followed by one value, as `CMSG_SPACE(size_of::<T>())`
/// lays it out on Linux. Aligned to 8 (the size of a C `long` on the 64-bit targets we build):
/// musl's `cmsghdr` only has 4-byte alignment, which would make `Cmsg<u16>` shorter than
/// `CMSG_SPACE(2)`; glibc's is already 8-aligned, so nothing changes there.
#[cfg(any(target_os = "linux", target_os = "android"))]
#[repr(C, align(8))]
#[derive(Clone, Copy)]
pub(crate) struct Cmsg<T: Copy> {
    hdr: libc::cmsghdr,
    value: T,
}

/// `CMSG_ALIGN`: control data is aligned to the size of a C `long`.
#[cfg(any(target_os = "linux", target_os = "android"))]
const fn cmsg_align(len: usize) -> usize {
    let a = std::mem::size_of::<libc::c_long>();
    (len + a - 1) & !(a - 1)
}

// The value must sit where `CMSG_DATA` points and the struct must be `CMSG_SPACE` long.
#[cfg(any(target_os = "linux", target_os = "android"))]
const _: () = {
    let data = cmsg_align(std::mem::size_of::<libc::cmsghdr>());
    assert!(std::mem::offset_of!(Cmsg<u64>, value) == data);
    assert!(std::mem::offset_of!(Cmsg<u16>, value) == data);
    assert!(std::mem::size_of::<Cmsg<u64>>() == data + cmsg_align(8));
    assert!(std::mem::size_of::<Cmsg<u16>>() == data + cmsg_align(2));
};

#[cfg(any(target_os = "linux", target_os = "android"))]
impl<T: Copy> Cmsg<T> {
    fn new(level: libc::c_int, kind: libc::c_int, value: T) -> Self {
        // SAFETY: cmsghdr is a plain C struct of integers (musl adds padding fields); all
        // zeros is a valid value.
        let mut hdr: libc::cmsghdr = unsafe { std::mem::zeroed() };
        // CMSG_LEN(size_of::<T>()): small, fits every `cmsg_len` type.
        hdr.cmsg_len =
            (cmsg_align(std::mem::size_of::<libc::cmsghdr>()) + std::mem::size_of::<T>()) as _;
        hdr.cmsg_level = level;
        hdr.cmsg_type = kind;
        Self { hdr, value }
    }
}

#[cfg(any(target_os = "linux", target_os = "android"))]
impl Cmsg<u64> {
    /// `SCM_TXTIME`: transmit time in nanoseconds of the socket's `SO_TXTIME` clock.
    pub(crate) fn txtime(at_ns: u64) -> Self {
        Self::new(libc::SOL_SOCKET, SO_TXTIME, at_ns)
    }
}

#[cfg(any(target_os = "linux", target_os = "android"))]
impl Cmsg<u16> {
    /// `UDP_SEGMENT`: the GSO segment size in bytes.
    pub(crate) fn udp_segment(size: u16) -> Self {
        Self::new(SOL_UDP, libc::UDP_SEGMENT, size)
    }
}

/// The clock of the transmit times handed to the kernel. The `fq` qdisc compares them with
/// `CLOCK_MONOTONIC`; `etf` needs `CLOCK_TAI`.
#[cfg_attr(not(any(target_os = "linux", target_os = "android")), allow(dead_code))]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum TxClock {
    /// `CLOCK_MONOTONIC`, for `fq`.
    Monotonic,
    /// `CLOCK_TAI`, for `etf` (needs `CAP_NET_ADMIN`).
    Tai,
}

/// Turns on `SO_TXTIME` with `clock`: from now on a datagram sent with an `SCM_TXTIME`
/// control message leaves at that time when the qdisc of the interface honours it.
#[cfg(any(target_os = "linux", target_os = "android"))]
pub(crate) fn enable_txtime<S: AsFd>(socket: &S, clock: TxClock) -> io::Result<()> {
    use std::os::fd::AsRawFd;

    let cfg = libc::sock_txtime {
        clockid: clock_id(clock),
        flags: 0,
    };
    // SAFETY: `cfg` is a valid sock_txtime that outlives the call; the kernel copies it. The
    // socket fd is borrowed for the call.
    let ret = unsafe {
        libc::setsockopt(
            socket.as_fd().as_raw_fd(),
            libc::SOL_SOCKET,
            SO_TXTIME,
            std::ptr::from_ref(&cfg).cast(),
            std::mem::size_of::<libc::sock_txtime>() as libc::socklen_t,
        )
    };
    if ret == 0 {
        Ok(())
    } else {
        Err(io::Error::last_os_error())
    }
}

/// No kernel pacing outside Linux.
#[cfg(not(any(target_os = "linux", target_os = "android")))]
#[allow(dead_code)]
pub(crate) fn enable_txtime<S: AsFd>(_socket: &S, _clock: TxClock) -> io::Result<()> {
    Err(io::Error::new(
        io::ErrorKind::Unsupported,
        "SO_TXTIME needs Linux",
    ))
}

#[cfg(any(target_os = "linux", target_os = "android"))]
fn clock_id(clock: TxClock) -> libc::clockid_t {
    match clock {
        TxClock::Monotonic => libc::CLOCK_MONOTONIC,
        TxClock::Tai => libc::CLOCK_TAI,
    }
}

/// The current time of `clock` in nanoseconds.
#[cfg(any(target_os = "linux", target_os = "android"))]
pub(crate) fn clock_ns(clock: TxClock) -> u64 {
    let mut ts = libc::timespec {
        tv_sec: 0,
        tv_nsec: 0,
    };
    // SAFETY: `ts` is a valid out-pointer for the call; both clock ids exist on Linux.
    unsafe { libc::clock_gettime(clock_id(clock), &raw mut ts) };
    let secs = u64::try_from(ts.tv_sec).unwrap_or(0);
    let nanos = u64::try_from(ts.tv_nsec).unwrap_or(0);
    secs * 1_000_000_000 + nanos
}

/// Outside Linux transmit times are never used.
#[cfg(not(any(target_os = "linux", target_os = "android")))]
pub(crate) fn clock_ns(_clock: TxClock) -> u64 {
    0
}

/// Tunes the calling thread for precise wake-ups: 1 ns timer slack, and `SCHED_FIFO` when
/// `realtime` is set and the process may use it (`CAP_SYS_NICE` or an `RLIMIT_RTPRIO`). Never
/// fails; returns whether `SCHED_FIFO` is active.
#[cfg(target_os = "linux")]
pub(crate) fn tune_current_thread(realtime: bool) -> bool {
    // SAFETY: PR_SET_TIMERSLACK takes an unsigned long and only affects the calling thread.
    unsafe {
        libc::prctl(libc::PR_SET_TIMERSLACK, 1 as libc::c_ulong, 0, 0, 0);
    }
    if !realtime {
        return false;
    }
    // musl's sched_param has extra (unused) fields, so start from all zeros and set only
    // the priority instead of using a struct literal.
    // SAFETY: sched_param is a plain C struct of integers; all zeros is a valid value.
    let mut param: libc::sched_param = unsafe { std::mem::zeroed() };
    param.sched_priority = PACER_RT_PRIORITY;
    // SAFETY: pid 0 is the calling thread; `param` is a valid sched_param for the call.
    let ret = unsafe { libc::sched_setscheduler(0, libc::SCHED_FIFO, &raw const param) };
    if ret == 0 {
        true
    } else {
        tracing::debug!(
            "CBR pacer runs without SCHED_FIFO: {}",
            io::Error::last_os_error()
        );
        false
    }
}

/// Tunes the calling thread (no-op outside Linux).
#[cfg(not(target_os = "linux"))]
pub(crate) fn tune_current_thread(_realtime: bool) -> bool {
    false
}

/// `SCHED_FIFO` priority of the pacer: low, so it only preempts normal threads.
#[cfg(target_os = "linux")]
const PACER_RT_PRIORITY: libc::c_int = 10;

#[cfg(test)]
mod tests {
    use super::*;

    fn pair() -> (UdpSocket, UdpSocket) {
        let rx = UdpSocket::bind("127.0.0.1:0").unwrap();
        let tx = UdpSocket::bind("127.0.0.1:0").unwrap();
        tx.connect(rx.local_addr().unwrap()).unwrap();
        tx.set_nonblocking(true).unwrap();
        rx.set_read_timeout(Some(std::time::Duration::from_secs(2)))
            .unwrap();
        (rx, tx)
    }

    #[test]
    fn batch_reaches_a_receiver_in_order() {
        let (rx, tx) = pair();
        let a = [1u8; 100];
        let b = [2u8; 200];
        let result = send_batch(&tx, &[&a, &b]);
        assert_eq!(result.sent, 2);
        let mut buf = [0u8; 300];
        assert_eq!(rx.recv(&mut buf).unwrap(), 100);
        assert_eq!(buf[0], 1);
        assert_eq!(rx.recv(&mut buf).unwrap(), 200);
        assert_eq!(buf[0], 2);
    }

    #[test]
    fn gso_runs_group_equal_sizes_with_a_short_tail() {
        let full = [0u8; 1316];
        let short = [0u8; 564];
        let d: Vec<&[u8]> = vec![&full, &full, &full, &short, &full, &short, &short];
        assert_eq!(
            gso_runs(&d, GSO_MAX_BYTES, GSO_MAX_SEGMENTS),
            vec![(4, 1316), (2, 1316), (1, 564)]
        );
        // A bigger datagram starts a new run.
        let d: Vec<&[u8]> = vec![&short, &full, &full];
        assert_eq!(
            gso_runs(&d, GSO_MAX_BYTES, GSO_MAX_SEGMENTS),
            vec![(1, 564), (2, 1316)]
        );
        // Byte and segment limits split long runs.
        let d: Vec<&[u8]> = vec![&full; 60];
        let runs = gso_runs(&d, GSO_MAX_BYTES, GSO_MAX_SEGMENTS);
        assert_eq!(runs, vec![(49, 1316), (11, 1316)]);
        let runs = gso_runs(&d, GSO_MAX_BYTES, 16);
        assert_eq!(runs.iter().map(|r| r.0).sum::<usize>(), 60);
        assert!(runs.iter().all(|r| r.0 <= 16));
        // Never more than MAX_BATCH datagrams; empty input, no runs.
        let d: Vec<&[u8]> = vec![&short; 100];
        assert_eq!(gso_runs(&d, usize::MAX, usize::MAX), vec![(MAX_BATCH, 564)]);
        assert!(gso_runs(&[], GSO_MAX_BYTES, GSO_MAX_SEGMENTS).is_empty());
    }

    #[test]
    fn gso_send_delivers_the_same_datagrams() {
        let (rx, tx) = pair();
        let mut d: Vec<Vec<u8>> = (0..5u8).map(|i| vec![i; 1316]).collect();
        d.push(vec![9; 376]);
        let slices: Vec<&[u8]> = d.iter().map(Vec::as_slice).collect();
        let mut sent = 0;
        while sent < slices.len() {
            sent += send_some_gso(&tx, &slices[sent..]).unwrap();
        }
        let mut buf = [0u8; 2000];
        for want in &d {
            let n = rx.recv(&mut buf).unwrap();
            assert_eq!(&buf[..n], want.as_slice());
        }
    }

    #[cfg(any(target_os = "linux", target_os = "android"))]
    #[test]
    fn cmsgs_are_encoded_like_the_c_macros() {
        fn check<T: Copy + PartialEq + std::fmt::Debug>(
            mut c: Cmsg<T>,
            level: libc::c_int,
            kind: libc::c_int,
            value: T,
        ) {
            // SAFETY: test only; an all-zero msghdr is valid.
            let mut msg: libc::msghdr = unsafe { std::mem::zeroed() };
            msg.msg_control = std::ptr::from_mut(&mut c).cast();
            msg.msg_controllen = std::mem::size_of::<Cmsg<T>>() as _;
            let size = u32::try_from(std::mem::size_of::<T>()).unwrap();
            // SAFETY: the C macros on a msghdr whose control buffer is `c`, alive here.
            unsafe {
                assert_eq!(
                    std::mem::size_of::<Cmsg<T>>(),
                    libc::CMSG_SPACE(size) as usize
                );
                let hdr = libc::CMSG_FIRSTHDR(&raw const msg);
                assert!(!hdr.is_null());
                assert_eq!((*hdr).cmsg_len as usize, libc::CMSG_LEN(size) as usize);
                assert_eq!((*hdr).cmsg_level, level);
                assert_eq!((*hdr).cmsg_type, kind);
                let data = libc::CMSG_DATA(hdr).cast::<T>();
                assert_eq!(data.read_unaligned(), value);
                // Exactly one message.
                assert!(libc::CMSG_NXTHDR(&raw const msg, hdr).is_null());
            }
        }
        let t = 0x0123_4567_89ab_cdef_u64;
        check(Cmsg::txtime(t), libc::SOL_SOCKET, 61, t);
        check(Cmsg::udp_segment(1316), 17, libc::UDP_SEGMENT, 1316u16);
    }

    #[cfg(any(target_os = "linux", target_os = "android"))]
    #[test]
    fn txtime_sends_reach_the_receiver_in_order() {
        // Loopback has no qdisc, so the transmit times are accepted and ignored.
        let (rx, tx) = pair();
        enable_txtime(&tx, TxClock::Monotonic).unwrap();
        let now = clock_ns(TxClock::Monotonic);
        assert!(now > 0);
        let d: Vec<Vec<u8>> = (0..10u8).map(|i| vec![i; 1316]).collect();
        let slices: Vec<&[u8]> = d.iter().map(Vec::as_slice).collect();
        let times: Vec<u64> = (0..10u64).map(|i| now + i * 100_000).collect();
        let r = send_batch_at(&tx, &slices, Some(&times));
        assert_eq!(r.sent, 10, "{r:?}");
        let mut buf = [0u8; 2000];
        for want in &d {
            let n = rx.recv(&mut buf).unwrap();
            assert_eq!(&buf[..n], want.as_slice());
        }
    }

    #[cfg(not(any(target_os = "linux", target_os = "android")))]
    #[test]
    fn no_kernel_pacing_outside_linux() {
        let (_rx, tx) = pair();
        assert!(enable_txtime(&tx, TxClock::Monotonic).is_err());
    }
}
