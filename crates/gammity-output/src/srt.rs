//! SRT output (caller and listener) on the shared [`gammity_srt`] transport (AD-4, libsrt).
//!
//! - Caller: connects to `host:port` and pushes the stream; reconnects with exponential
//!   backoff (reset after a connection that carried data) and reports why in the status.
//! - Listener: binds `port` and serves up to `max_clients` callers at the same time. Every
//!   caller is a session in the [`SessionRegistry`] (peer address, stream id in place of a
//!   user agent), so it shows up in the API and can be closed by an administrator. Callers
//!   beyond the limit are refused during the handshake (SRT reject "overload").
//! - Access: every caller that completed the handshake is checked by the
//!   [`gammity_core::AccessGate`] of the session registry (protocol `srt`, with its peer
//!   address and stream id). libsrt's listen callback never waits for that decision: the
//!   caller's connection is accepted at the SRT level and held *pending* (it receives no data)
//!   while the decision runs in a task of its own, so neither the handshake thread nor the
//!   other peers wait for an access backend. A cached decision is there at once; otherwise
//!   the backend answers (or its `timeout_ms` expires and `on_error` applies). A refused
//!   caller is disconnected. At most [`MAX_PENDING`] callers wait for a decision at a time;
//!   further ones are disconnected right away.
//! - One bus chunk (at most 7 packets, 1316 bytes) is one SRT message. Sending never waits:
//!   when libsrt's send buffer of a peer is full the chunk is dropped for that peer and
//!   counted. A peer that keeps falling behind (3 lag episodes within 10 s, or a full buffer
//!   for 5 s; datapath rule 5) is disconnected with the reason `slow_consumer`; the other
//!   peers are not affected. A peer that stops answering is dropped by libsrt after the
//!   peer idle timeout (5 s).

use std::net::IpAddr;
use std::sync::Arc;
use std::time::{Duration, Instant};

use async_trait::async_trait;
use gammity_config::model::{SrtMode, SrtOutput};
use gammity_core::access::{AccessProtocol, AccessRequest, Decision, supervise};
use gammity_core::gate::SESSION_STOP;
use gammity_core::session::{
    REASON_CLIENT_CLOSED, REASON_SLOW_CONSUMER, REASON_STREAM_STOPPED, SessionProtocol,
};
use gammity_core::stats::Counter;
use gammity_core::{
    NewSession, Output, OutputCtx, OutputError, OutputEvent, OutputFactory, OutputId, OutputStatus,
    Session, SessionGuard, SessionRegistry, StreamId, TsChunk,
};
use gammity_srt::{
    RejectKind, Sent, SrtConnection, SrtEndpoint, SrtError, SrtLinkStats, SrtOptions, SrtRequest,
    SrtServer,
};
use tokio::task::JoinSet;
use tokio::time::MissedTickBehavior;

use crate::OutputBuildError;
use crate::http_ts::{LagTracker, SlowPolicy};
use crate::net;

/// First wait between two caller attempts.
const MIN_BACKOFF: Duration = Duration::from_millis(500);
/// Largest wait between two caller attempts.
const MAX_BACKOFF: Duration = Duration::from_secs(30);
/// How often link statistics are copied and closed peers are cleaned up.
const TICK: Duration = Duration::from_secs(1);
/// Most callers waiting for an access decision at the same time.
pub const MAX_PENDING: usize = 64;
/// Longest wait for an access decision (backends time out well before this).
const MAX_DECISION_WAIT: Duration = Duration::from_secs(65);

/// A caller whose access decision is done.
struct Decided {
    conn: SrtConnection,
    access: AccessRequest,
    decision: Decision,
}

/// Counters of an SRT output; they survive restarts of the output.
///
/// The link counters (`packets` to `send_dropped`) are summed over all connections.
#[derive(Debug, Default)]
pub struct SrtOutputStats {
    /// Connection attempts (caller).
    pub attempts: Counter,
    /// Connections established (caller) or callers accepted (listener).
    pub connections: Counter,
    /// Established connections that ended.
    pub disconnects: Counter,
    /// Callers refused by the listener (full, wrong passphrase, encryption mismatch).
    pub rejected: Counter,
    /// Handshakes that failed on the passphrase or on encryption settings.
    pub auth_failures: Counter,
    /// Peers disconnected because they could not keep up.
    pub slow_disconnects: Counter,
    /// Chunks handed to libsrt.
    pub chunks: Counter,
    /// Chunks dropped because a peer's send buffer was full (counted per peer).
    pub send_dropped: Counter,
    /// SRT data packets sent, retransmissions included.
    pub packets: Counter,
    /// Packets reported lost by the peers.
    pub lost: Counter,
    /// Packets retransmitted.
    pub retransmitted: Counter,
    /// Packets libsrt dropped because they were too late to send.
    pub dropped: Counter,
    /// Round-trip time in microseconds (gauge: the current peer in caller mode, the largest
    /// over all peers in listener mode; 0 without a peer).
    pub rtt_us: Counter,
    /// Connected peers (gauge).
    pub peers: Counter,
}

/// Creates SRT outputs from an [`SrtOutput`] of stream `stream_id`.
///
/// Keep a clone of [`SrtOutputFactory::stats`] to read the counters.
#[derive(Debug, Clone)]
pub struct SrtOutputFactory {
    cfg: SrtOutput,
    endpoint: SrtEndpoint,
    stream: StreamId,
    output: OutputId,
    sessions: SessionRegistry,
    stats: Arc<SrtOutputStats>,
}

impl SrtOutputFactory {
    /// Validates the output configuration and builds the factory. Listener sessions are
    /// recorded in `sessions`.
    pub fn new(
        stream_id: &str,
        cfg: &SrtOutput,
        sessions: SessionRegistry,
    ) -> Result<Self, OutputBuildError> {
        let endpoint = SrtEndpoint::new(cfg.mode, cfg.host.as_deref(), cfg.port)
            .map_err(|e| OutputBuildError::Invalid(e.to_string()))?;
        if cfg.mode == SrtMode::Listener
            && let Some(host) = &cfg.host
            && host
                .trim_start_matches('[')
                .trim_end_matches(']')
                .parse::<IpAddr>()
                .is_err()
        {
            return Err(OutputBuildError::Invalid(
                "SRT listener `host` must be a local IP address".into(),
            ));
        }
        if let Some(len) = cfg.pbkeylen {
            if !matches!(len, 16 | 24 | 32) {
                return Err(OutputBuildError::Invalid(
                    "pbkeylen must be 16, 24 or 32".into(),
                ));
            }
            if cfg.passphrase.is_none() {
                return Err(OutputBuildError::Invalid(
                    "pbkeylen needs a passphrase".into(),
                ));
            }
        }
        if let Some(literal) = cfg.passphrase.as_ref().and_then(|p| p.literal())
            && !(10..=79).contains(&literal.len())
        {
            return Err(OutputBuildError::Invalid(
                "SRT passphrase must be 10 to 79 bytes long".into(),
            ));
        }
        if cfg.max_clients == Some(0) {
            return Err(OutputBuildError::Invalid(
                "`max_clients` must be at least 1".into(),
            ));
        }
        Ok(Self {
            cfg: cfg.clone(),
            endpoint,
            stream: StreamId::new(stream_id),
            output: OutputId::new(&cfg.id),
            sessions,
            stats: Arc::new(SrtOutputStats::default()),
        })
    }

    /// Counters shared by every output this factory creates.
    pub fn stats(&self) -> Arc<SrtOutputStats> {
        Arc::clone(&self.stats)
    }
}

impl OutputFactory for SrtOutputFactory {
    fn create(&self) -> Result<Box<dyn Output>, OutputError> {
        // The passphrase is resolved on every (re)start, so a changed environment variable is
        // picked up at the next restart.
        let mut opts =
            SrtOptions::from_output(&self.cfg).map_err(|e| OutputError::Other(e.to_string()))?;
        opts.local_ip = local_ip(&self.cfg)?;
        Ok(Box::new(SrtOutputTask {
            factory: self.clone(),
            opts,
        }))
    }
}

/// Local address to bind: the listener's `host`, else the address of `interface`.
fn local_ip(cfg: &SrtOutput) -> Result<Option<IpAddr>, OutputError> {
    if cfg.mode == SrtMode::Listener
        && let Some(host) = &cfg.host
    {
        let host = host.trim_start_matches('[').trim_end_matches(']');
        return host
            .parse()
            .map(Some)
            .map_err(|_| OutputError::Other(format!("invalid listener address `{host}`")));
    }
    match &cfg.interface {
        Some(iface) => match iface.parse::<IpAddr>() {
            Ok(ip) => Ok(Some(ip)),
            Err(_) => Ok(Some(IpAddr::V4(net::interface_ipv4(iface)?))),
        },
        None => Ok(None),
    }
}

#[derive(Debug)]
struct SrtOutputTask {
    factory: SrtOutputFactory,
    opts: SrtOptions,
}

#[async_trait]
impl Output for SrtOutputTask {
    async fn run(self: Box<Self>, ctx: OutputCtx) -> Result<(), OutputError> {
        match self.factory.endpoint.clone() {
            SrtEndpoint::Caller { .. } => self.run_caller(ctx).await,
            SrtEndpoint::Listener { port } => self.run_listener(port, ctx).await,
        }
    }
}

/// How the caller's connection ended.
enum CallerEnd {
    /// Cancelled or the stream stopped: the output ends.
    Stop,
    /// The connection was lost; `carried` tells whether it delivered data.
    Lost { reason: String, carried: bool },
    /// The send gate stayed closed for [`SESSION_STOP`]: the session was ended on purpose.
    Gated,
}

impl SrtOutputTask {
    async fn run_caller(&self, mut ctx: OutputCtx) -> Result<(), OutputError> {
        let stats = &self.factory.stats;
        let remote = self.factory.endpoint.remote().unwrap_or_default();
        let mut delay = MIN_BACKOFF;
        let mut repeated = gammity_core::repeat::RepeatedFailure::new();
        loop {
            // Call only while the send gate is open (task 15.7): a node waiting for its
            // cluster fence never holds a second session at a single-caller destination.
            if !ctx.may_send() {
                ctx.set_status(OutputStatus::Idle);
                let gate = ctx.gate.clone();
                loop {
                    tokio::select! {
                        biased;
                        () = gate.opened() => break,
                        ev = ctx.next() => if matches!(ev, OutputEvent::Closed | OutputEvent::Cancelled) {
                            return Ok(());
                        },
                    }
                }
            }
            ctx.set_status(OutputStatus::Starting);
            stats.attempts.inc();
            let attempt = tokio::select! {
                biased;
                () = ctx.cancel.cancelled() => return Ok(()),
                r = gammity_srt::connect(&remote, &self.opts) => r,
            };
            let reason = match attempt {
                Ok(conn) => {
                    tracing::info!(stream = %ctx.stream_id, output = %ctx.output_id, "SRT output connected to {}", conn.peer());
                    stats.connections.inc();
                    stats.peers.set(1);
                    ctx.set_status(OutputStatus::Running);
                    let end = self.push(&conn, &mut ctx).await;
                    stats.peers.set(0);
                    stats.rtt_us.set(0);
                    match end {
                        CallerEnd::Stop => return Ok(()),
                        CallerEnd::Gated => {
                            tracing::info!(stream = %ctx.stream_id, output = %ctx.output_id, "SRT output to {remote} closed: the cluster fence closed its gate");
                            continue;
                        }
                        CallerEnd::Lost { reason, carried } => {
                            stats.disconnects.inc();
                            if carried {
                                delay = MIN_BACKOFF;
                                repeated.clear();
                            }
                            reason
                        }
                    }
                }
                Err(e) => {
                    if matches!(&e, SrtError::Rejected(kind) if kind.is_auth()) {
                        stats.auth_failures.inc();
                    }
                    e.to_string()
                }
            };
            if repeated.is_new(&reason) {
                tracing::warn!(stream = %ctx.stream_id, output = %ctx.output_id, "SRT output to {remote} lost ({reason}), retrying in {delay:?}");
            } else {
                tracing::debug!(stream = %ctx.stream_id, output = %ctx.output_id, "SRT output to {remote} still unavailable ({reason}), retrying in {delay:?}");
            }
            ctx.set_status(OutputStatus::Failed { reason });
            // Chunks that arrive while we wait are of no use: skip them, but notice a stop.
            let wait = tokio::time::sleep(delay);
            tokio::pin!(wait);
            loop {
                tokio::select! {
                    biased;
                    () = &mut wait => break,
                    ev = ctx.next() => if matches!(ev, OutputEvent::Closed | OutputEvent::Cancelled) {
                        return Ok(());
                    },
                }
            }
            delay = (delay * 2).min(MAX_BACKOFF);
        }
    }

    /// Pushes the stream into one caller connection until it ends.
    async fn push(&self, conn: &SrtConnection, ctx: &mut OutputCtx) -> CallerEnd {
        let stats = &self.factory.stats;
        let mut lag = LagTracker::new(SlowPolicy::default());
        let mut link = LinkSync::default();
        let mut carried = false;
        let mut tick = tokio::time::interval(TICK);
        tick.set_missed_tick_behavior(MissedTickBehavior::Delay);
        let gate = ctx.gate.clone();
        // Made once: the other branches of the loop must not restart its clock.
        let gated = gate.closed_for(SESSION_STOP);
        tokio::pin!(gated);
        let end = loop {
            tokio::select! {
                biased;
                () = conn.closed() => break CallerEnd::Lost { reason: "connection closed".into(), carried },
                // Closed longer than the stop budget: end the session (what libsrt still
                // holds would otherwise be sent, and the destination keeps this caller).
                () = &mut gated => break CallerEnd::Gated,
                ev = ctx.next() => match ev {
                    OutputEvent::Chunk(_) if !gate.is_open() => {}
                    OutputEvent::Chunk(chunk) => match send(conn, &chunk, stats) {
                        Ok(Sent::Queued) => {
                            carried = true;
                            lag.on_delivered();
                        }
                        Ok(Sent::Dropped) => {
                            if lag.on_full(Instant::now()) {
                                stats.slow_disconnects.inc();
                                break CallerEnd::Lost { reason: "peer too slow (send buffer full)".into(), carried };
                            }
                        }
                        Err(e) => break CallerEnd::Lost { reason: e.to_string(), carried },
                    },
                    // The output task itself fell behind the bus; nothing to repair.
                    OutputEvent::Lagged(_) => {}
                    OutputEvent::Closed | OutputEvent::Cancelled => break CallerEnd::Stop,
                },
                _ = tick.tick() => {
                    link.sync(conn.stats(), stats);
                    stats.rtt_us.set(link.rtt_us());
                }
            }
        };
        link.sync(conn.stats(), stats);
        end
    }

    async fn run_listener(&self, port: u16, mut ctx: OutputCtx) -> Result<(), OutputError> {
        let f = &self.factory;
        let stats = &f.stats;
        ctx.set_status(OutputStatus::Starting);
        let max = f.cfg.max_clients.map(|n| n as usize);
        let mut server = SrtServer::bind(port, &self.opts, max)
            .await
            .map_err(|e| OutputError::Other(format!("cannot listen on SRT port {port}: {e}")))?;
        tracing::info!(stream = %ctx.stream_id, output = %ctx.output_id, "SRT output listening on {}", server.local_addr());
        ctx.set_status(OutputStatus::Running);
        let mut peers: Vec<Peer> = Vec::new();
        // Callers waiting for their access decision; dropping the set disconnects them.
        let mut pending: JoinSet<Decided> = JoinSet::new();
        let mut tick = tokio::time::interval(TICK);
        tick.set_missed_tick_behavior(MissedTickBehavior::Delay);
        let reason = loop {
            tokio::select! {
                biased;
                request = server.next_request() => match request {
                    Some(request) => self.admit(request, &mut pending, &ctx).await,
                    None => break Err(OutputError::Other("SRT listener stopped".into())),
                },
                Some(decided) = pending.join_next(), if !pending.is_empty() => {
                    if let Ok(decided) = decided {
                        self.open_peer(decided, &mut peers, &ctx);
                    }
                }
                ev = ctx.next() => match ev {
                    OutputEvent::Chunk(chunk) => {
                        let now = Instant::now();
                        peers.retain_mut(|p| p.deliver(&chunk, now, stats));
                    }
                    OutputEvent::Lagged(n) => {
                        let now = Instant::now();
                        peers.retain_mut(|p| p.bus_lag(n, now, stats));
                    }
                    OutputEvent::Closed | OutputEvent::Cancelled => break Ok(()),
                },
                _ = tick.tick() => {
                    peers.retain_mut(|p| p.check(stats));
                    let rtt = peers.iter().map(|p| p.link.rtt_us()).max().unwrap_or(0);
                    stats.rtt_us.set(rtt);
                    stats.peers.set(peers.len() as u64);
                }
            }
        };
        for mut p in peers {
            p.end(REASON_STREAM_STOPPED, stats);
        }
        stats.peers.set(0);
        stats.rtt_us.set(0);
        reason
    }

    /// Takes a caller that completed the handshake and starts its access decision (see the
    /// module docs), or counts a caller that libsrt refused.
    async fn admit(&self, request: SrtRequest, pending: &mut JoinSet<Decided>, ctx: &OutputCtx) {
        let f = &self.factory;
        let stats = &f.stats;
        let peer = request.peer();
        let stream_id = request.stream_id();
        if request.check().is_ok() && pending.len() >= MAX_PENDING {
            stats.rejected.inc();
            tracing::warn!(stream = %ctx.stream_id, output = %ctx.output_id, "SRT caller {peer} refused: too many callers waiting for an access decision");
            request.reject(RejectKind::Busy).await;
            return;
        }
        let conn = match request.accept().await {
            Ok(conn) => conn,
            Err(SrtError::Rejected(kind)) => {
                stats.rejected.inc();
                if kind.is_auth() {
                    stats.auth_failures.inc();
                }
                tracing::warn!(stream = %ctx.stream_id, output = %ctx.output_id, "SRT caller {peer} refused: {kind}");
                return;
            }
            Err(e) => {
                tracing::warn!(stream = %ctx.stream_id, output = %ctx.output_id, "SRT caller {peer}: {e}");
                return;
            }
        };
        let mut access =
            AccessRequest::new(f.stream.clone(), f.output.clone(), AccessProtocol::Srt)
                .with_srt_streamid(stream_id);
        access.ip = Some(peer.ip().to_canonical());
        let gate = f.sessions.access().clone();
        pending.spawn(async move {
            let decision = tokio::time::timeout(MAX_DECISION_WAIT, gate.decide(&access))
                .await
                .unwrap_or_else(|_| Decision::forbidden("access decision timed out"));
            Decided {
                conn,
                access,
                decision,
            }
        });
    }

    /// Opens a session for a caller whose access was decided, or disconnects a refused one.
    fn open_peer(&self, decided: Decided, peers: &mut Vec<Peer>, ctx: &OutputCtx) {
        let f = &self.factory;
        let stats = &f.stats;
        let Decided {
            conn,
            access,
            decision,
        } = decided;
        let peer = conn.peer();
        if !decision.allow {
            stats.rejected.inc();
            let reason = decision.reason.as_deref().unwrap_or("access denied");
            tracing::warn!(stream = %ctx.stream_id, output = %ctx.output_id, "SRT caller {peer} refused by the access policy: {reason}");
            // Dropping the connection disconnects the caller.
            drop(conn);
            return;
        }
        let stream_id = access.srt_streamid.clone();
        let opened = f.sessions.open(
            NewSession {
                stream: f.stream.clone(),
                output: f.output.clone(),
                remote: Some(peer),
                user_agent: None,
                protocol: SessionProtocol::Srt,
                // The `s` field of an access-control stream id is a token or password.
                peer_info: stream_id.map(|id| {
                    format!(
                        "streamid={}",
                        gammity_core::access::redact_srt_streamid(&id)
                    )
                }),
                user: decision.user.clone(),
                query: Vec::new(),
                parent_cancel: ctx.cancel.clone(),
            },
            f.cfg.max_clients.map(|n| n as usize),
        );
        match opened {
            Ok(guard) => {
                stats.connections.inc();
                supervise(f.sessions.access(), &access, &decision, guard.session());
                tracing::info!(stream = %ctx.stream_id, output = %ctx.output_id, "SRT caller {peer} connected");
                peers.push(Peer {
                    session: Arc::clone(guard.session()),
                    _guard: guard,
                    conn,
                    lag: LagTracker::new(SlowPolicy::default()),
                    link: LinkSync::default(),
                });
            }
            Err(e) => {
                stats.rejected.inc();
                tracing::warn!(stream = %ctx.stream_id, output = %ctx.output_id, "SRT caller {peer} refused: {e}");
            }
        }
    }
}

fn send(conn: &SrtConnection, chunk: &TsChunk, stats: &SrtOutputStats) -> Result<Sent, SrtError> {
    let sent = conn.send(chunk.data())?;
    match sent {
        Sent::Queued => stats.chunks.inc(),
        Sent::Dropped => stats.send_dropped.inc(),
    }
    Ok(sent)
}

/// One caller of the listener.
struct Peer {
    conn: SrtConnection,
    session: Arc<Session>,
    // Keeps the session registered; dropping it removes the session.
    _guard: SessionGuard,
    lag: LagTracker,
    link: LinkSync,
}

impl Peer {
    /// Sends one chunk; returns false when the peer must go.
    fn deliver(&mut self, chunk: &TsChunk, now: Instant, stats: &SrtOutputStats) -> bool {
        if self.session.is_closed() {
            self.end(REASON_CLIENT_CLOSED, stats);
            return false;
        }
        match send(&self.conn, chunk, stats) {
            Ok(Sent::Queued) => {
                self.session.bytes_sent.add(chunk.len() as u64);
                self.session.chunks_sent.inc();
                self.lag.on_delivered();
                true
            }
            Ok(Sent::Dropped) => {
                self.session.dropped_chunks.inc();
                if self.lag.on_full(now) {
                    self.slow(stats);
                    false
                } else {
                    true
                }
            }
            Err(_) => {
                self.end(REASON_CLIENT_CLOSED, stats);
                false
            }
        }
    }

    /// The output missed `n` chunks on the bus; they are missing for every peer.
    fn bus_lag(&mut self, n: u64, now: Instant, stats: &SrtOutputStats) -> bool {
        self.session.dropped_chunks.add(n);
        if self.lag.on_bus_lag(now) {
            self.slow(stats);
            false
        } else {
            true
        }
    }

    /// Periodic check: statistics, closed by an administrator, connection gone.
    fn check(&mut self, stats: &SrtOutputStats) -> bool {
        self.link.sync(self.conn.stats(), stats);
        if self.session.is_closed() || self.conn.is_broken() {
            self.end(REASON_CLIENT_CLOSED, stats);
            return false;
        }
        true
    }

    fn slow(&mut self, stats: &SrtOutputStats) {
        self.session.lag_events.inc();
        stats.slow_disconnects.inc();
        tracing::warn!(session = %self.session.id(), "SRT caller {} too slow, disconnecting", self.conn.peer());
        self.end(REASON_SLOW_CONSUMER, stats);
    }

    /// Closes the session (the first reason wins) and counts the disconnect.
    fn end(&mut self, reason: &str, stats: &SrtOutputStats) {
        self.link.sync(self.conn.stats(), stats);
        self.session.close(reason);
        stats.disconnects.inc();
    }
}

/// Copies the cumulative link statistics of one connection into [`SrtOutputStats`] as deltas.
#[derive(Debug, Default)]
struct LinkSync {
    last: SrtLinkStats,
}

impl LinkSync {
    fn sync(&mut self, now: Option<SrtLinkStats>, stats: &SrtOutputStats) {
        let Some(now) = now else { return };
        let last = &self.last;
        stats
            .packets
            .add(now.tx_packets.saturating_sub(last.tx_packets));
        stats.lost.add(now.tx_lost.saturating_sub(last.tx_lost));
        stats
            .retransmitted
            .add(now.tx_retransmitted.saturating_sub(last.tx_retransmitted));
        stats
            .dropped
            .add(now.tx_dropped.saturating_sub(last.tx_dropped));
        self.last = now;
    }

    fn rtt_us(&self) -> u64 {
        self.last
            .rtt
            .map_or(0, |rtt| u64::try_from(rtt.as_micros()).unwrap_or(u64::MAX))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[allow(clippy::needless_pass_by_value)]
    fn cfg(v: serde_json::Value) -> SrtOutput {
        let mut base = serde_json::json!({ "id": "o", "mode": "listener", "port": 9000 });
        for (k, val) in v.as_object().into_iter().flatten() {
            base[k] = val.clone();
        }
        serde_json::from_value(base).unwrap()
    }

    fn build(v: serde_json::Value) -> Result<SrtOutputFactory, OutputBuildError> {
        SrtOutputFactory::new("s", &cfg(v), SessionRegistry::new())
    }

    #[test]
    fn validates_config() {
        assert!(build(serde_json::json!({})).is_ok());
        assert!(build(serde_json::json!({"mode": "caller", "host": "example.net"})).is_ok());
        assert!(build(serde_json::json!({"mode": "caller"})).is_err());
        assert!(build(serde_json::json!({"port": 0})).is_err());
        assert!(build(serde_json::json!({"host": "not-an-ip"})).is_err());
        assert!(build(serde_json::json!({"pbkeylen": 16})).is_err());
        assert!(build(serde_json::json!({"passphrase": "short"})).is_err());
        assert!(build(serde_json::json!({"max_clients": 0})).is_err());
    }
}
