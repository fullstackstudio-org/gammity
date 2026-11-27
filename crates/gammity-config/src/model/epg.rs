//! EPG sources (XMLTV) and per-stream EPG settings.

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use super::defaults::{self as d, is_default};

/// EPG configuration shared by all streams.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields, default)]
pub struct EpgConfig {
    /// XMLTV sources.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub sources: Vec<EpgSource>,
    /// Defaults for the `epg` section of every stream.
    #[serde(skip_serializing_if = "is_default")]
    #[schemars(transform = d::default_schema::<EpgDefaults>)]
    pub defaults: EpgDefaults,
}

/// One XMLTV source: either a URL or a local path.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct EpgSource {
    /// Unique id, referenced by `streams[].epg.source`.
    pub id: String,
    /// `http(s)` URL of the XMLTV file (plain or gzip). Mutually exclusive with `path`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
    /// Local XMLTV file. Mutually exclusive with `url`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub path: Option<String>,
    /// Refresh interval in seconds.
    #[serde(
        default = "d::epg_refresh_s::get",
        skip_serializing_if = "d::epg_refresh_s::is"
    )]
    #[schemars(transform = d::epg_refresh_s::schema)]
    #[schemars(range(min = 60))]
    pub refresh_s: u32,
    /// IANA time zone used for XMLTV times without an offset, for example `Europe/Amsterdam`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub timezone: Option<String>,
    /// Download timeout in seconds.
    #[serde(
        default = "d::epg_timeout_s::get",
        skip_serializing_if = "d::epg_timeout_s::is"
    )]
    #[schemars(transform = d::epg_timeout_s::schema)]
    #[schemars(range(min = 1))]
    pub timeout_s: u32,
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
    pub language: Option<String>,
    /// Generate EIT present/following. Built-in default: true.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub present_following: Option<bool>,
    /// Generate EIT schedule. Built-in default: true.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub schedule: Option<bool>,
    /// Number of days of schedule. Built-in default: 3.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schemars(range(min = 1, max = 14))]
    pub schedule_days: Option<u32>,
    /// Text encoding. Built-in default: `utf8`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub charset: Option<EpgCharset>,
    /// Upper bound of the EIT bitrate in kbit/s. Built-in default: 100.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schemars(range(min = 1))]
    pub max_bitrate_kbps: Option<u32>,
}

/// Per-stream EPG settings; unset fields fall back to `epg.defaults`, then to built-in values.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct StreamEpg {
    /// Id of an entry in `epg.sources`.
    pub source: String,
    /// Channel id in the XMLTV file.
    pub channel: String,
    /// Language of the event texts (ISO 639-2).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub language: Option<String>,
    /// Generate EIT present/following.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub present_following: Option<bool>,
    /// Generate EIT schedule.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub schedule: Option<bool>,
    /// Number of days of schedule.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(range(min = 1, max = 14))]
    pub schedule_days: Option<u32>,
    /// Text encoding.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub charset: Option<EpgCharset>,
    /// Upper bound of the EIT bitrate in kbit/s.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(range(min = 1))]
    pub max_bitrate_kbps: Option<u32>,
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
