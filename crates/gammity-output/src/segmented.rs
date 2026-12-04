//! Shared parts of the segmented HTTP outputs (HLS and DASH): client sessions without a
//! connection, the CMAF remux pipeline, the registry of base paths and base path checks.

use std::collections::HashMap;
use std::net::{IpAddr, SocketAddr};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, PoisonError, RwLock};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use bytes::Bytes;
use gammity_config::model::{
    SubtitleFormat, SubtitleMode, SubtitleTrack, SubtitleTracks, Subtitles,
};
use gammity_core::access::{
    AccessRequest, Decision, NoticeTarget, OnLimit, REASON_REPLACED, supervise,
};
use gammity_core::session::{REASON_STREAM_STOPPED, REASON_TIMEOUT};
use gammity_core::stats::OutputStats;
use gammity_core::{
    NewSession, OutputId, OutputStatus, Session, SessionGuard, SessionProtocol, SessionRegistry,
    StreamId,
};
use gammity_segment::subtitles::{
    self, Selection, Source, SubtitlePipeline, SubtitleStore, SubtitleStoreConfig, TrackSpec,
    Window,
};
use gammity_segment::{
    CmafSegment, CmafStore, Cut, Cutter, CutterConfig, Packaged, Packager, PackagerConfig,
    PackagerResume, PartOutcome, Segment,
};
use tokio::sync::watch;
use tokio_util::sync::CancellationToken;

use crate::notice_splice::NoticePlan;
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
    /// Switched to the notice stream of the per-viewer limit (`on_limit: "notice"`): `guard`
    /// is the session of the notice stream, `plan` how the output splices it in.
    Noticed {
        guard: SessionGuard,
        plan: Arc<NoticePlan>,
        last_seen: Instant,
    },
    /// Closed by an administrator; refused until `last_seen + CLOSED_LINGER`.
    Closed { last_seen: Instant },
}

/// What [`ClientSessions::touch_existing`] found.
#[derive(Debug)]
pub enum KnownClient {
    /// A live session (now marked as seen).
    Live(Arc<Session>),
    /// Closed by an administrator.
    Closed,
    /// No session yet.
    Unknown,
}

/// Decides, when the per-viewer limit picks a session, how the output splices the notice
/// stream into the session's playlists or manifest; `None` when it cannot (the session then
/// ends as with `kill_oldest`).
pub(crate) type NoticePlanner = Arc<dyn Fn(&NoticeTarget) -> Option<NoticePlan> + Send + Sync>;

/// The [`NoticePlanner`] of an output whose sessions can switch to a notice stream.
#[derive(Clone)]
struct NoticeSwitch(NoticePlanner);

impl std::fmt::Debug for NoticeSwitch {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("NoticeSwitch")
    }
}

/// Whether the admission comes with a per-viewer limit that switches to a notice stream.
fn wants_notice(admission: Option<&SegmentAdmission>) -> bool {
    admission
        .and_then(|a| a.decision.grant.as_ref())
        .and_then(|g| g.limit.as_ref())
        .is_some_and(|l| l.on_limit == OnLimit::Notice && l.notice.is_some())
}

type ClientMap = Arc<Mutex<HashMap<ClientKey, Entry>>>;

fn lock_map(
    map: &Mutex<HashMap<ClientKey, Entry>>,
) -> std::sync::MutexGuard<'_, HashMap<ClientKey, Entry>> {
    map.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Waits until the per-viewer limit picks `old` for the notice stream (or `old` ends), then
/// switches its client: [`switch_to_notice`].
async fn watch_notice(
    clients: ClientMap,
    key: ClientKey,
    old: Arc<Session>,
    mut requests: watch::Receiver<Option<NoticeTarget>>,
    planner: NoticePlanner,
    sessions: SessionRegistry,
) {
    let target = loop {
        if let Some(target) = requests.borrow_and_update().clone() {
            break target;
        }
        tokio::select! {
            () = old.cancel_token().cancelled() => return,
            changed = requests.changed() => {
                if changed.is_err() {
                    return;
                }
            }
        }
    };
    switch_to_notice(&clients, key, &old, &target, &planner, &sessions);
}

/// Switches the client of `old` to the notice stream at once (a request-based client may not
/// ask for anything within the grace the core gives): the output plans the splice, a session
/// of the notice stream opens for the same client and takes the place of `old` in the client
/// map, and `old` ends with `replaced_by_newer_session`. When the output cannot splice the
/// notice stream in (or it is not on air), `old` just ends, as with `kill_oldest`.
fn switch_to_notice(
    clients: &Mutex<HashMap<ClientKey, Entry>>,
    key: ClientKey,
    old: &Session,
    target: &NoticeTarget,
    planner: &NoticePlanner,
    sessions: &SessionRegistry,
) {
    // Lock order as in `touch`: the client map, then the session registry.
    let mut map = lock_map(clients);
    let current = matches!(
        map.get(&key),
        Some(Entry::Live { guard, .. }) if guard.session().id() == old.id()
    );
    let opened = if current && !old.is_closed() {
        planner(target).and_then(|plan| {
            sessions
                .open_notice(old, target)
                .map(|(guard, _publisher)| (guard, plan))
        })
    } else {
        None
    };
    old.close(REASON_REPLACED);
    match opened {
        Some((guard, plan)) => {
            // Replacing the entry drops the guard of `old` (its session is recorded now).
            map.insert(
                key,
                Entry::Noticed {
                    guard,
                    plan: Arc::new(plan),
                    last_seen: Instant::now(),
                },
            );
        }
        None => tracing::info!(
            session = %old.id(),
            stream = %old.stream(),
            output = %old.output(),
            notice = %target.stream,
            "the notice stream cannot be spliced into this session; it ends"
        ),
    }
}

fn client_key(client: &SegmentClient) -> ClientKey {
    match &client.token {
        Some(token) if !token.is_empty() => ClientKey::Token(token.clone()),
        _ => ClientKey::Address(client.remote.map(|a| a.ip()), client.user_agent.clone()),
    }
}

/// The sessions of the clients of one segmented output. A client is known by its `token`
/// query parameter, else by its address plus `User-Agent`; its session opens at the first
/// request and ends after three segment durations without one.
#[derive(Debug)]
pub struct ClientSessions {
    stream: StreamId,
    output: OutputId,
    protocol: SessionProtocol,
    segment_s: u32,
    cancel: CancellationToken,
    stats: Arc<OutputStats>,
    sessions: SessionRegistry,
    clients: ClientMap,
    /// Set when the sessions can switch to the notice stream of the per-viewer limit.
    notice: Option<NoticeSwitch>,
    /// Requests waiting (LL-HLS blocking requests) per client key. A client with a waiting
    /// request is active: its session does not expire meanwhile.
    waiters: Mutex<HashMap<ClientKey, usize>>,
}

/// One waiting request of a client, counted in [`ClientSessions::begin_wait`]; dropping it
/// (the answer is ready, or the client went away) ends the wait.
#[derive(Debug)]
pub(crate) struct WaitGuard<'a> {
    sessions: &'a ClientSessions,
    key: ClientKey,
}

impl Drop for WaitGuard<'_> {
    fn drop(&mut self) {
        let mut waiters = self.sessions.lock_waiters();
        if let Some(n) = waiters.get_mut(&self.key) {
            *n -= 1;
            if *n == 0 {
                waiters.remove(&self.key);
            }
        }
    }
}

impl ClientSessions {
    /// Sessions of `output` of `stream` with `protocol`; they expire after three times
    /// `segment_s` without a request and end when `cancel` fires.
    #[allow(clippy::too_many_arguments)]
    pub fn new(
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
            clients: ClientMap::default(),
            notice: None,
            waiters: Mutex::default(),
        }
    }

    /// Lets the sessions switch to the notice stream of the per-viewer limit
    /// (`on_limit: "notice"`): `planner` tells how the output splices it in.
    #[must_use]
    pub(crate) fn with_notice(mut self, planner: NoticePlanner) -> Self {
        self.notice = Some(NoticeSwitch(planner));
        self
    }

    /// The notice session of `client` and how its notice is spliced in, while it plays
    /// (marks the client as seen).
    pub(crate) fn noticed(
        &self,
        client: &SegmentClient,
    ) -> Option<(Arc<Session>, Arc<NoticePlan>)> {
        let key = client_key(client);
        let mut clients = self.lock();
        match clients.get_mut(&key) {
            Some(Entry::Noticed {
                guard,
                plan,
                last_seen,
            }) if !guard.session().is_closed() => {
                *last_seen = Instant::now();
                Some((Arc::clone(guard.session()), Arc::clone(plan)))
            }
            _ => None,
        }
    }

    fn lock_waiters(&self) -> std::sync::MutexGuard<'_, HashMap<ClientKey, usize>> {
        self.waiters.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Starts a waiting request of `client`, unless it already has `cap` of them (then
    /// `None`). The wait counts as activity of the client until the guard is dropped.
    pub(crate) fn begin_wait(&self, client: &SegmentClient, cap: usize) -> Option<WaitGuard<'_>> {
        let key = client_key(client);
        let mut waiters = self.lock_waiters();
        let n = waiters.entry(key.clone()).or_insert(0);
        if *n >= cap {
            if *n == 0 {
                waiters.remove(&key);
            }
            return None;
        }
        *n += 1;
        Some(WaitGuard {
            sessions: self,
            key,
        })
    }

    /// Requests of `client` waiting now.
    #[cfg(test)]
    pub(crate) fn waiting(&self, client: &SegmentClient) -> usize {
        self.lock_waiters()
            .get(&client_key(client))
            .copied()
            .unwrap_or(0)
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, HashMap<ClientKey, Entry>> {
        lock_map(&self.clients)
    }

    /// Number of known clients (live and recently closed).
    #[must_use]
    pub fn len(&self) -> usize {
        self.lock().len()
    }

    /// No client is known.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.lock().is_empty()
    }

    fn expire_after(&self) -> Duration {
        Duration::from_secs(u64::from(self.segment_s.max(1)) * u64::from(EXPIRE_SEGMENTS))
    }

    /// Finds or opens the session of `client` and marks it as seen. `None` when the session
    /// was closed by an administrator.
    pub fn touch(&self, client: SegmentClient) -> Option<Arc<Session>> {
        let key = client_key(&client);
        let now = Instant::now();
        let admission = client.admission.clone();
        let mut clients = self.lock();
        match clients.get_mut(&key) {
            Some(
                Entry::Live { guard, last_seen }
                | Entry::Noticed {
                    guard, last_seen, ..
                },
            ) => {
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
        // A session the per-viewer limit may switch to the notice stream says so before it is
        // admitted (the limit may pick an older session of the viewer at once).
        let notice = self
            .notice
            .as_ref()
            .filter(|_| wants_notice(admission.as_ref()))
            .and_then(|n| {
                let runtime = tokio::runtime::Handle::try_current().ok()?;
                Some((runtime, n.0.clone(), session.notice_requests()))
            });
        if let Some(SegmentAdmission { request, decision }) = &admission {
            supervise(self.sessions.access(), request, decision, &session);
        }
        if let Some((runtime, planner, requests)) = notice {
            runtime.spawn(watch_notice(
                Arc::clone(&self.clients),
                key.clone(),
                Arc::clone(&session),
                requests,
                planner,
                self.sessions.clone(),
            ));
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

    /// Marks the session of `client` as seen, if it has one; never opens a session (a key
    /// request belongs to the session its playlist and segments opened).
    pub fn touch_existing(&self, client: &SegmentClient) -> KnownClient {
        let key = client_key(client);
        let now = Instant::now();
        let mut clients = self.lock();
        match clients.get_mut(&key) {
            Some(
                Entry::Live { guard, last_seen }
                | Entry::Noticed {
                    guard, last_seen, ..
                },
            ) => {
                if guard.session().is_closed() {
                    clients.insert(key, Entry::Closed { last_seen: now });
                    return KnownClient::Closed;
                }
                *last_seen = now;
                KnownClient::Live(Arc::clone(guard.session()))
            }
            Some(Entry::Closed { last_seen }) => {
                *last_seen = now;
                KnownClient::Closed
            }
            None => KnownClient::Unknown,
        }
    }

    /// Counts `len` bytes sent to `session` (and to the output).
    pub fn sent(&self, session: &Session, len: usize) {
        session.bytes_sent.add(len as u64);
        session.chunks_sent.inc();
        self.stats.bytes.add(len as u64);
        self.stats.chunks.inc();
    }

    /// Ends the sessions of clients that made no request for three segment durations, and
    /// forgets refused clients after [`CLOSED_LINGER`].
    pub fn expire(&self, now: Instant) {
        let expire = self.expire_after();
        let wall = SystemTime::now();
        let segment = Duration::from_secs(u64::from(self.segment_s.max(1)));
        let mut clients = self.lock();
        // Lock order: clients, then waiters (`begin_wait` and `WaitGuard` take only waiters).
        let waiters = self.lock_waiters();
        clients.retain(|key, entry| match entry {
            Entry::Live { guard, last_seen }
            | Entry::Noticed {
                guard, last_seen, ..
            } => {
                if guard.session().is_closed() {
                    *entry = Entry::Closed {
                        last_seen: *last_seen,
                    };
                    return true;
                }
                if waiters.contains_key(key) {
                    // A request of the client is waiting: it is still watching.
                    *last_seen = now;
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
    pub fn close_all(&self) {
        let mut clients = self.lock();
        for entry in clients.values() {
            if let Entry::Live { guard, .. } | Entry::Noticed { guard, .. } = entry {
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

/// Which subtitle formats an output offers (the `formats` of its `subtitles` setting, as far
/// as the protocol has them).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct SubtitleOffer {
    /// WebVTT renditions (HLS) or `wvtt` adaptation sets (DASH).
    pub webvtt: bool,
    /// TTML in fMP4 (`stpp`) adaptation sets (DASH only).
    pub ttml: bool,
    /// The `{base}/sub0.srt` downloads.
    pub srt: bool,
}

impl SubtitleOffer {
    /// What `cfg` asks for from an HLS (`dash == false`) or DASH output.
    pub(crate) fn new(cfg: &Subtitles, dash: bool) -> Self {
        let formats = cfg.formats();
        Self {
            webvtt: formats.contains(&SubtitleFormat::Webvtt),
            ttml: dash && formats.contains(&SubtitleFormat::Ttml),
            srt: formats.contains(&SubtitleFormat::Srt),
        }
    }

    fn any(self) -> bool {
        self.webvtt || self.ttml || self.srt
    }
}

/// The subtitle selection of an output's `subtitles` setting (`None`: off, or no format
/// that this kind of output offers).
pub(crate) fn subtitle_selection(cfg: &Subtitles, dash: bool) -> Option<Selection> {
    if cfg.is_off() || !SubtitleOffer::new(cfg, dash).any() {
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
                    SubtitleTrack::Dvb { pid, language, .. } => TrackSpec {
                        source: Source::DvbSubtitle {
                            pid: pid.unwrap_or(0),
                            composition_page: 0,
                        },
                        language,
                    },
                })
                .collect(),
        ),
    })
}

/// A logical subtitle track name: `sub` and one or two digits (`sub0`).
pub(crate) fn valid_subtitle_name(name: &str) -> bool {
    name.strip_prefix("sub")
        .is_some_and(|n| !n.is_empty() && n.len() <= 2 && n.bytes().all(|b| b.is_ascii_digit()))
}

/// Minutes of an SRT download when the request names none.
pub(crate) const SRT_DEFAULT_MINUTES: u32 = 5;
/// The most minutes an SRT download covers.
pub(crate) const SRT_MAX_MINUTES: u32 = 30;

/// The `minutes` query parameter of an SRT request: 1 to 30 (values outside are clamped),
/// else the default.
pub(crate) fn srt_minutes(query: Option<&str>) -> u32 {
    query
        .into_iter()
        .flat_map(|q| q.split('&'))
        .filter_map(|pair| pair.split_once('='))
        .find(|(k, _)| *k == "minutes")
        .and_then(|(_, v)| v.parse::<u32>().ok())
        .map_or(SRT_DEFAULT_MINUTES, |m| m.clamp(1, SRT_MAX_MINUTES))
}

/// The SRT file of subtitle track `name` for a request with this query; `None` when the
/// store has no such track.
pub(crate) fn srt_download(
    store: &SubtitleStore,
    name: &str,
    query: Option<&str>,
) -> Option<String> {
    let index = store.track_index(name)?;
    Some(subtitles::srt::from_cues(
        &store.srt_cues(index, srt_minutes(query)),
    ))
}

/// A subtitle store for `selection`, keeping `window` segments listed (`None`: no
/// subtitles).
pub(crate) fn subtitle_store(
    selection: Option<&Selection>,
    window: usize,
) -> Option<Arc<SubtitleStore>> {
    selection.map(|_| Arc::new(SubtitleStore::new(SubtitleStoreConfig::new(window))))
}

/// A subtitle pipeline for `selection` that fills `store`.
pub(crate) fn subtitle_pipeline(
    selection: Option<&Selection>,
    store: Option<&Arc<SubtitleStore>>,
    stream: &StreamId,
) -> Option<SubtitlePipeline> {
    match (selection, store) {
        (Some(s), Some(store)) => {
            Some(SubtitlePipeline::new(s.clone(), Arc::clone(store)).with_stream(stream.as_str()))
        }
        _ => None,
    }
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

/// The state of a [`CmafPipeline`] that survives an on-demand stop.
#[derive(Debug, Clone, Copy, Default)]
pub(crate) struct CmafResume {
    next_sequence: u64,
    packager: PackagerResume,
}

/// Feeds the stream to a cutter and a CMAF packager and keeps the results in a store.
///
/// With a part target (LL-HLS, AD-28) the cutter also reports parts and the packager makes
/// one CMAF chunk per part and track of them as they close; the segment is then the
/// concatenation of its chunks (see [`Packager::push_part`]).
#[derive(Debug)]
pub(crate) struct CmafPipeline {
    cutter: Cutter,
    packager: Packager,
    store: Arc<CmafStore>,
    /// Sequence number of the segment in progress.
    next_sequence: u64,
    finished: Vec<Segment>,
    /// With a part target: what the cutter reports (parts and segments), in order.
    cuts: Option<Vec<Cut>>,
    /// Why the program cannot be remuxed (shared with the endpoint).
    unsupported: Arc<RwLock<Option<String>>>,
    subtitles: Option<SubtitlePipeline>,
    ads: Option<crate::ad_markers::AdMarkers>,
    /// A member of an ABR ladder: the shared numbering and this output's state in it.
    ladder: Option<(crate::sync::SegmentSync, crate::sync::LadderNumbering)>,
    /// The segment in progress already has its number (its first part was numbered).
    numbered: bool,
    /// The segment in progress is a partial one of a ladder member: it is left out.
    skip: bool,
}

impl CmafPipeline {
    /// A pipeline for an output that starts (`CmafResume::default()`) or carries on after an
    /// on-demand stop: sequence numbers keep increasing, the manifest keeps its availability
    /// start time and the first segment starts a new period. `part` is the part target of
    /// an output with low latency.
    pub(crate) fn resume(
        segment_s: u32,
        part: Option<Duration>,
        store: Arc<CmafStore>,
        unsupported: Arc<RwLock<Option<String>>>,
        resume: CmafResume,
    ) -> Self {
        let target = Duration::from_secs(u64::from(segment_s.max(1)));
        let mut cutter_cfg = CutterConfig::new(target);
        if let Some(part) = part {
            cutter_cfg = cutter_cfg.with_part(part);
        }
        Self {
            cutter: Cutter::new(cutter_cfg),
            packager: Packager::new(PackagerConfig { target }).with_resume(resume.packager),
            store,
            next_sequence: first_sequence().max(resume.next_sequence),
            finished: Vec::new(),
            cuts: part.map(|_| Vec::new()),
            unsupported,
            subtitles: None,
            ads: None,
            ladder: None,
            numbered: false,
            skip: false,
        }
    }

    /// Makes the pipeline a member of an ABR ladder (AD-36): grid cuts, the shared numbering
    /// and the shared timeline of `sync`.
    pub(crate) fn with_ladder(mut self, sync: Option<crate::sync::SegmentSync>) -> Self {
        if let Some(sync) = sync {
            let cfg = *self.cutter.config();
            self.cutter = Cutter::new(cfg.with_grid());
            let packager = std::mem::replace(
                &mut self.packager,
                Packager::new(PackagerConfig { target: cfg.target }),
            );
            self.packager = packager.with_anchor(sync.anchor());
            self.ladder = Some((sync, crate::sync::LadderNumbering::default()));
        }
        self
    }

    /// Numbers the segment that starts now (ladder members): its number comes from the
    /// shared numbering; a jump forward clears the store (a playlist cannot skip numbers).
    fn number(&mut self, start_pts: Option<u64>, discontinuity: bool, duration_90k: u64) {
        if std::mem::replace(&mut self.numbered, true) {
            return;
        }
        let Some((sync, numbering)) = self.ladder.as_mut() else {
            return;
        };
        let now = SystemTime::now();
        let started = now
            .checked_sub(Duration::from_micros(duration_90k * 1_000_000 / 90_000))
            .unwrap_or(now);
        let fresh = self.store.is_empty();
        let a = numbering.number(
            sync,
            start_pts,
            discontinuity,
            self.next_sequence,
            fresh,
            started,
        );
        if let Some(epoch) = a.epoch {
            self.packager.set_epoch(epoch);
        }
        if a.gap {
            // Media was left out: the next segment starts a new period, which is an
            // `EXT-X-DISCONTINUITY` with a new map in HLS and a new `Period` in DASH.
            self.packager.force_period();
        }
        self.skip = a.skip;
        if a.skip {
            return;
        }
        if fresh {
            // An empty store starts at the shared number, also below its own.
            self.next_sequence = a.sequence;
        } else if a.sequence > self.next_sequence {
            // Whole segments are missing in this member: a playlist cannot skip numbers.
            self.store.clear();
            self.next_sequence = a.sequence;
        }
        if let Some(time) = a.program_time {
            self.store.set_program_time(time);
        }
    }

    /// What a later pipeline needs to carry on after this one.
    pub(crate) fn resume_state(&self) -> CmafResume {
        CmafResume {
            next_sequence: self.next_sequence,
            packager: self.packager.resume_state(),
        }
    }

    /// Encrypts every fragment with common encryption (AD-67) when `encryptor` is set.
    pub(crate) fn with_encryption(
        mut self,
        encryptor: Option<Arc<gammity_segment::cmaf::encrypt::Encryptor>>,
    ) -> Self {
        let target = self.cutter.config().target;
        let packager =
            std::mem::replace(&mut self.packager, Packager::new(PackagerConfig { target }));
        self.packager = packager.with_encryption(encryptor);
        self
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
        match self.cuts.as_mut() {
            Some(cuts) => self.cutter.push_cuts(data, recv, cuts),
            None => self.cutter.push(data, recv, &mut self.finished),
        }
    }

    /// The bus dropped chunks.
    pub(crate) fn lagged(&mut self) {
        if let Some((_, numbering)) = self.ladder.as_mut() {
            numbering.lagged();
        }
        match self.cuts.as_mut() {
            Some(cuts) => self.cutter.discontinuity_cuts(cuts),
            None => self.cutter.discontinuity(&mut self.finished),
        }
    }

    /// Remuxes the finished segments (and parts) and updates the status.
    pub(crate) fn drain(&mut self, status: &watch::Sender<OutputStatus>) {
        if let Some(mut cuts) = self.cuts.take() {
            for cut in cuts.drain(..) {
                match cut {
                    Cut::Part(part) => self.part(&part, status),
                    Cut::Segment(segment) => self.segment(&segment, status),
                }
            }
            self.cuts = Some(cuts);
        }
        for segment in std::mem::take(&mut self.finished) {
            self.segment(&segment, status);
        }
    }

    /// A part of the segment in progress (low latency): its chunks go into the store as it
    /// closes.
    fn part(&mut self, part: &gammity_segment::Part, status: &watch::Sender<OutputStatus>) {
        self.number(
            part.segment_start_pts,
            part.discontinuity,
            part.duration_90k,
        );
        if self.skip {
            return;
        }
        let now = SystemTime::now();
        let r = self.packager.push_part(part, self.next_sequence, now);
        if let Some(tail) = r.tail {
            self.store.push_part_at(tail, now);
        }
        if let Some(closed) = r.closed {
            // A new period starts within the segment: the packager closed the segment in
            // progress and the rest of the cutter's segment gets the next number.
            self.set_unsupported(None, status);
            self.store.push_at(closed, now);
            self.next_sequence += 1;
        }
        match r.outcome {
            PartOutcome::Part(p) => {
                self.set_unsupported(None, status);
                self.store.push_part_at(p, now);
            }
            PartOutcome::Unsupported(reason) => self.set_unsupported(Some(reason), status),
            PartOutcome::KeyUnavailable(reason) => self.set_key_unavailable(reason, status),
            PartOutcome::Pending => {}
        }
    }

    /// A finished segment: remuxed (or, with parts, closed) and stored, with its ad markers
    /// and subtitles.
    fn segment(&mut self, segment: &Segment, status: &watch::Sender<OutputStatus>) {
        self.number(
            segment.start_pts,
            segment.discontinuity,
            segment.duration_90k,
        );
        self.numbered = false;
        if std::mem::take(&mut self.skip) {
            return;
        }
        let sequence = self.next_sequence;
        self.next_sequence += 1;
        if let Some(ads) = &self.ads {
            ads.on_segment(sequence, segment);
        }
        let now = SystemTime::now();
        let packaged = if self.cutter.config().part.is_some() {
            self.packager.finish_segment(sequence, now)
        } else {
            self.packager.push(segment, sequence, now)
        };
        let mut window = None;
        match packaged {
            Packaged::Segment(s) => {
                self.set_unsupported(None, status);
                window = cmaf_window(segment, &s);
                self.store.push_at(s, now);
            }
            Packaged::Unsupported(reason) => self.set_unsupported(Some(reason), status),
            Packaged::KeyUnavailable(reason) => self.set_key_unavailable(reason, status),
            Packaged::Pending => {}
        }
        if let Some(subs) = &mut self.subtitles {
            subs.push(segment, sequence, window);
        }
    }

    /// No DRM key for the segment's key period (AD-67): fail closed. The output stops
    /// serving (its segments are dropped, playlists and manifests answer the reason) and its
    /// status is `failed` until the key provider answers again.
    fn set_key_unavailable(
        &self,
        missing: gammity_segment::cmaf::encrypt::KeyMissing,
        status: &watch::Sender<OutputStatus>,
    ) {
        let reason = missing.reason;
        let mut current = self
            .unsupported
            .write()
            .unwrap_or_else(PoisonError::into_inner);
        if current.as_deref() == Some(reason.as_str()) {
            return;
        }
        self.store.clear();
        if missing.pending {
            // The key provider has not answered yet: still starting, nothing published.
            tracing::info!(reason = %reason, "output waits for its first DRM key");
            status.send_replace(OutputStatus::Starting);
        } else {
            tracing::error!(reason = %reason, "output stops publishing: no DRM key (fail closed)");
            status.send_replace(OutputStatus::Failed {
                reason: reason.clone(),
            });
        }
        *current = Some(reason);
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

/// The request side of an on-demand output (`on_demand: true`): requests mark the output as
/// wanted, wake the segmenter and wait until it has something to serve; the segmenter task
/// reads when the last request was to decide it can stop.
#[derive(Debug)]
pub(crate) struct DemandGate {
    start: tokio::time::Instant,
    /// Milliseconds after `start` of the latest request, plus one (0: never requested).
    last_request: AtomicU64,
    idle: Duration,
    wait: Duration,
    /// Counts requests; the idle segmenter waits for it to change.
    demand: watch::Sender<u64>,
    /// The segmenter holds enough segments to answer a playlist or manifest request.
    ready: watch::Sender<bool>,
    cancel: CancellationToken,
}

impl DemandGate {
    /// A gate for an output that stops after `idle_s` seconds without a request; a request
    /// waits at most `2 * segment_s + 5` seconds for the first segments.
    pub(crate) fn new(idle_s: u32, segment_s: u32, cancel: CancellationToken) -> Arc<Self> {
        Arc::new(Self {
            start: tokio::time::Instant::now(),
            last_request: AtomicU64::new(0),
            idle: Duration::from_secs(u64::from(idle_s.max(1))),
            wait: Duration::from_secs(u64::from(segment_s.max(1)) * 2 + 5),
            demand: watch::channel(0).0,
            ready: watch::channel(false).0,
            cancel,
        })
    }

    /// The segmenter side of the gate.
    pub(crate) fn watcher(self: &Arc<Self>) -> DemandWatcher {
        DemandWatcher {
            gate: Arc::clone(self),
            rx: self.demand.subscribe(),
        }
    }

    /// Records a request and wakes the segmenter if it is idle.
    pub(crate) fn touch(&self) {
        let ms = u64::try_from(self.start.elapsed().as_millis()).unwrap_or(u64::MAX - 1);
        self.last_request.store(ms + 1, Ordering::SeqCst);
        self.demand.send_modify(|n| *n = n.wrapping_add(1));
    }

    fn idle_for(&self) -> Duration {
        match self.last_request.load(Ordering::SeqCst) {
            0 => self.idle,
            ms => self
                .start
                .elapsed()
                .saturating_sub(Duration::from_millis(ms - 1)),
        }
    }

    /// Whether the segmenter holds enough segments to answer a playlist or manifest.
    pub(crate) fn is_ready(&self) -> bool {
        *self.ready.borrow()
    }

    /// Published by the segmenter after every step.
    pub(crate) fn set_ready(&self, ready: bool) {
        self.ready.send_if_modified(|r| {
            let changed = *r != ready;
            *r = ready;
            changed
        });
    }

    /// Waits until the segmenter can answer, at most the wait bound (or until the output
    /// stops). Concurrent callers share the one wait. `false` on timeout.
    pub(crate) async fn wait_ready(&self) -> bool {
        let mut rx = self.ready.subscribe();
        if *rx.borrow_and_update() {
            return true;
        }
        tokio::select! {
            () = self.cancel.cancelled() => false,
            r = tokio::time::timeout(self.wait, rx.wait_for(|ready| *ready)) => {
                r.is_ok_and(|r| r.is_ok())
            }
        }
    }
}

/// The segmenter side of a [`DemandGate`].
#[derive(Debug)]
pub(crate) struct DemandWatcher {
    gate: Arc<DemandGate>,
    rx: watch::Receiver<u64>,
}

impl DemandWatcher {
    /// Resolves at the next request (for an idle segmenter).
    pub(crate) async fn requested(&mut self) {
        // The gate holds the sender, so this only resolves for a request.
        if self.rx.changed().await.is_err() {
            std::future::pending::<()>().await;
        }
    }

    /// Whether a running segmenter has seen no request for the idle time and may stop. A
    /// request that comes in while it stops is not lost: the request count is marked as
    /// seen before the last request time is read, so either the time is recent (keep
    /// running) or the count changes again (the idle segmenter wakes up).
    pub(crate) fn idle_expired(&mut self) -> bool {
        self.rx.borrow_and_update();
        self.gate.idle_for() >= self.gate.idle
    }

    /// The gate.
    pub(crate) fn gate(&self) -> &Arc<DemandGate> {
        &self.gate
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

    pub(crate) fn all(&self) -> Vec<Arc<E>> {
        self.endpoints
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .values()
            .cloned()
            .collect()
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

    #[test]
    fn srt_query_and_names() {
        assert_eq!(srt_minutes(None), 5);
        assert_eq!(srt_minutes(Some("token=a")), 5);
        assert_eq!(srt_minutes(Some("minutes=12")), 12);
        assert_eq!(srt_minutes(Some("token=a&minutes=30")), 30);
        assert_eq!(srt_minutes(Some("minutes=0")), 1);
        assert_eq!(srt_minutes(Some("minutes=99")), 30);
        assert_eq!(srt_minutes(Some("minutes=x")), 5);
        assert!(valid_subtitle_name("sub0"));
        assert!(valid_subtitle_name("sub12"));
        for bad in ["sub", "sub123", "subx", "audio0", "xsub0"] {
            assert!(!valid_subtitle_name(bad), "{bad}");
        }
    }
}
