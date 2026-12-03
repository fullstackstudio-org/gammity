//! SRT transport layer of gammity (AD-4), shared by the SRT input and the SRT output.
//!
//! The protocol is libsrt (built statically from vendored sources by `gammity-srt-sys`).
//! This crate hides it behind a small async API, so the input and output drivers know
//! nothing about libsrt:
//!
//! - [`SrtOptions`]: latency, passphrase, key length, stream id, timeouts, local address.
//! - [`connect`]: caller mode, returns an [`SrtConnection`].
//! - [`SrtServer`]: listener mode; [`SrtServer::next_request`] yields an [`SrtRequest`] for
//!   every caller that completed the handshake, and for every caller that was refused
//!   (listener full, wrong passphrase, encryption mismatch), so the driver can count and
//!   report them.
//! - [`SrtConnection`]: [`SrtConnection::recv`] (cancel-safe), [`SrtConnection::send`]
//!   (never waits: a full send buffer drops the message), [`SrtConnection::stats`].
//!
//! # Behaviour worth knowing
//!
//! - All I/O is non-blocking. One dedicated thread waits on libsrt's epoll and wakes tokio
//!   tasks; data moves directly between the tasks and libsrt's bounded buffers (see the
//!   `rt` module).
//! - The listener admits at most `max_peers` live connections; libsrt rejects further
//!   callers during the handshake with the reject code "overload" (1402).
//! - A listener never sets `pbkeylen`: it takes the key length announced by the caller, so
//!   callers that do not set `pbkeylen` (ffmpeg and srt-live-transmit defaults) connect.
//! - Encryption is enforced (`SRTO_ENFORCEDENCRYPTION`): a wrong passphrase or a passphrase on
//!   one side only rejects the connection.
//! - Live mode only (`SRTT_LIVE`), at most [`MAX_PAYLOAD`] bytes per message.
//! - Bonding (socket groups, `bond` module): [`connect_bonded`] and
//!   [`SrtServer::bind_bonded`] connect over several paths in `broadcast` or `backup` mode;
//!   the result is an ordinary [`SrtConnection`] with per-path state in
//!   [`SrtConnection::paths`].
//! - Optional libsrt packet filter (`packetfilter`, e.g. FEC `fec,cols:10,rows:5`) and
//!   bandwidth limits (`maxbw_kbps`, `inputbw_kbps`, `oheadbw`). A listener's options are
//!   inherited by the connections it accepts.
//! - `statsout`: every connection can log its statistics periodically as one JSON line on the
//!   log target `gammity::srt::stats` (see [`SrtOptions::statsout`]). A log line was chosen
//!   over a CSV file per connection: it needs no file management (rotation, clean-up of
//!   short-lived connections), works in containers and goes wherever the log goes.
//!
//! See `docs/decisions/srt.md` for the interop measurements.

use std::fmt;
use std::future::{Future, poll_fn};
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use std::pin::Pin;
use std::sync::Arc;
use std::task::{Context, Poll};
use std::time::Duration;

use bytes::{Bytes, BytesMut};
use gammity_config::model::{SrtInput, SrtIpVersion, SrtMode, SrtOutput};
use gammity_config::secret::Secret;
use gammity_srt_sys as ffi;
use tokio::sync::mpsc;

#[allow(unsafe_code)] // The FFI layer: every unsafe block carries a SAFETY comment.
mod rt;

#[allow(unsafe_code)] // `getifaddrs`, see the module.
mod ifaddr;

use rt::{ConnectError, Incoming, LastError, Sock};
pub use rt::{DroppedHook, Handshake, HandshakeHook, HandshakeInfo};

/// Largest payload of one SRT data packet in live mode (7 TS packets).
pub const MAX_PAYLOAD: usize = 1316;

/// Upper bound of the bandwidth options (10 Gbit/s).
const MAX_BW_KBPS: u64 = 10_000_000;

/// Receive buffers keep at least this much free room (largest SRT payload is 1456 bytes).
const RECV_ROOM: usize = 1500;
/// Size of a receive slab: one allocation per this many bytes, not per message.
const RECV_SLAB: usize = 64 * 1024;
/// Messages one [`SrtConnection::recv_batch`] takes at most.
pub const MAX_BATCH_MESSAGES: usize = 32;
/// After the peer closed, data still in the latency buffer is read out for at most this
/// long (libsrt only hands it out once its delivery time has come).
const DRAIN_LIMIT: Duration = Duration::from_secs(2);
/// Poll interval while draining.
const DRAIN_POLL: Duration = Duration::from_millis(10);

/// Default UDP socket buffer, large enough for high-bitrate streams (the kernel may cap it
/// at `net.core.rmem_max` / `wmem_max`).
const UDP_BUFFER: i32 = 4 * 1024 * 1024;

/// Errors of the SRT transport.
#[derive(Debug, thiserror::Error)]
pub enum SrtError {
    /// The options are not usable.
    #[error("invalid SRT option: {0}")]
    Invalid(String),
    /// The peer did not answer within the connect timeout.
    #[error("SRT connection timed out")]
    Timeout,
    /// The handshake was rejected (by the peer, or by us on the listener side).
    #[error("SRT connection rejected: {0}")]
    Rejected(RejectKind),
    /// Socket or other I/O failure.
    #[error("SRT i/o error: {0}")]
    Io(String),
    /// The connection or listener is closed.
    #[error("SRT connection closed")]
    Closed,
}

impl From<LastError> for SrtError {
    fn from(e: LastError) -> Self {
        Self::Io(e.to_string())
    }
}

/// Why a handshake was rejected.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RejectKind {
    /// The passphrases differ.
    BadPassphrase,
    /// One side uses encryption and the other does not (or the crypto modes differ).
    EncryptionMismatch,
    /// The listener already serves as many peers as it may.
    Busy,
    /// The listener's handshake hook refused the caller's request as malformed (reject code
    /// 1400).
    BadRequest,
    /// The listener's handshake hook refused the caller as not authorised (reject code
    /// 1401).
    Unauthorized,
    /// The listener's handshake hook refused the caller's request (reject code 1403).
    Forbidden,
    /// The listener's handshake hook knows nothing by the name the caller asked for (reject
    /// code 1404).
    NotFound,
    /// Any other reason, as reported by libsrt.
    Other(String),
}

impl fmt::Display for RejectKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::BadPassphrase => f.write_str("wrong passphrase"),
            Self::EncryptionMismatch => {
                f.write_str("encryption mismatch (passphrase set on one side only)")
            }
            Self::Busy => f.write_str("listener busy"),
            Self::BadRequest => f.write_str("bad request"),
            Self::Unauthorized => f.write_str("not authorised"),
            Self::Forbidden => f.write_str("forbidden"),
            Self::NotFound => f.write_str("not found"),
            Self::Other(s) => f.write_str(s),
        }
    }
}

impl RejectKind {
    /// Classifies a libsrt reject reason code.
    fn from_code(code: i32) -> Self {
        match code {
            ffi::SRT_REJ_BADSECRET => Self::BadPassphrase,
            ffi::SRT_REJ_UNSECURE | ffi::SRT_REJ_CRYPTO => Self::EncryptionMismatch,
            ffi::SRT_REJX_OVERLOAD | ffi::SRT_REJ_BACKLOG => Self::Busy,
            ffi::SRT_REJX_BAD_REQUEST => Self::BadRequest,
            ffi::SRT_REJX_UNAUTHORIZED => Self::Unauthorized,
            ffi::SRT_REJX_FORBIDDEN => Self::Forbidden,
            ffi::SRT_REJX_NOTFOUND => Self::NotFound,
            ffi::SRT_REJ_UNKNOWN => Self::Other("handshake failed".into()),
            other => Self::Other(rt::reject_reason_text(other)),
        }
    }

    /// Whether the rejection is about the passphrase or encryption settings.
    pub fn is_auth(&self) -> bool {
        matches!(self, Self::BadPassphrase | Self::EncryptionMismatch)
    }
}

/// An SRT passphrase. Never shown in `Debug` output.
#[derive(Clone, PartialEq, Eq)]
pub struct SrtPassphrase(String);

impl SrtPassphrase {
    /// Checks the length (10 to 79 bytes, as libsrt requires).
    pub fn new(value: impl Into<String>) -> Result<Self, SrtError> {
        let value = value.into();
        if !(10..=79).contains(&value.len()) {
            return Err(SrtError::Invalid(
                "passphrase must be 10 to 79 bytes long".into(),
            ));
        }
        Ok(Self(value))
    }
}

impl fmt::Debug for SrtPassphrase {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("SrtPassphrase(***)")
    }
}

/// Connection options of one SRT endpoint.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SrtOptions {
    /// Receive latency (and peer latency for sending). SRT recovers losses within it.
    pub latency: Duration,
    /// Encryption passphrase; `None` means unencrypted.
    pub passphrase: Option<SrtPassphrase>,
    /// AES key length in bytes (16, 24 or 32) announced when this side initiates (caller).
    /// A listener takes the length of the caller.
    pub pbkeylen: u8,
    /// Stream id sent by a caller.
    pub streamid: Option<String>,
    /// Time allowed for the handshake.
    pub connect_timeout: Duration,
    /// Time without any packet from the peer after which the connection counts as broken.
    pub peer_idle_timeout: Duration,
    /// Local address to bind (caller: source address; listener: listen address). `None`
    /// binds to all IPv4 addresses.
    pub local_ip: Option<IpAddr>,
    /// Listener only: bind one listener on each of these addresses (same port; callers may
    /// use any of them). Takes the place of `local_ip` when not empty; see
    /// [`interface_ipv4s`].
    pub listen_ips: Vec<IpAddr>,
    /// Scope id (interface index) of the link-local IPv6 addresses in `listen_ips`; 0: none.
    pub listen_scope: u32,
    /// libsrt packet filter (`SRTO_PACKETFILTER`), e.g. `fec,cols:10,rows:5`.
    pub packetfilter: Option<String>,
    /// Absolute send bandwidth limit in kbit/s (`SRTO_MAXBW`).
    pub maxbw_kbps: Option<u64>,
    /// Expected input rate in kbit/s (`SRTO_INPUTBW`); makes the limit relative.
    pub inputbw_kbps: Option<u64>,
    /// Retransmission overhead in percent above the input rate (`SRTO_OHEADBW`, 5 to 100);
    /// makes the limit relative.
    pub oheadbw: Option<u8>,
    /// Interval of the JSON statistics log line of every connection; `None` = off. The line
    /// is written from [`SrtConnection::stats`], which the drivers call about once a
    /// second, so the effective interval is rounded up to their polling period.
    pub statsout: Option<Duration>,
    /// Name of the endpoint in the statistics line (the input or output id).
    pub stats_label: Option<String>,
}

impl Default for SrtOptions {
    /// 120 ms latency, unencrypted, 5 s connect and idle timeouts.
    fn default() -> Self {
        Self {
            latency: Duration::from_millis(120),
            passphrase: None,
            pbkeylen: 16,
            streamid: None,
            connect_timeout: Duration::from_secs(5),
            peer_idle_timeout: Duration::from_secs(5),
            local_ip: None,
            listen_ips: Vec::new(),
            listen_scope: 0,
            packetfilter: None,
            maxbw_kbps: None,
            inputbw_kbps: None,
            oheadbw: None,
            statsout: None,
            stats_label: None,
        }
    }
}

/// The settings of one caller of a listener that serves several outputs, set during its
/// handshake by a [`HandshakeHook`] ([`Handshake::AcceptWith`]).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct AcceptOptions {
    /// Encryption passphrase of this connection; `None`: unencrypted (a caller with a
    /// passphrase is then refused).
    pub passphrase: Option<SrtPassphrase>,
    /// Latency of this connection.
    pub latency: Option<Duration>,
    /// Absolute send bandwidth limit in kbit/s (`SRTO_MAXBW`).
    pub maxbw_kbps: Option<u64>,
    /// Expected input rate in kbit/s (`SRTO_INPUTBW`).
    pub inputbw_kbps: Option<u64>,
    /// Retransmission overhead in percent (`SRTO_OHEADBW`).
    pub oheadbw: Option<u8>,
}

impl AcceptOptions {
    /// The settings of an SRT output for its callers on a shared listener (passphrase,
    /// latency, bandwidth).
    pub fn from_options(opts: &SrtOptions) -> Self {
        Self {
            passphrase: opts.passphrase.clone(),
            latency: Some(opts.latency),
            maxbw_kbps: opts.maxbw_kbps,
            inputbw_kbps: opts.inputbw_kbps,
            oheadbw: opts.oheadbw,
        }
    }

    /// Sets the options on the handshake socket of a caller.
    fn apply(&self, s: &Sock) -> Result<(), SrtError> {
        if let Some(latency) = self.latency {
            let ms = i32::try_from(latency.as_millis()).unwrap_or(i32::MAX);
            s.set_int(ffi::SRTO_RCVLATENCY, ms)?;
            s.set_int(ffi::SRTO_PEERLATENCY, ms)?;
        }
        if let Some(pass) = &self.passphrase {
            s.set_bytes(ffi::SRTO_PASSPHRASE, pass.0.as_bytes())
                .map_err(|e| SrtError::Invalid(format!("passphrase: {e}")))?;
        }
        let bw = SrtOptions {
            maxbw_kbps: self.maxbw_kbps,
            inputbw_kbps: self.inputbw_kbps,
            oheadbw: self.oheadbw,
            ..SrtOptions::default()
        };
        bw.set_bandwidth(s)
    }
}

/// The fields that the SRT input and output share in the config.
struct CommonConfig<'a> {
    id: &'a str,
    latency_ms: u32,
    passphrase: Option<&'a Secret>,
    pbkeylen: Option<u8>,
    streamid: Option<&'a String>,
    connect_timeout_s: u32,
    packetfilter: Option<&'a String>,
    statsout_s: Option<u32>,
}

impl SrtOptions {
    /// Options of an SRT input. Resolves the passphrase (environment references are read now);
    /// `local_ip` is left unset, the driver resolves `interface`/`host` itself.
    pub fn from_input(input: &SrtInput) -> Result<Self, SrtError> {
        let opts = Self::from_common(&CommonConfig {
            id: &input.id,
            latency_ms: input.latency_ms,
            passphrase: input.passphrase.as_ref(),
            pbkeylen: input.pbkeylen,
            streamid: input.streamid.as_ref(),
            connect_timeout_s: input.connect_timeout_s,
            packetfilter: input.packetfilter.as_ref(),
            statsout_s: input.statsout_s,
        })?;
        opts.validate()?;
        Ok(opts)
    }

    /// Options of an SRT output; see [`SrtOptions::from_input`].
    pub fn from_output(output: &SrtOutput) -> Result<Self, SrtError> {
        let mut opts = Self::from_common(&CommonConfig {
            id: &output.id,
            latency_ms: output.latency_ms,
            passphrase: output.passphrase.as_ref(),
            pbkeylen: output.pbkeylen,
            streamid: output.streamid.as_ref(),
            connect_timeout_s: output.connect_timeout_s,
            packetfilter: output.packetfilter.as_ref(),
            statsout_s: output.statsout_s,
        })?;
        // Bandwidth limits only matter for the sending side.
        opts.maxbw_kbps = output.maxbw_kbps;
        opts.inputbw_kbps = output.inputbw_kbps;
        opts.oheadbw = output.oheadbw;
        opts.validate()?;
        Ok(opts)
    }

    fn from_common(c: &CommonConfig<'_>) -> Result<Self, SrtError> {
        let passphrase = match c.passphrase {
            Some(secret) => {
                let value = secret
                    .resolve()
                    .map_err(|e| SrtError::Invalid(format!("passphrase: {e}")))?;
                Some(SrtPassphrase::new(value.into_owned())?)
            }
            None => None,
        };
        let opts = Self {
            latency: Duration::from_millis(u64::from(c.latency_ms)),
            passphrase,
            pbkeylen: c.pbkeylen.unwrap_or(16),
            streamid: c.streamid.cloned(),
            connect_timeout: Duration::from_secs(u64::from(c.connect_timeout_s.max(1))),
            packetfilter: c.packetfilter.cloned(),
            statsout: c
                .statsout_s
                .map(|s| Duration::from_secs(u64::from(s.max(1)))),
            stats_label: Some(c.id.to_owned()),
            ..Self::default()
        };
        Ok(opts)
    }

    /// Checks the options for values libsrt would reject.
    pub fn validate(&self) -> Result<(), SrtError> {
        if !matches!(self.pbkeylen, 16 | 24 | 32) {
            return Err(SrtError::Invalid("pbkeylen must be 16, 24 or 32".into()));
        }
        if let Some(sid) = &self.streamid
            && sid.len() > 512
        {
            return Err(SrtError::Invalid(
                "streamid must be at most 512 bytes".into(),
            ));
        }
        if self.connect_timeout.is_zero() {
            return Err(SrtError::Invalid("connect timeout must not be 0".into()));
        }
        if let Some(filter) = &self.packetfilter {
            gammity_config::model::check_packetfilter(filter)
                .map_err(|e| SrtError::Invalid(format!("packetfilter {e}")))?;
        }
        if let Some(pct) = self.oheadbw
            && !(5..=100).contains(&pct)
        {
            return Err(SrtError::Invalid("oheadbw must be 5 to 100 percent".into()));
        }
        if self.maxbw_kbps.is_some() && (self.oheadbw.is_some() || self.inputbw_kbps.is_some()) {
            return Err(SrtError::Invalid(
                "maxbw_kbps cannot be combined with inputbw_kbps or oheadbw".into(),
            ));
        }
        for (name, v) in [
            ("maxbw_kbps", self.maxbw_kbps),
            ("inputbw_kbps", self.inputbw_kbps),
        ] {
            if v.is_some_and(|k| !(1..=MAX_BW_KBPS).contains(&k)) {
                return Err(SrtError::Invalid(format!(
                    "{name} must be 1 to {MAX_BW_KBPS}"
                )));
            }
        }
        if self.statsout.is_some_and(|d| d.is_zero()) {
            return Err(SrtError::Invalid("statsout interval must not be 0".into()));
        }
        Ok(())
    }

    /// Sets the bandwidth options. libsrt: `SRTO_MAXBW` > 0 is an absolute limit; 0 makes
    /// the limit `INPUTBW` (or the measured input rate) plus `OHEADBW` percent.
    fn set_bandwidth(&self, s: &Sock) -> Result<(), SrtError> {
        // kbit/s to bytes/s; validate() bounds the values, so this cannot overflow.
        let bytes = |kbps: u64| i64::try_from(kbps * 125).unwrap_or(i64::MAX);
        if let Some(max) = self.maxbw_kbps {
            s.set_i64(ffi::SRTO_MAXBW, bytes(max))
                .map_err(|e| SrtError::Invalid(format!("maxbw_kbps: {e}")))?;
        } else if self.inputbw_kbps.is_some() || self.oheadbw.is_some() {
            s.set_i64(ffi::SRTO_MAXBW, 0)
                .map_err(|e| SrtError::Invalid(format!("maxbw_kbps: {e}")))?;
            if let Some(input) = self.inputbw_kbps {
                s.set_i64(ffi::SRTO_INPUTBW, bytes(input))
                    .map_err(|e| SrtError::Invalid(format!("inputbw_kbps: {e}")))?;
            }
            if let Some(pct) = self.oheadbw {
                s.set_int(ffi::SRTO_OHEADBW, i32::from(pct))
                    .map_err(|e| SrtError::Invalid(format!("oheadbw: {e}")))?;
            }
        }
        Ok(())
    }

    fn stats_out(&self) -> Option<StatsOut> {
        self.statsout.map(|every| StatsOut {
            every,
            label: self.stats_label.clone().unwrap_or_default(),
            next: std::sync::Mutex::new(std::time::Instant::now() + every),
        })
    }

    fn local(&self, port: u16, v6: bool) -> SocketAddr {
        let any = if v6 {
            IpAddr::V6(Ipv6Addr::UNSPECIFIED)
        } else {
            IpAddr::V4(Ipv4Addr::UNSPECIFIED)
        };
        SocketAddr::new(self.local_ip.unwrap_or(any), port)
    }

    /// Creates a socket with these options. `caller` decides whether the key length and the
    /// stream id are set (they only matter on the initiating side).
    fn socket(&self, caller: bool) -> Result<Sock, SrtError> {
        let s = Sock::create()?;
        s.set_int(ffi::SRTO_TRANSTYPE, ffi::SRTT_LIVE)?;
        self.configure(&s, caller)?;
        Ok(s)
    }

    /// Creates a caller socket group with these options (a group is always live mode; its
    /// links take the options over).
    fn group(&self, mode: BondMode) -> Result<Sock, SrtError> {
        let s = Sock::create_group(mode.group_type())
            .map_err(|e| SrtError::Io(format!("cannot create an SRT group (bonding): {e}")))?;
        self.configure(&s, true)?;
        Ok(s)
    }

    /// Sets the options on a socket or a group.
    fn configure(&self, s: &Sock, caller: bool) -> Result<(), SrtError> {
        let ms = |d: Duration| i32::try_from(d.as_millis()).unwrap_or(i32::MAX);
        s.set_int(ffi::SRTO_RCVLATENCY, ms(self.latency))?;
        s.set_int(ffi::SRTO_PEERLATENCY, ms(self.latency))?;
        s.set_int(ffi::SRTO_CONNTIMEO, ms(self.connect_timeout))?;
        s.set_int(ffi::SRTO_PEERIDLETIMEO, ms(self.peer_idle_timeout))?;
        s.set_int(ffi::SRTO_ENFORCEDENCRYPTION, 1)?;
        // Best effort: the kernel caps the UDP buffers at rmem_max/wmem_max.
        let _ = s.set_int(ffi::SRTO_UDP_RCVBUF, UDP_BUFFER);
        let _ = s.set_int(ffi::SRTO_UDP_SNDBUF, UDP_BUFFER);
        if let Some(pass) = &self.passphrase {
            s.set_bytes(ffi::SRTO_PASSPHRASE, pass.0.as_bytes())
                .map_err(|e| SrtError::Invalid(format!("passphrase: {e}")))?;
            if caller {
                s.set_int(ffi::SRTO_PBKEYLEN, i32::from(self.pbkeylen))?;
            }
        }
        if let Some(filter) = &self.packetfilter {
            s.set_bytes(ffi::SRTO_PACKETFILTER, filter.as_bytes())
                .map_err(|e| SrtError::Invalid(format!("packetfilter: {e}")))?;
        }
        self.set_bandwidth(s)?;
        if caller && let Some(sid) = &self.streamid {
            s.set_bytes(ffi::SRTO_STREAMID, sid.as_bytes())
                .map_err(|e| SrtError::Invalid(format!("streamid: {e}")))?;
        }
        Ok(())
    }
}

/// Connects as caller to `remote` (`host:port`, the host may be a name).
pub async fn connect(remote: &str, opts: &SrtOptions) -> Result<SrtConnection, SrtError> {
    opts.validate()?;
    let target = resolve(remote, opts.local_ip, opts.connect_timeout).await?;
    let sock = opts.socket(true)?;
    if opts.local_ip.is_some() {
        sock.bind(opts.local(0, target.is_ipv6()))?;
    }
    // libsrt enforces the connect timeout itself; the outer limit is a safety net.
    let limit = opts.connect_timeout + Duration::from_secs(1);
    match rt::connect(sock, target, limit).await {
        Ok(conn) => Ok(
            SrtConnection::new(conn, Some(target), opts.streamid.clone())
                .with_stats_out(opts.stats_out()),
        ),
        Err(e) => Err(connect_error(e)),
    }
}

fn connect_error(e: ConnectError) -> SrtError {
    match e {
        ConnectError::Timeout => SrtError::Timeout,
        ConnectError::Rejected(code) if code == ffi::SRT_REJ_TIMEOUT => SrtError::Timeout,
        ConnectError::Rejected(code) => SrtError::Rejected(RejectKind::from_code(code)),
        ConnectError::Setup(e) => e.into(),
        ConnectError::Runtime(e) => SrtError::Io(e),
    }
}

/// Resolves `remote` (`host:port`), preferring an address of the family of `local_ip`, else
/// IPv4.
async fn resolve(
    remote: &str,
    local_ip: Option<IpAddr>,
    limit: Duration,
) -> Result<SocketAddr, SrtError> {
    let lookup = tokio::net::lookup_host(remote);
    let addrs: Vec<SocketAddr> = match tokio::time::timeout(limit, lookup).await {
        Err(_) => return Err(SrtError::Timeout),
        Ok(Err(e)) => return Err(SrtError::Io(format!("cannot resolve {remote}: {e}"))),
        Ok(Ok(a)) => a.collect(),
    };
    // Prefer an address of the same family as the local address, else the first (IPv4 first).
    let want_v6 = local_ip.map(|ip| ip.is_ipv6());
    addrs
        .iter()
        .find(|a| want_v6.is_none_or(|v6| a.is_ipv6() == v6))
        .or_else(|| addrs.iter().find(|a| a.is_ipv4()))
        .or_else(|| addrs.first())
        .copied()
        .ok_or_else(|| SrtError::Io(format!("{remote} has no address")))
}

/// Every IPv4 address of the interface called `name`, in the order the system lists them.
/// An error when the interface does not exist or has no IPv4 address.
pub fn interface_ipv4s(name: &str) -> std::io::Result<Vec<IpAddr>> {
    Ok(interface_listen_addrs(name, SrtIpVersion::V4, false)?.ips)
}

/// The addresses a listener on a whole interface binds, see [`interface_listen_addrs`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InterfaceAddrs {
    /// The addresses, IPv4 first, then IPv6 (global, then link-local).
    pub ips: Vec<IpAddr>,
    /// The scope id (interface index) that link-local IPv6 addresses in `ips` need; 0 when
    /// there is none.
    pub scope: u32,
}

/// Whether `ip` is a link-local unicast IPv6 address (`fe80::/10`), which only means
/// something together with an interface (scope id).
#[must_use]
pub fn is_link_local_v6(ip: &IpAddr) -> bool {
    matches!(ip, IpAddr::V6(v6) if v6.segments()[0] & 0xffc0 == 0xfe80)
}

/// The addresses of the interface called `name` that a listener binds for `version`:
/// `V4` its IPv4 addresses, `V6` its global IPv6 addresses (plus the link-local ones when
/// `link_local` is set), `Both` all of them. An error when the interface does not exist or
/// has none of the wanted addresses (with `Both`: none at all).
pub fn interface_listen_addrs(
    name: &str,
    version: SrtIpVersion,
    link_local: bool,
) -> std::io::Result<InterfaceAddrs> {
    select_addrs(&ifaddr::list()?, name, version, link_local)
}

fn select_addrs(
    list: &[ifaddr::IfAddr],
    name: &str,
    version: SrtIpVersion,
    link_local: bool,
) -> std::io::Result<InterfaceAddrs> {
    let of_name: Vec<&ifaddr::IfAddr> = list.iter().filter(|a| a.name == name).collect();
    let want_v4 = matches!(version, SrtIpVersion::V4 | SrtIpVersion::Both);
    let want_v6 = matches!(version, SrtIpVersion::V6 | SrtIpVersion::Both);
    let mut ips: Vec<IpAddr> = Vec::new();
    let mut scope = 0;
    if want_v4 {
        ips.extend(of_name.iter().filter(|a| a.ip.is_ipv4()).map(|a| a.ip));
    }
    if want_v6 {
        let v6 = |ll: bool| {
            of_name
                .iter()
                .filter(move |a| a.ip.is_ipv6() && is_link_local_v6(&a.ip) == ll)
        };
        ips.extend(v6(false).map(|a| a.ip));
        if link_local {
            for a in v6(true) {
                scope = a.index;
                ips.push(a.ip);
            }
        }
    }
    if ips.is_empty() {
        let what = match version {
            SrtIpVersion::V4 => "IPv4 address",
            SrtIpVersion::V6 if link_local => "IPv6 address",
            SrtIpVersion::V6 => "global IPv6 address (set `link_local` for fe80::)",
            SrtIpVersion::Both => "IP address",
        };
        let msg = if of_name.is_empty() {
            format!("network interface `{name}` not found or has no {what}")
        } else {
            format!("network interface `{name}` has no {what}")
        };
        return Err(std::io::Error::new(std::io::ErrorKind::NotFound, msg));
    }
    Ok(InterfaceAddrs { ips, scope })
}

/// An SRT listener; hands out incoming callers one by one. It listens on one address, or on
/// several (every address of an interface) at the same port, all feeding one queue.
#[derive(Debug)]
pub struct SrtServer {
    // Kept for their lifetime: dropping one closes its listening socket.
    _listeners: Vec<rt::Listener>,
    incoming: Vec<mpsc::Receiver<Incoming>>,
    /// Where the next poll of `incoming` starts, so no address starves the others.
    start: usize,
    locals: Vec<SocketAddr>,
    /// Options of the listener; accepted connections take their `statsout` from it.
    opts: SrtOptions,
    /// A bonded listener: its mode and which bound address belongs to which path.
    bond: Option<BondInfo>,
}

/// The limits and hooks of a listener.
struct Hooks {
    max_peers: Option<usize>,
    hook: Option<HandshakeHook>,
    dropped: Option<DroppedHook>,
}

impl SrtServer {
    /// Binds a listener on `port` (and `opts.local_ip`, default all IPv4 addresses; port 0
    /// picks a free port, see [`SrtServer::local_addr`]). With `opts.listen_ips` there is one
    /// listener per address, all on the same port. At most `max_peers` accepted
    /// connections may be alive at once (over all addresses together); libsrt refuses
    /// further callers with "overload".
    pub async fn bind(
        port: u16,
        opts: &SrtOptions,
        max_peers: Option<usize>,
    ) -> Result<Self, SrtError> {
        Self::bind_with_hook(port, opts, max_peers, None).await
    }

    /// Like [`SrtServer::bind`], with a [`HandshakeHook`] that decides about every caller
    /// during the handshake, before any data moves: it sees the caller's address and stream
    /// id, may refuse it with a reject code and may set a passphrase for this caller alone
    /// (the listener's `opts` then carry none).
    pub async fn bind_with_hook(
        port: u16,
        opts: &SrtOptions,
        max_peers: Option<usize>,
        hook: Option<HandshakeHook>,
    ) -> Result<Self, SrtError> {
        Self::bind_with_hooks(port, opts, max_peers, hook, None).await
    }

    /// Like [`SrtServer::bind_with_hook`], with a [`DroppedHook`] that hears of the stream id
    /// of a caller the hook let through but whose connection never reached
    /// [`SrtServer::next_request`] (a full queue, or a handshake that failed afterwards). A
    /// hook that books something per caller releases it there.
    pub async fn bind_with_hooks(
        port: u16,
        opts: &SrtOptions,
        max_peers: Option<usize>,
        hook: Option<HandshakeHook>,
        dropped: Option<DroppedHook>,
    ) -> Result<Self, SrtError> {
        opts.validate()?;
        let ips: Vec<IpAddr> = if opts.listen_ips.is_empty() {
            vec![opts.local(port, false).ip()]
        } else {
            opts.listen_ips.clone()
        };
        let hooks = Hooks {
            max_peers,
            hook,
            dropped,
        };
        Self::bind_paths(&[(ips, opts.listen_scope, port)], opts, hooks, None).await
    }

    /// A bonded listener: one listener per path (`paths[i]`: its addresses, empty for all
    /// IPv4 addresses, and its port), all accepting the links of `mode` groups. Every link of
    /// a caller's group may arrive on any path; the group is handed out once, as one
    /// [`SrtConnection`] whose [`SrtConnection::paths`] tells the state of each path. A plain
    /// (not bonded) caller is let in too, on the path it called. `max_peers` counts groups.
    pub async fn bind_bonded(
        mode: BondMode,
        paths: &[BondPath],
        opts: &SrtOptions,
        max_peers: Option<usize>,
        hook: Option<HandshakeHook>,
        dropped: Option<DroppedHook>,
    ) -> Result<Self, SrtError> {
        opts.validate()?;
        if paths.is_empty() {
            return Err(SrtError::Invalid("bonding needs at least one path".into()));
        }
        let list: Vec<(Vec<IpAddr>, u32, u16)> = paths
            .iter()
            .map(|p| {
                let ips = if p.local_ips.is_empty() {
                    vec![IpAddr::V4(Ipv4Addr::UNSPECIFIED)]
                } else {
                    p.local_ips.clone()
                };
                (ips, p.local_scope, p.port)
            })
            .collect();
        let hooks = Hooks {
            max_peers,
            hook,
            dropped,
        };
        Self::bind_paths(&list, opts, hooks, Some(mode)).await
    }

    async fn bind_paths(
        paths: &[(Vec<IpAddr>, u32, u16)],
        opts: &SrtOptions,
        hooks: Hooks,
        bond: Option<BondMode>,
    ) -> Result<Self, SrtError> {
        let siblings = rt::Siblings {
            group: bond.map(BondMode::group_type),
            ..rt::Siblings::default()
        };
        let mut listeners = Vec::new();
        let mut incoming = Vec::new();
        let mut locals = Vec::new();
        let mut path_of = Vec::new();
        for (index, (ips, scope, port)) in paths.iter().enumerate() {
            let mut port = *port;
            for ip in ips {
                let addr = match ip {
                    IpAddr::V6(v6) if is_link_local_v6(ip) => {
                        SocketAddr::V6(std::net::SocketAddrV6::new(*v6, port, 0, *scope))
                    }
                    _ => SocketAddr::new(*ip, port),
                };
                let sock = opts.socket(false)?;
                let (listener, rx) = rt::Listener::bind(
                    sock,
                    addr,
                    hooks.max_peers,
                    hooks.hook.clone(),
                    hooks.dropped.clone(),
                    siblings.clone(),
                )
                .map_err(SrtError::Io)?;
                let local = listener.local_addr().unwrap_or(addr);
                // Port 0: the first listener picks a port, the others take the same one.
                port = local.port();
                listeners.push(listener);
                incoming.push(rx);
                locals.push(local);
                path_of.push(index);
            }
        }
        let bond = bond.map(|mode| BondInfo {
            mode,
            paths: PathMap::Listener(Arc::new(
                locals
                    .iter()
                    .copied()
                    .zip(path_of.iter().copied())
                    .collect(),
            )),
        });
        Ok(Self {
            _listeners: listeners,
            incoming,
            start: 0,
            locals,
            opts: opts.clone(),
            bond,
        })
    }

    /// The bound address (the first one when there are several).
    pub fn local_addr(&self) -> SocketAddr {
        self.locals[0]
    }

    /// Every bound address.
    pub fn local_addrs(&self) -> &[SocketAddr] {
        &self.locals
    }

    /// Waits for the next caller (accepted or refused). `None` means a listener stopped.
    ///
    /// Cancel-safe.
    pub async fn next_request(&mut self) -> Option<SrtRequest> {
        let n = self.incoming.len();
        let start = self.start;
        let (i, incoming) = poll_fn(|cx| {
            for k in 0..n {
                let i = (start + k) % n;
                if let Poll::Ready(v) = self.incoming[i].poll_recv(cx) {
                    return Poll::Ready((i, v));
                }
            }
            Poll::Pending
        })
        .await;
        self.start = (i + 1) % n;
        let incoming = incoming?;
        Some(SrtRequest {
            inner: match incoming {
                Incoming::Connected {
                    conn,
                    peer,
                    stream_id,
                } => Request::Connected(Box::new(
                    SrtConnection::new(conn, peer, stream_id)
                        .with_stats_out(self.opts.stats_out())
                        .with_bond(self.bond.clone()),
                )),
                Incoming::Failed {
                    peer,
                    stream_id,
                    reason,
                } => Request::Failed {
                    peer,
                    stream_id,
                    kind: RejectKind::from_code(reason),
                },
            },
        })
    }

    /// Stops the listener.
    pub async fn close(self) {
        drop(self);
    }
}

/// A caller reported by an [`SrtServer`]: either connected (waiting for [`accept`]) or
/// already refused.
///
/// [`accept`]: SrtRequest::accept
#[derive(Debug)]
pub struct SrtRequest {
    inner: Request,
}

#[derive(Debug)]
enum Request {
    Connected(Box<SrtConnection>),
    Failed {
        peer: Option<SocketAddr>,
        stream_id: Option<String>,
        kind: RejectKind,
    },
}

impl SrtRequest {
    /// Address of the caller (unspecified when libsrt did not report it).
    pub fn peer(&self) -> SocketAddr {
        let peer = match &self.inner {
            Request::Connected(c) => c.peer,
            Request::Failed { peer, .. } => *peer,
        };
        peer.unwrap_or(SocketAddr::new(IpAddr::V4(Ipv4Addr::UNSPECIFIED), 0))
    }

    /// Stream id sent by the caller.
    pub fn stream_id(&self) -> Option<String> {
        match &self.inner {
            Request::Connected(c) => c.stream_id.clone(),
            Request::Failed { stream_id, .. } => stream_id.clone(),
        }
    }

    /// `Err` with the reason when the caller was already refused.
    pub fn check(&self) -> Result<(), RejectKind> {
        match &self.inner {
            Request::Connected(_) => Ok(()),
            Request::Failed { kind, .. } => Err(kind.clone()),
        }
    }

    /// Takes the connection, or returns [`SrtError::Rejected`] for a refused caller.
    pub async fn accept(self) -> Result<SrtConnection, SrtError> {
        match self.inner {
            Request::Connected(c) => Ok(*c),
            Request::Failed { kind, .. } => Err(SrtError::Rejected(kind)),
        }
    }

    /// Refuses the caller. A connected caller is disconnected (the handshake is already
    /// over, so it sees a closed connection rather than a reject code); for a caller that
    /// was refused already this does nothing.
    pub async fn reject(self, _kind: RejectKind) {
        drop(self);
    }
}

/// Statistics of one SRT connection, cumulative since it was established.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct SrtLinkStats {
    /// Smoothed round-trip time.
    pub rtt: Option<Duration>,
    /// Estimated link bandwidth in kbit/s.
    pub bandwidth_kbps: u64,
    /// Current receive rate in kbit/s.
    pub rx_rate_kbps: u64,
    /// Current send rate in kbit/s.
    pub tx_rate_kbps: u64,
    /// Data packets received, retransmissions included.
    pub rx_packets: u64,
    /// Data packets detected as lost (each later recovered or dropped).
    pub rx_lost: u64,
    /// Loss reports (NAK packets) sent to the sender; each covers one or more lost packets.
    pub rx_loss_reports: u64,
    /// Retransmitted data packets received.
    pub rx_retransmitted: u64,
    /// Packets dropped because they arrived too late or never (unrecovered loss).
    pub rx_dropped: u64,
    /// Packets that could not be decrypted.
    pub rx_decrypt_errors: u64,
    /// Bytes received (as libsrt counts them: payload plus SRT/UDP headers).
    pub rx_bytes: u64,
    /// Data packets sent, retransmissions included.
    pub tx_packets: u64,
    /// Packets reported lost by the peer.
    pub tx_lost: u64,
    /// Loss reports (NAK packets) received from the peer.
    pub tx_loss_reports: u64,
    /// Data packets retransmitted.
    pub tx_retransmitted: u64,
    /// Packets dropped by the sender because they were too late.
    pub tx_dropped: u64,
    /// Bytes sent (as libsrt counts them: payload plus SRT/UDP headers).
    pub tx_bytes: u64,
    /// Control packets added by the packet filter on the sending side (FEC packets).
    pub tx_filter_extra: u64,
    /// Control packets received by the packet filter (FEC packets).
    pub rx_filter_extra: u64,
    /// Lost packets the packet filter rebuilt (FEC recoveries).
    pub rx_filter_recovered: u64,
    /// Lost packets the packet filter could not rebuild.
    pub rx_filter_lost: u64,
}

impl SrtLinkStats {
    /// The statistics as a JSON object (the `statsout` log line).
    #[must_use]
    pub fn to_json(&self) -> serde_json::Value {
        serde_json::json!({
            "rtt_ms": self.rtt.map(|d| d.as_secs_f64() * 1000.0),
            "bandwidth_kbps": self.bandwidth_kbps,
            "rx_rate_kbps": self.rx_rate_kbps,
            "tx_rate_kbps": self.tx_rate_kbps,
            "rx_packets": self.rx_packets,
            "rx_lost": self.rx_lost,
            "rx_loss_reports": self.rx_loss_reports,
            "rx_retransmitted": self.rx_retransmitted,
            "rx_dropped": self.rx_dropped,
            "rx_decrypt_errors": self.rx_decrypt_errors,
            "rx_bytes": self.rx_bytes,
            "tx_packets": self.tx_packets,
            "tx_lost": self.tx_lost,
            "tx_loss_reports": self.tx_loss_reports,
            "tx_retransmitted": self.tx_retransmitted,
            "tx_dropped": self.tx_dropped,
            "tx_bytes": self.tx_bytes,
            "tx_filter_extra": self.tx_filter_extra,
            "rx_filter_extra": self.rx_filter_extra,
            "rx_filter_recovered": self.rx_filter_recovered,
            "rx_filter_lost": self.rx_filter_lost,
        })
    }
}

impl From<&ffi::SRT_TRACEBSTATS> for SrtLinkStats {
    fn from(s: &ffi::SRT_TRACEBSTATS) -> Self {
        let n = |v: i64| u64::try_from(v).unwrap_or(0);
        let i = |v: i32| u64::try_from(v).unwrap_or(0);
        #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
        let kbps = |mbps: f64| {
            if mbps.is_finite() && mbps > 0.0 {
                (mbps * 1000.0) as u64
            } else {
                0
            }
        };
        #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
        let rtt = (s.msRTT.is_finite() && s.msRTT > 0.0)
            .then(|| Duration::from_micros((s.msRTT * 1000.0) as u64));
        Self {
            rtt,
            bandwidth_kbps: kbps(s.mbpsBandwidth),
            rx_rate_kbps: kbps(s.mbpsRecvRate),
            tx_rate_kbps: kbps(s.mbpsSendRate),
            rx_packets: n(s.pktRecvTotal),
            rx_lost: i(s.pktRcvLossTotal),
            rx_loss_reports: i(s.pktSentNAKTotal),
            // The "local" counters are cumulative as long as statistics are never cleared.
            rx_retransmitted: i(s.pktRcvRetrans),
            rx_dropped: i(s.pktRcvDropTotal),
            rx_decrypt_errors: i(s.pktRcvUndecryptTotal),
            rx_bytes: s.byteRecvTotal,
            tx_packets: n(s.pktSentTotal),
            tx_lost: i(s.pktSndLossTotal),
            tx_loss_reports: i(s.pktRecvNAKTotal),
            tx_retransmitted: i(s.pktRetransTotal),
            tx_dropped: i(s.pktSndDropTotal),
            tx_bytes: s.byteSentTotal,
            tx_filter_extra: i(s.pktSndFilterExtraTotal),
            rx_filter_extra: i(s.pktRcvFilterExtraTotal),
            rx_filter_recovered: i(s.pktRcvFilterSupplyTotal),
            rx_filter_lost: i(s.pktRcvFilterLossTotal),
        }
    }
}

/// Outcome of [`SrtConnection::send`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Sent {
    /// The message is in libsrt's send buffer.
    Queued,
    /// The send buffer was full (the peer does not keep up); the message was dropped.
    Dropped,
}

/// An established SRT connection (either side).
#[derive(Debug)]
pub struct SrtConnection {
    conn: rt::Conn,
    buf: BytesMut,
    /// Last statistics libsrt reported (libsrt has none once a broken socket is gone).
    last_stats: std::sync::Mutex<Option<SrtLinkStats>>,
    /// Set while reading out the latency buffer of a connection the peer closed.
    drain: Option<(tokio::time::Instant, Pin<Box<tokio::time::Sleep>>)>,
    peer: Option<SocketAddr>,
    stream_id: Option<String>,
    stats_out: Option<StatsOut>,
    /// Set for a bonded connection (a socket group, or a plain caller of a bonded listener).
    bond: Option<BondInfo>,
}

/// Periodic statistics log of one connection (`statsout`).
#[derive(Debug)]
struct StatsOut {
    every: Duration,
    label: String,
    next: std::sync::Mutex<std::time::Instant>,
}

impl SrtConnection {
    fn new(conn: rt::Conn, peer: Option<SocketAddr>, stream_id: Option<String>) -> Self {
        Self {
            conn,
            buf: BytesMut::new(),
            last_stats: std::sync::Mutex::new(None),
            drain: None,
            peer,
            stream_id,
            stats_out: None,
            bond: None,
        }
    }

    fn with_bond(mut self, bond: Option<BondInfo>) -> Self {
        self.bond = bond;
        self
    }

    /// The bonding mode of the connection, `None` when it is not bonded.
    pub fn bonding(&self) -> Option<BondMode> {
        self.bond.as_ref().map(|b| b.mode)
    }

    /// The state and statistics of every link of a bonded connection (empty when it is not
    /// bonded). Paths without a link (not connected, or lost and not back yet) are missing.
    pub fn paths(&self) -> Vec<SrtPathStats> {
        let Some(bond) = &self.bond else {
            return Vec::new();
        };
        let sock = self.conn.sock();
        if !sock.is_group() {
            // A plain caller of a bonded listener: one path.
            let local = sock.local_addr();
            return vec![SrtPathStats {
                path: local.and_then(|l| bond.paths.index_of(None, l)),
                peer: self.peer,
                local,
                state: if self.is_broken() {
                    PathState::Broken
                } else {
                    PathState::Active
                },
                weight: 0,
                link: self.stats().unwrap_or_default(),
            }];
        }
        sock.members()
            .into_iter()
            .map(|m| {
                let local = m.local_addr();
                let token = usize::try_from(m.token).ok();
                let any = SocketAddr::new(IpAddr::V4(Ipv4Addr::UNSPECIFIED), 0);
                SrtPathStats {
                    path: bond.paths.index_of(token, local.unwrap_or(any)),
                    peer: m.peer,
                    local,
                    state: PathState::from_member(m.memberstate, m.sockstate),
                    weight: m.weight,
                    link: m
                        .stats()
                        .map(|s| SrtLinkStats::from(&s))
                        .unwrap_or_default(),
                }
            })
            .collect()
    }

    fn with_stats_out(mut self, stats_out: Option<StatsOut>) -> Self {
        self.stats_out = stats_out;
        self
    }

    /// Writes the `statsout` line when it is due.
    fn log_stats(&self, stats: &SrtLinkStats) {
        let Some(out) = &self.stats_out else { return };
        let now = std::time::Instant::now();
        {
            let mut next = out
                .next
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if now < *next {
                return;
            }
            *next = now + out.every;
        }
        let mut line = stats.to_json();
        line["id"] = out.label.clone().into();
        line["peer"] = self.peer().to_string().into();
        if let Some(sid) = &self.stream_id {
            line["streamid"] = sid.clone().into();
        }
        tracing::info!(target: "gammity::srt::stats", "{line}");
    }

    /// Address of the peer (unspecified when unknown).
    pub fn peer(&self) -> SocketAddr {
        self.peer
            .unwrap_or(SocketAddr::new(IpAddr::V4(Ipv4Addr::UNSPECIFIED), 0))
    }

    /// Stream id of the connection (sent by the caller).
    pub fn stream_id(&self) -> Option<String> {
        self.stream_id.clone()
    }

    /// Current statistics (one libsrt call; cheap enough for once a second). After the
    /// connection broke this returns the last statistics seen.
    pub fn stats(&self) -> Option<SrtLinkStats> {
        let mut last = self
            .last_stats
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(now) = self.conn.sock().stats() {
            let now = SrtLinkStats::from(&now);
            self.log_stats(&now);
            *last = Some(now);
        }
        *last
    }

    /// Same as [`SrtConnection::stats`]; kept for senders written against the old API.
    pub fn poll_stats(&mut self) -> Option<SrtLinkStats> {
        self.stats()
    }

    /// The AES key length in bytes that this connection runs with (16, 24 or 32), `None`
    /// when it is not encrypted or libsrt does not say.
    pub fn key_len(&self) -> Option<u8> {
        let len = self.conn.sock().get_int(ffi::SRTO_PBKEYLEN)?;
        u8::try_from(len).ok().filter(|l| *l > 0)
    }

    /// Whether the connection is broken (peer gone, idle timeout).
    pub fn is_broken(&self) -> bool {
        self.conn.is_broken()
    }

    /// Resolves when the connection breaks (for senders, which do not call `recv`).
    pub async fn closed(&self) {
        self.conn.closed().await;
    }

    /// Receives the next payload, in order and after the latency buffer. `None` means the
    /// connection is closed (peer shut down, idle timeout or a broken session).
    ///
    /// Cancel-safe: a message is only taken from libsrt when it is returned. Messages are
    /// zero-copy slices of a 64 KiB receive slab.
    pub async fn recv(&mut self) -> Option<Bytes> {
        poll_fn(|cx| self.poll_recv(cx, 1)).await
    }

    /// Like [`SrtConnection::recv`], but takes every message that is ready (at most
    /// [`MAX_BATCH_MESSAGES`]) and returns them back to back as one buffer. Waits only when
    /// none is ready. Live-mode messages are a byte stream of TS packets, so the
    /// concatenation is what a reader would have seen message by message. Cancel-safe.
    pub async fn recv_batch(&mut self) -> Option<Bytes> {
        poll_fn(|cx| self.poll_recv(cx, MAX_BATCH_MESSAGES)).await
    }

    fn poll_recv(&mut self, cx: &mut Context<'_>, max_messages: usize) -> Poll<Option<Bytes>> {
        // Room for the whole batch up front, so the messages stay contiguous in one slab.
        let room = RECV_ROOM * max_messages.max(1);
        if self.buf.capacity() - self.buf.len() < room {
            self.buf.reserve(RECV_SLAB.max(room));
        }
        // Register before trying, so that a wake-up between the try and the wait is not lost.
        self.conn.register_reader(cx.waker());
        loop {
            match self.conn.sock().recv_into(&mut self.buf) {
                Ok(0) => return Poll::Pending,
                Ok(mut total) => {
                    // More messages that are ready now; a failure here (nothing left, or the
                    // connection broke) ends the batch and shows up on the next call.
                    for _ in 1..max_messages {
                        if self.buf.capacity() - self.buf.len() < RECV_ROOM {
                            break;
                        }
                        match self.conn.sock().recv_into(&mut self.buf) {
                            Ok(n) if n > 0 => total += n,
                            _ => break,
                        }
                    }
                    return Poll::Ready(Some(self.buf.split_to(total).freeze()));
                }
                Err(e) if e.code == ffi::SRT_EASYNCRCV && !self.conn.is_broken() => {
                    return Poll::Pending;
                }
                Err(_) => {}
            }
            // Closed by the peer (or broken): packets still waiting in the latency buffer
            // become readable when their delivery time comes, but no event announces that.
            let pending = self.conn.sock().get_int(ffi::SRTO_RCVDATA).unwrap_or(0);
            if pending <= 0 {
                return Poll::Ready(None);
            }
            let now = tokio::time::Instant::now();
            let (until, sleep) = self.drain.get_or_insert_with(|| {
                (now + DRAIN_LIMIT, Box::pin(tokio::time::sleep(DRAIN_POLL)))
            });
            if now >= *until {
                return Poll::Ready(None);
            }
            if sleep.as_mut().poll(cx).is_pending() {
                return Poll::Pending;
            }
            sleep.as_mut().reset(now + DRAIN_POLL);
        }
    }

    /// Sends one payload of at most [`MAX_PAYLOAD`] bytes. Never waits: when libsrt's send
    /// buffer is full the message is dropped and [`Sent::Dropped`] returned.
    pub fn send(&self, data: &[u8]) -> Result<Sent, SrtError> {
        if data.len() > MAX_PAYLOAD {
            return Err(SrtError::Invalid(format!(
                "payload of {} bytes exceeds {MAX_PAYLOAD}",
                data.len()
            )));
        }
        match self.conn.sock().send(data) {
            Ok(()) => Ok(Sent::Queued),
            Err(e) if e.code == ffi::SRT_EASYNCSND => Ok(Sent::Dropped),
            Err(e) if e.code == ffi::SRT_ELARGEMSG => Err(SrtError::Invalid(e.message)),
            Err(_) => Err(SrtError::Closed),
        }
    }

    /// Shuts the connection down (libsrt tells the peer).
    pub async fn close(self) {
        drop(self);
    }
}

/// Mode and address of an SRT endpoint as configured.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SrtEndpoint {
    /// Connect to `host:port`.
    Caller {
        /// Remote host name or address.
        host: String,
        /// Remote port.
        port: u16,
    },
    /// Listen on `port` (bind address in [`SrtOptions::local_ip`]).
    Listener {
        /// Local port.
        port: u16,
    },
}

impl SrtEndpoint {
    /// Endpoint from the config fields `mode`, `host` and `port`.
    pub fn new(mode: SrtMode, host: Option<&str>, port: u16) -> Result<Self, SrtError> {
        if port == 0 {
            return Err(SrtError::Invalid("port must not be 0".into()));
        }
        match mode {
            SrtMode::Caller => {
                let host = host
                    .filter(|h| !h.is_empty())
                    .ok_or_else(|| SrtError::Invalid("caller mode needs a host".into()))?;
                Ok(Self::Caller {
                    host: host
                        .trim_start_matches('[')
                        .trim_end_matches(']')
                        .to_owned(),
                    port,
                })
            }
            SrtMode::Listener => Ok(Self::Listener { port }),
        }
    }

    /// `host:port` of a caller, with brackets around IPv6 addresses.
    pub fn remote(&self) -> Option<String> {
        match self {
            Self::Caller { host, port } if host.contains(':') => Some(format!("[{host}]:{port}")),
            Self::Caller { host, port } => Some(format!("{host}:{port}")),
            Self::Listener { .. } => None,
        }
    }
}

mod bond;

use bond::{BondInfo, PathMap};
pub use bond::{BondMode, BondPath, PathState, SrtPathStats, connect_bonded, links_by_path};

#[cfg(test)]
mod tests;
