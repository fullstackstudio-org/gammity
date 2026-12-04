//! The RTSP server (RFC 2326) of RTSP play.
//!
//! - **Connections.** Every listener accepts TCP (TLS for RTSPS); the connection limits
//!   (`max_connections`, `max_connections_per_ip`, per IPv4 address or IPv6 /64) apply
//!   before anything is read. One connection carries at most one session; the session ends
//!   with the connection.
//! - **Methods.** `OPTIONS`, `DESCRIBE` (an SDP built from the parameter sets of the
//!   stream, waiting up to [`DESCRIBE_WAIT`] for them), `SETUP` (RTP interleaved in the
//!   connection, or RTP over UDP from a port pair of the pool to the client's ports),
//!   `PLAY`, `PAUSE` (stop sending), `GET_PARAMETER`/`SET_PARAMETER`/`OPTIONS` as
//!   keepalive, and `TEARDOWN`. `ANNOUNCE` and `RECORD` are refused: this server only plays.
//! - **Admission.** At the first `DESCRIBE` or `SETUP` of a path: the path must belong to a
//!   running `rtsp` output that can send its stream, and the access gate (protocol `rtsp`)
//!   must let the client in. Credentials: the query of the URL (`?token=`,
//!   `?user=&password=`), or RTSP Basic authentication, sent on to the gate as the `user` and
//!   `password` query parameters. A refusal for missing credentials answers `401` with a
//!   Basic challenge. Unknown paths and refused credentials count as failures of the client
//!   network; after [`MAX_FAILURES`] within [`FAILURE_WINDOW`] the network is refused until
//!   the window ends (it then sees `404`, like an unknown path).
//! - **Media.** At `PLAY` the output takes the client (it opens the session) and sends it
//!   frames; this task packetises them ([`super::session::Player`]). Over TCP the media
//!   shares the write buffer with the answers; a client whose buffer passes
//!   [`super::MAX_PENDING`] or that takes nothing for [`super::SLOW_STALL`] is a slow
//!   consumer. UDP goes only to the address of the connection. Sender reports go out every
//!   [`SR_INTERVAL`]. A set-up track whose codec, sampling rate, channels or place in the
//!   PMT changes (failover to a source with other audio, a renumbered PMT) ends the session
//!   with the reason `stream_stopped`, so the player describes the stream again.
//! - **Notice stream.** A session whose viewer limit has `on_limit: "notice"` can be
//!   switched by the limit: it goes on, on the same connection, as a session of the notice
//!   stream (the old one ends with `replaced_by_newer_session`), with the same SSRCs and
//!   sequence numbers and a continued RTP time line, until the notice ends (`notice_s`); then
//!   the connection ends as when a stream stops. A notice stream that does not fit the SDP
//!   ([`super::notice_feed`]) ends the session instead, as `kill_oldest` would.
//! - **Liveness.** A session without a request or an RTCP report from the client for
//!   `session_timeout_s` ends; for a playing session with interleaved media, bytes the
//!   socket takes count as well (players that send no RTCP over TCP stay alive while they
//!   read). A connection that sets nothing up within `session_timeout_s` of its accept ends,
//!   and one that is not admitted (no successful `DESCRIBE` or `SETUP`) within
//!   [`ADMISSION_TIMEOUT`] (at most `session_timeout_s`) or [`MAX_UNADMITTED_REQUESTS`]
//!   requests ends: keepalives do not hold a connection slot.
//! - **Bounded buffers.** Requests are parsed with the bounded reader of `gammity-rtsp`
//!   (head, body and header count limits, as for the RTSP input). Requests are only read
//!   and answered while less than [`READ_PAUSE`] waits for the socket (half of
//!   [`super::MAX_PENDING`] for a playing session with interleaved media), so a client that
//!   pipelines requests and reads nothing holds a bounded buffer and is closed as a slow
//!   reader. A request that breaks the limits gets `400`; nothing more is read and the
//!   connection ends after the answer, as it does after `TEARDOWN`.

use std::collections::HashMap;
use std::net::{IpAddr, Ipv6Addr, SocketAddr};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use bytes::{Buf, BytesMut};
use gammity_core::access::{
    AccessGate, AccessProtocol, AccessRequest, Decision, DenyKind, NoticeTarget, OnLimit,
    REASON_REPLACED, supervise,
};
use gammity_core::session::{
    REASON_CLIENT_CLOSED, REASON_SHUTDOWN, REASON_SLOW_CONSUMER, REASON_STREAM_STOPPED,
    REASON_TIMEOUT, sanitize_query,
};
use gammity_core::{Session, SessionGuard, SessionRegistry};
use gammity_rtsp::proto::{Item, Reader, ServerRequest};
use gammity_rtsp::server::{
    Lower, Reply, RequestTarget, TransportRequest, basic_credentials, parse_client_transport,
};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::{OwnedSemaphorePermit, Semaphore, mpsc, oneshot, watch};
use tokio_rustls::TlsAcceptor;
use tokio_util::sync::CancellationToken;
use tokio_util::task::TaskTracker;

use super::media::{Frame, MediaDesc};
use super::notice_feed::{self, Next, NoticeFeed};
use super::packetize::Packetizer;
use super::sdp::{self, Media};
use super::session::{Payload, Player, PortPool, Sent, TrackOut, Transport, UdpPath};
use super::{AttachError, AttachRequest, MAX_PENDING, RtspRegistry, SLOW_STALL, Target};
use crate::tracks::{TrackError, TrackSelection};

/// Longest `DESCRIBE` waits for the parameter sets of a stream that just started.
pub const DESCRIBE_WAIT: Duration = Duration::from_secs(5);
/// Interval of the RTCP sender reports.
pub const SR_INTERVAL: Duration = Duration::from_secs(5);
/// Failed requests (unknown path, refused credentials) of a client network before it is
/// refused for the rest of [`FAILURE_WINDOW`].
pub const MAX_FAILURES: u32 = 5;
/// The window of [`MAX_FAILURES`].
pub const FAILURE_WINDOW: Duration = Duration::from_secs(60);
/// Longest TLS handshake.
const TLS_TIMEOUT: Duration = Duration::from_secs(10);
/// Longest wait for the output to take a client at `PLAY`.
const ATTACH_TIMEOUT: Duration = Duration::from_secs(5);
/// Longest a connection may stay without passing the admission (a successful `DESCRIBE`
/// or `SETUP`), counted from its accept; at most `session_timeout_s`.
pub const ADMISSION_TIMEOUT: Duration = Duration::from_secs(30);
/// Most requests a connection may send before it passes the admission.
pub const MAX_UNADMITTED_REQUESTS: u32 = 32;
/// Requests are read and answered only while less than this waits for the socket (a
/// playing session with interleaved media: half of [`MAX_PENDING`]).
pub const READ_PAUSE: usize = 64 * 1024;
/// How long `stop` waits for the connections to end.
const STOP_WAIT: Duration = Duration::from_secs(1);
/// How often a connection looks at its timers.
const TICK: Duration = Duration::from_millis(500);
/// Size of the read buffer.
const READ_BUF: usize = 16 * 1024;
/// Most query parameters taken from a URL.
const MAX_QUERY_PARAMS: usize = 32;
/// Most client networks remembered for the failure backoff.
const MAX_TRACKED_NETWORKS: usize = 16 * 1024;
/// Longest user agent kept.
const MAX_USER_AGENT: usize = 256;
/// The methods this server answers.
const PUBLIC: &str =
    "OPTIONS, DESCRIBE, SETUP, PLAY, PAUSE, TEARDOWN, GET_PARAMETER, SET_PARAMETER";

/// A byte stream to a client: TCP or TLS over TCP.
trait Io: AsyncRead + AsyncWrite + Unpin + Send + 'static {}
impl<T: AsyncRead + AsyncWrite + Unpin + Send + 'static> Io for T {}

/// One listener of the server.
#[derive(Clone)]
pub struct RtspServerListener {
    /// Address to bind.
    pub bind: SocketAddr,
    /// TLS for RTSPS; `None` for plain RTSP.
    pub tls: Option<TlsAcceptor>,
}

impl std::fmt::Debug for RtspServerListener {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RtspServerListener")
            .field("bind", &self.bind)
            .field("tls", &self.tls.is_some())
            .finish()
    }
}

/// What the server runs with.
#[derive(Debug, Clone)]
pub struct RtspServerConfig {
    /// The listeners.
    pub listeners: Vec<RtspServerListener>,
    /// Most connections at the same time.
    pub max_connections: usize,
    /// Most connections at the same time from one client network.
    pub max_connections_per_ip: usize,
    /// The UDP port pool (first and last port).
    pub udp_ports: (u16, u16),
    /// How long a session lives without a request or RTCP report.
    pub session_timeout: Duration,
}

/// A listener and whether it is bound.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RtspListenerStatus {
    /// Configured address.
    pub bind: SocketAddr,
    /// Whether it speaks RTSPS.
    pub tls: bool,
    /// The bound address (`None` when binding failed).
    pub local: Option<SocketAddr>,
    /// Why binding failed.
    pub error: Option<String>,
}

/// The network a client address belongs to for the per-address limits: an IPv4 address
/// (IPv4-mapped IPv6 included) or the /64 of an IPv6 address.
fn network_of(ip: IpAddr) -> IpAddr {
    match ip.to_canonical() {
        IpAddr::V6(v6) => IpAddr::V6(Ipv6Addr::from(u128::from(v6) & !((1u128 << 64) - 1))),
        v4 => v4,
    }
}

/// Connection limits shared by every listener.
#[derive(Debug)]
struct Limits {
    global: Arc<Semaphore>,
    per_ip: Mutex<HashMap<IpAddr, usize>>,
    max_per_ip: usize,
}

impl Limits {
    fn acquire(self: &Arc<Self>, ip: IpAddr) -> Option<ConnPermit> {
        let ip = network_of(ip);
        let global = Arc::clone(&self.global).try_acquire_owned().ok()?;
        let mut per_ip = self.per_ip.lock().unwrap_or_else(PoisonError::into_inner);
        let count = per_ip.entry(ip).or_insert(0);
        if *count >= self.max_per_ip {
            return None;
        }
        *count += 1;
        Some(ConnPermit {
            _global: global,
            limits: Arc::clone(self),
            ip,
        })
    }
}

/// One connection's share of the limits.
#[derive(Debug)]
struct ConnPermit {
    _global: OwnedSemaphorePermit,
    limits: Arc<Limits>,
    ip: IpAddr,
}

impl Drop for ConnPermit {
    fn drop(&mut self) {
        let mut per_ip = self
            .limits
            .per_ip
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        if let Some(n) = per_ip.get_mut(&self.ip) {
            *n -= 1;
            if *n == 0 {
                per_ip.remove(&self.ip);
            }
        }
    }
}

/// Failed requests per client network.
#[derive(Debug)]
struct Failures {
    strikes: Mutex<HashMap<IpAddr, (u32, Instant)>>,
    /// Most networks tracked.
    capacity: usize,
}

impl Default for Failures {
    fn default() -> Self {
        Self::with_capacity(MAX_TRACKED_NETWORKS)
    }
}

impl Failures {
    fn with_capacity(capacity: usize) -> Self {
        Self {
            strikes: Mutex::new(HashMap::new()),
            capacity,
        }
    }

    fn blocked(&self, ip: IpAddr, now: Instant) -> bool {
        let strikes = self.strikes.lock().unwrap_or_else(PoisonError::into_inner);
        strikes.get(&network_of(ip)).is_some_and(|(n, since)| {
            *n >= MAX_FAILURES && now.duration_since(*since) < FAILURE_WINDOW
        })
    }

    /// Counts a failure; true when it starts a backoff. When the table is full, expired
    /// entries make room; a network that finds no room is not counted (the networks already
    /// tracked, blocked ones included, stay).
    fn fail(&self, ip: IpAddr, now: Instant) -> bool {
        let net = network_of(ip);
        let mut strikes = self.strikes.lock().unwrap_or_else(PoisonError::into_inner);
        if strikes.len() >= self.capacity && !strikes.contains_key(&net) {
            strikes.retain(|_, (_, since)| now.duration_since(*since) < FAILURE_WINDOW);
            if strikes.len() >= self.capacity {
                return false;
            }
        }
        let entry = strikes.entry(net).or_insert((0, now));
        if now.duration_since(entry.1) >= FAILURE_WINDOW {
            *entry = (0, now);
        }
        entry.0 += 1;
        entry.0 == MAX_FAILURES
    }
}

struct Shared {
    registry: RtspRegistry,
    gate: AccessGate,
    cancel: CancellationToken,
    failures: Failures,
    ports: Arc<PortPool>,
    session_timeout: Duration,
}

/// The running RTSP server; see the module docs.
#[derive(Debug)]
pub struct RtspServer {
    cancel: CancellationToken,
    tracker: TaskTracker,
    listeners: Vec<RtspListenerStatus>,
}

impl RtspServer {
    /// Binds the listeners and starts accepting. A listener that cannot bind is reported
    /// (log and [`RtspServer::listeners`]); the others run.
    pub async fn start(config: RtspServerConfig, registry: RtspRegistry, gate: AccessGate) -> Self {
        let cancel = CancellationToken::new();
        let tracker = TaskTracker::new();
        let limits = Arc::new(Limits {
            global: Arc::new(Semaphore::new(config.max_connections.max(1))),
            per_ip: Mutex::new(HashMap::new()),
            max_per_ip: config.max_connections_per_ip.max(1),
        });
        let shared = Arc::new(Shared {
            registry,
            gate,
            cancel: cancel.clone(),
            failures: Failures::default(),
            ports: PortPool::new(config.udp_ports.0, config.udp_ports.1),
            session_timeout: config.session_timeout,
        });
        let mut statuses = Vec::new();
        for listener in config.listeners {
            let tls = listener.tls.is_some();
            match TcpListener::bind(listener.bind).await {
                Ok(socket) => {
                    let local = socket.local_addr().ok();
                    tracing::info!(
                        "RTSP{} listening on {}",
                        if tls { "S" } else { "" },
                        local.unwrap_or(listener.bind)
                    );
                    statuses.push(RtspListenerStatus {
                        bind: listener.bind,
                        tls,
                        local,
                        error: None,
                    });
                    tracker.spawn(accept_loop(
                        socket,
                        listener.tls,
                        Arc::clone(&shared),
                        Arc::clone(&limits),
                        tracker.clone(),
                    ));
                }
                Err(e) => {
                    tracing::error!("cannot listen for RTSP on {}: {e}", listener.bind);
                    statuses.push(RtspListenerStatus {
                        bind: listener.bind,
                        tls,
                        local: None,
                        error: Some(e.to_string()),
                    });
                }
            }
        }
        Self {
            cancel,
            tracker,
            listeners: statuses,
        }
    }

    /// The listeners and whether they are bound.
    pub fn listeners(&self) -> &[RtspListenerStatus] {
        &self.listeners
    }

    /// Stops accepting and ends every connection (their sessions close with the reason
    /// `shutdown`). Returns within about a second.
    pub async fn stop(self) {
        self.cancel.cancel();
        self.tracker.close();
        let _ = tokio::time::timeout(STOP_WAIT, self.tracker.wait()).await;
    }
}

async fn accept_loop(
    socket: TcpListener,
    tls: Option<TlsAcceptor>,
    shared: Arc<Shared>,
    limits: Arc<Limits>,
    tracker: TaskTracker,
) {
    loop {
        let accepted = tokio::select! {
            biased;
            () = shared.cancel.cancelled() => return,
            r = socket.accept() => r,
        };
        let (stream, peer) = match accepted {
            Ok(a) => a,
            Err(e) => {
                tracing::warn!("RTSP accept failed: {e}");
                tokio::time::sleep(Duration::from_millis(100)).await;
                continue;
            }
        };
        let Some(permit) = limits.acquire(peer.ip()) else {
            tracing::debug!("RTSP connection from {peer} refused: connection limit reached");
            drop(stream);
            continue;
        };
        let _ = stream.set_nodelay(true);
        tracker.spawn(connection(
            stream,
            peer,
            tls.clone(),
            Arc::clone(&shared),
            permit,
        ));
    }
}

async fn connection(
    stream: TcpStream,
    peer: SocketAddr,
    tls: Option<TlsAcceptor>,
    shared: Arc<Shared>,
    permit: ConnPermit,
) {
    let local = stream.local_addr().unwrap_or(peer);
    let is_tls = tls.is_some();
    let io: Box<dyn Io> = match tls {
        None => Box::new(stream),
        Some(acceptor) => {
            let handshake = tokio::select! {
                () = shared.cancel.cancelled() => return,
                r = tokio::time::timeout(TLS_TIMEOUT, acceptor.accept(stream)) => r,
            };
            match handshake {
                Ok(Ok(s)) => Box::new(s),
                Ok(Err(e)) => {
                    tracing::debug!("RTSPS client {peer}: TLS handshake failed: {e}");
                    return;
                }
                Err(_) => {
                    tracing::debug!("RTSPS client {peer}: TLS handshake timed out");
                    return;
                }
            }
        }
    };
    let conn = Conn {
        shared,
        peer,
        local,
        tls: is_tls,
        reader: Reader::default(),
        out: BytesMut::new(),
        admission: None,
        session: None,
        accepted: Instant::now(),
        requests: 0,
        last_request: Instant::now(),
        udp_alive: Arc::new(AtomicBool::new(false)),
        close_after_flush: false,
    };
    conn.run(io).await;
    drop(permit);
}

/// What the admission of a path gave.
struct Admission {
    name: String,
    target: Target,
    access: AccessRequest,
    decision: Decision,
    /// The query of the URL, sanitized (for the session record).
    query: Vec<(String, String)>,
    /// `?tracks=` and `?alang=` of the URL.
    selection: Selection,
}

/// The tracks a client asked for with `?tracks=` and `?alang=` (the shared syntax of
/// [`crate::tracks`]): `v1` the video, `aN` the N-th audio stream of the PMT, `alang=nld` the
/// audio in a language.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub(crate) struct Selection {
    /// Empty: the request named no tracks.
    tracks: TrackSelection,
}

impl Selection {
    /// The selection of a raw URL query. A malformed `tracks` or `alang` is an error: the
    /// player must not get every track when it asked for some.
    pub(crate) fn parse(query: &str) -> Result<Self, TrackError> {
        let query = (!query.is_empty()).then_some(query);
        Ok(Self {
            tracks: crate::tracks::parse_query(query)?,
        })
    }

    /// The track ids to offer from `desc`. Without a selection: the video and the first
    /// audio track RTSP can carry. With one: exactly the named tracks RTSP can carry (only
    /// the first video stream is sent, so `v2` names nothing, and text streams are never
    /// sent).
    pub(crate) fn tracks(&self, desc: &MediaDesc) -> Vec<u8> {
        let mut ids = Vec::new();
        let track_id = |n: usize| u8::try_from(n + 1).unwrap_or(u8::MAX);
        if self.tracks.is_empty() {
            if desc.video.is_some() {
                ids.push(0);
            }
            if let Some(n) = desc.audio.iter().position(Option::is_some) {
                ids.push(track_id(n));
            }
            return ids;
        }
        if desc.video.is_some() && self.tracks.names_video(0) {
            ids.push(0);
        }
        for (n, (audio, slot)) in desc.audio.iter().zip(&desc.audio_slots).enumerate() {
            if audio.is_some() && self.tracks.names_audio(slot.index, slot.lang) {
                ids.push(track_id(n));
            }
        }
        ids
    }
}

/// The media section of track `id`.
fn media_of(desc: &MediaDesc, id: u8) -> Option<Media<'_>> {
    if id == 0 {
        return desc.video.as_ref().map(Media::Video);
    }
    desc.audio
        .get(usize::from(id) - 1)?
        .as_ref()
        .map(Media::Audio)
}

fn payload_of(desc: &MediaDesc, id: u8) -> Option<Payload> {
    if id == 0 {
        return desc.video.as_ref().and_then(|v| Payload::video(v.codec));
    }
    desc.audio
        .get(usize::from(id) - 1)?
        .as_ref()
        .map(|a| Payload::audio(a.codec))
}

/// The set-up session of a connection.
struct RtspSession {
    id: String,
    desc: Arc<MediaDesc>,
    player: Player,
    playing: Option<Playing>,
}

struct Playing {
    /// The session the media counts for: the client's own, or after a switch the session of
    /// the notice stream.
    session: Arc<Session>,
    /// The guard of the client's own session (the notice feed holds that of its session).
    _guard: Option<SessionGuard>,
    source: Source,
    /// Set while the per-viewer limit may switch the session to a notice stream.
    notice: Option<NoticeSwitch>,
}

/// Where the frames of a playing session come from.
enum Source {
    /// The output of the stream the client asked for.
    Output(mpsc::Receiver<Arc<Frame>>),
    /// After a switch: the notice stream.
    Notice(Box<NoticeFeed>),
}

/// What a session needs to switch to a notice stream (`on_limit: "notice"`).
struct NoticeSwitch {
    requests: watch::Receiver<Option<NoticeTarget>>,
    sessions: SessionRegistry,
}

/// What the media of a playing session brought.
enum MediaEvent {
    Next(Next),
    /// The per-viewer limit picked the session for this notice stream.
    Notice(NoticeTarget),
}

/// A refused request: status and whether to send a Basic challenge.
struct Refusal {
    status: u16,
    challenge: bool,
}

/// How a connection ended.
enum Ended {
    /// The gammity session was closed (output, administrator, re-check, slow consumer).
    Closed,
    /// The client went away, broke the protocol or sent `TEARDOWN`.
    Gone(&'static str),
    /// The output ended.
    Output,
    /// No request or report for too long.
    Timeout,
    /// The server stops.
    Shutdown,
}

struct Conn {
    shared: Arc<Shared>,
    peer: SocketAddr,
    local: SocketAddr,
    tls: bool,
    reader: Reader,
    out: BytesMut,
    admission: Option<Admission>,
    session: Option<RtspSession>,
    /// When the connection was accepted (for the admission and set-up deadlines).
    accepted: Instant,
    /// Requests answered so far.
    requests: u32,
    last_request: Instant,
    /// Set by the RTCP readers of UDP tracks when a report from the client came.
    udp_alive: Arc<AtomicBool>,
    close_after_flush: bool,
}

impl Conn {
    async fn run(mut self, io: Box<dyn Io>) {
        let (mut rd, mut wr) = tokio::io::split(io);
        let mut rbuf = vec![0u8; READ_BUF];
        let mut tick = tokio::time::interval(TICK);
        tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        let mut last_progress = Instant::now();
        let mut last_sr = Instant::now();
        let server_cancel = self.shared.cancel.clone();
        let ended = loop {
            // Requests already read are answered while their answers fit.
            if let Some(ended) = self.process().await {
                break ended;
            }
            let session_cancel = self
                .session
                .as_ref()
                .and_then(|s| s.playing.as_ref())
                .map(|p| p.session.cancel_token().clone());
            // Nothing more is read after the last answer, or while answers and media wait.
            let read_open = !self.close_after_flush && self.out.len() < self.read_limit();
            // After a switch to the notice stream the description of the original stream no
            // longer matters.
            let watch_desc = self.session.is_some() && !self.on_notice();
            tokio::select! {
                biased;
                () = server_cancel.cancelled() => break Ended::Shutdown,
                () = async {
                    match &session_cancel {
                        Some(c) => c.cancelled().await,
                        None => std::future::pending().await,
                    }
                } => break Ended::Closed,
                // Before the socket arms, so a busy socket cannot starve the timers.
                _ = tick.tick() => {
                    if self.udp_alive.swap(false, Ordering::Relaxed) {
                        self.last_request = Instant::now();
                    }
                    if !self.out.is_empty() && last_progress.elapsed() >= SLOW_STALL {
                        if self.playing().is_some() {
                            break Ended::Closed.slow(self.playing());
                        }
                        break Ended::Gone("the client reads nothing");
                    }
                    if self.timed_out() {
                        break Ended::Timeout;
                    }
                    if last_sr.elapsed() >= SR_INTERVAL {
                        last_sr = Instant::now();
                        self.sender_reports();
                    }
                }
                desc = desc_changed(&mut self.admission), if watch_desc => {
                    if self.tracks_changed(desc.as_deref()) {
                        break Ended::Output;
                    }
                }
                r = rd.read(&mut rbuf), if read_open => match r {
                    Ok(0) => break Ended::Gone("closed by the client"),
                    Ok(n) => self.reader.extend(&rbuf[..n]),
                    Err(_) => break Ended::Gone("read failed"),
                },
                w = wr.write(&self.out), if !self.out.is_empty() => match w {
                    Ok(0) | Err(_) => break Ended::Gone("write failed"),
                    Ok(n) => {
                        self.out.advance(n);
                        last_progress = Instant::now();
                        if let Some(p) = self.playing()
                            && !self.on_notice()
                        {
                            p.session.bytes_sent.add(n as u64);
                        }
                        // A player that reads its interleaved media is alive, RTCP or not.
                        if self.tcp_media_flowing() {
                            self.last_request = last_progress;
                        }
                        if self.close_after_flush && self.out.is_empty() {
                            break Ended::Gone("closed after the answer");
                        }
                    }
                },
                event = media_event(&mut self.session) => match event {
                    MediaEvent::Notice(target) => self.switch_to_notice(&target),
                    MediaEvent::Next(Next::Frame(frame)) => {
                        // The frame may already be of the new stream: look before sending.
                        let notice = self.on_notice();
                        if !notice && self.desc_moved() {
                            break Ended::Output;
                        }
                        let (session, sent) = self.send_frame(&frame);
                        // The notice feed counts what it delivers to its session itself.
                        if let Some(session) = session
                            && !notice
                        {
                            session.chunks_sent.inc();
                            if !self.is_tcp_media() {
                                session.bytes_sent.add(sent as u64);
                            }
                        }
                        if self.out.len() > MAX_PENDING {
                            break Ended::Closed.slow(self.playing());
                        }
                        if self.out.is_empty() {
                            last_progress = Instant::now();
                        }
                    }
                    MediaEvent::Next(Next::Ended) => break Ended::Output,
                    MediaEvent::Next(Next::Unfit(why)) => {
                        tracing::info!(
                            "RTSP client {}: the notice stream does not fit the session ({why}), \
                             ending it",
                            self.peer
                        );
                        break Ended::Output;
                    }
                },
            }
        };
        let session = self.playing().map(|p| Arc::clone(&p.session));
        if let Some(session) = &session {
            match ended {
                Ended::Closed => {}
                Ended::Gone(why) => {
                    session.close(REASON_CLIENT_CLOSED);
                    tracing::debug!(session = %session.id(), "RTSP player ended: {why}");
                }
                Ended::Output => session.close(REASON_STREAM_STOPPED),
                Ended::Timeout => session.close(REASON_TIMEOUT),
                Ended::Shutdown => session.close(REASON_SHUTDOWN),
            }
        } else if let Ended::Gone(why) = ended {
            tracing::debug!("RTSP client {}: {why}", self.peer);
        }
        if !self.out.is_empty() && !matches!(ended, Ended::Gone(_)) {
            let _ = tokio::time::timeout(Duration::from_millis(300), wr.write_all(&self.out)).await;
        }
        let _ = tokio::time::timeout(Duration::from_millis(200), wr.shutdown()).await;
        // The session (and its UDP ports) go with `self`.
    }

    /// Answers the requests and takes the interleaved frames that were read, while the
    /// answers fit ([`Self::read_limit`]); `Some` ends the connection.
    async fn process(&mut self) -> Option<Ended> {
        while !self.close_after_flush && self.out.len() < self.read_limit() {
            match self.reader.next_item() {
                Ok(Some(Item::Request(req))) => {
                    if let Err(why) = self.request(req).await {
                        return Some(Ended::Gone(why));
                    }
                    if self.shared.cancel.is_cancelled() {
                        return Some(Ended::Shutdown);
                    }
                    if self.out.len() > MAX_PENDING {
                        if self.playing().is_some() {
                            return Some(Ended::Closed.slow(self.playing()));
                        }
                        return Some(Ended::Gone("too many answers waiting"));
                    }
                }
                Ok(Some(Item::Frame(channel, data))) => {
                    if self.rtcp_in(channel, &data) {
                        return Some(Ended::Gone("RTCP BYE"));
                    }
                }
                Ok(Some(Item::Response(_))) => {}
                Ok(None) => break,
                Err(e) => {
                    self.reply(Reply::new(400, None));
                    self.close_after_flush = true;
                    tracing::debug!("RTSP client {}: {e}", self.peer);
                }
            }
        }
        if self.close_after_flush {
            // Whatever came after the last answer is never looked at.
            self.reader = Reader::default();
            if self.out.is_empty() {
                return Some(Ended::Gone("closed after the answer"));
            }
        }
        None
    }

    /// How much may wait for the socket before requests are no longer read.
    fn read_limit(&self) -> usize {
        if self.playing().is_some() && self.is_tcp_media() {
            MAX_PENDING / 2
        } else {
            READ_PAUSE
        }
    }

    /// The deadlines of the connection: admission, set-up and the session timeout.
    fn timed_out(&self) -> bool {
        let timeout = self.shared.session_timeout;
        let age = self.accepted.elapsed();
        (self.admission.is_none() && age >= ADMISSION_TIMEOUT.min(timeout))
            || (self.session.is_none() && age >= timeout)
            || self.last_request.elapsed() >= timeout
    }

    /// A playing, unpaused session whose media is all interleaved.
    fn tcp_media_flowing(&self) -> bool {
        self.playing().is_some()
            && self.session.as_ref().is_some_and(|s| !s.player.paused)
            && self.is_tcp_media()
    }

    /// Whether the description of the stream changed since it was last looked at in a way
    /// that breaks the set-up tracks.
    fn desc_moved(&mut self) -> bool {
        let Some(a) = &mut self.admission else {
            return false;
        };
        if !a.target.desc.has_changed().unwrap_or(false) {
            return false;
        }
        let desc = a.target.desc.borrow_and_update().clone();
        self.tracks_changed(desc.as_deref())
    }

    /// Whether `desc` (the new description of the stream) breaks the set-up tracks; logs it.
    fn tracks_changed(&self, desc: Option<&MediaDesc>) -> bool {
        let (Some(desc), Some(s)) = (desc, &self.session) else {
            return false;
        };
        let changed = s
            .player
            .tracks
            .iter()
            .any(|t| track_changed(&s.desc, desc, t.track));
        if changed {
            tracing::info!(
                "RTSP client {}: the stream changed under its tracks, ending the session",
                self.peer
            );
        }
        changed
    }

    fn playing(&self) -> Option<&Playing> {
        self.session.as_ref().and_then(|s| s.playing.as_ref())
    }

    /// Whether the session was switched to a notice stream.
    fn on_notice(&self) -> bool {
        self.playing()
            .is_some_and(|p| matches!(p.source, Source::Notice(_)))
    }

    /// Switches the playing session to the notice stream `target` (the per-viewer limit
    /// picked it): a session of that stream takes over on this connection, the old one ends
    /// with `replaced_by_newer_session`, and the player continues its RTP session with the
    /// notice's frames. A notice stream that cannot fit the SDP, or is not on air, ends the
    /// old session the same way without a notice (as `kill_oldest`).
    fn switch_to_notice(&mut self, target: &NoticeTarget) {
        let peer = self.peer;
        let Some(s) = &mut self.session else { return };
        let Some(p) = &mut s.playing else { return };
        let Some(n) = p.notice.take() else { return };
        let old = Arc::clone(&p.session);
        let tracks: Vec<u8> = s.player.tracks.iter().map(|t| t.track).collect();
        if let Some(publisher) = n.sessions.publisher(&target.stream)
            && let Some(why) = notice_feed::precheck(&publisher.psi.packets(), &s.desc, &tracks)
        {
            tracing::info!(
                session = %old.id(),
                notice = %target.stream,
                "RTSP client {peer}: the notice stream does not fit the session ({why}); \
                 ending it as kill_oldest would"
            );
            old.close(REASON_REPLACED);
            return;
        }
        // Without the notice stream on air the old session just ends (and with it the
        // connection).
        let Some(ts) = crate::notice::switch(&n.sessions, &old, target) else {
            return;
        };
        p.session = Arc::clone(ts.session());
        // The old session leaves the registry; its frames stop (the output drops the queue).
        p._guard = None;
        p.source = Source::Notice(Box::new(NoticeFeed::new(ts, Arc::clone(&s.desc), tracks)));
        s.player.splice();
    }

    fn is_tcp_media(&self) -> bool {
        self.session.as_ref().is_some_and(|s| {
            s.player
                .tracks
                .iter()
                .all(|t| matches!(t.transport, Transport::Tcp { .. }))
        })
    }

    fn send_frame(&mut self, frame: &Frame) -> (Option<Arc<Session>>, usize) {
        let Some(s) = &mut self.session else {
            return (None, 0);
        };
        let sent = s.player.on_frame(frame, &mut self.out);
        let session = s.playing.as_ref().map(|p| Arc::clone(&p.session));
        (session, sent)
    }

    fn sender_reports(&mut self) {
        let Some(s) = &self.session else { return };
        if s.playing.is_none() || s.player.paused {
            return;
        }
        let sent = s.player.sender_reports(&mut self.out);
        if !self.is_tcp_media()
            && !self.on_notice()
            && let Some(p) = self.playing()
        {
            p.session.bytes_sent.add(sent as u64);
        }
    }

    /// An interleaved frame from the client: RTCP on an odd channel of a track keeps the
    /// session alive. True for a `BYE`.
    fn rtcp_in(&mut self, channel: u8, data: &[u8]) -> bool {
        let Some(s) = &self.session else { return false };
        let is_rtcp = s
            .player
            .tracks
            .iter()
            .any(|t| matches!(t.transport, Transport::Tcp { rtcp, .. } if rtcp == channel));
        if !is_rtcp {
            return false;
        }
        let seen = super::rtcp::parse(data);
        if seen.valid {
            self.last_request = Instant::now();
        }
        seen.bye
    }

    fn reply(&mut self, reply: Reply) {
        self.out.extend_from_slice(&reply.finish());
    }

    /// Answers one request; `Err` ends the connection.
    async fn request(&mut self, req: ServerRequest) -> Result<(), &'static str> {
        self.last_request = Instant::now();
        self.requests = self.requests.saturating_add(1);
        if self.admission.is_none() && self.requests > MAX_UNADMITTED_REQUESTS {
            // Unanswered; the answers before it still go out.
            tracing::debug!(
                "RTSP client {}: too many requests before the admission",
                self.peer
            );
            self.close_after_flush = true;
            return Ok(());
        }
        let cseq = req.cseq.clone();
        let cseq = cseq.as_deref();
        if let Some(s) = &self.session
            && let Some(sent) = req.header("Session")
            && sent.split(';').next().map(str::trim) != Some(s.id.as_str())
        {
            self.reply(Reply::new(454, cseq));
            return Ok(());
        }
        match req.method.as_str() {
            "OPTIONS" => {
                let mut r = Reply::new(200, cseq).header("Public", PUBLIC);
                if let Some(s) = &self.session {
                    r = r.header(
                        "Session",
                        &session_header(self.shared.session_timeout, &s.id),
                    );
                }
                self.reply(r);
            }
            "GET_PARAMETER" | "SET_PARAMETER" => {
                let mut r = Reply::new(200, cseq);
                if let Some(s) = &self.session {
                    r = r.header(
                        "Session",
                        &session_header(self.shared.session_timeout, &s.id),
                    );
                }
                self.reply(r);
            }
            "DESCRIBE" => self.describe(&req).await,
            "SETUP" => self.setup(&req).await,
            "PLAY" => self.play(&req).await,
            "PAUSE" => self.pause(&req),
            "TEARDOWN" => {
                self.reply(Reply::new(200, cseq));
                self.close_after_flush = true;
            }
            "ANNOUNCE" | "RECORD" => {
                self.reply(Reply::new(405, cseq).header("Allow", PUBLIC));
            }
            _ => self.reply(Reply::new(501, cseq)),
        }
        Ok(())
    }

    /// The `rtsp://host:port/<name>/` base of the URI the client used.
    fn content_base(&self, uri: &str, name: &str) -> String {
        let scheme = if uri.len() >= 8 && uri[..8].eq_ignore_ascii_case("rtsps://") {
            "rtsps"
        } else {
            "rtsp"
        };
        let authority = uri
            .split_once("://")
            .map(|(_, rest)| rest.split(['/', '?']).next().unwrap_or(""))
            .filter(|a| !a.is_empty() && !a.contains('@'))
            .map_or_else(|| self.local.to_string(), str::to_owned);
        format!("{scheme}://{authority}/{name}/")
    }

    fn refuse(&mut self, cseq: Option<&str>, refusal: &Refusal) {
        let mut r = Reply::new(refusal.status, cseq);
        if refusal.challenge {
            r = r.header("WWW-Authenticate", "Basic realm=\"gammity\"");
        }
        self.reply(r);
    }

    /// Admits the client for `name` (once per connection).
    async fn admit(&mut self, req: &ServerRequest, target: &RequestTarget) -> Result<(), Refusal> {
        let name = target.path.as_str();
        if let Some(a) = &self.admission {
            if a.name == name {
                return Ok(());
            }
            // One path per connection.
            return Err(Refusal {
                status: 459,
                challenge: false,
            });
        }
        let ip = self.peer.ip();
        let now = Instant::now();
        let not_found = Refusal {
            status: 404,
            challenge: false,
        };
        if self.shared.failures.blocked(ip, now) {
            return Err(not_found);
        }
        let fail = |shared: &Shared| {
            if shared.failures.fail(ip, now) {
                tracing::info!(
                    "RTSP client {ip}: {MAX_FAILURES} failed requests, refusing its network for up to {} s",
                    FAILURE_WINDOW.as_secs()
                );
            }
        };
        let Some(t) = self.shared.registry.lookup(name) else {
            fail(&self.shared);
            tracing::debug!("RTSP client {}: unknown path {:?}", self.peer, shown(name));
            return Err(not_found);
        };
        if !t.ready {
            // Not the client's fault: no strike.
            return Err(Refusal {
                status: 503,
                challenge: false,
            });
        }
        // A malformed `tracks` or `alang` is refused, never ignored (the HTTP routes answer
        // 400 the same way).
        let selection = match Selection::parse(&target.query) {
            Ok(selection) => selection,
            Err(e) => {
                tracing::debug!("RTSP client {}: {e}", self.peer);
                return Err(Refusal {
                    status: 400,
                    challenge: false,
                });
            }
        };
        let mut request =
            AccessRequest::new(t.stream.clone(), t.output.clone(), AccessProtocol::Rtsp);
        request.ip = Some(ip.to_canonical());
        request.user_agent = req
            .header("User-Agent")
            .map(|ua| ua.chars().take(MAX_USER_AGENT).collect());
        request.query = query_pairs(&target.query);
        request.token = request.query_param("token").map(str::to_owned);
        request.path = Some(format!("/{name}"));
        let credentials = req.header("Authorization").and_then(basic_credentials);
        let had_credentials = credentials.is_some()
            || request.query_param("token").is_some()
            || request.query_param("password").is_some();
        if let Some(c) = credentials
            && request.query_param("user").is_none()
            && request.query_param("password").is_none()
        {
            request.query.push(("user".into(), percent_encode(&c.user)));
            request
                .query
                .push(("password".into(), percent_encode(&c.password)));
        }
        let decision = tokio::select! {
            () = self.shared.cancel.cancelled() => {
                return Err(Refusal {
                    status: 503,
                    challenge: false,
                });
            }
            d = self.shared.gate.decide(&request) => d,
        };
        if !decision.allow {
            let reason = decision.reason.as_deref().unwrap_or("access denied");
            let challenge = decision.deny == DenyKind::Unauthorized;
            if had_credentials || !challenge {
                fail(&self.shared);
                tracing::info!(
                    "RTSP client {}: play of {} refused by the access policy: {reason}",
                    self.peer,
                    shown(name)
                );
            }
            return Err(Refusal {
                status: decision.deny.http_status(),
                challenge,
            });
        }
        self.admission = Some(Admission {
            name: name.to_owned(),
            target: t,
            access: request,
            decision,
            query: sanitize_query(&target.query),
            selection,
        });
        Ok(())
    }

    /// The description of the admitted path, waiting up to [`DESCRIBE_WAIT`] for it.
    async fn wait_desc(&mut self) -> Option<Arc<MediaDesc>> {
        let a = self.admission.as_mut()?;
        let mut rx = a.target.desc.clone();
        let deadline = tokio::time::Instant::now() + DESCRIBE_WAIT;
        loop {
            let current = rx.borrow_and_update().clone();
            if let Some(d) = &current
                && d.complete()
            {
                return current;
            }
            let changed = tokio::select! {
                () = self.shared.cancel.cancelled() => return None,
                r = tokio::time::timeout_at(deadline, rx.changed()) => r,
            };
            match changed {
                Ok(Ok(())) => {}
                // Out of time (or the output went away): what is there must do.
                _ => return current.filter(|d| d.usable()),
            }
        }
    }

    async fn describe(&mut self, req: &ServerRequest) {
        let cseq = req.cseq.as_deref();
        let Some(target) = RequestTarget::parse(&req.uri) else {
            self.reply(Reply::new(400, cseq));
            return;
        };
        if let Err(refusal) = self.admit(req, &target).await {
            self.refuse(cseq, &refusal);
            return;
        }
        let Some(desc) = self.wait_desc().await else {
            self.reply(Reply::new(503, cseq));
            return;
        };
        let Some(a) = &self.admission else { return };
        let ids = a.selection.tracks(&desc);
        if ids.is_empty() {
            self.reply(Reply::new(404, cseq));
            return;
        }
        let tracks: Vec<(u8, Media<'_>)> = ids
            .iter()
            .filter_map(|&id| Some((id, media_of(&desc, id)?)))
            .collect();
        let body = sdp::describe(random_u64(), self.local.ip(), &a.name, &tracks);
        let base = self.content_base(&req.uri, &a.name);
        let reply = Reply::new(200, cseq)
            .header("Content-Base", &base)
            .body("application/sdp", body.into_bytes());
        self.reply(reply);
    }

    async fn setup(&mut self, req: &ServerRequest) {
        let cseq = req.cseq.as_deref();
        let Some(target) = RequestTarget::parse(&req.uri) else {
            self.reply(Reply::new(400, cseq));
            return;
        };
        if let Err(refusal) = self.admit(req, &target).await {
            self.refuse(cseq, &refusal);
            return;
        }
        if self.playing().is_some() {
            self.reply(Reply::new(455, cseq));
            return;
        }
        let desc = match &self.session {
            Some(s) => Arc::clone(&s.desc),
            None => match self.wait_desc().await {
                Some(d) => d,
                None => {
                    self.reply(Reply::new(503, cseq));
                    return;
                }
            },
        };
        let Some(a) = &self.admission else { return };
        let offered = a.selection.tracks(&desc);
        // Without a track control the URL names the whole stream: its first track.
        let track = match target.track {
            Some(id) => u8::try_from(id).ok().filter(|id| offered.contains(id)),
            None => offered.first().copied(),
        };
        let (Some(track), Some(media)) = (track, track.and_then(|id| media_of(&desc, id))) else {
            self.reply(Reply::new(404, cseq));
            return;
        };
        let (clock, pt) = (media.clock_rate(), media.payload_type());
        let Some(payload) = payload_of(&desc, track) else {
            self.reply(Reply::new(404, cseq));
            return;
        };
        let specs = parse_client_transport(req.header("Transport").unwrap_or(""));
        let used: Vec<u8> = self
            .session
            .iter()
            .flat_map(|s| s.player.tracks.iter())
            .filter(|t| t.track != track)
            .flat_map(|t| match t.transport {
                Transport::Tcp { rtp, rtcp } => vec![rtp, rtcp],
                Transport::Udp(_) => Vec::new(),
            })
            .collect();
        let Some((transport, answer)) = self.choose_transport(&specs, &used) else {
            self.reply(Reply::new(461, cseq));
            return;
        };
        let ssrc = random_u32();
        let pkt = Packetizer::new(pt, ssrc, random_u32() as u16);
        let out = TrackOut {
            track,
            payload,
            clock,
            rtp_base: random_u32(),
            pkt,
            transport,
            sent: Sent::default(),
        };
        let session = self.session.get_or_insert_with(|| RtspSession {
            id: format!("{:016X}", random_u64()),
            desc: Arc::clone(&desc),
            player: Player::default(),
            playing: None,
        });
        session.player.tracks.retain(|t| t.track != track);
        session.player.tracks.push(out);
        session.player.tracks.sort_by_key(|t| t.track);
        let id = session.id.clone();
        let header = session_header(self.shared.session_timeout, &id);
        self.reply(
            Reply::new(200, cseq)
                .header(
                    "Transport",
                    &format!("{answer};ssrc={ssrc:08X};mode=\"PLAY\""),
                )
                .header("Session", &header),
        );
    }

    /// The first transport spec this server can serve, and its answer (without `ssrc` and
    /// `mode`).
    fn choose_transport(
        &self,
        specs: &[TransportRequest],
        used_channels: &[u8],
    ) -> Option<(Transport, String)> {
        for spec in specs {
            if spec.multicast || spec.record {
                continue;
            }
            match spec.lower {
                Lower::Tcp => {
                    let (rtp, rtcp) = interleaved_pair(spec.interleaved, used_channels)?;
                    return Some((
                        Transport::Tcp { rtp, rtcp },
                        format!("RTP/AVP/TCP;unicast;interleaved={rtp}-{rtcp}"),
                    ));
                }
                Lower::Udp => {
                    // Media in clear text next to a TLS connection would defeat RTSPS.
                    if self.tls {
                        continue;
                    }
                    let Some((client_rtp, client_rtcp)) = spec.client_port else {
                        continue;
                    };
                    if client_rtp == 0 {
                        continue;
                    }
                    let net = network_of(self.peer.ip());
                    let Some((rtp, rtcp, lease)) = self.shared.ports.lease(self.local.ip(), net)
                    else {
                        tracing::warn!(
                            "RTSP client {}: no free UDP port pair in the pool (or its network \
                             holds its share)",
                            self.peer
                        );
                        continue;
                    };
                    // Only to the address of the RTSP connection.
                    let ip = self.peer.ip();
                    let path = UdpPath {
                        rtp: Arc::new(rtp),
                        rtcp: Arc::new(rtcp),
                        dest_rtp: SocketAddr::new(ip, client_rtp),
                        dest_rtcp: SocketAddr::new(ip, client_rtcp),
                        lease,
                    };
                    let (s_rtp, s_rtcp) = path.server_ports();
                    spawn_rtcp_reader(
                        &path,
                        ip,
                        Arc::clone(&self.udp_alive),
                        self.shared.cancel.clone(),
                    );
                    return Some((
                        Transport::Udp(path),
                        format!(
                            "RTP/AVP;unicast;client_port={client_rtp}-{client_rtcp};server_port={s_rtp}-{s_rtcp}"
                        ),
                    ));
                }
            }
        }
        None
    }

    async fn play(&mut self, req: &ServerRequest) {
        let cseq = req.cseq.as_deref();
        let tls = self.tls;
        let Some(s) = &mut self.session else {
            self.reply(Reply::new(455, cseq));
            return;
        };
        if s.player.tracks.is_empty() {
            self.reply(Reply::new(455, cseq));
            return;
        }
        if s.playing.is_none() {
            let Some(a) = &self.admission else {
                self.reply(Reply::new(455, cseq));
                return;
            };
            let udp = s
                .player
                .tracks
                .iter()
                .any(|t| matches!(t.transport, Transport::Udp(_)));
            let (reply_tx, reply_rx) = oneshot::channel();
            let request = AttachRequest {
                remote: self.peer,
                user_agent: a.access.user_agent.clone(),
                user: a.decision.user.clone(),
                query: a.query.clone(),
                peer_info: match (tls, udp) {
                    (true, _) => "rtsps",
                    (false, true) => "rtsp/udp",
                    (false, false) => "rtsp/tcp",
                }
                .to_owned(),
                reply: reply_tx,
            };
            let wait = tokio::time::timeout(ATTACH_TIMEOUT, async {
                a.target.attach.send(request).await.ok()?;
                reply_rx.await.ok()
            });
            let attached = tokio::select! {
                // The server stops: the connection ends right after this answer.
                () = self.shared.cancel.cancelled() => Err(AttachError::Unavailable),
                r = wait => match r {
                    Ok(Some(r)) => r,
                    _ => Err(AttachError::Unavailable),
                },
            };
            let attached = match attached {
                Ok(a) => a,
                Err(AttachError::Full) => {
                    self.reply(Reply::new(453, cseq));
                    return;
                }
                Err(AttachError::Unavailable) => {
                    self.reply(Reply::new(503, cseq));
                    return;
                }
            };
            // A session the per-viewer limit may switch to a notice stream says so before the
            // limit is enforced (in `supervise`).
            let notice = a
                .decision
                .grant
                .as_ref()
                .and_then(|g| g.limit.as_ref())
                .is_some_and(|l| l.on_limit == OnLimit::Notice && l.notice.is_some())
                .then(|| NoticeSwitch {
                    requests: attached.session.notice_requests(),
                    sessions: attached.sessions.clone(),
                });
            supervise(&self.shared.gate, &a.access, &a.decision, &attached.session);
            s.playing = Some(Playing {
                session: attached.session,
                _guard: Some(attached.guard),
                source: Source::Output(attached.frames),
                notice,
            });
        }
        s.player.resume();
        let name = self
            .admission
            .as_ref()
            .map(|a| a.name.clone())
            .unwrap_or_default();
        let base = self.content_base(&req.uri, &name);
        let Some(s) = &self.session else { return };
        let info = s.player.rtp_info(&base);
        let header = session_header(self.shared.session_timeout, &s.id);
        self.reply(
            Reply::new(200, cseq)
                .header("Session", &header)
                .header("Range", "npt=0.000-")
                .header("RTP-Info", &info),
        );
    }

    fn pause(&mut self, req: &ServerRequest) {
        let cseq = req.cseq.as_deref();
        let Some(s) = &mut self.session else {
            self.reply(Reply::new(455, cseq));
            return;
        };
        s.player.pause();
        let header = session_header(self.shared.session_timeout, &s.id);
        self.reply(Reply::new(200, cseq).header("Session", &header));
    }
}

impl Ended {
    /// A slow consumer: counted on the session, then closed.
    fn slow(self, playing: Option<&Playing>) -> Self {
        if let Some(p) = playing {
            p.session.lag_events.inc();
            p.session.close(REASON_SLOW_CONSUMER);
            tracing::warn!(session = %p.session.id(), "RTSP player too slow, disconnecting");
        }
        self
    }
}

/// The next description of the admitted stream (pending without an admission, or once the
/// output went away).
async fn desc_changed(admission: &mut Option<Admission>) -> Option<Arc<MediaDesc>> {
    let Some(a) = admission.as_mut() else {
        return std::future::pending().await;
    };
    if a.target.desc.changed().await.is_err() {
        return std::future::pending().await;
    }
    a.target.desc.borrow().clone()
}

/// Whether track `id`, set up from `old`, is something else in `new`: the video gone or of
/// another codec; an audio track gone, at another place in the PMT, or with another codec,
/// sampling rate, channel count or AudioSpecificConfig. A track `new` does not describe yet
/// (its first frame is still to come) has not changed.
fn track_changed(old: &MediaDesc, new: &MediaDesc, id: u8) -> bool {
    if id == 0 {
        return !new.has_video
            || matches!((&old.video, &new.video), (Some(o), Some(n)) if o.codec != n.codec);
    }
    let n = usize::from(id) - 1;
    if n >= new.audio.len() || old.audio_slots.get(n) != new.audio_slots.get(n) {
        return true;
    }
    matches!(
        (old.audio.get(n), new.audio.get(n)),
        (Some(Some(before)), Some(Some(now))) if before != now
    )
}

/// The interleaved channels for a track: the pair the client asked for when it is a pair
/// `a`, `a + 1` that no other track uses (RTCP channels included), else the
/// first free pair.
fn interleaved_pair(requested: Option<(u8, u8)>, used: &[u8]) -> Option<(u8, u8)> {
    let free = |a: u8, b: u8| !used.contains(&a) && !used.contains(&b);
    if let Some((a, b)) = requested
        && a.checked_add(1) == Some(b)
        && free(a, b)
    {
        return Some((a, b));
    }
    let mut ch = 0u8;
    loop {
        let next = ch.checked_add(1)?;
        if free(ch, next) {
            return Some((ch, next));
        }
        ch = ch.checked_add(2)?;
    }
}

/// The next frame for a playing session, or the notice stream the per-viewer limit picked
/// it for (pending without a playing session). Cancel safe.
async fn media_event(session: &mut Option<RtspSession>) -> MediaEvent {
    let Some(Playing { source, notice, .. }) = session.as_mut().and_then(|s| s.playing.as_mut())
    else {
        return std::future::pending().await;
    };
    let frames = async {
        match source {
            Source::Output(rx) => rx.recv().await.map_or(Next::Ended, Next::Frame),
            Source::Notice(feed) => feed.next().await,
        }
    };
    let requested = async {
        let Some(n) = notice.as_mut() else {
            return std::future::pending().await;
        };
        loop {
            if n.requests.changed().await.is_err() {
                return std::future::pending().await;
            }
            if let Some(target) = n.requests.borrow_and_update().clone() {
                return target;
            }
        }
    };
    tokio::select! {
        biased;
        target = requested => MediaEvent::Notice(target),
        next = frames => MediaEvent::Next(next),
    }
}

/// Reads the RTCP socket of a UDP track: reports from the client's address keep the session
/// alive (`alive`). It ends within a second of the socket's last owner, or with the server.
fn spawn_rtcp_reader(
    path: &UdpPath,
    client: IpAddr,
    alive: Arc<AtomicBool>,
    cancel: CancellationToken,
) {
    let socket = Arc::downgrade(&path.rtcp);
    tokio::spawn(async move {
        let mut buf = [0u8; 1500];
        loop {
            let Some(s) = socket.upgrade() else { return };
            let r = tokio::select! {
                () = cancel.cancelled() => return,
                r = tokio::time::timeout(Duration::from_secs(1), s.recv_from(&mut buf)) => r,
            };
            match r {
                Ok(Ok((n, from))) if from.ip() == client => {
                    if super::rtcp::parse(&buf[..n]).valid {
                        alive.store(true, Ordering::Relaxed);
                    }
                }
                Ok(Err(_)) => return,
                _ => {}
            }
        }
    });
}

/// The `Session` header value: id and timeout.
fn session_header(timeout: Duration, id: &str) -> String {
    format!("{id};timeout={}", timeout.as_secs())
}

/// Query parameters, raw (at most [`MAX_QUERY_PARAMS`]).
fn query_pairs(query: &str) -> Vec<(String, String)> {
    query
        .split('&')
        .filter(|p| !p.is_empty())
        .take(MAX_QUERY_PARAMS)
        .map(|p| {
            let (k, v) = p.split_once('=').unwrap_or((p, ""));
            (k.to_owned(), v.to_owned())
        })
        .collect()
}

/// Percent-encodes everything but the unreserved characters of RFC 3986.
fn percent_encode(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for b in s.bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'.' | b'_' | b'~') {
            out.push(char::from(b));
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

/// A path for a log line: printable, at most 64 characters.
fn shown(name: &str) -> String {
    name.chars().filter(|c| !c.is_control()).take(64).collect()
}

fn random_u64() -> u64 {
    let mut b = [0u8; 8];
    let _ = getrandom::fill(&mut b);
    u64::from_le_bytes(b)
}

fn random_u32() -> u32 {
    random_u64() as u32
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::rtsp::media::{AudioCodec, AudioDesc, AudioSlot, VideoCodec, VideoDesc};

    fn desc() -> MediaDesc {
        let audio = |rate| {
            Some(AudioDesc {
                codec: AudioCodec::Aac,
                rate,
                channels: 2,
                asc: Some([0x11, 0x90]),
            })
        };
        MediaDesc {
            has_video: true,
            video: Some(VideoDesc {
                codec: VideoCodec::H264,
                vps: Vec::new(),
                sps: vec![vec![0x67, 0x64, 0, 0x1f]],
                pps: vec![vec![0x68]],
            }),
            audio: vec![audio(48_000), audio(44_100)],
            audio_slots: vec![
                AudioSlot {
                    index: 0,
                    lang: Some(*b"nld"),
                },
                AudioSlot {
                    index: 2,
                    lang: Some(*b"eng"),
                },
            ],
        }
    }

    #[test]
    fn track_selection() {
        let d = desc();
        let pick = |q: &str| Selection::parse(q).unwrap().tracks(&d);
        assert_eq!(pick(""), vec![0, 1]);
        assert_eq!(pick("token=x"), vec![0, 1]);
        assert_eq!(pick("tracks=v1"), vec![0]);
        // `aN` counts every audio stream of the PMT: the MP2 stream between the two AAC
        // streams is the second, so `a3` is the second AAC track.
        assert_eq!(pick("tracks=a3"), vec![2]);
        assert_eq!(pick("tracks=a2"), Vec::<u8>::new());
        assert_eq!(pick("tracks=v1a3"), vec![0, 2]);
        assert_eq!(pick("tracks=a1%2Ca3"), vec![1, 2]);
        assert_eq!(pick("tracks=a9"), Vec::<u8>::new());
        assert_eq!(pick("tracks=v2"), Vec::<u8>::new());
        assert_eq!(pick("tracks=t1"), Vec::<u8>::new());
        assert_eq!(pick("alang=ENG"), vec![2]);
        assert_eq!(pick("tracks=v1&alang=nld"), vec![0, 1]);
        for bad in ["tracks=x!a1zz", "tracks=a0", "alang=nl", "tracks=a1%zz"] {
            assert!(Selection::parse(bad).is_err(), "{bad}");
        }
        let long = format!("tracks={}", "a1".repeat(10_000));
        assert!(Selection::parse(&long).is_err());
    }

    #[test]
    fn percent_encoding_and_queries() {
        assert_eq!(percent_encode("a b&c=d/é"), "a%20b%26c%3Dd%2F%C3%A9");
        assert_eq!(
            query_pairs("token=x&&tracks=v1&flag"),
            vec![
                ("token".into(), "x".into()),
                ("tracks".into(), "v1".into()),
                ("flag".into(), String::new())
            ]
        );
        assert_eq!(query_pairs(&"a=1&".repeat(100)).len(), MAX_QUERY_PARAMS);
    }

    #[test]
    fn failures_start_a_backoff_per_network() {
        let f = Failures::default();
        let now = Instant::now();
        let a: IpAddr = "2001:db8::1".parse().unwrap();
        let b: IpAddr = "2001:db8::2".parse().unwrap();
        for i in 1..MAX_FAILURES {
            assert!(!f.fail(a, now), "{i}");
        }
        assert!(!f.blocked(b, now));
        assert!(f.fail(b, now), "the same /64");
        assert!(f.blocked(a, now));
        assert!(!f.blocked(a, now + FAILURE_WINDOW));
        assert!(!f.blocked("192.0.2.1".parse().unwrap(), now));
    }

    #[test]
    fn a_full_strike_table_keeps_its_entries_and_counts_no_new_network() {
        let f = Failures::with_capacity(2);
        let now = Instant::now();
        let a: IpAddr = "192.0.2.1".parse().unwrap();
        let b: IpAddr = "192.0.2.2".parse().unwrap();
        let c: IpAddr = "192.0.2.3".parse().unwrap();
        for _ in 0..MAX_FAILURES {
            f.fail(a, now);
        }
        f.fail(b, now);
        assert!(f.blocked(a, now));
        // No room for `c`: it is not counted, and `a` stays blocked.
        for _ in 0..MAX_FAILURES {
            assert!(!f.fail(c, now));
        }
        assert!(!f.blocked(c, now));
        assert!(f.blocked(a, now));
        // A tracked network still counts.
        for _ in 1..MAX_FAILURES {
            f.fail(b, now);
        }
        assert!(f.blocked(b, now));
        // Expired entries make room.
        let later = now + FAILURE_WINDOW;
        f.fail(c, later);
        assert_eq!(f.strikes.lock().unwrap().len(), 1);
    }

    #[test]
    fn interleaved_channels_never_overlap() {
        assert_eq!(interleaved_pair(Some((0, 1)), &[]), Some((0, 1)));
        assert_eq!(interleaved_pair(Some((4, 5)), &[0, 1]), Some((4, 5)));
        assert_eq!(interleaved_pair(None, &[0, 1]), Some((2, 3)));
        // The RTCP channel of another track, or not a pair `a`, `a + 1`: a free pair.
        assert_eq!(interleaved_pair(Some((1, 2)), &[0, 1]), Some((2, 3)));
        assert_eq!(interleaved_pair(Some((2, 2)), &[0, 1]), Some((2, 3)));
        assert_eq!(interleaved_pair(Some((6, 9)), &[]), Some((0, 1)));
        assert_eq!(interleaved_pair(Some((255, 0)), &[]), Some((0, 1)));
        // An odd pair that is free is taken as asked.
        assert_eq!(interleaved_pair(Some((3, 4)), &[0, 1]), Some((3, 4)));
        let all: Vec<u8> = (0..=255).collect();
        assert_eq!(interleaved_pair(None, &all), None);
    }

    #[test]
    fn changes_under_a_set_up_track() {
        let old = desc();
        assert!(!track_changed(&old, &old, 0));
        assert!(!track_changed(&old, &old, 1));
        // New parameter sets of the same codec are carried in band.
        let mut d = desc();
        d.video.as_mut().unwrap().sps = vec![vec![0x67, 0x4d]];
        assert!(!track_changed(&old, &d, 0));
        d.video.as_mut().unwrap().codec = VideoCodec::H265;
        assert!(track_changed(&old, &d, 0));
        let mut d = desc();
        d.has_video = false;
        d.video = None;
        assert!(track_changed(&old, &d, 0));
        assert!(!track_changed(&old, &d, 1));
        // Other AAC parameters (a backup with 44.1 kHz).
        let mut d = desc();
        d.audio[0].as_mut().unwrap().rate = 44_100;
        assert!(track_changed(&old, &d, 1));
        assert!(!track_changed(&old, &d, 2));
        let mut d = desc();
        d.audio[1].as_mut().unwrap().channels = 6;
        assert!(track_changed(&old, &d, 2));
        let mut d = desc();
        d.audio[0].as_mut().unwrap().codec = AudioCodec::Opus;
        assert!(track_changed(&old, &d, 1));
        // A renumbered PMT: the track sits elsewhere (its frames are still to come).
        let mut d = desc();
        d.audio = vec![None, None];
        assert!(!track_changed(&old, &d, 1), "not described yet");
        d.audio_slots[0].index = 1;
        assert!(track_changed(&old, &d, 1));
        let mut d = desc();
        d.audio.pop();
        d.audio_slots.pop();
        assert!(track_changed(&old, &d, 2));
    }
}
