//! Operating-system helpers of the pacer: batched sends and thread tuning.
//!
//! This module uses `unsafe` for three libc calls that std and socket2 do not offer:
//! `sendmmsg` (one system call for a batch of datagrams), `prctl(PR_SET_TIMERSLACK)` and
//! `sched_setscheduler(SCHED_FIFO)`. Everything is Linux-only; other Unix systems (macOS for
//! development) fall back to one `send` per datagram and skip the tuning. The UDP output
//! without CBR uses the same batched send ([`send_some`]).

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
    let mut result = BatchResult::default();
    let mut done = 0;
    while done < datagrams.len() {
        match send_some(socket, &datagrams[done..]) {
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
    use std::os::fd::AsRawFd;

    let n = datagrams.len().min(MAX_BATCH);
    if n == 0 {
        return Ok(0);
    }
    let mut iovecs = [libc::iovec {
        iov_base: std::ptr::null_mut(),
        iov_len: 0,
    }; MAX_BATCH];
    // SAFETY: an all-zero mmsghdr is valid (null pointers, zero lengths).
    let mut msgs: [libc::mmsghdr; MAX_BATCH] = unsafe { std::mem::zeroed() };
    for ((msg, iov), d) in msgs.iter_mut().zip(iovecs.iter_mut()).zip(datagrams) {
        iov.iov_base = d.as_ptr().cast_mut().cast();
        iov.iov_len = d.len();
        msg.msg_hdr.msg_iov = std::ptr::from_mut(iov);
        msg.msg_hdr.msg_iovlen = 1;
    }
    // `n` is at most MAX_BATCH, so it fits.
    let len = n as libc::c_uint;
    // SAFETY: `msgs` holds `n` initialised mmsghdr structs whose iovecs point at the live
    // datagram slices; the kernel only reads them (and writes `msg_len`). The socket fd is
    // borrowed for the duration of the call.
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
    // Non-negative and at most `n` here. Zero (nothing sent, no error) is counted as an
    // error by the callers through `Other`, so they never spin.
    match sent as usize {
        0 => Err(io::Error::other("sendmmsg sent nothing")),
        k => Ok(k),
    }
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

    #[test]
    fn batch_reaches_a_receiver_in_order() {
        let rx = UdpSocket::bind("127.0.0.1:0").unwrap();
        let tx = UdpSocket::bind("127.0.0.1:0").unwrap();
        tx.connect(rx.local_addr().unwrap()).unwrap();
        tx.set_nonblocking(true).unwrap();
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
}
