//! DVR types of the API (task 10.2): the state of the archive of a stream, its recorded ranges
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
