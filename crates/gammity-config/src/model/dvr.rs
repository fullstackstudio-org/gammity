//! DVR: the per-stream archive of the outgoing transport stream (`streams[].dvr`, AD-16) and
//! the settings shared by all archives (`settings.dvr`, AD-18).

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use super::defaults::{self as d, is_default};

/// `streams[].dvr`: record the outgoing TS of the stream into an archive.
///
/// One archive per stream, kept on disk as immutable extents of raw TS. Either `retention_h`
/// or `max_size_gb` (or both) must be set while the archive records, unless
/// `settings.dvr.max_size_gb` bounds all archives. A change restarts only the recorder, never
/// the stream or its other outputs. See `docs/dvr.md`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct StreamDvr {
    /// Record this stream. A disabled archive keeps its data until retention removes it.
    #[serde(default = "d::yes::get", skip_serializing_if = "d::yes::is")]
    #[schemars(transform = d::yes::schema)]
    pub enabled: bool,
    /// Keep the archive this many hours. Older extents (10 minutes each) are deleted whole,
    /// oldest first.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(range(min = 1))]
    pub retention_h: Option<u32>,
    /// Keep the archive of this stream below this many GB (the oldest extents go first).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(range(min = 1))]
    pub max_size_gb: Option<u32>,
    /// Target length of an archived segment in seconds. Segments end at a keyframe, so they
    /// can be longer.
    #[serde(
        default = "d::dvr_segment_s::get",
        skip_serializing_if = "d::dvr_segment_s::is"
    )]
    #[schemars(transform = d::dvr_segment_s::schema)]
    #[schemars(range(min = 1, max = 30))]
    pub segment_s: u32,
}

impl Default for StreamDvr {
    fn default() -> Self {
        Self {
            enabled: d::yes::get(),
            retention_h: None,
            max_size_gb: None,
            segment_s: d::dvr_segment_s::get(),
        }
    }
}

/// What to do when the archive disk is full and nothing is old enough to delete.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum DvrOnFull {
    /// Delete the globally oldest extents, even inside the retention of a stream.
    #[default]
    DeleteOldest,
    /// Never delete inside the retention of a stream: pause the recorders instead.
    Pause,
}

/// `settings.dvr`: where the archives live and the limits that apply to all of them. These
/// settings are read when gammity starts; a change shows up in `restart_required` and takes
/// effect after a restart.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields, default)]
pub struct DvrSettings {
    /// Directory holding one archive per stream. A relative path is resolved against the
    /// directory of the config file. Default: `dvr` inside `settings.data_dir`. Put it on a
    /// disk of its own: a full archive disk must not take anything else down. It must not lie
    /// inside `sessions/`, `audit/` or `config-history/`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub dir: Option<String>,
    /// Threads that write the archives (shared by all streams). Default: half the CPU cores,
    /// at least 2 and at most 8. Sealing an extent hashes it with SHA-256, which limits two
    /// threads to roughly 165 MB/s on a CPU without SHA extensions.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schemars(range(min = 1, max = 64))]
    pub io_threads: Option<u32>,
    /// Keep this many GB free on the archive disk. Below it the oldest extents are deleted
    /// (or the recorders pause, see `on_full`).
    #[serde(skip_serializing_if = "d::dvr_min_free_gb::is")]
    #[schemars(transform = d::dvr_min_free_gb::schema)]
    pub min_free_gb: u32,
    /// All archives together stay below this many GB (the oldest extents go first). Default:
    /// no limit besides `min_free_gb`.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schemars(range(min = 1))]
    pub max_size_gb: Option<u32>,
    /// What happens when the disk is full and nothing is old enough to delete.
    #[serde(skip_serializing_if = "is_default")]
    pub on_full: DvrOnFull,
}

impl Default for DvrSettings {
    fn default() -> Self {
        Self {
            dir: None,
            io_threads: None,
            min_free_gb: d::dvr_min_free_gb::get(),
            max_size_gb: None,
            on_full: DvrOnFull::default(),
        }
    }
}
