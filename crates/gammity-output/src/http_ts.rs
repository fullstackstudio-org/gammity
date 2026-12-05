//! HTTP-TS output: MPEG-TS over HTTP for players such as VLC, ffmpeg and set-top boxes.
//!
//! This output does not listen itself. While it runs it registers a [`PlayEndpoint`] (a URL
//! path bound to this stream and output) in the shared [`PlayRegistry`]; the play router in
//! `gammity-api` looks the path up and calls [`PlayEndpoint::open_client`] for every request.
//!
//! Per client there is a session in the core `SessionRegistry` and a small pump task that
//! subscribes to the stream bus and feeds a bounded queue read by the HTTP response body. The
//! pump never waits for the client: when the queue is full the chunk is dropped, so one
//! stalled client cannot hold up the bus or any other client (datapath rule 5). A client that
//! keeps falling behind is closed with the reason `slow_consumer`.
//!
//! With `subtitles.insert` the clients cannot read the stream bus: the output then reads its
//! own bus (the stream through the output's `filter`), passes it through a
//! [`SubtitleInserter`] and publishes the result on a bus of its own, with a PAT/PMT snapshot
//! of its own for late joiners. The clients (and the shared hub) read that bus instead. Without
//! inserts nothing of this exists and the clients read the stream bus directly.

use std::collections::{HashMap, VecDeque};
use std::sync::{Arc, RwLock};
use std::task::{Context, Poll};
use std::time::{Duration, Instant};

use async_trait::async_trait;
use bytes::Bytes;
use gammity_config::model::{HttpTsOutput, SubtitleInsert};
use gammity_core::bus::{BusTx, STREAM_BUS_CAPACITY};
use gammity_core::psi_snapshot::PsiTracker;
use gammity_core::session::{REASON_CLIENT_CLOSED, REASON_SLOW_CONSUMER, REASON_STREAM_STOPPED};
use gammity_core::stats::OutputStats;
use gammity_core::{
    CaptureFeed, ComponentFilter, FilterState, NewSession, Output, OutputCtx, OutputError,
    OutputFactory, OutputId, OutputStatus, PsiSnapshot, RecvError, Session, SessionError,
    SessionProtocol, SessionRegistry, StreamBusTx, StreamId, TsChunk,
};
use gammity_ts::packet::TS_PACKET_SIZE;
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;

use crate::OutputBuildError;
use crate::dash::DashRegistry;
use crate::fanout::{self, ClientQueue, HubSlot, Piece};
use crate::hls::{HlsKeys, HlsRegistry};
use crate::icecast::IcecastRegistry;
use crate::preview::PreviewRegistry;
use crate::push::PushRegistry;
use crate::subtitle_insert::{InsertSpec, SubtitleInserter};

/// Default per-client queue, in KiB (`client_buffer_kb`).
pub const DEFAULT_CLIENT_BUFFER_KB: u32 = 1024;
/// Default URL path template; `{id}` is the stream id.
pub const DEFAULT_PATH: &str = "/play/{id}";
/// When a client counts as too slow.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct SlowPolicy {
    /// A client that falls behind this many separate times within `window` is closed.
    pub episodes: usize,
    /// See `episodes`.
    pub window: Duration,
    /// A client whose queue stays full for this long without draining is closed.
    pub stall: Duration,
}

impl Default for SlowPolicy {
    /// Datapath rule 5: 3 lags within 10 s; plus a 5 s stall limit.
    fn default() -> Self {
        Self {
            episodes: 3,
            window: Duration::from_secs(10),
            stall: Duration::from_secs(5),
        }
    }
}
/// Bytes per chunk used to size the queue (7 packets).
const CHUNK_BYTES: usize = 7 * TS_PACKET_SIZE;

/// Decides when a client is too slow: 3 lag episodes within 10 s, or a queue that stays full
/// for 5 s. An episode is a run of dropped chunks (or one bus `Lagged`), so a long stall is
/// one episode and the stall limit catches it.
#[derive(Debug, Default)]
pub(crate) struct LagTracker {
    policy: SlowPolicy,
    episodes: VecDeque<Instant>,
    full_since: Option<Instant>,
}

impl LagTracker {
    pub(crate) fn new(policy: SlowPolicy) -> Self {
        Self {
            policy,
            ..Self::default()
        }
    }

    /// The queue accepted a chunk: the client is keeping up again.
    pub(crate) fn on_delivered(&mut self) {
        self.full_since = None;
    }

    /// The queue was full and a chunk was dropped. Returns true when the client is too slow.
    pub(crate) fn on_full(&mut self, now: Instant) -> bool {
        let since = match self.full_since {
            Some(t) => t,
            None => {
                self.full_since = Some(now);
                if self.record_episode(now) {
                    return true;
                }
                now
            }
        };
        now.saturating_duration_since(since) >= self.policy.stall
    }

    /// The pump itself missed chunks on the bus. Returns true when the client is too slow.
    pub(crate) fn on_bus_lag(&mut self, now: Instant) -> bool {
        self.record_episode(now)
    }

    fn record_episode(&mut self, now: Instant) -> bool {
        self.episodes.push_back(now);
        while self
            .episodes
            .front()
            .is_some_and(|t| now.saturating_duration_since(*t) > self.policy.window)
        {
            self.episodes.pop_front();
        }
        self.episodes.len() >= self.policy.episodes
    }
}

/// A URL path served by one running HTTP-TS output.
#[derive(Debug)]
pub struct PlayEndpoint {
    path: String,
    stream: StreamId,
    output: OutputId,
    max_clients: Option<usize>,
    queue_chunks: usize,
    slow: SlowPolicy,
    /// The output's component filter: every client reads the stream through it.
    filter: Option<Arc<ComponentFilter>>,
    cancel: CancellationToken,
    stats: Arc<OutputStats>,
    /// The shared reader of the stream bus for all clients (see [`crate::fanout`]).
    hub: Arc<HubSlot>,
    /// The stream the clients read when it is not the stream bus (`subtitles.insert`).
    derived: Option<Derived>,
}

/// The output's own stream, read by its clients instead of the stream bus: the stream after
/// the output's `filter` and subtitle insertion, with its own PAT/PMT snapshot.
#[derive(Debug, Clone)]
struct Derived {
    bus: StreamBusTx,
    psi: Arc<PsiSnapshot>,
}

/// What the router knows about a connecting client.
#[derive(Debug, Clone, Default)]
pub struct ClientRequest {
    /// Client address, after proxy handling.
    pub remote: Option<std::net::SocketAddr>,
    /// `User-Agent` header.
    pub user_agent: Option<String>,
    /// The authenticated user, if the access policy knows one.
    pub user: Option<String>,
    /// Query parameters, already sanitised (see `gammity_core::session::sanitize_query`).
    pub query: Vec<(String, String)>,
    /// The tracks this client asked for (`?tracks=`, see [`crate::tracks`]); applied after the
    /// output's own filter, so its indexes count over the programme the output sends.
    pub filter: Option<Arc<ComponentFilter>>,
}

impl PlayEndpoint {
    /// The URL path (no query).
    pub fn path(&self) -> &str {
        &self.path
    }

    /// The stream this endpoint serves.
    pub fn stream(&self) -> &StreamId {
        &self.stream
    }

    /// The output that owns this endpoint.
    pub fn output(&self) -> &OutputId {
        &self.output
    }

    /// Client limit, if any.
    pub fn max_clients(&self) -> Option<usize> {
        self.max_clients
    }

    /// Opens a session for a new client and starts feeding it from `bus`, beginning with the
    /// stream's current PAT/PMT (`psi`). An output with subtitle inserts feeds its clients from
    /// its own stream instead and ignores `bus` and `psi`. Fails with [`SessionError::Full`]
    /// when `max_clients` is reached (answer 503).
    ///
    /// Must be called inside a tokio runtime.
    pub fn open_client(
        &self,
        sessions: &SessionRegistry,
        bus: &StreamBusTx,
        psi: &PsiSnapshot,
        request: ClientRequest,
    ) -> Result<ClientStream, SessionError> {
        let (bus, psi, out_filter) = match &self.derived {
            // The output's `filter` was applied before the insertion (so it never removes an
            // inserted PID); only the client's own selection is left.
            Some(d) => (&d.bus, &*d.psi, None),
            None => (bus, psi, self.filter.as_ref()),
        };
        let filter = match (out_filter, request.filter) {
            // The selection reads what the output sends: `a1` is the first audio stream of the
            // programme after the output's own `filter`, as in the HLS segments of that output.
            (Some(out), Some(asked)) => Some(Arc::new(ComponentFilter::clone(out).then(asked))),
            (Some(out), None) => Some(Arc::clone(out)),
            (None, asked) => asked,
        };
        let guard = sessions.open(
            NewSession {
                stream: self.stream.clone(),
                output: self.output.clone(),
                remote: request.remote,
                user_agent: request.user_agent,
                protocol: SessionProtocol::HttpTs,
                peer_info: None,
                user: request.user,
                query: request.query,
                parent_cancel: self.cancel.clone(),
            },
            self.max_clients,
        )?;
        let session = Arc::clone(guard.session());
        let observer = SessionFeed {
            guard,
            stats: Arc::clone(&self.stats),
        };
        let queue = if self.hub.window().is_zero() {
            // `settings.http_flush_ms: 0`: the client reads the stream bus itself, every
            // chunk at once, with a queue counted in chunks (the behaviour before the hub).
            Queue::Direct(spawn_feed(
                bus,
                psi,
                self.queue_chunks,
                self.slow,
                filter,
                observer,
            ))
        } else {
            // Join the hub before reading the snapshot: anything published after the
            // snapshot then reaches the client (a repeated PSI packet is harmless, a missing
            // one is not).
            let join = self.hub.join(bus, &self.cancel);
            Queue::Hub(fanout::spawn_client(
                join,
                psi,
                self.queue_chunks * CHUNK_BYTES,
                self.slow,
                filter,
                observer,
            ))
        };
        Ok(ClientStream {
            queue,
            session,
            stats: Arc::clone(&self.stats),
        })
    }
}

/// What a TS feed (one reader of a stream bus, see [`feed`]) reports while it runs. The
/// feed itself never waits for its reader; the observer only counts and closes.
pub trait FeedObserver: Send + 'static {
    /// Ends the feed when cancelled.
    fn cancel_token(&self) -> &CancellationToken;
    /// `n` chunks were dropped: the reader was behind, or the feed itself missed chunks on
    /// the bus.
    fn dropped(&self, n: u64);
    /// The reader is too slow: the feed ends with [`REASON_SLOW_CONSUMER`] right after.
    fn lag_event(&self);
    /// The feed ended for `reason` ([`REASON_CLIENT_CLOSED`], [`REASON_STREAM_STOPPED`] or
    /// [`REASON_SLOW_CONSUMER`]); not called when it was cancelled.
    fn closed(&self, reason: &'static str);
}

/// Queue length (chunks) of a reader with a buffer of `buffer_kb` KiB.
#[must_use]
pub fn queue_chunks(buffer_kb: u32) -> usize {
    (buffer_kb as usize * 1024 / CHUNK_BYTES).clamp(16, 1 << 16)
}

/// Feeds one reader from `bus` with the slow-consumer rule of the HTTP-TS output (datapath
/// rule 5): it starts with the stream's current PAT/PMT, never waits for the reader (a full
/// queue drops the chunk) and ends with [`REASON_SLOW_CONSUMER`] when the reader falls behind
/// 3 times within 10 s or stays full for 5 s. The returned queue ends with the feed; dropping
/// it ends the feed ([`REASON_CLIENT_CLOSED`]). `observer` is dropped when the feed ends.
/// With a `filter` the reader gets the stream through it, the first PAT/PMT included.
///
/// Must be called inside a tokio runtime.
pub fn feed<O: FeedObserver>(
    bus: &StreamBusTx,
    psi: &PsiSnapshot,
    queue_chunks: usize,
    filter: Option<Arc<ComponentFilter>>,
    observer: O,
) -> mpsc::Receiver<Bytes> {
    spawn_feed(
        bus,
        psi,
        queue_chunks,
        SlowPolicy::default(),
        filter,
        observer,
    )
}

fn spawn_feed<O: FeedObserver>(
    bus: &StreamBusTx,
    psi: &PsiSnapshot,
    queue_chunks: usize,
    slow: SlowPolicy,
    filter: Option<Arc<ComponentFilter>>,
    observer: O,
) -> mpsc::Receiver<Bytes> {
    // Subscribe before reading the snapshot: anything published after the snapshot is then
    // in the subscription (a repeated PSI packet is harmless, a missing one is not).
    let mut rx = bus.subscribe();
    let (tx, queue) = mpsc::channel(queue_chunks.max(1));
    let initial: Vec<Bytes> = match filter.filter(|f| !f.is_empty()) {
        None => psi.chunks().into_iter().map(|c| c.into_data()).collect(),
        Some(f) => {
            // The snapshot goes through the filter first: it is rewritten, and it teaches the
            // filter the PAT/PMT, so the reader's streams pass from the first chunk on.
            let mut state = FilterState::new(f);
            let mut initial = Vec::new();
            for chunk in psi.chunks() {
                state.apply(chunk, |c| initial.push(c.into_data()));
            }
            rx = rx.with_filter(state);
            initial
        }
    };
    let pump = Pump {
        rx,
        tx,
        observer,
        initial,
        slow,
    };
    tokio::spawn(pump.run());
    queue
}

/// The observer of a viewer feed: counts into the session and the output, closes the session.
/// Holds the session's registration until the feed ends.
struct SessionFeed {
    guard: gammity_core::SessionGuard,
    stats: Arc<OutputStats>,
}

impl FeedObserver for SessionFeed {
    fn cancel_token(&self) -> &CancellationToken {
        self.guard.session().cancel_token()
    }

    fn dropped(&self, n: u64) {
        self.guard.session().dropped_chunks.add(n);
        self.stats.dropped_chunks.add(n);
    }

    fn lag_event(&self) {
        self.guard.session().lag_events.inc();
        self.stats.lag_events.inc();
    }

    fn closed(&self, reason: &'static str) {
        self.guard.session().close(reason);
    }
}

/// Feeds one reader's queue from the stream bus.
struct Pump<O> {
    rx: gammity_core::StreamBusRx,
    tx: mpsc::Sender<Bytes>,
    observer: O,
    initial: Vec<Bytes>,
    slow: SlowPolicy,
}

impl<O: FeedObserver> Pump<O> {
    async fn run(mut self) {
        for chunk in std::mem::take(&mut self.initial) {
            if self.tx.try_send(chunk).is_err() {
                break;
            }
        }
        let mut lag = LagTracker::new(self.slow);
        let cancelled = self.observer.cancel_token().clone().cancelled_owned();
        tokio::pin!(cancelled);
        loop {
            tokio::select! {
                biased;
                () = &mut cancelled => return,
                () = self.tx.closed() => {
                    self.observer.closed(REASON_CLIENT_CLOSED);
                    return;
                }
                received = self.rx.recv() => match received {
                    Ok(chunk) => match self.tx.try_send(chunk.into_data()) {
                        Ok(()) => lag.on_delivered(),
                        Err(mpsc::error::TrySendError::Full(_)) => {
                            self.observer.dropped(1);
                            if lag.on_full(Instant::now()) {
                                self.slow();
                                return;
                            }
                        }
                        Err(mpsc::error::TrySendError::Closed(_)) => {
                            self.observer.closed(REASON_CLIENT_CLOSED);
                            return;
                        }
                    },
                    Err(RecvError::Lagged(n)) => {
                        self.observer.dropped(n);
                        if lag.on_bus_lag(Instant::now()) {
                            self.slow();
                            return;
                        }
                    }
                    Err(RecvError::Closed) => {
                        self.observer.closed(REASON_STREAM_STOPPED);
                        return;
                    }
                },
            }
        }
    }

    fn slow(&self) {
        self.observer.lag_event();
        self.observer.closed(REASON_SLOW_CONSUMER);
    }
}

/// The data of one client, as read by the HTTP response body.
#[derive(Debug)]
pub struct ClientStream {
    queue: Queue,
    session: Arc<Session>,
    stats: Arc<OutputStats>,
}

/// Where a client's data comes from: the shared hub, or (with `settings.http_flush_ms: 0`
/// at its start) its own reader of the stream bus.
#[derive(Debug)]
enum Queue {
    Hub(ClientQueue),
    Direct(mpsc::Receiver<Bytes>),
}

impl Queue {
    fn poll_recv(&mut self, cx: &mut Context<'_>) -> Poll<Option<Piece>> {
        match self {
            Self::Hub(q) => q.poll_recv(cx),
            Self::Direct(q) => q
                .poll_recv(cx)
                .map(|b| b.map(|bytes| Piece { bytes, chunks: 1 })),
        }
    }
}

impl ClientStream {
    /// The client's session.
    pub fn session(&self) -> &Arc<Session> {
        &self.session
    }

    /// Takes the next piece of the response. `Ready(None)` means the session ended; look at
    /// [`ClientStream::abort_reason`] to see whether the connection should be dropped
    /// abruptly instead of finished cleanly. Counts the bytes as delivered when handed out.
    pub fn poll_next_chunk(&mut self, cx: &mut Context<'_>) -> Poll<Option<Bytes>> {
        if self.session.is_closed() {
            // Stop at once, also when data is still queued.
            return Poll::Ready(None);
        }
        match self.queue.poll_recv(cx) {
            Poll::Ready(Some(Piece { bytes, chunks })) => {
                self.session.bytes_sent.add(bytes.len() as u64);
                self.session.chunks_sent.add(u64::from(chunks));
                self.stats.bytes.add(bytes.len() as u64);
                self.stats.chunks.add(u64::from(chunks));
                Poll::Ready(Some(bytes))
            }
            Poll::Ready(None) => Poll::Ready(None),
            Poll::Pending => Poll::Pending,
        }
    }

    /// Set when the session ended for a reason the client should notice as an error (slow
    /// consumer, closed by an administrator); `None` for a normal end (stream stopped, the
    /// client left).
    pub fn abort_reason(&self) -> Option<&str> {
        match self.session.close_reason() {
            Some(REASON_STREAM_STOPPED | REASON_CLIENT_CLOSED) | None => None,
            Some(other) => Some(other),
        }
    }
}

/// Error when registering a path.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum PlayRegistryError {
    /// Another running output already serves the path.
    #[error("path `{0}` is already served by another output")]
    PathInUse(String),
}

/// The paths served by running HTTP-TS and HLS outputs, plus the session registry of their
/// clients. Cheap to clone; clones share state.
#[derive(Debug, Clone, Default)]
pub struct PlayRegistry {
    endpoints: Arc<RwLock<HashMap<String, Arc<PlayEndpoint>>>>,
    hls: HlsRegistry,
    hls_keys: HlsKeys,
    /// The DRM key providers and the ClearKey policy (AD-67).
    drm: crate::drm::DrmRegistry,
    dash: DashRegistry,
    icecast: IcecastRegistry,
    previews: PreviewRegistry,
    pushes: PushRegistry,
    sessions: SessionRegistry,
    rtmp: gammity_core::rtmp_play::RtmpPlayRegistry,
    /// The path names of the `rtsp` outputs, which the RTSP server serves.
    rtsp: crate::rtsp::RtspRegistry,
    /// The WHEP endpoints of the `webrtc` outputs and the WebRTC server.
    webrtc: crate::webrtc::WebRtcRegistry,
    /// The shared SRT port, where the `srt` outputs with `shared: true` register.
    srt_shared: crate::srt_shared::SrtSharedPort,
    /// Shared segment numbering of the ABR ladders, by ladder key (AD-36).
    syncs: Arc<std::sync::Mutex<HashMap<String, crate::sync::SegmentSync>>>,
}

impl PlayRegistry {
    /// The shared segment numbering of the outputs of the renditions of `transcoder` with
    /// segments of `segment_s` that do (`split_at_cues`) or do not split at SCTE-35 cues
    /// (they cut differently, so they must not share numbers), created at the first call. It
    /// lives as long as the registry, so numbers keep increasing over output restarts.
    pub fn segment_sync(
        &self,
        transcoder: &str,
        segment_s: u32,
        split_at_cues: bool,
    ) -> crate::sync::SegmentSync {
        let split = if split_at_cues { "split" } else { "grid" };
        self.syncs
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .entry(format!("{transcoder}/{segment_s}/{split}"))
            .or_insert_with(|| crate::sync::SegmentSync::new(segment_s))
            .clone()
    }

    /// A registry that records client sessions in `sessions`.
    pub fn new(sessions: SessionRegistry) -> Self {
        Self {
            endpoints: Arc::default(),
            hls: HlsRegistry::default(),
            hls_keys: HlsKeys::default(),
            drm: crate::drm::DrmRegistry::default(),
            dash: DashRegistry::default(),
            icecast: IcecastRegistry::default(),
            previews: PreviewRegistry::default(),
            pushes: PushRegistry::default(),
            sessions,
            rtmp: gammity_core::rtmp_play::RtmpPlayRegistry::default(),
            rtsp: crate::rtsp::RtspRegistry::default(),
            webrtc: crate::webrtc::WebRtcRegistry::default(),
            srt_shared: crate::srt_shared::SrtSharedPort::default(),
            syncs: Arc::default(),
        }
    }

    /// The registry of the RTMP server, where the RTMP listener outputs register their play
    /// name.
    pub fn rtmp(&self) -> &gammity_core::rtmp_play::RtmpPlayRegistry {
        &self.rtmp
    }

    /// The same registry with the RTMP registry of the process (the one its RTMP server
    /// admits players from).
    #[must_use]
    pub fn with_rtmp(mut self, rtmp: gammity_core::rtmp_play::RtmpPlayRegistry) -> Self {
        self.rtmp = rtmp;
        self
    }

    /// The registry of the RTSP server, where the `rtsp` outputs register their path name.
    pub fn rtsp(&self) -> &crate::rtsp::RtspRegistry {
        &self.rtsp
    }

    /// The WHEP endpoints of the `webrtc` outputs, and the WebRTC server that serves them.
    pub fn webrtc(&self) -> &crate::webrtc::WebRtcRegistry {
        &self.webrtc
    }

    /// The shared SRT port, where the `srt` outputs with `shared: true` register.
    pub fn srt_shared(&self) -> &crate::srt_shared::SrtSharedPort {
        &self.srt_shared
    }

    /// The status of the HTTP pushes of the running outputs.
    pub fn pushes(&self) -> &PushRegistry {
        &self.pushes
    }

    /// The base paths of the running HLS outputs.
    pub fn hls(&self) -> &HlsRegistry {
        &self.hls
    }

    /// Where the HLS outputs with `encryption` get their keys from.
    pub fn hls_keys(&self) -> &HlsKeys {
        &self.hls_keys
    }

    /// The DRM key providers and the ClearKey policy of the HLS and DASH outputs with `drm`.
    pub fn drm(&self) -> &crate::drm::DrmRegistry {
        &self.drm
    }

    /// The base paths of the running DASH outputs.
    pub fn dash(&self) -> &DashRegistry {
        &self.dash
    }

    /// The paths of the running Icecast (internet radio) outputs.
    pub fn icecast(&self) -> &IcecastRegistry {
        &self.icecast
    }

    /// The paths of the running preview outputs and the preview decoder.
    pub fn previews(&self) -> &PreviewRegistry {
        &self.previews
    }

    /// The same registry with another [`PreviewRegistry`] (tests with a fake decoder).
    #[must_use]
    pub fn with_previews(mut self, previews: PreviewRegistry) -> Self {
        self.previews = previews;
        self
    }

    /// The registry of client sessions.
    pub fn sessions(&self) -> &SessionRegistry {
        &self.sessions
    }

    /// The endpoint served on `path`, if an output is running for it.
    pub fn lookup(&self, path: &str) -> Option<Arc<PlayEndpoint>> {
        self.endpoints
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .get(path)
            .cloned()
    }

    /// Paths of all registered endpoints, sorted.
    pub fn paths(&self) -> Vec<String> {
        let mut v: Vec<String> = self
            .endpoints
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .keys()
            .cloned()
            .collect();
        v.sort();
        v
    }

    fn register(&self, endpoint: Arc<PlayEndpoint>) -> Result<PlayRegistration, PlayRegistryError> {
        let mut map = self
            .endpoints
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(existing) = map.get(&endpoint.path)
            && !existing.cancel.is_cancelled()
        {
            return Err(PlayRegistryError::PathInUse(endpoint.path.clone()));
        }
        map.insert(endpoint.path.clone(), Arc::clone(&endpoint));
        Ok(PlayRegistration {
            registry: self.clone(),
            endpoint,
        })
    }
}

/// Keeps an endpoint registered; dropping it unregisters the path.
#[derive(Debug)]
struct PlayRegistration {
    registry: PlayRegistry,
    endpoint: Arc<PlayEndpoint>,
}

impl Drop for PlayRegistration {
    fn drop(&mut self) {
        let mut map = self
            .registry
            .endpoints
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        // Only remove our own entry: a restarted output may already have taken the path.
        if map
            .get(&self.endpoint.path)
            .is_some_and(|e| Arc::ptr_eq(e, &self.endpoint))
        {
            map.remove(&self.endpoint.path);
        }
    }
}

/// Creates [`Output`]s for an HTTP-TS output configuration.
#[derive(Debug, Clone)]
pub struct HttpTsFactory {
    stream: StreamId,
    output: OutputId,
    path: String,
    max_clients: Option<usize>,
    queue_chunks: usize,
    filter: Option<Arc<ComponentFilter>>,
    /// `subtitles.insert`; empty: the clients read the stream bus.
    inserts: Vec<InsertSpec>,
    registry: PlayRegistry,
}

impl HttpTsFactory {
    /// Validates the output configuration of stream `stream_id` and builds the factory.
    pub fn new(
        stream_id: &str,
        cfg: &HttpTsOutput,
        registry: PlayRegistry,
    ) -> Result<Self, OutputBuildError> {
        let path = cfg
            .path
            .as_deref()
            .unwrap_or(DEFAULT_PATH)
            .replace("{id}", stream_id);
        if !path.starts_with('/') || path.contains(['?', '#']) || path.contains("//") {
            return Err(OutputBuildError::Invalid(format!(
                "invalid HTTP path `{path}`: it must start with `/` and contain no `?`, `#` or `//`"
            )));
        }
        if path == "/" || path.starts_with("/api/") || path == "/api" {
            return Err(OutputBuildError::Invalid(format!(
                "HTTP path `{path}` is reserved"
            )));
        }
        let kb = cfg.client_buffer_kb.unwrap_or(DEFAULT_CLIENT_BUFFER_KB);
        Ok(Self {
            stream: StreamId::new(stream_id),
            output: OutputId::new(&cfg.id),
            path,
            max_clients: cfg.max_clients.map(|n| n as usize),
            queue_chunks: queue_chunks(kb),
            filter: crate::filter::component_filter(&cfg.filter),
            inserts: Vec::new(),
            registry,
        })
    }

    /// Adds subtitle PIDs (`subtitles.insert`) to what the clients get; see the module
    /// documentation. The output's bus must arrive through the output's `filter`
    /// ([`crate::filter::with_filter`], as the engine wires every output).
    #[must_use]
    pub fn with_inserts(mut self, inserts: &[SubtitleInsert]) -> Self {
        self.inserts = inserts.iter().map(InsertSpec::from_config).collect();
        self
    }

    /// The URL path this output serves.
    pub fn path(&self) -> &str {
        &self.path
    }
}

impl OutputFactory for HttpTsFactory {
    fn create(&self) -> Result<Box<dyn Output>, OutputError> {
        Ok(Box::new(HttpTsTask {
            factory: self.clone(),
        }))
    }

    /// The clients read the stream bus themselves, so a capture is fed by the output's runner:
    /// the stream through the output's `filter`, once for the output, with or without viewers
    /// (a viewer's own `?tracks=` selection is not applied). With subtitle inserts the output
    /// reads its bus itself and copies its own stream, inserts included, to the tap.
    fn capture_feed(&self) -> CaptureFeed {
        if self.inserts.is_empty() {
            CaptureFeed::Bus(self.filter.clone())
        } else {
            CaptureFeed::Output
        }
    }
}

#[derive(Debug)]
struct HttpTsTask {
    factory: HttpTsFactory,
}

#[async_trait]
impl Output for HttpTsTask {
    async fn run(self: Box<Self>, ctx: OutputCtx) -> Result<(), OutputError> {
        let f = &self.factory;
        let OutputCtx {
            bus,
            status,
            cancel,
            stats,
            gate,
            ..
        } = ctx;
        let derived = (!f.inserts.is_empty()).then(|| Derived {
            bus: BusTx::new(STREAM_BUS_CAPACITY),
            psi: Arc::new(PsiSnapshot::new()),
        });
        // Without inserts the clients subscribe on their own; this receiver would only sit on
        // the ring.
        let bus = if derived.is_some() {
            Some(bus)
        } else {
            drop(bus);
            None
        };
        let endpoint = Arc::new(PlayEndpoint {
            path: f.path.clone(),
            stream: f.stream.clone(),
            output: f.output.clone(),
            max_clients: f.max_clients,
            queue_chunks: f.queue_chunks,
            slow: SlowPolicy::default(),
            filter: f.filter.clone(),
            cancel: cancel.clone(),
            stats: Arc::clone(&stats),
            hub: Arc::default(),
            derived: derived.clone(),
        });
        let _registration = f
            .registry
            .register(endpoint)
            .map_err(|e| OutputError::Other(e.to_string()))?;
        status.send_replace(OutputStatus::Running);
        if let (Some(bus), Some(derived)) = (bus, derived) {
            let inserter = SubtitleInserter::new(&f.inserts, f.stream.as_str());
            insert(bus, derived, inserter, &stats, &gate, &cancel).await;
        }
        cancel.cancelled().await;
        Ok(())
    }
}

/// Reads the output's bus, inserts the subtitles and publishes the result on the output's own
/// bus (tracking its PAT/PMT for late joiners and copying it to the tap) until cancelled or
/// the stream bus closes.
async fn insert(
    mut bus: gammity_core::StreamBusRx,
    derived: Derived,
    mut inserter: SubtitleInserter,
    stats: &OutputStats,
    gate: &gammity_core::gate::SendGate,
    cancel: &CancellationToken,
) {
    let mut psi = PsiTracker::new(Arc::clone(&derived.psi));
    let mut out = Vec::new();
    loop {
        let received = tokio::select! {
            biased;
            () = cancel.cancelled() => return,
            r = bus.recv() => r,
        };
        match received {
            Ok(chunk) => {
                out.clear();
                inserter.push(chunk.data(), &mut out);
                if out.is_empty() {
                    continue;
                }
                let chunk = TsChunk::new_unchecked(Bytes::copy_from_slice(&out), chunk.recv());
                psi.observe(&chunk);
                // As the capture of an output without inserts: once for the output, chunks
                // skipped while the send gate is closed.
                if stats.tap.is_active() && gate.is_open() {
                    stats.tap.ts(chunk.data());
                }
                derived.bus.send(chunk);
            }
            // Every client misses these; counted for the output as a whole.
            Err(RecvError::Lagged(n)) => {
                stats.lag_events.inc();
                stats.dropped_chunks.add(n);
            }
            Err(RecvError::Closed) => return,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gammity_core::mock;

    fn at(base: Instant, ms: u64) -> Instant {
        base + Duration::from_millis(ms)
    }

    #[test]
    fn three_episodes_within_ten_seconds_is_slow() {
        let t0 = Instant::now();
        let mut lag = LagTracker::default();
        assert!(!lag.on_full(at(t0, 0)));
        lag.on_delivered();
        assert!(!lag.on_full(at(t0, 1000)));
        lag.on_delivered();
        assert!(lag.on_full(at(t0, 2000)));
    }

    #[test]
    fn episodes_outside_the_window_do_not_add_up() {
        let t0 = Instant::now();
        let mut lag = LagTracker::default();
        assert!(!lag.on_full(at(t0, 0)));
        lag.on_delivered();
        assert!(!lag.on_full(at(t0, 6000)));
        lag.on_delivered();
        // The first episode is 12 s old by now.
        assert!(!lag.on_full(at(t0, 12_000)));
    }

    #[test]
    fn a_continuous_stall_is_one_episode_but_ends_after_the_stall_limit() {
        let t0 = Instant::now();
        let mut lag = LagTracker::default();
        assert!(!lag.on_full(at(t0, 0)));
        assert!(!lag.on_full(at(t0, 2000)));
        assert!(!lag.on_full(at(t0, 4900)));
        assert!(lag.on_full(at(t0, 5000)));
    }

    #[test]
    fn bus_lag_counts_as_an_episode() {
        let t0 = Instant::now();
        let mut lag = LagTracker::default();
        assert!(!lag.on_bus_lag(at(t0, 0)));
        assert!(!lag.on_bus_lag(at(t0, 100)));
        assert!(lag.on_bus_lag(at(t0, 200)));
    }

    #[allow(clippy::needless_pass_by_value)]
    fn cfg(v: serde_json::Value) -> HttpTsOutput {
        let mut base = serde_json::json!({ "id": "h" });
        for (k, val) in v.as_object().into_iter().flatten() {
            base[k] = val.clone();
        }
        serde_json::from_value(base).unwrap()
    }

    #[test]
    fn path_defaults_and_validation() {
        let reg = PlayRegistry::default();
        let f = HttpTsFactory::new("tv1", &cfg(serde_json::json!({})), reg.clone()).unwrap();
        assert_eq!(f.path(), "/play/tv1");
        let f = HttpTsFactory::new(
            "tv1",
            &cfg(serde_json::json!({"path": "/live/{id}.ts"})),
            reg.clone(),
        )
        .unwrap();
        assert_eq!(f.path(), "/live/tv1.ts");
        for bad in ["live", "/a?b", "/", "/api/x", "/a//b"] {
            assert!(
                HttpTsFactory::new("tv1", &cfg(serde_json::json!({"path": bad})), reg.clone())
                    .is_err(),
                "{bad}"
            );
        }
    }

    #[tokio::test]
    async fn path_conflict_and_unregister_on_drop() {
        let reg = PlayRegistry::default();
        let mk = |out: &str| {
            Arc::new(PlayEndpoint {
                path: "/play/a".into(),
                stream: StreamId::new("a"),
                output: OutputId::new(out),
                max_clients: None,
                queue_chunks: 16,
                slow: SlowPolicy::default(),
                filter: None,
                cancel: CancellationToken::new(),
                stats: Arc::default(),
                hub: Arc::default(),
                derived: None,
            })
        };
        let first = reg.register(mk("o1")).unwrap();
        assert_eq!(reg.paths(), vec!["/play/a".to_owned()]);
        assert!(matches!(
            reg.register(mk("o2")),
            Err(PlayRegistryError::PathInUse(_))
        ));
        drop(first);
        assert!(reg.lookup("/play/a").is_none());
        // A path whose owner is stopping may be taken over.
        let old = mk("o1");
        old.cancel.cancel();
        let _old = reg.register(Arc::clone(&old)).unwrap();
        let _new = reg.register(mk("o2")).unwrap();
        assert_eq!(reg.lookup("/play/a").unwrap().output().as_str(), "o2");
        drop(_old);
        assert!(
            reg.lookup("/play/a").is_some(),
            "old guard must not remove the new entry"
        );
    }

    #[tokio::test]
    async fn client_gets_psi_first_then_live_chunks_and_session_goes_away() {
        let reg = PlayRegistry::default();
        let bus = StreamBusTx::new(64);
        let psi = PsiSnapshot::new();
        let endpoint = PlayEndpoint {
            path: "/play/a".into(),
            stream: StreamId::new("a"),
            output: OutputId::new("o"),
            max_clients: Some(1),
            queue_chunks: 16,
            slow: SlowPolicy::default(),
            filter: None,
            cancel: CancellationToken::new(),
            stats: Arc::default(),
            hub: Arc::default(),
            derived: None,
        };
        let mut client = endpoint
            .open_client(reg.sessions(), &bus, &psi, ClientRequest::default())
            .unwrap();
        assert_eq!(reg.sessions().len(), 1);
        assert!(matches!(
            endpoint.open_client(reg.sessions(), &bus, &psi, ClientRequest::default()),
            Err(SessionError::Full(1))
        ));

        bus.send(mock::chunk(0x100, 0, 7));
        let first = std::future::poll_fn(|cx| client.poll_next_chunk(cx))
            .await
            .unwrap();
        assert_eq!(first.len(), 7 * TS_PACKET_SIZE);
        assert_eq!(client.session().bytes_sent.get(), first.len() as u64);

        drop(client);
        assert!(mock::wait_until(Duration::from_secs(2), || reg.sessions().is_empty()).await);
    }

    #[tokio::test]
    async fn a_client_that_never_reads_is_closed_as_slow_consumer_and_others_continue() {
        let reg = PlayRegistry::default();
        let bus = StreamBusTx::new(64);
        let psi = PsiSnapshot::new();
        let endpoint = PlayEndpoint {
            path: "/play/a".into(),
            stream: StreamId::new("a"),
            output: OutputId::new("o"),
            max_clients: None,
            queue_chunks: 16,
            slow: SlowPolicy {
                episodes: 3,
                window: Duration::from_secs(10),
                stall: Duration::from_millis(100),
            },
            filter: None,
            cancel: CancellationToken::new(),
            stats: Arc::default(),
            hub: Arc::default(),
            derived: None,
        };
        let stalled = endpoint
            .open_client(reg.sessions(), &bus, &psi, ClientRequest::default())
            .unwrap();
        let mut healthy = endpoint
            .open_client(reg.sessions(), &bus, &psi, ClientRequest::default())
            .unwrap();
        let stalled_session = Arc::clone(stalled.session());
        assert_eq!(reg.sessions().len(), 2);

        // The stalled client never reads: its queue of 16 chunks fills, then chunks are
        // dropped and after the (shortened) stall limit it is closed. The healthy client
        // reads everything throughout.
        let mut sent = 0u64;
        let deadline = Instant::now() + Duration::from_secs(5);
        while !stalled_session.is_closed() && Instant::now() < deadline {
            bus.send(mock::chunk(0x100, sent * 7, 7));
            sent += 1;
            while let Poll::Ready(Some(_)) =
                std::future::poll_fn(|cx| Poll::Ready(healthy.poll_next_chunk(cx))).await
            {
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        // The last window is still with the hub for up to `http_flush_ms`.
        tokio::time::sleep(Duration::from_millis(100)).await;
        while let Poll::Ready(Some(_)) =
            std::future::poll_fn(|cx| Poll::Ready(healthy.poll_next_chunk(cx))).await
        {}
        // The pieces carry the number of bus chunks in them.
        let received = healthy.session().chunks_sent.get();
        assert_eq!(stalled_session.close_reason(), Some(REASON_SLOW_CONSUMER));
        assert!(stalled_session.dropped_chunks.get() > 0);
        // Wait for the session to leave the registry; the healthy client is still there.
        assert!(mock::wait_until(Duration::from_secs(2), || reg.sessions().len() == 1).await);
        assert!(!healthy.session().is_closed());
        assert!(
            received >= sent - 1,
            "healthy client lost chunks: {received}/{sent}"
        );
        assert_eq!(stalled.abort_reason(), Some(REASON_SLOW_CONSUMER));
    }
    fn endpoint(queue_chunks: usize) -> PlayEndpoint {
        PlayEndpoint {
            path: "/play/a".into(),
            stream: StreamId::new("a"),
            output: OutputId::new("o"),
            max_clients: None,
            queue_chunks,
            slow: SlowPolicy::default(),
            filter: None,
            cancel: CancellationToken::new(),
            stats: Arc::default(),
            hub: Arc::default(),
            derived: None,
        }
    }

    async fn next(client: &mut ClientStream) -> Option<Bytes> {
        tokio::time::timeout(
            Duration::from_secs(2),
            std::future::poll_fn(|cx| client.poll_next_chunk(cx)),
        )
        .await
        .expect("a piece in time")
    }

    fn seqs(bytes: &[u8]) -> Vec<u64> {
        bytes.chunks(TS_PACKET_SIZE).filter_map(mock::seq).collect()
    }

    #[tokio::test]
    async fn a_burst_reaches_every_client_as_one_piece_in_order() {
        let reg = PlayRegistry::default();
        let bus = StreamBusTx::new(64);
        let psi = PsiSnapshot::new();
        let ep = endpoint(64);
        let mut a = ep
            .open_client(reg.sessions(), &bus, &psi, ClientRequest::default())
            .unwrap();
        let mut b = ep
            .open_client(reg.sessions(), &bus, &psi, ClientRequest::default())
            .unwrap();
        for i in 0..10 {
            bus.send(mock::chunk(0x100, i * 7, 7));
        }
        let pa = next(&mut a).await.unwrap();
        let pb = next(&mut b).await.unwrap();
        // One shared buffer for both clients, every packet once and in order.
        assert_eq!(pa.as_ptr(), pb.as_ptr());
        assert_eq!(seqs(&pa), (0..70).collect::<Vec<_>>());
        assert_eq!(a.session().chunks_sent.get(), 10);
        assert_eq!(a.session().bytes_sent.get(), 70 * TS_PACKET_SIZE as u64);
        assert_eq!(ep.stats.chunks.get(), 20);
    }

    #[tokio::test]
    async fn packet_order_holds_across_windows() {
        let reg = PlayRegistry::default();
        let bus = StreamBusTx::new(1024);
        let psi = PsiSnapshot::new();
        let ep = endpoint(1024);
        let mut c = ep
            .open_client(reg.sessions(), &bus, &psi, ClientRequest::default())
            .unwrap();
        let mut got = Vec::new();
        for i in 0..40u64 {
            bus.send(mock::chunk(0x100, i * 7, 7));
            if i % 3 == 0 {
                tokio::time::sleep(Duration::from_millis(7)).await;
            }
            while let Poll::Ready(Some(p)) =
                std::future::poll_fn(|cx| Poll::Ready(c.poll_next_chunk(cx))).await
            {
                got.extend(seqs(&p));
            }
        }
        while got.len() < 280 {
            got.extend(seqs(&next(&mut c).await.unwrap()));
        }
        assert_eq!(got, (0..280).collect::<Vec<_>>());
    }

    fn endpoint_with_window(window: fn() -> Duration) -> PlayEndpoint {
        PlayEndpoint {
            hub: Arc::new(HubSlot::with_window(window)),
            derived: None,
            ..endpoint(1024)
        }
    }

    /// The hub's one timer, re-armed per window, holds every window, not only the first.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn every_window_of_the_hub_holds_its_data() {
        let reg = PlayRegistry::default();
        let bus = StreamBusTx::new(1024);
        let psi = PsiSnapshot::new();
        let ep = endpoint_with_window(|| Duration::from_millis(150));
        let mut c = ep
            .open_client(reg.sessions(), &bus, &psi, ClientRequest::default())
            .unwrap();
        for round in 0..4u64 {
            let sent = std::time::Instant::now();
            bus.send(mock::chunk(0x100, round * 7, 7));
            let piece = next(&mut c).await.unwrap();
            assert_eq!(seqs(&piece), (round * 7..round * 7 + 7).collect::<Vec<_>>());
            assert!(
                sent.elapsed() >= Duration::from_millis(140),
                "window {round} did not hold ({:?})",
                sent.elapsed()
            );
        }
    }

    /// A stop request ends the hub at once, also while it waits out a window, and also after
    /// many windows (one cancellation future polled across all of them).
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn the_hub_stops_at_once_inside_a_window() {
        for windows_before in [0u64, 5] {
            let reg = PlayRegistry::default();
            let bus = StreamBusTx::new(1024);
            let psi = PsiSnapshot::new();
            let ep = if windows_before == 0 {
                endpoint_with_window(|| Duration::from_secs(5))
            } else {
                endpoint_with_window(|| Duration::from_millis(5))
            };
            let mut c = ep
                .open_client(reg.sessions(), &bus, &psi, ClientRequest::default())
                .unwrap();
            for i in 0..windows_before {
                bus.send(mock::chunk(0x100, i * 7, 7));
                next(&mut c).await.unwrap();
            }
            if windows_before == 0 {
                // The hub reads this chunk and then waits out its 5 s window.
                bus.send(mock::chunk(0x100, 0, 7));
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
            assert!(ep.hub.is_running());
            let t0 = std::time::Instant::now();
            ep.cancel.cancel();
            assert!(
                mock::wait_until(Duration::from_millis(500), || !ep.hub.is_running()).await,
                "the hub did not stop (after {windows_before} windows)"
            );
            assert!(t0.elapsed() < Duration::from_millis(500));
        }
    }

    #[tokio::test]
    async fn the_hub_stops_with_the_last_client_and_starts_again() {
        let reg = PlayRegistry::default();
        let bus = StreamBusTx::new(64);
        let psi = PsiSnapshot::new();
        let ep = endpoint(64);
        let c = ep
            .open_client(reg.sessions(), &bus, &psi, ClientRequest::default())
            .unwrap();
        assert!(ep.hub.is_running());
        drop(c);
        // The hub notices at the next window with data.
        assert!(
            mock::wait_until(Duration::from_secs(2), || {
                bus.send(mock::chunk(0x100, 0, 7));
                !ep.hub.is_running()
            })
            .await
        );
        assert_eq!(bus.receiver_count(), 0, "the hub left the bus");
        let mut c = ep
            .open_client(reg.sessions(), &bus, &psi, ClientRequest::default())
            .unwrap();
        bus.send(mock::chunk(0x100, 7, 7));
        assert_eq!(
            seqs(&next(&mut c).await.unwrap()),
            (7..14).collect::<Vec<_>>()
        );
    }

    #[tokio::test]
    async fn a_stopped_stream_ends_the_clients_cleanly() {
        let reg = PlayRegistry::default();
        let bus = StreamBusTx::new(64);
        let psi = PsiSnapshot::new();
        let ep = endpoint(64);
        let mut c = ep
            .open_client(reg.sessions(), &bus, &psi, ClientRequest::default())
            .unwrap();
        bus.send(mock::chunk(0x100, 0, 7));
        drop(bus);
        // As before the hub: a closed session stops at once, also with data still queued.
        while next(&mut c).await.is_some() {}
        assert_eq!(c.session().close_reason(), Some(REASON_STREAM_STOPPED));
        assert_eq!(c.abort_reason(), None);
    }

    #[tokio::test]
    async fn a_client_joining_a_running_hub_gets_psi_first() {
        let reg = PlayRegistry::default();
        let bus = StreamBusTx::new(64);
        let psi = PsiSnapshot::new();
        let ep = endpoint(64);
        let mut first = ep
            .open_client(reg.sessions(), &bus, &psi, ClientRequest::default())
            .unwrap();
        bus.send(mock::chunk(0x100, 0, 7));
        next(&mut first).await.unwrap();
        // A second client of the same hub starts with the data published after it joined.
        let mut second = ep
            .open_client(reg.sessions(), &bus, &psi, ClientRequest::default())
            .unwrap();
        bus.send(mock::chunk(0x100, 7, 7));
        assert_eq!(
            seqs(&next(&mut second).await.unwrap()),
            (7..14).collect::<Vec<_>>()
        );
        assert_eq!(
            seqs(&next(&mut first).await.unwrap()),
            (7..14).collect::<Vec<_>>()
        );
    }

    fn fixture() -> Vec<u8> {
        std::fs::read(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../tests/fixtures/h264_aac_spts.ts"
        ))
        .unwrap()
    }

    fn pids(bytes: &[u8]) -> std::collections::BTreeSet<u16> {
        bytes
            .chunks(TS_PACKET_SIZE)
            .map(|p| (u16::from(p[1] & 0x1F) << 8) | u16::from(p[2]))
            .collect()
    }

    /// A filtered client through the hub, with pieces above the 256 KiB piece limit: it gets
    /// exactly what the filter makes of the stream chunk by chunk (what a client with its own
    /// reader got), nothing lost.
    #[tokio::test]
    async fn a_filtered_client_gets_every_piece_bit_exact() {
        // A filter that removes a stream, and one that leaves (nearly) every packet, so the
        // filtered pieces stay as large as the hub's.
        filtered_through_the_hub(serde_json::json!({ "drop": ["audio"] }), true).await;
        filtered_through_the_hub(serde_json::json!({ "drop": ["eit"] }), false).await;
    }

    async fn filtered_through_the_hub(filter: serde_json::Value, audio_gone: bool) {
        let reg = PlayRegistry::default();
        let bus = StreamBusTx::new(4096);
        let psi = PsiSnapshot::new();
        let filter =
            crate::filter::component_filter(&serde_json::from_value(filter).unwrap()).unwrap();
        let mut ep = endpoint(8192);
        ep.filter = Some(Arc::clone(&filter));
        let mut plain = endpoint(8192);
        plain.hub = Arc::clone(&ep.hub);
        let mut c = ep
            .open_client(reg.sessions(), &bus, &psi, ClientRequest::default())
            .unwrap();
        let mut u = plain
            .open_client(reg.sessions(), &bus, &psi, ClientRequest::default())
            .unwrap();
        // About 1.9 MB published at once, within one window: pieces of 256 KiB.
        let ts = fixture();
        let chunks: Vec<Bytes> = (0..40)
            .flat_map(|_| ts.chunks(7 * TS_PACKET_SIZE).map(Bytes::copy_from_slice))
            .collect();
        let total: usize = chunks.iter().map(Bytes::len).sum();
        assert!(total > 4 * fanout::MAX_PIECE_BYTES);
        for chunk in &chunks {
            bus.send(gammity_core::TsChunk::new_unchecked(
                chunk.clone(),
                Instant::now(),
            ));
        }
        let mut want = Vec::new();
        let mut reference = FilterState::new(filter);
        for chunk in &chunks {
            reference.apply(
                gammity_core::TsChunk::new_unchecked(chunk.clone(), Instant::now()),
                |c| {
                    want.extend_from_slice(c.data());
                },
            );
        }
        let mut got = Vec::new();
        let mut biggest = 0;
        while got.len() < want.len() {
            let p = next(&mut c).await.unwrap();
            biggest = biggest.max(p.len());
            got.extend_from_slice(&p);
        }
        assert!(got == want, "filtered output differs from the reference");
        assert!(biggest >= fanout::MAX_PIECE_BYTES / 2, "{biggest}");
        assert_eq!(!pids(&got).contains(&0x101), audio_gone, "the audio PID");
        // The unfiltered client of the same hub gets the stream as it was.
        let mut all = Vec::new();
        while all.len() < total {
            all.extend_from_slice(&next(&mut u).await.unwrap());
        }
        assert!(all == chunks.concat());
        assert_eq!(c.session().chunks_sent.get(), chunks.len() as u64);
    }

    /// The hub falls behind on a small bus: the chunks it missed are counted for its clients,
    /// but they are not closed as slow consumers (their own queues never overflowed).
    #[tokio::test]
    async fn hub_lag_does_not_close_clients() {
        let reg = PlayRegistry::default();
        let bus = StreamBusTx::new(16);
        let psi = PsiSnapshot::new();
        let mut ep = endpoint(4096);
        ep.slow = SlowPolicy {
            episodes: 1,
            window: Duration::from_secs(10),
            stall: Duration::from_secs(5),
        };
        let mut c = ep
            .open_client(reg.sessions(), &bus, &psi, ClientRequest::default())
            .unwrap();
        let mut seq = 0;
        for _ in 0..5 {
            // 64 chunks while the hub sleeps through its window: a 16-chunk ring overflows.
            for _ in 0..64 {
                bus.send(mock::chunk(0x100, seq * 7, 7));
                seq += 1;
            }
            tokio::time::sleep(Duration::from_millis(60)).await;
            while let Poll::Ready(Some(_)) =
                std::future::poll_fn(|cx| Poll::Ready(c.poll_next_chunk(cx))).await
            {}
        }
        assert!(c.session().dropped_chunks.get() > 0);
        assert_eq!(c.session().lag_events.get(), 0);
        assert!(!c.session().is_closed());
        assert!(c.session().chunks_sent.get() + c.session().dropped_chunks.get() <= seq);
    }

    /// `http_flush_ms: 0`: no hub, every client reads the bus itself and gets each chunk on
    /// its own, at once.
    #[tokio::test]
    async fn without_a_window_each_client_reads_the_bus_itself() {
        let reg = PlayRegistry::default();
        let bus = StreamBusTx::new(64);
        let psi = PsiSnapshot::new();
        let mut ep = endpoint(64);
        ep.hub = Arc::new(fanout::HubSlot::with_window(|| Duration::ZERO));
        let mut c = ep
            .open_client(reg.sessions(), &bus, &psi, ClientRequest::default())
            .unwrap();
        assert!(!ep.hub.is_running());
        assert_eq!(bus.receiver_count(), 1, "the client's own reader");
        for i in 0..5 {
            bus.send(mock::chunk(0x100, i * 7, 7));
        }
        for i in 0..5 {
            let p = next(&mut c).await.unwrap();
            assert_eq!(seqs(&p), (i * 7..(i + 1) * 7).collect::<Vec<_>>());
        }
        assert_eq!(c.session().chunks_sent.get(), 5);
    }
}
