//! [`RtmpServer`]: accepts RTMP (and RTMPS) publishers and hands them to the listener inputs
//! (AD-23).
//!
//! The server is an unauthenticated TCP surface until `publish`, so it is bounded:
//! at most `max_connections` connections, at most `max_connections_per_ip` per client
//! address, [`ADMISSION_TIMEOUT`] to finish the (TLS and RTMP) handshake, `connect` and
//! `publish`, and the message and chunk size limits of `gammity-rtmp`.
//!
//! Admission of a `publish`, first refusal wins:
//!
//! 1. the application of `connect` must be `rtmp.app`;
//! 2. the publish name (the stream name without its query) must be registered by a running
//!    listener input ([`RtmpRegistry`]), else `NetStream.Publish.BadName`;
//! 3. the input's `key` (when set) must equal the `key` query parameter, compared in
//!    constant time, else `NetStream.Publish.Unauthorized`;
//! 4. the publish policy decides through the [`AccessGate`] with protocol `rtmp_publish`
//!    (the request's output is the input id, its query the stream name's query without
//!    `key`, its token the `token` parameter): a 401 refusal is
//!    `NetStream.Publish.Unauthorized`, a 403 refusal [`CODE_PUBLISH_FORBIDDEN`];
//! 5. one publisher per name: a second one gets `NetStream.Publish.BadName` while the first
//!    is connected.
//!
//! An admitted publisher is handed to the source of its input, which serves it from then on;
//! re-checks and `max_duration` of the decision apply to it ([`supervise_with`]). Stopping
//! the server disconnects the publishers that came in through it.

use std::collections::HashMap;
use std::net::{IpAddr, SocketAddr};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use gammity_core::access::{AccessGate, AccessProtocol, AccessRequest, DenyKind, supervise_with};
use gammity_core::{OutputId, TaskTracker};
use gammity_rtmp::session::{CODE_PUBLISH_BAD_NAME, CODE_PUBLISH_UNAUTHORIZED};
use gammity_rtmp::url::{percent_decode, split_stream_name};
use gammity_rtmp::{ServerConfig, ServerSession, SessionEvent};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::{OwnedSemaphorePermit, Semaphore, mpsc};
use tokio_rustls::TlsAcceptor;
use tokio_util::sync::CancellationToken;

use super::registry::{ClaimError, NewPublisher, PublisherSlot};
use super::{Publisher, RtmpIo, RtmpListenerStatus, RtmpRegistry, ct_eq};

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
    global: Arc<Semaphore>,
    per_ip: Mutex<HashMap<IpAddr, usize>>,
    max_per_ip: usize,
}

impl Limits {
    fn acquire(self: &Arc<Self>, ip: IpAddr) -> Option<ConnPermit> {
        let ip = ip.to_canonical();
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

/// One connection's share of the limits; released when dropped.
#[derive(Debug)]
pub(crate) struct ConnPermit {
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
        let limits = Arc::new(Limits {
            global: Arc::new(Semaphore::new(config.max_connections.max(1))),
            per_ip: Mutex::new(HashMap::new()),
            max_per_ip: config.max_connections_per_ip.max(1),
        });
        let shared = Arc::new(Shared {
            app: config.app.clone(),
            registry: registry.clone(),
            gate,
            cancel: cancel.clone(),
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
                                    _permit: permit,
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
                            if refusal.code != CODE_PUBLISH_BAD_NAME || refusal.busy {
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
    /// The name is taken by another publisher (worth an info line, unlike an unknown name).
    pub(crate) busy: bool,
}

impl Refusal {
    fn new(code: &'static str, description: impl Into<String>, log: String) -> Self {
        Self {
            code,
            description: description.into(),
            log,
            busy: false,
        }
    }
}

/// The admission of a `publish` of `raw_name` (name plus query); see the module docs.
pub(crate) async fn decide(
    registry: &RtmpRegistry,
    gate: &AccessGate,
    cancel: &CancellationToken,
    peer: SocketAddr,
    tls: bool,
    raw_name: &str,
) -> Result<Admitted, Refusal> {
    let (name, query) = split_stream_name(raw_name);
    let name = name.trim_matches('/');
    let shown_name = shown(name);
    let Some(target) = registry.lookup(name) else {
        return Err(Refusal::new(
            CODE_PUBLISH_BAD_NAME,
            "unknown stream name",
            format!("publish to unknown name {shown_name} refused"),
        ));
    };
    let pairs = query_pairs(query.unwrap_or(""));
    if let Some(secret) = &target.key {
        let Ok(expected) = secret.resolve() else {
            tracing::warn!(
                stream = %target.stream,
                input = %target.input,
                "the RTMP stream key cannot be resolved; refusing publishers"
            );
            return Err(Refusal::new(
                CODE_PUBLISH_UNAUTHORIZED,
                "stream key not configured",
                format!("publish to {shown_name} refused: the stream key cannot be resolved"),
            ));
        };
        // The key as sent and percent-decoded: an encoder may or may not encode a `+` or
        // `/` of the key.
        let matches = pairs
            .iter()
            .find(|(k, _)| k == "key")
            .is_some_and(|(_, raw)| {
                let decoded = percent_decode(raw);
                let as_sent = ct_eq(raw.as_bytes(), expected.as_bytes());
                let as_decoded = ct_eq(decoded.as_bytes(), expected.as_bytes());
                as_sent | as_decoded
            });
        if !matches {
            return Err(Refusal::new(
                CODE_PUBLISH_UNAUTHORIZED,
                "invalid stream key",
                format!("publish to {shown_name} refused: wrong or missing stream key"),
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
            DenyKind::Forbidden => CODE_PUBLISH_FORBIDDEN,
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
                busy: true,
                ..Refusal::new(
                    CODE_PUBLISH_BAD_NAME,
                    "another publisher is connected",
                    format!("publish to {shown_name} refused: another publisher is connected"),
                )
            },
            ClaimError::Unknown => Refusal::new(
                CODE_PUBLISH_BAD_NAME,
                "unknown stream name",
                format!("publish to {shown_name} refused: the input stopped"),
            ),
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
                match decide(&registry, &gate, &cancel, peer(), false, name).await {
                    Ok(_) => panic!("{name} admitted"),
                    Err(r) => r,
                }
            }
        };
        let r = refuse("nope?key=k3y-secret").await;
        assert_eq!(r.code, CODE_PUBLISH_BAD_NAME);
        let r = refuse("ch1").await;
        assert_eq!(r.code, CODE_PUBLISH_UNAUTHORIZED);
        let r = refuse("ch1?key=bad-guess").await;
        assert_eq!(r.code, CODE_PUBLISH_UNAUTHORIZED);
        // Neither key appears in the log text.
        assert!(
            !r.log.contains("bad-guess") && !r.log.contains("k3y"),
            "{}",
            r.log
        );
        // Percent-encoded keys are decoded; a literal `+` works as sent.
        let (registry, _guard) = registry_with(Some("a b+c"));
        for sent in ["ch1?key=a%20b%2Bc", "ch1?key=a b+c"] {
            let admitted = decide(&registry, &gate, &cancel, peer(), false, sent).await;
            assert!(admitted.is_ok(), "{sent}");
        }
    }

    #[tokio::test]
    async fn a_second_publisher_is_refused_while_the_first_is_connected() {
        let (registry, _guard) = registry_with(Some("k"));
        let (gate, _) = Fixed::gate(Decision::allow(Some("studio".into())));
        let cancel = CancellationToken::new();
        let first = decide(&registry, &gate, &cancel, peer(), false, "ch1?key=k")
            .await
            .unwrap();
        assert_eq!(first.slot.info().user.as_deref(), Some("studio"));
        assert_eq!(registry.publisher_count(), 1);
        let second = decide(&registry, &gate, &cancel, peer(), false, "ch1?key=k").await;
        assert_eq!(second.err().unwrap().code, CODE_PUBLISH_BAD_NAME);
        drop(first);
        assert_eq!(registry.publisher_count(), 0);
        assert!(
            decide(&registry, &gate, &cancel, peer(), false, "ch1?key=k")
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
        let r = decide(&registry, &gate, &cancel, peer(), false, "ch1?key=k")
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
        let a = decide(&registry, &gate, &cancel, peer(), false, "ch1?key=k")
            .await
            .unwrap();
        let id = a.slot.info().id;
        assert!(registry.disconnect(id, "closed_by_admin"));
        assert!(a.slot.cancelled().is_cancelled());
        assert_eq!(a.slot.reason(), Some("closed_by_admin"));
        assert!(!registry.disconnect(id + 100, "x"));
        drop(a);
        let b = decide(&registry, &gate, &cancel, peer(), false, "ch1?key=k")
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
        let a = decide(&registry, &gate, &cancel, peer(), false, "ch1?key=k")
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
        let limits = Arc::new(Limits {
            global: Arc::new(Semaphore::new(3)),
            per_ip: Mutex::new(HashMap::new()),
            max_per_ip: 2,
        });
        let a: IpAddr = "192.0.2.1".parse().unwrap();
        let b: IpAddr = "192.0.2.2".parse().unwrap();
        let p1 = limits.acquire(a).unwrap();
        let _p2 = limits.acquire(a).unwrap();
        assert!(limits.acquire(a).is_none(), "per address");
        let _p3 = limits.acquire(b).unwrap();
        assert!(limits.acquire(b).is_none(), "global");
        drop(p1);
        assert!(limits.acquire(a).is_some());
    }
}
