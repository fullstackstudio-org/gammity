//! HLS output: TS segments cut from the stream and kept in memory (AD-5), or CMAF
//! (fragmented MP4) segments with `container: "fmp4"` (AD-6).
//!
//! The output task subscribes to the stream bus, feeds a [`Cutter`] and keeps the finished
//! segments in a [`SegmentStore`] (`window` + 2 segments). Like HTTP-TS it does not listen
//! itself: while it runs it registers an [`HlsEndpoint`] under its base path
//! (`/hls/{id}` by default) in the [`HlsRegistry`] of the shared [`PlayRegistry`], and the play
//! router of `gammity-api` serves `{base}/index.m3u8` and `{base}/{sequence}.ts` from it.
//!
//! With `container: "fmp4"` the segments are remuxed to CMAF exactly as for DASH (same
//! cut points, same files: one fragmented MP4 per track) and kept in a [`CmafStore`]:
//!
//! - `{base}/index.m3u8` is a multivariant playlist (protocol version 7) with one variant:
//!   the video track, with every audio track as an `#EXT-X-MEDIA` rendition of the audio
//!   group (radio: the first audio track is the variant);
//! - `{base}/{name}.m3u8` is the media playlist of a track (`video.m3u8`, `audio0.m3u8`, ...),
//!   with `#EXT-X-MAP` pointing at the init segment; a new period (other codecs after an
//!   input switch) is an `#EXT-X-DISCONTINUITY` with a new `#EXT-X-MAP`;
//! - `{base}/{track}/init.mp4` and `{base}/{track}/{sequence}.m4s` are the init and media
//!   segments (the same files a DASH output serves).
//!
//! Separate renditions per track (rather than one muxed file) is the CMAF way and what
//! HLS needs to offer several audio languages. MPEG-2 video cannot be remuxed: the output
//! then has the status `unsupported_codec` (see [`crate::dash`]).
//!
//! Subtitles (`subtitles`, default `"auto"`: every teletext subtitle page plus CC1, see
//! [`gammity_segment::subtitles`]) are, with the format `webvtt` (the default), WebVTT
//! renditions of the group `subs`:
//! `{base}/sub0.m3u8` is the playlist of a track and `{base}/sub0/{sequence}.vtt` a segment,
//! with the sequence numbers and durations of the media segments and an `X-TIMESTAMP-MAP`
//! onto the media timeline. With TS segments and at least one subtitle track,
//! `{base}/index.m3u8` becomes a multivariant playlist whose one variant is the TS media
//! playlist `{base}/media.m3u8` (always available); without subtitle tracks it stays the
//! media playlist itself. DVB bitmap subtitles are not converted; their PID stays in the TS
//! segments as it is. With the format `srt`, `{base}/sub0.srt?minutes=N` downloads the cues
//! of the last minutes of a track as an SRT file. TTML is for DASH; HLS ignores it.
//!
//! HLS has no connection per viewer, so sessions are kept per client key: the `token` query
//! parameter when present, else the client address plus its `User-Agent`. A session appears
//! in the [`SessionRegistry`](gammity_core::SessionRegistry) with protocol `hls` at the first request and ends when the
//! client made no request for three segment durations. The bytes of every segment served
//! are added to the session. A session closed by an administrator is refused (403) until
//! the client stays away for [`CLOSED_LINGER`].
//!
//! Sequence numbers start at the current Unix time in seconds, so they keep increasing over
//! output restarts (a segment name never refers to other content, which is what makes the
//! long, immutable cache lifetime of segments safe).
//!
//! With `on_demand: true` the segmenter only runs while somebody watches. The output starts
//! idle (status `idle`, no segments held); the first admitted request wakes it, and a
//! request for a playlist waits (bounded by `2 * segment_s + 5` seconds, concurrent
//! requests share the wait) until the playlist can be served. After `idle_s` seconds
//! without a request the segmenter stops and every segment is freed. The next request
//! starts it again; the media sequence keeps increasing and the first new segment carries
//! an `#EXT-X-DISCONTINUITY` (fMP4: a new period with its own `#EXT-X-MAP`), so a player
//! that kept polling resynchronises.
//!
//! With `encryption: { "method": "aes-128" }` (AD-25..27) every TS segment, or every fMP4
//! media segment, is encrypted with AES-128-CBC once, on the output task, when it enters
//! the store; only the ciphertext is kept. Init segments and WebVTT segments stay clear.
//! The playlists name the key as `key/{period}.key` (plus the client's query string), and
//! `{base}/key/{period}.key` answers the 16 key bytes, after the same access check as a
//! segment, for the periods of the segments the store keeps (else 404). Keys are derived
//! from the installation secret ([`HlsKeys`]); a key request counts towards the client's
//! session but never opens one.
//!
//! With `low_latency: { "part_ms": 500 }` (AD-28) the cutter also closes parts of about
//! `part_ms` at video frame starts (radio: audio frame starts); they are kept for the open
//! segment and the newest three complete segments and served as `{base}/{sequence}.{part}.ts`
//! (immutable, like segments; a part that does not exist, other than the hinted one, is a
//! 404). The media playlist becomes a version 9 low-latency playlist with `EXT-X-PART`,
//! `EXT-X-PRELOAD-HINT`, `EXT-X-SERVER-CONTROL` and `EXT-X-PROGRAM-DATE-TIME` (see
//! [`hls_playlist::render_low_latency`]); the segments themselves are cut exactly as without
//! it.
//!
//! With `container: "fmp4"` and `low_latency` every part is one CMAF chunk (`moof` +
//! `mdat`) per track, `{base}/{track}/{sequence}.{part}.m4s` (the first part of a segment
//! starts with `styp`), and the media segment `{track}/{sequence}.m4s` is exactly its parts
//! one after the other, so ordinary clients get valid segments as before. Audio parts are cut
//! where the video parts end on the timeline, and every track counts its own parts. Every
//! media playlist of a track (`video.m3u8`, `audio0.m3u8`, ...) is a version 9 low-latency
//! playlist ([`hls_playlist::render_cmaf_low_latency`]) with an `EXT-X-RENDITION-REPORT`
//! for each of the other tracks.
//!
//! Blocking requests ([`HlsEndpoint::serve_async`]): a request for the low-latency media
//! playlist with `_HLS_msn=M` waits until segment `M` is complete, with `_HLS_part=N` as
//! well until part `N` of segment `M` (or a later part) exists; a request for the hinted
//! part (the next part of the open segment) waits until that part is complete and then
//! serves it. The wait is on the store's generation counter (no polling), at most three
//! segment durations (then `503`); the output stopping ends it with a 404. `_HLS_msn` more
//! than two segments ahead of the live edge, `_HLS_part` without `_HLS_msn` and values that
//! are not numbers are a 400. A client (session key) has at most `window` waiting requests
//! at once (more: 429); a client with a waiting request counts as active, so its session
//! does not expire meanwhile. The `_HLS_` directives are not copied into the URIs of the
//! playlist. Live media playlists offer playlist delta updates (`CAN-SKIP-UNTIL`, see
//! [`gammity_segment::hls_delta`]; low-latency playlists always, plain ones once they are
//! longer than the skip boundary, never the pushed files): a playlist request with
//! `_HLS_skip=YES` or `v2` (also after a blocking wait) gets the delta update, a malformed
//! value a 400. A TS output has a single media rendition (subtitle renditions do not get
//! `EXT-X-RENDITION-REPORT`), so its playlists carry no rendition reports; with fMP4 every
//! track's playlist blocks on that track's own segments and parts, and reports the others.

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{Arc, Mutex, PoisonError, RwLock};
use std::time::{Duration, Instant};

use async_trait::async_trait;
use bytes::Bytes;
use gammity_config::model::{HlsContainer, HlsOutput};
use gammity_core::access::NoticeTarget;
use gammity_core::{
    Output, OutputCtx, OutputError, OutputFactory, OutputId, OutputStatus, RecvError, Session,
    SessionProtocol, StreamId,
};
use gammity_segment::cmaf::encrypt::Encryptor;
use gammity_segment::ladder::{self, VariantInfo};
use gammity_segment::subtitles::{Selection, SubtitlePipeline, SubtitleStore, webvtt};
use gammity_segment::{
    CmafStore, CmafStoreConfig, Cut, Cutter, CutterConfig, HlsKey, KeyDeriver, LiveEdge, PTS_HZ,
    Segment, SegmentCipher, SegmentStore, StoreConfig, hls_playlist,
};
use tokio::sync::watch;
use tokio_util::sync::CancellationToken;

use crate::ad_markers::{AdMarkers, SharedTimeline, hls_style};
use crate::notice_splice::{HlsSplice, NOTICE_DIR, NoticePlan, SpliceAt};
use crate::push::{
    PushConfig, PushFile, PushSource, PushStats, Pusher, SYNC_INTERVAL, fingerprint,
};
use crate::segmented::NoticePlanner;
use crate::segmented::{
    ClientSessions, CmafPipeline, CmafResume, DemandGate, KnownClient, SegmentAdmission,
    SegmentClient, SubtitleOffer, base_path, first_sequence, parse_sequence, ready_segments,
    srt_download, subtitle_pipeline, subtitle_selection, subtitle_store, ts_window,
    valid_subtitle_name, valid_track_key,
};
use crate::sync::{LadderNumbering, SegmentSync};
use crate::{OutputBuildError, PlayRegistry};
use gammity_segment::hls_delta::{self, Skip};
use gammity_segment::scte35::HlsMarkers;

pub use crate::segmented::CLOSED_LINGER;

/// Default base path template; `{id}` is the stream id.
pub const DEFAULT_PATH: &str = "/hls/{id}";
/// File name of the playlist below the base path.
pub const PLAYLIST_NAME: &str = "index.m3u8";
/// The playlist is only served once this many segments exist (a player needs some to start).
pub const MIN_SEGMENTS: usize = 2;
/// How often idle sessions are looked for.
const SWEEP_INTERVAL: Duration = Duration::from_secs(1);
/// Path element of the keys below the base path (`{base}/key/{period}.key`).
pub const KEY_DIR: &str = "key";
/// A blocking request waits at most this many segment durations (AD-28), then gets a 503.
pub const BLOCK_TIMEOUT_SEGMENTS: u32 = 3;
/// `_HLS_msn` may be at most this many segments ahead of the newest complete segment.
pub const MAX_MSN_AHEAD: u64 = 2;

/// The delivery directives of a blocking playlist request (`_HLS_msn`, `_HLS_part`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BlockingRequest {
    /// `_HLS_msn`: the media sequence number the playlist must contain.
    pub msn: u64,
    /// `_HLS_part`: the part of segment `msn` it must contain.
    pub part: Option<u32>,
}

impl BlockingRequest {
    /// Reads the directives from a raw query string: `Ok(None)` without them, `Err` (the
    /// reason, for a 400) for a value that is not a decimal number or `_HLS_part` without
    /// `_HLS_msn`. The first occurrence of a directive counts.
    ///
    /// # Errors
    ///
    /// The directives are malformed (see above).
    pub fn parse(raw_query: Option<&str>) -> Result<Option<Self>, &'static str> {
        fn number<T: std::str::FromStr>(value: &str) -> Option<T> {
            (!value.is_empty() && value.len() <= 20 && value.bytes().all(|b| b.is_ascii_digit()))
                .then(|| value.parse().ok())
                .flatten()
        }
        let mut msn = None;
        let mut part = None;
        for pair in raw_query.unwrap_or("").split('&') {
            let (key, value) = pair.split_once('=').unwrap_or((pair, ""));
            match key {
                "_HLS_msn" if msn.is_none() => {
                    msn = Some(number(value).ok_or("_HLS_msn must be a media sequence number")?);
                }
                "_HLS_part" if part.is_none() => {
                    part = Some(number(value).ok_or("_HLS_part must be a part index")?);
                }
                _ => {}
            }
        }
        match (msn, part) {
            (None, None) => Ok(None),
            (None, Some(_)) => Err("_HLS_part needs _HLS_msn"),
            (Some(msn), part) => Ok(Some(Self { msn, part })),
        }
    }

    /// Whether the live edge has reached what the request waits for.
    #[must_use]
    pub fn reached(&self, edge: &LiveEdge) -> bool {
        match self.part {
            None => edge.has_segment(self.msn),
            Some(part) => edge.has_part(self.msn, part),
        }
    }
}

/// The raw query without the `_HLS_` delivery directives (they belong to one playlist
/// request, not to the URIs it lists); `None` when nothing is left.
#[must_use]
pub fn strip_directives(raw_query: &str) -> Option<String> {
    let kept: Vec<&str> = raw_query
        .split('&')
        .filter(|pair| !pair.is_empty() && !pair.starts_with("_HLS_"))
        .collect();
    (!kept.is_empty()).then(|| kept.join("&"))
}

/// How a wait for the live edge ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum WaitEnd {
    /// The condition holds.
    Reached,
    /// The output stopped.
    Stopped,
    /// The timeout passed first.
    TimedOut,
    /// The client already has the most waiting requests allowed.
    Busy,
}

/// Where encrypted HLS outputs get their key deriver: the secret in `<data_dir>/keys/hls.key`,
/// loaded (or created) the first time an output with `encryption` is built. Cheap to clone;
/// clones share state.
#[derive(Debug, Clone, Default)]
pub struct HlsKeys {
    inner: Arc<Mutex<KeysState>>,
}

#[derive(Debug, Default)]
struct KeysState {
    dir: Option<PathBuf>,
    deriver: Option<Arc<KeyDeriver>>,
}

impl HlsKeys {
    fn lock(&self) -> std::sync::MutexGuard<'_, KeysState> {
        self.inner.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Sets the key directory (`<data_dir>/keys`). A new directory forgets the loaded secret.
    pub fn set_dir(&self, dir: PathBuf) {
        let mut state = self.lock();
        if state.dir.as_ref() != Some(&dir) {
            state.dir = Some(dir);
            state.deriver = None;
        }
    }

    /// Uses this deriver instead of a secret on disk (tests).
    pub fn set_deriver(&self, deriver: Arc<KeyDeriver>) {
        self.lock().deriver = Some(deriver);
    }

    /// The deriver, loading or creating the secret on first use.
    ///
    /// # Errors
    ///
    /// No key directory is set, or the secret cannot be read or created.
    pub fn deriver(&self) -> Result<Arc<KeyDeriver>, String> {
        let mut state = self.lock();
        if let Some(d) = &state.deriver {
            return Ok(Arc::clone(d));
        }
        let dir = state
            .dir
            .clone()
            .ok_or_else(|| "no data directory for the HLS key secret".to_owned())?;
        let deriver = Arc::new(KeyDeriver::load_or_create(&dir).map_err(|e| {
            format!(
                "cannot load or create the HLS key secret {}: {e}",
                KeyDeriver::secret_path(&dir).display()
            )
        })?);
        tracing::info!(path = %KeyDeriver::secret_path(&dir).display(), "HLS key secret ready");
        state.deriver = Some(Arc::clone(&deriver));
        Ok(deriver)
    }
}

/// What a client asks for below the base path.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HlsResource {
    /// `index.m3u8`: the media playlist (TS) or the multivariant playlist (fMP4).
    Playlist,
    /// `{sequence}.ts` (TS).
    Segment(u64),
    /// `{sequence}.{part}.ts`: a part of a segment (TS, `low_latency`).
    Part(u64, u32),
    /// `media.m3u8`: the TS media playlist (TS).
    TsMedia,
    /// `{name}.m3u8`: the media playlist of a track (fMP4) or of a subtitle track (`sub0`).
    MediaPlaylist(String),
    /// `{track}/{sequence}.vtt`: a WebVTT segment of a subtitle track.
    WebVtt(String, u64),
    /// `{track}.srt`: the last minutes of a subtitle track as an SRT file.
    Srt(String),
    /// `{track}/init.mp4` (fMP4).
    Init(String),
    /// `{track}/init-{p}.mp4`: the init segment of a track for common encryption key period
    /// `p` (rotating keys, AD-67).
    InitKey(String, u64),
    /// `{track}/{sequence}.m4s` (fMP4).
    Fragment(String, u64),
    /// `{track}/{sequence}.{part}.m4s`: a part (one CMAF chunk) of a media segment (fMP4,
    /// `low_latency`).
    FragmentPart(String, u64, u32),
    /// `key/{period}.key`: the AES-128 key of a period (outputs with `encryption`).
    Key(u64),
    /// `drm/{kid}.key`: a content key in the clear (`identity` key format; outputs with
    /// `drm`, while the ClearKey test endpoint is on, AD-67).
    DrmKey([u8; 16]),
    /// `clearkey`: the ClearKey licence endpoint (`POST`; outputs with `drm`, AD-67).
    ClearKeyLicence,
    /// `v/{stream}/...`: a resource of variant `stream` of an ABR ladder (`variants`).
    Variant(String, Box<HlsResource>),
    /// `notice/...`: a segment (`{sequence}.ts`) or fMP4 file (`{track}/init.mp4`,
    /// `{track}/{sequence}.m4s`) of the notice stream, for a session the per-viewer limit
    /// switched to it (see [`crate::notice_splice`]).
    Notice(Box<HlsResource>),
}

impl HlsResource {
    /// Whether this is a playlist (a request that may wait for the first segments of an
    /// on-demand output).
    #[must_use]
    pub fn is_playlist(&self) -> bool {
        match self {
            Self::Playlist | Self::TsMedia | Self::MediaPlaylist(_) => true,
            Self::Variant(_, inner) => inner.is_playlist(),
            _ => false,
        }
    }

    /// Parses what follows `v/` below a base path: `{stream}/{name}` or
    /// `{stream}/{track}/{name}` (a resource of a variant of a ladder).
    #[must_use]
    pub fn parse_variant(rest: &str) -> Option<Self> {
        let (stream, rest) = rest.split_once('/')?;
        let valid = crate::variant_stream_ok(stream);
        if !valid {
            return None;
        }
        let inner = match rest.split_once('/') {
            None => Self::parse(rest)?,
            Some((track, name)) if !name.contains('/') => Self::parse_nested(track, name)?,
            Some(_) => return None,
        };
        Some(Self::Variant(stream.to_owned(), Box::new(inner)))
    }

    /// Parses the last path element.
    #[must_use]
    pub fn parse(name: &str) -> Option<Self> {
        if name == PLAYLIST_NAME {
            return Some(Self::Playlist);
        }
        if name == hls_playlist::TS_MEDIA_PLAYLIST {
            return Some(Self::TsMedia);
        }
        if name == crate::drm::CLEARKEY_LICENCE {
            return Some(Self::ClearKeyLicence);
        }
        if let Some(track) = name.strip_suffix(".srt") {
            return valid_subtitle_name(track).then(|| Self::Srt(track.to_owned()));
        }
        if let Some(track) = name.strip_suffix(".m3u8") {
            // Logical track names: `video`, `audio0`, `audio1`, ...
            let numbered = |prefix: &str| {
                track.strip_prefix(prefix).is_some_and(|n| {
                    !n.is_empty() && n.len() <= 2 && n.bytes().all(|b| b.is_ascii_digit())
                })
            };
            let valid = track == "video" || numbered("audio") || numbered("sub");
            return valid.then(|| Self::MediaPlaylist(track.to_owned()));
        }
        if let Some(stem) = name.strip_suffix(".ts")
            && let Some((sequence, part)) = stem.split_once('.')
        {
            let part = parse_part(part)?;
            return parse_sequence(sequence, "").map(|s| Self::Part(s, part));
        }
        parse_sequence(name, ".ts").map(Self::Segment)
    }

    /// Parses the last two path elements of an fMP4 file (`{track}/init.mp4`,
    /// `{track}/{sequence}.m4s`, `{track}/{sequence}.{part}.m4s`).
    #[must_use]
    pub fn parse_nested(track: &str, name: &str) -> Option<Self> {
        if track == KEY_DIR {
            return parse_sequence(name, ".key").map(Self::Key);
        }
        if track == crate::drm::CLEARKEY_DIR {
            return crate::drm::parse_key_name(name).map(Self::DrmKey);
        }
        if !valid_track_key(track) {
            return None;
        }
        if name == "init.mp4" {
            return Some(Self::Init(track.to_owned()));
        }
        if let Some(p) = name
            .strip_prefix("init-")
            .and_then(|n| parse_sequence(n, ".mp4"))
        {
            return Some(Self::InitKey(track.to_owned(), p));
        }
        if let Some(n) = parse_sequence(name, ".vtt") {
            return Some(Self::WebVtt(track.to_owned(), n));
        }
        if let Some(stem) = name.strip_suffix(".m4s")
            && let Some((sequence, part)) = stem.split_once('.')
        {
            let part = parse_part(part)?;
            return parse_sequence(sequence, "")
                .map(|s| Self::FragmentPart(track.to_owned(), s, part));
        }
        parse_sequence(name, ".m4s").map(|n| Self::Fragment(track.to_owned(), n))
    }
}

/// A part index in a file name: up to five decimal digits.
fn parse_part(text: &str) -> Option<u32> {
    (!text.is_empty() && text.len() <= 5 && text.bytes().all(|b| b.is_ascii_digit()))
        .then(|| text.parse().ok())
        .flatten()
}

/// An admitted request: what was asked and what the access policy answered.
pub type HlsAdmission = SegmentAdmission;

/// What the router knows about the client of one request.
pub type HlsClient = SegmentClient;

/// The answer to one request, without HTTP details (the router adds headers).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HlsReply {
    /// A playlist (media or multivariant).
    Playlist(String),
    /// A TS segment: its parts (zero-copy) and total length.
    Segment {
        /// Data, in order.
        parts: Vec<Bytes>,
        /// Total length in bytes.
        len: usize,
    },
    /// An fMP4 init or media segment.
    Mp4(Bytes),
    /// A WebVTT segment.
    WebVtt(String),
    /// An SRT file.
    Srt(String),
    /// The 16 bytes of an AES-128 key (never shown by `Debug`).
    Key(HlsKey),
    /// What the ClearKey test endpoint answered to a `drm/{kid}.key` request (AD-67).
    ClearKey(crate::drm::ClearKeyReply),
    /// Fewer than [`MIN_SEGMENTS`] segments exist yet; retry after this many seconds.
    NotReady {
        /// Seconds to wait.
        retry_after_s: u32,
    },
    /// The stream's codecs cannot be remuxed to fMP4; the reason.
    Unsupported(String),
    /// The segment does not exist (any more).
    NotFound,
    /// The client's session was closed by an administrator.
    SessionClosed,
    /// Malformed or impossible delivery directives (`_HLS_msn`, `_HLS_part`); the reason.
    BadRequest(&'static str),
    /// A blocking request waited for [`BLOCK_TIMEOUT_SEGMENTS`] segment durations without
    /// the live edge getting there.
    BlockTimeout,
    /// The client already has `window` waiting requests.
    TooManyWaiters,
}

/// The fMP4 state of an endpoint.
#[derive(Debug)]
struct Fmp4 {
    store: Arc<CmafStore>,
    unsupported: Arc<RwLock<Option<String>>>,
}

/// The HLS resources of one running output.
#[derive(Debug)]
pub struct HlsEndpoint {
    base: String,
    stream: StreamId,
    output: OutputId,
    store: Arc<SegmentStore>,
    fmp4: Option<Fmp4>,
    subtitles: Option<Arc<SubtitleStore>>,
    offer: SubtitleOffer,
    segment_s: u32,
    cancel: CancellationToken,
    clients: ClientSessions,
    /// SCTE-35 ad markers in the media playlists.
    ads: Option<(HlsMarkers, SharedTimeline)>,
    /// Present for an on-demand output.
    gate: Option<Arc<DemandGate>>,
    /// Present for an output with `encryption`.
    cipher: Option<Arc<SegmentCipher>>,
    /// Present for an output with `drm` (AD-67).
    drm: Option<Arc<Encryptor>>,
    /// The ClearKey policy (AD-67).
    drm_registry: crate::drm::DrmRegistry,
    /// The part target (90 kHz) of an output with `low_latency`.
    part_target_90k: Option<u64>,
    /// Where the outputs of the variants are found.
    registry: HlsRegistry,
    /// Stream ids of the variants of an ABR ladder (`variants`).
    variants: Vec<String>,
    container: HlsContainer,
    /// TS: the decoder configurations of the newest segments (codecs, resolution, frame
    /// rate), for the multivariant playlist of a ladder.
    ts_info: Arc<RwLock<Option<VariantInfo>>>,
}

/// The query string (without the `_HLS_` directives) appended to the URIs of rendition
/// reports.
fn report_suffix(client: &HlsClient) -> String {
    client
        .raw_query
        .as_deref()
        .and_then(strip_directives)
        .filter(|q| !q.is_empty())
        .map(|q| format!("?{q}"))
        .unwrap_or_default()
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

    /// The TS segments (empty with `container: "fmp4"`, see [`Self::cmaf_store`]).
    pub fn store(&self) -> &Arc<SegmentStore> {
        &self.store
    }

    /// The fMP4 segments, with `container: "fmp4"`.
    pub fn cmaf_store(&self) -> Option<&Arc<CmafStore>> {
        self.fmp4.as_ref().map(|f| &f.store)
    }

    /// Target segment duration in seconds.
    pub fn segment_s(&self) -> u32 {
        self.segment_s
    }

    /// The subtitle tracks and segments, unless subtitles are off.
    pub fn subtitles(&self) -> Option<&Arc<SubtitleStore>> {
        self.subtitles.as_ref()
    }

    /// Number of client sessions (live or refused).
    pub fn client_count(&self) -> usize {
        self.clients.len()
    }

    /// Answers a ClearKey licence request (`POST {base}/clearkey`, AD-67) of an admitted
    /// client.
    pub fn clearkey_licence(&self, client: &HlsClient, body: &[u8]) -> crate::drm::ClearKeyReply {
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

    /// The cipher of an output with `encryption`.
    pub fn cipher(&self) -> Option<&Arc<SegmentCipher>> {
        self.cipher.as_ref()
    }

    /// The part target of an output with `low_latency`.
    pub fn part_target(&self) -> Option<Duration> {
        self.part_target_90k
            .map(|t| Duration::from_micros(t * 1_000_000 / PTS_HZ))
    }

    /// The low-latency figures of the live playlist: the `PART-TARGET` it announces (the
    /// configured part length, or the longest listed part when longer) and the latency a
    /// player at `PART-HOLD-BACK` has behind the input: the hold-back (three part targets)
    /// plus one part target, since a part is published only once complete. `None` without
    /// `low_latency`.
    pub fn low_latency_status(&self) -> Option<(Duration, Duration)> {
        let configured = self.part_target_90k?;
        let ms = match &self.fmp4 {
            None => hls_playlist::part_target_ms(&self.store.part_window(), configured),
            Some(fmp4) => {
                // The figures of the main rendition (video, else the first audio track).
                let window = fmp4.store.part_window();
                let main = window
                    .segments
                    .last()
                    .and_then(|s| {
                        s.period
                            .track_named("video")
                            .or_else(|| s.period.tracks.first().map(|t| (0, t)))
                    })
                    .map(|(_, t)| t.name.clone());
                match main {
                    Some(name) => hls_playlist::cmaf_part_target_ms(&window, &name, configured),
                    None => configured * 1000 / PTS_HZ,
                }
            }
        };
        Some((Duration::from_millis(ms), Duration::from_millis(ms * 4)))
    }

    /// The longest a blocking request waits.
    fn block_timeout(&self) -> Duration {
        Duration::from_secs(u64::from(self.segment_s.max(1)) * u64::from(BLOCK_TIMEOUT_SEGMENTS))
    }

    /// Whether `resource` is a low-latency media playlist of an output with `low_latency`:
    /// TS segments: the media playlist (`index.m3u8` unless it is the multivariant playlist
    /// of subtitles); fMP4: the playlist of a track (not of a subtitle track).
    fn is_low_latency_media(&self, resource: &HlsResource) -> bool {
        self.part_target_90k.is_some()
            && match (resource, &self.fmp4) {
                (HlsResource::TsMedia, None) => true,
                (HlsResource::Playlist, None) => {
                    self.subtitle_tracks().is_empty() && self.variants.is_empty()
                }
                (HlsResource::MediaPlaylist(name), Some(_)) => !name.starts_with("sub"),
                _ => false,
            }
    }

    /// The live edge a low-latency request waits on: the TS store's, or that of the fMP4
    /// track with logical name `track`.
    fn live_edge(&self, track: Option<&str>) -> LiveEdge {
        match (&self.fmp4, track) {
            (Some(fmp4), Some(name)) => fmp4.store.live_edge(name),
            _ => self.store.live_edge(),
        }
    }

    /// The generation of the store that holds the parts.
    fn subscribe(&self) -> watch::Receiver<u64> {
        match &self.fmp4 {
            Some(fmp4) => fmp4.store.subscribe(),
            None => self.store.subscribe(),
        }
    }

    /// Whether the output runs on demand (see the module documentation).
    pub fn on_demand(&self) -> bool {
        self.gate.is_some()
    }

    /// Whether the segmenter of an on-demand output is running and holds enough segments to
    /// serve a playlist (`true` for an output that is not on demand and has them).
    pub fn is_ready(&self) -> bool {
        self.can_answer()
    }

    fn can_answer(&self) -> bool {
        match &self.fmp4 {
            None => self.store.playlist_segments().len() >= MIN_SEGMENTS,
            Some(fmp4) => {
                fmp4.unsupported
                    .read()
                    .unwrap_or_else(PoisonError::into_inner)
                    .is_some()
                    || ready_segments(&fmp4.store, MIN_SEGMENTS).is_some()
            }
        }
    }

    /// Registers a request for an on-demand output (it wakes an idle segmenter) and, for a
    /// playlist, waits until the segmenter can answer (at most `2 * segment_s + 5` seconds).
    /// Does nothing for an output that is not on demand. Call it once the request is
    /// admitted and before [`Self::serve`].
    pub async fn demand(&self, resource: &HlsResource) {
        if let HlsResource::Variant(stream, inner) = resource
            && let Some(member) = self.member(stream)
        {
            Box::pin(member.demand(inner)).await;
        }
        if let Some(gate) = &self.gate {
            gate.touch();
            if resource.is_playlist() {
                gate.wait_ready().await;
            }
        }
    }

    fn not_ready(&self) -> HlsReply {
        HlsReply::NotReady {
            retry_after_s: self.segment_s.max(1),
        }
    }

    /// Answers one request, waiting where low-latency HLS asks for it (see the module
    /// documentation): a blocking playlist reload (`_HLS_msn`, `_HLS_part`) waits until the
    /// playlist has what it asks for, a request for the hinted part until that part is
    /// complete. Everything else is answered at once, exactly as [`Self::serve`] does.
    /// Dropping the future (the client went away) ends the wait at once; nothing of the
    /// segment data is held while waiting.
    ///
    /// A resource of a variant (`v/{stream}/...`) is answered by that variant's output, with
    /// this output's sessions; the main media playlists of a low-latency ladder get the
    /// rendition reports of the other members.
    pub async fn serve_async(
        &self,
        resource: HlsResource,
        client: HlsClient,
        head: bool,
    ) -> HlsReply {
        let suffix = report_suffix(&client);
        match resource {
            HlsResource::Variant(stream, inner) => {
                let Some(member) = self.member(&stream) else {
                    return HlsReply::NotFound;
                };
                if matches!(*inner, HlsResource::Variant(..)) {
                    return HlsReply::NotFound;
                }
                let main = member.ladder_media(&inner);
                let reply =
                    Box::pin(member.serve_async_with(*inner, client, head, &self.clients)).await;
                self.with_reports(reply, main, Some(&stream), &suffix)
            }
            resource => {
                let main = !self.variants.is_empty() && self.ladder_media(&resource);
                let reply = self
                    .serve_async_with(resource, client, head, &self.clients)
                    .await;
                self.with_reports(reply, main, None, &suffix)
            }
        }
    }

    /// Answers one request. `head` requests get the same answer but count no bytes. A
    /// resource of a variant (`v/{stream}/...`) is answered by that variant's output, with
    /// this output's sessions.
    pub fn serve(&self, resource: HlsResource, client: HlsClient, head: bool) -> HlsReply {
        let suffix = report_suffix(&client);
        match resource {
            HlsResource::Variant(stream, inner) => {
                let Some(member) = self.member(&stream) else {
                    return HlsReply::NotFound;
                };
                if matches!(*inner, HlsResource::Variant(..)) {
                    return HlsReply::NotFound;
                }
                let main = member.ladder_media(&inner);
                let reply = member.serve_with(*inner, client, head, &self.clients);
                self.with_reports(reply, main, Some(&stream), &suffix)
            }
            resource => {
                let main = !self.variants.is_empty() && self.ladder_media(&resource);
                let reply = self.serve_with(resource, client, head, &self.clients);
                self.with_reports(reply, main, None, &suffix)
            }
        }
    }

    /// The running output of variant `stream` of this ladder, if it is listed in
    /// `variants` and runs.
    fn member(&self, stream: &str) -> Option<Arc<HlsEndpoint>> {
        if !self.variants.iter().any(|v| v == stream) {
            return None;
        }
        self.registry.member(stream, self.container)
    }

    /// Whether `resource` is this output's main low-latency media playlist (the one a ladder
    /// lists): TS: `media.m3u8`; fMP4: `video.m3u8`.
    fn ladder_media(&self, resource: &HlsResource) -> bool {
        self.part_target_90k.is_some()
            && match (resource, &self.fmp4) {
                (HlsResource::TsMedia, None) => true,
                (HlsResource::MediaPlaylist(name), Some(_)) => name == "video",
                _ => false,
            }
    }

    /// The variants of this ladder that can be listed now (running, with segments), with
    /// their stream ids, in the order of `variants`.
    fn ladder_members(&self) -> Vec<(String, Arc<HlsEndpoint>)> {
        self.variants
            .iter()
            .filter_map(|v| self.member(v).map(|m| (v.clone(), m)))
            .filter(|(_, m)| {
                // An idle on-demand variant starts when its ladder is watched.
                if let Some(gate) = &m.gate {
                    gate.touch();
                }
                m.can_answer() && !m.unsupported()
            })
            .collect()
    }

    fn unsupported(&self) -> bool {
        self.fmp4.as_ref().is_some_and(|f| {
            f.unsupported
                .read()
                .unwrap_or_else(PoisonError::into_inner)
                .is_some()
        })
    }

    /// Appends to a low-latency media playlist of the ladder (`main`) the rendition reports
    /// of the other members' main playlists, relative to the playlist of member `from`
    /// (`None`: this output's own).
    fn with_reports(
        &self,
        reply: HlsReply,
        main: bool,
        from: Option<&str>,
        suffix: &str,
    ) -> HlsReply {
        let HlsReply::Playlist(mut text) = reply else {
            return reply;
        };
        if !main {
            return HlsReply::Playlist(text);
        }
        let name = match &self.fmp4 {
            None => hls_playlist::TS_MEDIA_PLAYLIST.to_owned(),
            Some(_) => hls_playlist::cmaf_playlist_name("video"),
        };
        let mut reports = Vec::new();
        if from.is_some() {
            reports.extend(self.rendition_report(format!("../../{name}")));
        }
        for (stream, m) in self.ladder_members() {
            if from == Some(stream.as_str()) {
                continue;
            }
            let uri = match from {
                Some(_) => format!("../{stream}/{name}"),
                None => format!("v/{stream}/{name}"),
            };
            reports.extend(m.rendition_report(uri));
        }
        text.push_str(&hls_playlist::rendition_reports(&reports, suffix));
        HlsReply::Playlist(text)
    }

    /// Where this output's main media playlist stands, as a rendition report under `uri`.
    fn rendition_report(&self, uri: String) -> Option<hls_playlist::RenditionReport> {
        let edge = self.live_edge(self.fmp4.as_ref().map(|_| "video"));
        let (last_msn, last_part) = if edge.open_parts > 0 {
            (edge.open_sequence, Some(edge.open_parts - 1))
        } else {
            (
                edge.latest?,
                edge.latest_parts.and_then(|n| n.checked_sub(1)),
            )
        };
        Some(hls_playlist::RenditionReport {
            uri,
            last_msn,
            last_part,
        })
    }

    /// The variants of the multivariant playlist of a ladder: this output and its running
    /// variants (`None` until this output has segments).
    fn ladder_variants(&self) -> Option<Vec<ladder::LadderVariant>> {
        let mut out = vec![self.ladder_variant("")?];
        for (stream, m) in self.ladder_members() {
            if let Some(v) = m.ladder_variant(&format!("v/{stream}/")) {
                out.push(v);
            }
        }
        Some(out)
    }

    /// This output as a variant of a ladder, its playlist below `prefix`.
    fn ladder_variant(&self, prefix: &str) -> Option<ladder::LadderVariant> {
        match &self.fmp4 {
            None => {
                let segments = self.store.playlist_segments();
                (segments.len() >= MIN_SEGMENTS).then(|| {
                    ladder::ts_variant(
                        format!("{prefix}{}", hls_playlist::TS_MEDIA_PLAYLIST),
                        &segments,
                        self.ts_info
                            .read()
                            .unwrap_or_else(PoisonError::into_inner)
                            .clone(),
                    )
                })
            }
            Some(fmp4) => {
                let segments = ready_segments(&fmp4.store, MIN_SEGMENTS)?;
                ladder::cmaf_variant(prefix, &segments)
            }
        }
    }

    /// [`Self::serve_async`] of a resource of this endpoint, with the sessions of `clients`
    /// (this output's own, or those of the ladder output that serves it as a variant).
    async fn serve_async_with(
        &self,
        resource: HlsResource,
        client: HlsClient,
        head: bool,
        clients: &ClientSessions,
    ) -> HlsReply {
        if self.cancel.is_cancelled() {
            return HlsReply::NotFound;
        }
        if self.part_target_90k.is_none() {
            return self.serve_with(resource, client, head, clients);
        }
        match resource {
            HlsResource::Part(sequence, index) if self.fmp4.is_none() => {
                return self
                    .serve_part(sequence, index, client, head, clients)
                    .await;
            }
            HlsResource::FragmentPart(key, sequence, index) if self.fmp4.is_some() => {
                return self
                    .serve_cmaf_part(key, sequence, index, client, head, clients)
                    .await;
            }
            _ => {}
        }
        if !resource.is_playlist() {
            return self.serve_with(resource, client, head, clients);
        }
        let directives = BlockingRequest::parse(client.raw_query.as_deref());
        // `_HLS_skip` is read (and the directives are removed from the query) by
        // `serve_with`; a malformed one is refused before waiting.
        if let Err(reason) = Skip::parse(client.raw_query.as_deref()) {
            return HlsReply::BadRequest(reason);
        }
        if !self.is_low_latency_media(&resource) {
            return self.serve_with(resource, client, head, clients);
        }
        let request = match directives {
            Ok(Some(request)) => request,
            Ok(None) => return self.serve_with(resource, client, head, clients),
            Err(reason) => return HlsReply::BadRequest(reason),
        };
        let track = match &resource {
            HlsResource::MediaPlaylist(name) => Some(name.as_str()),
            _ => None,
        };
        let edge = self.live_edge(track);
        let live = edge.latest.unwrap_or(edge.open_sequence.saturating_sub(1));
        if request.msn > live.saturating_add(MAX_MSN_AHEAD) {
            return HlsReply::BadRequest(
                "_HLS_msn is more than two segments ahead of the live edge",
            );
        }
        if let Some(reply) = self.closed_session(&client, clients) {
            return reply;
        }
        let track = track.map(str::to_owned);
        match self
            .wait_for(&client, clients, track.as_deref(), |e| {
                request.reached(e) && self.can_answer()
            })
            .await
        {
            WaitEnd::Reached => self.serve_with(resource, client, head, clients),
            WaitEnd::Stopped => HlsReply::NotFound,
            WaitEnd::TimedOut => HlsReply::BlockTimeout,
            WaitEnd::Busy => HlsReply::TooManyWaiters,
        }
    }

    /// A part; the hinted one (the next part of the open segment) is waited for.
    async fn serve_part(
        &self,
        sequence: u64,
        index: u32,
        client: HlsClient,
        head: bool,
        clients: &ClientSessions,
    ) -> HlsReply {
        let edge = self.store.live_edge();
        if edge.open_sequence == sequence && edge.open_parts == index {
            if let Some(reply) = self.closed_session(&client, clients) {
                return reply;
            }
            // Done once the part exists, or the segment closed without it (then a 404).
            match self
                .wait_for(&client, clients, None, |e| {
                    e.open_sequence != sequence || e.open_parts > index
                })
                .await
            {
                WaitEnd::Reached => {}
                WaitEnd::Stopped => return HlsReply::NotFound,
                WaitEnd::TimedOut => return HlsReply::BlockTimeout,
                WaitEnd::Busy => return HlsReply::TooManyWaiters,
            }
        }
        self.serve_with(HlsResource::Part(sequence, index), client, head, clients)
    }

    /// A part of an fMP4 track (`{key}/{sequence}.{part}.m4s`); the hinted one (the track's
    /// next part of the open segment) is waited for.
    async fn serve_cmaf_part(
        &self,
        key: String,
        sequence: u64,
        index: u32,
        client: HlsClient,
        head: bool,
        clients: &ClientSessions,
    ) -> HlsReply {
        let Some(name) = self.fmp4.as_ref().and_then(|f| {
            let period = f.store.period_of(&key)?;
            period.track(&key).map(|(_, t)| t.name.clone())
        }) else {
            return HlsReply::NotFound;
        };
        let edge = self.live_edge(Some(&name));
        if edge.open_sequence == sequence && edge.open_parts == index {
            if let Some(reply) = self.closed_session(&client, clients) {
                return reply;
            }
            match self
                .wait_for(&client, clients, Some(&name), |e| {
                    e.open_sequence != sequence || e.open_parts > index
                })
                .await
            {
                WaitEnd::Reached => {}
                WaitEnd::Stopped => return HlsReply::NotFound,
                WaitEnd::TimedOut => return HlsReply::BlockTimeout,
                WaitEnd::Busy => return HlsReply::TooManyWaiters,
            }
        }
        self.serve_with(
            HlsResource::FragmentPart(key, sequence, index),
            client,
            head,
            clients,
        )
    }

    /// `SessionClosed` for a client whose session an administrator closed (marking a known
    /// client as seen: a blocking request is activity).
    fn closed_session(&self, client: &HlsClient, clients: &ClientSessions) -> Option<HlsReply> {
        matches!(clients.touch_existing(client), KnownClient::Closed)
            .then_some(HlsReply::SessionClosed)
    }

    /// Waits until `done` holds for the live edge (of the fMP4 track `track`, else of the TS
    /// store), the output stops or the block timeout passes. Wakes on every move of the
    /// store's generation; between checks it holds no lock and no segment data. A request
    /// that has to wait counts against the client's cap of `window` waiting requests.
    async fn wait_for(
        &self,
        client: &HlsClient,
        clients: &ClientSessions,
        track: Option<&str>,
        done: impl Fn(&LiveEdge) -> bool,
    ) -> WaitEnd {
        let mut generation = self.subscribe();
        generation.borrow_and_update();
        if done(&self.live_edge(track)) {
            return WaitEnd::Reached;
        }
        let Some(_waiting) = clients.begin_wait(client, self.store.config().window) else {
            return WaitEnd::Busy;
        };
        let deadline = tokio::time::Instant::now() + self.block_timeout();
        loop {
            tokio::select! {
                biased;
                () = self.cancel.cancelled() => return WaitEnd::Stopped,
                changed = generation.changed() => {
                    if changed.is_err() {
                        return WaitEnd::Stopped;
                    }
                }
                () = tokio::time::sleep_until(deadline) => return WaitEnd::TimedOut,
            }
            if done(&self.live_edge(track)) {
                return WaitEnd::Reached;
            }
        }
    }

    /// [`Self::serve`] of a resource of this endpoint, with the sessions of `clients` (this
    /// output's own, or those of the ladder output that serves this one as a variant).
    fn serve_with(
        &self,
        resource: HlsResource,
        mut client: HlsClient,
        head: bool,
        clients: &ClientSessions,
    ) -> HlsReply {
        if self.cancel.is_cancelled() {
            return HlsReply::NotFound;
        }
        // A playlist request: the delta update it asks for (`_HLS_skip`); the `_HLS_`
        // directives belong to this request, not to the URIs of the playlist.
        let mut skip = None;
        if resource.is_playlist() {
            match Skip::parse(client.raw_query.as_deref()) {
                Ok(s) => skip = s,
                Err(reason) => return HlsReply::BadRequest(reason),
            }
            client.raw_query = client.raw_query.as_deref().and_then(strip_directives);
        }
        if let Some(gate) = &self.gate {
            gate.touch();
        }
        if let HlsResource::Key(period) = resource {
            return self.serve_key(period, &client, head, clients);
        }
        if let HlsResource::DrmKey(kid) = resource {
            return HlsReply::ClearKey(crate::drm::raw_key(
                &self.drm_registry,
                self.drm.as_deref(),
                client.remote.map(|a| a.ip()),
                &kid,
            ));
        }
        // A session switched to the notice stream of the per-viewer limit.
        if let Some((session, plan)) = clients.noticed(&client)
            && let NoticePlan::Hls(splice) = &*plan
        {
            return self.serve_noticed(resource, &client, head, clients, &session, splice);
        }
        if matches!(resource, HlsResource::Notice(_)) {
            return match clients.touch_existing(&client) {
                KnownClient::Closed => HlsReply::SessionClosed,
                KnownClient::Live(_) | KnownClient::Unknown => HlsReply::NotFound,
            };
        }
        let subtitles = matches!(&resource, HlsResource::MediaPlaylist(n) if n.starts_with("sub"));
        let reply = match &self.fmp4 {
            None => self.serve_ts(&resource, &client),
            Some(fmp4) => self.serve_fmp4(fmp4, resource, &client),
        };
        let reply = match reply {
            HlsReply::Playlist(text) => HlsReply::Playlist(self.skippable(text, skip, subtitles)),
            reply => reply,
        };
        if !matches!(
            reply,
            HlsReply::Playlist(_)
                | HlsReply::Segment { .. }
                | HlsReply::Mp4(_)
                | HlsReply::WebVtt(_)
                | HlsReply::Srt(_)
        ) {
            return reply;
        }
        let Some(session) = clients.touch(client) else {
            return HlsReply::SessionClosed;
        };
        if !head {
            match &reply {
                HlsReply::Segment { len, .. } => clients.sent(&session, *len),
                HlsReply::Mp4(data) => clients.sent(&session, data.len()),
                HlsReply::WebVtt(text) | HlsReply::Srt(text) => {
                    clients.sent(&session, text.len());
                }
                _ => {}
            }
        }
        reply
    }

    /// A media playlist as a client gets it: with `CAN-SKIP-UNTIL` (see
    /// [`hls_delta::advertise`]; `CAN-SKIP-DATERANGES=YES` when the output writes
    /// `EXT-X-DATERANGE` ad markers, never on a subtitle playlist) and, for a request with
    /// `_HLS_skip`, as the delta update ([`hls_delta::delta`]; the full playlist when it has
    /// nothing old enough to skip). A multivariant playlist comes back unchanged.
    fn skippable(&self, text: String, skip: Option<Skip>, subtitles: bool) -> String {
        let ads = self
            .ads
            .as_ref()
            .filter(|(style, _)| style.daterange() && !subtitles);
        let text = hls_delta::advertise(text, ads.is_some());
        let Some(skip) = skip else {
            return text;
        };
        let removed = match (ads, skip) {
            (Some((_, timeline)), Skip::SegmentsAndDateranges) => hls_delta::media_sequence(&text)
                .map(|first| timeline.recent_daterange_ids(first))
                .unwrap_or_default(),
            _ => Vec::new(),
        };
        hls_delta::delta(&text, skip, &removed).unwrap_or(text)
    }

    /// The key of `period`, if a kept segment uses it. Counts towards the client's session
    /// (16 bytes) without opening one.
    fn serve_key(
        &self,
        period: u64,
        client: &HlsClient,
        head: bool,
        clients: &ClientSessions,
    ) -> HlsReply {
        let Some(cipher) = &self.cipher else {
            return HlsReply::NotFound;
        };
        let used = match &self.fmp4 {
            None => self.store.has_key_period(period),
            Some(fmp4) => fmp4.store.has_key_period(period),
        };
        if !used {
            return HlsReply::NotFound;
        }
        // Keys of an external key server are served there, never here.
        if cipher.key_uri(period).is_some() {
            return HlsReply::NotFound;
        }
        let Some(key) = cipher.key(period) else {
            return HlsReply::NotFound;
        };
        match clients.touch_existing(client) {
            KnownClient::Closed => return HlsReply::SessionClosed,
            KnownClient::Live(session) if !head => {
                clients.sent(&session, key.as_bytes().len());
            }
            KnownClient::Live(_) | KnownClient::Unknown => {}
        }
        HlsReply::Key(key)
    }

    /// The subtitle tracks listed as renditions (empty when off, without the `webvtt`
    /// format, or none found yet).
    fn subtitle_tracks(&self) -> Vec<gammity_segment::subtitles::SubtitleTrack> {
        self.subtitles
            .as_ref()
            .filter(|_| self.offer.webvtt)
            .map(|s| s.tracks())
            .unwrap_or_default()
    }

    /// A subtitle playlist (`sub0`), WebVTT segment or SRT file; `None` when `resource` is
    /// none of them.
    fn serve_subtitles(&self, resource: &HlsResource, client: &HlsClient) -> Option<HlsReply> {
        if let HlsResource::Srt(name) = resource {
            return Some(
                self.subtitles
                    .as_ref()
                    .filter(|_| self.offer.srt)
                    .and_then(|store| srt_download(store, name, client.raw_query.as_deref()))
                    .map_or(HlsReply::NotFound, HlsReply::Srt),
            );
        }
        let (name, sequence) = match resource {
            HlsResource::MediaPlaylist(name) if name.starts_with("sub") => (name, None),
            HlsResource::WebVtt(name, sequence) => (name, Some(*sequence)),
            _ => return None,
        };
        let Some(store) = self.subtitles.as_ref().filter(|_| self.offer.webvtt) else {
            return Some(HlsReply::NotFound);
        };
        let Some(index) = store.track_index(name) else {
            return Some(HlsReply::NotFound);
        };
        Some(match sequence {
            None => {
                let segments = store.playlist_segments();
                if segments.is_empty() {
                    self.not_ready()
                } else {
                    HlsReply::Playlist(hls_playlist::render_subtitle_media(
                        &segments,
                        name,
                        &client.uri_suffix(),
                    ))
                }
            }
            Some(sequence) => store.get(sequence).map_or(HlsReply::NotFound, |s| {
                HlsReply::WebVtt(webvtt::segment(&s, index))
            }),
        })
    }

    fn serve_ts(&self, resource: &HlsResource, client: &HlsClient) -> HlsReply {
        self.serve_ts_with(resource, client, true)
    }

    /// Like [`Self::serve_ts`]; `low_latency: false` renders the plain playlist even for an
    /// output with `low_latency` (HTTP push: see [`PushSource`]).
    fn serve_ts_with(
        &self,
        resource: &HlsResource,
        client: &HlsClient,
        low_latency: bool,
    ) -> HlsReply {
        if let Some(reply) = self.serve_subtitles(resource, client) {
            return reply;
        }
        match *resource {
            HlsResource::Playlist | HlsResource::TsMedia => {
                let segments = self.store.playlist_segments();
                let subs = self.subtitle_tracks();
                if segments.len() < MIN_SEGMENTS {
                    self.not_ready()
                } else if *resource == HlsResource::Playlist && !self.variants.is_empty() {
                    match self.ladder_variants() {
                        Some(variants) => HlsReply::Playlist(ladder::render_ts_master(
                            variants,
                            &subs,
                            &client.uri_suffix(),
                        )),
                        None => self.not_ready(),
                    }
                } else if *resource == HlsResource::Playlist && !subs.is_empty() {
                    HlsReply::Playlist(hls_playlist::render_ts_master(
                        &segments,
                        &subs,
                        &client.uri_suffix(),
                    ))
                } else if let Some(part_target) = self.part_target_90k.filter(|_| low_latency) {
                    let window = self.store.part_window();
                    let suffix = client.uri_suffix();
                    HlsReply::Playlist(match &self.ads {
                        Some((style, timeline)) => hls_playlist::render_low_latency(
                            &window,
                            part_target,
                            &suffix,
                            &|seq| timeline.hls_lines(seq, *style),
                        ),
                        None => {
                            hls_playlist::render_low_latency(&window, part_target, &suffix, &|_| {
                                String::new()
                            })
                        }
                    })
                } else {
                    HlsReply::Playlist(match &self.ads {
                        Some((style, timeline)) => {
                            hls_playlist::render_with(&segments, &client.uri_suffix(), &|seq| {
                                timeline.hls_lines(seq, *style)
                            })
                        }
                        None => hls_playlist::render(&segments, &client.uri_suffix()),
                    })
                }
            }
            HlsResource::Segment(sequence) => match self.store.get(sequence) {
                Some(segment) => HlsReply::Segment {
                    parts: segment.parts().to_vec(),
                    len: segment.len(),
                },
                None => HlsReply::NotFound,
            },
            HlsResource::Part(sequence, index) => match self.store.part(sequence, index) {
                Some(part) => HlsReply::Segment {
                    parts: part.parts().to_vec(),
                    len: part.len(),
                },
                None => HlsReply::NotFound,
            },
            _ => HlsReply::NotFound,
        }
    }

    fn serve_fmp4(&self, fmp4: &Fmp4, resource: HlsResource, client: &HlsClient) -> HlsReply {
        if let Some(reply) = self.serve_subtitles(&resource, client) {
            return reply;
        }
        let playlist = matches!(
            resource,
            HlsResource::Playlist | HlsResource::MediaPlaylist(_)
        );
        if playlist
            && let Some(reason) = fmp4
                .unsupported
                .read()
                .unwrap_or_else(PoisonError::into_inner)
                .clone()
        {
            return HlsReply::Unsupported(reason);
        }
        match resource {
            HlsResource::Playlist if !self.variants.is_empty() => {
                match (
                    ready_segments(&fmp4.store, MIN_SEGMENTS),
                    self.ladder_variants(),
                ) {
                    (Some(own), Some(variants)) => ladder::render_cmaf_master(
                        &own,
                        variants,
                        &self.subtitle_tracks(),
                        &client.uri_suffix(),
                    )
                    .map_or_else(|| self.not_ready(), HlsReply::Playlist),
                    _ => self.not_ready(),
                }
            }
            HlsResource::Playlist => match ready_segments(&fmp4.store, MIN_SEGMENTS) {
                Some(segments) => match segments.last() {
                    Some(latest) => HlsReply::Playlist(hls_playlist::render_cmaf_master(
                        latest,
                        &self.subtitle_tracks(),
                        &client.uri_suffix(),
                    )),
                    None => self.not_ready(),
                },
                None => self.not_ready(),
            },
            HlsResource::MediaPlaylist(name) if self.part_target_90k.is_some() => {
                match ready_segments(&fmp4.store, MIN_SEGMENTS) {
                    Some(_) => self.cmaf_low_latency(fmp4, &name, client),
                    None => self.not_ready(),
                }
            }
            HlsResource::MediaPlaylist(name) => match ready_segments(&fmp4.store, MIN_SEGMENTS) {
                Some(segments) => match &self.ads {
                    Some((style, timeline)) => hls_playlist::render_cmaf_media_with(
                        &segments,
                        &name,
                        &client.uri_suffix(),
                        &|seq| timeline.hls_lines(seq, *style),
                    ),
                    None => hls_playlist::render_cmaf_media(&segments, &name, &client.uri_suffix()),
                }
                .map_or(HlsReply::NotFound, HlsReply::Playlist),
                None => self.not_ready(),
            },
            HlsResource::Init(track) => fmp4
                .store
                .init(&track)
                .map_or(HlsReply::NotFound, HlsReply::Mp4),
            HlsResource::InitKey(track, p) => fmp4
                .store
                .init_for_key(&track, p)
                .map_or(HlsReply::NotFound, HlsReply::Mp4),
            HlsResource::Fragment(track, sequence) => fmp4
                .store
                .fragment(&track, sequence)
                .map_or(HlsReply::NotFound, HlsReply::Mp4),
            HlsResource::FragmentPart(track, sequence, index) => fmp4
                .store
                .part(&track, sequence, index)
                .map_or(HlsReply::NotFound, |c| HlsReply::Mp4(c.data.clone())),
            HlsResource::Segment(_)
            | HlsResource::Part(..)
            | HlsResource::TsMedia
            | HlsResource::WebVtt(..)
            | HlsResource::Srt(_)
            | HlsResource::Key(_)
            | HlsResource::DrmKey(_)
            | HlsResource::ClearKeyLicence
            | HlsResource::Variant(..)
            | HlsResource::Notice(_) => HlsReply::NotFound,
        }
    }

    /// The low-latency media playlist of fMP4 track `name`, with a rendition report for
    /// every other track of the newest period.
    fn cmaf_low_latency(&self, fmp4: &Fmp4, name: &str, client: &HlsClient) -> HlsReply {
        let Some(part_target) = self.part_target_90k else {
            return HlsReply::NotFound;
        };
        let window = fmp4.store.part_window();
        let suffix = client.uri_suffix();
        let text = match &self.ads {
            Some((style, timeline)) => {
                hls_playlist::render_cmaf_low_latency(&window, name, part_target, &suffix, &|seq| {
                    timeline.hls_lines(seq, *style)
                })
            }
            None => {
                hls_playlist::render_cmaf_low_latency(&window, name, part_target, &suffix, &|_| {
                    String::new()
                })
            }
        };
        let Some(mut text) = text else {
            return HlsReply::NotFound;
        };
        let others: Vec<String> = window
            .open
            .as_ref()
            .map(|o| &o.period)
            .or_else(|| window.segments.last().map(|s| &s.period))
            .map(|p| {
                p.tracks
                    .iter()
                    .filter(|t| t.name != name)
                    .map(|t| t.name.clone())
                    .collect()
            })
            .unwrap_or_default();
        let reports: Vec<hls_playlist::RenditionReport> = others
            .iter()
            .filter_map(|other| {
                let edge = fmp4.store.live_edge(other);
                let (last_msn, last_part) = if edge.open_parts > 0 {
                    (edge.open_sequence, Some(edge.open_parts - 1))
                } else {
                    (
                        edge.latest?,
                        edge.latest_parts.and_then(|n| n.checked_sub(1)),
                    )
                };
                Some(hls_playlist::RenditionReport {
                    uri: hls_playlist::cmaf_playlist_name(other),
                    last_msn,
                    last_part,
                })
            })
            .collect();
        text.push_str(&hls_playlist::rendition_reports(&reports, &suffix));
        HlsReply::Playlist(text)
    }

    /// Ends the sessions of clients that made no request for three segment durations, and
    /// forgets refused clients after [`CLOSED_LINGER`].
    pub fn expire_sessions(&self, now: Instant) {
        self.clients.expire(now);
    }

    /// Answers a request of a session that the per-viewer limit switched to the notice
    /// stream (see [`crate::notice_splice`]): its media playlists with the notice spliced in,
    /// the notice files below `notice/`, and the old files up to the splice point. Bytes
    /// count for the notice session.
    fn serve_noticed(
        &self,
        resource: HlsResource,
        client: &HlsClient,
        head: bool,
        clients: &ClientSessions,
        session: &Session,
        splice: &HlsSplice,
    ) -> HlsReply {
        let last = splice.at.last_old;
        let reply = match resource {
            r if r.is_playlist() => return self.noticed_playlist(&r, client, splice),
            HlsResource::Notice(inner) => splice.notice.notice_file(*inner),
            HlsResource::Segment(n) | HlsResource::Fragment(_, n) | HlsResource::WebVtt(_, n)
                if n > last =>
            {
                HlsReply::NotFound
            }
            r @ (HlsResource::Segment(_)
            | HlsResource::Fragment(..)
            | HlsResource::WebVtt(..)
            | HlsResource::Init(_)
            | HlsResource::InitKey(..)) => match &self.fmp4 {
                None => self.serve_ts(&r, client),
                Some(fmp4) => self.serve_fmp4(fmp4, r, client),
            },
            _ => HlsReply::NotFound,
        };
        if !head {
            match &reply {
                HlsReply::Segment { len, .. } => clients.sent(session, *len),
                HlsReply::Mp4(data) => clients.sent(session, data.len()),
                HlsReply::WebVtt(text) => clients.sent(session, text.len()),
                _ => {}
            }
        }
        reply
    }

    /// A playlist of a switched session: a media playlist with the notice spliced in (a
    /// subtitle playlist ends at the splice point); the multivariant playlist as it is.
    fn noticed_playlist(
        &self,
        resource: &HlsResource,
        client: &HlsClient,
        splice: &HlsSplice,
    ) -> HlsReply {
        let old = match &self.fmp4 {
            None => self.serve_ts_with(resource, client, false),
            Some(fmp4) => self.serve_fmp4(fmp4, resource.clone(), client),
        };
        let HlsReply::Playlist(old) = old else {
            return old;
        };
        if !crate::notice_splice::is_media_playlist(&old) {
            return HlsReply::Playlist(old);
        }
        let subtitles = matches!(resource, HlsResource::MediaPlaylist(n) if n.starts_with("sub"));
        let notice = if subtitles {
            None
        } else {
            splice.notice.notice_media(resource, client)
        };
        crate::notice_splice::compose_hls(&old, notice.as_deref(), &splice.at, subtitles)
            .map_or(HlsReply::NotFound, HlsReply::Playlist)
    }

    /// Whether this output can be spliced into the sessions of another as the notice stream:
    /// running, not a ladder, not low-latency, clear, with remuxable codecs.
    fn can_be_notice(&self) -> bool {
        !self.cancel.is_cancelled()
            && self.variants.is_empty()
            && self.part_target_90k.is_none()
            && self.cipher.is_none()
            && self.drm.is_none()
            && !self.unsupported()
    }

    /// This output as the notice stream: the media playlist that goes with `resource` of the
    /// switched session (TS: the media playlist; fMP4: the track of the same name, else the
    /// first audio track for another audio track).
    fn notice_media(&self, resource: &HlsResource, client: &HlsClient) -> Option<String> {
        if let Some(gate) = &self.gate {
            gate.touch();
        }
        let reply = match (&self.fmp4, resource) {
            (None, HlsResource::Playlist | HlsResource::TsMedia) => {
                self.serve_ts_with(&HlsResource::TsMedia, client, false)
            }
            (Some(fmp4), HlsResource::MediaPlaylist(name)) => {
                let has = |n: &str| {
                    fmp4.store
                        .latest()
                        .is_some_and(|s| s.period.track_named(n).is_some())
                };
                let name = if !has(name) && name.starts_with("audio") {
                    "audio0".to_owned()
                } else {
                    name.clone()
                };
                self.serve_fmp4(fmp4, HlsResource::MediaPlaylist(name), client)
            }
            _ => return None,
        };
        match reply {
            HlsReply::Playlist(text) => Some(text),
            _ => None,
        }
    }

    /// This output as the notice stream: one of its segments or fMP4 files.
    fn notice_file(&self, resource: HlsResource) -> HlsReply {
        if let Some(gate) = &self.gate {
            gate.touch();
        }
        match (&self.fmp4, resource) {
            (None, HlsResource::Segment(n)) => match self.store.get(n) {
                Some(segment) => HlsReply::Segment {
                    parts: segment.parts().to_vec(),
                    len: segment.len(),
                },
                None => HlsReply::NotFound,
            },
            (Some(fmp4), HlsResource::Init(track)) => fmp4
                .store
                .init(&track)
                .map_or(HlsReply::NotFound, HlsReply::Mp4),
            (Some(fmp4), HlsResource::Fragment(track, n)) => fmp4
                .store
                .fragment(&track, n)
                .map_or(HlsReply::NotFound, HlsReply::Mp4),
            _ => HlsReply::NotFound,
        }
    }

    /// Ends every session (the output stops).
    fn close_all(&self) {
        self.clients.close_all();
    }
}

const PLAYLIST_TYPE: &str = "application/vnd.apple.mpegurl";

/// The files of an HLS output, for HTTP push (see [`crate::push`]): everything the play
/// router would serve, rendered without a client (so without a `token` suffix) and without
/// opening a session. With `low_latency` the parts are not pushed and the playlist is the plain
/// one (no `EXT-X-PART`, preload hint or blocking reload): a static origin or object store
/// cannot hold a blocking reload, and a part per request would cost several uploads a second.
impl PushSource for HlsEndpoint {
    fn push_fingerprint(&self) -> u64 {
        match &self.fmp4 {
            None => fingerprint(&[
                self.store.latest().map_or(0, |s| s.sequence),
                self.store.len() as u64,
            ]),
            Some(f) => fingerprint(&[
                f.store.latest().map_or(0, |s| s.sequence),
                f.store.len() as u64,
                u64::from(
                    f.unsupported
                        .read()
                        .unwrap_or_else(PoisonError::into_inner)
                        .is_some(),
                ),
            ]),
        }
    }

    fn push_files(&self) -> Vec<PushFile> {
        if self.cancel.is_cancelled() || !self.can_answer() {
            return Vec::new();
        }
        let client = HlsClient::default();
        let mut files = Vec::new();
        let mut keys: Vec<u64> = Vec::new();
        let playlist = |path: &str, text: String| PushFile {
            path: path.to_owned(),
            content_type: PLAYLIST_TYPE,
            parts: vec![Bytes::from(text)],
            playlist: true,
        };
        let mut playlists: Vec<HlsResource> = vec![HlsResource::Playlist];
        match &self.fmp4 {
            None => {
                for s in self.store.segments() {
                    files.push(PushFile {
                        path: format!("{}.ts", s.sequence),
                        content_type: "video/mp2t",
                        parts: s.parts().to_vec(),
                        playlist: false,
                    });
                    if let Some(p) = s.key_period
                        && !keys.contains(&p)
                    {
                        keys.push(p);
                    }
                }
                if !self.subtitle_tracks().is_empty() || !self.variants.is_empty() {
                    playlists.push(HlsResource::TsMedia);
                }
            }
            Some(fmp4) => {
                if fmp4
                    .unsupported
                    .read()
                    .unwrap_or_else(PoisonError::into_inner)
                    .is_some()
                {
                    return Vec::new();
                }
                let mut periods: Vec<u64> = Vec::new();
                let mut names: Vec<String> = Vec::new();
                for s in fmp4.store.segments() {
                    for (t, f) in s.period.tracks.iter().zip(&s.fragments) {
                        files.push(PushFile {
                            path: format!("{}/{}.m4s", t.key, s.sequence),
                            content_type: "video/mp4",
                            parts: vec![f.data.clone()],
                            playlist: false,
                        });
                        if !periods.contains(&s.period.id) {
                            files.push(PushFile {
                                path: format!("{}/init.mp4", t.key),
                                content_type: "video/mp4",
                                parts: vec![t.init.clone()],
                                playlist: false,
                            });
                        }
                        if !names.contains(&t.name) {
                            names.push(t.name.clone());
                        }
                    }
                    periods.push(s.period.id);
                    if let Some(p) = s.key_period
                        && !keys.contains(&p)
                    {
                        keys.push(p);
                    }
                }
                playlists.extend(names.into_iter().map(HlsResource::MediaPlaylist));
            }
        }
        if let Some(cipher) = &self.cipher {
            for period in keys {
                // An external key server publishes its keys itself.
                if cipher.key_uri(period).is_some() {
                    continue;
                }
                let Some(key) = cipher.key(period) else {
                    continue;
                };
                files.push(PushFile {
                    path: format!("{KEY_DIR}/{period}.key"),
                    content_type: "application/octet-stream",
                    parts: vec![Bytes::copy_from_slice(key.as_bytes())],
                    playlist: false,
                });
            }
        }
        // WebVTT renditions: their playlists and segments.
        let subs = self.subtitle_tracks();
        if !subs.is_empty()
            && let Some(store) = &self.subtitles
        {
            for track in &subs {
                playlists.push(HlsResource::MediaPlaylist(track.name.clone()));
                for seq in store.segments().iter().map(|s| s.sequence) {
                    if let Some(HlsReply::WebVtt(text)) =
                        self.serve_subtitles(&HlsResource::WebVtt(track.name.clone(), seq), &client)
                    {
                        files.push(PushFile {
                            path: format!("{}/{seq}.vtt", track.name),
                            content_type: "text/vtt",
                            parts: vec![Bytes::from(text)],
                            playlist: false,
                        });
                    }
                }
            }
        }
        for resource in playlists {
            let name = match &resource {
                HlsResource::Playlist => PLAYLIST_NAME.to_owned(),
                HlsResource::TsMedia => hls_playlist::TS_MEDIA_PLAYLIST.to_owned(),
                HlsResource::MediaPlaylist(n) => hls_playlist::cmaf_playlist_name(n),
                _ => continue,
            };
            let reply = match &self.fmp4 {
                None => self.serve_ts_with(&resource, &client, false),
                Some(fmp4) => self.serve_fmp4(fmp4, resource, &client),
            };
            if let HlsReply::Playlist(text) = reply {
                files.push(playlist(&name, text));
            }
        }
        files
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
    /// Finds the endpoint and resource for a request path such as `/hls/tv1/index.m3u8`
    /// (or `/hls/tv1/video_1764300000/init.mp4` for fMP4).
    pub fn lookup(&self, path: &str) -> Option<(Arc<HlsEndpoint>, HlsResource)> {
        let (head, name) = path.rsplit_once('/')?;
        if let Some(endpoint) = self.endpoint(head)
            && let Some(resource) = HlsResource::parse(name)
        {
            return Some((endpoint, resource));
        }
        if let Some((base, track)) = head.rsplit_once('/')
            && let Some(resource) = HlsResource::parse_nested(track, name)
            && let Some(endpoint) = self.endpoint(base)
        {
            return Some((endpoint, resource));
        }
        // A file of the notice stream of a switched session: `{base}/notice/...`.
        let dir = format!("/{NOTICE_DIR}/");
        if let Some(at) = path.rfind(&dir)
            && let Some(endpoint) = self.endpoint(&path[..at])
        {
            let rest = &path[at + dir.len()..];
            let inner = match rest.split_once('/') {
                None => HlsResource::parse(rest),
                Some((track, name)) if !name.contains('/') => {
                    HlsResource::parse_nested(track, name)
                }
                Some(_) => None,
            };
            if let Some(
                inner
                @ (HlsResource::Segment(_) | HlsResource::Init(_) | HlsResource::Fragment(..)),
            ) = inner
            {
                return Some((endpoint, HlsResource::Notice(Box::new(inner))));
            }
        }
        // A resource of a variant of a ladder: `{base}/v/{stream}/...`.
        let mut from = path.len();
        while let Some(at) = path[..from].rfind("/v/") {
            if let Some(endpoint) = self.endpoint(&path[..at])
                && !endpoint.variants.is_empty()
                && let Some(resource) = HlsResource::parse_variant(&path[at + 3..])
            {
                return Some((endpoint, resource));
            }
            from = at;
        }
        None
    }

    /// The running output of stream `stream` with segments in `container`: a member of a
    /// ladder whose playlist lists it as a variant.
    pub fn member(&self, stream: &str, container: HlsContainer) -> Option<Arc<HlsEndpoint>> {
        let map = self
            .endpoints
            .read()
            .unwrap_or_else(PoisonError::into_inner);
        let mut found: Vec<&Arc<HlsEndpoint>> = map
            .values()
            .filter(|e| {
                e.stream.as_str() == stream && e.container == container && !e.cancel.is_cancelled()
            })
            .collect();
        found.sort_by(|a, b| a.base.cmp(&b.base));
        found.first().map(|e| Arc::clone(e))
    }

    /// The endpoint registered at exactly this base path.
    pub fn endpoint(&self, base: &str) -> Option<Arc<HlsEndpoint>> {
        self.endpoints
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .get(base)
            .cloned()
    }

    /// The running endpoint of output `output` of stream `stream`.
    pub fn find(&self, stream: &str, output: &str) -> Option<Arc<HlsEndpoint>> {
        self.endpoints
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .values()
            .find(|e| {
                e.stream.as_str() == stream
                    && e.output.as_str() == output
                    && !e.cancel.is_cancelled()
            })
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
    container: HlsContainer,
    subtitles: Option<Selection>,
    offer: SubtitleOffer,
    registry: PlayRegistry,
    ad_markers: HlsMarkers,
    split_at_cues: bool,
    on_demand: bool,
    idle_s: u32,
    cipher: Option<Arc<SegmentCipher>>,
    /// Common encryption of an output with `drm` (AD-67).
    drm: Option<Arc<Encryptor>>,
    /// HTTP push of the output, and its counters (shared over restarts).
    push: Option<PushConfig>,
    push_stats: Arc<PushStats>,
    /// The part target of an output with `low_latency`.
    part: Option<Duration>,
    /// The output of a rendition of a transcoder: grid cuts and the ladder's numbering.
    ladder: Option<SegmentSync>,
    /// Stream ids of the variants (`variants`).
    variants: Vec<String>,
}

impl HlsFactory {
    /// Makes the output a member of an ABR ladder (AD-36): it cuts in grid mode and numbers
    /// its segments (and, with fMP4, places them on the timeline) with `sync`, shared by the
    /// outputs of the other renditions of the same transcoder.
    #[must_use]
    pub fn with_ladder(mut self, sync: Option<SegmentSync>) -> Self {
        self.ladder = sync;
        self
    }

    /// Validates the output configuration of stream `stream_id` and builds the factory. An
    /// output with `encryption` loads (or creates) the key secret of `registry` here.
    pub fn new(
        stream_id: &str,
        cfg: &HlsOutput,
        registry: PlayRegistry,
    ) -> Result<Self, OutputBuildError> {
        let base = base_path(cfg.path.as_deref(), DEFAULT_PATH, stream_id, "HLS")?;
        if cfg.segment_s == 0 || cfg.window == 0 {
            return Err(OutputBuildError::Invalid(
                "segment_s and window must be at least 1".into(),
            ));
        }
        if cfg.low_latency.is_some() && cfg.encryption.is_some() {
            return Err(OutputBuildError::Invalid(
                "low_latency cannot be combined with encryption".into(),
            ));
        }
        let cipher = match &cfg.encryption {
            Some(e) => match &e.keyserver {
                Some(ks) => {
                    let source = registry
                        .drm()
                        .aes_key_source(ks, stream_id, &cfg.id, e.rotate_s)
                        .map_err(|m| OutputBuildError::Invalid(format!("HLS key server: {m}")))?;
                    Some(Arc::new(SegmentCipher::external(
                        source, stream_id, &cfg.id, e.rotate_s,
                    )))
                }
                None => {
                    let deriver = registry
                        .hls_keys()
                        .deriver()
                        .map_err(|e| OutputBuildError::Invalid(format!("HLS encryption: {e}")))?;
                    Some(Arc::new(SegmentCipher::new(
                        deriver, stream_id, &cfg.id, e.rotate_s,
                    )))
                }
            },
            None => None,
        };
        let drm = match &cfg.drm {
            Some(d) => {
                if cfg.container != HlsContainer::Fmp4 {
                    return Err(OutputBuildError::Invalid(
                        "drm needs container \"fmp4\"".into(),
                    ));
                }
                if cfg.encryption.is_some() {
                    return Err(OutputBuildError::Invalid(
                        "drm cannot be combined with encryption".into(),
                    ));
                }
                Some(
                    registry
                        .drm()
                        .encryptor(d, stream_id, &cfg.id)
                        .map_err(OutputBuildError::Invalid)?,
                )
            }
            None => None,
        };
        Ok(Self {
            stream: StreamId::new(stream_id),
            drm,
            output: OutputId::new(&cfg.id),
            base,
            segment_s: cfg.segment_s,
            window: cfg.window as usize,
            container: cfg.container,
            subtitles: subtitle_selection(&cfg.subtitles, false),
            offer: SubtitleOffer::new(&cfg.subtitles, false),
            registry,
            ad_markers: hls_style(cfg.ad_markers),
            split_at_cues: cfg.split_at_cues,
            on_demand: cfg.on_demand,
            idle_s: cfg.idle_s,
            cipher,
            push: cfg.push.as_ref().map(PushConfig::from_push).transpose()?,
            push_stats: Arc::default(),
            part: cfg
                .low_latency
                .as_ref()
                .map(|ll| Duration::from_millis(u64::from(ll.part_ms))),
            ladder: None,
            variants: cfg.variants.clone(),
        })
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
                gammity_core::OutputResolveKind::Hls,
                &self.push_stats,
            );
        }
        self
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

/// What runs while the segmenter is active: the cutter (or the CMAF pipeline) and what feeds
/// on its segments. An on-demand output makes a new one at every start.
struct HlsRun {
    cutter: Cutter,
    finished: Vec<Segment>,
    /// With `low_latency`: what the cutter reports (parts and segments), in order.
    cuts: Option<Vec<Cut>>,
    pipeline: Option<CmafPipeline>,
    subs: Option<SubtitlePipeline>,
    ads: Option<AdMarkers>,
    /// TS output of a ladder member: the shared numbering and this output's state in it.
    ladder: Option<(SegmentSync, LadderNumbering)>,
    /// The segment in progress already has its number (its first part was stored).
    numbered: bool,
    /// The segment in progress is a partial one of a ladder member: it is left out.
    skip: bool,
    /// Where the decoder configurations of the TS segments go (ladder playlists).
    ts_info: Arc<RwLock<Option<VariantInfo>>>,
}

impl HlsRun {
    fn start(
        f: &HlsFactory,
        fmp4: Option<&Fmp4>,
        sub_store: Option<&Arc<SubtitleStore>>,
        ad_timeline: Option<&SharedTimeline>,
        resume: CmafResume,
        ts_info: Arc<RwLock<Option<VariantInfo>>>,
    ) -> Self {
        let mut subs = subtitle_pipeline(f.subtitles.as_ref(), sub_store, &f.stream);
        let mut ads = ad_timeline.map(|t| AdMarkers::resume(t.clone(), f.split_at_cues));
        let pipeline = fmp4.map(|m| {
            CmafPipeline::resume(
                f.segment_s,
                f.part,
                Arc::clone(&m.store),
                Arc::clone(&m.unsupported),
                resume,
            )
            .with_encryption(f.drm.clone())
            .with_subtitles(subs.take())
            .with_ad_markers(ads.take())
            .with_ladder(f.ladder.clone())
        });
        let mut cutter_cfg = CutterConfig::new(Duration::from_secs(u64::from(f.segment_s)));
        if let Some(part) = f.part.filter(|_| pipeline.is_none()) {
            cutter_cfg = cutter_cfg.with_part(part);
        }
        if f.ladder.is_some() {
            cutter_cfg = cutter_cfg.with_grid();
        }
        Self {
            cuts: cutter_cfg.part.map(|_| Vec::new()),
            cutter: Cutter::new(cutter_cfg),
            finished: Vec::new(),
            ladder: f
                .ladder
                .clone()
                .filter(|_| pipeline.is_none())
                .map(|s| (s, LadderNumbering::default())),
            pipeline,
            subs,
            ads,
            numbered: false,
            skip: false,
            ts_info,
        }
    }

    /// Numbers the TS segment that starts now (ladder members): its number comes from the
    /// shared numbering, and the store moves on to it.
    fn number(
        ladder: &mut Option<(SegmentSync, LadderNumbering)>,
        numbered: &mut bool,
        skip: &mut bool,
        store: &SegmentStore,
        start_pts: Option<u64>,
        discontinuity: bool,
        duration_90k: u64,
    ) {
        if std::mem::replace(numbered, true) {
            return;
        }
        if let Some((sync, numbering)) = ladder.as_mut() {
            let next = store.next_sequence();
            let now = std::time::SystemTime::now();
            let started = now
                .checked_sub(Duration::from_micros(duration_90k * 1_000_000 / PTS_HZ))
                .unwrap_or(now);
            let fresh = store.is_empty();
            let a = numbering.number(sync, start_pts, discontinuity, next, fresh, started);
            *skip = a.skip;
            if a.gap {
                store.mark_discontinuity();
            }
            if a.skip {
                return;
            }
            store.align(a.sequence);
            if let Some(time) = a.program_time {
                store.set_program_time(time);
            }
        }
    }

    /// Notes the decoder configurations of a clear TS segment: for the first one and after
    /// every discontinuity (the codecs can change only there).
    fn note_info(&self, segment: &Segment) {
        let known = self
            .ts_info
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .is_some();
        if (!known || segment.discontinuity)
            && let Some(info) = VariantInfo::from_ts(segment)
        {
            *self.ts_info.write().unwrap_or_else(PoisonError::into_inner) = Some(info);
        }
    }

    /// Feeds a chunk of the stream to the cutter.
    fn push(&mut self, data: &Bytes, recv: Instant) {
        match self.cuts.as_mut() {
            Some(cuts) => self.cutter.push_cuts(data, recv, cuts),
            None => self.cutter.push(data, recv, &mut self.finished),
        }
    }

    /// Lost chunks: the cutter closes the segment in progress.
    fn discontinuity(&mut self) {
        if let Some((_, numbering)) = self.ladder.as_mut() {
            numbering.lagged();
        }
        match self.cuts.as_mut() {
            Some(cuts) => self.cutter.discontinuity_cuts(cuts),
            None => self.cutter.discontinuity(&mut self.finished),
        }
    }

    /// Moves finished segments (and parts) into the stores.
    fn drain(&mut self, store: &SegmentStore, status: &tokio::sync::watch::Sender<OutputStatus>) {
        match self.pipeline.as_mut() {
            Some(p) => p.drain(status),
            None => {
                // In the order the cutter reported them: a segment right after its last part.
                let mut cuts = self.cuts.take();
                if let Some(cuts) = cuts.as_mut() {
                    for cut in cuts.drain(..) {
                        match cut {
                            Cut::Part(part) => {
                                Self::number(
                                    &mut self.ladder,
                                    &mut self.numbered,
                                    &mut self.skip,
                                    store,
                                    part.segment_start_pts,
                                    part.discontinuity,
                                    part.duration_90k,
                                );
                                if !self.skip {
                                    store.push_part(part);
                                }
                            }
                            Cut::Segment(segment) => self.finish_segment(store, segment),
                        }
                    }
                }
                self.cuts = cuts;
                for segment in std::mem::take(&mut self.finished) {
                    self.finish_segment(store, segment);
                }
            }
        }
    }

    /// A finished TS segment: numbered (ladder), noted (codecs) and stored.
    fn finish_segment(&mut self, store: &SegmentStore, segment: Segment) {
        Self::number(
            &mut self.ladder,
            &mut self.numbered,
            &mut self.skip,
            store,
            segment.start_pts,
            segment.discontinuity,
            segment.duration_90k,
        );
        self.numbered = false;
        if std::mem::take(&mut self.skip) {
            return;
        }
        self.note_info(&segment);
        Self::store_segment(store, self.subs.as_mut(), self.ads.as_ref(), segment);
    }

    fn store_segment(
        store: &SegmentStore,
        subs: Option<&mut SubtitlePipeline>,
        ads: Option<&AdMarkers>,
        segment: Segment,
    ) {
        match (subs, ads) {
            (None, None) => {
                store.push(segment);
            }
            (subs, ads) => {
                let window = ts_window(&segment);
                let sequence = store.push(segment.clone());
                if let Some(a) = ads {
                    a.on_segment(sequence, &segment);
                }
                if let Some(p) = subs {
                    p.push(&segment, sequence, window);
                }
            }
        }
    }
}

/// Follows the key failures of an external key server: a dropped segment (no key) makes
/// the output `failed` (or `starting` before the first key), the next stored one `running`
/// again (fail closed, task 16.4).
fn key_status(
    store: &SegmentStore,
    fmp4: Option<&Fmp4>,
    status: &watch::Sender<OutputStatus>,
    last: &mut Option<gammity_segment::cmaf::encrypt::KeyMissing>,
) {
    if store.cipher().is_none() && fmp4.is_none_or(|m| m.store.cipher().is_none()) {
        return;
    }
    let now = store
        .key_problem()
        .or_else(|| fmp4.and_then(|m| m.store.key_problem()));
    if now == *last {
        return;
    }
    match &now {
        Some(m) if m.pending => {
            status.send_replace(OutputStatus::Starting);
        }
        Some(m) => {
            tracing::error!(reason = %m.reason, "HLS output stops publishing: no key from the key server (fail closed)");
            status.send_replace(OutputStatus::Failed {
                reason: m.reason.clone(),
            });
        }
        None => {
            status.send_replace(OutputStatus::Running);
        }
    }
    *last = now;
}

/// Waits for a request while the on-demand segmenter is idle; never resolves otherwise.
async fn requested(watcher: &mut Option<crate::segmented::DemandWatcher>, idle: bool) {
    match watcher {
        Some(w) if idle => w.requested().await,
        _ => std::future::pending().await,
    }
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
            gate: send_gate,
            ..
        } = ctx;
        let store_cfg = StoreConfig::new(f.window, first_sequence());
        let store = Arc::new(match &f.cipher {
            Some(c) if f.container == HlsContainer::Ts => {
                SegmentStore::encrypted(store_cfg, Arc::clone(c))
            }
            _ => SegmentStore::new(store_cfg),
        });
        let fmp4 = (f.container == HlsContainer::Fmp4).then(|| {
            let cfg = CmafStoreConfig::new(f.window);
            Fmp4 {
                store: Arc::new(match &f.cipher {
                    Some(c) => CmafStore::encrypted(cfg, Arc::clone(c)),
                    None => CmafStore::new(cfg),
                }),
                unsupported: Arc::new(RwLock::new(None)),
            }
        });
        let fmp4_store = fmp4.as_ref().map(|m| Arc::clone(&m.store));
        let sub_store = subtitle_store(f.subtitles.as_ref(), f.window);
        let ad_timeline = (f.ad_markers != HlsMarkers::None || f.split_at_cues)
            .then(|| AdMarkers::new(f.window, f.split_at_cues).timeline());
        let shared = ad_timeline
            .clone()
            .filter(|_| f.ad_markers != HlsMarkers::None)
            .map(|t| (f.ad_markers, t));
        let gate = f
            .on_demand
            .then(|| DemandGate::new(f.idle_s, f.segment_s, cancel.clone()));
        let mut watcher = gate.as_ref().map(DemandGate::watcher);
        let endpoint = Arc::new(HlsEndpoint {
            base: f.base.clone(),
            stream: f.stream.clone(),
            output: f.output.clone(),
            store: Arc::clone(&store),
            fmp4,
            subtitles: sub_store.clone(),
            offer: f.offer,
            segment_s: f.segment_s,
            cancel: cancel.clone(),
            ads: shared,
            gate: gate.clone(),
            cipher: f.cipher.clone(),
            drm: f.drm.clone(),
            drm_registry: f.registry.drm().clone(),
            part_target_90k: f
                .part
                .map(|p| u64::try_from(p.as_micros()).unwrap_or(u64::MAX) * PTS_HZ / 1_000_000),
            registry: f.registry.hls().clone(),
            variants: f.variants.clone(),
            container: f.container,
            ts_info: Arc::default(),
            clients: {
                let clients = ClientSessions::new(
                    f.stream.clone(),
                    f.output.clone(),
                    SessionProtocol::Hls,
                    f.segment_s,
                    cancel.clone(),
                    Arc::clone(&stats),
                    f.registry.sessions().clone(),
                );
                // A ladder or a low-latency output ends its sessions as `kill_oldest` (see
                // `crate::notice_splice`).
                if f.variants.is_empty() && f.part.is_none() {
                    clients.with_notice(notice_planner(
                        f.registry.hls().clone(),
                        f.container,
                        Arc::clone(&store),
                        fmp4_store,
                    ))
                } else {
                    clients
                }
            },
        });
        let _registration = f
            .registry
            .hls()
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
            HlsRun::start(
                f,
                endpoint.fmp4.as_ref(),
                sub_store.as_ref(),
                ad_timeline.as_ref(),
                resume,
                Arc::clone(&endpoint.ts_info),
            )
        };
        let mut resume = CmafResume::default();
        // `None` while an on-demand output is idle.
        let mut run = if f.on_demand {
            status.send_replace(OutputStatus::Idle);
            None
        } else {
            status.send_replace(OutputStatus::Running);
            Some(start(resume))
        };
        let mut sweep = tokio::time::interval(SWEEP_INTERVAL);
        sweep.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        // The last key failure of an external key server (`encryption.keyserver`).
        let mut key_problem = None;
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
                    if run.is_some()
                        && let Some(w) = watcher.as_mut()
                        && w.idle_expired()
                    {
                        // Nobody asked for `idle_s`: stop, and free everything held.
                        if let Some(p) = run.take().and_then(|r| r.pipeline) {
                            resume = p.resume_state();
                        }
                        store.clear();
                        if let Some(m) = &endpoint.fmp4 {
                            m.store.clear();
                            *m.unsupported.write().unwrap_or_else(PoisonError::into_inner) = None;
                        }
                        if let Some(s) = &sub_store {
                            s.clear();
                        }
                        w.gate().set_ready(false);
                        status.send_replace(OutputStatus::Idle);
                        tracing::debug!(stream = %f.stream, output = %f.output, "on-demand HLS output idle: segments freed");
                    }
                }
                () = requested(&mut watcher, run.is_none()) => {
                    run = Some(start(resume));
                    status.send_replace(OutputStatus::Running);
                    tracing::debug!(stream = %f.stream, output = %f.output, "on-demand HLS output started");
                }
                received = bus.recv() => match (received, run.as_mut()) {
                    (Err(RecvError::Closed), _) => break,
                    // Idle: nothing is kept; the chunks are only taken off the bus.
                    (_, None) => {}
                    (Ok(chunk), Some(r)) => {
                        // A packet capture records the TS the output segments (it never
                        // reads through `OutputCtx::next`).
                        if stats.tap.is_active() {
                            stats.tap.ts(chunk.data());
                        }
                        match r.pipeline.as_mut() {
                            Some(p) => p.push(chunk.data(), chunk.recv()),
                            None => {
                                if let Some(a) = r.ads.as_mut() {
                                    a.push(chunk.data(), &mut r.cutter);
                                }
                                r.push(chunk.data(), chunk.recv());
                            }
                        }
                    }
                    (Err(RecvError::Lagged(n)), Some(r)) => {
                        stats.lag_events.inc();
                        stats.dropped_chunks.add(n);
                        match r.pipeline.as_mut() {
                            Some(p) => p.lagged(),
                            None => r.discontinuity(),
                        }
                    }
                },
            }
            if let Some(r) = run.as_mut() {
                r.drain(&store, &status);
                key_status(&store, endpoint.fmp4.as_ref(), &status, &mut key_problem);
                if let Some(w) = &watcher
                    && !w.gate().is_ready()
                    && endpoint.can_answer()
                {
                    w.gate().set_ready(true);
                }
            }
        }
        endpoint.close_all();
        Ok(())
    }
}

/// How an HLS output splices the notice stream into a switched session: at its newest
/// segment, continuing with the notice stream's HLS output of the same container from that
/// output's second newest segment (so the player has one segment in hand). `None` (the
/// session ends) when the notice stream has no such output, it cannot be spliced in
/// ([`HlsEndpoint::can_be_notice`]) or has no segments, or (fMP4) it lacks a video or audio
/// track that the old output has.
fn notice_planner(
    registry: HlsRegistry,
    container: HlsContainer,
    store: Arc<SegmentStore>,
    cmaf: Option<Arc<CmafStore>>,
) -> NoticePlanner {
    Arc::new(move |target: &NoticeTarget| {
        let Some(notice) = registry
            .member(target.stream.as_str(), container)
            .filter(|n| n.can_be_notice())
        else {
            tracing::info!(notice = %target.stream, ?container, "the notice stream has no HLS output to splice in");
            return None;
        };
        if let Some(gate) = &notice.gate {
            gate.touch();
        }
        let at = match (&cmaf, &notice.fmp4) {
            (None, None) => {
                let old = store.playlist_segments();
                let new = notice.store.playlist_segments();
                let last = old.last()?;
                let first = new.iter().rev().nth(1).or(new.last())?;
                SpliceAt {
                    last_old: last.sequence,
                    old_disc: last.discontinuities,
                    first_notice: first.sequence,
                    notice_disc: first.discontinuities,
                }
            }
            (Some(cmaf), Some(fmp4)) => {
                let old = cmaf.playlist_segments();
                let new = fmp4.store.playlist_segments();
                let last = old.last()?;
                let first = new.iter().rev().nth(1).or(new.last())?;
                let has =
                    |p: &gammity_segment::cmaf::Period, name: &str| p.track_named(name).is_some();
                let audio = last
                    .period
                    .tracks
                    .iter()
                    .any(|t| t.name.starts_with("audio"));
                if (has(&last.period, "video") && !has(&first.period, "video"))
                    || (audio && !has(&first.period, "audio0"))
                {
                    tracing::info!(notice = %target.stream, "the notice stream lacks a track of the stream it replaces");
                    return None;
                }
                SpliceAt {
                    last_old: last.sequence,
                    old_disc: last.period.ordinal,
                    first_notice: first.sequence,
                    notice_disc: first.period.ordinal,
                }
            }
            _ => return None,
        };
        Some(NoticePlan::Hls(HlsSplice { notice, at }))
    })
}

#[cfg(test)]
#[path = "hls_tests.rs"]
mod tests;
