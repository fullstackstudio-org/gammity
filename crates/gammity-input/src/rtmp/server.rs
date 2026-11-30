//! [`RtmpServer`]: accepts RTMP (and RTMPS) publishers and hands them to the listener inputs
//! (AD-23).
//!
//! The server is an unauthenticated TCP surface until `publish`, so it is bounded:
//! at most `max_connections` connections, of which at most half (see [`admission_slots`])
//! may still be in admission (so connections that never publish cannot take the slots of
//! admitted publishers), at most `max_connections_per_ip` per client network (an IPv4
//! address, an IPv6 /64), [`ADMISSION_TIMEOUT`] to finish the (TLS and RTMP) handshake,
//! `connect` and `publish`, and the pre-publish message limits of `gammity-rtmp`'s
//! [`ServerSession`].
//!
//! Admission of a `publish`, first refusal wins:
//!
//! 1. the application of `connect` must be `rtmp.app`;
//! 2. a client network with [`MAX_FAILED_PUBLISHES`] failed publishes (unknown name or wrong
//!    key) within [`FAILED_PUBLISH_WINDOW`] is refused at once until the window ends;
//! 3. the publish name (the stream name without its query) must be registered by a running
//!    listener input ([`RtmpRegistry`]), and
//! 4. the input's `key` (when set) must equal the `key` query parameter, compared in
//!    constant time. Refusals 2 to 4 look the same to the client
//!    (`NetStream.Publish.Unauthorized`, one description), so names cannot be probed;
//! 5. the publish policy decides through the [`AccessGate`] with protocol `rtmp_publish`
//!    (the request's output is the input id, its query the stream name's query without
//!    `key`, its token the `token` parameter): a 401 refusal is
//!    `NetStream.Publish.Unauthorized`, a 403 refusal [`CODE_PUBLISH_FORBIDDEN`];
//! 6. one publisher per name: a second one gets `NetStream.Publish.BadName` while the first
//!    is connected.
//!
//! An admitted publisher is handed to the source of its input, which serves it from then on;
//! re-checks and `max_duration` of the decision apply to it ([`supervise_with`]). Stopping
//! the server disconnects the publishers that came in through it.
//!
//! A `play` is admitted the same way, with its own failure counter (a player behind the same
//! NAT must not lock out the publisher): the failed-attempt backoff, then the play name
//! registered by a running listener output, then the access policy through the
//! [`AccessGate`] with protocol `rtmp` (every query parameter, `token` among them). Every
//! refusal looks the same to the client (`NetStream.Play.StreamNotFound`), so names cannot be
//! probed and the policy's reasons stay in the log. An admitted player is handed to its
//! output with the `play` still pending; the output answers it. A client that has
//! published or played on a connection cannot start the other on it: the first request
//! decides, and the output or source rejects the rest.

use std::collections::HashMap;
use std::net::{IpAddr, Ipv6Addr, SocketAddr};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use gammity_core::access::{AccessGate, AccessProtocol, AccessRequest, DenyKind, supervise_with};
use gammity_core::{OutputId, TaskTracker};
use gammity_rtmp::session::{
    CODE_PLAY_NOT_FOUND, CODE_PUBLISH_BAD_NAME, CODE_PUBLISH_UNAUTHORIZED,
};
use gammity_rtmp::url::{percent_decode, split_stream_name};
use gammity_rtmp::{ServerConfig, ServerSession, SessionEvent};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::{OwnedSemaphorePermit, Semaphore, mpsc};
use tokio_rustls::TlsAcceptor;
use tokio_util::sync::CancellationToken;

use super::registry::{ClaimError, NewPublisher, PublisherSlot};
use super::{PlayClient, PlayPermit, Publisher, RtmpIo, RtmpListenerStatus, RtmpRegistry, ct_eq};

/// Longest time from accepting a connection to an admitted `publish`.
pub const ADMISSION_TIMEOUT: Duration = Duration::from_secs(10);
/// `onStatus` code of a publisher the publish policy refused with 403.
pub const CODE_PUBLISH_FORBIDDEN: &str = "NetStream.Publish.Forbidden";
/// Longest a stopping server waits for its tasks.
const STOP_WAIT: Duration = Duration::from_secs(1);
/// Read buffer during admission.
const ADMISSION_BUF: usize = 16 * 1024;
/// Most query parameters of a stream name that are looked at.
const MAX_QUERY_PARAMS: usize = 32;
/// Longest publish name shown in a log line.
const MAX_SHOWN_NAME: usize = 64;
/// Failed publishes (unknown name, wrong key) of one client network that start a backoff.
pub const MAX_FAILED_PUBLISHES: u32 = 5;
/// The window the failed publishes are counted in; a network that reached the limit is
/// refused until the window that started with its first failure ends.
pub const FAILED_PUBLISH_WINDOW: Duration = Duration::from_secs(60);
/// Most client networks the failure counter tracks at once.
const MAX_TRACKED_NETWORKS: usize = 16 * 1024;
/// What every refused name or key is told (the same for both, so names cannot be probed).
const REFUSED_DESCRIPTION: &str = "invalid stream name or key";
/// Compared against the key sent for an unknown name, so both refusals take the same path.
const DUMMY_KEY: &[u8] = b"gammity-dummy-stream-key-for-timing";
/// What every refused play is told, whatever the reason.
const PLAY_REFUSED_DESCRIPTION: &str = "stream not found";

/// The slots of a server's `max_connections` that connections in admission may hold: half,
/// at least one. The rest can only be held by admitted publishers.
#[must_use]
pub fn admission_slots(max_connections: usize) -> usize {
    (max_connections.max(1) / 2).max(1)
}

/// The network a client address belongs to for the per-address limits: an IPv4 address
/// (IPv4-mapped IPv6 included) or the /64 of an IPv6 address (one subscriber line).
fn network_of(ip: IpAddr) -> IpAddr {
    match ip.to_canonical() {
        IpAddr::V6(v6) => {
            let bits = u128::from(v6) & !((1u128 << 64) - 1);
            IpAddr::V6(Ipv6Addr::from(bits))
        }
        v4 => v4,
    }
}

/// One listener of the server.
#[derive(Clone)]
pub struct RtmpServerListener {
    /// Address to bind.
    pub bind: SocketAddr,
    /// TLS for RTMPS; `None` for plain RTMP.
    pub tls: Option<TlsAcceptor>,
}

impl std::fmt::Debug for RtmpServerListener {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RtmpServerListener")
            .field("bind", &self.bind)
            .field("tls", &self.tls.is_some())
            .finish()
    }
}

/// What the server runs with.
#[derive(Debug, Clone)]
pub struct RtmpServerConfig {
    /// The listeners.
    pub listeners: Vec<RtmpServerListener>,
    /// Application name publishers connect to.
    pub app: String,
    /// Most connections at the same time.
    pub max_connections: usize,
    /// Most connections at the same time from one address.
    pub max_connections_per_ip: usize,
}

/// Connection limits shared by every listener of a server.
#[derive(Debug)]
struct Limits {
    /// Every connection.
    global: Arc<Semaphore>,
    /// Connections that have not been admitted yet.
    admission: Arc<Semaphore>,
    /// Connections per client network ([`network_of`]).
    per_ip: Mutex<HashMap<IpAddr, usize>>,
    max_per_ip: usize,
}

impl Limits {
    fn new(max_connections: usize, max_per_ip: usize) -> Self {
        let max_connections = max_connections.max(1);
        Self {
            global: Arc::new(Semaphore::new(max_connections)),
            admission: Arc::new(Semaphore::new(admission_slots(max_connections))),
            per_ip: Mutex::new(HashMap::new()),
            max_per_ip: max_per_ip.max(1),
        }
    }

    fn acquire(self: &Arc<Self>, ip: IpAddr) -> Option<ConnPermit> {
        let ip = network_of(ip);
        let admission = Arc::clone(&self.admission).try_acquire_owned().ok()?;
        let global = Arc::clone(&self.global).try_acquire_owned().ok()?;
        let mut per_ip = self.per_ip.lock().unwrap_or_else(PoisonError::into_inner);
        let count = per_ip.entry(ip).or_insert(0);
        if *count >= self.max_per_ip {
            return None;
        }
        *count += 1;
        Some(ConnPermit {
            _global: global,
            admission: Some(admission),
            limits: Arc::clone(self),
            ip,
        })
    }
}

/// One connection's share of the limits; released when dropped.
#[derive(Debug)]
pub(crate) struct ConnPermit {
    _global: OwnedSemaphorePermit,
    /// Held until the connection is admitted.
    admission: Option<OwnedSemaphorePermit>,
    limits: Arc<Limits>,
    ip: IpAddr,
}

impl ConnPermit {
    /// The connection was admitted: it gives its admission slot back.
    pub(crate) fn admitted(mut self) -> Self {
        self.admission = None;
        self
    }
}

/// Failed publishes per client network ([`network_of`]); see [`MAX_FAILED_PUBLISHES`].
#[derive(Debug, Default)]
pub(crate) struct FailedPublishes {
    networks: Mutex<HashMap<IpAddr, Strikes>>,
}

#[derive(Debug, Clone, Copy)]
struct Strikes {
    /// Start of the window: the first failure.
    since: Instant,
    failures: u32,
    /// Publishes refused because of the backoff.
    refused: u64,
}

impl FailedPublishes {
    /// Whether `ip` is backing off now; counts the refusal when it is.
    pub(crate) fn blocked(&self, ip: IpAddr, now: Instant) -> bool {
        let mut networks = self.networks.lock().unwrap_or_else(PoisonError::into_inner);
        match networks.get_mut(&network_of(ip)) {
            Some(s)
                if s.failures >= MAX_FAILED_PUBLISHES
                    && now.saturating_duration_since(s.since) < FAILED_PUBLISH_WINDOW =>
            {
                s.refused += 1;
                true
            }
            _ => false,
        }
    }

    /// Publishes of `ip`'s network refused by the backoff in its current window.
    #[cfg(test)]
    fn refused(&self, ip: IpAddr) -> u64 {
        let networks = self.networks.lock().unwrap_or_else(PoisonError::into_inner);
        networks.get(&network_of(ip)).map_or(0, |s| s.refused)
    }

    /// Counts a failed publish of `ip`; true when it starts the backoff.
    pub(crate) fn fail(&self, ip: IpAddr, now: Instant) -> bool {
        let net = network_of(ip);
        let mut networks = self.networks.lock().unwrap_or_else(PoisonError::into_inner);
        if networks.len() >= MAX_TRACKED_NETWORKS && !networks.contains_key(&net) {
            networks.retain(|_, s| now.saturating_duration_since(s.since) < FAILED_PUBLISH_WINDOW);
            if networks.len() >= MAX_TRACKED_NETWORKS
                && let Some(oldest) = networks
                    .iter()
                    .min_by_key(|(_, s)| s.since)
                    .map(|(k, _)| *k)
            {
                // A flood from more networks than tracked: the oldest window gives way.
                networks.remove(&oldest);
            }
        }
        let fresh = Strikes {
            since: now,
            failures: 0,
            refused: 0,
        };
        let strikes = networks.entry(net).or_insert(fresh);
        if now.saturating_duration_since(strikes.since) >= FAILED_PUBLISH_WINDOW {
            *strikes = fresh;
        }
        strikes.failures = strikes.failures.saturating_add(1);
        strikes.failures == MAX_FAILED_PUBLISHES
    }
}

impl Drop for ConnPermit {
    fn drop(&mut self) {
        let mut per_ip = self
            .limits
            .per_ip
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        if let Some(count) = per_ip.get_mut(&self.ip) {
            *count -= 1;
            if *count == 0 {
                per_ip.remove(&self.ip);
            }
        }
    }
}

/// Everything a connection task needs.
#[derive(Debug)]
struct Shared {
    app: String,
    registry: RtmpRegistry,
    gate: AccessGate,
    cancel: CancellationToken,
    failures: FailedPublishes,
    /// Failed plays (unknown name, refused by the policy) per client network.
    play_failures: FailedPublishes,
}

/// The running RTMP server; see the module docs.
#[derive(Debug)]
pub struct RtmpServer {
    cancel: CancellationToken,
    tracker: TaskTracker,
    registry: RtmpRegistry,
    listeners: Vec<RtmpListenerStatus>,
}

impl RtmpServer {
    /// Binds the listeners and starts accepting. A listener that cannot bind is reported
    /// (log and [`RtmpServer::listeners`]); the others run.
    pub async fn start(config: RtmpServerConfig, registry: RtmpRegistry, gate: AccessGate) -> Self {
        let cancel = CancellationToken::new();
        let tracker = TaskTracker::new();
        let limits = Arc::new(Limits::new(
            config.max_connections,
            config.max_connections_per_ip,
        ));
        let shared = Arc::new(Shared {
            app: config.app.clone(),
            registry: registry.clone(),
            gate,
            cancel: cancel.clone(),
            failures: FailedPublishes::default(),
            play_failures: FailedPublishes::default(),
        });
        let mut statuses = Vec::new();
        for listener in config.listeners {
            let tls = listener.tls.is_some();
            match TcpListener::bind(listener.bind).await {
                Ok(socket) => {
                    let local = socket.local_addr().ok();
                    tracing::info!(
                        "RTMP{} listening on {}",
                        if tls { "S" } else { "" },
                        local.unwrap_or(listener.bind)
                    );
                    statuses.push(RtmpListenerStatus {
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
                    tracing::error!("cannot listen for RTMP on {}: {e}", listener.bind);
                    statuses.push(RtmpListenerStatus {
                        bind: listener.bind,
                        tls,
                        local: None,
                        error: Some(e.to_string()),
                    });
                }
            }
        }
        registry.set_listeners(Some(config.app), statuses.clone());
        Self {
            cancel,
            tracker,
            registry,
            listeners: statuses,
        }
    }

    /// The listeners and whether they are bound.
    pub fn listeners(&self) -> &[RtmpListenerStatus] {
        &self.listeners
    }

    /// Stops accepting, drops connections that are being admitted and disconnects the
    /// publishers that came in through this server. Returns within about a second.
    pub async fn stop(self) {
        self.cancel.cancel();
        self.tracker.close();
        let _ = tokio::time::timeout(STOP_WAIT, self.tracker.wait()).await;
        self.registry.set_listeners(None, Vec::new());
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
                // Out of descriptors and the like: do not spin.
                tracing::warn!("RTMP accept failed: {e}");
                tokio::time::sleep(Duration::from_millis(100)).await;
                continue;
            }
        };
        let Some(permit) = limits.acquire(peer.ip()) else {
            tracing::debug!("RTMP connection from {peer} refused: connection limit reached");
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

/// Runs the admission of one connection.
async fn connection(
    stream: TcpStream,
    peer: SocketAddr,
    tls: Option<TlsAcceptor>,
    shared: Arc<Shared>,
    permit: ConnPermit,
) {
    let admission = admit(stream, peer, tls, &shared, permit);
    let result = tokio::select! {
        biased;
        () = shared.cancel.cancelled() => return,
        r = tokio::time::timeout(ADMISSION_TIMEOUT, admission) => r,
    };
    match result {
        Ok(Ok(())) => {}
        // Refusals worth an operator's attention are logged where they happen; the rest
        // (scanners, unknown names, broken clients) stays at debug.
        Ok(Err(reason)) => tracing::debug!("RTMP client {peer}: {reason}"),
        Err(_) => tracing::debug!(
            "RTMP client {peer}: no publish within {} s, closed",
            ADMISSION_TIMEOUT.as_secs()
        ),
    }
}

/// Handshake, `connect` and `publish`; hands an admitted publisher to its source.
async fn admit(
    stream: TcpStream,
    peer: SocketAddr,
    tls: Option<TlsAcceptor>,
    shared: &Shared,
    permit: ConnPermit,
) -> Result<(), String> {
    let secure = tls.is_some();
    let mut io: Box<dyn RtmpIo> = match tls {
        Some(acceptor) => Box::new(
            acceptor
                .accept(stream)
                .await
                .map_err(|e| format!("TLS handshake failed: {e}"))?,
        ),
        None => Box::new(stream),
    };
    let mut seed = [0u8; 8];
    let _ = getrandom::fill(&mut seed);
    let mut session = ServerSession::new(ServerConfig {
        seed: u64::from_le_bytes(seed),
        ..ServerConfig::default()
    });
    let mut buf = vec![0u8; ADMISSION_BUF];
    loop {
        while let Some(event) = session.poll_event() {
            match event {
                SessionEvent::ConnectRequest { app, .. } => {
                    let name = app.split('?').next().unwrap_or("").trim_matches('/');
                    if name == shared.app {
                        session.accept_connect().map_err(|e| e.to_string())?;
                    } else {
                        session
                            .reject_connect("unknown application")
                            .map_err(|e| e.to_string())?;
                        flush(&mut io, &mut session).await?;
                        return Err(format!("unknown application {} refused", shown(name)));
                    }
                }
                SessionEvent::PublishRequest {
                    stream_id, name, ..
                } => {
                    let admitted = decide(
                        &shared.registry,
                        &shared.gate,
                        &shared.cancel,
                        &shared.failures,
                        peer,
                        secure,
                        &name,
                    )
                    .await;
                    match admitted {
                        Ok(Admitted { slot, handoff }) => {
                            session
                                .accept_publish(stream_id)
                                .map_err(|e| e.to_string())?;
                            flush(&mut io, &mut session).await?;
                            let shown_name = shown(&slot.info().name);
                            return handoff
                                .try_send(Publisher {
                                    io,
                                    session,
                                    slot,
                                    _permit: permit.admitted(),
                                })
                                .map_err(|_| {
                                    tracing::info!(
                                        "RTMP client {peer}: input of {shown_name} is not ready"
                                    );
                                    format!("input of {shown_name} is not ready")
                                });
                        }
                        Err(refusal) => {
                            session
                                .reject_publish(stream_id, refusal.code, &refusal.description)
                                .map_err(|e| e.to_string())?;
                            flush(&mut io, &mut session).await?;
                            if refusal.notable {
                                tracing::info!("RTMP client {peer}: {}", refusal.log);
                            }
                            return Err(refusal.log);
                        }
                    }
                }
                SessionEvent::PlayRequest {
                    stream_id, name, ..
                } => {
                    let admitted = decide_play(
                        &shared.registry,
                        &shared.gate,
                        &shared.play_failures,
                        peer,
                        &shared.app,
                        &name,
                    )
                    .await;
                    match admitted {
                        Ok(PlayAdmitted {
                            handoff,
                            name,
                            access,
                            decision,
                        }) => {
                            let client = PlayClient {
                                io,
                                session,
                                stream_id,
                                name,
                                remote: peer,
                                tls: secure,
                                access,
                                decision,
                                permit: PlayPermit::new(permit.admitted()),
                                server_cancel: shared.cancel.child_token(),
                            };
                            return match handoff.try_send(client) {
                                Ok(()) => Ok(()),
                                Err(e) => {
                                    // The output is busy or gone: tell the player.
                                    let mut client = match e {
                                        mpsc::error::TrySendError::Full(c)
                                        | mpsc::error::TrySendError::Closed(c) => c,
                                    };
                                    let log = format!(
                                        "play of {} refused: the output is not ready",
                                        shown(&client.name)
                                    );
                                    let _ = client.session.reject_play(
                                        stream_id,
                                        CODE_PLAY_NOT_FOUND,
                                        PLAY_REFUSED_DESCRIPTION,
                                    );
                                    let _ = flush(&mut client.io, &mut client.session).await;
                                    Err(log)
                                }
                            };
                        }
                        Err(refusal) => {
                            session
                                .reject_play(stream_id, refusal.code, &refusal.description)
                                .map_err(|e| e.to_string())?;
                            flush(&mut io, &mut session).await?;
                            if refusal.notable {
                                tracing::info!("RTMP client {peer}: {}", refusal.log);
                            }
                            return Err(refusal.log);
                        }
                    }
                }
                _ => {}
            }
        }
        flush(&mut io, &mut session).await?;
        let n = io
            .read(&mut buf)
            .await
            .map_err(|e| format!("read failed: {e}"))?;
        if n == 0 {
            return Err("closed the connection before publishing".into());
        }
        session
            .push(&buf[..n])
            .map_err(|e| format!("protocol error: {e}"))?;
    }
}

async fn flush(io: &mut Box<dyn RtmpIo>, session: &mut ServerSession) -> Result<(), String> {
    let out = session.take_output();
    if !out.is_empty() {
        io.write_all(&out)
            .await
            .map_err(|e| format!("write failed: {e}"))?;
    }
    Ok(())
}

/// An admitted player.
pub(crate) struct PlayAdmitted {
    pub(crate) handoff: mpsc::Sender<PlayClient>,
    /// The play name without its query.
    pub(crate) name: String,
    pub(crate) access: AccessRequest,
    pub(crate) decision: gammity_core::access::Decision,
}

/// The admission of a `play` of `raw_name` (name plus query); see the module docs.
pub(crate) async fn decide_play(
    registry: &RtmpRegistry,
    gate: &AccessGate,
    failures: &FailedPublishes,
    peer: SocketAddr,
    app: &str,
    raw_name: &str,
) -> Result<PlayAdmitted, Refusal> {
    let (name, query) = split_stream_name(raw_name);
    let name = name.trim_matches('/');
    let shown_name = shown(name);
    let now = Instant::now();
    let refuse = |log: String, notable: bool| Refusal {
        notable,
        ..Refusal::new(CODE_PLAY_NOT_FOUND, PLAY_REFUSED_DESCRIPTION, log)
    };
    if failures.blocked(peer.ip(), now) {
        return Err(refuse(
            format!("play of {shown_name} refused: too many failed plays, backing off"),
            false,
        ));
    }
    // Counts a failed play; the one that starts a backoff is worth an info line.
    let fail = |log: String, notable: bool| {
        if failures.fail(peer.ip(), now) {
            tracing::info!(
                "RTMP client {peer}: {MAX_FAILED_PUBLISHES} failed plays, refusing its network for up to {} s",
                FAILED_PUBLISH_WINDOW.as_secs()
            );
        }
        refuse(log, notable)
    };
    let Some(target) = registry.plays().lookup(name) else {
        return Err(fail(
            format!("play of unknown name {shown_name} refused"),
            false,
        ));
    };
    if !target.ready {
        // Not the player's fault (the stream has codecs RTMP cannot carry): no strike.
        return Err(refuse(
            format!("play of {shown_name} refused: the output cannot send this stream"),
            false,
        ));
    }
    let mut request = AccessRequest::new(
        target.stream.clone(),
        OutputId::new(&target.output),
        AccessProtocol::Rtmp,
    );
    request.ip = Some(peer.ip().to_canonical());
    request.query = query_pairs(query.unwrap_or(""));
    request.token = request.query_param("token").map(str::to_owned);
    request.path = Some(format!("/{}/{name}", app.trim_matches('/')));
    let decision = gate.decide(&request).await;
    if !decision.allow {
        let reason = decision
            .reason
            .unwrap_or_else(|| "access denied".to_owned());
        return Err(fail(
            format!("play of {shown_name} refused by the access policy: {reason}"),
            true,
        ));
    }
    Ok(PlayAdmitted {
        handoff: target.handoff,
        name: name.to_owned(),
        access: request,
        decision,
    })
}

/// An admitted publisher.
pub(crate) struct Admitted {
    pub(crate) slot: PublisherSlot,
    pub(crate) handoff: mpsc::Sender<Publisher>,
}

/// Why a publish was refused.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Refusal {
    /// `onStatus` code.
    pub(crate) code: &'static str,
    /// Description sent to the client.
    pub(crate) description: String,
    /// What the log says (no key, no query).
    pub(crate) log: String,
    /// Worth an info line (unlike an unknown name, which scanners produce all day).
    pub(crate) notable: bool,
}

impl Refusal {
    fn new(code: &'static str, description: impl Into<String>, log: String) -> Self {
        Self {
            code,
            description: description.into(),
            log,
            notable: true,
        }
    }

    /// A refused name or key: what the client sees does not say which.
    fn name_or_key(log: String, notable: bool) -> Self {
        Self {
            notable,
            ..Self::new(CODE_PUBLISH_UNAUTHORIZED, REFUSED_DESCRIPTION, log)
        }
    }
}

/// The admission of a `publish` of `raw_name` (name plus query); see the module docs.
pub(crate) async fn decide(
    registry: &RtmpRegistry,
    gate: &AccessGate,
    cancel: &CancellationToken,
    failures: &FailedPublishes,
    peer: SocketAddr,
    tls: bool,
    raw_name: &str,
) -> Result<Admitted, Refusal> {
    let (name, query) = split_stream_name(raw_name);
    let name = name.trim_matches('/');
    let shown_name = shown(name);
    let now = Instant::now();
    if failures.blocked(peer.ip(), now) {
        return Err(Refusal::name_or_key(
            format!("publish to {shown_name} refused: too many failed publishes, backing off"),
            false,
        ));
    }
    // Counts a failed publish; the one that starts a backoff is worth an info line.
    let fail = |log: String, notable: bool| {
        if failures.fail(peer.ip(), now) {
            tracing::info!(
                "RTMP client {peer}: {MAX_FAILED_PUBLISHES} failed publishes, refusing its network for up to {} s",
                FAILED_PUBLISH_WINDOW.as_secs()
            );
        }
        Refusal::name_or_key(log, notable)
    };
    let pairs = query_pairs(query.unwrap_or(""));
    let sent_key = pairs
        .iter()
        .find(|(k, _)| k == "key")
        .map(|(_, v)| v.as_str());
    let Some(target) = registry.lookup(name) else {
        // The same work as a key comparison, so the answer comes as fast as for a wrong key.
        let _ = key_matches(sent_key, DUMMY_KEY);
        return Err(fail(
            format!("publish to unknown name {shown_name} refused"),
            false,
        ));
    };
    if let Some(secret) = &target.key {
        let Ok(expected) = secret.resolve() else {
            tracing::warn!(
                stream = %target.stream,
                input = %target.input,
                "the RTMP stream key cannot be resolved; refusing publishers"
            );
            return Err(Refusal::name_or_key(
                format!("publish to {shown_name} refused: the stream key cannot be resolved"),
                true,
            ));
        };
        if !key_matches(sent_key, expected.as_bytes()) {
            return Err(fail(
                format!("publish to {shown_name} refused: wrong or missing stream key"),
                true,
            ));
        }
    }
    let mut request = AccessRequest::new(
        target.stream.clone(),
        OutputId::new(&target.input),
        AccessProtocol::RtmpPublish,
    );
    request.ip = Some(peer.ip().to_canonical());
    // The key is gammity's own secret: the backend does not get it.
    request.query = pairs.into_iter().filter(|(k, _)| k != "key").collect();
    request.token = request.query_param("token").map(str::to_owned);
    let decision = gate.decide(&request).await;
    if !decision.allow {
        let code = match decision.deny {
            DenyKind::Unauthorized => CODE_PUBLISH_UNAUTHORIZED,
            // 404 and 429 of a backend have no RTMP code of their own: they are a refusal.
            DenyKind::Forbidden | DenyKind::NotFound | DenyKind::TooManyRequests => {
                CODE_PUBLISH_FORBIDDEN
            }
        };
        let reason = decision
            .reason
            .unwrap_or_else(|| "access denied".to_owned());
        return Err(Refusal::new(
            code,
            reason.clone(),
            format!("publish to {shown_name} refused by the publish policy: {reason}"),
        ));
    }
    let new = NewPublisher {
        remote: peer,
        tls,
        user: decision.user.clone(),
    };
    let (slot, handoff) = registry
        .claim(name, &target, new, cancel)
        .map_err(|e| match e {
            ClaimError::Busy => Refusal {
                notable: true,
                ..Refusal::new(
                    CODE_PUBLISH_BAD_NAME,
                    "another publisher is connected",
                    format!("publish to {shown_name} refused: another publisher is connected"),
                )
            },
            ClaimError::Unknown => Refusal {
                notable: false,
                ..Refusal::new(
                    CODE_PUBLISH_BAD_NAME,
                    "unknown stream name",
                    format!("publish to {shown_name} refused: the input stopped"),
                )
            },
        })?;
    supervise_with(
        gate,
        request,
        &decision,
        slot.cancelled().clone(),
        slot.closer(),
    );
    Ok(Admitted { slot, handoff })
}

/// Whether the raw `key` parameter matches `expected`, as sent or percent-decoded (an encoder
/// may or may not encode a `+` or `/` of the key). Both comparisons run in constant time.
fn key_matches(sent: Option<&str>, expected: &[u8]) -> bool {
    let raw = sent.unwrap_or("");
    let decoded = percent_decode(raw);
    let as_sent = ct_eq(raw.as_bytes(), expected);
    let as_decoded = ct_eq(decoded.as_bytes(), expected);
    sent.is_some() & (as_sent | as_decoded)
}

/// The raw (percent-encoded) parameters of a query.
fn query_pairs(query: &str) -> Vec<(String, String)> {
    query
        .split('&')
        .filter(|p| !p.is_empty())
        .take(MAX_QUERY_PARAMS)
        .map(|p| match p.split_once('=') {
            Some((k, v)) => (k.to_owned(), v.to_owned()),
            None => (p.to_owned(), String::new()),
        })
        .collect()
}

/// A publish or application name as it may appear in a log line: shortened, printable.
fn shown(name: &str) -> String {
    let mut out: String = name
        .chars()
        .take(MAX_SHOWN_NAME)
        .map(|c| if c.is_ascii_graphic() { c } else { '?' })
        .collect();
    if name.chars().count() > MAX_SHOWN_NAME {
        out.push_str("...");
    }
    format!("{out:?}")
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use std::time::Duration;

    use async_trait::async_trait;
    use gammity_config::Secret;
    use gammity_core::StreamId;
    use gammity_core::access::{AccessDecider, Decision};

    use super::super::PlayRegistration;
    use super::super::registry::Registration;
    use super::*;

    #[derive(Debug)]
    struct Fixed(Decision, Mutex<Vec<AccessRequest>>);

    #[async_trait]
    impl AccessDecider for Fixed {
        async fn decide(&self, request: &AccessRequest) -> Decision {
            self.1.lock().unwrap().push(request.clone());
            self.0.clone()
        }
    }

    impl Fixed {
        fn gate(decision: Decision) -> (AccessGate, Arc<Fixed>) {
            let fixed = Arc::new(Fixed(decision, Mutex::new(Vec::new())));
            (
                AccessGate::new(Arc::clone(&fixed) as Arc<dyn AccessDecider>),
                fixed,
            )
        }
    }

    fn peer() -> SocketAddr {
        "192.0.2.7:50000".parse().unwrap()
    }

    fn registry_with(key: Option<&str>) -> (RtmpRegistry, impl Sized) {
        let registry = RtmpRegistry::default();
        let guard = registry.register(
            "ch1",
            Registration {
                stream: StreamId::new("s1"),
                input: "obs".into(),
                key: key.map(Secret::new),
            },
        );
        (registry, guard)
    }

    #[tokio::test]
    async fn unknown_names_and_wrong_keys_are_refused() {
        let (registry, _guard) = registry_with(Some("k3y-secret"));
        let (gate, _) = Fixed::gate(Decision::allow(None));
        let cancel = CancellationToken::new();
        let refuse = |name: &'static str| {
            let (registry, gate, cancel) = (registry.clone(), gate.clone(), cancel.clone());
            async move {
                match decide(
                    &registry,
                    &gate,
                    &cancel,
                    &FailedPublishes::default(),
                    peer(),
                    false,
                    name,
                )
                .await
                {
                    Ok(_) => panic!("{name} admitted"),
                    Err(r) => r,
                }
            }
        };
        // An unknown name, a missing key and a wrong key look the same to the client.
        let unknown = refuse("nope?key=k3y-secret").await;
        let missing = refuse("ch1").await;
        let r = refuse("ch1?key=bad-guess").await;
        for refusal in [&unknown, &missing, &r] {
            assert_eq!(refusal.code, CODE_PUBLISH_UNAUTHORIZED);
            assert_eq!(refusal.description, REFUSED_DESCRIPTION);
        }
        // The log tells them apart; an unknown name is not worth an info line.
        assert!(unknown.log.contains("unknown name") && !unknown.notable);
        assert!(r.log.contains("wrong or missing stream key") && r.notable);
        // Neither key appears in the log text.
        assert!(
            !r.log.contains("bad-guess") && !r.log.contains("k3y"),
            "{}",
            r.log
        );
        // Percent-encoded keys are decoded; a literal `+` works as sent.
        let (registry, _guard) = registry_with(Some("a b+c"));
        for sent in ["ch1?key=a%20b%2Bc", "ch1?key=a b+c"] {
            let admitted = decide(
                &registry,
                &gate,
                &cancel,
                &FailedPublishes::default(),
                peer(),
                false,
                sent,
            )
            .await;
            assert!(admitted.is_ok(), "{sent}");
        }
    }

    #[tokio::test]
    async fn a_second_publisher_is_refused_while_the_first_is_connected() {
        let (registry, _guard) = registry_with(Some("k"));
        let (gate, _) = Fixed::gate(Decision::allow(Some("studio".into())));
        let cancel = CancellationToken::new();
        let first = decide(
            &registry,
            &gate,
            &cancel,
            &FailedPublishes::default(),
            peer(),
            false,
            "ch1?key=k",
        )
        .await
        .unwrap();
        assert_eq!(first.slot.info().user.as_deref(), Some("studio"));
        assert_eq!(registry.publisher_count(), 1);
        let second = decide(
            &registry,
            &gate,
            &cancel,
            &FailedPublishes::default(),
            peer(),
            false,
            "ch1?key=k",
        )
        .await;
        assert_eq!(second.err().unwrap().code, CODE_PUBLISH_BAD_NAME);
        drop(first);
        assert_eq!(registry.publisher_count(), 0);
        assert!(
            decide(
                &registry,
                &gate,
                &cancel,
                &FailedPublishes::default(),
                peer(),
                false,
                "ch1?key=k"
            )
            .await
            .is_ok()
        );
    }

    #[tokio::test]
    async fn policy_refusals_map_onto_status_codes_and_get_the_query() {
        let (registry, _guard) = registry_with(Some("k"));
        let cancel = CancellationToken::new();
        let (gate, seen) = Fixed::gate(Decision::unauthorized("credentials required"));
        let r = decide(
            &registry,
            &gate,
            &cancel,
            &FailedPublishes::default(),
            peer(),
            false,
            "ch1?key=k&token=t0k&user=ann",
        )
        .await
        .err()
        .unwrap();
        assert_eq!(r.code, CODE_PUBLISH_UNAUTHORIZED);
        assert_eq!(r.description, "credentials required");
        let request = seen.1.lock().unwrap()[0].clone();
        assert_eq!(request.protocol, AccessProtocol::RtmpPublish);
        assert_eq!(request.output.as_str(), "obs");
        assert_eq!(request.token.as_deref(), Some("t0k"));
        assert_eq!(request.query_param("user"), Some("ann"));
        assert_eq!(
            request.query_param("key"),
            None,
            "the key stays with gammity"
        );
        assert_eq!(request.ip, Some("192.0.2.7".parse().unwrap()));

        let (gate, _) = Fixed::gate(Decision::forbidden("address not allowed"));
        let r = decide(
            &registry,
            &gate,
            &cancel,
            &FailedPublishes::default(),
            peer(),
            false,
            "ch1?key=k",
        )
        .await
        .err()
        .unwrap();
        assert_eq!(r.code, CODE_PUBLISH_FORBIDDEN);
    }

    #[tokio::test]
    async fn disconnect_and_server_stop_end_the_publisher() {
        let (registry, _guard) = registry_with(Some("k"));
        let (gate, _) = Fixed::gate(Decision::allow(None));
        let cancel = CancellationToken::new();
        let a = decide(
            &registry,
            &gate,
            &cancel,
            &FailedPublishes::default(),
            peer(),
            false,
            "ch1?key=k",
        )
        .await
        .unwrap();
        let id = a.slot.info().id;
        assert!(registry.disconnect(id, "closed_by_admin"));
        assert!(a.slot.cancelled().is_cancelled());
        assert_eq!(a.slot.reason(), Some("closed_by_admin"));
        assert!(!registry.disconnect(id + 100, "x"));
        drop(a);
        let b = decide(
            &registry,
            &gate,
            &cancel,
            &FailedPublishes::default(),
            peer(),
            false,
            "ch1?key=k",
        )
        .await
        .unwrap();
        cancel.cancel();
        assert!(b.slot.cancelled().is_cancelled());
    }

    #[tokio::test]
    async fn a_revoked_publisher_is_closed_by_the_recheck() {
        let (registry, _guard) = registry_with(Some("k"));
        let mut allow = Decision::allow(None);
        allow.recheck = Some(Duration::from_millis(20));
        let (gate, fixed) = Fixed::gate(allow);
        let cancel = CancellationToken::new();
        let a = decide(
            &registry,
            &gate,
            &cancel,
            &FailedPublishes::default(),
            peer(),
            false,
            "ch1?key=k",
        )
        .await
        .unwrap();
        // The policy changes its mind.
        gate.set(Arc::new(Fixed(
            Decision::forbidden("revoked"),
            Mutex::new(Vec::new()),
        )));
        drop(fixed);
        tokio::time::timeout(Duration::from_secs(2), a.slot.cancelled().cancelled())
            .await
            .unwrap();
        assert!(a.slot.reason().is_some());
    }

    #[test]
    fn query_and_names() {
        assert_eq!(
            query_pairs("key=a&token=b&x"),
            vec![
                ("key".into(), "a".into()),
                ("token".into(), "b".into()),
                ("x".into(), String::new())
            ]
        );
        assert_eq!(shown("ch\n1"), "\"ch?1\"");
        assert!(shown(&"x".repeat(200)).ends_with("...\""));
    }

    #[tokio::test]
    async fn per_address_and_global_limits() {
        // 6 connections, 3 of them in admission at most, 2 per network.
        let limits = Arc::new(Limits::new(6, 2));
        let a: IpAddr = "192.0.2.1".parse().unwrap();
        let b: IpAddr = "192.0.2.2".parse().unwrap();
        let c: IpAddr = "192.0.2.3".parse().unwrap();
        let p1 = limits.acquire(a).unwrap();
        let _p2 = limits.acquire(a).unwrap();
        assert!(limits.acquire(a).is_none(), "per address");
        let _p3 = limits.acquire(b).unwrap();
        assert!(limits.acquire(c).is_none(), "admission slots");
        drop(p1);
        assert!(limits.acquire(a).is_some());
    }

    #[tokio::test]
    async fn connections_in_admission_cannot_take_the_slots_of_admitted_publishers() {
        let limits = Arc::new(Limits::new(4, 4));
        assert_eq!(admission_slots(4), 2);
        let ip = |i: u8| IpAddr::from([198, 51, 100, i]);
        // Two publishers were admitted: their admission slots are free again.
        let admitted: Vec<ConnPermit> = (1..=2)
            .map(|i| limits.acquire(ip(i)).unwrap().admitted())
            .collect();
        // An attacker holds every admission slot ...
        let held: Vec<ConnPermit> = (10..12).map(|i| limits.acquire(ip(i)).unwrap()).collect();
        assert!(limits.acquire(ip(20)).is_none());
        // ... and a publisher that dropped reconnects once the attacker's slots time out.
        drop(admitted);
        drop(held);
        let back = limits.acquire(ip(1)).unwrap().admitted();
        assert!(limits.acquire(ip(2)).is_some());
        drop(back);
    }

    #[test]
    fn ipv6_clients_are_grouped_by_their_64() {
        let a: IpAddr = "2001:db8:1:2:aaaa::1".parse().unwrap();
        let b: IpAddr = "2001:db8:1:2:ffff:1:2:3".parse().unwrap();
        let other: IpAddr = "2001:db8:1:3::1".parse().unwrap();
        assert_eq!(network_of(a), network_of(b));
        assert_ne!(network_of(a), network_of(other));
        assert_eq!(network_of(a), "2001:db8:1:2::".parse::<IpAddr>().unwrap());
        // IPv4-mapped IPv6 counts as the IPv4 address.
        let mapped: IpAddr = "::ffff:192.0.2.9".parse().unwrap();
        assert_eq!(network_of(mapped), "192.0.2.9".parse::<IpAddr>().unwrap());
        let limits = Arc::new(Limits::new(64, 2));
        let _p1 = limits.acquire(a).unwrap();
        let _p2 = limits.acquire(b).unwrap();
        assert!(
            limits
                .acquire("2001:db8:1:2::77".parse().unwrap())
                .is_none()
        );
        assert!(limits.acquire(other).is_some());
    }

    #[tokio::test]
    async fn failed_publishes_start_a_backoff() {
        let (registry, _guard) = registry_with(Some("the-right-key-0123"));
        let (gate, _) = Fixed::gate(Decision::allow(None));
        let cancel = CancellationToken::new();
        let failures = FailedPublishes::default();
        let attacker: SocketAddr = "203.0.113.5:4000".parse().unwrap();
        // Same /32 network, another port: counted together.
        let attacker2: SocketAddr = "203.0.113.5:4001".parse().unwrap();
        for i in 0..MAX_FAILED_PUBLISHES {
            let who = if i % 2 == 0 { attacker } else { attacker2 };
            // Wrong keys and unknown names both count.
            let name = if i % 2 == 0 {
                "ch1?key=guess"
            } else {
                "other?key=x"
            };
            let r = decide(&registry, &gate, &cancel, &failures, who, false, name).await;
            assert_eq!(r.err().unwrap().code, CODE_PUBLISH_UNAUTHORIZED);
        }
        // Now even the right key is refused, the same way, without being checked.
        let r = decide(
            &registry,
            &gate,
            &cancel,
            &failures,
            attacker,
            false,
            "ch1?key=the-right-key-0123",
        )
        .await
        .err()
        .unwrap();
        assert_eq!(r.code, CODE_PUBLISH_UNAUTHORIZED);
        assert_eq!(r.description, REFUSED_DESCRIPTION);
        assert!(r.log.contains("backing off"), "{}", r.log);
        assert_eq!(failures.refused(attacker.ip()), 1);
        // Another network is not affected.
        assert!(
            decide(
                &registry,
                &gate,
                &cancel,
                &failures,
                peer(),
                false,
                "ch1?key=the-right-key-0123"
            )
            .await
            .is_ok()
        );
    }

    #[test]
    fn the_backoff_ends_with_its_window() {
        let failures = FailedPublishes::default();
        let ip: IpAddr = "203.0.113.9".parse().unwrap();
        let t0 = Instant::now();
        for i in 0..MAX_FAILED_PUBLISHES {
            assert!(!failures.blocked(ip, t0));
            assert_eq!(failures.fail(ip, t0), i + 1 == MAX_FAILED_PUBLISHES);
        }
        assert!(failures.blocked(ip, t0 + Duration::from_secs(59)));
        let later = t0 + FAILED_PUBLISH_WINDOW;
        assert!(!failures.blocked(ip, later));
        // A new window starts from scratch.
        assert!(!failures.fail(ip, later));
        assert!(!failures.blocked(ip, later));
    }

    fn registry_with_play(ready: bool) -> (RtmpRegistry, impl Sized) {
        let registry = RtmpRegistry::default();
        let guard = registry.plays().register(
            "tv",
            PlayRegistration {
                stream: StreamId::new("s1"),
                output: "rtmp-out".into(),
                ready: Arc::new(std::sync::atomic::AtomicBool::new(ready)),
            },
        );
        (registry, guard)
    }

    #[tokio::test]
    async fn a_player_is_admitted_through_the_gate_with_protocol_rtmp() {
        let (registry, _guard) = registry_with_play(true);
        let (gate, fixed) = Fixed::gate(Decision::allow(Some("ann".into())));
        let admitted = decide_play(
            &registry,
            &gate,
            &FailedPublishes::default(),
            peer(),
            "live",
            "/tv?token=abc&expires=12",
        )
        .await
        .expect("admitted");
        assert_eq!(admitted.name, "tv");
        assert_eq!(admitted.decision.user.as_deref(), Some("ann"));
        let seen = fixed.1.lock().unwrap();
        let request = &seen[0];
        assert_eq!(request.protocol, AccessProtocol::Rtmp);
        assert_eq!(request.stream.as_str(), "s1");
        assert_eq!(request.output.as_str(), "rtmp-out");
        assert_eq!(request.token.as_deref(), Some("abc"));
        assert_eq!(request.query_param("expires"), Some("12"));
        assert_eq!(request.path.as_deref(), Some("/live/tv"));
        assert_eq!(request.ip, Some("192.0.2.7".parse().unwrap()));
    }

    #[tokio::test]
    async fn every_refused_play_looks_the_same_and_failures_back_off() {
        let (registry, _guard) = registry_with_play(true);
        let (denied, _) = Fixed::gate(Decision::forbidden("country_not_allowed"));
        let (open, _) = Fixed::gate(Decision::allow(None));
        let failures = FailedPublishes::default();
        let play = |gate: &AccessGate, name: &'static str| {
            let (registry, gate) = (registry.clone(), gate.clone());
            let failures = &failures;
            async move {
                decide_play(&registry, &gate, failures, peer(), "live", name)
                    .await
                    .err()
                    .expect("refused")
            }
        };
        let unknown = play(&open, "nope?token=t").await;
        let forbidden = play(&denied, "tv?token=t").await;
        for r in [&unknown, &forbidden] {
            assert_eq!(r.code, CODE_PLAY_NOT_FOUND);
            assert_eq!(r.description, PLAY_REFUSED_DESCRIPTION);
        }
        // The log tells them apart, without the token.
        assert!(unknown.log.contains("unknown name"), "{}", unknown.log);
        assert!(
            forbidden.log.contains("country_not_allowed"),
            "{}",
            forbidden.log
        );
        assert!(!forbidden.log.contains("token"), "{}", forbidden.log);
        // After enough failures the network is refused even for a good play.
        for _ in 0..MAX_FAILED_PUBLISHES {
            let _ = play(&denied, "tv").await;
        }
        let blocked = play(&open, "tv").await;
        assert!(blocked.log.contains("backing off"), "{}", blocked.log);
        // Publishers have a counter of their own.
        assert!(
            !FailedPublishes::default().blocked(peer().ip(), Instant::now()),
            "separate counters"
        );
    }

    #[tokio::test]
    async fn a_player_is_refused_while_the_output_cannot_send_the_stream() {
        let (registry, _guard) = registry_with_play(false);
        let (gate, fixed) = Fixed::gate(Decision::allow(None));
        let failures = FailedPublishes::default();
        let r = decide_play(&registry, &gate, &failures, peer(), "live", "tv")
            .await
            .err()
            .expect("refused");
        assert_eq!(r.code, CODE_PLAY_NOT_FOUND);
        // The gate was not asked, and it is no strike against the player.
        assert!(fixed.1.lock().unwrap().is_empty());
        assert!(!failures.blocked(peer().ip(), Instant::now()));
    }
}
