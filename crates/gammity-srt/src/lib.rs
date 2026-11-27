//! SRT transport layer of gammity (AD-4), shared by the SRT input and the SRT output.
//!
//! The protocol itself is [`srt_tokio`] (pure Rust, no C dependency). This crate hides it
//! behind a small API so that the input and output drivers do not depend on its types, and
//! so that a libsrt backend could be slotted in behind a cargo feature without touching them.
//!
//! - [`SrtOptions`]: latency, passphrase, key length, stream id, timeouts, local address.
//! - [`connect`]: caller mode, returns an [`SrtConnection`].
//! - [`SrtServer`]: listener mode; [`SrtServer::next_request`] yields an [`SrtRequest`] that
//!   the driver accepts or rejects (the SRT input accepts one sender at a time).
//! - [`SrtConnection`]: receive and send payloads; [`SrtConnection::stats`] gives the latest
//!   [`SrtLinkStats`] (RTT, loss, retransmissions).
//!
//! # Known gaps of srt-tokio 0.4 and how this layer covers them
//!
//! - The listener handshake panics (inside a srt-tokio task) when the encryption settings of
//!   both sides do not match: key length mismatch or a caller with a passphrase on a listener
//!   without one. [`SrtRequest::accept`] checks those cases first and rejects the caller with a
//!   proper SRT reject code instead. Like libsrt, the listener adopts the key length of the
//!   caller (`pbkeylen` only matters on the side that initiates).
//! - The listener learns the key length only from the handshake field that libsrt fills when
//!   the caller sets `pbkeylen` explicitly. An encrypted libsrt caller without `pbkeylen`
//!   (ffmpeg and srt-live-transmit default) cannot connect to an encrypted listener: it is
//!   rejected with [`RejectKind::NoKeyLength`]. Callers must set `pbkeylen`.
//! - A failed handshake on the listener (wrong passphrase) is only visible as a dropped
//!   request; [`SrtRequest::accept`] reports it as [`SrtError::Rejected`] with
//!   [`RejectKind::BadPassphrase`] when both sides use encryption.
//! - The caller advertised its payload size (1316) as MSS in the handshake, so a libsrt
//!   listener refused to send to it ("message length can't fit into a single data packet").
//!   [`SrtOptions`] always advertises an MSS of 1500 bytes.
//! - The statistics of srt-tokio 0.4 do not include the RTT and do not count lost packets;
//!   see [`SrtLinkStats`] for what is available.
//! - Only live mode, no packet filter (FEC) and no bonding; the config schema has no such
//!   options.
//!
//! See `docs/decisions/srt.md` for the interop measurements against libsrt.

use std::fmt;
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::pin::Pin;
use std::time::{Duration, Instant};

use bytes::Bytes;
use futures_util::{SinkExt, Stream, StreamExt};
use gammity_config::model::{SrtInput, SrtMode, SrtOutput};
use gammity_config::secret::Secret;
use srt_protocol::packet::{CoreRejectReason, RejectReason, ServerRejectReason};
use srt_protocol::settings::KeySettings;
use srt_tokio::options::{
    ByteCount, KeySize, ListenerOptions, PacketSize, Passphrase, SocketOptions, Validation,
};
use srt_tokio::{ConnectionRequest, SocketStatistics, SrtIncoming, SrtListener, SrtSocket};

/// Largest payload of one SRT data packet in live mode (7 TS packets).
pub const MAX_PAYLOAD: usize = 1316;

/// Segment size advertised in the handshake (Ethernet MTU), as libsrt does.
const HANDSHAKE_MSS: u64 = 1500;

/// Default UDP socket buffer, large enough for high-bitrate streams (the kernel may cap it
/// at `net.core.rmem_max` / `wmem_max`).
const UDP_BUFFER: u64 = 4 * 1024 * 1024;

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
    Io(#[from] std::io::Error),
    /// The connection or listener is closed.
    #[error("SRT connection closed")]
    Closed,
}

/// Why a handshake was rejected.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RejectKind {
    /// The passphrases differ.
    BadPassphrase,
    /// One side uses encryption and the other does not.
    EncryptionMismatch,
    /// The listener has a passphrase but the caller announced no key length: the caller is
    /// unencrypted, or it is encrypted without an explicit `pbkeylen`, which srt-tokio 0.4
    /// cannot handle on the listener side.
    NoKeyLength,
    /// The listener already serves a peer.
    Busy,
    /// Any other reason, as reported by the protocol stack.
    Other(String),
}

impl fmt::Display for RejectKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::BadPassphrase => f.write_str("wrong passphrase"),
            Self::EncryptionMismatch => {
                f.write_str("encryption mismatch (passphrase set on one side only)")
            }
            Self::NoKeyLength => f.write_str(
                "caller announced no key length (unencrypted, or pbkeylen not set on the caller)",
            ),
            Self::Busy => f.write_str("listener busy"),
            Self::Other(s) => f.write_str(s),
        }
    }
}

impl RejectKind {
    /// Classifies the text of a srt-tokio reject (its `Display` of the reject reason).
    fn from_message(msg: &str) -> Self {
        let lower = msg.to_ascii_lowercase();
        if lower.contains("password") || lower.contains("secret") || lower.contains("passphrase") {
            Self::BadPassphrase
        } else if lower.contains("unsecure") || lower.contains("encryption") {
            Self::EncryptionMismatch
        } else if ["overload", "heavily loaded", "busy", "backlog"]
            .iter()
            .any(|w| lower.contains(w))
        {
            Self::Busy
        } else {
            Self::Other(msg.to_owned())
        }
    }

    fn reject_reason(&self) -> RejectReason {
        match self {
            Self::BadPassphrase => RejectReason::Core(CoreRejectReason::BadSecret),
            Self::EncryptionMismatch | Self::NoKeyLength => {
                RejectReason::Core(CoreRejectReason::Unsecure)
            }
            Self::Busy => RejectReason::Server(ServerRejectReason::Overload),
            Self::Other(_) => RejectReason::Server(ServerRejectReason::Forbidden),
        }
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
    /// AES key length in bytes (16, 24 or 32) used when this side initiates (caller).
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
        }
    }
}

/// The fields that the SRT input and output share in the config.
struct CommonConfig<'a> {
    latency_ms: u32,
    passphrase: Option<&'a Secret>,
    pbkeylen: Option<u8>,
    streamid: Option<&'a String>,
    connect_timeout_s: u32,
}

impl SrtOptions {
    /// Options of an SRT input. Resolves the passphrase (environment references are read now);
    /// `local_ip` is left unset, the driver resolves `interface`/`host` itself.
    pub fn from_input(input: &SrtInput) -> Result<Self, SrtError> {
        Self::from_common(&CommonConfig {
            latency_ms: input.latency_ms,
            passphrase: input.passphrase.as_ref(),
            pbkeylen: input.pbkeylen,
            streamid: input.streamid.as_ref(),
            connect_timeout_s: input.connect_timeout_s,
        })
    }

    /// Options of an SRT output; see [`SrtOptions::from_input`].
    pub fn from_output(output: &SrtOutput) -> Result<Self, SrtError> {
        Self::from_common(&CommonConfig {
            latency_ms: output.latency_ms,
            passphrase: output.passphrase.as_ref(),
            pbkeylen: output.pbkeylen,
            streamid: output.streamid.as_ref(),
            connect_timeout_s: output.connect_timeout_s,
        })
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
            ..Self::default()
        };
        opts.validate()?;
        Ok(opts)
    }

    /// Checks the options for values srt-tokio would reject or panic on.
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
        Ok(())
    }

    fn key_size(&self) -> KeySize {
        match self.pbkeylen {
            24 => KeySize::AES192,
            32 => KeySize::AES256,
            _ => KeySize::AES128,
        }
    }

    fn local(&self, port: u16) -> SocketAddr {
        SocketAddr::new(
            self.local_ip.unwrap_or(IpAddr::V4(Ipv4Addr::UNSPECIFIED)),
            port,
        )
    }

    /// Writes the options into srt-tokio socket options.
    fn apply(&self, o: &mut SocketOptions, local: SocketAddr) -> Result<(), SrtError> {
        o.connect.local = local;
        o.connect.timeout = self.connect_timeout;
        o.connect.udp_recv_buffer_size = ByteCount(UDP_BUFFER);
        o.connect.udp_send_buffer_size = ByteCount(UDP_BUFFER);
        o.session.peer_idle_timeout = self.peer_idle_timeout;
        // srt-tokio 0.4 puts `max_payload_size` (default 1316) into the MSS field of the
        // handshake, where libsrt expects the segment size (1500). A libsrt peer then limits
        // its payload to 1272 bytes and refuses to send the usual 1316/1456-byte messages, so
        // nothing arrives from it. We never send more than `MAX_PAYLOAD` bytes per message
        // (see `send`), so the larger split size does not affect our own packets.
        o.sender.max_payload_size = PacketSize(HANDSHAKE_MSS);
        o.receiver.latency = self.latency;
        o.sender.peer_latency = self.latency;
        if let Some(pass) = &self.passphrase {
            o.encryption.key_size = self.key_size();
            o.encryption.passphrase = Some(
                Passphrase::try_from(pass.0.clone())
                    .map_err(|e| SrtError::Invalid(e.to_string()))?,
            );
        }
        Ok(())
    }
}

/// Connects as caller to `remote` (`host:port`, the host may be a name).
pub async fn connect(remote: &str, opts: &SrtOptions) -> Result<SrtConnection, SrtError> {
    opts.validate()?;
    let mut socket_opts = SocketOptions::default();
    opts.apply(&mut socket_opts, opts.local(0))?;
    let builder = SrtSocket::builder().set(|o| *o = socket_opts);
    // srt-tokio enforces the connect timeout itself; the outer timeout is a safety net
    // (name resolution, a stuck task).
    let attempt = builder.call(remote, opts.streamid.as_deref());
    let socket =
        match tokio::time::timeout(opts.connect_timeout + Duration::from_secs(1), attempt).await {
            Err(_) => return Err(SrtError::Timeout),
            Ok(Err(e)) => return Err(map_connect_error(e)),
            Ok(Ok(s)) => s,
        };
    Ok(SrtConnection::new(socket))
}

fn map_connect_error(e: std::io::Error) -> SrtError {
    match e.kind() {
        std::io::ErrorKind::TimedOut => SrtError::Timeout,
        std::io::ErrorKind::ConnectionRefused => {
            SrtError::Rejected(RejectKind::from_message(&e.to_string()))
        }
        _ => SrtError::Io(e),
    }
}

/// An SRT listener; hands out incoming connection requests one by one.
///
/// Connections accepted from it share its UDP socket: they stop working when the server is
/// dropped, so keep it alive for as long as an accepted connection is in use.
pub struct SrtServer {
    // Kept for its lifetime: dropping it stops the listener task.
    listener: SrtListener,
    incoming: SrtIncoming,
    opts: SrtOptions,
    local: SocketAddr,
}

impl fmt::Debug for SrtServer {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SrtServer")
            .field("local", &self.local)
            .finish_non_exhaustive()
    }
}

impl SrtServer {
    /// Binds a listener on `port` (and `opts.local_ip`, default all IPv4 addresses).
    pub async fn bind(port: u16, opts: &SrtOptions) -> Result<Self, SrtError> {
        opts.validate()?;
        let local = opts.local(port);
        let mut socket_opts = SocketOptions::default();
        opts.apply(&mut socket_opts, local)?;
        let options = ListenerOptions {
            socket: socket_opts,
        }
        .try_validate()
        .map_err(|e| SrtError::Invalid(e.to_string()))?;
        let (listener, incoming) = SrtListener::bind(options).await?;
        Ok(Self {
            listener,
            incoming,
            opts: opts.clone(),
            local,
        })
    }

    /// The bound address (as configured; the port is the configured port).
    pub fn local_addr(&self) -> SocketAddr {
        self.local
    }

    /// Waits for the next caller. `None` means the listener task ended (it is broken and
    /// must be bound again).
    pub async fn next_request(&mut self) -> Option<SrtRequest> {
        let request = self.incoming.incoming().next().await?;
        Some(SrtRequest {
            inner: request,
            opts: self.opts.clone(),
        })
    }

    /// Stops the listener.
    pub async fn close(mut self) {
        self.listener.close().await;
    }
}

/// A caller waiting for acceptance by an [`SrtServer`].
pub struct SrtRequest {
    inner: ConnectionRequest,
    opts: SrtOptions,
}

impl fmt::Debug for SrtRequest {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SrtRequest")
            .field("peer", &self.peer())
            .field("stream_id", &self.stream_id())
            .finish_non_exhaustive()
    }
}

impl SrtRequest {
    /// Address of the caller.
    pub fn peer(&self) -> SocketAddr {
        self.inner.remote()
    }

    /// Stream id sent by the caller.
    pub fn stream_id(&self) -> Option<String> {
        self.inner.stream_id().map(ToString::to_string)
    }

    /// Whether the encryption settings of the caller fit ours (checked before accepting:
    /// srt-tokio would panic on a mismatch).
    pub fn check(&self) -> Result<(), RejectKind> {
        let encrypted = self.inner.key_size() != KeySize::Unspecified;
        match (self.opts.passphrase.is_some(), encrypted) {
            (true, true) | (false, false) => Ok(()),
            (true, false) => Err(RejectKind::NoKeyLength),
            (false, true) => Err(RejectKind::EncryptionMismatch),
        }
    }

    /// Accepts the caller. Rejects it instead (and returns [`SrtError::Rejected`]) when the
    /// encryption settings do not fit or the handshake fails on the passphrase.
    pub async fn accept(self) -> Result<SrtConnection, SrtError> {
        if let Err(kind) = self.check() {
            self.reject(kind.clone()).await;
            return Err(SrtError::Rejected(kind));
        }
        let encrypted = self.opts.passphrase.is_some();
        // Like libsrt, the listener adopts the key length of the caller.
        let key_settings = match &self.opts.passphrase {
            Some(pass) => Some(KeySettings {
                key_size: self.inner.key_size(),
                passphrase: Passphrase::try_from(pass.0.clone())
                    .map_err(|e| SrtError::Invalid(e.to_string()))?,
            }),
            None => None,
        };
        let timeout = self.opts.connect_timeout;
        match tokio::time::timeout(timeout, self.inner.accept(key_settings)).await {
            Err(_) => Err(SrtError::Timeout),
            Ok(Ok(socket)) => Ok(SrtConnection::new(socket)),
            // The listener drops a request whose keying material cannot be unwrapped, which
            // with matching key lengths means the passphrase differs.
            Ok(Err(_)) if encrypted => Err(SrtError::Rejected(RejectKind::BadPassphrase)),
            Ok(Err(e)) => Err(SrtError::Io(e)),
        }
    }

    /// Rejects the caller with the SRT reject code for `kind`.
    pub async fn reject(self, kind: RejectKind) {
        // An error only means the listener is gone, which the next `next_request` reports.
        let _ = self.inner.reject(kind.reject_reason()).await;
    }
}

/// Statistics of one SRT connection, cumulative since it was established.
///
/// srt-tokio 0.4 does not publish the RTT (always `None` with it) and does not count lost
/// packets; `rx_loss_reports` (NAK packets sent to the sender) is the loss indicator it has.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct SrtLinkStats {
    /// Smoothed round-trip time, when the protocol stack measures it.
    pub rtt: Option<Duration>,
    /// Data packets received, retransmissions included.
    pub rx_packets: u64,
    /// Data packets detected as lost (0 with srt-tokio 0.4, which does not count them).
    pub rx_lost: u64,
    /// Loss reports (NAK packets) sent to the sender; each covers one or more lost packets.
    pub rx_loss_reports: u64,
    /// Retransmitted data packets received.
    pub rx_retransmitted: u64,
    /// Packets dropped because they arrived too late or never (unrecovered loss).
    pub rx_dropped: u64,
    /// Packets that could not be decrypted.
    pub rx_decrypt_errors: u64,
    /// Payload bytes received.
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
    /// Payload bytes sent.
    pub tx_bytes: u64,
}

impl From<&SocketStatistics> for SrtLinkStats {
    fn from(s: &SocketStatistics) -> Self {
        Self {
            rtt: [s.rx_average_rtt, s.tx_average_rtt]
                .into_iter()
                .find(|rtt| !rtt.is_zero()),
            rx_packets: s.rx_data,
            rx_lost: s.rx_loss_data,
            rx_loss_reports: s.tx_nak,
            rx_retransmitted: s.rx_retransmit_data,
            rx_dropped: s.rx_dropped_data,
            rx_decrypt_errors: s.rx_decrypt_errors,
            rx_bytes: s.rx_bytes,
            tx_packets: s.tx_data,
            tx_lost: s.tx_loss_data,
            tx_loss_reports: s.rx_nak,
            tx_retransmitted: s.tx_retransmit_data,
            tx_dropped: s.tx_dropped_data,
            tx_bytes: s.tx_bytes,
        }
    }
}

type StatsStream = Pin<Box<dyn Stream<Item = SocketStatistics> + Send>>;

/// An established SRT connection (either side).
pub struct SrtConnection {
    socket: SrtSocket,
    stats_rx: Option<StatsStream>,
    latest: Option<SrtLinkStats>,
    peer: SocketAddr,
}

impl fmt::Debug for SrtConnection {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SrtConnection")
            .field("peer", &self.peer)
            .finish_non_exhaustive()
    }
}

impl SrtConnection {
    fn new(mut socket: SrtSocket) -> Self {
        let stats_rx: StatsStream = Box::pin(socket.statistics().clone());
        let peer = socket.settings().remote;
        Self {
            socket,
            stats_rx: Some(stats_rx),
            latest: None,
            peer,
        }
    }

    /// Address of the peer.
    pub fn peer(&self) -> SocketAddr {
        self.peer
    }

    /// Stream id of the connection (sent by the caller).
    pub fn stream_id(&self) -> Option<String> {
        self.socket.settings().stream_id.clone()
    }

    /// Latest statistics (updated about once per second while `recv` is polled).
    pub fn stats(&self) -> Option<SrtLinkStats> {
        self.latest
    }

    /// Receives the next payload, in order and after the latency buffer. `None` means the
    /// connection is closed (peer shut down, idle timeout or a broken session).
    ///
    /// Cancel-safe: no data is lost when the future is dropped before it completes.
    pub async fn recv(&mut self) -> Option<Bytes> {
        loop {
            tokio::select! {
                biased;
                item = self.socket.next() => {
                    return match item {
                        Some(Ok((_, data))) => Some(data),
                        Some(Err(_)) | None => None,
                    };
                }
                stats = next_stats(&mut self.stats_rx) => {
                    match stats {
                        Some(s) => self.latest = Some(SrtLinkStats::from(&s)),
                        None => self.stats_rx = None,
                    }
                }
            }
        }
    }

    /// Sends one payload of at most [`MAX_PAYLOAD`] bytes (waits while the send queue is full).
    pub async fn send(&mut self, data: Bytes) -> Result<(), SrtError> {
        if data.len() > MAX_PAYLOAD {
            return Err(SrtError::Invalid(format!(
                "payload of {} bytes exceeds {MAX_PAYLOAD}",
                data.len()
            )));
        }
        self.socket
            .send((Instant::now(), data))
            .await
            .map_err(|_| SrtError::Closed)
    }

    /// Takes a pending statistics update without waiting (for senders, which do not poll
    /// [`SrtConnection::recv`]).
    pub fn poll_stats(&mut self) -> Option<SrtLinkStats> {
        if let Some(rx) = &mut self.stats_rx {
            let waker = futures_util::task::noop_waker_ref();
            let mut cx = std::task::Context::from_waker(waker);
            while let std::task::Poll::Ready(item) = rx.as_mut().poll_next(&mut cx) {
                match item {
                    Some(s) => self.latest = Some(SrtLinkStats::from(&s)),
                    None => {
                        self.stats_rx = None;
                        break;
                    }
                }
            }
        }
        self.latest
    }

    /// Shuts the connection down (sends SRT shutdown to the peer).
    pub async fn close(mut self) {
        // Bounded so that a stopping source stays well within its 1 s stop budget.
        let _ = tokio::time::timeout(Duration::from_millis(200), self.socket.close()).await;
    }
}

async fn next_stats(rx: &mut Option<StatsStream>) -> Option<SocketStatistics> {
    match rx {
        Some(rx) => rx.next().await,
        None => std::future::pending().await,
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

#[cfg(test)]
mod tests;
