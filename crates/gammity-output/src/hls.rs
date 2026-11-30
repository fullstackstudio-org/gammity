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

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{Arc, Mutex, PoisonError, RwLock};
use std::time::{Duration, Instant};

use async_trait::async_trait;
use bytes::Bytes;
use gammity_config::model::{HlsContainer, HlsOutput};
use gammity_core::{
    Output, OutputCtx, OutputError, OutputFactory, OutputId, OutputStatus, RecvError,
    SessionProtocol, StreamId,
};
use gammity_segment::subtitles::{Selection, SubtitlePipeline, SubtitleStore, webvtt};
use gammity_segment::{
    CmafStore, CmafStoreConfig, Cutter, CutterConfig, HlsKey, KeyDeriver, Segment, SegmentCipher,
    SegmentStore, StoreConfig, hls_playlist,
};
use tokio_util::sync::CancellationToken;

use crate::ad_markers::{AdMarkers, SharedTimeline, hls_style};
use crate::push::{
    PushConfig, PushFile, PushSource, PushStats, Pusher, SYNC_INTERVAL, fingerprint,
};
use crate::segmented::{
    ClientSessions, CmafPipeline, CmafResume, DemandGate, KnownClient, SegmentAdmission,
    SegmentClient, SubtitleOffer, base_path, first_sequence, parse_sequence, ready_segments,
    srt_download, subtitle_pipeline, subtitle_selection, subtitle_store, ts_window,
    valid_subtitle_name, valid_track_key,
};
use crate::{OutputBuildError, PlayRegistry};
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
    /// `{track}/{sequence}.m4s` (fMP4).
    Fragment(String, u64),
    /// `key/{period}.key`: the AES-128 key of a period (outputs with `encryption`).
    Key(u64),
}

impl HlsResource {
    /// Whether this is a playlist (a request that may wait for the first segments of an
    /// on-demand output).
    #[must_use]
    pub fn is_playlist(&self) -> bool {
        matches!(
            self,
            Self::Playlist | Self::TsMedia | Self::MediaPlaylist(_)
        )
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
        parse_sequence(name, ".ts").map(Self::Segment)
    }

    /// Parses the last two path elements of an fMP4 file (`{track}/init.mp4`,
    /// `{track}/{sequence}.m4s`).
    #[must_use]
    pub fn parse_nested(track: &str, name: &str) -> Option<Self> {
        if track == KEY_DIR {
            return parse_sequence(name, ".key").map(Self::Key);
        }
        if !valid_track_key(track) {
            return None;
        }
        if name == "init.mp4" {
            return Some(Self::Init(track.to_owned()));
        }
        if let Some(n) = parse_sequence(name, ".vtt") {
            return Some(Self::WebVtt(track.to_owned(), n));
        }
        parse_sequence(name, ".m4s").map(|n| Self::Fragment(track.to_owned(), n))
    }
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

    /// The cipher of an output with `encryption`.
    pub fn cipher(&self) -> Option<&Arc<SegmentCipher>> {
        self.cipher.as_ref()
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

    /// Answers one request. `head` requests get the same answer but count no bytes.
    pub fn serve(&self, resource: HlsResource, client: HlsClient, head: bool) -> HlsReply {
        if self.cancel.is_cancelled() {
            return HlsReply::NotFound;
        }
        if let Some(gate) = &self.gate {
            gate.touch();
        }
        if let HlsResource::Key(period) = resource {
            return self.serve_key(period, &client, head);
        }
        let reply = match &self.fmp4 {
            None => self.serve_ts(&resource, &client),
            Some(fmp4) => self.serve_fmp4(fmp4, resource, &client),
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
        let Some(session) = self.clients.touch(client) else {
            return HlsReply::SessionClosed;
        };
        if !head {
            match &reply {
                HlsReply::Segment { len, .. } => self.clients.sent(&session, *len),
                HlsReply::Mp4(data) => self.clients.sent(&session, data.len()),
                HlsReply::WebVtt(text) | HlsReply::Srt(text) => {
                    self.clients.sent(&session, text.len());
                }
                _ => {}
            }
        }
        reply
    }

    /// The key of `period`, if a kept segment uses it. Counts towards the client's session
    /// (16 bytes) without opening one.
    fn serve_key(&self, period: u64, client: &HlsClient, head: bool) -> HlsReply {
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
        let key = cipher.key(period);
        match self.clients.touch_existing(client) {
            KnownClient::Closed => return HlsReply::SessionClosed,
            KnownClient::Live(session) if !head => {
                self.clients.sent(&session, key.as_bytes().len());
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
        if let Some(reply) = self.serve_subtitles(resource, client) {
            return reply;
        }
        match *resource {
            HlsResource::Playlist | HlsResource::TsMedia => {
                let segments = self.store.playlist_segments();
                let subs = self.subtitle_tracks();
                if segments.len() < MIN_SEGMENTS {
                    self.not_ready()
                } else if *resource == HlsResource::Playlist && !subs.is_empty() {
                    HlsReply::Playlist(hls_playlist::render_ts_master(
                        &segments,
                        &subs,
                        &client.uri_suffix(),
                    ))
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
            HlsResource::Fragment(track, sequence) => fmp4
                .store
                .fragment(&track, sequence)
                .map_or(HlsReply::NotFound, HlsReply::Mp4),
            HlsResource::Segment(_)
            | HlsResource::TsMedia
            | HlsResource::WebVtt(..)
            | HlsResource::Srt(_)
            | HlsResource::Key(_) => HlsReply::NotFound,
        }
    }

    /// Ends the sessions of clients that made no request for three segment durations, and
    /// forgets refused clients after [`CLOSED_LINGER`].
    pub fn expire_sessions(&self, now: Instant) {
        self.clients.expire(now);
    }

    /// Ends every session (the output stops).
    fn close_all(&self) {
        self.clients.close_all();
    }
}

const PLAYLIST_TYPE: &str = "application/vnd.apple.mpegurl";

/// The files of an HLS output, for HTTP push (see [`crate::push`]): everything the play
/// router would serve, rendered without a client (so without a `token` suffix) and without
/// opening a session.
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
                if !self.subtitle_tracks().is_empty() {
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
                files.push(PushFile {
                    path: format!("{KEY_DIR}/{period}.key"),
                    content_type: "application/octet-stream",
                    parts: vec![Bytes::copy_from_slice(cipher.key(period).as_bytes())],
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
                None => self.serve_ts(&resource, &client),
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
        let (base, track) = head.rsplit_once('/')?;
        let resource = HlsResource::parse_nested(track, name)?;
        Some((self.endpoint(base)?, resource))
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
    container: HlsContainer,
    subtitles: Option<Selection>,
    offer: SubtitleOffer,
    registry: PlayRegistry,
    ad_markers: HlsMarkers,
    split_at_cues: bool,
    on_demand: bool,
    idle_s: u32,
    cipher: Option<Arc<SegmentCipher>>,
    /// HTTP push of the output, and its counters (shared over restarts).
    push: Option<PushConfig>,
    push_stats: Arc<PushStats>,
}

impl HlsFactory {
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
        let cipher = match &cfg.encryption {
            Some(e) => {
                let deriver = registry
                    .hls_keys()
                    .deriver()
                    .map_err(|e| OutputBuildError::Invalid(format!("HLS encryption: {e}")))?;
                Some(Arc::new(SegmentCipher::new(
                    deriver, stream_id, &cfg.id, e.rotate_s,
                )))
            }
            None => None,
        };
        Ok(Self {
            stream: StreamId::new(stream_id),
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

/// What runs while the segmenter is active: the cutter (or the CMAF pipeline) and what feeds
/// on its segments. An on-demand output makes a new one at every start.
struct HlsRun {
    cutter: Cutter,
    finished: Vec<Segment>,
    pipeline: Option<CmafPipeline>,
    subs: Option<SubtitlePipeline>,
    ads: Option<AdMarkers>,
}

impl HlsRun {
    fn start(
        f: &HlsFactory,
        fmp4: Option<&Fmp4>,
        sub_store: Option<&Arc<SubtitleStore>>,
        ad_timeline: Option<&SharedTimeline>,
        resume: CmafResume,
    ) -> Self {
        let mut subs = subtitle_pipeline(f.subtitles.as_ref(), sub_store, &f.stream);
        let mut ads = ad_timeline.map(|t| AdMarkers::resume(t.clone(), f.split_at_cues));
        let pipeline = fmp4.map(|m| {
            CmafPipeline::resume(
                f.segment_s,
                Arc::clone(&m.store),
                Arc::clone(&m.unsupported),
                resume,
            )
            .with_subtitles(subs.take())
            .with_ad_markers(ads.take())
        });
        Self {
            cutter: Cutter::new(CutterConfig::new(Duration::from_secs(u64::from(
                f.segment_s,
            )))),
            finished: Vec::new(),
            pipeline,
            subs,
            ads,
        }
    }

    /// Moves finished segments into the stores.
    fn drain(&mut self, store: &SegmentStore, status: &tokio::sync::watch::Sender<OutputStatus>) {
        match self.pipeline.as_mut() {
            Some(p) => p.drain(status),
            None => {
                for segment in self.finished.drain(..) {
                    match (self.subs.as_mut(), self.ads.as_ref()) {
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
        }
    }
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
            clients: ClientSessions::new(
                f.stream.clone(),
                f.output.clone(),
                SessionProtocol::Hls,
                f.segment_s,
                cancel.clone(),
                Arc::clone(&stats),
                f.registry.sessions().clone(),
            ),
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
        loop {
            tokio::select! {
                biased;
                () = cancel.cancelled() => break,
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
                    (Ok(chunk), Some(r)) => match r.pipeline.as_mut() {
                        Some(p) => p.push(chunk.data(), chunk.recv()),
                        None => {
                            if let Some(a) = r.ads.as_mut() {
                                a.push(chunk.data(), &mut r.cutter);
                            }
                            r.cutter.push(chunk.data(), chunk.recv(), &mut r.finished);
                        }
                    },
                    (Err(RecvError::Lagged(n)), Some(r)) => {
                        stats.lag_events.inc();
                        stats.dropped_chunks.add(n);
                        match r.pipeline.as_mut() {
                            Some(p) => p.lagged(),
                            None => r.cutter.discontinuity(&mut r.finished),
                        }
                    }
                },
            }
            if let Some(r) = run.as_mut() {
                r.drain(&store, &status);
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

#[cfg(test)]
#[path = "hls_tests.rs"]
mod tests;
