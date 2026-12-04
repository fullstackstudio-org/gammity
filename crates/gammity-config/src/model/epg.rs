//! EPG sources (XMLTV, EIT), exports and per-stream EPG settings.

use std::collections::BTreeMap;

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use super::defaults::{self as d, is_default};

/// EPG configuration shared by all streams.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields, default)]
pub struct EpgConfig {
    /// EPG sources (XMLTV files and EIT from the signal).
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub sources: Vec<EpgSource>,
    /// XMLTV exports (files and URLs).
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub exports: Vec<EpgExport>,
    /// Global channel id replacement table `{"old-id": "new-id"}` for all sources and exports.
    ///
    /// Order of application: the `id_map` of the source, then this table, then the `id_map` of
    /// the export. Each table is applied once (no chaining inside one table).
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub id_map: BTreeMap<String, String>,
    /// Defaults for the `epg` section of every stream.
    #[serde(skip_serializing_if = "is_default")]
    #[schemars(transform = d::default_schema::<EpgDefaults>)]
    pub defaults: EpgDefaults,
}

/// The kind of an EPG source.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum EpgSourceType {
    /// An XMLTV file (URL or local path).
    #[default]
    Xmltv,
    /// EPG read from the EIT tables of a stream's input.
    Eit,
    /// An EPG that is not XMLTV, delivered by a hook endpoint (`hooks.endpoints` of type
    /// `epg_fetch`) as gammity EPG JSON. See docs/hooks.md.
    Hook,
}

impl EpgSourceType {
    /// The name used in the config (`xmltv`, `eit`).
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Xmltv => "xmltv",
            Self::Eit => "eit",
            Self::Hook => "hook",
        }
    }
}

/// Which EIT tables an `eit` source collects.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum EpgTables {
    /// Tables of the transport stream itself.
    Actual,
    /// Tables about other transport streams.
    Other,
    /// Both.
    #[default]
    Both,
}

/// The keyword `all`, used where either a list or everything can be given.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum AllKeyword {
    /// Everything.
    All,
}

/// Which services an `eit` source collects: `"all"` or a list of service ids.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(untagged)]
pub enum EpgServices {
    /// All services.
    All(AllKeyword),
    /// Only these service ids.
    List(Vec<u16>),
}

/// Which channels an export contains: `"all"` or a list of channel ids.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(untagged)]
pub enum EpgChannels {
    /// All channels of the selected sources.
    All(AllKeyword),
    /// Only these channel ids (after the source and global `id_map`).
    List(Vec<String>),
}

impl Default for EpgChannels {
    fn default() -> Self {
        Self::All(AllKeyword::All)
    }
}

/// One EPG source: an XMLTV file (`url` or `path`), or the EIT of a stream (`stream`) or of
/// a DVB adapter's transponder (`adapter`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct EpgSource {
    /// Unique id, referenced by `streams[].epg.source` and `epg.exports[].sources`.
    pub id: String,
    /// Source type; default `xmltv`.
    #[serde(rename = "type", default, skip_serializing_if = "is_default")]
    #[schemars(transform = d::default_schema::<EpgSourceType>)]
    pub kind: EpgSourceType,
    /// `http(s)` URL of the XMLTV file (plain or gzip). Mutually exclusive with `path`. XMLTV only.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(extend("x-applies-when" = {"type": ["xmltv"]}))]
    pub url: Option<String>,
    /// Local XMLTV file. Mutually exclusive with `url`. XMLTV only.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(extend("x-applies-when" = {"type": ["xmltv"]}))]
    pub path: Option<String>,
    /// Refresh interval in seconds. XMLTV and hook sources.
    #[serde(
        default = "d::epg_refresh_s::get",
        skip_serializing_if = "d::epg_refresh_s::is"
    )]
    #[schemars(transform = d::epg_refresh_s::schema)]
    #[schemars(range(min = 60))]
    #[schemars(extend("x-applies-when" = {"type": ["xmltv", "hook"]}))]
    pub refresh_s: u32,
    /// IANA time zone used for XMLTV times without an offset, for example `Europe/Amsterdam`.
    /// Default: UTC. XMLTV only.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(extend("x-applies-when" = {"type": ["xmltv"]}))]
    pub timezone: Option<String>,
    /// Download timeout in seconds (connect, and between two reads). XMLTV only.
    #[serde(
        default = "d::epg_timeout_s::get",
        skip_serializing_if = "d::epg_timeout_s::is"
    )]
    #[schemars(transform = d::epg_timeout_s::schema)]
    #[schemars(range(min = 1))]
    #[schemars(extend("x-applies-when" = {"type": ["xmltv"]}))]
    pub timeout_s: u32,
    /// Channel id replacement table `{"old-id": "new-id"}`, applied when the source is read.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub id_map: BTreeMap<String, String>,
    /// `eit` only: id of the stream whose signal is read. Exclusive with `adapter`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(extend("x-applies-when" = {"type": ["eit"]}))]
    pub stream: Option<String>,
    /// `eit` only: id of a DVB adapter whose transponder is read: the EIT of every service on
    /// it (actual and other), without tuning to the whole transport stream. Exclusive with
    /// `stream`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(extend("x-applies-when" = {"type": ["eit"]}))]
    pub adapter: Option<String>,
    /// `eit` only: id of an input of that stream (default: the input on air, followed when
    /// the stream switches).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(extend("x-applies-when" = {"type": ["eit"]}))]
    pub input: Option<String>,
    /// `eit` only: which tables to collect (default `both`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(extend("default" = "both"))]
    #[schemars(extend("x-applies-when" = {"type": ["eit"]}))]
    pub tables: Option<EpgTables>,
    /// `eit` only: `"all"` (default) or a list of service ids.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(extend("x-applies-when" = {"type": ["eit"]}))]
    pub services: Option<EpgServices>,
    /// `eit` only: also collect the schedule tables (default true).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(extend("default" = true))]
    #[schemars(extend("x-applies-when" = {"type": ["eit"]}))]
    pub schedule: Option<bool>,
    /// `eit` only: number of days ahead to keep (default 7).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(range(min = 1, max = 14))]
    #[schemars(extend("default" = 7))]
    #[schemars(extend("x-applies-when" = {"type": ["eit"]}))]
    pub days: Option<u32>,
    /// Derived sources only: the id of the `link.upstreams` entry whose guide this source
    /// mirrors. The document is fetched over the signed gammity link instead of through
    /// `url` (which then only says where it comes from). Never written in a config file: the
    /// derivation of the effective config sets it, and a file that sets it is refused.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub link: Option<String>,
    /// `hook` only: id of an `epg_fetch` endpoint in `hooks.endpoints` that delivers the guide
    /// every `refresh_s` seconds, as gammity EPG JSON. See docs/hooks.md.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(extend("x-applies-when" = {"type": ["hook"]}))]
    pub hook: Option<String>,
    /// `hook` only: values sent to the hook with every call (at most 16 entries of 256
    /// characters), for example a region. They are shown in the dashboard and the API: do not
    /// put credentials here.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    #[schemars(extend("x-applies-when" = {"type": ["hook"]}))]
    pub params: BTreeMap<String, String>,
}

/// One XMLTV export, written to a file and/or served over HTTP (not supported yet).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct EpgExport {
    /// Unique id; also the name in the URL (`/epg/{id}.xml`).
    pub id: String,
    /// Ids of the sources to export. Default (empty): all sources.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub sources: Vec<String>,
    /// `"all"` (default) or a list of channel ids as they are in the source (after the
    /// `id_map` of the source and the global one).
    #[serde(default, skip_serializing_if = "is_default")]
    #[schemars(transform = d::default_schema::<EpgChannels>)]
    pub channels: EpgChannels,
    /// Template for the channel id of EIT channels: `{service_id}`, `{tsid}`, `{onid}`,
    /// `{service_name}` (lowercase, dashes), `{stream_id}` (the stream whose `epg` section
    /// points at the channel; without one the default template is used). Without a template
    /// an EIT channel keeps its id in the source, which is `{service_id}.{tsid}.{onid}` after
    /// the `id_map` of the source and the global one. The `xmltv_id` of a stream overrides
    /// both.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub channel_id: Option<String>,
    /// Channel id replacement table, applied last (to the id after the template, the
    /// stream's `xmltv_id` and the source tables). It renames the channel and the
    /// programmes on it.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub id_map: BTreeMap<String, String>,
    /// Number of days of programmes to export.
    #[serde(
        default = "d::epg_export_days::get",
        skip_serializing_if = "d::epg_export_days::is"
    )]
    #[schemars(transform = d::epg_export_days::schema)]
    #[schemars(range(min = 1, max = 14))]
    pub days: u32,
    /// Write `file` gzip-compressed. `/epg/{id}.xml.gz` is always available with `http`.
    #[serde(default, skip_serializing_if = "d::is_false")]
    pub gzip: bool,
    /// Path of the file to write: atomic (a temporary file in the same directory, then a
    /// rename), only when the content changed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub file: Option<String>,
    /// Minimum seconds between two writes of the file.
    #[serde(
        default = "d::epg_write_interval_s::get",
        skip_serializing_if = "d::epg_write_interval_s::is"
    )]
    #[schemars(transform = d::epg_write_interval_s::schema)]
    #[schemars(range(min = 1))]
    pub write_interval_s: u32,
    /// Serve the export at `/epg/{id}.xml` and `/epg/{id}.xml.gz` on the listeners with the
    /// `play` role (access: `auth.play`).
    #[serde(default, skip_serializing_if = "d::is_false")]
    pub http: bool,
}

/// Text encoding of EIT strings.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum EpgCharset {
    /// UTF-8 (DVB prefix 0x15).
    #[default]
    Utf8,
    /// ISO 8859-1 (Latin 1).
    Iso8859_1,
    /// The DVB default table (ISO 6937), no prefix.
    Iso6937,
}

/// EPG settings that can be set globally (`epg.defaults`); every field is optional here.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields, default)]
pub struct EpgDefaults {
    /// Language of the event texts (ISO 639-2). Built-in default: `eng`.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schemars(extend("default" = "eng"))]
    pub language: Option<String>,
    /// Generate EIT present/following. Built-in default: true.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schemars(extend("default" = true))]
    pub present_following: Option<bool>,
    /// Generate EIT schedule. Built-in default: true.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schemars(extend("default" = true))]
    pub schedule: Option<bool>,
    /// Number of days of schedule. Built-in default: 3.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schemars(range(min = 1, max = 14))]
    #[schemars(extend("default" = 3))]
    pub schedule_days: Option<u32>,
    /// Text encoding. Built-in default: `utf8`.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schemars(extend("default" = "utf8"))]
    pub charset: Option<EpgCharset>,
    /// Upper bound of the EIT bitrate in kbit/s. Built-in default: 100.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schemars(range(min = 1))]
    #[schemars(extend("default" = 100))]
    pub max_bitrate_kbps: Option<u32>,
}

/// Per-stream EPG settings; unset fields fall back to `epg.defaults`, then to built-in values.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct StreamEpg {
    /// Id of an entry in `epg.sources`.
    pub source: String,
    /// Channel id in the source, after the `id_map` of the source and the global `id_map`.
    pub channel: String,
    /// Channel id of this stream in exports; overrides the export's `channel_id` template.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub xmltv_id: Option<String>,
    /// Language of the event texts (ISO 639-2).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(extend("default" = "eng"))]
    #[schemars(extend("x-inherits" = true))]
    pub language: Option<String>,
    /// Generate EIT present/following.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(extend("default" = true))]
    #[schemars(extend("x-inherits" = true))]
    pub present_following: Option<bool>,
    /// Generate EIT schedule.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(extend("default" = true))]
    #[schemars(extend("x-inherits" = true))]
    pub schedule: Option<bool>,
    /// Number of days of schedule.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(range(min = 1, max = 14))]
    #[schemars(extend("default" = 3))]
    #[schemars(extend("x-inherits" = true))]
    pub schedule_days: Option<u32>,
    /// Text encoding.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(extend("default" = "utf8"))]
    #[schemars(extend("x-inherits" = true))]
    pub charset: Option<EpgCharset>,
    /// Upper bound of the EIT bitrate in kbit/s.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(range(min = 1))]
    #[schemars(extend("default" = 100))]
    #[schemars(extend("x-inherits" = true))]
    pub max_bitrate_kbps: Option<u32>,
}

impl StreamEpg {
    /// Whether the stream generates EIT of its own from this section. A section that sets both
    /// `present_following` and `schedule` to `false` generates nothing: it only points the
    /// stream at a guide channel (the API, exports and playlists use it) and the EIT of the
    /// input passes through. This is what a stream that mirrors the guide of a gammity
    /// upstream gets when the transport stream it pulls already carries EIT.
    #[must_use]
    pub fn generates_eit(&self) -> bool {
        !(self.present_following == Some(false) && self.schedule == Some(false))
    }
}

/// The EPG settings of a stream with all defaults applied.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EpgResolved {
    /// Language of the event texts (ISO 639-2).
    pub language: String,
    /// Generate EIT present/following.
    pub present_following: bool,
    /// Generate EIT schedule.
    pub schedule: bool,
    /// Number of days of schedule.
    pub schedule_days: u32,
    /// Text encoding.
    pub charset: EpgCharset,
    /// Upper bound of the EIT bitrate in kbit/s.
    pub max_bitrate_kbps: u32,
}

impl StreamEpg {
    /// Apply `defaults` and then the built-in values to the unset fields.
    #[must_use]
    pub fn resolve(&self, defaults: &EpgDefaults) -> EpgResolved {
        EpgResolved {
            language: self
                .language
                .clone()
                .or_else(|| defaults.language.clone())
                .unwrap_or_else(|| "eng".to_owned()),
            present_following: self
                .present_following
                .or(defaults.present_following)
                .unwrap_or(true),
            schedule: self.schedule.or(defaults.schedule).unwrap_or(true),
            schedule_days: self.schedule_days.or(defaults.schedule_days).unwrap_or(3),
            charset: self.charset.or(defaults.charset).unwrap_or_default(),
            max_bitrate_kbps: self
                .max_bitrate_kbps
                .or(defaults.max_bitrate_kbps)
                .unwrap_or(100),
        }
    }
}
