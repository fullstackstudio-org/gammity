//! DVR catch-up over HLS (AD-19, task 10.3): playlists and segments of the archive of a
//! stream at `/dvr/{stream}/<file>` and, with `settings.dvr.flussonic_urls` (default), the
//! same file names at `/{stream}/<file>` (Flussonic layout).
//!
//! | File | Answer |
//! | --- | --- |
//! | `index-{from}-{duration}.m3u8`, `archive-{from}-{duration}.m3u8` | VOD playlist of `[from, from + duration)` (Unix seconds) |
//! | `index-{from}-now.m3u8`, `timeshift_abs-{from}.m3u8` | EVENT playlist from `from` to the live edge |
//! | `timeshift_rel-{seconds}.m3u8` | sliding playlist (5 segments) ending `seconds` before now |
//! | `{start_ms}.ts` | one archived segment |
//! | `timeshift_abs-{from}.ts`, `timeshift_rel-{seconds}.ts` | continuous TS from the archive, paced at 1x (HTTP-TS) |
//! | `archive-{from}-{duration}.ts` | clip export: the range as one download (HTTP-TS) |
//! | `programme-{unix}.m3u8`, `programme-{unix}.ts` | `302` to the `index-` / `archive-` file of the guide programme on air at `unix` (AD-21, task 10.5) |
//! | `recording_status.json` | state and recorded ranges |
//! | `key/{period}.key` | the AES-128 key of a period (with `streams[].dvr.encryption`) |
//! | `{unix}-preview.jpg`, `{unix}-preview.mp4`, `preview.mp4`, `thumbnails-{from}-{duration}.vtt` | thumbnails, see the `thumbs` module (task 16.9) |
//! | `YYYY/MM/DD/HH/MM/SS-preview.jpg`, `...-preview.mp4` | Flussonic's dated form of the two pictures (UTC), see the `thumbs` module |
//! | `*.mpd`, `*.fmp4.m3u8` (or `.m3u8?container=fmp4`), `{track}/...` | DASH and HLS-fMP4 catch-up, see the `fmp4` module (AD-68, task 16.2) |
//! | `archive-{from}-{duration}.mp4` (`?faststart=1`, or `.faststart.mp4`) | the range as one MP4 download (HTTP-TS session, see [`ts`]) |
//!
//! `/{stream}/preview.jpg` (the Flussonic live picture) is no archive file: [`serve`] hands it to the preview
//! route of the stream, so it also works for a stream without `dvr`.
//!
//! Only these exact patterns match (digits only, bounded lengths), so the Flussonic alias
//! never shadows a dashboard route or another play path; the alias is also only tried after
//! every other play route and only for streams with a `dvr` section. No file system path is
//! ever built from the request: the stream id selects an archive from the manager's table and
//! the numbers select segments from its index.
//!
//! Order of checks: the path pattern and the stream (a stream without `dvr` is a 404 under
//! `/dvr/`, like an unknown HLS output under `/hls/`), the method, then the access gate with
//! output id `dvr` and protocol `hls` (policy `streams[].dvr.play`, else the normal
//! precedence), so a refused client gets exactly what a refused live HLS client gets. After
//! admission: the limits `max_clip_h` and `max_event_h` (400), then the data (404 for a range
//! without data). Playlist and segment requests open or touch an HLS client session (output
//! `dvr`); key requests only touch an existing one.
//!
//! Archive reads run on the blocking pool, at most [`MAX_PER_CLIENT`] at a time per client.
//! The `.ts` forms with a time range are HTTP-TS: access with protocol `http_ts`, a session
//! per stream or export (see [`ts`]).
//!
//! **Over the gammity link** (task 15L.8) the same code answers in two more ways:
//!
//! - *peer mode* ([`PlayState::serve_dvr_peer`]), for `/link/v1/streams/{id}/dvr/<file>`
//!   of a verified peer: no access gate, no viewer session (TS forms run in a registry of
//!   their own that nothing lists), never encrypted (no `EXT-X-KEY`, no key route), no
//!   Flussonic alias; the limits stay, counted per peer (requests, exports);
//! - *proxy* (see [`proxy`]), for a stream with `dvr.sync.mode: "proxy"`: after the local
//!   checks above (pattern, method, access gate, limits), a request the local archive cannot
//!   answer is relayed from a link upstream, with the local session opened or continued as
//!   for a local file. `recording_status.json` answers the local ranges merged with the
//!   upstreams'.

use std::collections::HashMap;
use std::io;
use std::net::SocketAddr;
use std::pin::Pin;
use std::sync::OnceLock;
use std::sync::atomic::AtomicUsize;
use std::sync::{Arc, Mutex, PoisonError, Weak};
use std::task::{Context, Poll};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use axum::body::{Body, Bytes};
use axum::http::{HeaderMap, HeaderValue, Method, StatusCode, Uri, header};
use axum::response::{IntoResponse, Response};
use gammity_config::ConfigStore;
use gammity_config::model::{Stream, StreamDvr};
use gammity_core::access::AccessProtocol;
use gammity_core::stats::OutputStats;
use gammity_core::{OutputId, Session, SessionProtocol, SessionRegistry, StreamId};
use gammity_dvr::{ArchiveReader, DvrHandle, SegmentMeta};
use gammity_output::{ClientSessions, KnownClient, SegmentClient};
use gammity_segment::archive_playlist::{
    ArchiveKey, ArchivePlaylist, ArchivePlaylistKind, ArchiveSegment, render_archive,
};
use gammity_segment::crypto::{encrypt_segment, period_of};
use tokio::sync::{OwnedSemaphorePermit, Semaphore, mpsc};
use tokio_util::sync::CancellationToken;

use super::PlayState;
use super::hls::{SEGMENT_CACHE, admit_probe, with_cors};
use crate::auth::play_policy::DVR_OUTPUT;
use crate::dvr_programmes;

#[path = "play_dvr_thumbs.rs"]
mod thumbs;

pub use self::thumbs::ThumbFile;
pub(crate) use self::thumbs::dated_name;

/// Canonical path prefix of the archive routes.
pub const DVR_PREFIX: &str = "/dvr/";
/// Segments in a sliding (`timeshift_rel`) playlist.
pub const SLIDING_WINDOW: usize = 5;
/// Concurrent archive requests of one client (token, else address and `User-Agent`).
pub const MAX_PER_CLIENT: usize = 8;
/// Concurrent archive requests of one other node of the cluster (a delivery node relaying the
/// catch-up of its viewers, `cluster.dvr_fallback: proxy`).
pub const MAX_PER_CLUSTER_NODE: usize = 64;
/// Longest stream id in a path (config ids are at most 64 characters).
const MAX_STREAM_ID: usize = 64;
/// First Unix second accepted in a path (2000-01-01) and the first one refused (2100-01-01).
const MIN_UNIX_S: u64 = 946_684_800;
const MAX_UNIX_S: u64 = 4_102_444_800;
/// Longest duration or delay in seconds accepted by the parser (the policy limits are lower).
const MAX_SECONDS: u64 = 999_999;
/// Chunk size of streamed segments.
const CHUNK: usize = 256 * 1024;

#[path = "play_dvr_ts.rs"]
mod ts;

pub(super) use self::ts::{flussonic_status_body, json_response};

#[path = "play_dvr_proxy.rs"]
pub(crate) mod proxy;

#[path = "play_dvr_fmp4.rs"]
mod fmp4;

/// Who asks for an archive file.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Mode<'a> {
    /// A viewer: the access gate, viewer sessions, encryption.
    Viewer,
    /// A link peer (task 15L.8): no access gate, no viewer session, never encrypted.
    Peer {
        /// The peer id.
        peer: &'a str,
        /// Link hops of the request so far.
        hops: u32,
        /// Most catch-up TS streams (timeshift) the peer may run at once (its
        /// `max_streams`).
        max_streams: u32,
    },
}

impl<'a> Mode<'a> {
    fn peer(self) -> Option<&'a str> {
        match self {
            Self::Viewer => None,
            Self::Peer { peer, .. } => Some(peer),
        }
    }
}

/// One file of the archive routes, parsed from the last path component(s).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DvrFile {
    /// `index-{from}-{duration}.m3u8`, `archive-{from}-{duration}.m3u8`.
    Vod {
        /// Start, Unix seconds.
        from_s: i64,
        /// Length in seconds.
        duration_s: i64,
    },
    /// `index-{from}-now.m3u8`, `timeshift_abs-{from}.m3u8`.
    Event {
        /// Start, Unix seconds.
        from_s: i64,
    },
    /// `timeshift_rel-{seconds}.m3u8`.
    Sliding {
        /// Delay behind now, seconds.
        delay_s: i64,
    },
    /// `{start_ms}.ts`.
    Segment {
        /// Wall-clock start of the segment, Unix ms.
        start_ms: i64,
    },
    /// `key/{period}.key`.
    Key {
        /// Key period.
        period: u64,
    },
    /// `timeshift_abs-{from}.ts`: endless TS from `from`, paced at real time.
    TsAbs {
        /// Start, Unix seconds.
        from_s: i64,
    },
    /// `timeshift_rel-{seconds}.ts`: endless TS from `seconds` ago, paced at real time.
    TsRel {
        /// Delay behind now, seconds.
        delay_s: i64,
    },
    /// `archive-{from}-{duration}.ts`: the range as a download.
    Export {
        /// Start, Unix seconds.
        from_s: i64,
        /// Length in seconds.
        duration_s: i64,
    },
    /// `programme-{unix}.m3u8`, `programme-{unix}.ts` and `programme-{unix}.mp4`: redirects
    /// to the programme on air at `unix`.
    Programme {
        /// A moment inside the programme, Unix seconds.
        at_s: i64,
        /// The playlist, or one of the downloads.
        form: ProgrammeForm,
    },
    /// `recording_status.json` below `/dvr/{stream}/`: the state and the recorded ranges.
    Status,
    /// `recording_status.json` at the Flussonic alias `/{stream}/`: the same data in
    /// Flussonic's shape (`{"{stream}": {"from": .., "to": ..}}`), see `status_flussonic`.
    /// Only [`parse_path`] makes it; link peers always get [`DvrFile::Status`].
    StatusFlussonic,
    /// Thumbnails: `{unix}-preview.jpg`, `{unix}-preview.mp4`, `preview.mp4` and
    /// `thumbnails-{from}-{duration}.vtt` (see the `thumbs` module).
    Thumb(ThumbFile),
    /// The DASH manifest of a window (AD-68): `index-{from}-{duration}.mpd`,
    /// `archive-{from}-{duration}.mpd`, `index-{from}-now.mpd`, `timeshift_abs-{from}.mpd`,
    /// `timeshift_rel-{seconds}.mpd`.
    Dash(Window),
    /// The HLS-fMP4 multivariant playlist of a window: the HLS names with `.fmp4.m3u8`, or with
    /// `.m3u8` and `?container=fmp4`.
    Fmp4Master(Window),
    /// `{track}.hls/{window}.fmp4.m3u8`: the HLS-fMP4 media playlist of one track.
    Fmp4Media {
        /// The track ([`gammity_segment::cmaf::archive::track_index`]).
        track: u8,
        /// The window.
        window: Window,
    },
    /// `{track}/init-{from_ms}.mp4` (DASH) and `{track}.hls/init-{from_ms}.mp4` (HLS-fMP4):
    /// the init segment of a track as the segment that starts at `from_ms` describes it.
    Init {
        /// The track.
        track: u8,
        /// Of the HLS-fMP4 forms (a `.hls` directory: admitted as HLS, with the DRM of the
        /// HLS-fMP4 output).
        hls: bool,
        /// Wall-clock start of the segment, Unix ms.
        from_ms: i64,
    },
    /// `{track}/{start_ms}.m4s` (DASH) and `{track}.hls/{start_ms}.m4s` (HLS-fMP4): one
    /// archived segment of a track as an fMP4 fragment.
    Fragment {
        /// The track.
        track: u8,
        /// Of the HLS-fMP4 forms.
        hls: bool,
        /// Wall-clock start of the segment, Unix ms.
        start_ms: i64,
    },
    /// `archive-{from}-{duration}.mp4`: the range as one MP4 download (fragmented; with
    /// `?faststart=1`, or spelled `archive-{from}-{duration}.faststart.mp4`, progressive).
    Mp4 {
        /// Start, Unix seconds.
        from_s: i64,
        /// Length in seconds.
        duration_s: i64,
        /// A progressive file (`moov` first).
        faststart: bool,
    },
}

/// What a programme redirect points to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProgrammeForm {
    /// The VOD playlist (`index-...m3u8`).
    Playlist,
    /// The TS download (`archive-...ts`).
    Ts,
    /// The MP4 download (`archive-...mp4`).
    Mp4,
}

/// The time window of a playlist or manifest.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Window {
    /// A closed range.
    Vod {
        /// Start, Unix seconds.
        from_s: i64,
        /// Length in seconds.
        duration_s: i64,
    },
    /// From a start to the live edge.
    Event {
        /// Start, Unix seconds.
        from_s: i64,
    },
    /// A moving window ending `delay_s` before now.
    Sliding {
        /// Delay behind now, seconds.
        delay_s: i64,
    },
}

impl Window {
    /// The HLS-TS form of the same window.
    #[must_use]
    pub fn ts_file(self) -> DvrFile {
        match self {
            Self::Vod { from_s, duration_s } => DvrFile::Vod { from_s, duration_s },
            Self::Event { from_s } => DvrFile::Event { from_s },
            Self::Sliding { delay_s } => DvrFile::Sliding { delay_s },
        }
    }

    /// The canonical name without extension (`index-{from}-{duration}`, `index-{from}-now`,
    /// `timeshift_rel-{seconds}`).
    #[must_use]
    pub fn stem(self) -> String {
        match self {
            Self::Vod { from_s, duration_s } => format!("index-{from_s}-{duration_s}"),
            Self::Event { from_s } => format!("index-{from_s}-now"),
            Self::Sliding { delay_s } => format!("timeshift_rel-{delay_s}"),
        }
    }
}

impl DvrFile {
    /// An HTTP-TS stream or download, or the MP4 download (access with protocol `http_ts`,
    /// an HTTP-TS session).
    fn is_ts_stream(self) -> bool {
        matches!(
            self,
            Self::TsAbs { .. } | Self::TsRel { .. } | Self::Export { .. } | Self::Mp4 { .. }
        )
    }

    /// A form of the fMP4 catch-up (AD-68): manifests, playlists, init segments, fragments.
    fn is_fmp4(self) -> bool {
        matches!(
            self,
            Self::Dash(_)
                | Self::Fmp4Master(_)
                | Self::Fmp4Media { .. }
                | Self::Init { .. }
                | Self::Fragment { .. }
        )
    }

    /// The window of a playlist or manifest form.
    fn window(self) -> Option<Window> {
        match self {
            Self::Vod { from_s, duration_s } => Some(Window::Vod { from_s, duration_s }),
            Self::Event { from_s } => Some(Window::Event { from_s }),
            Self::Sliding { delay_s } => Some(Window::Sliding { delay_s }),
            Self::Dash(w) | Self::Fmp4Master(w) | Self::Fmp4Media { window: w, .. } => Some(w),
            _ => None,
        }
    }

    /// A growing playlist or manifest (EVENT or sliding, any container): one source per
    /// client for as long as it asks.
    fn growing(self) -> bool {
        matches!(
            self.window(),
            Some(Window::Event { .. } | Window::Sliding { .. })
        )
    }

    /// The protocol a request for this file is admitted with.
    fn access_protocol(self) -> AccessProtocol {
        if self.is_ts_stream() {
            AccessProtocol::HttpTs
        } else if matches!(
            self,
            Self::Dash(_) | Self::Init { hls: false, .. } | Self::Fragment { hls: false, .. }
        ) {
            AccessProtocol::Dash
        } else {
            AccessProtocol::Hls
        }
    }

    /// The form a query string asks for: `container=fmp4` turns an HLS playlist into the
    /// HLS-fMP4 one, `faststart=1` an MP4 download into a progressive one.
    #[must_use]
    pub fn with_query(self, query: Option<&str>) -> Self {
        let has = |pair: &str| query.is_some_and(|q| q.split('&').any(|p| p == pair));
        match self {
            Self::Vod { .. } | Self::Event { .. } | Self::Sliding { .. }
                if has("container=fmp4") =>
            {
                self.window().map_or(self, Self::Fmp4Master)
            }
            Self::Mp4 {
                from_s,
                duration_s,
                faststart: false,
            } if has("faststart=1") => Self::Mp4 {
                from_s,
                duration_s,
                faststart: true,
            },
            other => other,
        }
    }
}

/// A number of at most `max_len` ASCII digits.
fn digits(s: &str, max_len: usize) -> Option<u64> {
    if s.is_empty() || s.len() > max_len || !s.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    s.parse().ok()
}

/// A Unix time in seconds between 2000 and 2100.
fn unix_s(s: &str) -> Option<i64> {
    digits(s, 10)
        .filter(|v| (MIN_UNIX_S..MAX_UNIX_S).contains(v))
        .and_then(|v| i64::try_from(v).ok())
}

/// A number of seconds (`min..=999999`).
fn seconds(s: &str, min: u64) -> Option<i64> {
    digits(s, 6)
        .filter(|v| (min..=MAX_SECONDS).contains(v))
        .and_then(|v| i64::try_from(v).ok())
}

/// Parses the file name below the stream directory (`key/{period}.key` included).
#[must_use]
pub fn parse_file(file: &str) -> Option<DvrFile> {
    if let Some(thumb) = thumbs::parse(file) {
        return Some(DvrFile::Thumb(thumb));
    }
    if let Some(rest) = file.strip_prefix("key/") {
        let period = digits(rest.strip_suffix(".key")?, 20)?;
        return Some(DvrFile::Key { period });
    }
    if file == "recording_status.json" {
        return Some(DvrFile::Status);
    }
    if let Some(name) = file.strip_suffix(".ts") {
        if let Some(start_ms) = unix_ms(name) {
            return Some(DvrFile::Segment { start_ms });
        }
        if let Some(from) = name.strip_prefix("timeshift_abs-") {
            return Some(DvrFile::TsAbs {
                from_s: unix_s(from)?,
            });
        }
        if let Some(delay) = name.strip_prefix("timeshift_rel-") {
            return Some(DvrFile::TsRel {
                delay_s: seconds(delay, 0)?,
            });
        }
        if let Some(at) = name.strip_prefix("programme-") {
            return Some(DvrFile::Programme {
                at_s: unix_s(at)?,
                form: ProgrammeForm::Ts,
            });
        }
        let (from, duration) = name.strip_prefix("archive-")?.split_once('-')?;
        return Some(DvrFile::Export {
            from_s: unix_s(from)?,
            duration_s: seconds(duration, 1)?,
        });
    }
    if let Some((dir, rest)) = file.split_once('/') {
        let (dir, hls) = match dir.strip_suffix(".hls") {
            Some(d) => (d, true),
            None => (dir, false),
        };
        let track = gammity_segment::cmaf::archive::track_index(dir)?;
        return match parse_track_file(rest)? {
            TrackFile::Init(from_ms) => Some(DvrFile::Init {
                track,
                hls,
                from_ms,
            }),
            TrackFile::Fragment(start_ms) => Some(DvrFile::Fragment {
                track,
                hls,
                start_ms,
            }),
            // Media playlists are HLS only.
            TrackFile::Media(window) => hls.then_some(DvrFile::Fmp4Media { track, window }),
        };
    }
    if let Some(name) = file.strip_suffix(".mpd") {
        return parse_window(name).map(DvrFile::Dash);
    }
    if let Some(name) = file.strip_suffix(".mp4") {
        if let Some(at) = name.strip_prefix("programme-") {
            return Some(DvrFile::Programme {
                at_s: unix_s(at)?,
                form: ProgrammeForm::Mp4,
            });
        }
        let (name, faststart) = match name.strip_suffix(".faststart") {
            Some(n) => (n, true),
            None => (name, false),
        };
        let (from, duration) = name.strip_prefix("archive-")?.split_once('-')?;
        return Some(DvrFile::Mp4 {
            from_s: unix_s(from)?,
            duration_s: seconds(duration, 1)?,
            faststart,
        });
    }
    if let Some(name) = file.strip_suffix(".fmp4.m3u8") {
        return parse_window(name).map(DvrFile::Fmp4Master);
    }
    let name = file.strip_suffix(".m3u8")?;
    if let Some(at) = name.strip_prefix("programme-") {
        return Some(DvrFile::Programme {
            at_s: unix_s(at)?,
            form: ProgrammeForm::Playlist,
        });
    }
    parse_window(name).map(Window::ts_file)
}

/// A playlist or manifest window from a name without extension: `index-{from}-{duration}`,
/// `archive-{from}-{duration}`, `index-{from}-now`, `timeshift_abs-{from}`,
/// `timeshift_rel-{seconds}`.
fn parse_window(name: &str) -> Option<Window> {
    if let Some(rest) = name
        .strip_prefix("index-")
        .or_else(|| name.strip_prefix("archive-"))
    {
        let (from, tail) = rest.split_once('-')?;
        let from_s = unix_s(from)?;
        if tail == "now" && name.starts_with("index-") {
            return Some(Window::Event { from_s });
        }
        let duration_s = seconds(tail, 1)?;
        return Some(Window::Vod { from_s, duration_s });
    }
    if let Some(from) = name.strip_prefix("timeshift_abs-") {
        return Some(Window::Event {
            from_s: unix_s(from)?,
        });
    }
    if let Some(delay) = name.strip_prefix("timeshift_rel-") {
        return Some(Window::Sliding {
            delay_s: seconds(delay, 0)?,
        });
    }
    None
}

/// A file inside a track directory (`{track}/<file>`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum TrackFile {
    /// `init-{from_ms}.mp4`.
    Init(i64),
    /// `{start_ms}.m4s`.
    Fragment(i64),
    /// `{window}.fmp4.m3u8`.
    Media(Window),
}

/// A wall-clock time in Unix milliseconds between 2000 and 2100 (13 digits).
fn unix_ms(s: &str) -> Option<i64> {
    digits(s, 13)
        .filter(|v| (MIN_UNIX_S * 1000..MAX_UNIX_S * 1000).contains(v))
        .and_then(|v| i64::try_from(v).ok())
}

/// Parses the name of a file inside a track directory, as an HLS-fMP4 media playlist lists
/// them (relative to its own directory).
pub(crate) fn parse_track_file(name: &str) -> Option<TrackFile> {
    if let Some(from) = name
        .strip_prefix("init-")
        .and_then(|n| n.strip_suffix(".mp4"))
    {
        return unix_ms(from).map(TrackFile::Init);
    }
    if let Some(start) = name.strip_suffix(".m4s") {
        return unix_ms(start).map(TrackFile::Fragment);
    }
    parse_window(name.strip_suffix(".fmp4.m3u8")?).map(TrackFile::Media)
}

/// A stream id as it may appear in an archive path: `^[a-z0-9][a-z0-9_-]{0,63}$` (the config's
/// id rule).
pub(super) fn stream_id_ok(id: &str) -> bool {
    let mut bytes = id.bytes();
    matches!(bytes.next(), Some(b) if b.is_ascii_lowercase() || b.is_ascii_digit())
        && id.len() <= MAX_STREAM_ID
        && bytes.all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_' || b == b'-')
}

/// Where a path points in the archive routes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DvrPath<'a> {
    /// The stream id.
    pub stream: &'a str,
    /// The file.
    pub file: DvrFile,
    /// The path is below `/dvr/` (not the Flussonic alias).
    pub canonical: bool,
}

/// Parses `/dvr/{stream}/<file>` and, when `flussonic` is set, `/{stream}/<file>`.
#[must_use]
pub fn parse_path(path: &str, flussonic: bool) -> Option<DvrPath<'_>> {
    let (rest, canonical) = match path.strip_prefix(DVR_PREFIX) {
        Some(rest) => (rest, true),
        None if flussonic => (path.strip_prefix('/')?, false),
        None => return None,
    };
    let (stream, file) = rest.split_once('/')?;
    if !stream_id_ok(stream) {
        return None;
    }
    let file = match parse_file(file)? {
        // The alias answers in Flussonic's shape, the canonical path keeps gammity's own.
        DvrFile::Status if !canonical => DvrFile::StatusFlussonic,
        other => other,
    };
    Some(DvrPath {
        stream,
        file,
        canonical,
    })
}

/// The stream of the Flussonic live picture path `/{stream}/preview.jpg` (exactly that, below
/// a stream id of the config's own pattern; `/dvr/` is the archive prefix and never a stream).
#[must_use]
fn live_preview_stream(path: &str) -> Option<&str> {
    let stream = path.strip_prefix('/')?.strip_suffix("/preview.jpg")?;
    (stream_id_ok(stream) && stream != "dvr").then_some(stream)
}

/// The stream an archive path (`/dvr/{stream}/<file>`, with `flussonic` also `/{stream}/<file>`)
/// is about and the time it asks for in Unix milliseconds (`None` for files that name none,
/// such as `recording_status.json`), for the balancer (task 15.9). Nothing of the path is
/// kept; `None` when it is no archive path.
#[must_use]
pub(crate) fn locate(
    path: &str,
    flussonic: bool,
    now_ms: i64,
) -> Option<(&str, Option<(i64, i64)>)> {
    let target = parse_path(path, flussonic)?;
    Some((target.stream, proxy::window(target.file, now_ms)))
}

/// A running HTTP-TS session of the archive routes: its stream, the link peer (in peer
/// mode), the session.
type LiveSession = (String, Option<String>, Weak<Session>);

/// State of the archive routes, shared by all clones of the [`PlayState`].
#[derive(Debug)]
pub(crate) struct DvrPlay {
    handle: DvrHandle,
    config: ConfigStore,
    /// The viewer sessions of the playlist and segment forms, per stream and protocol (HLS;
    /// DASH for the fMP4 manifests and track files).
    sessions: Mutex<HashMap<(String, SessionProtocol), Arc<ClientSessions>>>,
    limits: Mutex<HashMap<String, (Arc<Semaphore>, usize)>>,
    /// Running clip exports (`settings.dvr.max_exports`).
    exports: Arc<AtomicUsize>,
    /// Running HTTP-TS sessions of the archive routes, with their stream and, for a link
    /// peer, the peer.
    live: Mutex<Vec<LiveSession>>,
    stats: Arc<OutputStats>,
    cancel: CancellationToken,
    sweeper: std::sync::Once,
    thumbs: Arc<thumbs::Thumbs>,
    /// Relays catch-up of streams with `dvr.sync.mode: "proxy"` (task 15L.8).
    relay: OnceLock<Arc<crate::link::dvr_proxy::DvrProxy>>,
    /// The TS streams of link peers: a registry of their own that nothing lists, so they are
    /// never viewer sessions.
    peer_sessions: SessionRegistry,
    /// Bytes and chunks sent to link peers.
    peer_stats: Arc<OutputStats>,
    /// Running clip exports per link peer.
    peer_exports: Mutex<HashMap<String, Arc<AtomicUsize>>>,
    /// Whether a growing playlist (EVENT, sliding) of a client came from a link upstream:
    /// one source per client for as long as it keeps asking, so the segment names of its
    /// playlist never jump between two archives. Key: stream, file, client.
    sticky: Mutex<HashMap<String, (bool, Instant)>>,
    /// Remuxes recorded segments for the fMP4 forms and the MP4 export (AD-68).
    remuxer: Arc<gammity_dvr::ArchiveRemuxer>,
    /// The common encryption of the fMP4 forms per stream and form (AD-67): one encryptor per
    /// stream, form and DRM setting, so init segments and fragments agree. Key:
    /// `{stream}|dash` or `{stream}|hls`; value: the fingerprint of the setting and the
    /// encryptor.
    drm: Mutex<HashMap<String, (u64, Arc<gammity_segment::cmaf::encrypt::Encryptor>)>>,
}

impl Drop for DvrPlay {
    fn drop(&mut self) {
        self.cancel.cancel();
    }
}

fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

impl DvrPlay {
    pub(crate) fn new(handle: DvrHandle, config: ConfigStore) -> Self {
        // Temporary files of progressive MP4 exports a crash left behind.
        let removed = gammity_dvr::sweep_temp(&ts::export_tmp_dir(&config));
        if removed > 0 {
            tracing::info!(removed, "removed leftover temporary files of MP4 exports");
        }
        Self {
            handle,
            config,
            sessions: Mutex::default(),
            limits: Mutex::default(),
            exports: Arc::default(),
            live: Mutex::default(),
            stats: Arc::new(OutputStats::default()),
            cancel: CancellationToken::new(),
            sweeper: std::sync::Once::new(),
            thumbs: Arc::default(),
            relay: OnceLock::new(),
            peer_sessions: SessionRegistry::new(),
            peer_stats: Arc::new(OutputStats::default()),
            peer_exports: Mutex::default(),
            sticky: Mutex::default(),
            remuxer: Arc::default(),
            drm: Mutex::default(),
        }
    }

    /// Whether `stream` has an archive that serves viewers (a `dvr` section that is on; for an
    /// inline stream that records its source, the section of the source part).
    pub(crate) fn has_archive(&self, stream: &str) -> bool {
        archive_stream(&self.config.effective_state(), stream).is_some_and(|(_, d)| d.serves())
    }

    /// The config the routes read.
    pub(super) fn config(&self) -> &ConfigStore {
        &self.config
    }

    /// The catch-up relay, set once.
    pub(crate) fn set_relay(&self, relay: Arc<crate::link::dvr_proxy::DvrProxy>) {
        let _ = self.relay.set(relay);
    }

    /// The relay for a stream whose archive relays from a link upstream what it lacks: in
    /// `proxy` mode, and in `repair` mode until the repair filled a range.
    fn relay_for(&self, dvr: &StreamDvr) -> Option<&Arc<crate::link::dvr_proxy::DvrProxy>> {
        self.relay.get().filter(|_| dvr.falls_back())
    }

    /// The HLS client sessions of the archive of `stream`, created on first use.
    fn sessions_of(
        self: &Arc<Self>,
        registry: &SessionRegistry,
        stream: &str,
        dvr: &StreamDvr,
    ) -> Arc<ClientSessions> {
        self.sessions_for(registry, stream, dvr, SessionProtocol::Hls)
    }

    /// The client sessions of the archive of `stream` for `protocol` (HLS or DASH), created
    /// on first use.
    fn sessions_for(
        self: &Arc<Self>,
        registry: &SessionRegistry,
        stream: &str,
        dvr: &StreamDvr,
        protocol: SessionProtocol,
    ) -> Arc<ClientSessions> {
        self.start_sweeper();
        let mut map = lock(&self.sessions);
        Arc::clone(map.entry((stream.to_owned(), protocol)).or_insert_with(|| {
            Arc::new(ClientSessions::new(
                StreamId::new(stream),
                OutputId::new(DVR_OUTPUT),
                protocol,
                dvr.segment_s,
                self.cancel.child_token(),
                Arc::clone(&self.stats),
                registry.clone(),
            ))
        }))
    }

    /// Ends idle sessions every second, and every session of a stream that lost its `dvr`
    /// section. Runs while this state lives.
    fn start_sweeper(self: &Arc<Self>) {
        self.sweeper.call_once(|| {
            let Ok(rt) = tokio::runtime::Handle::try_current() else {
                return;
            };
            let weak: Weak<Self> = Arc::downgrade(self);
            let cancel = self.cancel.clone();
            rt.spawn(async move {
                let mut tick = tokio::time::interval(Duration::from_secs(1));
                tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
                loop {
                    tokio::select! {
                        () = cancel.cancelled() => break,
                        _ = tick.tick() => {}
                    }
                    let Some(this) = weak.upgrade() else { break };
                    this.sweep(Instant::now());
                }
            });
        });
    }

    fn sweep(&self, now: Instant) {
        let effective = self.config.effective_state();
        // Whether `stream` still has an archive to serve. Sessions are kept under the name
        // the archive is served as: an inline stream with `transcode.record: "source"` has
        // its `dvr` section on its source part, not on the stream (see `archive_stream`).
        let has_dvr = |stream: &str| archive_stream(&effective, stream).is_some();
        lock(&self.sticky).retain(|_, (_, at)| now.saturating_duration_since(*at) < STICKY_FOR);
        self.peer_exports
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .retain(|_, n| {
                Arc::strong_count(n) > 1 || n.load(std::sync::atomic::Ordering::Acquire) > 0
            });
        let all: Vec<((String, SessionProtocol), Arc<ClientSessions>)> = lock(&self.sessions)
            .iter()
            .map(|(k, v)| (k.clone(), Arc::clone(v)))
            .collect();
        let mut gone = Vec::new();
        for (key, sessions) in all {
            if has_dvr(&key.0) {
                sessions.expire(now);
            } else {
                sessions.close_all();
                gone.push(key);
            }
        }
        if !gone.is_empty() {
            let mut map = lock(&self.sessions);
            for key in gone {
                map.remove(&key);
            }
            let mut drm = lock(&self.drm);
            drm.retain(|slot, _| {
                let stream = slot.split_once('|').map_or(slot.as_str(), |(s, _)| s);
                has_dvr(stream)
            });
        }
        self.close_orphans(has_dvr);
        lock(&self.limits)
            .retain(|_, (s, cap)| Arc::strong_count(s) > 1 || s.available_permits() < *cap);
    }

    /// A permit for one more archive request of `client` (of the link peer, in peer mode),
    /// or `None` when it has [`MAX_PER_CLIENT`] running ([`MAX_PER_CLUSTER_NODE`] for another
    /// node of the cluster, which aggregates the viewers of its own).
    fn permit(&self, client: &SegmentClient, mode: Mode<'_>) -> Option<OwnedSemaphorePermit> {
        let key = client_key(client, mode);
        let cap = match mode.peer() {
            Some(peer)
                if self
                    .config
                    .effective()
                    .cluster
                    .as_ref()
                    .is_some_and(|c| crate::cluster::link_keys::is_other_node(c, peer)) =>
            {
                MAX_PER_CLUSTER_NODE
            }
            _ => MAX_PER_CLIENT,
        };
        let sem = Arc::clone(
            &lock(&self.limits)
                .entry(key)
                .or_insert_with(|| (Arc::new(Semaphore::new(cap)), cap))
                .0,
        );
        sem.try_acquire_owned().ok()
    }
}

/// The key of a client for the per-client limits: its token, else address and
/// `User-Agent`; in peer mode the peer.
fn client_key(client: &SegmentClient, mode: Mode<'_>) -> String {
    match (&client.token, mode.peer()) {
        (_, Some(peer)) => format!("p:{peer}"),
        (Some(t), None) => format!("t:{t}"),
        (None, None) => format!(
            "a:{:?}|{}",
            client.remote.map(|a| a.ip()),
            client.user_agent.as_deref().unwrap_or("")
        ),
    }
}

/// How long a client keeps the source of its growing playlist after its last request.
const STICKY_FOR: Duration = Duration::from_secs(60);
/// Most remembered sources.
const STICKY_CAPACITY: usize = 10_000;

impl DvrPlay {
    /// The source `key` used last, refreshed.
    fn sticky_get(&self, key: &str, now: Instant) -> Option<bool> {
        let mut map = lock(&self.sticky);
        let entry = map.get_mut(key)?;
        if now.saturating_duration_since(entry.1) >= STICKY_FOR {
            map.remove(key);
            return None;
        }
        entry.1 = now;
        Some(entry.0)
    }

    fn sticky_put(&self, key: String, remote: bool, now: Instant) {
        let mut map = lock(&self.sticky);
        if map.len() >= STICKY_CAPACITY {
            map.retain(|_, (_, at)| now.saturating_duration_since(*at) < STICKY_FOR);
            if map.len() >= STICKY_CAPACITY {
                return;
            }
        }
        map.insert(key, (remote, now));
    }
}

/// What the cluster fallback decided for a request.
enum Fallback {
    /// Serve from the local archive (it has the range, there is no cluster, no node holds the
    /// range, or the fallback is off).
    Local,
    /// Answer this (a redirect to a node that holds the range).
    Answer(Box<Response>),
    /// Relay from these nodes, best first.
    Relay(Vec<String>),
}

/// The query parameter that marks a request a node already redirected (`_r=1`).
const REDIRECT_MARK: &str = "_r=1";

/// Whether the query string of a request carries the redirect mark.
fn redirected(uri: &Uri) -> bool {
    uri.query()
        .is_some_and(|q| q.split('&').any(|p| p == REDIRECT_MARK))
}

/// The redirect target on `play_url`: the canonical path `/dvr/{stream}/{file}`, the file name
/// rendered again from its parsed values (nothing of the request path is copied, so the
/// Flussonic alias lands on the canonical route), the query of the request as it came in and
/// the mark. `None` when the result is not a header value.
fn redirect_location(play_url: &str, stream: &str, name: &str, uri: &Uri) -> Option<HeaderValue> {
    let mut location = String::from(play_url.trim_end_matches('/'));
    location.push_str(DVR_PREFIX);
    location.push_str(stream);
    location.push('/');
    location.push_str(name);
    location.push('?');
    if let Some(query) = uri.query().filter(|q| !q.is_empty()) {
        location.push_str(query);
        location.push('&');
    }
    location.push_str(REDIRECT_MARK);
    HeaderValue::from_str(&location).ok()
}

impl DvrPlay {
    /// Whether this node is in a cluster (the link relay knows the cluster service).
    fn in_cluster(&self) -> bool {
        self.relay.get().is_some_and(|r| r.cluster().is_some())
    }

    /// Task 15.11 (AD-54): for a request the local archive cannot answer, looks in the DVR
    /// range tables of the cluster for nodes that hold the range and, per the fallback of this
    /// node (`nodes::policy::fallback_for`: its `dvr.fallback`, else `cluster.dvr_fallback`),
    /// redirects to one (`302` to its `play_url`, same path and query,
    /// marked `_r=1`; a marked request is never redirected again), relays from them, or does
    /// nothing. The lookup reads the cluster view only: no I/O, O(nodes). Outside a cluster
    /// this is always [`Fallback::Local`].
    async fn cluster_fallback(
        &self,
        stream: &Stream,
        stream_dvr: &StreamDvr,
        file: DvrFile,
        reader: Option<&ArchiveReader>,
        client: &SegmentClient,
        uri: &Uri,
    ) -> io::Result<Fallback> {
        use gammity_config::model::DvrFallback;
        if matches!(
            file,
            DvrFile::Key { .. }
                | DvrFile::Status
                | DvrFile::StatusFlussonic
                | DvrFile::Programme { .. }
        ) {
            return Ok(Fallback::Local);
        }
        let Some(cluster) = self.relay.get().and_then(|r| r.cluster()) else {
            return Ok(Fallback::Local);
        };
        // This node's policy, else the cluster's (AD-N16): read per request.
        let mode = {
            let config = self.config.effective();
            let own = config.cluster.as_ref().map_or("", |c| c.id.as_str());
            gammity_config::nodes::policy::fallback_for(
                &config,
                own,
                stream_dvr.encryption.is_some(),
            )
        };
        if mode == DvrFallback::Off {
            return Ok(Fallback::Local);
        }
        // A growing playlist that came from another node keeps coming from one for as long as
        // the client asks, so its segment names never jump between two archives.
        let sticky = (mode == DvrFallback::Proxy && file.growing()).then(|| {
            format!(
                "cluster|{}|{file:?}|{}",
                stream.id,
                client_key(client, Mode::Viewer)
            )
        });
        let now = Instant::now();
        let missing = match sticky.as_deref().and_then(|k| self.sticky_get(k, now)) {
            Some(remote) => remote,
            None => !proxy::local_covers(file, reader, stream_dvr).await?,
        };
        if let Some(key) = sticky {
            self.sticky_put(key, missing, now);
        }
        if !missing {
            return Ok(Fallback::Local);
        }
        let Some(window) = proxy::window(file, now_ms()) else {
            return Ok(Fallback::Local);
        };
        let holders = cluster.dvr_holders(&stream.id, window, now_ms());
        if holders.is_empty() {
            return Ok(Fallback::Local);
        }
        Ok(match mode {
            DvrFallback::Proxy => Fallback::Relay(holders.into_iter().map(|h| h.id).collect()),
            DvrFallback::Redirect => {
                if redirected(uri) {
                    // Another node sent the viewer here: never on again.
                    return Ok(Fallback::Local);
                }
                // Only a configured `play_url` is a target.
                let Some(location) = proxy::render(file)
                    .zip(holders.iter().find_map(|h| h.play_url.as_deref()))
                    .and_then(|(name, u)| redirect_location(u, &stream.id, &name, uri))
                else {
                    tracing::debug!(stream = %stream.id, "no node that holds the range has a play_url");
                    return Ok(Fallback::Local);
                };
                let mut r = StatusCode::FOUND.into_response();
                let h = r.headers_mut();
                h.insert(header::LOCATION, location);
                h.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
                Fallback::Answer(Box::new(r))
            }
            DvrFallback::Off => Fallback::Local,
        })
    }
}

fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| i64::try_from(d.as_millis()).unwrap_or(i64::MAX))
}

fn plain(status: StatusCode, text: &'static str) -> Response {
    let mut r = (status, text).into_response();
    r.headers_mut()
        .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    r
}

/// Serves `uri` if it is an archive path. Returns `None` when it is not (or when it is the
/// Flussonic alias of a stream without an archive).
pub(super) async fn serve(
    state: &PlayState,
    method: &Method,
    uri: &Uri,
    headers: &HeaderMap,
    peer: Option<SocketAddr>,
) -> Option<Response> {
    let dvr = state.dvr.as_ref()?;
    let path = uri.path();
    let effective = dvr.config.effective_state();
    let config = &effective.config;
    // `/{stream}/preview.jpg`: Flussonic's live picture. It is no archive file (the stream
    // needs no `dvr`), so it is answered by the preview route of the stream.
    if config.settings.dvr.flussonic_urls
        && let Some(stream) = live_preview_stream(path)
        && config.stream(stream).is_some()
    {
        return Some(super::preview::serve_stream(state, stream, method, uri, headers, peer).await);
    }
    let Some(target) = parse_path(path, config.settings.dvr.flussonic_urls) else {
        return path
            .starts_with(DVR_PREFIX)
            .then(|| with_cors(state, plain(StatusCode::NOT_FOUND, "no such file\n")));
    };
    let Some((stream, stream_dvr)) = archive_stream(&effective, target.stream) else {
        return target
            .canonical
            .then(|| with_cors(state, plain(StatusCode::NOT_FOUND, "no such stream\n")));
    };
    Some(with_cors(
        state,
        serve_file(
            state,
            dvr,
            &stream,
            stream_dvr,
            target.file.with_query(uri.query()),
            method,
            uri,
            headers,
            peer,
            Mode::Viewer,
        )
        .await,
    ))
}

/// The stream archive path `id` names and the `dvr` its archive is recorded with.
///
/// A stream transcoded inline (AD-75) is served as one stream whatever part records: with
/// `transcode.record: "source"` the `dvr` is that of its source part. The stream it is served
/// as then carries the outputs of every part, so a DRM output on any rendition (or on the
/// source) protects the archive (`drm_protected`), as it does for a stream of its own.
fn archive_stream<'c>(
    effective: &'c gammity_config::Effective,
    id: &str,
) -> Option<(std::borrow::Cow<'c, Stream>, &'c StreamDvr)> {
    let config = &effective.config;
    let stream = config.stream(id)?;
    let Some(parts) = effective.inline.stream(id) else {
        return stream
            .dvr
            .as_ref()
            .map(|d| (std::borrow::Cow::Borrowed(stream), d));
    };
    let dvr = stream
        .dvr
        .as_ref()
        .or_else(|| config.stream(&parts.source).and_then(|s| s.dvr.as_ref()))?;
    let mut whole = stream.clone();
    for part in parts.parts().into_iter().skip(1) {
        if let Some(p) = config.stream(part) {
            whole.outputs.extend(p.outputs.iter().cloned());
        }
    }
    Some((std::borrow::Cow::Owned(whole), dvr))
}

/// A client without anything of a viewer: what peer mode runs with.
fn peer_client() -> SegmentClient {
    SegmentClient {
        remote: None,
        user_agent: None,
        user: None,
        admission: None,
        token: None,
        query: Vec::new(),
        raw_query: None,
    }
}

impl PlayState {
    /// Serves archive file `file` of stream `stream` to the verified link peer `peer`
    /// (`GET /link/v1/streams/{id}/dvr/<file>`, task 15L.8) in peer mode: no access gate,
    /// no viewer session, never encrypted, no key route; the limits stay, counted per peer. The
    /// caller has checked the peer's grant and share. `hops` is the link hop count of the
    /// request, `max_streams` the most timeshift streams the peer may run at once.
    #[allow(clippy::too_many_arguments)]
    pub async fn serve_dvr_peer(
        &self,
        stream: &str,
        file: &str,
        peer: &str,
        hops: u32,
        max_streams: u32,
        method: &Method,
        headers: &HeaderMap,
    ) -> Response {
        let Some(dvr) = self.dvr.as_ref() else {
            return plain(StatusCode::NOT_FOUND, "no such file\n");
        };
        let effective = dvr.config.effective_state();
        let Some((s, stream_dvr)) = archive_stream(&effective, stream).filter(|(_, d)| d.serves())
        else {
            return plain(StatusCode::NOT_FOUND, "no such stream\n");
        };
        // Strictly the AD-19 and 16.9 names; never a key: a peer gets clear segments only.
        let Some(file) = parse_file(file).filter(|f| !matches!(f, DvrFile::Key { .. })) else {
            return plain(StatusCode::NOT_FOUND, "no such file\n");
        };
        serve_file(
            self,
            dvr,
            &s,
            stream_dvr,
            file,
            method,
            &Uri::from_static("/"),
            headers,
            None,
            Mode::Peer {
                peer,
                hops,
                max_streams,
            },
        )
        .await
    }

    /// Relays the catch-up of streams with `dvr.sync.mode: "proxy"` through `relay`
    /// (task 15L.8). Needs [`PlayState::with_dvr`] first.
    #[must_use]
    pub fn with_dvr_relay(self, relay: Arc<crate::link::dvr_proxy::DvrProxy>) -> Self {
        if let Some(dvr) = &self.dvr {
            dvr.set_relay(relay);
        }
        self
    }

    /// Ends the catch-up TS streams of link peers for which `revoked(peer, stream)` holds;
    /// returns how many.
    pub fn close_dvr_peer_streams(&self, revoked: impl Fn(&str, &str) -> bool) -> usize {
        self.dvr
            .as_ref()
            .map_or(0, |dvr| dvr.close_peer_streams(revoked))
    }
}

#[allow(clippy::too_many_arguments)]
async fn serve_file(
    state: &PlayState,
    dvr: &Arc<DvrPlay>,
    stream: &Stream,
    stream_dvr: &StreamDvr,
    file: DvrFile,
    method: &Method,
    uri: &Uri,
    headers: &HeaderMap,
    peer: Option<SocketAddr>,
    mode: Mode<'_>,
) -> Response {
    if method == Method::OPTIONS {
        let mut r = StatusCode::NO_CONTENT.into_response();
        let h = r.headers_mut();
        h.insert(
            header::ACCESS_CONTROL_ALLOW_METHODS,
            HeaderValue::from_static("GET, HEAD, OPTIONS"),
        );
        h.insert(
            header::ACCESS_CONTROL_ALLOW_HEADERS,
            HeaderValue::from_static("range"),
        );
        h.insert(
            header::ACCESS_CONTROL_MAX_AGE,
            HeaderValue::from_static("86400"),
        );
        return r;
    }
    let head = method == Method::HEAD;
    if method != Method::GET && !head {
        let mut r = (StatusCode::METHOD_NOT_ALLOWED, "method not allowed\n").into_response();
        r.headers_mut().insert(
            header::ALLOW,
            HeaderValue::from_static("GET, HEAD, OPTIONS"),
        );
        return r;
    }
    // `?tracks=` / `?alang=` (task 16.10) work on the HLS-TS playlists and segments; every other
    // form refuses a selection instead of delivering everything.
    if mode == Mode::Viewer {
        match gammity_output::tracks::parse_query(uri.query()) {
            Err(e) => return super::bad_tracks(&e),
            Ok(selection)
                if !selection.is_empty()
                    && !matches!(
                        file,
                        DvrFile::Vod { .. }
                            | DvrFile::Event { .. }
                            | DvrFile::Sliding { .. }
                            | DvrFile::Segment { .. }
                    ) =>
            {
                return plain(
                    StatusCode::BAD_REQUEST,
                    "tracks selection works on the HLS playlists and segments of the archive only\n",
                );
            }
            Ok(_) => {}
        }
    }
    let stream_id = StreamId::new(stream.id.as_str());
    // The HTTP-TS forms are admitted like a live HTTP-TS client (a `HEAD` opens nothing).
    let is_ts = file.is_ts_stream();
    // A programme redirect plays nothing itself: it is admitted for the protocol of the file it
    // points to, as a probe, and the redirect target is admitted again when it is fetched.
    let programme = match file {
        DvrFile::Programme { at_s, form } => Some((at_s, form)),
        _ => None,
    };
    let client = match mode {
        Mode::Viewer => match admit_probe(
            state,
            uri,
            headers,
            peer,
            &stream_id,
            &OutputId::new(DVR_OUTPUT),
            match programme {
                Some((_, ProgrammeForm::Ts | ProgrammeForm::Mp4)) => AccessProtocol::HttpTs,
                Some((_, ProgrammeForm::Playlist)) => AccessProtocol::Hls,
                None => file.access_protocol(),
            },
            (is_ts && head) || programme.is_some(),
        )
        .await
        {
            Ok(client) => client,
            Err(response) => return *response,
        },
        // The peer's grant was checked by the link route.
        Mode::Peer { .. } => peer_client(),
    };
    // The clear forms of a stream that an output protects with DRM (local or relayed): only
    // with `dvr.allow_clear`. A link peer protects (or refuses) what it gets itself.
    let clear = match file {
        DvrFile::Segment { .. }
        | DvrFile::Vod { .. }
        | DvrFile::Event { .. }
        | DvrFile::Sliding { .. } => stream_dvr.encryption.is_none(),
        DvrFile::TsAbs { .. }
        | DvrFile::TsRel { .. }
        | DvrFile::Export { .. }
        | DvrFile::Mp4 { .. } => true,
        _ => false,
    };
    if mode == Mode::Viewer && clear && !stream_dvr.allow_clear && fmp4::has_drm_output(stream) {
        return fmp4::drm_protected();
    }
    let Some(permit) = dvr.permit(&client, mode) else {
        let mut r = plain(StatusCode::SERVICE_UNAVAILABLE, "too many requests\n");
        r.headers_mut()
            .insert(header::RETRY_AFTER, HeaderValue::from_static("1"));
        return r;
    };
    let relay = dvr.relay_for(stream_dvr);
    let manager = dvr.handle.get();
    // A delivery node of a cluster (nothing recorded here) may answer without a manager; a
    // stream that records here waits for it.
    if manager.is_none() && relay.is_none() && (stream_dvr.records() || !dvr.in_cluster()) {
        let mut r = plain(
            StatusCode::SERVICE_UNAVAILABLE,
            "the archive is not ready\n",
        );
        r.headers_mut()
            .insert(header::RETRY_AFTER, HeaderValue::from_static("5"));
        return r;
    }
    let reader = manager.as_ref().and_then(|m| m.reader(&stream.id));
    if matches!(file, DvrFile::Status | DvrFile::StatusFlussonic) {
        let mut remote = relay.map(|r| r.remote(&stream.id));
        // The ranges of the other nodes of a cluster that answer catch-up for this node.
        if mode == Mode::Viewer
            && let Some(proxy) = dvr.relay.get()
        {
            let cluster = proxy.cluster_ranges(&stream.id);
            if !cluster.is_empty() {
                remote
                    .get_or_insert_with(Default::default)
                    .ranges
                    .extend(cluster);
            }
        }
        let local_state = manager.as_ref().and_then(|m| m.state(&stream.id));
        let shape = if file == DvrFile::StatusFlussonic {
            ts::StatusShape::Flussonic
        } else {
            ts::StatusShape::Gammity
        };
        return ts::status(
            &stream.id,
            reader.as_ref(),
            local_state,
            remote,
            head,
            shape,
        )
        .await
        .unwrap_or_else(|e| {
            tracing::warn!(stream = %stream.id, error = %e, "reading the DVR archive failed");
            plain(StatusCode::INTERNAL_SERVER_ERROR, "archive read failed\n")
        });
    }
    if let Some((at_s, form)) = programme {
        // The ranges of the local archive and, for a stream that relays from link upstreams,
        // those of the upstreams.
        let ranges = match &reader {
            Some(r) => r.ranges_async().await,
            None => Ok(Vec::new()),
        };
        return match ranges {
            Ok(mut ranges) => {
                if let Some(relay) = relay {
                    ranges.extend(relay.remote(&stream.id).ranges.iter().map(|&(a, b)| {
                        gammity_dvr::TimeRange {
                            start_ms: a,
                            end_ms: b,
                        }
                    }));
                }
                // The other nodes of a cluster that answer catch-up for this node (15.11).
                if mode == Mode::Viewer
                    && let Some(relay) = dvr.relay.get()
                {
                    ranges.extend(relay.cluster_ranges(&stream.id).into_iter().map(|(a, b)| {
                        gammity_dvr::TimeRange {
                            start_ms: a,
                            end_ms: b,
                        }
                    }));
                }
                programme_redirect(state, stream, stream_dvr, ranges, at_s, form, uri)
            }
            Err(e) => {
                tracing::warn!(stream = %stream.id, error = %e, "reading the DVR archive failed");
                plain(StatusCode::INTERNAL_SERVER_ERROR, "archive read failed\n")
            }
        };
    }
    if let Some(relay) = relay
        && !matches!(file, DvrFile::Key { .. })
    {
        let remote = relay.remote(&stream.id);
        // A growing playlist keeps the source it started with, for as long as the client asks.
        let sticky = file
            .growing()
            .then(|| format!("{}|{file:?}|{}", stream.id, client_key(&client, mode)));
        let now = Instant::now();
        let decided = match sticky.as_deref().and_then(|k| dvr.sticky_get(k, now)) {
            Some(remote) => Ok(remote),
            None => proxy::wants_remote(file, reader.as_ref(), &remote.ranges, stream_dvr).await,
        };
        if let (Some(key), Ok(remote)) = (sticky, &decided) {
            dvr.sticky_put(key, *remote, now);
        }
        match decided {
            Ok(true) => {
                let request = proxy::ProxyRequest {
                    state,
                    dvr,
                    stream: &stream.id,
                    stream_dvr,
                    client,
                    permit,
                    head,
                    mode,
                    uri,
                    headers,
                    via: None,
                };
                return request.serve(relay, file).await;
            }
            Ok(false) => {}
            Err(e) => {
                tracing::warn!(stream = %stream.id, error = %e, "reading the DVR archive failed");
                return plain(StatusCode::INTERNAL_SERVER_ERROR, "archive read failed\n");
            }
        }
    }
    // A range the local archive lacks and another node of the cluster holds (task 15.11): only
    // for viewers, a link peer is never sent on to a third node.
    if mode == Mode::Viewer {
        match dvr
            .cluster_fallback(stream, stream_dvr, file, reader.as_ref(), &client, uri)
            .await
        {
            Ok(Fallback::Local) => {}
            Ok(Fallback::Answer(r)) => return *r,
            Ok(Fallback::Relay(nodes)) => {
                if let Some(relay) = dvr.relay.get() {
                    let request = proxy::ProxyRequest {
                        state,
                        dvr,
                        stream: &stream.id,
                        stream_dvr,
                        client,
                        permit,
                        head,
                        mode,
                        uri,
                        headers,
                        via: Some(&nodes),
                    };
                    return request.serve(relay, file).await;
                }
            }
            Err(e) => {
                tracing::warn!(stream = %stream.id, error = %e, "reading the DVR archive failed");
                return plain(StatusCode::INTERNAL_SERVER_ERROR, "archive read failed\n");
            }
        }
    }
    let Some(reader) = reader else {
        return plain(StatusCode::NOT_FOUND, "nothing recorded\n");
    };
    if is_ts {
        let request = ts::TsRequest {
            state,
            dvr,
            stream: &stream.id,
            stream_dvr,
            client,
            permit,
            head,
            peer: mode.peer(),
            max_streams: match mode {
                Mode::Peer { max_streams, .. } => max_streams,
                Mode::Viewer => u32::MAX,
            },
        };
        return request.serve(reader, file).await.unwrap_or_else(|e| {
            tracing::warn!(stream = %stream.id, error = %e, "reading the DVR archive failed");
            plain(StatusCode::INTERNAL_SERVER_ERROR, "archive read failed\n")
        });
    }
    if file.is_fmp4() {
        let request = fmp4::Fmp4Request {
            state,
            dvr,
            stream,
            stream_dvr,
            reader: &reader,
            client,
            head,
            peer: mode.peer().is_some(),
        };
        return request.serve(file).await.unwrap_or_else(|e| {
            tracing::warn!(stream = %stream.id, error = %e, "reading the DVR archive failed");
            plain(StatusCode::INTERNAL_SERVER_ERROR, "archive read failed\n")
        });
    }
    let sessions = dvr.sessions_of(state.registry.sessions(), &stream.id, stream_dvr);
    let req = Request {
        state,
        stream: &stream.id,
        dvr: stream_dvr,
        reader: &reader,
        sessions: &sessions,
        head,
        peer: mode.peer().is_some(),
    };
    let result = match file {
        DvrFile::Vod { from_s, duration_s } => req.vod(client, from_s, duration_s).await,
        DvrFile::Event { from_s } => req.event(client, from_s).await,
        DvrFile::Sliding { delay_s } => req.sliding(client, delay_s).await,
        DvrFile::Segment { start_ms } => req.segment(client, start_ms).await,
        DvrFile::Key { period } => req.key(&client, period).await,
        DvrFile::Thumb(file) => thumbs::serve(&req, dvr, &client, file, uri, headers).await,
        // Handled above.
        DvrFile::TsAbs { .. }
        | DvrFile::TsRel { .. }
        | DvrFile::Export { .. }
        | DvrFile::Mp4 { .. }
        | DvrFile::Dash(_)
        | DvrFile::Fmp4Master(_)
        | DvrFile::Fmp4Media { .. }
        | DvrFile::Init { .. }
        | DvrFile::Fragment { .. }
        | DvrFile::Programme { .. }
        | DvrFile::Status
        | DvrFile::StatusFlussonic => Ok(plain(StatusCode::NOT_FOUND, "no such file\n")),
    };
    result.unwrap_or_else(|e| {
        tracing::warn!(stream = %stream.id, error = %e, "reading the DVR archive failed");
        plain(StatusCode::INTERNAL_SERVER_ERROR, "archive read failed\n")
    })
}

/// `programme-{unix}.m3u8` and `programme-{unix}.ts` (AD-21): `302` to the VOD playlist or the
/// clip download of the guide programme on air at `at_s`, with the padding of
/// `streams[].dvr.epg_padding_s` and the query string of the request (so a token survives).
/// `404` when the stream has no guide, the guide has no programme at that time, or none of it is
/// recorded.
fn programme_redirect(
    state: &PlayState,
    stream: &Stream,
    stream_dvr: &StreamDvr,
    ranges: Vec<gammity_dvr::TimeRange>,
    at_s: i64,
    form: ProgrammeForm,
    uri: &Uri,
) -> Response {
    let Some(snapshot) = state
        .epg
        .as_ref()
        .and_then(|store| dvr_programmes::channel_of(store, stream))
    else {
        return plain(StatusCode::NOT_FOUND, "no guide for this stream\n");
    };
    let Some(programme) = snapshot.now_next(at_s).now else {
        return plain(StatusCode::NOT_FOUND, "no programme at that time\n");
    };
    let ranges = dvr_programmes::merge_ranges(ranges);
    if dvr_programmes::covered_ms(&ranges, programme.start * 1000, programme.stop * 1000) <= 0 {
        return plain(
            StatusCode::NOT_FOUND,
            "nothing recorded for this programme\n",
        );
    }
    let range = dvr_programmes::catchup_range(
        &programme,
        dvr_programmes::Padding::of(stream_dvr),
        stream_dvr.max_clip_h,
    );
    let file = match form {
        ProgrammeForm::Ts => dvr_programmes::clip_file(range),
        ProgrammeForm::Mp4 => dvr_programmes::mp4_file(range),
        ProgrammeForm::Playlist => dvr_programmes::vod_file(range),
    };
    // The directory the request came in at (`/dvr/{stream}/` or the Flussonic `/{stream}/`).
    let path = uri.path();
    let dir = path.rfind('/').map_or("/", |i| &path[..=i]);
    let mut location = format!("{dir}{file}");
    if let Some(query) = uri.query().filter(|q| !q.is_empty()) {
        location.push('?');
        location.push_str(query);
    }
    let Ok(location) = HeaderValue::from_str(&location) else {
        return plain(StatusCode::BAD_REQUEST, "bad query\n");
    };
    let mut r = StatusCode::FOUND.into_response();
    let h = r.headers_mut();
    h.insert(header::LOCATION, location);
    h.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    r
}

/// One admitted archive request.
struct Request<'a> {
    state: &'a PlayState,
    stream: &'a str,
    dvr: &'a StreamDvr,
    reader: &'a ArchiveReader,
    sessions: &'a Arc<ClientSessions>,
    head: bool,
    /// Peer mode: no viewer session, never encrypted.
    peer: bool,
}

impl Request<'_> {
    /// The encryption of the archive, unless in peer mode (a peer gets clear segments).
    fn encryption(&self) -> Option<&gammity_config::model::HlsEncryption> {
        self.dvr.encryption.as_ref().filter(|_| !self.peer)
    }

    /// Opens or continues the viewer's session; `Err` is the answer for a closed one. In peer
    /// mode there is none (`Ok(None)`).
    fn touch(&self, client: SegmentClient) -> Result<Option<Arc<Session>>, Box<Response>> {
        if self.peer {
            return Ok(None);
        }
        match self.sessions.touch(client) {
            Some(session) => Ok(Some(session)),
            None => Err(Box::new(
                (StatusCode::FORBIDDEN, "session closed\n").into_response(),
            )),
        }
    }

    async fn vod(
        &self,
        client: SegmentClient,
        from_s: i64,
        duration_s: i64,
    ) -> io::Result<Response> {
        if duration_s > i64::from(self.dvr.max_clip_h) * 3600 {
            return Ok(plain(
                StatusCode::BAD_REQUEST,
                "the range is longer than max_clip_h\n",
            ));
        }
        let from_ms = from_s * 1000;
        let metas = self
            .reader
            .segments_async(from_ms, from_ms + duration_s * 1000)
            .await?;
        self.playlist(client, ArchivePlaylistKind::Vod, &metas, 0)
    }

    async fn event(&self, client: SegmentClient, from_s: i64) -> io::Result<Response> {
        let from_ms = from_s * 1000;
        if from_ms < now_ms() - i64::from(self.dvr.max_event_h) * 3_600_000 {
            return Ok(plain(
                StatusCode::BAD_REQUEST,
                "the start is older than max_event_h\n",
            ));
        }
        let metas = self.reader.segments_async(from_ms, i64::MAX).await?;
        self.playlist(client, ArchivePlaylistKind::Event, &metas, 0)
    }

    async fn sliding(&self, client: SegmentClient, delay_s: i64) -> io::Result<Response> {
        let end = now_ms() - delay_s * 1000;
        // Segments end at keyframes and may be longer than `segment_s`: look back generously.
        let lookback = i64::from(self.dvr.segment_s.max(1)) * 3000 * SLIDING_WINDOW as i64;
        let mut metas = self
            .reader
            .segments_async(end - lookback.max(60_000), end)
            .await?;
        metas.retain(|m| m.start_ms <= end);
        let skip = metas.len().saturating_sub(SLIDING_WINDOW);
        metas.drain(..skip);
        let before = match metas.first() {
            Some(first) => {
                self.reader
                    .discontinuities_before_async(first.start_ms)
                    .await?
            }
            None => 0,
        };
        self.playlist(client, ArchivePlaylistKind::Sliding, &metas, before)
    }

    fn playlist(
        &self,
        client: SegmentClient,
        kind: ArchivePlaylistKind,
        metas: &[SegmentMeta],
        discontinuity_sequence: u64,
    ) -> io::Result<Response> {
        let Some(first) = metas.first() else {
            return Ok(plain(
                StatusCode::NOT_FOUND,
                "nothing recorded in this range\n",
            ));
        };
        let deriver = match self.encryption() {
            Some(_) => match self.state.registry.hls_keys().deriver() {
                Ok(d) => Some(d),
                Err(e) => {
                    tracing::warn!(stream = %self.stream, error = %e, "DVR encryption has no key secret");
                    return Ok(plain(
                        StatusCode::SERVICE_UNAVAILABLE,
                        "encryption keys unavailable\n",
                    ));
                }
            },
            None => None,
        };
        let rotate_s = self.encryption().map_or(0, |e| e.rotate_s);
        let segments: Vec<ArchiveSegment> = metas
            .iter()
            .map(|m| ArchiveSegment {
                start_ms: m.start_ms,
                duration_90k: m.duration_90k,
                discontinuity: m.discontinuity || m.gap_before,
                key: deriver.as_ref().map(|d| ArchiveKey {
                    period: period_of(start_s(m.start_ms), rotate_s),
                    iv: d.dvr_iv(self.stream, start_ms_u64(m.start_ms)),
                }),
            })
            .collect();
        let suffix = client.uri_suffix();
        let text = render_archive(&ArchivePlaylist {
            kind,
            media_sequence: first.sequence,
            discontinuity_sequence,
            segments: &segments,
            uri_suffix: &suffix,
        });
        let session = match self.touch(client) {
            Ok(s) => s,
            Err(r) => return Ok(*r),
        };
        let len = text.len();
        if !self.head
            && let Some(session) = &session
        {
            self.sessions.sent(session, len);
        }
        let mut r = Response::new(if self.head {
            Body::empty()
        } else {
            Body::from(text)
        });
        let h = r.headers_mut();
        h.insert(
            header::CONTENT_TYPE,
            HeaderValue::from_static("application/vnd.apple.mpegurl"),
        );
        h.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-cache"));
        h.insert(header::CONTENT_LENGTH, HeaderValue::from(len));
        Ok(r)
    }

    async fn segment(&self, client: SegmentClient, start_ms: i64) -> io::Result<Response> {
        let Some(meta) = self.reader.segment_at_async(start_ms).await? else {
            return Ok(plain(StatusCode::NOT_FOUND, "no such segment\n"));
        };
        // `?tracks=` / `?alang=` (task 16.10): the segment carries only the chosen streams.
        let tracks = match gammity_output::tracks::parse_query(client.raw_query.as_deref()) {
            Ok(selection) => selection.filter(),
            Err(e) => return Ok(super::bad_tracks(&e)),
        };
        if let Some(filter) = tracks {
            if self.encryption().is_some() {
                return Ok(plain(
                    StatusCode::BAD_REQUEST,
                    "tracks cannot be combined with the encryption of this archive\n",
                ));
            }
            let Some(data) = self.reader.read_async(meta).await? else {
                return Ok(plain(StatusCode::NOT_FOUND, "no such segment\n"));
            };
            let parts = gammity_output::tracks::filter_segment(&[data], &filter, &[]);
            let len = gammity_output::tracks::total_len(&parts);
            let session = match self.touch(client) {
                Ok(s) => s,
                Err(r) => return Ok(*r),
            };
            let body = if self.head {
                Body::empty()
            } else {
                if let Some(session) = &session {
                    self.sessions.sent(session, len);
                }
                Body::from(parts.into_iter().next().unwrap_or_default())
            };
            let mut r = Response::new(body);
            let h = r.headers_mut();
            h.insert(header::CONTENT_TYPE, HeaderValue::from_static("video/mp2t"));
            h.insert(
                header::CACHE_CONTROL,
                HeaderValue::from_static(SEGMENT_CACHE),
            );
            h.insert(header::CONTENT_LENGTH, HeaderValue::from(len));
            return Ok(r);
        }
        let encrypted = match self.encryption() {
            Some(enc) => {
                let deriver = match self.state.registry.hls_keys().deriver() {
                    Ok(d) => d,
                    Err(_) => {
                        return Ok(plain(
                            StatusCode::SERVICE_UNAVAILABLE,
                            "encryption keys unavailable\n",
                        ));
                    }
                };
                let Some(data) = self.reader.read_async(meta).await? else {
                    return Ok(plain(StatusCode::NOT_FOUND, "no such segment\n"));
                };
                let period = period_of(start_s(meta.start_ms), enc.rotate_s);
                let key = deriver.key(self.stream, DVR_OUTPUT, period);
                let iv = deriver.dvr_iv(self.stream, start_ms_u64(meta.start_ms));
                Some(encrypt_segment(&key, &iv, &[data]))
            }
            None => None,
        };
        let session = match self.touch(client) {
            Ok(s) => s,
            Err(r) => return Ok(*r),
        };
        let len = encrypted.as_ref().map_or(meta.len as usize, Bytes::len);
        let body = if self.head {
            Body::empty()
        } else {
            if let Some(session) = &session {
                self.sessions.sent(session, len);
            }
            match encrypted {
                Some(data) => Body::from(data),
                None => Body::from_stream(Chunks(self.reader.stream(
                    meta.start_ms,
                    meta.start_ms,
                    CHUNK,
                ))),
            }
        };
        let mut r = Response::new(body);
        let h = r.headers_mut();
        h.insert(header::CONTENT_TYPE, HeaderValue::from_static("video/mp2t"));
        // A segment's name is its start time: the content behind it never changes.
        h.insert(
            header::CACHE_CONTROL,
            HeaderValue::from_static(SEGMENT_CACHE),
        );
        h.insert(header::CONTENT_LENGTH, HeaderValue::from(len));
        Ok(r)
    }

    async fn key(&self, client: &SegmentClient, period: u64) -> io::Result<Response> {
        let Some(enc) = self.encryption() else {
            return Ok(plain(StatusCode::NOT_FOUND, "no such key\n"));
        };
        // Only periods that overlap the recorded range have a key.
        let rotate_ms = i64::from(enc.rotate_s) * 1000;
        let (from, to) = if rotate_ms == 0 {
            if period != 0 {
                return Ok(plain(StatusCode::NOT_FOUND, "no such key\n"));
            }
            (i64::MIN, i64::MAX)
        } else {
            let Some(from) = i64::try_from(period)
                .ok()
                .and_then(|p| p.checked_mul(rotate_ms))
            else {
                return Ok(plain(StatusCode::NOT_FOUND, "no such key\n"));
            };
            (from, from.saturating_add(rotate_ms))
        };
        let ranges = self.reader.ranges_async().await?;
        if !ranges.iter().any(|r| r.start_ms < to && r.end_ms > from) {
            return Ok(plain(StatusCode::NOT_FOUND, "no such key\n"));
        }
        let deriver = match self.state.registry.hls_keys().deriver() {
            Ok(d) => d,
            Err(_) => {
                return Ok(plain(
                    StatusCode::SERVICE_UNAVAILABLE,
                    "encryption keys unavailable\n",
                ));
            }
        };
        let key = deriver.key(self.stream, DVR_OUTPUT, period);
        match self.sessions.touch_existing(client) {
            KnownClient::Closed => {
                return Ok((StatusCode::FORBIDDEN, "session closed\n").into_response());
            }
            KnownClient::Live(session) if !self.head => {
                self.sessions.sent(&session, key.as_bytes().len());
            }
            KnownClient::Live(_) | KnownClient::Unknown => {}
        }
        let mut r = Response::new(if self.head {
            Body::empty()
        } else {
            Body::from(Bytes::copy_from_slice(key.as_bytes()))
        });
        let h = r.headers_mut();
        h.insert(
            header::CONTENT_TYPE,
            HeaderValue::from_static("application/octet-stream"),
        );
        h.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
        h.insert(
            header::CONTENT_LENGTH,
            HeaderValue::from(key.as_bytes().len()),
        );
        Ok(r)
    }
}

fn start_s(start_ms: i64) -> u64 {
    u64::try_from(start_ms.div_euclid(1000)).unwrap_or(0)
}

fn start_ms_u64(start_ms: i64) -> u64 {
    u64::try_from(start_ms).unwrap_or(0)
}

/// A segment streamed from the archive reader.
struct Chunks(mpsc::Receiver<io::Result<Bytes>>);

impl futures_core::Stream for Chunks {
    type Item = io::Result<Bytes>;

    fn poll_next(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        self.0.poll_recv(cx)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn effective(json: &str) -> gammity_config::Effective {
        let file = gammity_config::load_str(json).expect("valid").config;
        gammity_config::Effective::of_file(Arc::new(file))
    }

    /// A stream transcoded inline (AD-75) with a DRM output on one rendition only.
    fn inline(record: &str) -> String {
        format!(
            r#"{{ "version": 1,
              "drm": {{ "providers": [{{ "id": "p", "type": "static",
                  "keys": [{{ "key_id": "0123456789abcdef0123456789abcdef",
                              "key": "00112233445566778899aabbccddeeff" }}] }}] }},
              "streams": [{{ "id": "tv",
                "inputs": [{{ "type": "file", "id": "f", "path": "/a.ts" }}],
                "dvr": {{ "retention_h": 1 }},
                "transcode": {{ "record": "{record}", "renditions": [
                  {{ "id": "hd", "video": {{ "codec": "h264", "height": 720, "bitrate_kbps": 2000 }} }},
                  {{ "id": "sd", "video": {{ "codec": "h264", "height": 360, "bitrate_kbps": 800 }} }}
                ] }},
                "outputs": [
                  {{ "type": "http_ts", "id": "ts" }},
                  {{ "type": "dash", "id": "dash", "rendition": "sd", "drm": {{ "provider": "p" }} }}
                ] }}] }}"#
        )
    }

    #[test]
    fn the_archive_of_an_inline_stream_is_served_for_the_stream_whatever_part_records() {
        for record in ["output", "source"] {
            let e = effective(&inline(record));
            let (stream, dvr) = archive_stream(&e, "tv").expect(record);
            assert_eq!(stream.id, "tv");
            assert_eq!(dvr.retention_h, Some(1));
            // The DRM output of the sd rendition protects the archive of the whole stream.
            assert!(fmp4::has_drm_output(&stream), "record {record}");
            assert!(fmp4::protected(&stream, dvr));
        }
        // A plain stream is served as it is.
        let e = effective(
            r#"{ "version": 1, "streams": [{ "id": "a", "dvr": { "retention_h": 1 },
                "inputs": [{ "type": "file", "id": "f", "path": "/a.ts" }] }] }"#,
        );
        let (stream, _) = archive_stream(&e, "a").unwrap();
        assert!(matches!(stream, std::borrow::Cow::Borrowed(_)));
        assert!(archive_stream(&e, "b").is_none());
    }

    #[test]
    fn every_file_form_parses() {
        assert_eq!(
            parse_file("index-1796040000-120.m3u8"),
            Some(DvrFile::Vod {
                from_s: 1_796_040_000,
                duration_s: 120
            })
        );
        assert_eq!(
            parse_file("archive-1796040000-3600.m3u8"),
            Some(DvrFile::Vod {
                from_s: 1_796_040_000,
                duration_s: 3600
            })
        );
        assert_eq!(
            parse_file("index-1796040000-now.m3u8"),
            Some(DvrFile::Event {
                from_s: 1_796_040_000
            })
        );
        assert_eq!(
            parse_file("timeshift_abs-1796040000.m3u8"),
            Some(DvrFile::Event {
                from_s: 1_796_040_000
            })
        );
        assert_eq!(
            parse_file("timeshift_rel-60.m3u8"),
            Some(DvrFile::Sliding { delay_s: 60 })
        );
        assert_eq!(
            parse_file("timeshift_rel-0.m3u8"),
            Some(DvrFile::Sliding { delay_s: 0 })
        );
        assert_eq!(
            parse_file("1796040000123.ts"),
            Some(DvrFile::Segment {
                start_ms: 1_796_040_000_123
            })
        );
        assert_eq!(
            parse_file("key/498900.key"),
            Some(DvrFile::Key { period: 498_900 })
        );
    }

    #[test]
    fn the_ts_and_status_forms_parse() {
        assert_eq!(
            parse_file("timeshift_abs-1796040000.ts"),
            Some(DvrFile::TsAbs {
                from_s: 1_796_040_000
            })
        );
        assert_eq!(
            parse_file("timeshift_rel-120.ts"),
            Some(DvrFile::TsRel { delay_s: 120 })
        );
        assert_eq!(
            parse_file("timeshift_rel-0.ts"),
            Some(DvrFile::TsRel { delay_s: 0 })
        );
        assert_eq!(
            parse_file("archive-1796040000-300.ts"),
            Some(DvrFile::Export {
                from_s: 1_796_040_000,
                duration_s: 300
            })
        );
        assert_eq!(parse_file("recording_status.json"), Some(DvrFile::Status));
        for f in [
            "timeshift_abs-1796040000.ts",
            "timeshift_rel-5.ts",
            "archive-1796040000-300.ts",
        ] {
            assert!(parse_file(f).unwrap().is_ts_stream(), "{f}");
        }
        assert!(!parse_file("recording_status.json").unwrap().is_ts_stream());
        assert!(!parse_file("1796040000123.ts").unwrap().is_ts_stream());
        let p = parse_path("/news/recording_status.json", true).unwrap();
        assert_eq!(
            (p.stream, p.file, p.canonical),
            ("news", DvrFile::StatusFlussonic, false)
        );
        assert_eq!(parse_path("/news/recording_status.json", false), None);
        let p = parse_path("/dvr/news/archive-1796040000-60.ts", false).unwrap();
        assert!(p.canonical);
    }

    #[test]
    fn programme_forms_parse() {
        assert_eq!(
            parse_file("programme-1796040000.m3u8"),
            Some(DvrFile::Programme {
                at_s: 1_796_040_000,
                form: ProgrammeForm::Playlist
            })
        );
        assert_eq!(
            parse_file("programme-1796040000.ts"),
            Some(DvrFile::Programme {
                at_s: 1_796_040_000,
                form: ProgrammeForm::Ts
            })
        );
        assert_eq!(
            parse_file("programme-1796040000.mp4"),
            Some(DvrFile::Programme {
                at_s: 1_796_040_000,
                form: ProgrammeForm::Mp4
            })
        );
        // Not a stream: the redirect opens no session.
        assert!(
            !parse_file("programme-1796040000.ts")
                .unwrap()
                .is_ts_stream()
        );
        for bad in [
            "programme-.m3u8",
            "programme-5.m3u8",
            "programme-17960400001.ts",
            "programme-1796040000-60.m3u8",
            "programme-12x.ts",
            "programme-1796040000.faststart.mp4",
        ] {
            assert_eq!(parse_file(bad), None, "{bad}");
        }
        let p = parse_path("/news/programme-1796040000.m3u8", true).unwrap();
        assert!(!p.canonical);
        assert_eq!(parse_path("/news/programme-1796040000.m3u8", false), None);
    }

    #[test]
    fn the_fmp4_forms_parse_and_follow_the_query() {
        let vod = Window::Vod {
            from_s: 1_796_040_000,
            duration_s: 120,
        };
        assert_eq!(
            parse_file("index-1796040000-120.mpd"),
            Some(DvrFile::Dash(vod))
        );
        assert_eq!(
            parse_file("archive-1796040000-120.fmp4.m3u8"),
            Some(DvrFile::Fmp4Master(vod))
        );
        assert_eq!(
            parse_file("timeshift_rel-30.mpd"),
            Some(DvrFile::Dash(Window::Sliding { delay_s: 30 }))
        );
        assert_eq!(
            parse_file("audio1.hls/index-1796040000-now.fmp4.m3u8"),
            Some(DvrFile::Fmp4Media {
                track: 2,
                window: Window::Event {
                    from_s: 1_796_040_000
                }
            })
        );
        assert_eq!(
            parse_file("video/init-1796040000123.mp4"),
            Some(DvrFile::Init {
                track: 0,
                hls: false,
                from_ms: 1_796_040_000_123
            })
        );
        assert_eq!(
            parse_file("video.hls/init-1796040000123.mp4"),
            Some(DvrFile::Init {
                track: 0,
                hls: true,
                from_ms: 1_796_040_000_123
            })
        );
        assert_eq!(
            parse_file("audio0/1796040000123.m4s"),
            Some(DvrFile::Fragment {
                track: 1,
                hls: false,
                start_ms: 1_796_040_000_123
            })
        );
        let mp4 = DvrFile::Mp4 {
            from_s: 1_796_040_000,
            duration_s: 60,
            faststart: false,
        };
        assert_eq!(parse_file("archive-1796040000-60.mp4"), Some(mp4));
        assert_eq!(
            parse_file("archive-1796040000-60.faststart.mp4"),
            Some(DvrFile::Mp4 {
                from_s: 1_796_040_000,
                duration_s: 60,
                faststart: true
            })
        );
        // The query switches: `container=fmp4` on an HLS playlist, `faststart=1` on an export.
        let hls = parse_file("index-1796040000-120.m3u8").unwrap();
        assert_eq!(
            hls.with_query(Some("token=a&container=fmp4")),
            DvrFile::Fmp4Master(vod)
        );
        assert_eq!(hls.with_query(Some("container=fmp4x")), hls);
        assert_eq!(hls.with_query(None), hls);
        assert_eq!(
            mp4.with_query(Some("faststart=1")),
            parse_file("archive-1796040000-60.faststart.mp4").unwrap()
        );
        let seg = parse_file("1796040000123.ts").unwrap();
        assert_eq!(seg.with_query(Some("container=fmp4")), seg);
        // Protocols: DASH for the manifest and its track files, HLS for the playlists and the
        // `.hls` track files.
        assert_eq!(DvrFile::Dash(vod).access_protocol(), AccessProtocol::Dash);
        assert_eq!(
            parse_file("video/1796040000123.m4s")
                .unwrap()
                .access_protocol(),
            AccessProtocol::Dash
        );
        assert_eq!(
            DvrFile::Fmp4Master(vod).access_protocol(),
            AccessProtocol::Hls
        );
        assert_eq!(mp4.access_protocol(), AccessProtocol::HttpTs);
        assert_eq!(
            parse_file("video.hls/1796040000123.m4s")
                .unwrap()
                .access_protocol(),
            AccessProtocol::Hls
        );
        for bad in [
            "audio8/1796040000123.m4s",
            "video/1796040000123.ts",
            "video/init.mp4",
            "video/init-1796040000.mp4",
            "video/index-1796040000-120.m3u8",
            "video/index-1796040000-120.fmp4.m3u8",
            "video.dash/1796040000123.m4s",
            "video.hls.hls/1796040000123.m4s",
            "video/audio0/1796040000123.m4s",
            "subs/1796040000123.m4s",
            "Video/1796040000123.m4s",
            "1796040000123.m4s",
            "init-1796040000123.mp4",
            "index-1796040000-120.fmp4.mpd",
            "archive-1796040000-0.mp4",
            "archive-1796040000-60.slow.mp4",
            "index-1796040000-now.mp4",
        ] {
            assert_eq!(parse_file(bad), None, "{bad}");
        }
    }

    #[test]
    fn near_misses_are_rejected() {
        for bad in [
            "index-1796040000-120.m3u",
            "index-1796040000-120.m3u8x",
            "index-1796040000.m3u8",
            "index--120.m3u8",
            "index-1796040000-.m3u8",
            "index-1796040000-0.m3u8",
            "index-1796040000-+120.m3u8",
            "index-1796040000- 120.m3u8",
            "index-1796040000-1e3.m3u8",
            "index-17960400000-120.m3u8",
            "index-0000000001-120.m3u8",
            "index-1796040000-1234567.m3u8",
            "index-1796040000-120-1.m3u8",
            "archive-1796040000-now.m3u8",
            "Index-1796040000-120.m3u8",
            "timeshift_abs-now.m3u8",
            "timeshift_abs-1796040000-60.m3u8",
            "timeshift_rel--60.m3u8",
            "timeshift_rel-1000000.m3u8",
            "timeshift_rel-.m3u8",
            "timeshift_rel-.ts",
            "timeshift_rel--60.ts",
            "timeshift_rel-1000000.ts",
            "timeshift_abs-now.ts",
            "timeshift_abs-0000000001.ts",
            "timeshift_abs-1796040000-60.ts",
            "timeshift_abs-.ts",
            "archive-1796040000-now.ts",
            "archive-1796040000-0.ts",
            "archive-1796040000-.ts",
            "archive-1796040000.ts",
            "archive--60.ts",
            "archive-1796040000-1234567.ts",
            "archive-1796040000-60-1.ts",
            "index-1796040000-60.ts",
            "index-1796040000-now.ts",
            "Archive-1796040000-60.ts",
            "archive-1796040000-60.TS",
            "archive-1796040000-60.ts/",
            "recording_status.json/",
            "recording_status.JSON",
            "recording_status.jso",
            "recording_status",
            "key/1.ts",
            "index.m3u8",
            "playlist.m3u8",
            "123.ts",
            "17960400001234.ts",
            "-1796040000123.ts",
            "1796040000123.TS",
            "1796040000123.ts/",
            "key/abc.key",
            "key/.key",
            "key/1/2.key",
            "key/123456789012345678901.key",
            "keys/1.key",
            "../key/1.key",
            "",
        ] {
            assert_eq!(parse_file(bad), None, "{bad:?}");
        }
    }

    #[test]
    fn paths_parse_under_dvr_and_the_flussonic_alias() {
        let p = parse_path("/dvr/news/index-1796040000-120.m3u8", false).unwrap();
        assert_eq!(p.stream, "news");
        assert!(p.canonical);
        let p = parse_path("/news/timeshift_rel-60.m3u8", true).unwrap();
        assert_eq!(p.stream, "news");
        assert!(!p.canonical);
        assert_eq!(parse_path("/news/timeshift_rel-60.m3u8", false), None);
        let p = parse_path("/dvr/news/key/3.key", false).unwrap();
        assert_eq!(p.file, DvrFile::Key { period: 3 });
        let p = parse_path("/news/key/3.key", true).unwrap();
        assert!(!p.canonical);
        // `/dvr/{stream}` with a DVR file name is the canonical form, never the alias of a
        // stream named `dvr`.
        let p = parse_path("/dvr/x/1796040000123.ts", true).unwrap();
        assert!(p.canonical);
        assert_eq!(p.stream, "x");
        // `recording_status.json`: gammity's shape below `/dvr/`, Flussonic's at the alias.
        let p = parse_path("/dvr/news/recording_status.json", true).unwrap();
        assert_eq!(p.file, DvrFile::Status);
        let p = parse_path("/news/recording_status.json", true).unwrap();
        assert_eq!(p.file, DvrFile::StatusFlussonic);
        assert!(!p.canonical);
        // A link peer's file name parser never makes the Flussonic form.
        assert_eq!(parse_file("recording_status.json"), Some(DvrFile::Status));
    }

    #[test]
    fn no_dashboard_or_play_path_is_shadowed() {
        for path in [
            "/",
            "/index.html",
            "/assets/index-abc123.js",
            "/assets/index-1796040000-120.css",
            "/streams/news",
            "/streams/news/dvr",
            "/settings/access",
            "/api/streams/news/dvr",
            "/hls/news/index.m3u8",
            "/hls/news/1796040000.ts",
            "/dash/news/manifest.mpd",
            "/play/news",
            "/play/news.ts",
            "/playlist.m3u8",
            "/metrics",
            "/epg/x.xml",
            "/news/index.m3u8",
            "/news/1796040000.ts",
            "/status.json",
            "/news/status.json",
            "/news/recording_status.json.gz",
            "/News/timeshift_rel-60.m3u8",
            "/a/b/timeshift_rel-60.m3u8",
            "/../timeshift_rel-60.m3u8",
            "/.hidden/timeshift_rel-60.m3u8",
            "/news//timeshift_rel-60.m3u8",
            "//timeshift_rel-60.m3u8",
        ] {
            assert_eq!(parse_path(path, true), None, "{path}");
        }
    }

    #[test]
    fn the_flussonic_live_picture_is_no_archive_file() {
        // `/{stream}/preview.jpg` is answered by the preview route of the stream, so the
        // archive parser never claims it (and a stream needs no `dvr` for it).
        assert_eq!(parse_path("/news/preview.jpg", true), None);
        assert_eq!(parse_path("/dvr/news/preview.jpg", true), None);
        assert_eq!(live_preview_stream("/news/preview.jpg"), Some("news"));
        assert_eq!(
            live_preview_stream("/1tv_hd-2/preview.jpg"),
            Some("1tv_hd-2")
        );
        for path in [
            "/preview.jpg",
            "//preview.jpg",
            "/dvr/preview.jpg",
            "/dvr/news/preview.jpg",
            "/News/preview.jpg",
            "/a/b/preview.jpg",
            "/news/preview.jpg/",
            "/news/preview.JPG",
            "/news/Preview.jpg",
            "/news/preview.jpeg",
            "/news/1-preview.jpg",
            "/../preview.jpg",
            "/.x/preview.jpg",
            "news/preview.jpg",
        ] {
            assert_eq!(live_preview_stream(path), None, "{path}");
        }
    }

    #[test]
    fn a_redirect_goes_to_the_configured_play_url_with_path_query_and_mark() {
        let uri: Uri = "/dvr/cam/index-1796040000-60.m3u8?token=ab%20c&x=1"
            .parse()
            .unwrap();
        for base in ["https://n1.example:8000", "https://n1.example:8000/"] {
            let loc = redirect_location(base, "cam", "index-1796040000-60.m3u8", &uri).unwrap();
            assert_eq!(
                loc.to_str().unwrap(),
                "https://n1.example:8000/dvr/cam/index-1796040000-60.m3u8?token=ab%20c&x=1&_r=1"
            );
        }
        // Without a query the mark is the query; the Flussonic layout lands on the canonical path.
        let uri: Uri = "/cam/timeshift_rel-60.m3u8".parse().unwrap();
        assert_eq!(
            redirect_location("http://n2:1", "cam", "timeshift_rel-60.m3u8", &uri)
                .unwrap()
                .to_str()
                .unwrap(),
            "http://n2:1/dvr/cam/timeshift_rel-60.m3u8?_r=1"
        );
    }

    #[test]
    fn a_marked_request_is_never_redirected_again() {
        let marked = |u: &str| redirected(&u.parse::<Uri>().unwrap());
        assert!(marked("/dvr/cam/x.m3u8?_r=1"));
        assert!(marked("/dvr/cam/x.m3u8?token=a&_r=1"));
        assert!(marked("/dvr/cam/x.m3u8?_r=1&token=a"));
        assert!(!marked("/dvr/cam/x.m3u8"));
        assert!(!marked("/dvr/cam/x.m3u8?token=a"));
        // Only the exact mark counts: a look-alike value or name is a different parameter.
        assert!(!marked("/dvr/cam/x.m3u8?_r=10"));
        assert!(!marked("/dvr/cam/x.m3u8?x_r=1"));
        // What a redirect adds is recognised by the target.
        let uri: Uri = "/dvr/cam/x.m3u8?a=1".parse().unwrap();
        let loc = redirect_location("http://n1:1", "cam", "x.m3u8", &uri).unwrap();
        let target: Uri = loc.to_str().unwrap().parse().unwrap();
        assert!(redirected(&target));
    }

    #[test]
    fn stream_ids_follow_the_config_rule() {
        assert!(stream_id_ok("news-1_hd"));
        assert!(stream_id_ok("1tv"));
        assert!(!stream_id_ok("-x"));
        assert!(!stream_id_ok("_x"));
        assert!(!stream_id_ok("A"));
        assert!(!stream_id_ok("a.b"));
        assert!(!stream_id_ok(".."));
        assert!(!stream_id_ok(""));
        assert!(!stream_id_ok(&"a".repeat(65)));
        assert!(stream_id_ok(&"a".repeat(64)));
    }
}
