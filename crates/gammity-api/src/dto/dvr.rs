//! DVR types of the API: the state of the archive of a stream, its recorded ranges
//! and the totals over all archives. Paths and archive file names never appear here.

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

/// State of the archive of a stream.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum DvrState {
    /// Writing.
    Recording,
    /// The disk is full and nothing is left to delete: not writing, retried every 10 s.
    DiskFull,
    /// A write failed: not writing, retried every 10 s.
    Error,
    /// The stream is off air, or the disk is under pressure with `on_full: pause`.
    Paused,
    /// The recorder is not running (`dvr.enabled: false`, or the archive of a stream that is
    /// gone).
    Disabled,
    /// The recorder is set up but has not started writing yet (the archives are still being
    /// recovered at start-up, or the stream is not running).
    Starting,
}

impl DvrState {
    /// The state name, as the metrics label it.
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Recording => "recording",
            Self::DiskFull => "disk_full",
            Self::Error => "error",
            Self::Paused => "paused",
            Self::Disabled => "disabled",
            Self::Starting => "starting",
        }
    }

    /// Every state.
    pub const ALL: [Self; 6] = [
        Self::Recording,
        Self::DiskFull,
        Self::Error,
        Self::Paused,
        Self::Disabled,
        Self::Starting,
    ];
}

/// The archive of a stream in the stream table.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct DvrBadge {
    /// State of the archive.
    pub state: DvrState,
    /// Start of the oldest recorded data, Unix milliseconds; absent while the archive is
    /// empty. The depth of the archive is the time from here until now.
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub from_ms: Option<i64>,
}

/// The archive of a stream in the stream status.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct DvrStatus {
    /// State of the archive.
    pub state: DvrState,
    /// Start of the oldest recorded data, Unix milliseconds.
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub from_ms: Option<i64>,
    /// End of the newest recorded data, Unix milliseconds.
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub to_ms: Option<i64>,
    /// Bytes on disk.
    pub bytes: u64,
    /// Segments lost because the writer could not keep up or the disk refused them.
    pub dropped_segments: u64,
}

/// One continuous recorded range.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct DvrRange {
    /// Start, Unix milliseconds.
    pub from_ms: i64,
    /// End (exclusive), Unix milliseconds.
    pub to_ms: i64,
}

/// Answer of `GET /streams/{id}/dvr`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct StreamDvrInfo {
    /// Stream id.
    pub stream: String,
    /// The stream has a `dvr` section in the config (otherwise this is the archive of a
    /// stream that is gone).
    pub configured: bool,
    /// `dvr.enabled` of the stream.
    pub enabled: bool,
    /// State of the archive.
    pub state: DvrState,
    /// Why the archive is in `error` or `disk_full`.
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub last_error: Option<String>,
    /// The recorded ranges, oldest first; a gap between two of them is time without data.
    pub ranges: Vec<DvrRange>,
    /// Start of the oldest recorded data, Unix milliseconds.
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub from_ms: Option<i64>,
    /// End of the newest recorded data, Unix milliseconds.
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub to_ms: Option<i64>,
    /// Bytes on disk.
    pub bytes: u64,
    /// Seconds of recorded data (the ranges added up).
    pub seconds: f64,
    /// Number of extents (files of up to 10 minutes).
    pub extents: u32,
    /// Segments lost since the archive was loaded.
    pub dropped_segments: u64,
    /// Segments waiting to be written.
    pub queue_depth: u32,
    /// Retention in hours (`dvr.retention_h`).
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub retention_h: Option<u32>,
    /// Size limit in GB (`dvr.max_size_gb`).
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub max_size_gb: Option<u32>,
    /// Target segment length in seconds (`dvr.segment_s`).
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub segment_s: Option<u32>,
    /// Catch-up from link upstreams (`dvr.sync`), when configured.
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub sync: Option<DvrSyncInfo>,
    /// The ranges the upstreams have recorded, oldest first (already merged into `ranges`).
    #[serde(skip_serializing_if = "Vec::is_empty", default)]
    pub remote_ranges: Vec<DvrRange>,
}

/// Catch-up of a stream from link upstreams (`streams[].dvr.sync`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct DvrSyncInfo {
    /// `proxy`, `mirror` or `repair`.
    pub mode: String,
    /// The upstream catch-up comes from now, when one offers it.
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub provider: Option<String>,
    /// For `mirror`: what the copy does (`starting`, `syncing`, `live`, `not_shared`,
    /// `unavailable`, `paused`, `provider_incompatible` or `error`). For `repair`: what the
    /// repair does (`starting`, `repairing`, `complete`, `pending`, `not_shared`,
    /// `unavailable`, `paused` or `error`).
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub state: Option<String>,
    /// For `mirror`: how far the copy is behind the upstream's newest data, in seconds.
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub lag_s: Option<f64>,
    /// For `mirror`: bytes still to copy.
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub bytes_behind: Option<u64>,
    /// For `mirror` and `repair`: the last problem.
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub error: Option<String>,
    /// For `mirror`: sealed byte-identical copies whose checksum differs from the
    /// upstream's (kept, never rewritten; should stay 0).
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub diverged: Option<u64>,
    /// For `repair`: holes of the local archive after the last pass (gaps between two
    /// recorded periods: pending, unfillable and the ones no upstream covers).
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub holes: Option<u64>,
    /// For `repair`: of those, the holes an upstream covers that are not filled yet.
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub pending: Option<u64>,
    /// For `repair`: of those, the holes without a free sequence number (the recorder neither
    /// restarted nor paused in them); never looked up.
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub unfillable: Option<u64>,
    /// For `repair`: holes filled completely since the repair started.
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub repaired: Option<u64>,
    /// For `repair`: segments imported since the repair started.
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub segments: Option<u64>,
}

/// One archive in `GET /dvr`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct DvrArchiveEntry {
    /// Archive name (the id of the stream it belongs to).
    pub stream: String,
    /// The stream still has a `dvr` section; otherwise the archive is a leftover that
    /// retention removes in time.
    pub configured: bool,
    /// State of the archive.
    pub state: DvrState,
    /// Bytes on disk.
    pub bytes: u64,
    /// Seconds of recorded data.
    pub seconds: f64,
    /// Start of the oldest recorded data, Unix milliseconds.
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub from_ms: Option<i64>,
    /// End of the newest recorded data, Unix milliseconds.
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub to_ms: Option<i64>,
    /// Segments lost since the archive was loaded.
    pub dropped_segments: u64,
}

/// Answer of `GET /dvr`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct DvrOverview {
    /// The archive writer runs (it starts when a stream records or archives exist).
    pub running: bool,
    /// Why the archive directory cannot be used, if it cannot.
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub error: Option<String>,
    /// Free space on the archive disk in bytes, as the last janitor run saw it.
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub disk_free_bytes: Option<u64>,
    /// Free space that is kept (`settings.dvr.min_free_gb`) in bytes.
    pub min_free_bytes: u64,
    /// All archives together, in bytes.
    pub total_bytes: u64,
    /// What happens when the disk is full (`delete_oldest` or `pause`).
    pub on_full: String,
    /// Every archive on disk, configured or not.
    pub archives: Vec<DvrArchiveEntry>,
}

/// Answer of `DELETE /streams/{id}/dvr?before=`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct DvrDeleted {
    /// Extents deleted.
    pub extents: u32,
    /// Bytes freed.
    pub bytes: u64,
}

/// Body of `POST /streams/{id}/dvr/urls`: what to build catch-up URLs for. Every field is
/// optional.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields, default)]
pub struct DvrUrlsRequest {
    /// Start of the catch-up range: Unix seconds or an RFC 3339 timestamp. Default: one hour
    /// before the end of the recording (or its start, when it is shorter).
    pub from: Option<String>,
    /// Length of the catch-up range in seconds. Default: 3600, at most `max_clip_h` hours.
    pub duration_s: Option<u32>,
    /// Delay of the timeshift playlist in seconds. Default: 60.
    pub delay_s: Option<u32>,
}

/// One set of catch-up URLs (paths relative to a play listener).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct DvrUrlSet {
    /// VOD playlist of the range (`index-{from}-{duration}.m3u8`).
    pub vod: String,
    /// Growing playlist from the start of the range to the live edge
    /// (`index-{from}-now.m3u8`).
    pub event: String,
    /// Sliding playlist delayed by `delay_s` (`timeshift_rel-{delay}.m3u8`).
    pub timeshift: String,
    /// Clip download of the range (`archive-{from}-{duration}.ts`): the whole range as one
    /// file, unpaced.
    pub clip: String,
    /// Continuous HTTP-TS stream delayed by `delay_s`, paced at real time
    /// (`timeshift_rel-{delay}.ts`).
    pub timeshift_ts: String,
    /// JPEG of the keyframe at the start of the range (`{from}-preview.jpg`).
    pub thumbnail: String,
    /// The same keyframe as a one-frame MP4 (`{from}-preview.mp4`).
    pub thumbnail_mp4: String,
    /// Flussonic's dated form of `thumbnail` (`YYYY/MM/DD/HH/MM/SS-preview.jpg`, UTC).
    pub thumbnail_dated: String,
    /// WebVTT thumbnail track of the range (`thumbnails-{from}-{duration}.vtt`), for players
    /// with a scrub bar.
    pub thumbnails: String,
}

/// Answer of `POST /streams/{id}/dvr/urls`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct DvrUrls {
    /// The stream.
    pub stream: String,
    /// Start of the range, Unix seconds.
    pub from: i64,
    /// Length of the range, seconds.
    pub duration_s: u32,
    /// Delay of the timeshift playlist, seconds.
    pub delay_s: u32,
    /// The policy needs a logged-in user: the URLs only work where that user is logged in.
    pub requires_user: bool,
    /// The URLs below `/dvr/{stream}/`.
    pub urls: DvrUrlSet,
    /// The same files at `/{stream}/` (`settings.dvr.flussonic_urls`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub flussonic: Option<DvrUrlSet>,
    /// Flussonic's live picture of the stream (`/{stream}/preview.jpg`,
    /// `settings.dvr.flussonic_urls`): the picture of its preview output, which the stream
    /// needs (the address answers `404` without one).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub live_preview: Option<String>,
}

/// How much of a programme the archive holds.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum DvrCoverage {
    /// The whole programme is in the archive.
    Full,
    /// Part of the programme is in the archive (it started before the recording, ended after
    /// it, still runs, or the recording has a gap).
    Partial,
    /// Nothing of the programme is in the archive.
    #[serde(rename = "none")]
    Nothing,
}

/// One programme of the guide of a stream, joined with what the archive holds.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct DvrProgramme {
    /// Start, Unix seconds.
    pub start: i64,
    /// End, Unix seconds.
    pub stop: i64,
    /// Title (in `streams[].epg.language` when the guide has it, else the first one).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    /// Sub-title.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub sub_title: Option<String>,
    /// Description.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    /// Categories (genres).
    #[serde(skip_serializing_if = "Vec::is_empty", default)]
    pub categories: Vec<String>,
    /// How much of the programme (without padding) is recorded.
    pub recorded: DvrCoverage,
    /// Seconds of the programme that are recorded.
    pub recorded_s: u32,
    /// VOD playlist of the programme with the padding of `streams[].dvr` around it
    /// (`/dvr/{stream}/index-{from}-{duration}.m3u8`); absent when nothing is recorded.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
    /// Clip download of the same range (`archive-{from}-{duration}.ts`); absent when nothing
    /// is recorded.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub clip_url: Option<String>,
    /// MP4 download of the same range (`archive-{from}-{duration}.mp4`; H.264, HEVC and AAC
    /// only); absent when nothing is recorded.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub mp4_url: Option<String>,
    /// The parts of the programme (without padding) that are not recorded, when some of it is.
    #[serde(skip_serializing_if = "Vec::is_empty", default)]
    pub gaps: Vec<DvrGap>,
}

/// A part of a programme that is not recorded.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct DvrGap {
    /// Start, Unix seconds.
    pub from: i64,
    /// End, Unix seconds.
    pub to: i64,
}

/// Answer of `GET /streams/{id}/dvr/programmes`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct DvrProgrammes {
    /// The stream.
    pub stream: String,
    /// Start of the asked window, Unix seconds.
    pub from: i64,
    /// End of the asked window, Unix seconds.
    pub to: i64,
    /// Seconds added before a programme in `url`, `clip_url` and `mp4_url`
    /// (`streams[].dvr.epg_padding_s`).
    pub padding_s: u32,
    /// Seconds added after a programme (`streams[].dvr.epg_padding_after_s`, default
    /// `padding_s`).
    pub padding_after_s: u32,
    /// The programmes that overlap the window, in start order (at most 5000).
    pub programmes: Vec<DvrProgramme>,
}
