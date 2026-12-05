//! The thin unsafe layer over libsrt: owned sockets, the epoll thread, the listen callback
//! and the log handler. Everything above this module is safe Rust.
//!
//! # Threading
//!
//! One dedicated OS thread (`gammity-srt`) waits in `srt_epoll_uwait` on all sockets. It does
//! not move data: it only
//!
//! - wakes the tokio task waiting to read from a connection (edge-triggered `IN`), and marks
//!   connections broken on `ERR`;
//! - completes asynchronous connects (caller mode);
//! - accepts callers on listeners and hands them to the listener's bounded channel, and
//!   reports handshakes that failed after the listen callback let them through (for
//!   example a wrong passphrase).
//!
//! Data goes straight between the tokio tasks and libsrt through non-blocking calls
//! (`srt_recvmsg`, `srt_sendmsg2`), so libsrt's own bounded buffers are the queues: a read
//! never waits inside libsrt and a send into a full buffer fails at once (the caller drops
//! and counts the chunk). That keeps one copy per message and no extra hop through a
//! channel per packet.
//!
//! Every `unsafe` block states why it is sound. libsrt is thread-safe; socket ids are plain
//! integers, so a stale id at worst yields an error from libsrt, never memory unsafety.
//!
//! # Process exit
//!
//! libsrt keeps all its state (sockets, epoll containers) in a C++ function-local static,
//! created by `srt_startup` and destroyed by `exit()` together with the other static
//! destructors. The epoll thread is never joined during normal operation, so without care
//! it would still be inside `srt_epoll_uwait` while that state is freed, and the process
//! would die with SIGSEGV on its way out. An `atexit` hook, registered right after
//! `srt_startup` and therefore run before libsrt's destructor, stops the epoll thread and
//! waits until it has left libsrt for good (see [`stop_before_libsrt_exit`]).

use std::collections::{HashMap, HashSet};
use std::ffi::{CStr, c_char, c_int, c_void};
use std::mem::size_of;
use std::net::{Ipv4Addr, Ipv6Addr, SocketAddr, SocketAddrV4, SocketAddrV6};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, Once, OnceLock};
use std::time::{Duration, Instant};

use bytes::BytesMut;
use futures_util::task::AtomicWaker;
use gammity_srt_sys as ffi;
use tokio::sync::{Notify, mpsc, oneshot};

/// How long the epoll thread waits at most; also the period of the listener housekeeping.
const TICK: Duration = Duration::from_millis(100);
/// How long one `srt_epoll_uwait` call waits at most. libsrt polls in 10 ms steps inside the
/// call anyway, so a short wait costs nothing extra; it bounds how long process exit waits
/// for the epoll thread to see the stop request.
const WAIT: Duration = Duration::from_millis(20);
/// The longest process exit waits for the epoll thread to leave libsrt.
const EXIT_WAIT: Duration = Duration::from_secs(2);
/// Events taken from libsrt per wait.
const EVENTS: usize = 64;
/// Handshakes passed by the listen callback that neither connected nor failed within this
/// time are forgotten.
const PENDING_LIMIT: Duration = Duration::from_secs(30);
/// How long a closed listener's callback state is kept alive, in case libsrt is still
/// running the callback on another thread while the listener closes.
const GRAVE_TIME: Duration = Duration::from_secs(5);

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// The error of the last failed libsrt call on this thread.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct LastError {
    pub code: c_int,
    pub message: String,
}

impl std::fmt::Display for LastError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{} (libsrt error {})", self.message, self.code)
    }
}

/// Reads and clears the thread-local libsrt error. Must run on the thread of the failed call.
fn last_error() -> LastError {
    // SAFETY: srt_getlasterror accepts a null errno pointer; srt_getlasterror_str returns a
    // pointer to a thread-local string that stays valid until the next libsrt call on this
    // thread, and it is copied before `srt_clearlasterror`.
    unsafe {
        let code = ffi::srt_getlasterror(std::ptr::null_mut());
        let msg = ffi::srt_getlasterror_str();
        let message = if msg.is_null() {
            String::new()
        } else {
            CStr::from_ptr(msg).to_string_lossy().into_owned()
        };
        ffi::srt_clearlasterror();
        LastError { code, message }
    }
}

/// Text of a reject reason code.
pub(crate) fn reject_reason_text(code: c_int) -> String {
    // SAFETY: srt_rejectreason_str returns a pointer to a static string (or a fallback for
    // unknown codes); it never returns a dangling pointer.
    unsafe {
        let s = ffi::srt_rejectreason_str(code);
        if s.is_null() {
            format!("reject code {code}")
        } else {
            CStr::from_ptr(s).to_string_lossy().into_owned()
        }
    }
}

fn check(ret: c_int) -> Result<(), LastError> {
    if ret == ffi::SRT_ERROR {
        Err(last_error())
    } else {
        Ok(())
    }
}

// ---------------------------------------------------------------------------------------
// Socket addresses

/// Converts a socket address into a `sockaddr_storage` and its length.
fn to_sockaddr(addr: SocketAddr) -> (libc::sockaddr_storage, c_int) {
    // SAFETY: sockaddr_storage is plain old data; all-zero is a valid value.
    let mut storage: libc::sockaddr_storage = unsafe { std::mem::zeroed() };
    let len = match addr {
        SocketAddr::V4(a) => {
            // SAFETY: sockaddr_storage is larger than and aligned for sockaddr_in.
            let sin = unsafe { &mut *std::ptr::from_mut(&mut storage).cast::<libc::sockaddr_in>() };
            sin.sin_family = libc::AF_INET as libc::sa_family_t;
            sin.sin_port = a.port().to_be();
            sin.sin_addr = libc::in_addr {
                s_addr: u32::from_ne_bytes(a.ip().octets()),
            };
            size_of::<libc::sockaddr_in>()
        }
        SocketAddr::V6(a) => {
            // SAFETY: sockaddr_storage is larger than and aligned for sockaddr_in6.
            let sin6 =
                unsafe { &mut *std::ptr::from_mut(&mut storage).cast::<libc::sockaddr_in6>() };
            sin6.sin6_family = libc::AF_INET6 as libc::sa_family_t;
            sin6.sin6_port = a.port().to_be();
            sin6.sin6_addr = libc::in6_addr {
                s6_addr: a.ip().octets(),
            };
            sin6.sin6_flowinfo = a.flowinfo();
            sin6.sin6_scope_id = a.scope_id();
            size_of::<libc::sockaddr_in6>()
        }
    };
    (storage, c_int::try_from(len).unwrap_or(0))
}

/// Reads a socket address written by libsrt (or the kernel).
///
/// # Safety
///
/// `addr` must be null or point to a valid `sockaddr` whose family field tells its real
/// size (`sockaddr_in` or `sockaddr_in6`).
unsafe fn from_sockaddr(addr: *const libc::sockaddr) -> Option<SocketAddr> {
    if addr.is_null() {
        return None;
    }
    // SAFETY: the caller guarantees a valid sockaddr; the family decides the cast.
    unsafe {
        match c_int::from((*addr).sa_family) {
            libc::AF_INET => {
                let sin = &*addr.cast::<libc::sockaddr_in>();
                let ip = Ipv4Addr::from(sin.sin_addr.s_addr.to_ne_bytes());
                Some(SocketAddr::V4(SocketAddrV4::new(
                    ip,
                    u16::from_be(sin.sin_port),
                )))
            }
            libc::AF_INET6 => {
                let sin6 = &*addr.cast::<libc::sockaddr_in6>();
                Some(SocketAddr::V6(SocketAddrV6::new(
                    Ipv6Addr::from(sin6.sin6_addr.s6_addr),
                    u16::from_be(sin6.sin6_port),
                    sin6.sin6_flowinfo,
                    sin6.sin6_scope_id,
                )))
            }
            _ => None,
        }
    }
}

// ---------------------------------------------------------------------------------------
// Owned socket

/// An SRT socket that is closed when dropped.
#[derive(Debug)]
pub(crate) struct Sock(ffi::SRTSOCKET);

impl Sock {
    pub fn create() -> Result<Self, LastError> {
        // SAFETY: no arguments; returns a new socket id or SRT_INVALID_SOCK.
        let s = unsafe { ffi::srt_create_socket() };
        if s == ffi::SRT_INVALID_SOCK {
            Err(last_error())
        } else {
            Ok(Self(s))
        }
    }

    pub fn id(&self) -> ffi::SRTSOCKET {
        self.0
    }

    pub fn set_int(&self, opt: c_int, value: c_int) -> Result<(), LastError> {
        // SAFETY: the option value is a valid int that outlives the call; libsrt copies it.
        check(unsafe {
            ffi::srt_setsockflag(
                self.0,
                opt,
                std::ptr::from_ref(&value).cast::<c_void>(),
                size_of::<c_int>() as c_int,
            )
        })
    }

    pub fn set_i64(&self, opt: c_int, value: i64) -> Result<(), LastError> {
        // SAFETY: the option value is a valid int64 that outlives the call; libsrt copies it.
        check(unsafe {
            ffi::srt_setsockflag(
                self.0,
                opt,
                std::ptr::from_ref(&value).cast::<c_void>(),
                size_of::<i64>() as c_int,
            )
        })
    }

    pub fn set_bytes(&self, opt: c_int, value: &[u8]) -> Result<(), LastError> {
        let len = c_int::try_from(value.len()).map_err(|_| LastError {
            code: 0,
            message: "option value too long".into(),
        })?;
        // SAFETY: pointer and length describe a live byte slice; libsrt copies it.
        check(unsafe { ffi::srt_setsockflag(self.0, opt, value.as_ptr().cast::<c_void>(), len) })
    }

    /// An integer option, `None` when unavailable.
    pub fn get_int(&self, opt: c_int) -> Option<c_int> {
        let mut value: c_int = 0;
        let mut len = size_of::<c_int>() as c_int;
        // SAFETY: value is a writable int and len its size; libsrt writes at most that.
        let ret = unsafe {
            ffi::srt_getsockflag(self.0, opt, (&raw mut value).cast::<c_void>(), &raw mut len)
        };
        if ret == ffi::SRT_ERROR {
            let _ = last_error();
            None
        } else {
            Some(value)
        }
    }

    /// A string option (stream id), `None` when empty or unavailable.
    pub fn get_string(&self, opt: c_int) -> Option<String> {
        let mut buf = [0u8; 600];
        let mut len = buf.len() as c_int;
        // SAFETY: buf is writable for `len` bytes; libsrt writes at most that and updates len.
        let ret = unsafe {
            ffi::srt_getsockflag(self.0, opt, buf.as_mut_ptr().cast::<c_void>(), &raw mut len)
        };
        if ret == ffi::SRT_ERROR {
            let _ = last_error();
            return None;
        }
        let len = usize::try_from(len).unwrap_or(0).min(buf.len());
        let bytes = buf.get(..len)?;
        let end = bytes.iter().position(|b| *b == 0).unwrap_or(bytes.len());
        let s = String::from_utf8_lossy(bytes.get(..end)?).into_owned();
        (!s.is_empty()).then_some(s)
    }

    pub fn bind(&self, addr: SocketAddr) -> Result<(), LastError> {
        let (storage, len) = to_sockaddr(addr);
        // SAFETY: storage holds a valid sockaddr of `len` bytes for the duration of the call.
        check(unsafe {
            ffi::srt_bind(
                self.0,
                std::ptr::from_ref(&storage).cast::<libc::sockaddr>(),
                len,
            )
        })
    }

    pub fn local_addr(&self) -> Option<SocketAddr> {
        // SAFETY: zeroed sockaddr_storage is valid; libsrt writes at most `len` bytes.
        unsafe {
            let mut storage: libc::sockaddr_storage = std::mem::zeroed();
            let mut len = size_of::<libc::sockaddr_storage>() as c_int;
            let ret = ffi::srt_getsockname(
                self.0,
                std::ptr::from_mut(&mut storage).cast::<libc::sockaddr>(),
                &raw mut len,
            );
            if ret == ffi::SRT_ERROR {
                let _ = last_error();
                return None;
            }
            from_sockaddr(std::ptr::from_ref(&storage).cast::<libc::sockaddr>())
        }
    }

    pub fn state(&self) -> c_int {
        socket_state(self.0)
    }

    pub fn reject_reason(&self) -> c_int {
        // SAFETY: plain call on a socket id.
        unsafe { ffi::srt_getrejectreason(self.0) }
    }

    /// Receives one message into the spare capacity of `buf` (which must have room for a
    /// whole SRT payload) and extends its length.
    pub fn recv_into(&self, buf: &mut BytesMut) -> Result<usize, LastError> {
        let spare = buf.spare_capacity_mut();
        let cap = c_int::try_from(spare.len()).unwrap_or(c_int::MAX);
        // SAFETY: the pointer is valid for `cap` writable bytes (uninitialised is fine for
        // a write-only destination); libsrt writes at most `cap` bytes.
        let n = unsafe { ffi::srt_recvmsg(self.0, spare.as_mut_ptr().cast::<c_char>(), cap) };
        if n == ffi::SRT_ERROR {
            return Err(last_error());
        }
        let n = usize::try_from(n).unwrap_or(0).min(spare.len());
        // SAFETY: libsrt initialised the first `n` bytes of the spare capacity.
        unsafe { buf.set_len(buf.len() + n) };
        Ok(n)
    }

    /// Sends one message without waiting.
    pub fn send(&self, data: &[u8]) -> Result<(), LastError> {
        let len = c_int::try_from(data.len()).unwrap_or(c_int::MAX);
        // SAFETY: pointer and length describe a live slice; libsrt copies it into its send
        // buffer before returning; a null message control means defaults.
        check(unsafe {
            ffi::srt_sendmsg2(
                self.0,
                data.as_ptr().cast::<c_char>(),
                len,
                std::ptr::null_mut(),
            )
        })
    }

    pub fn stats(&self) -> Option<ffi::SRT_TRACEBSTATS> {
        let mut perf = ffi::SRT_TRACEBSTATS::default();
        // SAFETY: perf is a valid, writable SRT_TRACEBSTATS (layout checked by a test of
        // gammity-srt-sys against the C header).
        let ret = unsafe { ffi::srt_bstats(self.0, &raw mut perf, 0) };
        if ret == ffi::SRT_ERROR {
            let _ = last_error();
            None
        } else {
            Some(perf)
        }
    }
}

impl Sock {
    /// Creates a socket group (`SRT_GTYPE_BROADCAST` or `SRT_GTYPE_BACKUP`).
    pub fn create_group(gtype: c_int) -> Result<Self, LastError> {
        // SAFETY: plain call with a group type; returns a group id or SRT_INVALID_SOCK.
        let g = unsafe { ffi::srt_create_group(gtype) };
        if g == ffi::SRT_INVALID_SOCK {
            Err(last_error())
        } else {
            Ok(Self(g))
        }
    }

    /// Whether this handle is a socket group.
    pub fn is_group(&self) -> bool {
        is_group(self.0)
    }

    /// The members of a group (empty for a plain socket or on failure).
    pub fn members(&self) -> Vec<Member> {
        group_members(self.0)
    }
}

impl Drop for Sock {
    fn drop(&mut self) {
        // SAFETY: closing an id we own; a second close of a stale id only returns an error.
        unsafe { ffi::srt_close(self.0) };
    }
}

/// The group a member socket belongs to, `SRT_INVALID_SOCK` when none.
fn group_of(s: ffi::SRTSOCKET) -> ffi::SRTSOCKET {
    // SAFETY: plain call on a socket id; an unknown id yields SRT_INVALID_SOCK.
    let g = unsafe { ffi::srt_groupof(s) };
    if g == ffi::SRT_INVALID_SOCK {
        let _ = last_error();
    }
    g
}

pub(crate) fn is_group(s: ffi::SRTSOCKET) -> bool {
    s != ffi::SRT_INVALID_SOCK && s & ffi::SRTGROUP_MASK != 0
}

/// Most members read from a group at once (paths are limited to 8 by the config; a listener
/// may briefly hold more while a broken member is replaced).
const MAX_MEMBERS: usize = 32;

/// One member (path) of a socket group.
#[derive(Debug, Clone)]
pub(crate) struct Member {
    pub id: ffi::SRTSOCKET,
    /// The token the link was connected with (the path index on the caller side), -1 when
    /// accepted by a listener.
    pub token: c_int,
    /// `SRT_SOCKSTATUS` of the member socket.
    pub sockstate: c_int,
    /// `SRT_MEMBERSTATUS`: pending, idle (standby), running (active) or broken.
    pub memberstate: c_int,
    pub weight: u16,
    pub peer: Option<SocketAddr>,
}

impl Member {
    /// Local address of the member socket.
    pub fn local_addr(&self) -> Option<SocketAddr> {
        // The member belongs to libsrt (and its group): never close it here.
        std::mem::ManuallyDrop::new(Sock(self.id)).local_addr()
    }

    /// Statistics of the member socket.
    pub fn stats(&self) -> Option<ffi::SRT_TRACEBSTATS> {
        std::mem::ManuallyDrop::new(Sock(self.id)).stats()
    }
}

fn group_members(group: ffi::SRTSOCKET) -> Vec<Member> {
    if !is_group(group) {
        return Vec::new();
    }
    // SAFETY: SRT_SOCKGROUPDATA is plain old data (ints and a sockaddr_storage); all-zero is a
    // valid value.
    let mut data: [ffi::SRT_SOCKGROUPDATA; MAX_MEMBERS] = unsafe { std::mem::zeroed() };
    let mut len: libc::size_t = MAX_MEMBERS;
    // SAFETY: `data` is writable for `len` entries (layout checked against the C header by a
    // test of gammity-srt-sys); libsrt writes at most `len` entries and the real count to
    // `len`.
    let n = unsafe { ffi::srt_group_data(group, data.as_mut_ptr(), &raw mut len) };
    if n == ffi::SRT_ERROR {
        let _ = last_error();
        return Vec::new();
    }
    let n = usize::try_from(n).unwrap_or(0).min(MAX_MEMBERS);
    data.iter()
        .take(n)
        .map(|d| Member {
            id: d.id,
            token: d.token,
            sockstate: d.sockstate,
            memberstate: d.memberstate,
            weight: d.weight,
            // SAFETY: libsrt copied a sockaddr of the member's family into the storage (an
            // unset address keeps the zeroed family and reads as None).
            peer: unsafe { from_sockaddr(std::ptr::from_ref(&d.peeraddr).cast()) },
        })
        .collect()
}

/// One link a caller group connects.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct GroupTarget {
    /// Source address (its port is ignored), `None` for the default route.
    pub local: Option<SocketAddr>,
    pub remote: SocketAddr,
    /// Priority in a backup group (higher is preferred).
    pub weight: u16,
    /// Reported back by `srt_group_data` for the member of this link: the path index.
    pub token: c_int,
}

/// Starts connecting `targets` as members of `group` (non-blocking: the members show up as
/// pending and connect in the background).
fn connect_targets(group: ffi::SRTSOCKET, targets: &[GroupTarget]) -> Result<(), LastError> {
    let mut configs: Vec<ffi::SRT_SOCKGROUPCONFIG> = Vec::with_capacity(targets.len());
    for t in targets {
        let (remote, len) = to_sockaddr(t.remote);
        let local = t.local.map(|ip| {
            let addr = SocketAddr::new(ip.ip(), 0);
            to_sockaddr(addr).0
        });
        // SAFETY: both storages hold valid sockaddrs of the same family as `len` says (a null
        // source means "any address"); libsrt copies them into the returned value.
        let mut cfg = unsafe {
            ffi::srt_prepare_endpoint(
                local
                    .as_ref()
                    .map_or(std::ptr::null(), |l| std::ptr::from_ref(l).cast()),
                std::ptr::from_ref(&remote).cast(),
                len,
            )
        };
        cfg.weight = t.weight;
        cfg.token = t.token;
        configs.push(cfg);
    }
    let count = c_int::try_from(configs.len()).unwrap_or(0);
    // SAFETY: `configs` holds `count` initialised entries made by srt_prepare_endpoint;
    // libsrt reads them and writes the member ids and error codes back into them.
    check(unsafe { ffi::srt_connect_group(group, configs.as_mut_ptr(), count) })
}

fn socket_state(s: ffi::SRTSOCKET) -> c_int {
    // SAFETY: plain call on a socket id.
    unsafe { ffi::srt_getsockstate(s) }
}

fn is_dead(state: c_int) -> bool {
    matches!(
        state,
        ffi::SRTS_BROKEN | ffi::SRTS_CLOSING | ffi::SRTS_CLOSED | ffi::SRTS_NONEXIST
    )
}

// ---------------------------------------------------------------------------------------
// Runtime (epoll thread)

/// State of a connection shared with the epoll thread.
#[derive(Debug, Default)]
pub(crate) struct ConnShared {
    read: AtomicWaker,
    broken: AtomicBool,
    closed: Notify,
}

#[derive(Debug)]
struct ConnectShared {
    conn: Arc<ConnShared>,
    done: Mutex<Option<oneshot::Sender<Result<(), c_int>>>>,
}

#[derive(Debug, Clone)]
enum Entry {
    Conn(Arc<ConnShared>),
    Connecting(Arc<ConnectShared>),
    Listener(Arc<ListenerShared>),
}

#[derive(Debug)]
pub(crate) struct Runtime {
    eid: c_int,
    entries: Mutex<HashMap<ffi::SRTSOCKET, Entry>>,
    graveyard: Mutex<Vec<(Instant, Arc<ListenerShared>)>>,
    /// Connected caller groups whose lost links are connected again.
    groups: Mutex<HashMap<ffi::SRTSOCKET, Arc<CallerGroup>>>,
}

/// A connected caller group: the links it should have, and when each was last tried.
#[derive(Debug)]
struct CallerGroup {
    targets: Vec<GroupTarget>,
    tried: Mutex<Vec<Option<Instant>>>,
    retry: Duration,
}

impl CallerGroup {
    /// Connects again every link that has no member any more (it failed or broke), at most
    /// once per `retry` per link.
    fn maintain(&self, group: ffi::SRTSOCKET) {
        let members = group_members(group);
        let mut tried = lock(&self.tried);
        let now = Instant::now();
        let missing: Vec<GroupTarget> = self
            .targets
            .iter()
            .zip(tried.iter_mut())
            .filter(|(t, _)| {
                !members
                    .iter()
                    .any(|m| m.token == t.token && m.memberstate != ffi::SRT_GST_BROKEN)
            })
            .filter_map(|(t, last)| {
                if last.is_some_and(|at| now.duration_since(at) < self.retry) {
                    return None;
                }
                *last = Some(now);
                Some(t.clone())
            })
            .collect();
        drop(tried);
        for t in missing {
            // One call per link: a link that fails at once must not stop the others.
            if let Err(e) = connect_targets(group, std::slice::from_ref(&t)) {
                tracing::debug!(target: "gammity::srt", "SRT bonding: reconnecting path to {} failed: {e}", t.remote);
            }
        }
    }
}

static RUNTIME: OnceLock<Result<Runtime, String>> = OnceLock::new();
static THREAD: OnceLock<Result<(), String>> = OnceLock::new();
static THREAD_START: Once = Once::new();
/// The epoll thread's `pthread_t`, so the exit hook never waits for itself. Not a Rust
/// `ThreadId`: `std::thread::current()` panics in an exit handler once the exiting thread's
/// thread-locals are gone. Kept as an integer: `pthread_t` is a pointer on musl, which a
/// static cannot hold.
static THREAD_ID: OnceLock<usize> = OnceLock::new();
/// True from just before the epoll thread is spawned (false again if spawning fails).
static SPAWNED: AtomicBool = AtomicBool::new(false);
/// Set by the exit hook: the epoll thread makes no further libsrt call.
static STOPPING: AtomicBool = AtomicBool::new(false);
/// True once the epoll thread has made its last libsrt call; signalled on `STOPPED_CV`.
static STOPPED: Mutex<bool> = Mutex::new(false);
static STOPPED_CV: Condvar = Condvar::new();

/// The `atexit` hook: stops the epoll thread before libsrt's static state is destroyed.
///
/// Registered right after `srt_startup`, which constructs libsrt's global state and with
/// it registers that state's destructor. `exit()` runs handlers in reverse order of
/// registration, so this one runs first. It waits (bounded) until the epoll thread is out
/// of libsrt; if `exit()` is called on the epoll thread itself, nothing needs waiting for.
extern "C" fn stop_before_libsrt_exit() {
    STOPPING.store(true, Ordering::SeqCst);
    if let Some(&epoll_thread) = THREAD_ID.get() {
        // SAFETY: `pthread_self` has no preconditions; `pthread_equal` compares two ids.
        let on_epoll_thread =
            unsafe { libc::pthread_equal(epoll_thread as libc::pthread_t, libc::pthread_self()) };
        if on_epoll_thread != 0 {
            return;
        }
    }
    if !SPAWNED.load(Ordering::SeqCst) {
        return; // The epoll thread never ran.
    }
    let deadline = Instant::now() + EXIT_WAIT;
    let mut stopped = lock(&STOPPED);
    while !*stopped {
        let Some(left) = deadline.checked_duration_since(Instant::now()) else {
            return;
        };
        stopped = STOPPED_CV
            .wait_timeout(stopped, left)
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .0;
    }
}

/// The process-wide SRT runtime, started on first use.
pub(crate) fn runtime() -> Result<&'static Runtime, String> {
    let rt = RUNTIME
        .get_or_init(Runtime::init)
        .as_ref()
        .map_err(Clone::clone)?;
    THREAD_START.call_once(|| {
        SPAWNED.store(true, Ordering::SeqCst);
        let started = std::thread::Builder::new()
            .name("gammity-srt".into())
            .spawn(move || {
                // SAFETY: `pthread_self` has no preconditions.
                let _ = THREAD_ID.set(unsafe { libc::pthread_self() } as usize);
                rt.run();
                *lock(&STOPPED) = true;
                STOPPED_CV.notify_all();
            })
            .map(|_| ())
            .map_err(|e| {
                SPAWNED.store(false, Ordering::SeqCst);
                format!("cannot start the SRT thread: {e}")
            });
        let _ = THREAD.set(started);
    });
    match THREAD.get() {
        Some(Ok(())) => Ok(rt),
        Some(Err(e)) => Err(e.clone()),
        None => Err("SRT thread not started".into()),
    }
}

impl Runtime {
    fn init() -> Result<Self, String> {
        // SAFETY: library setup calls without pointers, except the log handler and the exit
        // hook, which are valid `extern "C"` functions for the whole process lifetime
        // (opaque unused); the exit hook takes no arguments and cannot unwind.
        unsafe {
            if ffi::srt_startup() < 0 {
                return Err(format!("srt_startup failed: {}", last_error()));
            }
            // libsrt's global state exists now, and so does its destructor's registration:
            // a hook registered after it runs before it (see the module docs).
            if libc::atexit(stop_before_libsrt_exit) != 0 {
                return Err("cannot register the SRT exit hook".into());
            }
            ffi::srt_setlogflags(
                ffi::SRT_LOGF_DISABLE_TIME
                    | ffi::SRT_LOGF_DISABLE_THREADNAME
                    | ffi::SRT_LOGF_DISABLE_SEVERITY
                    | ffi::SRT_LOGF_DISABLE_EOL,
            );
            ffi::srt_setloghandler(std::ptr::null_mut(), log_handler);
            ffi::srt_setloglevel(ffi::LOG_WARNING);
            let eid = ffi::srt_epoll_create();
            if eid < 0 {
                return Err(format!("srt_epoll_create failed: {}", last_error()));
            }
            ffi::srt_epoll_set(eid, ffi::SRT_EPOLL_ENABLE_EMPTY);
            Ok(Self {
                eid,
                entries: Mutex::new(HashMap::new()),
                graveyard: Mutex::new(Vec::new()),
                groups: Mutex::new(HashMap::new()),
            })
        }
    }

    fn register(&self, s: ffi::SRTSOCKET, entry: Entry, events: c_int) -> Result<(), LastError> {
        lock(&self.entries).insert(s, entry);
        // SAFETY: events points to a live int for the duration of the call.
        let r = check(unsafe { ffi::srt_epoll_add_usock(self.eid, s, &raw const events) });
        if r.is_err() {
            lock(&self.entries).remove(&s);
        }
        r
    }

    fn update(&self, s: ffi::SRTSOCKET, events: c_int) {
        // SAFETY: as in `register`.
        if unsafe { ffi::srt_epoll_update_usock(self.eid, s, &raw const events) } == ffi::SRT_ERROR
        {
            let _ = last_error();
        }
    }

    fn deregister(&self, s: ffi::SRTSOCKET) {
        // SAFETY: removing an id from our epoll container; an unknown id only errors.
        if unsafe { ffi::srt_epoll_remove_usock(self.eid, s) } == ffi::SRT_ERROR {
            let _ = last_error();
        }
        lock(&self.entries).remove(&s);
    }

    /// The epoll loop; returns once process exit asked it to stop (see
    /// [`stop_before_libsrt_exit`]), after its last libsrt call.
    fn run(&'static self) {
        let mut events = [ffi::SRT_EPOLL_EVENT::default(); EVENTS];
        let mut last_tick = Instant::now();
        while !STOPPING.load(Ordering::SeqCst) {
            // SAFETY: events is a writable array of EVENTS entries.
            let n = unsafe {
                ffi::srt_epoll_uwait(
                    self.eid,
                    events.as_mut_ptr(),
                    EVENTS as c_int,
                    WAIT.as_millis() as i64,
                )
            };
            if STOPPING.load(Ordering::SeqCst) {
                break;
            }
            if n < 0 {
                let _ = last_error();
                std::thread::sleep(Duration::from_millis(10));
            }
            let n = usize::try_from(n).unwrap_or(0).min(EVENTS);
            for ev in events.iter().take(n) {
                let entry = lock(&self.entries).get(&ev.fd).cloned();
                match entry {
                    Some(Entry::Conn(c)) => on_conn_event(&c, ev.events),
                    Some(Entry::Connecting(c)) => self.on_connect_event(ev.fd, &c),
                    Some(Entry::Listener(l)) => {
                        l.accept_all(self);
                        l.check_pending();
                    }
                    None => {}
                }
            }
            if last_tick.elapsed() >= TICK {
                last_tick = Instant::now();
                self.tick();
            }
        }
    }

    fn on_connect_event(&self, s: ffi::SRTSOCKET, c: &Arc<ConnectShared>) {
        let state = socket_state(s);
        let result = if state == ffi::SRTS_CONNECTED {
            // Only while the connect is still wanted (its future may just have been dropped).
            match lock(&self.entries).get_mut(&s) {
                Some(entry) => *entry = Entry::Conn(Arc::clone(&c.conn)),
                None => return,
            }
            self.update(
                s,
                ffi::SRT_EPOLL_IN | ffi::SRT_EPOLL_ERR | ffi::SRT_EPOLL_ET,
            );
            Ok(())
        } else if is_dead(state) {
            // SAFETY: plain call on a socket id.
            let reason = unsafe { ffi::srt_getrejectreason(s) };
            self.deregister(s);
            Err(reason)
        } else {
            return;
        };
        if let Some(tx) = lock(&c.done).take() {
            let _ = tx.send(result);
        }
    }

    fn tick(&'static self) {
        let listeners: Vec<Arc<ListenerShared>> = lock(&self.entries)
            .values()
            .filter_map(|e| match e {
                Entry::Listener(l) => Some(Arc::clone(l)),
                _ => None,
            })
            .collect();
        for l in listeners {
            // The safety net for a missed edge-triggered event: only when the listen callback
            // let a handshake through that has not been accepted yet. Calling `srt_accept` on
            // an idle listener makes libsrt log an error every time, ten times a second per
            // listener.
            if !lock(&l.pending).is_empty() {
                l.accept_all(self);
            }
            l.check_pending();
        }
        lock(&self.graveyard).retain(|(at, shared)| {
            let keep = at.elapsed() < GRAVE_TIME;
            if !keep {
                // Nobody waits for the reasons of its handshakes any more.
                for id in lock(&shared.pending).keys() {
                    forget_logged_reject(*id);
                }
            }
            keep
        });
        let groups: Vec<(ffi::SRTSOCKET, Arc<CallerGroup>)> = lock(&self.groups)
            .iter()
            .map(|(id, g)| (*id, Arc::clone(g)))
            .collect();
        for (id, g) in groups {
            g.maintain(id);
        }
    }
}

fn on_conn_event(c: &ConnShared, events: c_int) {
    if events & ffi::SRT_EPOLL_ERR != 0 {
        c.broken.store(true, Ordering::Release);
        c.closed.notify_waiters();
    }
    c.read.wake();
}

// ---------------------------------------------------------------------------------------
// Connections

/// An established connection, registered with the epoll thread.
#[derive(Debug)]
pub(crate) struct Conn {
    sock: Sock,
    shared: Arc<ConnShared>,
    /// Active-connection counter of the listener that accepted it.
    slot: Option<Arc<AtomicUsize>>,
}

impl Conn {
    pub fn sock(&self) -> &Sock {
        &self.sock
    }

    pub fn register_reader(&self, waker: &std::task::Waker) {
        self.shared.read.register(waker);
    }

    pub fn is_broken(&self) -> bool {
        self.shared.broken.load(Ordering::Acquire) || is_dead(self.sock.state())
    }

    /// Resolves when the connection breaks.
    pub async fn closed(&self) {
        loop {
            let notified = self.shared.closed.notified();
            tokio::pin!(notified);
            notified.as_mut().enable();
            if self.is_broken() {
                return;
            }
            notified.await;
        }
    }
}

impl Drop for Conn {
    fn drop(&mut self) {
        if let Ok(rt) = runtime() {
            rt.deregister(self.sock.id());
            if self.sock.is_group() {
                lock(&rt.groups).remove(&self.sock.id());
            }
        }
        if let Some(slot) = &self.slot {
            slot.fetch_sub(1, Ordering::AcqRel);
        }
        // `sock` closes itself afterwards.
    }
}

/// Why an asynchronous connect failed.
#[derive(Debug)]
pub(crate) enum ConnectError {
    /// Setting up the socket failed.
    Setup(LastError),
    /// The handshake ended with this reject reason (`SRT_REJ_TIMEOUT` when nobody answered).
    Rejected(c_int),
    /// No result within the time limit.
    Timeout,
    /// The runtime is not available.
    Runtime(String),
}

/// Connects `sock` (already configured) to `remote` without blocking a tokio thread.
/// Dropping the future closes the socket.
pub(crate) async fn connect(
    sock: Sock,
    remote: SocketAddr,
    limit: Duration,
) -> Result<Conn, ConnectError> {
    let rt = runtime().map_err(ConnectError::Runtime)?;
    sock.set_int(ffi::SRTO_RCVSYN, 0)
        .and_then(|()| sock.set_int(ffi::SRTO_SNDSYN, 0))
        .map_err(ConnectError::Setup)?;
    let shared = Arc::new(ConnShared::default());
    let (tx, rx) = oneshot::channel();
    let pending = Arc::new(ConnectShared {
        conn: Arc::clone(&shared),
        done: Mutex::new(Some(tx)),
    });
    let id = sock.id();
    rt.register(
        id,
        Entry::Connecting(pending),
        ffi::SRT_EPOLL_OUT | ffi::SRT_EPOLL_ERR,
    )
    .map_err(ConnectError::Setup)?;
    // From here on dropping `conn` deregisters and closes the socket.
    let conn = Conn {
        sock,
        shared,
        slot: None,
    };
    let (storage, len) = to_sockaddr(remote);
    // SAFETY: storage holds a valid sockaddr of `len` bytes for the duration of the call; in
    // non-blocking mode srt_connect returns at once.
    let ret = unsafe {
        ffi::srt_connect(
            id,
            std::ptr::from_ref(&storage).cast::<libc::sockaddr>(),
            len,
        )
    };
    if ret == ffi::SRT_ERROR {
        let err = last_error();
        let reason = conn.sock.reject_reason();
        return Err(if reason == ffi::SRT_REJ_UNKNOWN {
            ConnectError::Setup(err)
        } else {
            ConnectError::Rejected(reason)
        });
    }
    match tokio::time::timeout(limit, rx).await {
        Ok(Ok(Ok(()))) => Ok(conn),
        Ok(Ok(Err(reason))) => Err(ConnectError::Rejected(reason)),
        Ok(Err(_)) => Err(ConnectError::Rejected(ffi::SRT_REJ_UNKNOWN)),
        Err(_) => Err(ConnectError::Timeout),
    }
}

/// Connects the caller group `group` (already configured) over `targets` without blocking a
/// tokio thread: ready as soon as one link is connected; the others keep connecting in the
/// background, and links that fail or break later are connected again every `retry`.
/// Dropping the future closes the group.
pub(crate) async fn connect_group(
    group: Sock,
    targets: Vec<GroupTarget>,
    limit: Duration,
    retry: Duration,
) -> Result<Conn, ConnectError> {
    let rt = runtime().map_err(ConnectError::Runtime)?;
    group
        .set_int(ffi::SRTO_RCVSYN, 0)
        .and_then(|()| group.set_int(ffi::SRTO_SNDSYN, 0))
        .map_err(ConnectError::Setup)?;
    let shared = Arc::new(ConnShared::default());
    let (tx, rx) = oneshot::channel();
    let pending = Arc::new(ConnectShared {
        conn: Arc::clone(&shared),
        done: Mutex::new(Some(tx)),
    });
    let id = group.id();
    rt.register(
        id,
        Entry::Connecting(pending),
        ffi::SRT_EPOLL_OUT | ffi::SRT_EPOLL_ERR,
    )
    .map_err(ConnectError::Setup)?;
    // From here on dropping `conn` deregisters and closes the group.
    let conn = Conn {
        sock: group,
        shared,
        slot: None,
    };
    connect_targets(id, &targets).map_err(ConnectError::Setup)?;
    match tokio::time::timeout(limit, rx).await {
        Ok(Ok(Ok(()))) => {
            let n = targets.len();
            lock(&rt.groups).insert(
                id,
                Arc::new(CallerGroup {
                    targets,
                    tried: Mutex::new(vec![Some(Instant::now()); n]),
                    retry,
                }),
            );
            Ok(conn)
        }
        Ok(Ok(Err(reason))) => Err(ConnectError::Rejected(reason)),
        Ok(Err(_)) => Err(ConnectError::Rejected(ffi::SRT_REJ_UNKNOWN)),
        Err(_) => Err(ConnectError::Timeout),
    }
}

// ---------------------------------------------------------------------------------------
// Listeners

/// What a listener reports to its owner.
#[derive(Debug)]
pub(crate) enum Incoming {
    /// A caller completed the handshake.
    Connected {
        conn: Conn,
        peer: Option<SocketAddr>,
        stream_id: Option<String>,
    },
    /// A handshake was refused (by the listen callback or by libsrt, e.g. bad passphrase).
    Failed {
        peer: Option<SocketAddr>,
        stream_id: Option<String>,
        reason: c_int,
    },
}

#[derive(Debug)]
struct Pending {
    peer: Option<SocketAddr>,
    stream_id: Option<String>,
    since: Instant,
}

/// The decision of a [`HandshakeHook`] about one caller.
#[derive(Clone, PartialEq, Eq)]
pub enum Handshake {
    /// Let the caller connect. With a `passphrase` the connection is encrypted with it (set
    /// on the accepted socket before libsrt reads the caller's key material, so each caller
    /// can have its own); without one the listener's own setting applies.
    Accept {
        /// The passphrase of this connection (never shown in `Debug`).
        passphrase: Option<crate::SrtPassphrase>,
    },
    /// Let the caller connect with connection settings of its own (one listener serving
    /// several outputs, each with its passphrase and latency).
    AcceptWith(Box<crate::AcceptOptions>),
    /// Refuse the caller with this reject code (at least `SRT_REJC_PREDEFINED`, 1000; the
    /// caller sees it as the reason of the failed connect).
    Reject(i32),
}

impl std::fmt::Debug for Handshake {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Accept { passphrase } => f
                .debug_struct("Accept")
                .field("passphrase", &passphrase.as_ref().map(|_| "***"))
                .finish(),
            Self::AcceptWith(opts) => f.debug_tuple("AcceptWith").field(opts).finish(),
            Self::Reject(code) => f.debug_tuple("Reject").field(code).finish(),
        }
    }
}

/// Told the stream id of a caller that passed the [`HandshakeHook`] but whose connection
/// could not be handed out (the queue to the owner was full, or libsrt failed it later), so
/// whatever the hook booked for it can be released.
pub type DroppedHook = Arc<dyn Fn(Option<&str>) + Send + Sync>;

/// What a [`HandshakeHook`] gets to know about a caller.
#[derive(Debug, Clone, Copy)]
pub struct HandshakeInfo<'a> {
    /// The caller's address, when libsrt reported it.
    pub peer: Option<SocketAddr>,
    /// The stream id the caller announced.
    pub stream_id: Option<&'a str>,
}

/// Decides about a caller during the handshake, on a libsrt thread: it must be quick, must
/// not block and must not call back into libsrt.
pub type HandshakeHook = Arc<dyn Fn(&HandshakeInfo<'_>) -> Handshake + Send + Sync>;

pub(crate) struct ListenerShared {
    sock: ffi::SRTSOCKET,
    max_peers: Option<usize>,
    active: Arc<AtomicUsize>,
    pending: Mutex<HashMap<ffi::SRTSOCKET, Pending>>,
    tx: mpsc::Sender<Incoming>,
    closed: AtomicBool,
    hook: Option<HandshakeHook>,
    dropped: Option<DroppedHook>,
    /// Bonded listener: the group type callers must ask for (`SRT_GTYPE_*`); plain callers
    /// are let in too. `None`: groups are refused (by libsrt).
    group: Option<c_int>,
    /// The groups handed out by this listener and its siblings (the listeners of one bonded
    /// server): when the links of a group connect at the same moment on two listeners, libsrt
    /// may offer the group to both.
    handed: Arc<Mutex<HashSet<ffi::SRTSOCKET>>>,
}

impl std::fmt::Debug for ListenerShared {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ListenerShared")
            .field("sock", &self.sock)
            .field("max_peers", &self.max_peers)
            .field("hook", &self.hook.is_some())
            .finish_non_exhaustive()
    }
}

impl ListenerShared {
    /// Admission decision of the listen callback (runs on a libsrt thread).
    fn admit(
        &self,
        ns: ffi::SRTSOCKET,
        peer: Option<SocketAddr>,
        stream_id: Option<String>,
    ) -> bool {
        if self.closed.load(Ordering::Acquire) {
            return false;
        }
        // The group type the caller asks for (undefined for a plain caller). A link of a
        // group may join a group that is already accepted (a lost link coming back), which
        // cannot be told from a new group here: links of groups pass, and `accept_all`
        // enforces the limit on the groups themselves.
        let gtype = std::mem::ManuallyDrop::new(Sock(ns))
            .get_int(ffi::SRTO_GROUPTYPE)
            .unwrap_or(ffi::SRT_GTYPE_UNDEFINED);
        let in_group = gtype != ffi::SRT_GTYPE_UNDEFINED;
        let wrong_group = in_group && self.group.is_some_and(|want| want != gtype);
        let busy = {
            let mut pending = lock(&self.pending);
            pending.retain(|id, p| {
                let keep = p.since.elapsed() < PENDING_LIMIT;
                if !keep {
                    forget_logged_reject(*id);
                }
                keep
            });
            let active = self.active.load(Ordering::Acquire);
            !in_group
                && self
                    .max_peers
                    .is_some_and(|max| active + pending.len() >= max)
        };
        let refusal = if wrong_group {
            Some(ffi::SRT_REJX_BAD_REQUEST)
        } else if busy {
            Some(ffi::SRT_REJX_OVERLOAD)
        } else {
            self.run_hook(ns, peer, stream_id.as_deref())
        };
        if let Some(reason) = refusal {
            // SAFETY: setting the reject reason on the handshake socket libsrt passed us.
            unsafe { ffi::srt_setrejectreason(ns, reason) };
            // A refusal by the hook is not reported to the owner: the hook has counted it
            // already, and an unauthenticated flood must not be able to fill the queue that
            // carries the connections of real callers.
            if wrong_group {
                tracing::warn!(target: "gammity::srt", "SRT caller {} refused: it asks for another bonding mode than this listener has", peer.map_or_else(|| "?".to_owned(), |p| p.to_string()));
            }
            if busy || wrong_group {
                self.deliver(Incoming::Failed {
                    peer,
                    stream_id,
                    reason,
                });
            }
            return false;
        }
        await_logged_reject(ns);
        lock(&self.pending).insert(
            ns,
            Pending {
                peer,
                stream_id,
                since: Instant::now(),
            },
        );
        true
    }

    /// Hands `item` to the owner; when the queue is full it is dropped (a connection is
    /// closed by dropping it) and the dropped hook hears of it.
    fn deliver(&self, item: Incoming) {
        let stream_id = match &item {
            Incoming::Connected { stream_id, .. } | Incoming::Failed { stream_id, .. } => {
                stream_id.clone()
            }
        };
        if self.tx.try_send(item).is_err()
            && let Some(dropped) = &self.dropped
        {
            dropped(stream_id.as_deref());
        }
    }

    /// Asks the handshake hook (when there is one); `Some(code)` refuses the caller.
    fn run_hook(
        &self,
        ns: ffi::SRTSOCKET,
        peer: Option<SocketAddr>,
        stream_id: Option<&str>,
    ) -> Option<c_int> {
        let hook = self.hook.as_ref()?;
        match hook(&HandshakeInfo { peer, stream_id }) {
            Handshake::Reject(code) => Some(code.max(ffi::SRT_REJC_PREDEFINED)),
            Handshake::Accept { passphrase: None } => None,
            Handshake::AcceptWith(opts) => {
                // `ns` belongs to libsrt for the length of the callback: the wrapper must not
                // close it. It is not open yet, so every option set here applies to the
                // connection the handshake makes.
                let sock = std::mem::ManuallyDrop::new(Sock(ns));
                match opts.apply(&sock) {
                    Ok(()) => None,
                    Err(e) => {
                        tracing::warn!(target: "gammity::srt", "cannot set the options of a caller: {e}");
                        Some(ffi::SRT_REJC_PREDEFINED + 500)
                    }
                }
            }
            Handshake::Accept {
                passphrase: Some(passphrase),
            } => {
                // `ns` belongs to libsrt for the length of the callback: the wrapper must not
                // close it.
                let sock = std::mem::ManuallyDrop::new(Sock(ns));
                match sock.set_bytes(ffi::SRTO_PASSPHRASE, passphrase.0.as_bytes()) {
                    Ok(()) => None,
                    Err(e) => {
                        tracing::warn!(target: "gammity::srt", "cannot set the passphrase of a caller: {e}");
                        // SRT_REJX_ISE: an internal server error.
                        Some(ffi::SRT_REJC_PREDEFINED + 500)
                    }
                }
            }
        }
    }

    /// Accepts every caller waiting in the listen queue (epoll thread).
    fn accept_all(&self, rt: &'static Runtime) {
        loop {
            // SAFETY: zeroed sockaddr_storage is valid; libsrt writes at most `len` bytes.
            let (s, addr) = unsafe {
                let mut storage: libc::sockaddr_storage = std::mem::zeroed();
                let mut len = size_of::<libc::sockaddr_storage>() as c_int;
                let s = ffi::srt_accept(
                    self.sock,
                    std::ptr::from_mut(&mut storage).cast::<libc::sockaddr>(),
                    &raw mut len,
                );
                if s == ffi::SRT_INVALID_SOCK {
                    let _ = last_error();
                    return;
                }
                (
                    s,
                    from_sockaddr(std::ptr::from_ref(&storage).cast::<libc::sockaddr>()),
                )
            };
            let sock = Sock(s);
            let info = if is_group(s) {
                // A group: the handshake that made it was booked under a member's id; the
                // members that joined it are no longer pending either.
                let mut pending = lock(&self.pending);
                let members: Vec<ffi::SRTSOCKET> = pending
                    .keys()
                    .copied()
                    .filter(|id| group_of(*id) == s)
                    .collect();
                let mut info = None;
                for id in members {
                    let p = pending.remove(&id);
                    info = info.or(p);
                }
                drop(pending);
                {
                    let mut handed = lock(&self.handed);
                    handed.retain(|g| !is_dead(socket_state(*g)));
                    if !handed.insert(s) {
                        // Already handed out by a sibling listener: this is the same
                        // connection, which must stay open.
                        std::mem::forget(sock);
                        continue;
                    }
                }
                if let Some(max) = self.max_peers
                    && self.active.load(Ordering::Acquire) >= max
                {
                    // Another group got in while the last place was taken: refuse it here
                    // (dropping `sock` closes the group and its links).
                    self.deliver(Incoming::Failed {
                        peer: addr.or_else(|| info.as_ref().and_then(|p| p.peer)),
                        stream_id: info.and_then(|p| p.stream_id),
                        reason: ffi::SRT_REJX_OVERLOAD,
                    });
                    continue;
                }
                info
            } else {
                lock(&self.pending).remove(&s)
            };
            forget_logged_reject(s);
            let peer = addr.or_else(|| info.as_ref().and_then(|p| p.peer));
            let stream_id = info
                .and_then(|p| p.stream_id)
                .or_else(|| sock.get_string(ffi::SRTO_STREAMID));
            if sock.set_int(ffi::SRTO_RCVSYN, 0).is_err()
                || sock.set_int(ffi::SRTO_SNDSYN, 0).is_err()
            {
                continue;
            }
            let shared = Arc::new(ConnShared::default());
            if rt
                .register(
                    s,
                    Entry::Conn(Arc::clone(&shared)),
                    ffi::SRT_EPOLL_IN | ffi::SRT_EPOLL_ERR | ffi::SRT_EPOLL_ET,
                )
                .is_err()
            {
                continue;
            }
            self.active.fetch_add(1, Ordering::AcqRel);
            let conn = Conn {
                sock,
                shared,
                slot: Some(Arc::clone(&self.active)),
            };
            // A full channel drops (and thereby closes) the connection.
            self.deliver(Incoming::Connected {
                conn,
                peer,
                stream_id,
            });
        }
    }

    /// Reports handshakes that the callback let through but that failed afterwards.
    fn check_pending(&self) {
        let ids: Vec<ffi::SRTSOCKET> = lock(&self.pending).keys().copied().collect();
        for id in ids {
            let state = socket_state(id);
            if state == ffi::SRTS_CONNECTED {
                // A link that joined a group which is already handed out: nothing to report.
                // (The first link of a new group stays until `accept_all` takes its details.)
                let group = group_of(id);
                if group != ffi::SRT_INVALID_SOCK && lock(&self.handed).contains(&group) {
                    lock(&self.pending).remove(&id);
                }
                continue;
            }
            if !is_dead(state) {
                continue;
            }
            let Some(p) = lock(&self.pending).remove(&id) else {
                continue;
            };
            let reason = take_logged_reject(id).unwrap_or(ffi::SRT_REJ_UNKNOWN);
            self.deliver(Incoming::Failed {
                peer: p.peer,
                stream_id: p.stream_id,
                reason,
            });
        }
    }
}

/// What the listeners of one server share.
#[derive(Debug, Clone, Default)]
pub(crate) struct Siblings {
    /// Counts the accepted connections (groups count once).
    pub active: Arc<AtomicUsize>,
    /// Bonded listeners: the group type callers must ask for (`SRT_GTYPE_*`).
    pub group: Option<c_int>,
    /// The groups already handed out.
    pub handed: Arc<Mutex<HashSet<ffi::SRTSOCKET>>>,
}

/// A listening socket. Dropping it stops listening; accepted connections live on.
#[derive(Debug)]
pub(crate) struct Listener {
    sock: Sock,
    shared: Arc<ListenerShared>,
}

impl Listener {
    /// Binds `sock` (already configured) to `addr` and starts listening. At most
    /// `max_peers` accepted connections may be alive at the same time; further callers are
    /// rejected during the handshake with "overload" (SRT_REJX_OVERLOAD). `active` counts the
    /// accepted connections; listeners that share one counter (their [`Siblings`]) share the
    /// limit. With `group` (a group type) the listener accepts bonded callers of that type:
    /// every link of a group may arrive on any of the siblings, the group is handed out once.
    pub fn bind(
        sock: Sock,
        addr: SocketAddr,
        max_peers: Option<usize>,
        hook: Option<HandshakeHook>,
        dropped: Option<DroppedHook>,
        siblings: Siblings,
    ) -> Result<(Self, mpsc::Receiver<Incoming>), String> {
        let Siblings {
            active,
            group,
            handed,
        } = siblings;
        let rt = runtime()?;
        let err = |e: LastError| e.to_string();
        sock.set_int(ffi::SRTO_RCVSYN, 0).map_err(err)?;
        sock.set_int(ffi::SRTO_SNDSYN, 0).map_err(err)?;
        if group.is_some() {
            sock.set_int(ffi::SRTO_GROUPCONNECT, 1).map_err(err)?;
        }
        if addr.is_ipv6() {
            sock.set_int(ffi::SRTO_IPV6ONLY, 1).map_err(err)?;
        }
        sock.bind(addr).map_err(err)?;
        let (tx, rx) = mpsc::channel(64);
        let shared = Arc::new(ListenerShared {
            sock: sock.id(),
            max_peers,
            active,
            pending: Mutex::new(HashMap::new()),
            tx,
            closed: AtomicBool::new(false),
            hook,
            dropped,
            group,
            handed,
        });
        // SAFETY: the opaque pointer refers to `shared`, which this listener keeps alive and
        // which is parked in the runtime's graveyard for GRAVE_TIME after the listener
        // closes, so the callback never sees a dangling pointer.
        check(unsafe {
            ffi::srt_listen_callback(
                sock.id(),
                listen_callback,
                Arc::as_ptr(&shared).cast_mut().cast::<c_void>(),
            )
        })
        .map_err(err)?;
        // SAFETY: plain call; the backlog is a small constant.
        check(unsafe { ffi::srt_listen(sock.id(), 16) }).map_err(err)?;
        rt.register(
            sock.id(),
            Entry::Listener(Arc::clone(&shared)),
            ffi::SRT_EPOLL_IN | ffi::SRT_EPOLL_ET,
        )
        .map_err(err)?;
        Ok((Self { sock, shared }, rx))
    }

    pub fn local_addr(&self) -> Option<SocketAddr> {
        self.sock.local_addr()
    }
}

impl Drop for Listener {
    fn drop(&mut self) {
        self.shared.closed.store(true, Ordering::Release);
        if let Ok(rt) = runtime() {
            rt.deregister(self.sock.id());
            lock(&rt.graveyard).push((Instant::now(), Arc::clone(&self.shared)));
        }
        // `sock` closes itself afterwards.
    }
}

unsafe extern "C" fn listen_callback(
    opaque: *mut c_void,
    ns: ffi::SRTSOCKET,
    _hsversion: c_int,
    peer: *const libc::sockaddr,
    stream_id: *const c_char,
) -> c_int {
    let run = || {
        if opaque.is_null() {
            return -1;
        }
        // SAFETY: `opaque` is the `ListenerShared` registered in `Listener::bind`, kept alive
        // as documented there. `peer` and `stream_id` are valid for the duration of the
        // call (libsrt contract); the stream id is NUL-terminated.
        let (shared, peer, stream_id) = unsafe {
            let shared = &*opaque.cast_const().cast::<ListenerShared>();
            let peer = from_sockaddr(peer);
            let sid = if stream_id.is_null() {
                None
            } else {
                Some(CStr::from_ptr(stream_id).to_string_lossy().into_owned())
            };
            (shared, peer, sid.filter(|s| !s.is_empty()))
        };
        if shared.admit(ns, peer, stream_id) {
            0
        } else {
            -1
        }
    };
    std::panic::catch_unwind(run).unwrap_or(-1)
}

// ---------------------------------------------------------------------------------------
// Logging

/// The handshakes the listen callback let through and a listener waits for, with the reject
/// reason libsrt logged for each when it failed. Only these are kept: libsrt logs the
/// handshakes the callback refused the same way, and a flood of those (a scan of the shared
/// port) used to push the reason of a real caller's failed handshake out of a bounded log
/// before the epoll thread picked it up, so a wrong passphrase was reported as "handshake
/// failed". Bounded by the pending handshakes ([`PENDING_LIMIT`]).
static REJECT_LOG: std::sync::LazyLock<Mutex<HashMap<ffi::SRTSOCKET, Option<c_int>>>> =
    std::sync::LazyLock::new(|| Mutex::new(HashMap::new()));

/// Keeps the reject reason libsrt will log for handshake socket `id` (listen callback).
fn await_logged_reject(id: ffi::SRTSOCKET) {
    lock(&REJECT_LOG).insert(id, None);
}

/// Records the reason libsrt logged for `id`, when a listener waits for it.
fn note_logged_reject(id: ffi::SRTSOCKET, reason: c_int) {
    if let Some(slot) = lock(&REJECT_LOG).get_mut(&id) {
        *slot = Some(reason);
    }
}

/// The reason logged for `id`, if any; stops waiting for it.
fn take_logged_reject(id: ffi::SRTSOCKET) -> Option<c_int> {
    lock(&REJECT_LOG).remove(&id).flatten()
}

/// Stops waiting for the reason of `id` (accepted, or forgotten).
fn forget_logged_reject(id: ffi::SRTSOCKET) {
    lock(&REJECT_LOG).remove(&id);
}

/// Reject reasons by their names in libsrt's log (`srt_rejectreason_name`).
const REJECT_NAMES: &[(&str, c_int)] = &[
    ("BADSECRET", ffi::SRT_REJ_BADSECRET),
    ("UNSECURE", ffi::SRT_REJ_UNSECURE),
    ("CRYPTO", ffi::SRT_REJ_CRYPTO),
    ("VERSION", ffi::SRT_REJ_VERSION),
    ("ROGUE", ffi::SRT_REJ_ROGUE),
    ("BACKLOG", ffi::SRT_REJ_BACKLOG),
    ("RESOURCE", ffi::SRT_REJ_RESOURCE),
    ("MESSAGEAPI", ffi::SRT_REJ_MESSAGEAPI),
    ("CONGESTION", ffi::SRT_REJ_CONGESTION),
    ("FILTER", ffi::SRT_REJ_FILTER),
    ("TIMEOUT", ffi::SRT_REJ_TIMEOUT),
];

/// Parses libsrt's "@<id>: newConnection: connection rejected due to: ... - ERROR:<NAME>"
/// warning: the only place where the listener side learns why a handshake that passed the
/// listen callback failed (the socket is gone by then).
pub(crate) fn parse_reject_log(msg: &str) -> Option<(ffi::SRTSOCKET, c_int)> {
    if !msg.contains("connection rejected") {
        return None;
    }
    let at = msg.find('@')?;
    let digits: String = msg
        .get(at + 1..)?
        .chars()
        .take_while(char::is_ascii_digit)
        .collect();
    let id = digits.parse().ok()?;
    let name = msg.get(msg.rfind("ERROR:")? + 6..)?;
    let reason = REJECT_NAMES
        .iter()
        .find(|(n, _)| name.starts_with(n))
        .map_or(ffi::SRT_REJ_UNKNOWN, |(_, r)| *r);
    Some((id, reason))
}

/// libsrt messages that it logs as errors although nothing is wrong: an accept on a listener
/// whose queue is empty (the epoll thread drains the queue until it is).
fn is_benign(msg: &str) -> bool {
    msg.contains("no pending connection available")
}

unsafe extern "C" fn log_handler(
    _opaque: *mut c_void,
    level: c_int,
    _file: *const c_char,
    _line: c_int,
    area: *const c_char,
    message: *const c_char,
) {
    let run = || {
        if message.is_null() {
            return;
        }
        // SAFETY: libsrt passes NUL-terminated strings valid for the duration of the call.
        let (msg, area) = unsafe {
            let msg = CStr::from_ptr(message).to_string_lossy();
            let area = if area.is_null() {
                std::borrow::Cow::Borrowed("")
            } else {
                CStr::from_ptr(area).to_string_lossy()
            };
            (msg, area)
        };
        let msg = msg.trim_end();
        if let Some((id, reason)) = parse_reject_log(msg) {
            note_logged_reject(id, reason);
        }
        if is_benign(msg) {
            tracing::trace!(target: "libsrt", area = %area, "{msg}");
        } else if level <= ffi::LOG_ERR {
            tracing::warn!(target: "libsrt", area = %area, "{msg}");
        } else if level == ffi::LOG_WARNING {
            tracing::debug!(target: "libsrt", area = %area, "{msg}");
        } else {
            tracing::trace!(target: "libsrt", area = %area, "{msg}");
        }
    };
    let _ = std::panic::catch_unwind(run);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_empty_accept_queue_is_not_an_error() {
        assert!(is_benign(
            ": srt_accept: no pending connection available at the moment"
        ));
        assert!(!is_benign(
            "@12:newConnection: connection rejected due to: X"
        ));
    }

    #[test]
    fn reject_log_lines_are_parsed() {
        assert_eq!(
            parse_reject_log(
                "@785310622: newConnection: connection rejected due to: UNKNOWN ERROR - ERROR:BADSECRET"
            ),
            Some((785_310_622, ffi::SRT_REJ_BADSECRET))
        );
        assert_eq!(
            parse_reject_log("@12:newConnection: connection rejected due to: X - ERROR:UNSECURE"),
            Some((12, ffi::SRT_REJ_UNSECURE))
        );
        assert_eq!(parse_reject_log("@12: something else"), None);
    }

    /// The reason of a handshake the listener waits for survives a flood of handshakes the
    /// listen callback refused (libsrt logs those the same way): the reasons of refused
    /// callers are not kept at all.
    #[test]
    fn a_flood_of_refused_handshakes_keeps_the_reason_of_an_awaited_one() {
        // Socket ids far from any libsrt would hand out in the other tests of this process.
        let awaited: ffi::SRTSOCKET = 0x3fff_0000;
        await_logged_reject(awaited);
        note_logged_reject(awaited, ffi::SRT_REJ_BADSECRET);
        for refused in 1..=300 {
            note_logged_reject(awaited + refused, ffi::SRT_REJX_UNAUTHORIZED);
        }
        assert_eq!(take_logged_reject(awaited), Some(ffi::SRT_REJ_BADSECRET));
        assert_eq!(take_logged_reject(awaited), None, "taken once");
        assert_eq!(take_logged_reject(awaited + 1), None, "never awaited");
    }

    #[test]
    fn socket_addresses_round_trip() {
        for addr in [
            "127.0.0.1:9000"
                .parse::<SocketAddr>()
                .unwrap_or_else(|_| unreachable!()),
            "[::1]:9001".parse().unwrap_or_else(|_| unreachable!()),
        ] {
            let (storage, _) = to_sockaddr(addr);
            // SAFETY: storage was filled by `to_sockaddr`.
            let back = unsafe { from_sockaddr(std::ptr::from_ref(&storage).cast()) };
            assert_eq!(back, Some(addr));
        }
    }
}
