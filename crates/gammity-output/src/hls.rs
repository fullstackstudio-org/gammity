//! HLS output: TS segments cut from the stream and kept in memory (AD-5).
//!
//! The output task subscribes to the stream bus, feeds a [`Cutter`] and keeps the finished
//! segments in a [`SegmentStore`] (`window` + 2 segments). Like HTTP-TS it does not listen
//! itself: while it runs it registers an [`HlsEndpoint`] under its base path
//! (`/hls/{id}` by default) in the [`HlsRegistry`] of the shared [`PlayRegistry`], and the play
//! router of `gammity-api` serves `{base}/index.m3u8` and `{base}/{sequence}.ts` from it.
//!
//! HLS has no connection per viewer, so sessions are kept per client key: the `token` query
//! parameter when present, else the client address plus its `User-Agent`. A session appears
//! in the [`SessionRegistry`] with protocol `hls` at the first request and ends when the
//! client made no request for three segment durations. The bytes of every segment served
//! are added to the session. A session closed by an administrator is refused (403) until
//! the client stays away for [`CLOSED_LINGER`].
//!
//! Sequence numbers start at the current Unix time in seconds, so they keep increasing over
//! output restarts (a segment name never refers to other content, which is what makes the
//! long, immutable cache lifetime of segments safe).

use std::collections::HashMap;
use std::net::{IpAddr, SocketAddr};
use std::sync::{Arc, Mutex, PoisonError, RwLock};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use async_trait::async_trait;
use bytes::Bytes;
use gammity_config::model::{HlsContainer, HlsOutput};
use gammity_core::access::{AccessRequest, Decision, supervise};
use gammity_core::session::REASON_STREAM_STOPPED;
use gammity_core::stats::OutputStats;
use gammity_core::{
    NewSession, Output, OutputCtx, OutputError, OutputFactory, OutputId, OutputStatus, RecvError,
    SessionGuard, SessionProtocol, SessionRegistry, StreamId,
};
use gammity_segment::{Cutter, CutterConfig, SegmentStore, StoreConfig, hls_playlist};
use tokio_util::sync::CancellationToken;

use crate::{OutputBuildError, PlayRegistry};

/// Default base path template; `{id}` is the stream id.
pub const DEFAULT_PATH: &str = "/hls/{id}";
/// File name of the playlist below the base path.
pub const PLAYLIST_NAME: &str = "index.m3u8";
/// The playlist is only served once this many segments exist (a player needs some to start).
pub const MIN_SEGMENTS: usize = 2;
/// How long a session closed by an administrator stays refused after its last request.
pub const CLOSED_LINGER: Duration = Duration::from_secs(30);
/// Sessions expire after this many segment durations without a request.
const EXPIRE_SEGMENTS: u32 = 3;
/// How often idle sessions are looked for.
const SWEEP_INTERVAL: Duration = Duration::from_secs(1);

/// What a client asks for below the base path.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HlsResource {
    /// `index.m3u8`.
    Playlist,
    /// `{sequence}.ts`.
    Segment(u64),
}

impl HlsResource {
    /// Parses the last path element.
    #[must_use]
    pub fn parse(name: &str) -> Option<Self> {
        if name == PLAYLIST_NAME {
            return Some(Self::Playlist);
        }
        let digits = name.strip_suffix(".ts")?;
        if digits.is_empty() || digits.len() > 20 || !digits.bytes().all(|b| b.is_ascii_digit()) {
            return None;
        }
        digits.parse().ok().map(Self::Segment)
    }
}

/// An admitted request: what was asked and what the access policy answered.
#[derive(Clone)]
pub struct HlsAdmission {
    /// The access request of the client (re-sent, marked as a re-check, on every re-check).
    pub request: AccessRequest,
    /// The decision that admitted it.
    pub decision: Decision,
}

impl std::fmt::Debug for HlsAdmission {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        // The request may hold credentials; show only the decision.
        f.debug_struct("HlsAdmission")
            .field("decision", &self.decision)
            .finish_non_exhaustive()
    }
}

/// What the router knows about the client of one request.
#[derive(Debug, Clone, Default)]
pub struct HlsClient {
    /// Client address, after proxy handling.
    pub remote: Option<SocketAddr>,
    /// `User-Agent` header.
    pub user_agent: Option<String>,
    /// The authenticated user, if the access policy knows one.
    pub user: Option<String>,
    /// The admission of this request (the request and the decider's answer). When the
    /// request opens a session, the session is supervised with it: `max_duration` closes it
    /// and the backend's `recheck` interval re-asks the decider (a refusal closes the
    /// session with `access_revoked`).
    pub admission: Option<HlsAdmission>,
    /// The raw `token` query parameter, if any (session key; never displayed).
    pub token: Option<String>,
    /// Query parameters, already sanitised (see `gammity_core::session::sanitize_query`).
    pub query: Vec<(String, String)>,
    /// The raw query string, appended to the segment URIs of the playlist so a token travels
    /// along to the segment requests.
    pub raw_query: Option<String>,
}

/// The answer to one request, without HTTP details (the router adds headers).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HlsReply {
    /// The media playlist.
    Playlist(String),
    /// A segment: its parts (zero-copy) and total length.
    Segment {
        /// Data, in order.
        parts: Vec<Bytes>,
        /// Total length in bytes.
        len: usize,
    },
    /// Fewer than [`MIN_SEGMENTS`] segments exist yet; retry after this many seconds.
    NotReady {
        /// Seconds to wait.
        retry_after_s: u32,
    },
    /// The segment does not exist (any more).
    NotFound,
    /// The client's session was closed by an administrator.
    SessionClosed,
}

/// Session key of an HLS client.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
enum ClientKey {
    Token(String),
    Address(Option<IpAddr>, Option<String>),
}

#[derive(Debug)]
enum Entry {
    Live {
        guard: SessionGuard,
        last_seen: Instant,
    },
    /// Closed by an administrator; refused until `last_seen + CLOSED_LINGER`.
    Closed { last_seen: Instant },
}

/// The HLS resources of one running output.
#[derive(Debug)]
pub struct HlsEndpoint {
    base: String,
    stream: StreamId,
    output: OutputId,
    store: Arc<SegmentStore>,
    segment_s: u32,
    cancel: CancellationToken,
    stats: Arc<OutputStats>,
    sessions: SessionRegistry,
    clients: Mutex<HashMap<ClientKey, Entry>>,
}

impl HlsEndpoint {
    /// The base path (no trailing `/`).
    pub fn base(&self) -> &str {
        &self.base
    }

    /// The stream this endpoint serves.
    pub fn stream(&self) -> &StreamId {
        &self.stream
    }

    /// The output that owns this endpoint.
    pub fn output(&self) -> &OutputId {
        &self.output
    }

    /// The segments.
    pub fn store(&self) -> &Arc<SegmentStore> {
        &self.store
    }

    /// Target segment duration in seconds.
    pub fn segment_s(&self) -> u32 {
        self.segment_s
    }

    /// Number of client sessions (live or refused).
    pub fn client_count(&self) -> usize {
        self.lock().len()
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, HashMap<ClientKey, Entry>> {
        self.clients.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn expire_after(&self) -> Duration {
        Duration::from_secs(u64::from(self.segment_s) * u64::from(EXPIRE_SEGMENTS))
    }

    /// Answers one request. `head` requests get the same answer but count no bytes.
    pub fn serve(&self, resource: HlsResource, client: HlsClient, head: bool) -> HlsReply {
        if self.cancel.is_cancelled() {
            return HlsReply::NotFound;
        }
        let reply = match resource {
            HlsResource::Playlist => {
                let segments = self.store.playlist_segments();
                if segments.len() < MIN_SEGMENTS {
                    HlsReply::NotReady {
                        retry_after_s: self.segment_s.max(1),
                    }
                } else {
                    let suffix = client
                        .raw_query
                        .as_deref()
                        .filter(|q| !q.is_empty())
                        .map(|q| format!("?{q}"))
                        .unwrap_or_default();
                    HlsReply::Playlist(hls_playlist::render(&segments, &suffix))
                }
            }
            HlsResource::Segment(sequence) => match self.store.get(sequence) {
                Some(segment) => HlsReply::Segment {
                    parts: segment.parts().to_vec(),
                    len: segment.len(),
                },
                None => return HlsReply::NotFound,
            },
        };
        let session = match self.touch(client) {
            Some(s) => s,
            None => return HlsReply::SessionClosed,
        };
        if let HlsReply::Segment { len, .. } = &reply
            && !head
        {
            session.bytes_sent.add(*len as u64);
            session.chunks_sent.inc();
            self.stats.bytes.add(*len as u64);
            self.stats.chunks.inc();
        }
        reply
    }

    /// Finds or opens the session of `client` and marks it as seen. `None` when the session
    /// was closed by an administrator.
    fn touch(&self, client: HlsClient) -> Option<Arc<gammity_core::Session>> {
        let key = match &client.token {
            Some(token) if !token.is_empty() => ClientKey::Token(token.clone()),
            _ => ClientKey::Address(client.remote.map(|a| a.ip()), client.user_agent.clone()),
        };
        let now = Instant::now();
        let admission = client.admission.clone();
        let mut clients = self.lock();
        match clients.get_mut(&key) {
            Some(Entry::Live { guard, last_seen }) => {
                if guard.session().is_closed() {
                    clients.insert(key, Entry::Closed { last_seen: now });
                    return None;
                }
                *last_seen = now;
                return Some(Arc::clone(guard.session()));
            }
            Some(Entry::Closed { last_seen }) => {
                *last_seen = now;
                return None;
            }
            None => {}
        }
        let guard = self
            .sessions
            .open(
                NewSession {
                    stream: self.stream.clone(),
                    output: self.output.clone(),
                    remote: client.remote,
                    user_agent: client.user_agent,
                    protocol: SessionProtocol::Hls,
                    peer_info: None,
                    user: client.user,
                    query: client.query,
                    parent_cancel: self.cancel.clone(),
                },
                None,
            )
            .ok()?;
        let session = Arc::clone(guard.session());
        if let Some(HlsAdmission { request, decision }) = &admission {
            supervise(self.sessions.access(), request, decision, &session);
        }
        clients.insert(
            key,
            Entry::Live {
                guard,
                last_seen: now,
            },
        );
        Some(session)
    }

    /// Ends the sessions of clients that made no request for three segment durations, and
    /// forgets refused clients after [`CLOSED_LINGER`].
    pub fn expire_sessions(&self, now: Instant) {
        let expire = self.expire_after();
        let mut clients = self.lock();
        clients.retain(|_, entry| match entry {
            Entry::Live { guard, last_seen } => {
                if guard.session().is_closed() {
                    *entry = Entry::Closed {
                        last_seen: *last_seen,
                    };
                    return true;
                }
                now.saturating_duration_since(*last_seen) < expire
            }
            Entry::Closed { last_seen } => {
                now.saturating_duration_since(*last_seen) < CLOSED_LINGER
            }
        });
    }

    /// Ends every session (the output stops).
    fn close_all(&self) {
        let mut clients = self.lock();
        for entry in clients.values() {
            if let Entry::Live { guard, .. } = entry {
                guard.session().close(REASON_STREAM_STOPPED);
            }
        }
        clients.clear();
    }
}

/// Error when registering a base path.
pub use crate::PlayRegistryError as HlsRegistryError;

/// The base paths of the running HLS outputs. Cheap to clone; clones share state.
#[derive(Debug, Clone, Default)]
pub struct HlsRegistry {
    endpoints: Arc<RwLock<HashMap<String, Arc<HlsEndpoint>>>>,
}

impl HlsRegistry {
    /// Finds the endpoint and resource for a request path such as `/hls/tv1/index.m3u8`.
    pub fn lookup(&self, path: &str) -> Option<(Arc<HlsEndpoint>, HlsResource)> {
        let (base, name) = path.rsplit_once('/')?;
        let resource = HlsResource::parse(name)?;
        let endpoint = self
            .endpoints
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .get(base)
            .cloned()?;
        Some((endpoint, resource))
    }

    /// The endpoint registered at exactly this base path.
    pub fn endpoint(&self, base: &str) -> Option<Arc<HlsEndpoint>> {
        self.endpoints
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .get(base)
            .cloned()
    }

    /// Playlist paths of all registered endpoints, sorted.
    pub fn playlist_paths(&self) -> Vec<String> {
        let mut v: Vec<String> = self
            .endpoints
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .keys()
            .map(|b| format!("{b}/{PLAYLIST_NAME}"))
            .collect();
        v.sort();
        v
    }

    fn register(&self, endpoint: Arc<HlsEndpoint>) -> Result<HlsRegistration, HlsRegistryError> {
        let mut map = self
            .endpoints
            .write()
            .unwrap_or_else(PoisonError::into_inner);
        if let Some(existing) = map.get(&endpoint.base)
            && !existing.cancel.is_cancelled()
        {
            return Err(HlsRegistryError::PathInUse(endpoint.base.clone()));
        }
        map.insert(endpoint.base.clone(), Arc::clone(&endpoint));
        Ok(HlsRegistration {
            registry: self.clone(),
            endpoint,
        })
    }
}

/// Keeps an endpoint registered; dropping it unregisters the base path.
#[derive(Debug)]
struct HlsRegistration {
    registry: HlsRegistry,
    endpoint: Arc<HlsEndpoint>,
}

impl Drop for HlsRegistration {
    fn drop(&mut self) {
        let mut map = self
            .registry
            .endpoints
            .write()
            .unwrap_or_else(PoisonError::into_inner);
        if map
            .get(&self.endpoint.base)
            .is_some_and(|e| Arc::ptr_eq(e, &self.endpoint))
        {
            map.remove(&self.endpoint.base);
        }
    }
}

/// Creates [`Output`]s for an HLS output configuration.
#[derive(Debug, Clone)]
pub struct HlsFactory {
    stream: StreamId,
    output: OutputId,
    base: String,
    segment_s: u32,
    window: usize,
    registry: PlayRegistry,
}

impl HlsFactory {
    /// Validates the output configuration of stream `stream_id` and builds the factory.
    pub fn new(
        stream_id: &str,
        cfg: &HlsOutput,
        registry: PlayRegistry,
    ) -> Result<Self, OutputBuildError> {
        if cfg.container != HlsContainer::Ts {
            return Err(OutputBuildError::Unsupported("hls.container=fmp4"));
        }
        let base = cfg
            .path
            .as_deref()
            .unwrap_or(DEFAULT_PATH)
            .replace("{id}", stream_id);
        let base = base.trim_end_matches('/').to_owned();
        if !base.starts_with('/') || base.contains(['?', '#']) || base.contains("//") {
            return Err(OutputBuildError::Invalid(format!(
                "invalid HLS path `{base}`: it must start with `/` and contain no `?`, `#` or `//`"
            )));
        }
        if base.is_empty() || base == "/api" || base.starts_with("/api/") {
            return Err(OutputBuildError::Invalid(format!(
                "HLS path `{base}` is reserved"
            )));
        }
        if cfg.segment_s == 0 || cfg.window == 0 {
            return Err(OutputBuildError::Invalid(
                "segment_s and window must be at least 1".into(),
            ));
        }
        Ok(Self {
            stream: StreamId::new(stream_id),
            output: OutputId::new(&cfg.id),
            base,
            segment_s: cfg.segment_s,
            window: cfg.window as usize,
            registry,
        })
    }

    /// The base path (`{base}/index.m3u8` is the playlist).
    pub fn base(&self) -> &str {
        &self.base
    }
}

impl OutputFactory for HlsFactory {
    fn create(&self) -> Result<Box<dyn Output>, OutputError> {
        Ok(Box::new(HlsTask {
            factory: self.clone(),
        }))
    }
}

#[derive(Debug)]
struct HlsTask {
    factory: HlsFactory,
}

/// First sequence number: the Unix time in seconds (see the module documentation).
fn first_sequence() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

#[async_trait]
impl Output for HlsTask {
    async fn run(self: Box<Self>, ctx: OutputCtx) -> Result<(), OutputError> {
        let f = &self.factory;
        let OutputCtx {
            mut bus,
            status,
            cancel,
            stats,
            ..
        } = ctx;
        let store = Arc::new(SegmentStore::new(StoreConfig::new(
            f.window,
            first_sequence(),
        )));
        let endpoint = Arc::new(HlsEndpoint {
            base: f.base.clone(),
            stream: f.stream.clone(),
            output: f.output.clone(),
            store: Arc::clone(&store),
            segment_s: f.segment_s,
            cancel: cancel.clone(),
            stats: Arc::clone(&stats),
            sessions: f.registry.sessions().clone(),
            clients: Mutex::default(),
        });
        let _registration = f
            .registry
            .hls()
            .register(Arc::clone(&endpoint))
            .map_err(|e| OutputError::Other(e.to_string()))?;
        status.send_replace(OutputStatus::Running);

        let mut cutter = Cutter::new(CutterConfig::new(Duration::from_secs(u64::from(
            f.segment_s,
        ))));
        let mut finished = Vec::new();
        let mut sweep = tokio::time::interval(SWEEP_INTERVAL);
        sweep.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        loop {
            tokio::select! {
                biased;
                () = cancel.cancelled() => break,
                _ = sweep.tick() => endpoint.expire_sessions(Instant::now()),
                received = bus.recv() => match received {
                    Ok(chunk) => cutter.push(chunk.data(), chunk.recv(), &mut finished),
                    Err(RecvError::Lagged(n)) => {
                        stats.lag_events.inc();
                        stats.dropped_chunks.add(n);
                        cutter.discontinuity(&mut finished);
                    }
                    Err(RecvError::Closed) => break,
                },
            }
            for segment in finished.drain(..) {
                store.push(segment);
            }
        }
        endpoint.close_all();
        Ok(())
    }
}

#[cfg(test)]
#[path = "hls_tests.rs"]
mod tests;
