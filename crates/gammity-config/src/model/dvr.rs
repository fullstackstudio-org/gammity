//! DVR: the per-stream archive of the outgoing transport stream (`streams[].dvr`) and
//! the settings shared by all archives (`settings.dvr`).

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use super::auth::PlayPolicy;
use super::defaults::{self as d, is_default};
use super::output::HlsEncryption;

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
    /// Who may play the archive (catch-up and timeshift). Default: the normal precedence of
    /// the stream (`streams[].play`, then `auth.play`). Changing it never restarts the
    /// recorder.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub play: Option<PlayPolicy>,
    /// Longest range in hours of a catch-up (VOD) playlist and of a clip export.
    #[serde(
        default = "d::dvr_max_clip_h::get",
        skip_serializing_if = "d::dvr_max_clip_h::is"
    )]
    #[schemars(transform = d::dvr_max_clip_h::schema)]
    #[schemars(range(min = 1, max = 168))]
    pub max_clip_h: u32,
    /// How far back a viewer may start a growing playlist: watching from a past moment up to now.
    ///
    /// The playlists are `index-{from}-now.m3u8` and `timeshift_abs-{from}.m3u8`.
    #[serde(
        default = "d::dvr_max_event_h::get",
        skip_serializing_if = "d::dvr_max_event_h::is"
    )]
    #[schemars(transform = d::dvr_max_event_h::schema)]
    #[schemars(range(min = 1, max = 168))]
    pub max_event_h: u32,
    /// Seconds added on both sides of a programme when the guide offers it for catch-up
    /// (`GET /streams/{id}/dvr/programmes` and `programme-{unix}.m3u8`), so a programme that
    /// starts a little early or runs a little late is still fully inside the range. Needs
    /// `streams[].epg`.
    #[serde(default, skip_serializing_if = "is_default")]
    #[schemars(range(max = 3600))]
    pub epg_padding_s: u32,
    /// Seconds added after the end of a programme instead of `epg_padding_s`, for guides whose
    /// programmes tend to run late. Default: `epg_padding_s`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(range(max = 3600))]
    pub epg_padding_after_s: Option<u32>,
    /// Write a file per finished programme of the guide (`streams[].epg`) into a directory,
    /// cut from the archive with the padding of `epg_padding_s`. Every file that is written
    /// fires the `record.done` hook with unit `programme`. Off by default. See
    /// `docs/dvr-programmes.md`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub programme_files: Option<DvrProgrammeFiles>,
    /// Encrypt archived segments with AES-128 when they are served over HLS. The archive on
    /// disk stays clear; keys are derived from `<data_dir>/keys/hls.key` per key period and
    /// every segment carries its own IV in the playlist.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub encryption: Option<HlsEncryption>,
    /// Serve the clear forms of the archive (the HLS catch-up with TS segments when
    /// `encryption` is not set, the timeshift and clip TS streams, the MP4 export, and their
    /// relays) although an output of the stream encrypts with `drm`. Default `false`: those
    /// forms then answer 403 `drm_protected`, because anyone who may play the catch-up could
    /// otherwise copy the protected programme in the clear. Turn it on only when every
    /// client that may reach the archive is allowed to have the content unprotected.
    #[serde(default, skip_serializing_if = "is_default")]
    #[schemars(extend("default" = false))]
    pub allow_clear: bool,
    /// Catch-up from another gammity over the link. With `mode: "proxy"`
    /// every catch-up request this archive cannot answer itself is authorised here and
    /// relayed from the upstream: with `enabled: false` the stream keeps no archive at all,
    /// with `enabled: true` it records and only the ranges it lacks come from the upstream.
    /// Cannot be combined with `encryption` in `proxy` mode (use `mirror`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sync: Option<DvrSync>,
}

/// `streams[].dvr.programme_files`: one file per finished programme of the guide.
///
/// A programme is written once its end (with padding) is a minute in the past, from what the
/// archive holds at that moment: a partly recorded programme gives a shorter file, a programme
/// of which nothing is recorded gives none. Files are named
/// `<dir>/<stream>/<YYYY-MM-DD>/<HHMMSS>-<title>.<ts|mp4>` (UTC start of the programme).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct DvrProgrammeFiles {
    /// Write programme files. Turning it off keeps the files already written until their
    /// retention removes them.
    #[serde(default = "d::yes::get", skip_serializing_if = "d::yes::is")]
    #[schemars(transform = d::yes::schema)]
    pub enabled: bool,
    /// Container of the files: `ts` (the recorded transport stream as it is) or `mp4` (H.264,
    /// HEVC and AAC only; an archive in other codecs gives no files).
    #[serde(default, skip_serializing_if = "is_default")]
    pub format: ProgrammeFileFormat,
    /// Directory of the files; a relative path is resolved against the directory of the config
    /// file. Default: `programmes` inside `settings.data_dir`. It must not lie inside the DVR
    /// directory (`settings.dvr.dir`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dir: Option<String>,
    /// Keep the files this many hours; older files are deleted.
    #[serde(
        default = "d::programme_retention_h::get",
        skip_serializing_if = "d::programme_retention_h::is"
    )]
    #[schemars(transform = d::programme_retention_h::schema)]
    #[schemars(range(min = 1, max = 87600))]
    pub retention_h: u32,
}

impl Default for DvrProgrammeFiles {
    fn default() -> Self {
        Self {
            enabled: true,
            format: ProgrammeFileFormat::default(),
            dir: None,
            retention_h: d::programme_retention_h::get(),
        }
    }
}

/// Container of a programme file.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ProgrammeFileFormat {
    /// MPEG-TS, the recorded stream as it is.
    #[default]
    Ts,
    /// MP4 (fragmented), remuxed from the archive.
    Mp4,
}

impl ProgrammeFileFormat {
    /// The file extension.
    #[must_use]
    pub fn ext(self) -> &'static str {
        match self {
            Self::Ts => "ts",
            Self::Mp4 => "mp4",
        }
    }
}

/// `streams[].dvr.sync`: where catch-up the archive lacks comes from, and how.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct DvrSync {
    /// `"input"`: the upstreams of the stream's `gammity` inputs; or a list of upstream ids
    /// (`link.upstreams[]`), best first. In a cluster the list may also name nodes and groups
    /// (a group stands for its other members; the node whose archive holds the most of the
    /// retention window is copied from first). Default: `"input"`.
    #[serde(default, skip_serializing_if = "DvrSyncFrom::is_input")]
    #[schemars(transform = d::default_schema::<DvrSyncFrom>)]
    pub from: DvrSyncFrom,
    /// `proxy`: relay catch-up requests to the upstream; `mirror`: keep a byte-identical copy
    /// of the upstream's archive and serve catch-up from it (needs `enabled: true` and the
    /// upstream's `dvr_mirror` share; this server does not record the stream itself);
    /// `repair`: record locally and fill the holes of the archive (outages of this server)
    /// from the upstream's archive, at the start and then every minute (needs
    /// `enabled: true` and the upstream's `dvr_mirror` share; until a hole is filled, catch-up
    /// of it is relayed from the upstream when it shares `dvr`).
    pub mode: DvrSyncMode,
}

/// Where [`DvrSync`] takes catch-up from.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(untagged)]
pub enum DvrSyncFrom {
    /// `"input"`.
    Keyword(DvrSyncKeyword),
    /// Upstream ids of `link.upstreams`, cluster node ids and cluster group ids, best first.
    Upstreams(Vec<String>),
}

impl Default for DvrSyncFrom {
    fn default() -> Self {
        Self::Keyword(DvrSyncKeyword::Input)
    }
}

impl DvrSyncFrom {
    /// Whether this is `"input"`.
    #[must_use]
    pub fn is_input(&self) -> bool {
        matches!(self, Self::Keyword(DvrSyncKeyword::Input))
    }
}

/// The keyword of [`DvrSyncFrom`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum DvrSyncKeyword {
    /// The upstreams of the stream's `gammity` inputs.
    Input,
}

/// How [`DvrSync`] works.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum DvrSyncMode {
    /// Relay catch-up requests to the upstream.
    Proxy,
    /// Keep a byte-identical copy of the upstream's archive.
    Mirror,
    /// Record locally and fill the holes of the archive from the upstream's.
    Repair,
}

impl DvrSyncMode {
    /// The name in the config.
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Proxy => "proxy",
            Self::Mirror => "mirror",
            Self::Repair => "repair",
        }
    }
}

impl StreamDvr {
    /// Whether catch-up the archive lacks is relayed from a link upstream.
    #[must_use]
    pub fn proxies(&self) -> bool {
        self.sync
            .as_ref()
            .is_some_and(|s| s.mode == DvrSyncMode::Proxy)
    }

    /// Whether the archive is a copy of an upstream's (`sync.mode: "mirror"`): kept by the
    /// mirror instead of a recorder.
    #[must_use]
    pub fn mirrors(&self) -> bool {
        self.sync
            .as_ref()
            .is_some_and(|s| s.mode == DvrSyncMode::Mirror)
    }

    /// Whether the archive's holes are filled from an upstream (`sync.mode: "repair"`): the
    /// stream records and a repair imports what its outages missed.
    #[must_use]
    pub fn repairs(&self) -> bool {
        self.enabled
            && self
                .sync
                .as_ref()
                .is_some_and(|s| s.mode == DvrSyncMode::Repair)
    }

    /// Whether catch-up of a range the local archive lacks is relayed from a link upstream:
    /// in `proxy` mode, and in `repair` mode until the repair filled the range (the range
    /// fallback).
    #[must_use]
    pub fn falls_back(&self) -> bool {
        self.proxies() || self.repairs()
    }

    /// Whether this server records the stream into the archive itself: enabled and not a
    /// mirror.
    #[must_use]
    pub fn records(&self) -> bool {
        self.enabled && !self.mirrors()
    }

    /// Whether the stream offers catch-up at all: it records, or it relays.
    #[must_use]
    pub fn serves(&self) -> bool {
        self.enabled || self.proxies()
    }

    /// Seconds added after a programme: `epg_padding_after_s`, else `epg_padding_s`.
    #[must_use]
    pub fn padding_after_s(&self) -> u32 {
        self.epg_padding_after_s.unwrap_or(self.epg_padding_s)
    }

    /// The programme files, when they are switched on.
    #[must_use]
    pub fn programme_files(&self) -> Option<&DvrProgrammeFiles> {
        self.programme_files.as_ref().filter(|p| p.enabled)
    }
}

impl Default for StreamDvr {
    fn default() -> Self {
        Self {
            enabled: d::yes::get(),
            retention_h: None,
            max_size_gb: None,
            segment_s: d::dvr_segment_s::get(),
            play: None,
            max_clip_h: d::dvr_max_clip_h::get(),
            max_event_h: d::dvr_max_event_h::get(),
            epg_padding_s: 0,
            epg_padding_after_s: None,
            programme_files: None,
            encryption: None,
            allow_clear: false,
            sync: None,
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
    /// Also answer the catch-up URLs in the Flussonic layout, `/{stream}/<file>` next to
    /// `/dvr/{stream}/<file>`. Only the exact DVR file names match there, so no other path is
    /// shadowed. This also switches the Flussonic-shaped `/{stream}/media_info.json` and
    /// `/{stream}/recording_status.json` of every stream. Takes effect at once (no restart).
    #[serde(skip_serializing_if = "d::yes::is")]
    #[schemars(transform = d::yes::schema)]
    pub flussonic_urls: bool,
    /// How many clips can be exported at the same time, over all streams. One more is refused
    /// until a running export finishes. Takes effect at once (no restart).
    ///
    /// Clip exports are `archive-{from}-{duration}.ts`; a refusal is a 429. Timeshift streams
    /// (`timeshift_*.ts`) are not counted: they are paced at real time.
    #[serde(skip_serializing_if = "d::dvr_max_exports::is")]
    #[schemars(transform = d::dvr_max_exports::schema)]
    #[schemars(range(min = 1, max = 64))]
    pub max_exports: u32,
    /// Bandwidth cap in Mbit/s for copying archives from link upstreams
    /// (`streams[].dvr.sync.mode: "mirror"`), over all mirrored streams together. Default: no
    /// cap. At most 2 transfers run against one upstream at a time either way. Takes effect at
    /// once (no restart).
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schemars(range(min = 1, max = 100_000))]
    pub sync_mbps: Option<u32>,
    /// Folder where clips are put together before they are sent as MP4 downloads. A relative
    /// path is resolved against the folder of the config file. Default: `tmp` inside the data
    /// folder. Leftover files are removed when gammity starts. Takes effect at once.
    ///
    /// These are the exports of `archive-{from}-{duration}.mp4?faststart=1`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub export_tmp_dir: Option<String>,
}

impl Default for DvrSettings {
    fn default() -> Self {
        Self {
            dir: None,
            io_threads: None,
            min_free_gb: d::dvr_min_free_gb::get(),
            max_size_gb: None,
            on_full: DvrOnFull::default(),
            flussonic_urls: true,
            max_exports: d::dvr_max_exports::get(),
            sync_mbps: None,
            export_tmp_dir: None,
        }
    }
}
