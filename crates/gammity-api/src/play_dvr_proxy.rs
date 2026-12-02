//! The proxy branch of the archive routes (AD-72 point 7 "DVR", task 15L.8): a stream with
//! `dvr.sync.mode: "proxy"` answers what its own archive lacks from a link upstream.
//!
//! By the time a request gets here it went through everything a local file goes through: the
//! strict parser, the method, the access gate of the local policy (or, in peer mode, the
//! peer's grant) and the per-client request limit. Then, in this order:
//!
//! 1. [`wants_remote`] decides: a request whose time the local archive covers stays local (a
//!    stream that records and relays only fills what it lacks); one it does not cover goes
//!    to the upstream when an upstream's ranges overlap it; anything else stays local (and
//!    gets the local `404`). Without a local archive everything goes upstream.
//! 2. A stream whose local config demands encryption is never answered from the upstream:
//!    the upstream's segments are clear (validation refuses the combination already).
//! 3. The local limits (`max_clip_h`, `max_event_h`) and, for a clip export, a local export
//!    place (`settings.dvr.max_exports`; per peer in peer mode).
//! 4. The request to the upstream: the file name re-rendered from the parsed values
//!    ([`render`]), `Range` and `If-None-Match` when the client sent plain ones, the hop count
//!    one up. Upstream failures answer `502 upstream_unavailable`; its `404` and `416` pass.
//! 5. For an answer with content: the local session is opened or continued as for a local
//!    file (an HLS client session for playlists, segments and thumbnails; an HTTP-TS session
//!    for the TS forms, supervised by the access gate), the passable headers are copied
//!    (a clip's `Content-Disposition` is rendered again with the local stream id), playlists
//!    and thumbnail tracks get the client's query string on their URIs, a redirect to another
//!    keyframe is rendered again below the client's own path.
//!
//! **Memory.** The body is moved by a task that reserves a place in a one-slot channel before
//! it reads the next piece (at most 64 KiB) from the upstream: a client that stops reading
//! holds one piece here, the upstream connection backs up, and after [`STALL`] the request
//! ends as a slow consumer, freeing its request slot, its export place and the upstream
//! connection.

use std::io;
use std::pin::Pin;
use std::sync::Arc;
use std::task::{Context, Poll};
use std::time::Duration;

use axum::body::{Body, Bytes};
use axum::http::{HeaderMap, HeaderName, HeaderValue, StatusCode, Uri, header};
use axum::response::Response;
use gammity_config::model::StreamDvr;
use gammity_core::access::supervise;
use gammity_core::session::{REASON_CLIENT_CLOSED, REASON_SLOW_CONSUMER, REASON_STREAM_STOPPED};
use gammity_core::stats::OutputStats;
use gammity_core::{NewSession, OutputId, Session, SessionGuard, SessionProtocol, StreamId};
use gammity_dvr::ArchiveReader;
use gammity_output::{ClientSessions, SegmentClient};
use tokio::sync::{OwnedSemaphorePermit, mpsc};
use tokio_util::sync::CancellationToken;

use super::thumbs::ThumbFile;
use super::ts::ExportSlot;
use super::{DvrFile, DvrPlay, Mode, PlayState, now_ms, parse_file, plain};
use crate::auth::play_policy::DVR_OUTPUT;
use crate::link::client::DvrAsk;
use crate::link::dvr_proxy::{DvrProxy, Pieces, Relayed, Rewriter, TextKind};
use gammity_segment::cmaf::archive::track_name;

/// A client that takes no piece for this long ends as a slow consumer.
pub const STALL: Duration = Duration::from_secs(10);
/// Largest relayed segment read whole to filter it by track (a segment is a few seconds).
const MAX_FILTERED_SEGMENT: usize = 64 * 1024 * 1024;
/// Close reason when the upstream failed during a relayed body.
const REASON_UPSTREAM_ERROR: &str = "upstream_error";

/// The file name of `file` again, rendered from its parsed values: the only part of a
/// request that reaches an upstream. `None` for a key (never relayed).
#[must_use]
pub(crate) fn render(file: DvrFile) -> Option<String> {
    Some(match file {
        DvrFile::Vod { from_s, duration_s } => format!("index-{from_s}-{duration_s}.m3u8"),
        DvrFile::Event { from_s } => format!("index-{from_s}-now.m3u8"),
        DvrFile::Sliding { delay_s } => format!("timeshift_rel-{delay_s}.m3u8"),
        DvrFile::Segment { start_ms } => format!("{start_ms}.ts"),
        // Resolved here from the guide; the redirect target is what gets relayed.
        DvrFile::Key { .. } | DvrFile::Programme { .. } => return None,
        DvrFile::TsAbs { from_s } => format!("timeshift_abs-{from_s}.ts"),
        DvrFile::TsRel { delay_s } => format!("timeshift_rel-{delay_s}.ts"),
        DvrFile::Export { from_s, duration_s } => format!("archive-{from_s}-{duration_s}.ts"),
        DvrFile::Status | DvrFile::StatusFlussonic => "recording_status.json".to_owned(),
        DvrFile::Thumb(ThumbFile::Jpg { at_s }) => format!("{at_s}-preview.jpg"),
        DvrFile::Thumb(ThumbFile::Mp4 { at_s: Some(at_s) }) => format!("{at_s}-preview.mp4"),
        DvrFile::Thumb(ThumbFile::Mp4 { at_s: None }) => "preview.mp4".to_owned(),
        DvrFile::Thumb(ThumbFile::Vtt { from_s, duration_s }) => {
            format!("thumbnails-{from_s}-{duration_s}.vtt")
        }
        DvrFile::Dash(w) => format!("{}.mpd", w.stem()),
        DvrFile::Fmp4Master(w) => format!("{}.fmp4.m3u8", w.stem()),
        DvrFile::Fmp4Media { track, window } => {
            format!("{}/{}.fmp4.m3u8", track_dir(track, true), window.stem())
        }
        DvrFile::Init {
            track,
            hls,
            from_ms,
        } => format!("{}/init-{from_ms}.mp4", track_dir(track, hls)),
        DvrFile::Fragment {
            track,
            hls,
            start_ms,
        } => format!("{}/{start_ms}.m4s", track_dir(track, hls)),
        DvrFile::Mp4 {
            from_s,
            duration_s,
            faststart: false,
        } => format!("archive-{from_s}-{duration_s}.mp4"),
        DvrFile::Mp4 {
            from_s,
            duration_s,
            faststart: true,
        } => format!("archive-{from_s}-{duration_s}.faststart.mp4"),
    })
}

/// The directory of a track: `video` for DASH, `video.hls` for HLS-fMP4.
pub(crate) fn track_dir(track: u8, hls: bool) -> String {
    if hls {
        format!("{}.hls", track_name(track))
    } else {
        track_name(track)
    }
}

/// The time `file` is about, in Unix milliseconds (`now_ms` for the live forms).
#[must_use]
pub(crate) fn window(file: DvrFile, now_ms: i64) -> Option<(i64, i64)> {
    let point = |t: i64| Some((t, t.saturating_add(1)));
    if let Some(w) = file.window().filter(|_| file.is_fmp4()) {
        return window(w.ts_file(), now_ms);
    }
    match file {
        DvrFile::Vod { from_s, duration_s }
        | DvrFile::Export { from_s, duration_s }
        | DvrFile::Mp4 {
            from_s, duration_s, ..
        }
        | DvrFile::Thumb(ThumbFile::Vtt { from_s, duration_s }) => {
            Some((from_s * 1000, (from_s + duration_s) * 1000))
        }
        DvrFile::Event { from_s } | DvrFile::TsAbs { from_s } => {
            Some((from_s * 1000, now_ms.max(from_s * 1000 + 1)))
        }
        DvrFile::Sliding { delay_s } | DvrFile::TsRel { delay_s } => point(now_ms - delay_s * 1000),
        DvrFile::Segment { start_ms }
        | DvrFile::Init {
            from_ms: start_ms, ..
        }
        | DvrFile::Fragment { start_ms, .. } => point(start_ms),
        DvrFile::Thumb(ThumbFile::Jpg { at_s } | ThumbFile::Mp4 { at_s: Some(at_s) }) => {
            point(at_s * 1000)
        }
        DvrFile::Thumb(ThumbFile::Mp4 { at_s: None }) => point(now_ms),
        DvrFile::Status
        | DvrFile::StatusFlussonic
        | DvrFile::Key { .. }
        | DvrFile::Programme { .. }
        | DvrFile::Dash(_)
        | DvrFile::Fmp4Master(_)
        | DvrFile::Fmp4Media { .. } => None,
    }
}

/// The segment a file names by its start, if it names one (a segment name is a start time of
/// one archive: the upstream's differ from ours).
fn named_segment(file: DvrFile) -> Option<i64> {
    match file {
        DvrFile::Segment { start_ms }
        | DvrFile::Init {
            from_ms: start_ms, ..
        }
        | DvrFile::Fragment { start_ms, .. } => Some(start_ms),
        _ => None,
    }
}

/// `ranges` with the end of the last one moved `slack_ms` on when it lies within `slack_ms`
/// of `now_ms`: the archive is still growing there (the segment being written is not indexed
/// yet, an upstream's ranges move only every few seconds). No other range is stretched.
fn live_edge(ranges: &[(i64, i64)], slack_ms: i64, now_ms: i64) -> Vec<(i64, i64)> {
    let mut out = ranges.to_vec();
    if let Some(last) = out.last_mut()
        && now_ms.saturating_sub(last.1) <= slack_ms
    {
        last.1 = last.1.saturating_add(slack_ms);
    }
    out
}

/// Whether `ranges` hold `[a, b)` in one piece.
fn covers(ranges: &[(i64, i64)], (a, b): (i64, i64)) -> bool {
    ranges.iter().any(|r| r.0 <= a && b <= r.1)
}

/// How long a remote range lags behind the upstream's recording: its descriptor moves the
/// ranges at most every 10 s, in whole seconds.
const REMOTE_LAG_MS: i64 = 11_000;

/// Whether `file` is answered from the upstream: the local archive (`reader`) does not cover
/// its time and the upstreams' `remote` ranges overlap it; everything when there is no local
/// archive.
///
/// # Errors
///
/// Reading the local index failed.
pub(super) async fn wants_remote(
    file: DvrFile,
    reader: Option<&ArchiveReader>,
    remote: &[(i64, i64)],
    dvr: &StreamDvr,
) -> io::Result<bool> {
    let Some(reader) = reader else {
        return Ok(true);
    };
    if let Some(start_ms) = named_segment(file) {
        // A segment name is a start time of one archive: the upstream's differ from ours.
        return Ok(reader.segment_at_async(start_ms).await?.is_none());
    }
    let Some(w) = window(file, now_ms()) else {
        return Ok(false);
    };
    let local: Vec<(i64, i64)> = reader
        .ranges_async()
        .await?
        .iter()
        .map(|r| (r.start_ms, r.end_ms))
        .collect();
    let now = now_ms();
    let slack_ms = (i64::from(dvr.segment_s) + 2) * 2000;
    let local = live_edge(&local, slack_ms, now);
    let remote = live_edge(remote, slack_ms + REMOTE_LAG_MS, now);
    Ok(!covers(&local, w) && remote.iter().any(|r| r.0 < w.1 && w.0 < r.1))
}

/// Whether the local archive answers `file` itself: a segment it has, any other form whose
/// time it covers in one piece (the live edge with the slack of [`wants_remote`]). `false`
/// without a local archive, and for forms about no time (status, keys, programme lookups),
/// which the cluster fallback never takes over.
///
/// # Errors
///
/// Reading the local index failed.
pub(super) async fn local_covers(
    file: DvrFile,
    reader: Option<&ArchiveReader>,
    dvr: &StreamDvr,
) -> io::Result<bool> {
    let Some(reader) = reader else {
        return Ok(false);
    };
    if let Some(start_ms) = named_segment(file) {
        return Ok(reader.segment_at_async(start_ms).await?.is_some());
    }
    let now = now_ms();
    let Some(w) = window(file, now) else {
        return Ok(true);
    };
    let local: Vec<(i64, i64)> = reader
        .ranges_async()
        .await?
        .iter()
        .map(|r| (r.start_ms, r.end_ms))
        .collect();
    let slack_ms = (i64::from(dvr.segment_s) + 2) * 2000;
    Ok(covers(&live_edge(&local, slack_ms, now), w))
}

/// The `Content-Type` and `Cache-Control` of a relayed `file`, set here exactly as the local
/// archive sets them: nothing of the upstream's headers decides how a client reads a body.
fn local_type(file: DvrFile) -> (&'static str, &'static str) {
    match file {
        DvrFile::Vod { .. } | DvrFile::Event { .. } | DvrFile::Sliding { .. } => {
            ("application/vnd.apple.mpegurl", "no-cache")
        }
        DvrFile::Segment { .. } => ("video/mp2t", super::SEGMENT_CACHE),
        DvrFile::TsAbs { .. } | DvrFile::TsRel { .. } | DvrFile::Export { .. } => {
            ("video/mp2t", "no-store")
        }
        DvrFile::Mp4 { .. } => ("video/mp4", "no-store"),
        DvrFile::Dash(_) => ("application/dash+xml", "no-cache"),
        DvrFile::Fmp4Master(_) | DvrFile::Fmp4Media { .. } => {
            ("application/vnd.apple.mpegurl", "no-cache")
        }
        // A relayed fragment may be one at the upstream's live edge: not cached as immutable.
        DvrFile::Init { .. } | DvrFile::Fragment { .. } => ("video/mp4", "no-cache"),
        DvrFile::Thumb(ThumbFile::Jpg { .. }) => ("image/jpeg", "private, max-age=3600"),
        DvrFile::Thumb(ThumbFile::Mp4 { .. }) => ("video/mp4", "private, max-age=3600"),
        DvrFile::Thumb(ThumbFile::Vtt { .. }) => ("text/vtt; charset=utf-8", "no-cache"),
        DvrFile::Status
        | DvrFile::StatusFlussonic
        | DvrFile::Key { .. }
        | DvrFile::Programme { .. } => ("application/octet-stream", "no-store"),
    }
}

/// The `Cache-Control` of an archived segment (for tests).
#[cfg(test)]
pub(crate) fn segment_cache() -> &'static str {
    super::SEGMENT_CACHE
}

/// The text kind of `file`, when its body is a playlist or a thumbnail track.
fn text_kind(file: DvrFile) -> Option<TextKind> {
    match file {
        DvrFile::Vod { .. }
        | DvrFile::Event { .. }
        | DvrFile::Sliding { .. }
        | DvrFile::Fmp4Master(_)
        | DvrFile::Fmp4Media { .. } => Some(TextKind::Playlist),
        DvrFile::Dash(_) => Some(TextKind::Mpd),
        DvrFile::Thumb(ThumbFile::Vtt { .. }) => Some(TextKind::Vtt),
        _ => None,
    }
}

/// The answer to a request over a local limit, if it is one.
fn over_limits(file: DvrFile, dvr: &StreamDvr) -> Option<Response> {
    let max_clip_s = i64::from(dvr.max_clip_h) * 3600;
    if let Some(w) = file.window().filter(|_| file.is_fmp4()) {
        return over_limits(w.ts_file(), dvr);
    }
    match file {
        DvrFile::Vod { duration_s, .. }
        | DvrFile::Export { duration_s, .. }
        | DvrFile::Mp4 { duration_s, .. }
        | DvrFile::Thumb(ThumbFile::Vtt { duration_s, .. })
            if duration_s > max_clip_s =>
        {
            Some(plain(
                StatusCode::BAD_REQUEST,
                "the range is longer than max_clip_h\n",
            ))
        }
        DvrFile::Event { from_s } | DvrFile::TsAbs { from_s }
            if from_s * 1000 < now_ms() - i64::from(dvr.max_event_h) * 3_600_000 =>
        {
            Some(plain(
                StatusCode::BAD_REQUEST,
                "the start is older than max_event_h\n",
            ))
        }
        _ => None,
    }
}

/// The `Content-Disposition` of a download (`{stream}-{from}-{duration}.ts` or `.mp4`),
/// rendered with the local stream id.
fn export_disposition(stream: &str, file: DvrFile) -> Option<String> {
    let (from_s, duration_s, ext) = match file {
        DvrFile::Export { from_s, duration_s } => (from_s, duration_s, "ts"),
        DvrFile::Mp4 {
            from_s, duration_s, ..
        } => (from_s, duration_s, "mp4"),
        _ => return None,
    };
    Some(format!(
        "attachment; filename=\"{stream}-{from_s}-{duration_s}.{ext}\""
    ))
}

/// Where the bytes of a relayed body are counted.
enum Counter {
    /// An HLS client session of the archive (playlists, segments, thumbnails).
    Hls(Arc<ClientSessions>, Arc<Session>),
    /// An HTTP-TS session (the TS forms), with the stats of the archive routes.
    Ts(Arc<Session>, Arc<OutputStats>),
    /// Nothing (peer mode).
    None,
}

impl Counter {
    fn sent(&self, n: usize) {
        match self {
            Self::Hls(sessions, session) => sessions.sent(session, n),
            Self::Ts(session, stats) => {
                session.bytes_sent.add(n as u64);
                session.chunks_sent.inc();
                stats.bytes.add(n as u64);
                stats.chunks.inc();
            }
            Self::None => {}
        }
    }
}

/// The local session of a relayed request: where its bytes count, the guard of an HTTP-TS
/// session, and that session.
type Opened = (Counter, Option<SessionGuard>, Option<Arc<Session>>);

/// What a relayed request occupies until its body ends.
struct Held {
    _permit: Option<OwnedSemaphorePermit>,
    _slot: Option<ExportSlot>,
    _guard: Option<SessionGuard>,
}

/// One admitted request that goes to the upstream.
pub(super) struct ProxyRequest<'a> {
    pub(super) state: &'a PlayState,
    pub(super) dvr: &'a Arc<DvrPlay>,
    pub(super) stream: &'a str,
    pub(super) stream_dvr: &'a StreamDvr,
    pub(super) client: SegmentClient,
    pub(super) permit: OwnedSemaphorePermit,
    pub(super) head: bool,
    pub(super) mode: Mode<'a>,
    pub(super) uri: &'a Uri,
    pub(super) headers: &'a HeaderMap,
    /// Cluster nodes whose archive holds the range, best first (task 15.11): the request goes
    /// to them instead of to the link upstreams of the stream's `dvr.sync`.
    pub(super) via: Option<&'a [String]>,
}

impl ProxyRequest<'_> {
    /// Whether the local config encrypts the fMP4 forms of the stream.
    fn stream_protects_fmp4(&self) -> bool {
        self.dvr
            .config
            .effective()
            .stream(self.stream)
            .is_some_and(|s| super::fmp4::protected(s, self.stream_dvr))
    }

    /// Relays `file` through `relay`; see the module documentation.
    pub(super) async fn serve(self, relay: &DvrProxy, file: DvrFile) -> Response {
        if self.stream_dvr.encryption.is_some() || (file.is_fmp4() && self.stream_protects_fmp4()) {
            // The upstream's segments are clear: never answer them for a stream that demands
            // encryption (the fMP4 forms are encrypted with the DRM of a DASH or HLS-fMP4
            // output).
            return plain(
                StatusCode::NOT_FOUND,
                "this range is not recorded on this server\n",
            );
        }
        if let Some(r) = over_limits(file, self.stream_dvr) {
            return r;
        }
        let Some(name) = render(file) else {
            return plain(StatusCode::NOT_FOUND, "no such file\n");
        };
        let hops = match self.mode {
            Mode::Viewer => 1,
            Mode::Peer { hops, .. } => hops.saturating_add(1),
        };
        if self.head && file.is_ts_stream() {
            // Answered here: a `HEAD` never starts a stream or an export at the upstream.
            return self.head_of_stream(relay, file);
        }
        if let (
            Mode::Peer {
                peer, max_streams, ..
            },
            DvrFile::TsAbs { .. } | DvrFile::TsRel { .. },
        ) = (self.mode, file)
            && self.dvr.peer_streams(peer) >= max_streams as usize
        {
            let mut r = plain(StatusCode::SERVICE_UNAVAILABLE, "too many streams\n");
            r.headers_mut()
                .insert(header::RETRY_AFTER, HeaderValue::from_static("5"));
            return r;
        }
        let slot = if matches!(file, DvrFile::Export { .. } | DvrFile::Mp4 { .. }) && !self.head {
            let max = self.dvr.config.config().settings.dvr.max_exports;
            let slot = match self.mode.peer() {
                None => self.dvr.export_slot(max),
                Some(peer) => self.dvr.peer_export_slot(peer, max),
            };
            let Some(slot) = slot else {
                let mut r = plain(StatusCode::TOO_MANY_REQUESTS, "too many exports running\n");
                r.headers_mut()
                    .insert(header::RETRY_AFTER, HeaderValue::from_static("5"));
                return r;
            };
            Some(slot)
        } else {
            None
        };
        let mut ask = DvrAsk::from_viewer(self.headers, hops);
        if text_kind(file).is_some() {
            // A rewritten text has no entity tag of the upstream's to match.
            ask.if_none_match = None;
        }
        let opened = match self.via {
            Some(nodes) => relay.open_via(nodes, self.stream, &name, &ask).await,
            None => {
                relay
                    .open(self.stream, &name, window(file, now_ms()), &ask)
                    .await
            }
        };
        let relayed = match opened {
            Ok(r) => r,
            Err(e) => {
                tracing::warn!(stream = %self.stream, file = %name, reason = ?e, "catch-up could not be relayed");
                return e.response();
            }
        };
        self.respond(relayed, file, slot)
    }

    /// The head of a TS form (timeshift, export) without asking the upstream: what a local
    /// archive answers, `404` when the upstreams have nothing at that time.
    fn head_of_stream(&self, relay: &DvrProxy, file: DvrFile) -> Response {
        // Nodes chosen from the range tables hold the range by construction.
        let has = self.via.is_some() || {
            let remote = relay.remote(self.stream);
            window(file, now_ms()).is_some_and(|w| {
                live_edge(&remote.ranges, REMOTE_LAG_MS, now_ms())
                    .iter()
                    .any(|r| r.0 < w.1 && w.0 < r.1)
            })
        };
        if !has {
            return plain(StatusCode::NOT_FOUND, "nothing recorded in this range\n");
        }
        let disposition = export_disposition(self.stream, file);
        let content_type = local_type(file).0;
        let mut r =
            super::ts::stream_response(Body::empty(), None, disposition.as_deref(), content_type);
        r.headers_mut().insert(
            "x-content-type-options",
            HeaderValue::from_static("nosniff"),
        );
        r
    }

    /// The local answer for the upstream's `relayed`.
    fn respond(self, relayed: Relayed, file: DvrFile, slot: Option<ExportSlot>) -> Response {
        let status = relayed.status;
        if status == StatusCode::FOUND {
            return self.redirect(&relayed);
        }
        if status == StatusCode::NOT_FOUND {
            return plain(StatusCode::NOT_FOUND, "nothing recorded in this range\n");
        }
        if status == StatusCode::RANGE_NOT_SATISFIABLE {
            let mut r = plain(StatusCode::RANGE_NOT_SATISFIABLE, "");
            if let Some(v) = relayed
                .header("content-range")
                .and_then(|v| HeaderValue::from_str(v).ok())
            {
                r.headers_mut().insert(header::CONTENT_RANGE, v);
            }
            return r;
        }
        let suffix = self.client.uri_suffix();
        // A relayed segment obeys `?tracks=` / `?alang=` like an archived one (a malformed
        // selection was refused before the request got here). The segment is read whole (it is
        // one archive segment) and filtered, so its length is not the upstream's.
        let filter = (matches!(file, DvrFile::Segment { .. }) && status == StatusCode::OK)
            .then(|| gammity_output::tracks::parse_query(self.client.raw_query.as_deref()).ok())
            .flatten()
            .and_then(|selection| selection.filter());
        // Playlists and tracks are always checked and rewritten, also without a query.
        let rewrite = text_kind(file)
            .filter(|_| status == StatusCode::OK)
            .map(|kind| Rewriter::new(kind, suffix));
        let (content_type, cache) = local_type(file);
        let mut headers = HeaderMap::new();
        headers.insert(header::CONTENT_TYPE, HeaderValue::from_static(content_type));
        headers.insert(header::CACHE_CONTROL, HeaderValue::from_static(cache));
        headers.insert(
            "x-content-type-options",
            HeaderValue::from_static("nosniff"),
        );
        // Of the upstream's headers only the length, the range and the entity tag of a body
        // that passes unchanged.
        for (name, value) in &relayed.headers {
            let keep = match *name {
                "content-length" | "etag" => rewrite.is_none() && filter.is_none(),
                "content-range" => true,
                _ => false,
            };
            if keep
                && let (Ok(n), Ok(v)) = (
                    HeaderName::from_bytes(name.as_bytes()),
                    HeaderValue::from_str(value),
                )
            {
                headers.insert(n, v);
            }
        }
        if relayed.header("content-disposition").is_some()
            && let Some(Ok(v)) =
                export_disposition(self.stream, file).map(|d| HeaderValue::from_str(&d))
        {
            headers.insert(header::CONTENT_DISPOSITION, v);
        }
        if file.is_ts_stream() {
            headers.insert("x-accel-buffering", HeaderValue::from_static("no"));
        }
        let with_body = !self.head && status != StatusCode::NOT_MODIFIED;
        // The local session: opened or continued exactly as for a local file.
        let (counter, guard, session) = match self.open_session(file, with_body) {
            Ok(opened) => opened,
            Err(r) => return *r,
        };
        let body = if with_body {
            // A link peer's paced streams and exports are bounded by its `max_streams` and its
            // export places, not by the request permit (which they would hold for hours).
            let peer_stream = self.mode.peer().is_some() && file.is_ts_stream();
            let held = Held {
                _permit: (!peer_stream).then_some(self.permit),
                _slot: slot,
                _guard: guard,
            };
            pump(
                self.stream.to_owned(),
                Pieces::new(relayed.body, rewrite),
                held,
                session,
                counter,
                filter,
            )
        } else {
            Body::empty()
        };
        let mut r = Response::new(body);
        *r.status_mut() = status;
        *r.headers_mut() = headers;
        r
    }

    /// A redirect of the upstream (a thumbnail moved to its keyframe), rendered again below
    /// the client's own path; anything but a plain file name is refused.
    fn redirect(&self, relayed: &Relayed) -> Response {
        let name = relayed
            .header("location")
            .map(|l| l.rsplit('/').next().unwrap_or(l))
            .filter(|n| parse_file(n).is_some());
        let Some(name) = name else {
            tracing::warn!(stream = %self.stream, "an upstream answered a catch-up request with an unusable redirect");
            return crate::link::dvr_proxy::RelayError::Unavailable(String::new()).response();
        };
        let location = match self.mode {
            Mode::Peer { .. } => name.to_owned(),
            Mode::Viewer => {
                let dir = self.uri.path().rsplit_once('/').map_or("", |(d, _)| d);
                format!("{dir}/{name}{}", self.client.uri_suffix())
            }
        };
        let mut r = plain(StatusCode::FOUND, "see the keyframe\n");
        if let Ok(v) = HeaderValue::from_str(&location) {
            r.headers_mut().insert(header::LOCATION, v);
        }
        r
    }

    /// The local session of the request; `Err` is the answer for a closed one.
    fn open_session(&self, file: DvrFile, with_body: bool) -> Result<Opened, Box<Response>> {
        let peer = self.mode.peer();
        if !file.is_ts_stream() {
            if peer.is_some() {
                return Ok((Counter::None, None, None));
            }
            let protocol = if matches!(
                file,
                DvrFile::Dash(_)
                    | DvrFile::Init { hls: false, .. }
                    | DvrFile::Fragment { hls: false, .. }
            ) {
                gammity_core::SessionProtocol::Dash
            } else {
                gammity_core::SessionProtocol::Hls
            };
            let sessions = self.dvr.sessions_for(
                self.state.registry.sessions(),
                self.stream,
                self.stream_dvr,
                protocol,
            );
            let Some(session) = sessions.touch(self.client.clone()) else {
                return Err(Box::new(plain(StatusCode::FORBIDDEN, "session closed\n")));
            };
            return Ok((Counter::Hls(sessions, session), None, None));
        }
        // A `HEAD` of a TS form opens nothing, as for a local archive.
        if !with_body {
            return Ok((Counter::None, None, None));
        }
        let sessions = match peer {
            None => self.state.registry.sessions(),
            Some(_) => &self.dvr.peer_sessions,
        };
        let guard = sessions
            .open(
                NewSession {
                    stream: StreamId::new(self.stream),
                    output: OutputId::new(DVR_OUTPUT),
                    remote: self.client.remote,
                    user_agent: self.client.user_agent.clone(),
                    protocol: SessionProtocol::HttpTs,
                    peer_info: None,
                    user: self.client.user.clone(),
                    query: self.client.query.clone(),
                    parent_cancel: self.dvr.cancel.child_token(),
                },
                None,
            )
            .map_err(|_| {
                let mut r = plain(StatusCode::SERVICE_UNAVAILABLE, "too many clients\n");
                r.headers_mut()
                    .insert(header::RETRY_AFTER, HeaderValue::from_static("5"));
                Box::new(r)
            })?;
        let session = Arc::clone(guard.session());
        if let Some(adm) = &self.client.admission {
            supervise(sessions.access(), &adm.request, &adm.decision, &session);
        }
        self.dvr.track(self.stream, peer, &session);
        let stats = Arc::clone(match peer {
            None => &self.dvr.stats,
            Some(_) => &self.dvr.peer_stats,
        });
        Ok((
            Counter::Ts(Arc::clone(&session), stats),
            Some(guard),
            Some(session),
        ))
    }
}

/// Moves the relayed body to the client: see "Memory" in the module documentation.
fn pump(
    stream: String,
    mut pieces: Pieces,
    held: Held,
    session: Option<Arc<Session>>,
    counter: Counter,
    filter: Option<Arc<gammity_core::ComponentFilter>>,
) -> Body {
    let (tx, rx) = mpsc::channel::<io::Result<Bytes>>(1);
    let cancel = session
        .as_ref()
        .map_or_else(CancellationToken::new, |s| s.cancel_token().clone());
    let close = {
        let session = session.clone();
        move |reason: &str| {
            if let Some(s) = &session {
                s.close(reason);
            }
        }
    };
    tokio::spawn(async move {
        // Owned here, so a client that stops reading frees them when the task ends.
        let _held = held;
        if let Some(filter) = filter {
            // A segment with a track selection: read whole (bounded), filtered, sent.
            let mut all: Vec<u8> = Vec::new();
            loop {
                let piece = tokio::select! {
                    () = cancel.cancelled() => return,
                    p = pieces.next_piece() => p,
                };
                match piece {
                    Ok(Some(bytes)) => {
                        all.extend_from_slice(&bytes);
                        if all.len() > MAX_FILTERED_SEGMENT {
                            tracing::warn!(%stream, "a relayed segment is too large to filter");
                            close(REASON_UPSTREAM_ERROR);
                            let _ = tx.send(Err(io::Error::other("segment too large"))).await;
                            return;
                        }
                    }
                    Ok(None) => break,
                    Err(e) => {
                        tracing::warn!(%stream, error = %e, "a relayed catch-up answer broke off");
                        close(REASON_UPSTREAM_ERROR);
                        let _ = tx.send(Err(e)).await;
                        return;
                    }
                }
            }
            let parts = gammity_output::tracks::filter_segment(&[Bytes::from(all)], &filter, &[]);
            for bytes in parts {
                counter.sent(bytes.len());
                match tokio::time::timeout(STALL, tx.send(Ok(bytes))).await {
                    Ok(Ok(())) => {}
                    Ok(Err(_)) => close(REASON_CLIENT_CLOSED),
                    Err(_) => close(REASON_SLOW_CONSUMER),
                }
            }
            return;
        }
        loop {
            // A place first, then a read: the client's pace is the upstream's.
            let place = tokio::select! {
                () = cancel.cancelled() => break,
                r = tokio::time::timeout(STALL, tx.reserve()) => match r {
                    Ok(Ok(place)) => place,
                    Ok(Err(_)) => {
                        close(REASON_CLIENT_CLOSED);
                        break;
                    }
                    Err(_) => {
                        close(REASON_SLOW_CONSUMER);
                        break;
                    }
                },
            };
            let piece = tokio::select! {
                () = cancel.cancelled() => break,
                p = pieces.next_piece() => p,
            };
            match piece {
                Ok(Some(bytes)) => {
                    counter.sent(bytes.len());
                    place.send(Ok(bytes));
                }
                Ok(None) => break,
                Err(e) => {
                    tracing::warn!(%stream, error = %e, "a relayed catch-up answer broke off");
                    close(REASON_UPSTREAM_ERROR);
                    place.send(Err(e));
                    break;
                }
            }
        }
        // `pieces` (the upstream connection) goes here; the body ends once the queue is read.
    });
    Body::from_stream(RelayBody {
        rx,
        session,
        ended: false,
    })
}

/// The body of a relayed answer: the pump's channel.
struct RelayBody {
    rx: mpsc::Receiver<io::Result<Bytes>>,
    session: Option<Arc<Session>>,
    ended: bool,
}

impl RelayBody {
    fn end(&mut self) -> Poll<Option<io::Result<Bytes>>> {
        self.ended = true;
        match self.session.as_ref().and_then(|s| s.close_reason()) {
            Some(REASON_STREAM_STOPPED | REASON_CLIENT_CLOSED) | None => Poll::Ready(None),
            Some(reason) => Poll::Ready(Some(Err(io::Error::other(reason.to_owned())))),
        }
    }
}

impl futures_core::Stream for RelayBody {
    type Item = io::Result<Bytes>;

    fn poll_next(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        if self.ended {
            return Poll::Ready(None);
        }
        if self.session.as_ref().is_some_and(|s| s.is_closed()) {
            return self.end();
        }
        match self.rx.poll_recv(cx) {
            Poll::Ready(Some(Ok(bytes))) => Poll::Ready(Some(Ok(bytes))),
            Poll::Ready(Some(Err(e))) => {
                self.ended = true;
                Poll::Ready(Some(Err(e)))
            }
            Poll::Ready(None) => self.end(),
            Poll::Pending => Poll::Pending,
        }
    }
}

impl Drop for RelayBody {
    fn drop(&mut self) {
        if let Some(s) = &self.session {
            s.close(REASON_CLIENT_CLOSED);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_relayed_file_name_is_rendered_from_its_values() {
        for name in [
            "index-1796040000-120.m3u8",
            "index-1796040000-now.m3u8",
            "timeshift_rel-60.m3u8",
            "1796040000123.ts",
            "timeshift_abs-1796040000.ts",
            "timeshift_rel-0.ts",
            "archive-1796040000-300.ts",
            "recording_status.json",
            "1796040000-preview.jpg",
            "1796040000-preview.mp4",
            "preview.mp4",
            "thumbnails-1796040000-600.vtt",
            "index-1796040000-120.mpd",
            "index-1796040000-now.mpd",
            "timeshift_rel-30.mpd",
            "index-1796040000-120.fmp4.m3u8",
            "video.hls/index-1796040000-120.fmp4.m3u8",
            "audio0.hls/timeshift_rel-30.fmp4.m3u8",
            "video.hls/1796040000123.m4s",
            "video/init-1796040000123.mp4",
            "audio7/1796040000123.m4s",
            "archive-1796040000-300.mp4",
            "archive-1796040000-300.faststart.mp4",
        ] {
            assert_eq!(render(parse_file(name).unwrap()).as_deref(), Some(name));
        }
        assert_eq!(
            render(parse_file("timeshift_abs-1796040000.mpd").unwrap()).unwrap(),
            "index-1796040000-now.mpd"
        );
        // Spellings with the same meaning become the canonical one.
        assert_eq!(
            render(parse_file("archive-1796040000-120.m3u8").unwrap()).unwrap(),
            "index-1796040000-120.m3u8"
        );
        assert_eq!(
            render(parse_file("timeshift_abs-1796040000.m3u8").unwrap()).unwrap(),
            "index-1796040000-now.m3u8"
        );
        assert_eq!(render(parse_file("key/3.key").unwrap()), None);
    }

    #[test]
    fn a_covered_time_stays_local() {
        let local = [(100_000, 200_000)];
        assert!(covers(&local, (100_000, 200_000)));
        assert!(!covers(&local, (90_000, 150_000)));
        assert!(!covers(&local, (150_000, 210_000)));
        assert!(!covers(&[(0, 10), (10, 20)], (5, 15)), "in one piece");
    }

    #[test]
    fn only_a_last_range_at_the_live_edge_is_stretched() {
        let ranges = [(0, 50_000), (100_000, 200_000)];
        // The last range ends 5 s before now: it is still growing.
        let live = live_edge(&ranges, 12_000, 205_000);
        assert_eq!(live, vec![(0, 50_000), (100_000, 212_000)]);
        assert!(covers(&live, (150_000, 210_000)));
        // A hole that ended long ago is not stretched: the time after it is not recorded.
        assert!(!covers(&live, (40_000, 60_000)));
        // The last range ended a minute ago: nothing is stretched.
        let old = live_edge(&ranges, 12_000, 260_000);
        assert_eq!(old, ranges.to_vec());
        assert!(!covers(&old, (150_000, 210_000)));
    }

    #[test]
    fn windows_follow_the_file() {
        let now = 1_796_040_600_000;
        assert_eq!(
            window(
                DvrFile::Vod {
                    from_s: 1_796_040_000,
                    duration_s: 60
                },
                now
            ),
            Some((1_796_040_000_000, 1_796_040_060_000))
        );
        assert_eq!(
            window(DvrFile::TsRel { delay_s: 60 }, now),
            Some((now - 60_000, now - 59_999))
        );
        assert_eq!(
            window(
                DvrFile::Event {
                    from_s: 1_796_040_000
                },
                now
            ),
            Some((1_796_040_000_000, now))
        );
        assert_eq!(window(DvrFile::Status, now), None);
    }
}
