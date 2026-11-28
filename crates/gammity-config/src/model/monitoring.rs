//! Monitoring export: push metrics and events to InfluxDB, Zabbix and webhooks.

use std::collections::BTreeMap;

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use super::defaults::{self as d, is_default};
use crate::secret::Secret;

/// The `monitoring` section.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields, default)]
pub struct Monitoring {
    /// Exporters; each one runs independently and never blocks the stream datapath.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub exporters: Vec<Exporter>,
}

/// One exporter. The `type` key selects the variant.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Exporter {
    /// InfluxDB line protocol over HTTP, pushed every `interval_s`.
    Influxdb(InfluxExporter),
    /// JSON events posted to a URL.
    Webhook(WebhookExporter),
    /// Zabbix sender protocol to a trapper port, pushed every `interval_s`.
    Zabbix(ZabbixExporter),
}

impl Exporter {
    /// The exporter id, unique within `monitoring.exporters`.
    #[must_use]
    pub fn id(&self) -> &str {
        match self {
            Self::Influxdb(e) => &e.id,
            Self::Webhook(e) => &e.id,
            Self::Zabbix(e) => &e.id,
        }
    }

    /// The value of the `type` key.
    #[must_use]
    pub fn kind(&self) -> &'static str {
        match self {
            Self::Influxdb(_) => "influxdb",
            Self::Webhook(_) => "webhook",
            Self::Zabbix(_) => "zabbix",
        }
    }

    /// Whether the exporter is enabled.
    #[must_use]
    pub fn enabled(&self) -> bool {
        match self {
            Self::Influxdb(e) => e.enabled,
            Self::Webhook(e) => e.enabled,
            Self::Zabbix(e) => e.enabled,
        }
    }
}

/// Which InfluxDB write API to use.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum InfluxApi {
    /// `POST /api/v2/write?org=..&bucket=..` with an API token.
    #[default]
    V2,
    /// `POST /write?db=..` (InfluxDB 1.x), optionally with a user name and password.
    V1,
}

/// InfluxDB exporter.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct InfluxExporter {
    /// Unique id.
    #[schemars(regex(pattern = r"^[a-z0-9][a-z0-9_-]{0,63}$"))]
    pub id: String,
    /// Disabled exporters do not run.
    #[serde(default = "d::yes::get", skip_serializing_if = "d::yes::is")]
    #[schemars(transform = d::yes::schema)]
    pub enabled: bool,
    /// Base URL of the server, for example `http://influx.example.net:8086`.
    pub url: String,
    /// Write API. Default: `v2`.
    #[serde(default, skip_serializing_if = "is_default")]
    #[schemars(transform = d::default_schema::<InfluxApi>)]
    pub api: InfluxApi,
    /// Organization (`v2`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub org: Option<String>,
    /// Bucket (`v2`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bucket: Option<String>,
    /// Database (`v1`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub database: Option<String>,
    /// API token (`v2`), sent as `Authorization: Token ...`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub token: Option<Secret>,
    /// User name (`v1` with authentication).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub username: Option<String>,
    /// Password (`v1` with authentication).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub password: Option<Secret>,
    /// Seconds between two pushes. Default: 10.
    #[serde(
        default = "d::monitoring_interval_s::get",
        skip_serializing_if = "d::monitoring_interval_s::is"
    )]
    #[schemars(transform = d::monitoring_interval_s::schema)]
    #[schemars(range(min = 1))]
    pub interval_s: u32,
    /// Timeout of one request, in seconds. Default: 5.
    #[serde(
        default = "d::monitoring_timeout_s::get",
        skip_serializing_if = "d::monitoring_timeout_s::is"
    )]
    #[schemars(transform = d::monitoring_timeout_s::schema)]
    #[schemars(range(min = 1))]
    pub timeout_s: u32,
    /// Tags added to every point (for example `{"site": "headend-1"}`).
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub tags: BTreeMap<String, String>,
}

/// An event a webhook can be told about.
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize, JsonSchema,
)]
#[serde(rename_all = "snake_case")]
pub enum WebhookEvent {
    /// A stream came on air.
    StreamOnair,
    /// A stream went off air.
    StreamOffair,
    /// The input on air changed.
    InputSwitch,
    /// An input became unavailable.
    InputDown,
    /// An input became available again.
    InputUp,
    /// Every input of a stream failed.
    AllFailed,
    /// A stream's continuity errors over the last minute reached `errors_threshold`.
    ErrorsHigh,
    /// A client session started. Only sent when listed in `events`.
    SessionStart,
    /// A client session ended, with its duration and bytes. Only sent when listed in `events`.
    SessionEnd,
    /// The picture of a stream turned black (quality monitoring).
    BlackStart,
    /// The picture is no longer black.
    BlackEnd,
    /// The picture froze.
    FreezeStart,
    /// The picture moves again.
    FreezeEnd,
    /// An audio track went silent.
    SilenceStart,
    /// An audio track has sound again.
    SilenceEnd,
    /// The loudness of an audio track left the target range.
    LoudnessOutOfRange,
    /// The loudness of an audio track is back in the target range.
    LoudnessInRange,
}

impl WebhookEvent {
    /// Stable lowercase name, as it appears in the posted JSON.
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::StreamOnair => "stream_onair",
            Self::StreamOffair => "stream_offair",
            Self::InputSwitch => "input_switch",
            Self::InputDown => "input_down",
            Self::InputUp => "input_up",
            Self::AllFailed => "all_failed",
            Self::ErrorsHigh => "errors_high",
            Self::SessionStart => "session_start",
            Self::SessionEnd => "session_end",
            Self::BlackStart => "black_start",
            Self::BlackEnd => "black_end",
            Self::FreezeStart => "freeze_start",
            Self::FreezeEnd => "freeze_end",
            Self::SilenceStart => "silence_start",
            Self::SilenceEnd => "silence_end",
            Self::LoudnessOutOfRange => "loudness_out_of_range",
            Self::LoudnessInRange => "loudness_in_range",
        }
    }

    /// Every event.
    pub const ALL: [Self; 17] = [
        Self::StreamOnair,
        Self::StreamOffair,
        Self::InputSwitch,
        Self::InputDown,
        Self::InputUp,
        Self::AllFailed,
        Self::ErrorsHigh,
        Self::SessionStart,
        Self::SessionEnd,
        Self::BlackStart,
        Self::BlackEnd,
        Self::FreezeStart,
        Self::FreezeEnd,
        Self::SilenceStart,
        Self::SilenceEnd,
        Self::LoudnessOutOfRange,
        Self::LoudnessInRange,
    ];
}

/// Webhook exporter: `POST`s one JSON object per event.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct WebhookExporter {
    /// Unique id.
    #[schemars(regex(pattern = r"^[a-z0-9][a-z0-9_-]{0,63}$"))]
    pub id: String,
    /// Disabled exporters do not run.
    #[serde(default = "d::yes::get", skip_serializing_if = "d::yes::is")]
    #[schemars(transform = d::yes::schema)]
    pub enabled: bool,
    /// URL that receives the events.
    pub url: String,
    /// Extra request headers (for example an `Authorization` header).
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub headers: BTreeMap<String, Secret>,
    /// Events to send. Default: all of them, except `session_start` and `session_end`, which
    /// are only sent when listed here (they are one event per viewer).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub events: Vec<WebhookEvent>,
    /// Send `errors_high` when a stream's continuity errors over the last minute reach this
    /// number. Without it `errors_high` is never sent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(range(min = 1))]
    pub errors_threshold: Option<u32>,
    /// Timeout of one request, in seconds. Default: 5.
    #[serde(
        default = "d::monitoring_timeout_s::get",
        skip_serializing_if = "d::monitoring_timeout_s::is"
    )]
    #[schemars(transform = d::monitoring_timeout_s::schema)]
    #[schemars(range(min = 1))]
    pub timeout_s: u32,
    /// How often a failed delivery is retried (with exponential backoff, 1 s up to 60 s)
    /// before the event is dropped. Default: 5.
    #[serde(
        default = "d::webhook_retries::get",
        skip_serializing_if = "d::webhook_retries::is"
    )]
    #[schemars(transform = d::webhook_retries::schema)]
    pub retries: u32,
    /// Maximum number of events waiting for delivery; the oldest are dropped when the
    /// receiver is too slow. Default: 1000.
    #[serde(
        default = "d::webhook_queue::get",
        skip_serializing_if = "d::webhook_queue::is"
    )]
    #[schemars(transform = d::webhook_queue::schema)]
    #[schemars(range(min = 1))]
    pub queue: u32,
}

/// Zabbix exporter (Zabbix sender protocol, "trapper" items).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ZabbixExporter {
    /// Unique id.
    #[schemars(regex(pattern = r"^[a-z0-9][a-z0-9_-]{0,63}$"))]
    pub id: String,
    /// Disabled exporters do not run.
    #[serde(default = "d::yes::get", skip_serializing_if = "d::yes::is")]
    #[schemars(transform = d::yes::schema)]
    pub enabled: bool,
    /// Address of the Zabbix server or proxy trapper, `host:port` (port 10051 when omitted).
    pub address: String,
    /// Name of the host in Zabbix that owns the trapper items.
    pub host: String,
    /// Seconds between two pushes. Default: 60.
    #[serde(
        default = "d::zabbix_interval_s::get",
        skip_serializing_if = "d::zabbix_interval_s::is"
    )]
    #[schemars(transform = d::zabbix_interval_s::schema)]
    #[schemars(range(min = 1))]
    pub interval_s: u32,
    /// Timeout of one push, in seconds. Default: 5.
    #[serde(
        default = "d::monitoring_timeout_s::get",
        skip_serializing_if = "d::monitoring_timeout_s::is"
    )]
    #[schemars(transform = d::monitoring_timeout_s::schema)]
    #[schemars(range(min = 1))]
    pub timeout_s: u32,
}
