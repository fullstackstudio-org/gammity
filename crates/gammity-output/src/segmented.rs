//! Shared parts of the segmented HTTP outputs (HLS and DASH): client sessions without a
//! connection, the CMAF remux pipeline, the registry of base paths and base path checks.

use std::collections::HashMap;
use std::net::{IpAddr, SocketAddr};
use std::sync::{Arc, Mutex, PoisonError, RwLock};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use bytes::Bytes;
use gammity_config::model::{SubtitleMode, SubtitleTrack, SubtitleTracks, Subtitles};
use gammity_core::access::{AccessRequest, Decision, supervise};
use gammity_core::session::{REASON_STREAM_STOPPED, REASON_TIMEOUT};
use gammity_core::stats::OutputStats;
use gammity_core::{
    NewSession, OutputId, OutputStatus, Session, SessionGuard, SessionProtocol, SessionRegistry,
    StreamId,
};
use gammity_segment::subtitles::{
    Selection, Source, SubtitlePipeline, SubtitleStore, SubtitleStoreConfig, TrackSpec, Window,
};
use gammity_segment::{
    CmafSegment, CmafStore, Cutter, CutterConfig, Packaged, Packager, PackagerConfig, Segment,
};
use tokio::sync::watch;
use tokio_util::sync::CancellationToken;

use crate::{OutputBuildError, PlayRegistryError};

/// How long a session closed by an administrator stays refused after its last request.
pub const CLOSED_LINGER: Duration = Duration::from_secs(30);
/// Sessions expire after this many segment durations without a request.
const EXPIRE_SEGMENTS: u32 = 3;

/// An admitted request: what was asked and what the access policy answered.
#[derive(Clone)]
pub struct SegmentAdmission {
    /// The access request of the client (re-sent, marked as a re-check, on every re-check).
    pub request: AccessRequest,
    /// The decision that admitted it.
    pub decision: Decision,
}

impl std::fmt::Debug for SegmentAdmission {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        // The request may hold credentials; show only the decision.
        f.debug_struct("SegmentAdmission")
            .field("decision", &self.decision)
            .finish_non_exhaustive()
    }
}

/// What the router knows about the client of one HLS or DASH request.
#[derive(Debug, Clone, Default)]
pub struct SegmentClient {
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
    pub admission: Option<SegmentAdmission>,
    /// The raw `token` query parameter, if any (session key; never displayed).
    pub token: Option<String>,
    /// Query parameters, already sanitised (see `gammity_core::session::sanitize_query`).
    pub query: Vec<(String, String)>,
    /// The raw query string, appended to the URIs of playlists and manifests so a token
    /// travels along to the segment requests.
    pub raw_query: Option<String>,
}

impl SegmentClient {
    /// `?{raw query}` for the URIs of a playlist or manifest, or empty.
    pub fn uri_suffix(&self) -> String {
        self.raw_query
            .as_deref()
            .filter(|q| !q.is_empty())
            .map(|q| format!("?{q}"))
            .unwrap_or_default()
    }
}

/// Session key of a client.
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

/// The sessions of the clients of one segmented output. A client is known by its `token`
/// query parameter, else by its address plus `User-Agent`; its session opens at the first
/// request and ends after three segment durations without one.
#[derive(Debug)]
pub(crate) struct ClientSessions {
    stream: StreamId,
    output: OutputId,
    protocol: SessionProtocol,
    segment_s: u32,
    cancel: CancellationToken,
    stats: Arc<OutputStats>,
    sessions: SessionRegistry,
    clients: Mutex<HashMap<ClientKey, Entry>>,
}

impl ClientSessions {
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn new(
        stream: StreamId,
        output: OutputId,
        protocol: SessionProtocol,
        segment_s: u32,
        cancel: CancellationToken,
        stats: Arc<OutputStats>,
        sessions: SessionRegistry,
    ) -> Self {
        Self {
            stream,
            output,
            protocol,
            segment_s,
            cancel,
            stats,
            sessions,
            clients: Mutex::default(),
        }
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, HashMap<ClientKey, Entry>> {
        self.clients.lock().unwrap_or_else(PoisonError::into_inner)
    }

    pub(crate) fn len(&self) -> usize {
        self.lock().len()
    }

    fn expire_after(&self) -> Duration {
        Duration::from_secs(u64::from(self.segment_s.max(1)) * u64::from(EXPIRE_SEGMENTS))
    }

    /// Finds or opens the session of `client` and marks it as seen. `None` when the session
    /// was closed by an administrator.
    pub(crate) fn touch(&self, client: SegmentClient) -> Option<Arc<Session>> {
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
                    protocol: self.protocol,
                    peer_info: None,
                    user: client.user,
                    query: client.query,
                    parent_cancel: self.cancel.clone(),
                },
                None,
            )
            .ok()?;
        let session = Arc::clone(guard.session());
        if let Some(SegmentAdmission { request, decision }) = &admission {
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

    /// Counts `len` bytes sent to `session` (and to the output).
    pub(crate) fn sent(&self, session: &Session, len: usize) {
        session.bytes_sent.add(len as u64);
        session.chunks_sent.inc();
        self.stats.bytes.add(len as u64);
        self.stats.chunks.inc();
    }

    /// Ends the sessions of clients that made no request for three segment durations, and
    /// forgets refused clients after [`CLOSED_LINGER`].
    pub(crate) fn expire(&self, now: Instant) {
        let expire = self.expire_after();
        let wall = SystemTime::now();
        let segment = Duration::from_secs(u64::from(self.segment_s.max(1)));
        let mut clients = self.lock();
        clients.retain(|_, entry| match entry {
            Entry::Live { guard, last_seen } => {
                if guard.session().is_closed() {
                    *entry = Entry::Closed {
                        last_seen: *last_seen,
                    };
                    return true;
                }
                let idle = now.saturating_duration_since(*last_seen);
                if idle < expire {
                    return true;
                }
                // The viewer is gone. It watched until about the end of the last segment it
                // fetched, which is the end of the session (not the later moment of this sweep).
                let session = guard.session();
                session.close(REASON_TIMEOUT);
                session.set_ended_at(wall.checked_sub(idle).unwrap_or(wall) + segment);
                false
            }
            Entry::Closed { last_seen } => {
                now.saturating_duration_since(*last_seen) < CLOSED_LINGER
            }
        });
    }

    /// Ends every session (the output stops).
    pub(crate) fn close_all(&self) {
        let mut clients = self.lock();
        for entry in clients.values() {
            if let Entry::Live { guard, .. } = entry {
                guard.session().close(REASON_STREAM_STOPPED);
            }
        }
        clients.clear();
    }
}

/// First sequence number of an output: the Unix time in seconds, so sequence numbers keep
/// increasing over output restarts (a segment name never refers to other content, which
/// is what makes the long, immutable cache lifetime of segments safe).
pub(crate) fn first_sequence() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

/// The base path of a segmented output from its `path` template (`{id}` is the stream id),
/// checked: it starts with `/`, has no `?`, `#` or `//` and is not below `/api`.
pub(crate) fn base_path(
    template: Option<&str>,
    default: &str,
    stream_id: &str,
    label: &str,
) -> Result<String, OutputBuildError> {
    let base = template.unwrap_or(default).replace("{id}", stream_id);
    let base = base.trim_end_matches('/').to_owned();
    if !base.starts_with('/') || base.contains(['?', '#']) || base.contains("//") {
        return Err(OutputBuildError::Invalid(format!(
            "invalid {label} path `{base}`: it must start with `/` and contain no `?`, `#` or `//`"
        )));
    }
    if base.is_empty() || base == "/api" || base.starts_with("/api/") {
        return Err(OutputBuildError::Invalid(format!(
            "{label} path `{base}` is reserved"
        )));
    }
    Ok(base)
}

/// A track key as the packager makes them (`video_1764300000`): lowercase letters, digits
/// and `_`, at most 64 characters.
pub(crate) fn valid_track_key(key: &str) -> bool {
    !key.is_empty()
        && key.len() <= 64
        && key
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_')
}

/// Parses `{digits}{suffix}` into the number.
pub(crate) fn parse_sequence(name: &str, suffix: &str) -> Option<u64> {
    let digits = name.strip_suffix(suffix)?;
    if digits.is_empty() || digits.len() > 20 || !digits.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    digits.parse().ok()
}

/// The subtitle selection of an output's `subtitles` setting (`None`: off).
pub(crate) fn subtitle_selection(cfg: &Subtitles) -> Option<Selection> {
    if cfg.is_off() {
        return None;
    }
    Some(match cfg.tracks() {
        SubtitleTracks::Mode(SubtitleMode::Auto) => Selection::Auto,
        SubtitleTracks::Mode(SubtitleMode::Off) => return None,
        SubtitleTracks::List(list) => Selection::Tracks(
            list.into_iter()
                .map(|t| match t {
                    SubtitleTrack::Teletext { page, language } => TrackSpec {
                        source: Source::Teletext { page },
                        language,
                    },
                    SubtitleTrack::Cea608 { channel, language } => TrackSpec {
                        source: Source::Cea608 { channel },
                        language,
                    },
                })
                .collect(),
        ),
    })
}

/// A subtitle store and pipeline for `selection`, keeping `window` segments listed.
pub(crate) fn subtitle_pipeline(
    selection: Option<&Selection>,
    window: usize,
) -> Option<SubtitlePipeline> {
    selection.map(|s| {
        let store = Arc::new(SubtitleStore::new(SubtitleStoreConfig::new(window)));
        SubtitlePipeline::new(s.clone(), store)
    })
}

/// Signed distance from `from` to `to` on the 33-bit PTS clock.
fn pts_delta(to: u64, from: u64) -> i64 {
    let d = to.wrapping_sub(from) & ((1 << 33) - 1);
    if d >= 1 << 32 {
        d as i64 - (1 << 33)
    } else {
        d as i64
    }
}

/// Where a remuxed segment sits on the CMAF timeline, for its subtitles: the anchor track
/// (video, else the first track) maps its first sample's source timestamp to its decode
/// time, and the same offset applies to the TS segment's start PTS.
fn cmaf_window(ts: &Segment, cmaf: &CmafSegment) -> Option<Window> {
    let anchor = cmaf.period.track_named("video").map_or(0, |(i, _)| i);
    let track = cmaf.period.tracks.get(anchor)?;
    let fragment = cmaf.fragments.get(anchor)?;
    let base_90k = fragment.base_time * 90_000 / u64::from(track.timescale.max(1));
    let raw_start = ts.start_pts.unwrap_or(fragment.source_dts);
    let local = i64::try_from(base_90k).ok()? + pts_delta(raw_start, fragment.source_dts);
    Some(Window {
        raw_start,
        duration_90k: cmaf.duration_90k,
        local_start: u64::try_from(local).ok()?,
        discontinuity: cmaf.period.id == cmaf.sequence && cmaf.period.ordinal > 0,
    })
}

/// The subtitle window of a TS segment (the stream PTS is the timeline).
pub(crate) fn ts_window(ts: &Segment) -> Option<Window> {
    let start = ts.start_pts?;
    Some(Window {
        raw_start: start,
        duration_90k: ts.duration_90k,
        local_start: start,
        discontinuity: ts.discontinuity,
    })
}

/// Feeds the stream to a cutter and a CMAF packager and keeps the results in a store.
#[derive(Debug)]
pub(crate) struct CmafPipeline {
    cutter: Cutter,
    packager: Packager,
    store: Arc<CmafStore>,
    next_sequence: u64,
    finished: Vec<Segment>,
    /// Why the program cannot be remuxed (shared with the endpoint).
    unsupported: Arc<RwLock<Option<String>>>,
    subtitles: Option<SubtitlePipeline>,
    ads: Option<crate::ad_markers::AdMarkers>,
}

impl CmafPipeline {
    pub(crate) fn new(
        segment_s: u32,
        store: Arc<CmafStore>,
        unsupported: Arc<RwLock<Option<String>>>,
    ) -> Self {
        let target = Duration::from_secs(u64::from(segment_s.max(1)));
        Self {
            cutter: Cutter::new(CutterConfig::new(target)),
            packager: Packager::new(PackagerConfig { target }),
            store,
            next_sequence: first_sequence(),
            finished: Vec::new(),
            unsupported,
            subtitles: None,
            ads: None,
        }
    }

    /// Adds SCTE-35 ad markers (and split points).
    pub(crate) fn with_ad_markers(mut self, ads: Option<crate::ad_markers::AdMarkers>) -> Self {
        self.ads = ads;
        self
    }

    /// Adds subtitles: every remuxed segment's subtitles go into the pipeline's store.
    pub(crate) fn with_subtitles(mut self, subtitles: Option<SubtitlePipeline>) -> Self {
        self.subtitles = subtitles;
        self
    }

    /// Feeds a chunk of the stream.
    pub(crate) fn push(&mut self, data: &Bytes, recv: Instant) {
        if let Some(ads) = &mut self.ads {
            ads.push(data, &mut self.cutter);
        }
        self.cutter.push(data, recv, &mut self.finished);
    }

    /// The bus dropped chunks.
    pub(crate) fn lagged(&mut self) {
        self.cutter.discontinuity(&mut self.finished);
    }

    /// Remuxes the finished segments and updates the status.
    pub(crate) fn drain(&mut self, status: &watch::Sender<OutputStatus>) {
        for segment in std::mem::take(&mut self.finished) {
            let sequence = self.next_sequence;
            self.next_sequence += 1;
            if let Some(ads) = &self.ads {
                ads.on_segment(sequence, &segment);
            }
            let mut window = None;
            match self.packager.push(&segment, sequence, SystemTime::now()) {
                Packaged::Segment(s) => {
                    self.set_unsupported(None, status);
                    window = cmaf_window(&segment, &s);
                    self.store.push(s);
                }
                Packaged::Unsupported(reason) => self.set_unsupported(Some(reason), status),
                Packaged::Pending => {}
            }
            if let Some(subs) = &mut self.subtitles {
                subs.push(&segment, sequence, window);
            }
        }
    }

    fn set_unsupported(&self, reason: Option<String>, status: &watch::Sender<OutputStatus>) {
        let mut current = self
            .unsupported
            .write()
            .unwrap_or_else(PoisonError::into_inner);
        if *current == reason {
            return;
        }
        match &reason {
            Some(r) => {
                tracing::warn!(reason = %r, "output cannot remux the stream");
                self.store.clear();
                status.send_replace(OutputStatus::UnsupportedCodec { reason: r.clone() });
            }
            None => {
                status.send_replace(OutputStatus::Running);
            }
        }
        *current = reason;
    }
}

/// The latest segment of a store, when it has at least `min` segments.
pub(crate) fn ready_segments(store: &CmafStore, min: usize) -> Option<Vec<Arc<CmafSegment>>> {
    let segments = store.playlist_segments();
    (segments.len() >= min).then_some(segments)
}

/// Something registered under a base path.
pub(crate) trait Based {
    fn base(&self) -> &str;
    fn cancelled(&self) -> bool;
}

/// The base paths of the running outputs of one kind.
#[derive(Debug)]
pub(crate) struct PathRegistry<E> {
    endpoints: Arc<RwLock<HashMap<String, Arc<E>>>>,
}

impl<E> Default for PathRegistry<E> {
    fn default() -> Self {
        Self {
            endpoints: Arc::default(),
        }
    }
}

impl<E> Clone for PathRegistry<E> {
    fn clone(&self) -> Self {
        Self {
            endpoints: Arc::clone(&self.endpoints),
        }
    }
}

impl<E: Based> PathRegistry<E> {
    pub(crate) fn get(&self, base: &str) -> Option<Arc<E>> {
        self.endpoints
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .get(base)
            .cloned()
    }

    pub(crate) fn bases(&self) -> Vec<String> {
        let mut v: Vec<String> = self
            .endpoints
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .keys()
            .cloned()
            .collect();
        v.sort();
        v
    }

    pub(crate) fn register(&self, endpoint: Arc<E>) -> Result<Registration<E>, PlayRegistryError> {
        let mut map = self
            .endpoints
            .write()
            .unwrap_or_else(PoisonError::into_inner);
        if let Some(existing) = map.get(endpoint.base())
            && !existing.cancelled()
        {
            return Err(PlayRegistryError::PathInUse(endpoint.base().to_owned()));
        }
        map.insert(endpoint.base().to_owned(), Arc::clone(&endpoint));
        Ok(Registration {
            registry: self.clone(),
            endpoint,
        })
    }
}

/// Keeps an endpoint registered; dropping it unregisters the base path.
#[derive(Debug)]
pub(crate) struct Registration<E: Based> {
    registry: PathRegistry<E>,
    endpoint: Arc<E>,
}

impl<E: Based> Drop for Registration<E> {
    fn drop(&mut self) {
        let mut map = self
            .registry
            .endpoints
            .write()
            .unwrap_or_else(PoisonError::into_inner);
        if map
            .get(self.endpoint.base())
            .is_some_and(|e| Arc::ptr_eq(e, &self.endpoint))
        {
            map.remove(self.endpoint.base());
        }
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    /// Keeps the ends the registry reports.
    #[derive(Debug, Default)]
    struct Ends(Mutex<Vec<gammity_core::SessionEnd>>);

    impl gammity_core::SessionObserver for Ends {
        fn opened(&self, _: &Session) {}
        fn ended(&self, end: &gammity_core::SessionEnd) {
            self.0
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .push(end.clone());
        }
    }

    fn client(ip: [u8; 4], user_agent: &str) -> SegmentClient {
        SegmentClient {
            remote: Some(SocketAddr::from((ip, 4000))),
            user_agent: Some(user_agent.to_owned()),
            ..SegmentClient::default()
        }
    }

    #[test]
    fn an_idle_client_is_one_session_that_ends_at_its_last_request_plus_a_segment() {
        let registry = SessionRegistry::new();
        let ends = Arc::new(Ends::default());
        registry.set_observer(Arc::clone(&ends) as Arc<dyn gammity_core::SessionObserver>);
        let sessions = ClientSessions::new(
            StreamId::new("news"),
            OutputId::new("hls"),
            SessionProtocol::Hls,
            4,
            CancellationToken::new(),
            Arc::new(OutputStats::default()),
            registry.clone(),
        );
        // A playlist and two segments from one player are one session, not three.
        let first = sessions.touch(client([192, 0, 2, 5], "player")).unwrap();
        sessions.sent(&first, 1000);
        let again = sessions.touch(client([192, 0, 2, 5], "player")).unwrap();
        sessions.sent(&again, 5000);
        sessions.sent(
            &sessions.touch(client([192, 0, 2, 5], "player")).unwrap(),
            5000,
        );
        assert_eq!(registry.len(), 1);
        // Another player is another session.
        sessions.touch(client([192, 0, 2, 6], "other")).unwrap();
        assert_eq!(registry.len(), 2);

        // Within three segments (12 s) nothing ends; after that both do, as timeouts.
        sessions.expire(Instant::now() + Duration::from_secs(11));
        assert_eq!(registry.len(), 2);
        sessions.expire(Instant::now() + Duration::from_secs(13));
        assert!(registry.is_empty());

        let ends = ends.0.lock().unwrap_or_else(PoisonError::into_inner);
        assert_eq!(ends.len(), 2);
        let end = ends
            .iter()
            .find(|e| e.snapshot.user_agent.as_deref() == Some("player"))
            .unwrap();
        assert_eq!(end.reason, "timeout");
        assert_eq!(end.snapshot.bytes_sent, 11_000);
        // Not 13 seconds after the start (the sweep), but at most the last request plus one
        // segment of 4 s, and never in the future.
        assert!(
            end.snapshot.age <= Duration::from_secs(5),
            "{:?}",
            end.snapshot.age
        );
        assert!(end.ended_at <= SystemTime::now());
    }

    #[test]
    fn stopping_the_output_ends_every_session_as_stream_stopped() {
        let registry = SessionRegistry::new();
        let ends = Arc::new(Ends::default());
        registry.set_observer(Arc::clone(&ends) as Arc<dyn gammity_core::SessionObserver>);
        let sessions = ClientSessions::new(
            StreamId::new("news"),
            OutputId::new("hls"),
            SessionProtocol::Dash,
            4,
            CancellationToken::new(),
            Arc::new(OutputStats::default()),
            registry,
        );
        sessions.touch(client([192, 0, 2, 5], "player")).unwrap();
        sessions.close_all();
        let ends = ends.0.lock().unwrap_or_else(PoisonError::into_inner);
        assert_eq!(ends.len(), 1);
        assert_eq!(ends[0].reason, "stream_stopped");
    }

    #[test]
    fn names_and_paths() {
        assert!(valid_track_key("video_1764300000"));
        assert!(valid_track_key("audio0_1"));
        assert!(!valid_track_key("../x"));
        assert!(!valid_track_key(""));
        assert!(!valid_track_key("Video"));
        assert_eq!(parse_sequence("12.m4s", ".m4s"), Some(12));
        assert_eq!(parse_sequence(".m4s", ".m4s"), None);
        assert_eq!(parse_sequence("1x.m4s", ".m4s"), None);
        assert_eq!(
            base_path(None, "/dash/{id}", "tv1", "DASH").unwrap(),
            "/dash/tv1"
        );
        assert!(base_path(Some("/api/x"), "/dash/{id}", "tv1", "DASH").is_err());
        assert!(base_path(Some("x"), "/dash/{id}", "tv1", "DASH").is_err());
    }
}
