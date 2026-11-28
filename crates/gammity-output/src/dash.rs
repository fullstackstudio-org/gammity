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

use std::sync::{Arc, PoisonError, RwLock};
use std::time::{Duration, Instant, SystemTime};

use async_trait::async_trait;
use bytes::Bytes;
use gammity_config::model::DashOutput;
use gammity_core::{
    Output, OutputCtx, OutputError, OutputFactory, OutputId, OutputStatus, RecvError,
    SessionProtocol, StreamId,
};
use gammity_segment::mpd::{self, MpdOptions, TextFormat};
use gammity_segment::subtitles::{Selection, SubtitleStore, stpp, wvtt};
use gammity_segment::{CmafStore, CmafStoreConfig};
use tokio_util::sync::CancellationToken;

use crate::ad_markers::{AdMarkers, SharedTimeline, dash_events};
use crate::segmented::{
    Based, ClientSessions, CmafPipeline, PathRegistry, Registration, SegmentClient, SubtitleOffer,
    base_path, parse_sequence, ready_segments, srt_download, subtitle_pipeline, subtitle_selection,
    valid_subtitle_name, valid_track_key,
};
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
}

impl DashResource {
    /// Parses the part of the path after the base path (without the leading `/`).
    pub fn parse(rest: &str) -> Option<Self> {
        if rest == MANIFEST_NAME {
            return Some(Self::Manifest);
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

    /// Why the stream cannot be remuxed, if it cannot.
    pub fn unsupported(&self) -> Option<String> {
        self.unsupported
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    /// Answers one request. `head` requests get the same answer but count no bytes.
    pub fn serve(&self, resource: DashResource, client: DashClient, head: bool) -> DashReply {
        if self.cancel.is_cancelled() {
            return DashReply::NotFound;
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
                        let suffix = client.uri_suffix();
                        let (tracks, texts) = self
                            .subtitles
                            .as_ref()
                            .map(|s| (s.tracks(), s.segments()))
                            .unwrap_or_default();
                        let opts = MpdOptions {
                            segment_s: self.segment_s,
                            window: self.window,
                            now: SystemTime::now(),
                            uri_suffix: &suffix,
                            subtitle_tracks: &tracks,
                            text_wvtt: self.offer.webvtt,
                            text_ttml: self.offer.ttml,
                            subtitle_segments: &texts,
                        };
                        DashReply::Manifest(match &self.ads {
                            Some(timeline) => {
                                mpd::render_with(&segments, &opts, &|period, group| {
                                    gammity_segment::scte35::event_stream(period, group, &|seq| {
                                        timeline.marks(seq)
                                    })
                                })
                            }
                            None => mpd::render(&segments, &opts),
                        })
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
        };
        let Some(session) = self.clients.touch(client) else {
            return DashReply::SessionClosed;
        };
        if !head {
            match &reply {
                DashReply::Segment(data) | DashReply::Init(data) => {
                    self.clients.sent(&session, data.len());
                }
                DashReply::Srt(text) => self.clients.sent(&session, text.len()),
                _ => {}
            }
        }
        reply
    }

    /// Ends idle sessions (see [`ClientSessions`]).
    pub fn expire_sessions(&self, now: Instant) {
        self.clients.expire(now);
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
        let (base, track) = head.rsplit_once('/')?;
        let endpoint = self.inner.get(base)?;
        let resource = DashResource::parse(&format!("{track}/{last}"))?;
        Some((endpoint, resource))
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
}

impl DashFactory {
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
        Ok(Self {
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

#[async_trait]
impl Output for DashTask {
    async fn run(self: Box<Self>, ctx: OutputCtx) -> Result<(), OutputError> {
        let f = &self.factory;
        let OutputCtx {
            mut bus,
            status,
            cancel,
            stats,
            ..
        } = ctx;
        let store = Arc::new(CmafStore::new(CmafStoreConfig::new(f.window)));
        let unsupported = Arc::new(RwLock::new(None));
        let subs = subtitle_pipeline(f.subtitles.as_ref(), f.window, &f.stream);
        let subtitles = subs.as_ref().map(|p| Arc::clone(p.store()));
        let ads = (f.events || f.split_at_cues).then(|| AdMarkers::new(f.window, f.split_at_cues));
        let shared = ads.as_ref().filter(|_| f.events).map(AdMarkers::timeline);
        let endpoint = Arc::new(DashEndpoint {
            base: f.base.clone(),
            stream: f.stream.clone(),
            output: f.output.clone(),
            store: Arc::clone(&store),
            segment_s: f.segment_s,
            window: f.window,
            cancel: cancel.clone(),
            unsupported: Arc::clone(&unsupported),
            subtitles,
            ads: shared,
            offer: f.offer,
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
        status.send_replace(OutputStatus::Running);

        let mut pipeline = CmafPipeline::new(f.segment_s, store, unsupported)
            .with_subtitles(subs)
            .with_ad_markers(ads);
        let mut sweep = tokio::time::interval(SWEEP_INTERVAL);
        sweep.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        loop {
            tokio::select! {
                biased;
                () = cancel.cancelled() => break,
                _ = sweep.tick() => endpoint.expire_sessions(Instant::now()),
                received = bus.recv() => match received {
                    Ok(chunk) => pipeline.push(chunk.data(), chunk.recv()),
                    Err(RecvError::Lagged(n)) => {
                        stats.lag_events.inc();
                        stats.dropped_chunks.add(n);
                        pipeline.lagged();
                    }
                    Err(RecvError::Closed) => break,
                },
            }
            pipeline.drain(&status);
        }
        endpoint.clients.close_all();
        Ok(())
    }
}

#[cfg(test)]
#[path = "dash_tests.rs"]
mod tests;
