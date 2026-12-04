//! Session statistics types of the API: the stored record of a finished viewing session and
//! the answers of `GET /stats/sessions` and `GET /stats/summary`. The record is also the line
//! format of the files under `data_dir/sessions/` (see `docs/statistics.md`).

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

/// One finished client session. Written when the session ends.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct SessionRecord {
    /// Unique id of the record: the start time (Unix milliseconds) and the session number of
    /// that run of gammity.
    pub id: String,
    /// Stream id. For a stream that is transcoded inline this is the stream, also when the
    /// client watched one of its other renditions (see `rendition`).
    pub stream: String,
    /// Only for a stream that is transcoded inline: the part the client watched when it is
    /// not the stream's own (primary) rendition, a rendition id or `source`.
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub rendition: Option<String>,
    /// Display name of the stream when the session ended.
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub stream_name: Option<String>,
    /// Output id that served the client.
    pub output: String,
    /// `http_ts`, `hls`, `dash`, `srt` or `rtmp`.
    pub protocol: String,
    /// The user or token name the access policy admitted the client as.
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub user: Option<String>,
    /// Client IP address; only the network (/24 or /48) when `settings.sessions.record_ip`
    /// is off.
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub ip: Option<String>,
    /// Client `User-Agent` (HTTP protocols).
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub user_agent: Option<String>,
    /// Start, RFC 3339 in UTC with milliseconds.
    pub started_at: String,
    /// End, RFC 3339 in UTC with milliseconds.
    pub ended_at: String,
    /// Seconds between start and end.
    pub duration_s: u64,
    /// Bytes delivered to the client.
    pub bytes: u64,
    /// Why the session ended: `client_closed`, `stream_stopped`, `access_revoked`, `timeout`,
    /// `shutdown`, `slow_consumer`, `closed_by_admin`, `max_duration`,
    /// `replaced_by_newer_session` (a newer session of the same viewer took its place),
    /// `viewer_limit` (the viewer was over its stream limit and the policy refuses the newest),
    /// `token_bound` (the token is bound to a session of another client) or `other`.
    pub end_reason: String,
    /// The viewer id of the signed token that admitted the session (`sub`).
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub viewer: Option<String>,
    /// Name of the known client the address belonged to when the session ended
    /// (`settings.known_clients`). Absent for an address that is not listed.
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub client: Option<String>,
    /// The name the client gave itself (SRT stream id `u`, `client` query parameter); never
    /// checked, see `SessionInfo`.
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub client_claimed: Option<String>,
    /// The application the caller named (SRT stream id `a`); informational only.
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub client_app: Option<String>,
    /// Country of the client address, ISO 3166-1 alpha-2, as the GeoIP database named it when
    /// the session ended (`settings.geoip`). Absent for a private or unknown address, and
    /// when GeoIP is off. Kept also when the address itself is stored only as a network.
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub country: Option<String>,
}

/// One page of `GET /stats/sessions`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct SessionRecords {
    /// The records of this page.
    pub records: Vec<SessionRecord>,
    /// Pass this as `cursor` to get the next page; absent on the last page.
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub next_cursor: Option<String>,
}

/// One row of `GET /stats/summary`: the numbers of one group.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct SummaryRow {
    /// Calendar day (`YYYY-MM-DD`, in the `time_zone` of the summary) the sessions ended on;
    /// present when grouped by `day`.
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub day: Option<String>,
    /// Clock hour the sessions ended in, as the start of that hour with its UTC offset
    /// (`2026-10-25T02:00+01:00`; the repeated hour of a daylight-saving change has two keys);
    /// present when grouped by `hour`.
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub hour: Option<String>,
    /// Stream id; present when grouped by `stream`.
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub stream: Option<String>,
    /// User or token name (empty for sessions without one); present when grouped by `user`.
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub user: Option<String>,
    /// Protocol; present when grouped by `protocol`.
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub protocol: Option<String>,
    /// Known client name (empty for sessions from an address that is not listed); present when
    /// grouped by `client`.
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub client: Option<String>,
    /// Country (ISO 3166-1 alpha-2; empty for sessions without one); present when grouped by
    /// `country`.
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub country: Option<String>,
    /// Sessions in the group.
    pub sessions: u64,
    /// Distinct users (sessions without a user are not counted).
    pub unique_users: u64,
    /// Total watch time in seconds.
    pub watch_seconds: u64,
    /// Average watch time of a session, in seconds.
    pub avg_watch_seconds: f64,
    /// Bytes delivered.
    pub bytes: u64,
    /// Distinct streams the sessions of the group watched.
    pub streams: u64,
    /// Average delivery rate over the watch time, in bits per second (0 without watch time).
    pub avg_bitrate_bps: u64,
    /// The most sessions that were open at the same moment, from the records.
    pub peak_concurrent: u64,
}

/// The numbers over every selected session, without grouping.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct SummaryTotals {
    /// Sessions.
    pub sessions: u64,
    /// Distinct users.
    pub unique_users: u64,
    /// Total watch time in seconds.
    pub watch_seconds: u64,
    /// Average watch time of a session, in seconds.
    pub avg_watch_seconds: f64,
    /// Bytes delivered.
    pub bytes: u64,
    /// Distinct streams watched.
    pub streams: u64,
    /// Average delivery rate over the watch time, in bits per second (0 without watch time).
    pub avg_bitrate_bps: u64,
    /// The most sessions that were open at the same moment.
    pub peak_concurrent: u64,
}

/// Answer of `GET /stats/summary`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct SessionSummary {
    /// Start of the range (inclusive), RFC 3339.
    pub from: String,
    /// End of the range (exclusive), RFC 3339.
    pub to: String,
    /// The time zone the `day` groups (and a date in `from` or `to`) are counted in: the zone
    /// of the server (IANA name such as `Europe/Amsterdam`), or the one asked for with `tz`.
    pub time_zone: String,
    /// The dimensions the rows are grouped by, in order.
    pub group_by: Vec<String>,
    /// One row per group, ordered by the group keys.
    pub rows: Vec<SummaryRow>,
    /// The numbers over everything selected .
    pub totals: SummaryTotals,
    /// True when there were more groups than are returned.
    pub truncated: bool,
}
