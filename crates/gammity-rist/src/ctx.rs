//! The FFI glue: one librist context, its callbacks and the receiver's wake-up pipe.
//!
//! Ownership: [`Ctx`] owns the `rist_ctx`, the logging settings librist points to, and an
//! `Arc<Shared>` whose address is the callback argument. `rist_destroy` joins librist's
//! threads, so after it returns no callback runs any more and the settings and the `Arc` may
//! go. The wake-up pipe ([`Notify`]) is owned by the receiver and dropped after the context.

use std::ffi::{CStr, CString, c_char, c_int, c_void};
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::sync::{Arc, OnceLock};

use gammity_rist_sys as ffi;
use tokio::io::unix::AsyncFd;

use crate::srp::{self, SrpTable};
use crate::{PeerEvent, Profile, RistError, RistOptions, Shared};

/// One librist context (receiver or sender).
pub(crate) struct Ctx {
    raw: *mut ffi::rist_ctx,
    shared: Arc<Shared>,
    /// librist keeps a pointer to the settings for the life of the context.
    _log: Box<ffi::rist_logging_settings>,
    /// The verifiers a listener's SRP lookup searches; librist keeps its address.
    _srp: Option<Box<SrpTable>>,
}

// SAFETY: librist's public API is thread-safe for the calls made through a `Ctx`
// (`rist_receiver_data_read2` and `rist_sender_data_write` take librist's own locks), and the
// pointer is only freed in `Drop`, which needs exclusive access.
unsafe impl Send for Ctx {}
// SAFETY: see `Send`; `&Ctx` only offers those thread-safe calls.
unsafe impl Sync for Ctx {}

impl Ctx {
    pub(crate) fn receiver(
        opts: &RistOptions,
        notify: &Notify,
    ) -> Result<
        (
            Self,
            Option<tokio::sync::mpsc::UnboundedReceiver<PeerEvent>>,
        ),
        RistError,
    > {
        let (shared, events) = if opts.admission {
            let (shared, events) = Shared::with_gate(&opts.label, opts.profile == Profile::Simple);
            (shared, Some(events))
        } else {
            (Shared::new(&opts.label), None)
        };
        let ctx = Self::create(opts, shared, |raw, log| {
            // SAFETY: `raw` is a valid out pointer, `log` outlives the context (kept in `Ctx`).
            unsafe { ffi::rist_receiver_create(raw, profile(opts.profile), log) }
        })?;
        // SAFETY: `ctx.raw` is a live receiver context; the write end of the pipe stays open
        // for longer than the context (the receiver drops the context first).
        let rc = unsafe { ffi::rist_receiver_data_notify_fd_set(ctx.raw, notify.write_fd()) };
        check(rc, "cannot set the receiver wake-up")?;
        Ok((ctx.finish(opts, false)?, events))
    }

    pub(crate) fn sender(opts: &RistOptions) -> Result<Self, RistError> {
        // SAFETY: no arguments; returns a random even flow id.
        let flow_id = unsafe { ffi::rist_flow_id_create() };
        let ctx = Self::create(opts, Shared::new(&opts.label), |raw, log| {
            // SAFETY: as in `receiver`.
            unsafe { ffi::rist_sender_create(raw, profile(opts.profile), flow_id, log) }
        })?;
        ctx.finish(opts, true)
    }

    fn create(
        opts: &RistOptions,
        shared: Shared,
        create: impl FnOnce(*mut *mut ffi::rist_ctx, *mut ffi::rist_logging_settings) -> c_int,
    ) -> Result<Self, RistError> {
        init_global_logging();
        let shared = Arc::new(shared);
        let mut log = Box::new(ffi::rist_logging_settings {
            log_level: log_level(),
            log_cb: Some(log_cb),
            log_cb_arg: Arc::as_ptr(&shared).cast_mut().cast(),
            log_socket: -1,
            log_stream: std::ptr::null_mut(),
        });
        let mut raw = std::ptr::null_mut();
        let rc = create(&mut raw, &mut *log);
        if rc != 0 || raw.is_null() {
            return Err(RistError::Library(format!(
                "cannot create the {} profile context",
                opts.profile
            )));
        }
        Ok(Self {
            raw,
            shared,
            _log: log,
            _srp: None,
        })
    }

    /// Sets the callbacks, creates the peers and starts the context.
    fn finish(mut self, opts: &RistOptions, sender: bool) -> Result<Self, RistError> {
        let arg: *mut c_void = Arc::as_ptr(&self.shared).cast_mut().cast();
        // SAFETY: `self.raw` is live; `arg` points to `Shared`, kept alive by `self.shared`
        // until after `rist_destroy` (see `Drop`), and the callbacks only read it.
        let rc = unsafe {
            ffi::rist_stats_callback_set(self.raw, crate::STATS_INTERVAL_MS, Some(stats_cb), arg)
        };
        check(rc, "cannot set the statistics callback")?;
        // SAFETY: as above.
        let rc =
            unsafe { ffi::rist_connection_status_callback_set(self.raw, Some(status_cb), arg) };
        check(rc, "cannot set the connection callback")?;
        if opts.admission {
            // SAFETY: as above; the callbacks only read `Shared`.
            let rc = unsafe {
                ffi::rist_auth_handler_set(
                    self.raw,
                    Some(auth_connect_cb),
                    Some(auth_disconnect_cb),
                    arg,
                )
            };
            check(rc, "cannot set the connection handler")?;
        }
        if !opts.srp_users.is_empty() {
            self._srp = Some(Box::new(SrpTable::build(&opts.srp_users)?));
        }
        for peer in &opts.peers {
            let url = CString::new(opts.peer_url(peer, sender))
                .map_err(|_| RistError::Invalid("NUL byte in a peer option".into()))?;
            let mut config = std::ptr::null_mut();
            // SAFETY: `url` is a valid C string; `config` starts NULL, so librist allocates a
            // new configuration (freed below whatever the result).
            let rc = unsafe { ffi::rist_parse_address2(url.as_ptr(), &mut config) };
            let created = if rc == 0 && !config.is_null() {
                let mut handle = std::ptr::null_mut();
                // SAFETY: `self.raw` is live and not started; `config` is the configuration
                // librist just built. librist copies what it needs from it.
                let rc = unsafe { ffi::rist_peer_create(self.raw, &mut handle, config) };
                if rc == 0 {
                    self.enable_srp(handle, peer.listen, opts)?;
                }
                rc
            } else {
                -1
            };
            if !config.is_null() {
                // SAFETY: frees the configuration allocated by `rist_parse_address2`.
                unsafe { ffi::rist_peer_config_free2(&mut config) };
            }
            if created != 0 {
                return Err(RistError::Library(format!(
                    "cannot set up peer {} (address in use or not resolvable?)",
                    peer.address()
                )));
            }
        }
        // SAFETY: `self.raw` is live with its peers and callbacks set.
        let rc = unsafe { ffi::rist_start(self.raw) };
        check(rc, "cannot start")?;
        Ok(self)
    }

    /// Switches SRP authentication on for `handle`: a listener checks the users (a table, or
    /// the single user), a caller presents its credentials.
    fn enable_srp(
        &self,
        handle: *mut ffi::rist_peer,
        listen: bool,
        opts: &RistOptions,
    ) -> Result<(), RistError> {
        let rc = match (listen, &self._srp, &opts.srp_user) {
            (true, Some(table), _) => {
                let table: *const SrpTable = &**table;
                // SAFETY: `handle` is a peer of the live, not yet started context. `lookup`
                // matches librist's callback type; `table` lives in `self._srp` until after
                // `rist_destroy`, which is the last user of the pointer.
                unsafe {
                    ffi::rist_enable_eap_srp_2(
                        handle,
                        std::ptr::null(),
                        std::ptr::null(),
                        Some(srp::lookup),
                        table.cast_mut().cast(),
                    )
                }
            }
            (_, _, Some(user)) => {
                let (name, pass) = user.c_strings()?;
                // SAFETY: as above; the strings are valid C strings, copied by librist
                // before the call returns.
                unsafe {
                    ffi::rist_enable_eap_srp_2(
                        handle,
                        name.as_ptr(),
                        pass.as_ptr(),
                        None,
                        std::ptr::null_mut(),
                    )
                }
            }
            _ => return Ok(()),
        };
        check(rc, "cannot enable SRP authentication")
    }

    pub(crate) fn shared(&self) -> &Shared {
        &self.shared
    }

    pub(crate) fn shared_arc(&self) -> Arc<Shared> {
        Arc::clone(&self.shared)
    }

    /// Takes one released payload, if there is one, and hands it to `f` with its flags and
    /// the librist peer it arrived on.
    pub(crate) fn read(&self, mut f: impl FnMut(&[u8], u32, usize)) -> bool {
        let mut block: *mut ffi::rist_data_block = std::ptr::null_mut();
        // SAFETY: `self.raw` is a live receiver context; timeout 0 never blocks.
        let rc = unsafe { ffi::rist_receiver_data_read2(self.raw, &mut block, 0) };
        if rc < 0 || block.is_null() {
            return false;
        }
        // SAFETY: librist handed over a valid block; `payload` points to `payload_len` bytes
        // that stay valid until the block is freed below.
        unsafe {
            let b = &*block;
            if !b.payload.is_null() && b.payload_len > 0 {
                f(
                    std::slice::from_raw_parts(b.payload.cast::<u8>(), b.payload_len),
                    b.flags,
                    b.peer as usize,
                );
            }
            ffi::rist_receiver_data_block_free2(&mut block);
        }
        true
    }

    /// Queues one payload; false when librist refused it.
    pub(crate) fn write(&self, payload: &[u8]) -> bool {
        let block = ffi::rist_data_block {
            payload: payload.as_ptr().cast(),
            payload_len: payload.len(),
            ts_ntp: 0,
            virt_src_port: 0,
            virt_dst_port: 0,
            peer: std::ptr::null_mut(),
            flow_id: 0,
            seq: 0,
            flags: 0,
            r#ref: std::ptr::null_mut(),
        };
        // SAFETY: `self.raw` is a live sender context; librist copies the payload before it
        // returns.
        unsafe { ffi::rist_sender_data_write(self.raw, &block) >= 0 }
    }
}

impl Drop for Ctx {
    fn drop(&mut self) {
        // SAFETY: `self.raw` is live and dropped once; `rist_destroy` stops and joins
        // librist's threads, so no callback uses `shared` or the settings afterwards.
        unsafe { ffi::rist_destroy(self.raw) };
    }
}

fn profile(p: Profile) -> ffi::rist_profile {
    match p {
        Profile::Simple => ffi::RIST_PROFILE_SIMPLE,
        Profile::Main => ffi::RIST_PROFILE_MAIN,
        Profile::Advanced => ffi::RIST_PROFILE_ADVANCED,
    }
}

fn check(rc: c_int, what: &str) -> Result<(), RistError> {
    if rc == 0 {
        Ok(())
    } else {
        Err(RistError::Library(format!("{what} (librist error {rc})")))
    }
}

/// The level librist formats messages at: info when gammity's RIST log target shows debug
/// lines (they are mapped one level down), else warnings and errors only.
fn log_level() -> ffi::rist_log_level {
    if tracing::enabled!(target: "gammity::rist", tracing::Level::DEBUG) {
        ffi::RIST_LOG_INFO
    } else {
        ffi::RIST_LOG_WARN
    }
}

/// Routes librist's process-wide messages (address parsing, before a context exists) through
/// the same callback, once.
fn init_global_logging() {
    static GLOBAL: OnceLock<()> = OnceLock::new();
    GLOBAL.get_or_init(|| {
        let settings = Box::leak(Box::new(ffi::rist_logging_settings {
            log_level: ffi::RIST_LOG_WARN,
            log_cb: Some(log_cb),
            log_cb_arg: std::ptr::null_mut(),
            log_socket: -1,
            log_stream: std::ptr::null_mut(),
        }));
        // SAFETY: `settings` is leaked, so it lives for the rest of the process.
        unsafe { ffi::rist_logging_set_global(settings) };
    });
}

/// librist log callback: one line to `tracing`, target `gammity::rist`, one level down
/// (librist is chatty: its errors include per-interval loss reports).
unsafe extern "C" fn log_cb(
    arg: *mut c_void,
    level: ffi::rist_log_level,
    msg: *const c_char,
) -> c_int {
    if msg.is_null() {
        return 0;
    }
    // SAFETY: librist passes a NUL-terminated message valid for this call.
    let text = unsafe { CStr::from_ptr(msg) }.to_string_lossy();
    let text = text.trim_end();
    let label = if arg.is_null() {
        ""
    } else {
        // SAFETY: a non-NULL argument is the `Shared` of a live context (see `Ctx`).
        unsafe { &*arg.cast::<Shared>() }.label.as_str()
    };
    match level {
        ffi::RIST_LOG_ERROR => tracing::warn!(target: "gammity::rist", rist = label, "{text}"),
        ffi::RIST_LOG_WARN => tracing::info!(target: "gammity::rist", rist = label, "{text}"),
        ffi::RIST_LOG_NOTICE | ffi::RIST_LOG_INFO => {
            tracing::debug!(target: "gammity::rist", rist = label, "{text}");
        }
        _ => tracing::trace!(target: "gammity::rist", rist = label, "{text}"),
    }
    0
}

/// librist statistics callback: folds the JSON into the totals and frees the container.
unsafe extern "C" fn stats_cb(arg: *mut c_void, stats: *const ffi::rist_stats) -> c_int {
    if stats.is_null() {
        return 0;
    }
    // SAFETY: `stats` is a container librist handed over (we free it below); its JSON is a
    // NUL-terminated string or NULL. `arg` is the `Shared` of the live context.
    unsafe {
        let json = (*stats).stats_json;
        if !arg.is_null() && !json.is_null() {
            let shared = &*arg.cast::<Shared>();
            shared.apply_report(&CStr::from_ptr(json).to_string_lossy());
        }
        ffi::rist_stats_free(stats);
    }
    0
}

/// librist connection callback: keeps the set of connected peers.
unsafe extern "C" fn status_cb(
    arg: *mut c_void,
    peer: *mut ffi::rist_peer,
    status: ffi::rist_connection_status,
) {
    if arg.is_null() {
        return;
    }
    // SAFETY: `arg` is the `Shared` of the live context.
    let shared = unsafe { &*arg.cast::<Shared>() };
    let up = matches!(
        status,
        ffi::RIST_CONNECTION_ESTABLISHED | ffi::RIST_CLIENT_CONNECTED
    );
    shared.peer_connected(peer as usize, up);
    match status {
        ffi::RIST_CLIENT_CONNECTED => {
            // SAFETY: `peer` is the live peer librist reports on; the accessor only reads
            // (on librist's thread, which runs the exchange) and returns NULL or a string
            // that lives as long as the peer.
            let name = unsafe {
                let p = ffi::gammity_rist_peer_srp_username(peer);
                (!p.is_null()).then(|| CStr::from_ptr(p).to_string_lossy().into_owned())
            };
            shared.client_connected(peer as usize, name);
        }
        ffi::RIST_CLIENT_TIMED_OUT => shared.client_timed_out(peer as usize),
        _ => {}
    }
    let what = match status {
        ffi::RIST_CONNECTION_ESTABLISHED => "connection established",
        ffi::RIST_CONNECTION_TIMED_OUT => "connection timed out",
        ffi::RIST_CLIENT_CONNECTED => "peer connected",
        _ => "peer timed out",
    };
    tracing::debug!(target: "gammity::rist", rist = shared.label.as_str(), "{what}");
}

/// librist connect callback (receiver with admission): notes where the peer sends from. It
/// never refuses: the decision follows once the peer has authenticated.
unsafe extern "C" fn auth_connect_cb(
    arg: *mut c_void,
    conn_ip: *const c_char,
    conn_port: u16,
    _local_ip: *const c_char,
    _local_port: u16,
    peer: *mut ffi::rist_peer,
) -> c_int {
    if arg.is_null() || conn_ip.is_null() {
        return 0;
    }
    // SAFETY: `arg` is the `Shared` of the live context; `conn_ip` is a NUL-terminated string
    // valid for this call.
    let (shared, ip) = unsafe { (&*arg.cast::<Shared>(), CStr::from_ptr(conn_ip)) };
    let addr = ip
        .to_str()
        .ok()
        .and_then(|s| s.parse::<std::net::IpAddr>().ok())
        .map(|ip| std::net::SocketAddr::new(ip, conn_port));
    shared.peer_arrived(peer as usize, addr);
    0
}

/// librist disconnect callback: forgets the peer.
unsafe extern "C" fn auth_disconnect_cb(arg: *mut c_void, peer: *mut ffi::rist_peer) -> c_int {
    if !arg.is_null() {
        // SAFETY: `arg` is the `Shared` of the live context.
        unsafe { &*arg.cast::<Shared>() }.peer_removed(peer as usize);
    }
    0
}

/// The wake-up pipe of a receiver: librist writes a byte to it whenever it released data.
pub(crate) struct Notify {
    read: AsyncFd<OwnedFd>,
    write: OwnedFd,
}

impl Notify {
    pub(crate) fn new() -> Result<Self, RistError> {
        let mut fds = [0 as c_int; 2];
        // SAFETY: `fds` has room for the two descriptors `pipe` writes.
        if unsafe { libc::pipe(fds.as_mut_ptr()) } != 0 {
            return Err(std::io::Error::last_os_error().into());
        }
        // SAFETY: `pipe` succeeded, so both descriptors are open and owned by nobody else.
        let (read, write) = unsafe { (OwnedFd::from_raw_fd(fds[0]), OwnedFd::from_raw_fd(fds[1])) };
        for fd in [&read, &write] {
            set_nonblocking_cloexec(fd)?;
        }
        // SAFETY: the `OwnedFd` is the read end of a pipe this function just created; the
        // `AsyncFd` owns it and nothing else closes or replaces it.
        let read = unsafe { AsyncFd::register_with_interest(read, tokio::io::Interest::READABLE) }
            .map_err(std::io::Error::from)?;
        Ok(Self { read, write })
    }

    fn write_fd(&self) -> c_int {
        self.write.as_raw_fd()
    }

    /// Waits until librist signalled, then empties the pipe.
    pub(crate) async fn wait(&self) -> Result<(), RistError> {
        let mut guard = self.read.readable().await?;
        let mut buf = [0u8; 256];
        loop {
            // SAFETY: reads into a local buffer of the given size from an open descriptor.
            let n = unsafe {
                libc::read(
                    self.read.get_ref().as_raw_fd(),
                    buf.as_mut_ptr().cast(),
                    buf.len(),
                )
            };
            if n > 0 {
                continue;
            }
            if n < 0 {
                let err = std::io::Error::last_os_error();
                if err.kind() == std::io::ErrorKind::Interrupted {
                    continue;
                }
                if err.kind() != std::io::ErrorKind::WouldBlock {
                    return Err(err.into());
                }
            }
            break;
        }
        guard.clear_ready();
        Ok(())
    }
}

fn set_nonblocking_cloexec(fd: &OwnedFd) -> std::io::Result<()> {
    let raw = fd.as_raw_fd();
    // SAFETY: `fcntl` on an open descriptor with integer arguments only.
    unsafe {
        let flags = libc::fcntl(raw, libc::F_GETFL);
        if flags < 0 || libc::fcntl(raw, libc::F_SETFL, flags | libc::O_NONBLOCK) < 0 {
            return Err(std::io::Error::last_os_error());
        }
        let fdflags = libc::fcntl(raw, libc::F_GETFD);
        if fdflags < 0 || libc::fcntl(raw, libc::F_SETFD, fdflags | libc::FD_CLOEXEC) < 0 {
            return Err(std::io::Error::last_os_error());
        }
    }
    Ok(())
}

pub(crate) fn library_version() -> String {
    // SAFETY: returns a pointer to a static NUL-terminated string.
    unsafe { CStr::from_ptr(ffi::librist_version()) }
        .to_string_lossy()
        .into_owned()
}
