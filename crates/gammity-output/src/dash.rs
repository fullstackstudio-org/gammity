//! DASH output: the stream remuxed to CMAF (fragmented MP4) in memory (AD-6).
//!
//! The output task subscribes to the stream bus, cuts it like the HLS output does (a
//! [`Cutter`](gammity_segment::Cutter) with the same settings, so DASH and HLS segments
//! line up) and remuxes every segment with a [`Packager`](gammity_segment::Packager) into
//! one media segment per track, kept in a [`CmafStore`] (`window` + 2 segments). Like HLS it
//! does not listen itself: it registers a [`DashEndpoint`] under its base path (`/dash/{id}`
//! by default) in the [`DashRegistry`] of the shared [`PlayRegistry`], and the play router
//! of `gammity-api` serves:
//!
//! - `{base}/manifest.mpd`: the dynamic MPD ([`gammity_segment::mpd`]);
//! - `{base}/{track}/init.mp4`: the init segment of a track;
//! - `{base}/{track}/{sequence}.m4s`: a media segment.
//!
//! Subtitles (`subtitles`, default `"auto"`) are text adaptation sets, cut along the media
//! segments (see [`gammity_segment::subtitles`]), per format of the output:
//!
//! - `webvtt` (the default): WebVTT in fMP4 (`wvtt`, ISO/IEC 14496-30):
//!   `{base}/sub0_{period}/init.mp4` and `{base}/sub0_{period}/{sequence}.m4s`;
//! - `ttml`: TTML (IMSC1 text profile) in fMP4 (`stpp`): `{base}/sub0t_{period}/init.mp4`
//!   and `{base}/sub0t_{period}/{sequence}.m4s`;
//! - `srt`: `{base}/sub0.srt?minutes=N` downloads the cues of the last minutes of a track
//!   (1 to 30, default 5) as an SRT file.
//!
//! DVB bitmap subtitles cannot be carried in fMP4 and are left out.
//!
//! `{track}` is the key of a track in its period (`video_1764300000`, `audio0_1764300000`),
//! so URLs stay unique over periods and output restarts and segments can be cached for a
//! long time.
//!
//! A program with MPEG-1/2 or MPEG-4 part 2 video cannot be remuxed: the output then has
//! the status `unsupported_codec`, serves no manifest, and keeps watching (an input switch
//! to H.264/HEVC makes it work again). The stream and its other outputs are not affected.
//!
//! Sessions work as for HLS (protocol `dash`): one per client key (the `token` query
//! parameter, else address plus `User-Agent`), ended after three segment durations
//! without a request.
//!
//! With `on_demand: true` the segmenter only runs while somebody watches, exactly as for HLS
//! (see [`crate::hls`]): the first admitted request starts it and a manifest request waits
//! for the first segments; after `idle_s` seconds without a request the segments are freed.
//! A restart keeps the availability start time and the sequence numbers increasing and the
//! first new segment starts a new period, so a player that kept polling picks up the new
//! period.

use std::sync::{Arc, PoisonError, RwLock};
use std::time::{Duration, Instant, SystemTime};

use async_trait::async_trait;
use bytes::Bytes;
use gammity_config::model::DashOutput;
use gammity_core::{
    Output, OutputCtx, OutputError, OutputFactory, OutputId, OutputStatus, RecvError,
    SessionProtocol, StreamId,
};
use gammity_segment::cmaf::encrypt::Encryptor;
use gammity_segment::mpd::{self, MpdOptions, TextFormat};
use gammity_segment::subtitles::{Selection, SubtitleStore, stpp, wvtt};
use gammity_segment::{CmafSegment, CmafStore, CmafStoreConfig};
use tokio_util::sync::CancellationToken;

use crate::ad_markers::{AdMarkers, SharedTimeline, dash_events};
use crate::push::{
    PushConfig, PushFile, PushSource, PushStats, Pusher, SYNC_INTERVAL, fingerprint,
};
use crate::segmented::{
    Based, ClientSessions, CmafPipeline, CmafResume, DemandGate, DemandWatcher, PathRegistry,
    Registration, SegmentClient, SubtitleOffer, base_path, parse_sequence, ready_segments,
    srt_download, subtitle_pipeline, subtitle_selection, subtitle_store, valid_subtitle_name,
    valid_track_key,
};
use crate::sync::SegmentSync;
use crate::{OutputBuildError, PlayRegistry, PlayRegistryError};

/// Default base path template; `{id}` is the stream id.
pub const DEFAULT_PATH: &str = "/dash/{id}";
/// File name of the manifest below the base path.
pub const MANIFEST_NAME: &str = "manifest.mpd";
/// The manifest is only served once this many segments exist.
pub const MIN_SEGMENTS: usize = 2;
/// How often idle sessions are looked for.
const SWEEP_INTERVAL: Duration = Duration::from_secs(1);

/// The client of a DASH request (same fields as for HLS).
pub type DashClient = SegmentClient;

/// What a client asks for below the base path.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DashResource {
    /// `manifest.mpd`.
    Manifest,
    /// `{track}/init.mp4`.
    Init(String),
    /// `{track}/{sequence}.m4s`.
    Segment(String, u64),
    /// `{track}.srt`: the last minutes of a subtitle track as an SRT file.
    Srt(String),
    /// `clearkey`: the ClearKey licence endpoint (`POST`; outputs with `drm`, AD-67).
    ClearKeyLicence,
    /// `v/{stream}/{track}/...`: a file of variant `stream` of an ABR ladder (`variants`).
    Variant(String, Box<DashResource>),
}

impl DashResource {
    /// Whether this is the manifest (a request that may wait for the first segments of an
    /// on-demand output).
    #[must_use]
    pub fn is_manifest(&self) -> bool {
        matches!(self, Self::Manifest)
    }

    /// The track key of an init or media segment (of a variant too).
    #[must_use]
    pub fn track(&self) -> Option<&str> {
        match self {
            Self::Init(t) | Self::Segment(t, _) => Some(t),
            Self::Variant(_, inner) => inner.track(),
            Self::Manifest | Self::Srt(_) | Self::ClearKeyLicence => None,
        }
    }

    /// Parses what follows `v/` below a base path: `{stream}/{track}/{name}` (an init or
    /// media segment of a variant of a ladder).
    pub fn parse_variant(rest: &str) -> Option<Self> {
        let (stream, rest) = rest.split_once('/')?;
        let valid = crate::variant_stream_ok(stream);
        if !valid || rest.matches('/').count() != 1 {
            return None;
        }
        match Self::parse(rest)? {
            r @ (Self::Init(_) | Self::Segment(..)) => {
                Some(Self::Variant(stream.to_owned(), Box::new(r)))
            }
            _ => None,
        }
    }

    /// Parses the part of the path after the base path (without the leading `/`).
    pub fn parse(rest: &str) -> Option<Self> {
        if rest == MANIFEST_NAME {
            return Some(Self::Manifest);
        }
        if rest == crate::drm::CLEARKEY_LICENCE {
            return Some(Self::ClearKeyLicence);
        }
        if let Some(track) = rest.strip_suffix(".srt") {
            return valid_subtitle_name(track).then(|| Self::Srt(track.to_owned()));
        }
        let (track, name) = rest.split_once('/')?;
        if !valid_track_key(track) {
            return None;
        }
        if name == "init.mp4" {
            return Some(Self::Init(track.to_owned()));
        }
        parse_sequence(name, ".m4s").map(|n| Self::Segment(track.to_owned(), n))
    }
}

/// The answer to one request, without HTTP details (the router adds headers).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DashReply {
    /// The manifest.
    Manifest(String),
    /// An init segment (cacheable for as long as the track key exists).
    Init(Bytes),
    /// A media segment.
    Segment(Bytes),
    /// An SRT file.
    Srt(String),
    /// Fewer than [`MIN_SEGMENTS`] segments exist yet; retry after this many seconds.
    NotReady {
        /// Seconds to wait.
        retry_after_s: u32,
    },
    /// The stream's codecs cannot be remuxed; the reason.
    Unsupported(String),
    /// The resource does not exist (any more).
    NotFound,
    /// The client's session was closed by an administrator.
    SessionClosed,
}

/// The DASH resources of one running output.
#[derive(Debug)]
pub struct DashEndpoint {
    base: String,
    stream: StreamId,
    output: OutputId,
    store: Arc<CmafStore>,
    segment_s: u32,
    window: usize,
    cancel: CancellationToken,
    unsupported: Arc<RwLock<Option<String>>>,
    subtitles: Option<Arc<SubtitleStore>>,
    offer: SubtitleOffer,
    clients: ClientSessions,
    /// SCTE-35 cues for the `EventStream`s.
    ads: Option<SharedTimeline>,
    /// Present for an on-demand output.
    gate: Option<Arc<DemandGate>>,
    /// Where the outputs of the variants are found.
    registry: DashRegistry,
    /// Stream ids of the variants of an ABR ladder (`variants`).
    variants: Vec<String>,
    /// Present for an output with `drm` (AD-67).
    drm: Option<Arc<Encryptor>>,
    /// The ClearKey policy (AD-67).
    drm_registry: crate::drm::DrmRegistry,
}

impl Based for DashEndpoint {
    fn base(&self) -> &str {
        &self.base
    }

    fn cancelled(&self) -> bool {
        self.cancel.is_cancelled()
    }
}

impl DashEndpoint {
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

    /// The remuxed segments.
    pub fn store(&self) -> &Arc<CmafStore> {
        &self.store
    }

    /// Target segment duration in seconds.
    pub fn segment_s(&self) -> u32 {
        self.segment_s
    }

    /// Number of client sessions (live or refused).
    pub fn client_count(&self) -> usize {
        self.clients.len()
    }

    /// The subtitle tracks and segments, unless subtitles are off.
    pub fn subtitles(&self) -> Option<&Arc<SubtitleStore>> {
        self.subtitles.as_ref()
    }

    /// A subtitle init or media segment (`sub0_{period}` for WebVTT, `sub0t_{period}` for
    /// TTML); `None` when `key` is not one. A format the output does not offer is not found.
    fn serve_subtitle(&self, key: &str, sequence: Option<u64>) -> Option<DashReply> {
        let (name, format, _period) = mpd::parse_text_key(key)?;
        let store = self.subtitles.as_ref()?;
        let offered = match format {
            TextFormat::Wvtt => self.offer.webvtt,
            TextFormat::Ttml => self.offer.ttml,
        };
        let index = store.track_index(name).filter(|_| offered)?;
        let track = &store.tracks()[index];
        Some(match sequence {
            None => DashReply::Init(Bytes::from(match format {
                TextFormat::Wvtt => wvtt::init(track),
                TextFormat::Ttml => stpp::init(track),
            })),
            Some(n) => match store.get(n) {
                Some(s) => DashReply::Segment(Bytes::from(match format {
                    TextFormat::Wvtt => wvtt::fragment(&s, index),
                    TextFormat::Ttml => stpp::media(&s, index, track.language_tag().as_deref()),
                })),
                None => DashReply::NotFound,
            },
        })
    }

    /// Whether the output runs on demand (see the module documentation).
    pub fn on_demand(&self) -> bool {
        self.gate.is_some()
    }

    /// Whether the segmenter holds enough segments to serve a manifest.
    pub fn is_ready(&self) -> bool {
        self.can_answer()
    }

    fn can_answer(&self) -> bool {
        self.unsupported().is_some() || ready_segments(&self.store, MIN_SEGMENTS).is_some()
    }

    /// Registers a request for an on-demand output (it wakes an idle segmenter) and, for the
    /// manifest, waits until the segmenter can answer (at most `2 * segment_s + 5`
    /// seconds). Does nothing for an output that is not on demand. Call it once the request
    /// is admitted and before [`Self::serve`].
    pub async fn demand(&self, resource: &DashResource) {
        if let DashResource::Variant(stream, inner) = resource
            && let Some(member) = self.member(stream)
        {
            Box::pin(member.demand(inner)).await;
        }
        if let Some(gate) = &self.gate {
            gate.touch();
            if resource.is_manifest() {
                gate.wait_ready().await;
            }
        }
    }

    /// Why the stream cannot be remuxed, if it cannot.
    pub fn unsupported(&self) -> Option<String> {
        self.unsupported
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    /// The manifest for `segments`; `suffix` is appended to every URI (`?token=...`).
    fn render_manifest(&self, segments: &[Arc<CmafSegment>], suffix: &str) -> String {
        let (tracks, texts) = self
            .subtitles
            .as_ref()
            .map(|s| (s.tracks(), s.segments()))
            .unwrap_or_default();
        let opts = MpdOptions {
            segment_s: self.segment_s,
            window: self.window,
            now: SystemTime::now(),
            uri_suffix: suffix,
            subtitle_tracks: &tracks,
            text_wvtt: self.offer.webvtt,
            text_ttml: self.offer.ttml,
            subtitle_segments: &texts,
            clearkey_licence: self.drm.as_ref().map(|_| crate::drm::CLEARKEY_LICENCE),
        };
        // The variants that run and have segments (an idle on-demand one is woken).
        let windows: Vec<(String, Vec<Arc<CmafSegment>>)> = self
            .variants
            .iter()
            .filter_map(|v| {
                let m = self.member(v)?;
                if let Some(gate) = &m.gate {
                    gate.touch();
                }
                if m.unsupported().is_some() {
                    return None;
                }
                ready_segments(&m.store, MIN_SEGMENTS).map(|w| (v.clone(), w))
            })
            .collect();
        let members: Vec<mpd::LadderMember<'_>> = windows
            .iter()
            .map(|(stream, segments)| mpd::LadderMember { stream, segments })
            .collect();
        match &self.ads {
            Some(timeline) => mpd::render_ladder(segments, &members, &opts, &|period, group| {
                gammity_segment::scte35::event_stream(period, group, &|seq| timeline.marks(seq))
            }),
            None => mpd::render_ladder(segments, &members, &opts, &|_, _| String::new()),
        }
    }

    /// The running output of variant `stream` of this ladder, if it is listed in
    /// `variants` and runs.
    fn member(&self, stream: &str) -> Option<Arc<DashEndpoint>> {
        if !self.variants.iter().any(|v| v == stream) {
            return None;
        }
        self.registry.member(stream)
    }

    /// Answers one request. `head` requests get the same answer but count no bytes. A file
    /// of a variant (`v/{stream}/...`) is answered by that variant's output, with this
    /// output's sessions.
    pub fn serve(&self, resource: DashResource, client: DashClient, head: bool) -> DashReply {
        match resource {
            DashResource::Variant(stream, inner) => match self.member(&stream) {
                Some(member) if !matches!(*inner, DashResource::Variant(..)) => {
                    member.serve_with(*inner, client, head, &self.clients)
                }
                _ => DashReply::NotFound,
            },
            resource => self.serve_with(resource, client, head, &self.clients),
        }
    }

    fn serve_with(
        &self,
        resource: DashResource,
        client: DashClient,
        head: bool,
        clients: &ClientSessions,
    ) -> DashReply {
        if self.cancel.is_cancelled() {
            return DashReply::NotFound;
        }
        if let Some(gate) = &self.gate {
            gate.touch();
        }
        let reply = match resource {
            DashResource::Manifest => {
                if let Some(reason) = self.unsupported() {
                    return DashReply::Unsupported(reason);
                }
                match ready_segments(&self.store, MIN_SEGMENTS) {
                    None => DashReply::NotReady {
                        retry_after_s: self.segment_s.max(1),
                    },
                    Some(segments) => {
                        DashReply::Manifest(self.render_manifest(&segments, &client.uri_suffix()))
                    }
                }
            }
            DashResource::Srt(name) => match self
                .subtitles
                .as_ref()
                .filter(|_| self.offer.srt)
                .and_then(|store| srt_download(store, &name, client.raw_query.as_deref()))
            {
                Some(text) => DashReply::Srt(text),
                None => return DashReply::NotFound,
            },
            DashResource::Init(track) => match self.serve_subtitle(&track, None) {
                Some(DashReply::NotFound) => return DashReply::NotFound,
                Some(reply) => reply,
                None => match self.store.init(&track) {
                    Some(data) => DashReply::Init(data),
                    None => return DashReply::NotFound,
                },
            },
            DashResource::Segment(track, sequence) => {
                match self.serve_subtitle(&track, Some(sequence)) {
                    Some(DashReply::NotFound) => return DashReply::NotFound,
                    Some(reply) => reply,
                    None => match self.store.fragment(&track, sequence) {
                        Some(data) => DashReply::Segment(data),
                        None => return DashReply::NotFound,
                    },
                }
            }
            DashResource::Variant(..) | DashResource::ClearKeyLicence => {
                return DashReply::NotFound;
            }
        };
        let Some(session) = clients.touch(client) else {
            return DashReply::SessionClosed;
        };
        if !head {
            match &reply {
                DashReply::Segment(data) | DashReply::Init(data) => {
                    clients.sent(&session, data.len());
                }
                DashReply::Srt(text) => clients.sent(&session, text.len()),
                _ => {}
            }
        }
        reply
    }

    /// Answers a ClearKey licence request (`POST {base}/clearkey`, AD-67) of an admitted
    /// client.
    pub fn clearkey_licence(&self, client: &DashClient, body: &[u8]) -> crate::drm::ClearKeyReply {
        if self.cancel.is_cancelled() {
            return crate::drm::ClearKeyReply::NotFound;
        }
        crate::drm::licence(
            &self.drm_registry,
            self.drm.as_deref(),
            client.remote.map(|a| a.ip()),
            body,
        )
    }

    /// Ends idle sessions (see [`ClientSessions`]).
    pub fn expire_sessions(&self, now: Instant) {
        self.clients.expire(now);
    }
}

/// The files of a DASH output, for HTTP push (see [`crate::push`]): the init and media
/// segments of every track (and subtitle representation), then the manifest.
impl PushSource for DashEndpoint {
    fn push_fingerprint(&self) -> u64 {
        fingerprint(&[
            self.store.latest().map_or(0, |s| s.sequence),
            self.store.len() as u64,
            u64::from(self.unsupported().is_some()),
        ])
    }

    fn push_files(&self) -> Vec<PushFile> {
        if self.cancel.is_cancelled() || self.unsupported().is_some() {
            return Vec::new();
        }
        let Some(window) = ready_segments(&self.store, MIN_SEGMENTS) else {
            return Vec::new();
        };
        let mut files = Vec::new();
        let mut asset = |path: String, data: Bytes| {
            files.push(PushFile {
                path,
                content_type: "video/mp4",
                parts: vec![data],
                playlist: false,
            });
        };
        let mut inits: Vec<String> = Vec::new();
        let mut formats = Vec::new();
        if self.offer.webvtt {
            formats.push(TextFormat::Wvtt);
        }
        if self.offer.ttml {
            formats.push(TextFormat::Ttml);
        }
        let text_tracks = self
            .subtitles
            .as_ref()
            .map(|s| s.tracks())
            .unwrap_or_default();
        for s in self.store.segments() {
            for (t, f) in s.period.tracks.iter().zip(&s.fragments) {
                if !inits.contains(&t.key) {
                    inits.push(t.key.clone());
                    asset(format!("{}/init.mp4", t.key), t.init.clone());
                }
                asset(format!("{}/{}.m4s", t.key, s.sequence), f.data.clone());
            }
            for track in &text_tracks {
                for &format in &formats {
                    let key = mpd::text_key(&track.name, format, s.period.id);
                    if !inits.contains(&key) {
                        inits.push(key.clone());
                        if let Some(DashReply::Init(data)) = self.serve_subtitle(&key, None) {
                            asset(format!("{key}/init.mp4"), data);
                        }
                    }
                    if let Some(DashReply::Segment(data)) =
                        self.serve_subtitle(&key, Some(s.sequence))
                    {
                        asset(format!("{key}/{}.m4s", s.sequence), data);
                    }
                }
            }
        }
        let manifest = self.render_manifest(&window, "");
        files.push(PushFile {
            path: MANIFEST_NAME.to_owned(),
            content_type: "application/dash+xml",
            parts: vec![Bytes::from(manifest)],
            playlist: true,
        });
        files
    }
}

/// The base paths of the running DASH outputs. Cheap to clone; clones share state.
#[derive(Debug, Clone, Default)]
pub struct DashRegistry {
    inner: PathRegistry<DashEndpoint>,
}

impl DashRegistry {
    /// Finds the endpoint and resource for a request path such as `/dash/tv1/manifest.mpd`.
    pub fn lookup(&self, path: &str) -> Option<(Arc<DashEndpoint>, DashResource)> {
        // The base is the path without its last one or two elements.
        let (head, last) = path.rsplit_once('/')?;
        if let Some(endpoint) = self.inner.get(head)
            && let Some(r) = DashResource::parse(last)
        {
            return Some((endpoint, r));
        }
        if let Some((base, track)) = head.rsplit_once('/')
            && let Some(endpoint) = self.inner.get(base)
            && let Some(resource) = DashResource::parse(&format!("{track}/{last}"))
        {
            return Some((endpoint, resource));
        }
        // A file of a variant of a ladder: `{base}/v/{stream}/{track}/{name}`.
        let mut from = path.len();
        while let Some(at) = path[..from].rfind("/v/") {
            if let Some(endpoint) = self.inner.get(&path[..at])
                && !endpoint.variants.is_empty()
                && let Some(resource) = DashResource::parse_variant(&path[at + 3..])
            {
                return Some((endpoint, resource));
            }
            from = at;
        }
        None
    }

    /// The running output of stream `stream`: a member of a ladder whose manifest lists it.
    pub fn member(&self, stream: &str) -> Option<Arc<DashEndpoint>> {
        let mut found: Vec<Arc<DashEndpoint>> = self
            .inner
            .all()
            .into_iter()
            .filter(|e| e.stream.as_str() == stream && !e.cancel.is_cancelled())
            .collect();
        found.sort_by(|a, b| a.base.cmp(&b.base));
        found.into_iter().next()
    }

    /// The endpoint registered at exactly this base path.
    pub fn endpoint(&self, base: &str) -> Option<Arc<DashEndpoint>> {
        self.inner.get(base)
    }

    /// Manifest paths of all registered endpoints, sorted.
    pub fn manifest_paths(&self) -> Vec<String> {
        self.inner
            .bases()
            .into_iter()
            .map(|b| format!("{b}/{MANIFEST_NAME}"))
            .collect()
    }

    fn register(
        &self,
        endpoint: Arc<DashEndpoint>,
    ) -> Result<Registration<DashEndpoint>, PlayRegistryError> {
        self.inner.register(endpoint)
    }
}

/// Creates [`Output`]s for a DASH output configuration.
#[derive(Debug, Clone)]
pub struct DashFactory {
    /// Common encryption of an output with `drm` (AD-67).
    drm: Option<Arc<Encryptor>>,
    stream: StreamId,
    output: OutputId,
    base: String,
    segment_s: u32,
    window: usize,
    subtitles: Option<Selection>,
    offer: SubtitleOffer,
    registry: PlayRegistry,
    events: bool,
    split_at_cues: bool,
    on_demand: bool,
    idle_s: u32,
    /// HTTP push of the output, and its counters (shared over restarts).
    push: Option<PushConfig>,
    push_stats: Arc<PushStats>,
    /// The output of a rendition of a transcoder: grid cuts, the ladder's numbering and
    /// timeline.
    ladder: Option<SegmentSync>,
    /// Stream ids of the variants (`variants`).
    variants: Vec<String>,
}

impl DashFactory {
    /// Makes the output a member of an ABR ladder (AD-36): grid cuts, the shared numbering
    /// and the shared timeline of `sync`.
    #[must_use]
    pub fn with_ladder(mut self, sync: Option<SegmentSync>) -> Self {
        self.ladder = sync;
        self
    }

    /// Binds the push of the output to its `push.resolve` hook (`output.resolve`) through
    /// `gate`; nothing without `push.resolve`.
    #[must_use]
    pub fn with_resolve(mut self, gate: &gammity_core::OutputResolveGate) -> Self {
        if let Some(push) = self.push.as_mut() {
            push.bind(
                gate,
                self.stream.as_str(),
                self.output.as_str(),
                gammity_core::OutputResolveKind::Dash,
                &self.push_stats,
            );
        }
        self
    }

    /// Validates the output configuration of stream `stream_id` and builds the factory.
    pub fn new(
        stream_id: &str,
        cfg: &DashOutput,
        registry: PlayRegistry,
    ) -> Result<Self, OutputBuildError> {
        let base = base_path(cfg.path.as_deref(), DEFAULT_PATH, stream_id, "DASH")?;
        if cfg.segment_s == 0 || cfg.window == 0 {
            return Err(OutputBuildError::Invalid(
                "segment_s and window must be at least 1".into(),
            ));
        }
        let drm = cfg
            .drm
            .as_ref()
            .map(|d| registry.drm().encryptor(d, stream_id, &cfg.id))
            .transpose()
            .map_err(OutputBuildError::Invalid)?;
        Ok(Self {
            drm,
            stream: StreamId::new(stream_id),
            output: OutputId::new(&cfg.id),
            base,
            segment_s: cfg.segment_s,
            window: cfg.window as usize,
            subtitles: subtitle_selection(&cfg.subtitles, true),
            offer: SubtitleOffer::new(&cfg.subtitles, true),
            registry,
            events: dash_events(cfg.ad_markers),
            split_at_cues: cfg.split_at_cues,
            on_demand: cfg.on_demand,
            idle_s: cfg.idle_s,
            push: cfg.push.as_ref().map(PushConfig::from_push).transpose()?,
            push_stats: Arc::default(),
            ladder: None,
            variants: cfg.variants.clone(),
        })
    }

    /// The base path (`{base}/manifest.mpd` is the manifest).
    pub fn base(&self) -> &str {
        &self.base
    }
}

impl OutputFactory for DashFactory {
    fn create(&self) -> Result<Box<dyn Output>, OutputError> {
        Ok(Box::new(DashTask {
            factory: self.clone(),
        }))
    }
}

#[derive(Debug)]
struct DashTask {
    factory: DashFactory,
}

/// Waits for a request while the on-demand segmenter is idle; never resolves otherwise.
async fn requested(watcher: &mut Option<DemandWatcher>, idle: bool) {
    match watcher {
        Some(w) if idle => w.requested().await,
        _ => std::future::pending().await,
    }
}

#[async_trait]
impl Output for DashTask {
    async fn run(self: Box<Self>, ctx: OutputCtx) -> Result<(), OutputError> {
        let f = &self.factory;
        let OutputCtx {
            mut bus,
            status,
            cancel,
            stats,
            gate: send_gate,
            ..
        } = ctx;
        let store = Arc::new(CmafStore::new(CmafStoreConfig::new(f.window)));
        let unsupported = Arc::new(RwLock::new(None));
        let sub_store = subtitle_store(f.subtitles.as_ref(), f.window);
        let ad_timeline = (f.events || f.split_at_cues)
            .then(|| AdMarkers::new(f.window, f.split_at_cues).timeline());
        let shared = ad_timeline.clone().filter(|_| f.events);
        let gate = f
            .on_demand
            .then(|| DemandGate::new(f.idle_s, f.segment_s, cancel.clone()));
        let mut watcher = gate.as_ref().map(DemandGate::watcher);
        let endpoint = Arc::new(DashEndpoint {
            base: f.base.clone(),
            stream: f.stream.clone(),
            output: f.output.clone(),
            store: Arc::clone(&store),
            segment_s: f.segment_s,
            window: f.window,
            cancel: cancel.clone(),
            unsupported: Arc::clone(&unsupported),
            subtitles: sub_store.clone(),
            ads: shared,
            gate: gate.clone(),
            offer: f.offer,
            registry: f.registry.dash().clone(),
            variants: f.variants.clone(),
            drm: f.drm.clone(),
            drm_registry: f.registry.drm().clone(),
            clients: ClientSessions::new(
                f.stream.clone(),
                f.output.clone(),
                SessionProtocol::Dash,
                f.segment_s,
                cancel.clone(),
                Arc::clone(&stats),
                f.registry.sessions().clone(),
            ),
        });
        let _registration = f
            .registry
            .dash()
            .register(Arc::clone(&endpoint))
            .map_err(|e| OutputError::Other(e.to_string()))?;

        let mut pusher = match &f.push {
            Some(cfg) => Some(
                Pusher::start(
                    cfg,
                    f.registry.pushes(),
                    f.stream.as_str(),
                    f.output.as_str(),
                    Arc::clone(&f.push_stats),
                    cancel.clone(),
                    send_gate.clone(),
                )
                .map_err(|e| OutputError::Other(format!("push: {e}")))?,
            ),
            None => None,
        };
        let mut push_tick = tokio::time::interval(SYNC_INTERVAL);
        push_tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);

        let start = |resume: CmafResume| {
            CmafPipeline::resume(
                f.segment_s,
                None,
                Arc::clone(&store),
                Arc::clone(&unsupported),
                resume,
            )
            .with_encryption(f.drm.clone())
            .with_subtitles(subtitle_pipeline(
                f.subtitles.as_ref(),
                sub_store.as_ref(),
                &f.stream,
            ))
            .with_ad_markers(
                ad_timeline
                    .clone()
                    .map(|t| AdMarkers::resume(t, f.split_at_cues)),
            )
            .with_ladder(f.ladder.clone())
        };
        let mut resume = CmafResume::default();
        // `None` while an on-demand output is idle.
        let mut pipeline = if f.on_demand {
            status.send_replace(OutputStatus::Idle);
            None
        } else {
            status.send_replace(OutputStatus::Running);
            Some(start(resume))
        };
        let mut sweep = tokio::time::interval(SWEEP_INTERVAL);
        sweep.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        // Created once: a new cancellation future per chunk registers and removes a waiter
        // under a lock every time.
        let cancelled = cancel.clone().cancelled_owned();
        tokio::pin!(cancelled);
        loop {
            tokio::select! {
                biased;
                () = &mut cancelled => break,
                _ = push_tick.tick(), if pusher.is_some() => {
                    if let Some(p) = pusher.as_mut() {
                        p.sync(&*endpoint);
                    }
                }
                _ = sweep.tick() => {
                    endpoint.expire_sessions(Instant::now());
                    if pipeline.is_some()
                        && let Some(w) = watcher.as_mut()
                        && w.idle_expired()
                    {
                        // Nobody asked for `idle_s`: stop, and free everything held.
                        if let Some(p) = pipeline.take() {
                            resume = p.resume_state();
                        }
                        store.clear();
                        *unsupported.write().unwrap_or_else(PoisonError::into_inner) = None;
                        if let Some(s) = &sub_store {
                            s.clear();
                        }
                        w.gate().set_ready(false);
                        status.send_replace(OutputStatus::Idle);
                        tracing::debug!(stream = %f.stream, output = %f.output, "on-demand DASH output idle: segments freed");
                    }
                }
                () = requested(&mut watcher, pipeline.is_none()) => {
                    pipeline = Some(start(resume));
                    status.send_replace(OutputStatus::Running);
                    tracing::debug!(stream = %f.stream, output = %f.output, "on-demand DASH output started");
                }
                received = bus.recv() => match (received, pipeline.as_mut()) {
                    (Err(RecvError::Closed), _) => break,
                    // Idle: nothing is kept; the chunks are only taken off the bus.
                    (_, None) => {}
                    (Ok(chunk), Some(p)) => p.push(chunk.data(), chunk.recv()),
                    (Err(RecvError::Lagged(n)), Some(p)) => {
                        stats.lag_events.inc();
                        stats.dropped_chunks.add(n);
                        p.lagged();
                    }
                },
            }
            if let Some(p) = pipeline.as_mut() {
                p.drain(&status);
                if let Some(w) = &watcher
                    && !w.gate().is_ready()
                    && endpoint.can_answer()
                {
                    w.gate().set_ready(true);
                }
            }
        }
        endpoint.clients.close_all();
        Ok(())
    }
}

#[cfg(test)]
#[path = "dash_tests.rs"]
mod tests;
