//! Hook types of the API: the status of the endpoints (`GET /hooks`), the script switch and
//! the answer of a test call. URLs, header values, secrets and answer bodies never appear here.

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use super::TestResponse;

/// Answer of `GET /hooks`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct HooksStatus {
    /// The script switch as this process runs it.
    pub scripts: HookScriptsStatus,
    /// The endpoints of the running config, in file order.
    pub endpoints: Vec<HookEndpointStatus>,
}

/// The switch for local scripts (`settings.hook_scripts`). It can only be changed in the config
/// file and is read at start.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct HookScriptsStatus {
    /// Script endpoints run in this process.
    pub enabled: bool,
    /// The directory scripts are looked up in.
    pub dir: String,
    /// The user scripts run as (a name, or the numeric id when it has none). Only while the
    /// switch is on.
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub user: Option<String>,
    /// The config file says something else than this process runs: restart to apply it.
    pub restart_required: bool,
}

/// One endpoint of `hooks.endpoints` with what it did since it was built.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct HookEndpointStatus {
    /// Endpoint id.
    pub id: String,
    /// The hook point it serves: `input_resolve`, `config_validate`, `epg_fetch`,
    /// `output_resolve`, `session_events`, `source_discover`, `input_select`, `play_redirect`,
    /// `stream_metadata`, `scte35_decide`, `alert_enrich`, `record_done` or `config_changed`.
    #[serde(rename = "type")]
    pub kind: String,
    /// How it is reached: `http` or `script`.
    pub transport: String,
    /// Whether the config enables it.
    pub enabled: bool,
    /// `idle` (not called yet), `ok`, `failing`, `open` (the breaker waits before the next try)
    /// or `broken` (the definition cannot be used).
    pub state: HookState,
    /// Why a `broken` endpoint cannot be used.
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub error: Option<String>,
    /// What uses it: the inputs and outputs that name it (`<stream>/<input>`,
    /// `<stream>/<output>`), the EPG sources of type `hook` that name it (`epg:<id>`), the
    /// provisioning sources that name it (`provisioning:<id>`), the streams that ask it which
    /// input to prefer (`select:<stream>`) or what to do with an ad break (`scte35:<stream>`),
    /// the balancer when it asks it where to send viewers (`balancer`) and the alert exporters
    /// that ask it for more detail (`exporter:<id>`).
    pub bindings: Vec<String>,
    /// The queue of an endpoint of the notify class (`session_events`, `record_done`,
    /// `config_changed`); absent for the others.
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub queue: Option<HookQueue>,
    /// Calls so far, whatever the result.
    pub calls: u64,
    /// Calls that were answered (an answer or "no opinion").
    pub ok: u64,
    /// Calls the endpoint refused on purpose (a `4xx`).
    pub refused: u64,
    /// Calls that failed.
    pub errors: u64,
    /// Calls without an answer in time.
    pub timeouts: u64,
    /// Calls not sent because the breaker was open.
    pub breaker_open: u64,
    /// Answers taken from the cache instead of a call.
    pub cache_hits: u64,
    /// Old answers used because the endpoint failed.
    pub stale_served: u64,
    /// Calls running now.
    pub in_flight: u64,
    /// The last call.
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub last_call: Option<HookLastCall>,
    /// The last failure.
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub last_error: Option<HookLastError>,
    /// For an `input_select` endpoint: what each stream that asks it was told and how often
    /// the answer was no good. Absent for the other types and while no stream asks.
    #[serde(skip_serializing_if = "Vec::is_empty", default)]
    pub select: Vec<HookSelectStream>,
}

/// What an `input_select` endpoint advised for one stream (`streams[].backup.select`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct HookSelectStream {
    /// The stream.
    pub stream: String,
    /// When the hook was asked last, RFC 3339.
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub last_asked: Option<String>,
    /// Why it was asked then: `start`, `health`, `switch` or `interval`.
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub last_reason: Option<String>,
    /// How the last question ended: `advice` (an advice is in force), `no_opinion` or
    /// `failed` (no usable answer; an earlier advice runs out by its own lifetime).
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub outcome: Option<String>,
    /// What went wrong at the last question that failed, until a question works.
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub error: Option<String>,
    /// The input the advice prefers, while an advice is in force.
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub prefer: Option<String>,
    /// The inputs the advice avoids, while an advice is in force.
    #[serde(skip_serializing_if = "Vec::is_empty", default)]
    pub avoid: Vec<String>,
    /// When the advice lapses, RFC 3339.
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub until: Option<String>,
    /// Questions asked since the task started.
    pub asked: u64,
    /// Of those, the ones that gave no usable answer.
    pub failed: u64,
}

/// The queue of a notify endpoint: events wait here (in memory and in the spool on disk)
/// until the receiver acknowledges them.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct HookQueue {
    /// Events not delivered yet (hand-off queue and spool).
    pub queued: u64,
    /// Bytes in the spool on disk.
    pub spooled_bytes: u64,
    /// Age in seconds of the oldest event not delivered; absent when nothing waits.
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub oldest_s: Option<u64>,
    /// Events the receiver acknowledged since the endpoint was built.
    pub delivered: u64,
    /// Events lost, by reason.
    pub dropped: HookDropped,
    /// The `seq` of the last event queued.
    pub last_seq: u64,
    /// Why the spool is not on disk or the disk fails (events then wait in memory only, or
    /// are dropped); absent while it works.
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub degraded: Option<String>,
}

/// Events a notify endpoint lost, by reason.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize, JsonSchema)]
pub struct HookDropped {
    /// The hand-off queue was full: events came in faster than the disk took them.
    pub queue_full: u64,
    /// The oldest events, dropped to keep the spool within `spool_mb`.
    pub spool_full: u64,
    /// Older than `max_age_s`.
    pub expired: u64,
    /// The receiver refused the batch (a `4xx` other than `408` and `429`).
    pub refused: u64,
    /// Lost to a failing disk.
    pub disk_error: u64,
}

/// The state of an endpoint.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum HookState {
    /// Not called yet.
    Idle,
    /// The last call worked.
    Ok,
    /// The last call failed; the breaker is still closed.
    Failing,
    /// The breaker is open: calls wait before the next try.
    Open,
    /// The definition cannot be used (an unresolvable secret, scripts off).
    Broken,
}

/// The last call of an endpoint.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct HookLastCall {
    /// When it ended, RFC 3339.
    pub at: String,
    /// How long it took.
    pub duration_ms: u64,
    /// `ok`, `refused`, `error`, `timeout` or `breaker_open`.
    pub result: String,
}

/// The last failure of an endpoint.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct HookLastError {
    /// When, RFC 3339.
    pub at: String,
    /// What went wrong, without addresses, bodies or header values.
    pub message: String,
}

/// Answer of `POST /hooks/test`: the usual test answer plus the facts of the call.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct HookTestResponse {
    /// The headline and the facts (the same as every "Save & test").
    #[serde(flatten)]
    pub test: TestResponse,
    /// Why the call failed or was refused; absent when it worked.
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub error: Option<String>,
    /// How long the call took.
    pub duration_ms: u64,
    /// The HTTP status of the answer; absent for a script and when nothing was answered.
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub status: Option<u16>,
}

/// What the `resolve` of an input or an output made of its address, in the stream state.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ResolveInfo {
    /// The endpoint the input or output is bound to.
    pub hook: String,
    /// `resolving`, `fresh`, `cached`, `stale`, `configured` or `failed`.
    pub state: String,
    /// When the state was set, Unix milliseconds.
    pub at: u64,
    /// Seconds until the address in use expires.
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub expires_in_s: Option<u64>,
    /// Host and port of the address in use; never the address itself.
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub host: Option<String>,
    /// Why there is no address.
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub error: Option<String>,
}
