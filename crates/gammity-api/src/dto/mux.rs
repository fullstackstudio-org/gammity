//! Multiplex types of the API (task 6.2g): the table rows, the detail status, the WebSocket
//! messages of the topics `multiplexes` and `multiplex:<id>`, and the write reply.

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use super::{AnalyzerInfo, OutputInfo, PsiDetail, SessionInfo, StreamState};

/// Overall state of a multiplex.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum MuxState {
    /// At least one service is on air.
    Onair,
    /// Enabled and running, but no service is on air.
    Error,
    /// Disabled in the config.
    Off,
    /// Just started or applied; no service on air yet.
    Starting,
}

/// State of one service of a multiplex.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum MuxServiceState {
    /// No PMT yet, or the stream does not deliver (it is off or stalled).
    Waiting,
    /// On air.
    Running,
    /// Its PIDs clash with another service, or no PID block was free.
    PidConflict,
    /// Packets were dropped in the last second (more than `delay_ms` late, or the queue was
    /// full).
    Overflow,
}

/// One row of the multiplex table.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct MuxRow {
    /// Multiplex id.
    pub id: String,
    /// Display name (the id when the config has no name).
    pub name: String,
    /// Free-form description from the config.
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub description: Option<String>,
    /// Tags from the config.
    pub tags: Vec<String>,
    /// Whether the multiplex is enabled in the config.
    pub enabled: bool,
    /// Overall state.
    pub status: MuxState,
    /// Short reason when the state is `error`.
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub issue: Option<String>,
    /// `transport_stream_id`.
    pub tsid: u16,
    /// `original_network_id`.
    pub onid: u16,
    /// `network_id` of the NIT, when set.
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub network_id: Option<u16>,
    /// Network name of the NIT, when set.
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub network_name: Option<String>,
    /// The configured constant bitrate, bits per second.
    pub target_bitrate_bps: u64,
    /// The measured bitrate of the outgoing transport stream, bits per second.
    pub bitrate_bps: u64,
    /// Bits per second of service packets over the last second.
    pub payload_bps: u64,
    /// Bits per second of PAT, PMT, SDT, NIT, TDT and TOT packets.
    pub si_bps: u64,
    /// Bits per second of EIT packets.
    pub eit_bps: u64,
    /// Bits per second of null packets (the unused part of the bitrate).
    pub null_bps: u64,
    /// Configured services.
    pub services_total: u32,
    /// Services on air.
    pub services_running: u32,
    /// Services that wait for their stream.
    pub services_waiting: u32,
    /// Services with a PID conflict or an overflow.
    pub services_problem: u32,
    /// Configured outputs that are enabled.
    pub outputs_total: u32,
    /// Outputs that run.
    pub outputs_running: u32,
    /// Client sessions of the multiplex.
    pub sessions: u32,
    /// Continuity errors in the outgoing stream (should stay 0).
    pub cc_errors: u64,
}

/// One service of a multiplex.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct MuxServiceInfo {
    /// `service_id` in the multiplex.
    pub service_id: u16,
    /// Id of the stream that supplies the service.
    pub stream: String,
    /// Name of that stream (its id when it has no name or does not exist).
    pub stream_name: String,
    /// The state of that stream; absent when the config has no such stream.
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub stream_status: Option<StreamState>,
    /// Program taken from the stream, when set.
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub pnr: Option<u16>,
    /// The service name in the SDT: the configured name, else the name in the SDT the
    /// multiplex sends, else the stream name.
    pub name: String,
    /// Logical channel number.
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub lcn: Option<u16>,
    /// `visible_service_flag`.
    pub visible: bool,
    /// DVB service type, when configured.
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub service_type: Option<u8>,
    /// How its EIT is produced: `auto`, `pass` or `off`.
    pub eit: String,
    /// State.
    pub state: MuxServiceState,
    /// First PID of the service's block (auto PID mode).
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub pid_base: Option<u16>,
    /// Last PID of the service's block.
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub pid_end: Option<u16>,
    /// Bits per second the service sent over the last second.
    pub bitrate_bps: u64,
    /// Offset of the service's clock model against the local clock, parts per million.
    pub clock_offset_ppm: f64,
    /// Time the last PCR packet waited in the multiplexer, milliseconds.
    pub queue_time_ms: f64,
    /// Packets waiting in the queue.
    pub queue_packets: u64,
    /// Packets that missed their due time and went into the next free slot.
    pub late_packets: u64,
    /// Packets dropped: more than `delay_ms` late, or the queue was full.
    pub overflow_dropped: u64,
    /// Times the clock model was re-anchored (PCR jump, discontinuity, input switch).
    pub clock_resync: u64,
    /// Packets lost on the stream bus (the multiplexer could not keep up).
    pub input_lagged: u64,
    /// Elementary streams left out because their group in the PID block was full.
    pub pid_block_exhausted: u64,
    /// Simulcrypt scrambling, when the service has `scramble`.
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub scramble: Option<super::ScrambleInfo>,
}

/// PID assignment of a multiplex.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct MuxPidsInfo {
    /// `auto` or `preserve`.
    pub mode: String,
    /// First PID of the first block.
    pub start: u16,
    /// PIDs per block.
    pub block: u16,
}

/// What the outgoing transport stream says about its own SI tables, read by the analyzer
/// of the multiplex.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct MuxSiInfo {
    /// Version of the PAT.
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub pat_version: Option<u8>,
    /// Number of programs in the PAT.
    pub pat_programs: u32,
    /// Version of the SDT actual.
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub sdt_version: Option<u8>,
    /// Number of services in the SDT actual.
    pub sdt_services: u32,
    /// Version of the NIT actual.
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub nit_version: Option<u8>,
    /// Number of transport streams in the NIT actual.
    pub nit_transport_streams: u32,
    /// Services with an EIT present/following.
    pub eit_services: u32,
    /// The TOT is present.
    pub tot: bool,
    /// Time from the TDT/TOT of the multiplex, Unix milliseconds.
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub time_ms: Option<i64>,
}

/// Counters of the multiplexer.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct MuxCounters {
    /// Packets sent (CBR slots filled); restarts of the mux task begin again at zero.
    pub slots: u64,
    /// Slots that carried a service packet.
    pub payload_packets: u64,
    /// Slots that carried PAT, PMT, SDT, NIT, TDT or TOT.
    pub si_packets: u64,
    /// Slots that carried an EIT packet.
    pub eit_packets: u64,
    /// Slots that carried a null packet.
    pub null_packets: u64,
    /// Times the multiplexer fell more than a second behind and skipped slots.
    pub slot_skips: u64,
    /// EIT sections that waited for the `eit.max_kbps` budget.
    pub eit_deferred: u64,
    /// Passed EIT sections dropped because the EIT queue was full.
    pub eit_dropped: u64,
    /// Times the mux task was started.
    pub starts: u64,
    /// Restarts after a failure.
    pub restarts: u64,
    /// Restarts because bitrate, delay or PID settings changed, or one was asked for.
    pub planned_restarts: u64,
    /// Panics of the mux task.
    pub panics: u64,
    /// Panics of ingest tasks.
    pub ingest_panics: u64,
}

/// Everything about one multiplex (`GET /multiplexes/{id}/status`, `multiplex.detail`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct MuxStatus {
    /// The table row of this multiplex.
    pub summary: MuxRow,
    /// Problems found while building the multiplex.
    pub warnings: Vec<String>,
    /// `delay_ms` of the config.
    pub delay_ms: u32,
    /// PID assignment of the config.
    pub pids: MuxPidsInfo,
    /// The services, in config order.
    pub services: Vec<MuxServiceInfo>,
    /// All outputs.
    pub outputs: Vec<OutputInfo>,
    /// Numbers of the outgoing transport stream (without the PSI model).
    pub analyzer: AnalyzerInfo,
    /// The SI tables of the outgoing stream.
    pub si: MuxSiInfo,
    /// Counters of the multiplexer.
    pub counters: MuxCounters,
    /// Client sessions of this multiplex.
    pub sessions: Vec<SessionInfo>,
    /// In a cluster, for a multiplex placed by the scheduler (`placement`, or pinned to one
    /// node by `cluster.nodes`): its job `mux:<id>`, where it runs or why it waits. Only in
    /// `GET /multiplexes/{id}/status`, not in `multiplex.detail`.
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub cluster: Option<super::ClusterJobView>,
}

/// `GET /multiplexes/{id}/psi`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct MuxPsiResponse {
    /// Multiplex id.
    pub multiplex: String,
    /// The tree of the outgoing stream; absent until a table was received.
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub tree: Option<PsiDetail>,
}

/// `GET /multiplexes/{id}/pids`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct MuxPidsResponse {
    /// Multiplex id.
    pub multiplex: String,
    /// Numbers and per-PID table of the outgoing stream.
    pub analyzer: AnalyzerInfo,
}

/// All multiplexes (`multiplexes.snapshot`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct MuxesSnapshot {
    /// Sequence number; updates with a lower or equal number are already included.
    pub seq: u64,
    /// All multiplexes in config order.
    pub multiplexes: Vec<MuxRow>,
}

/// Changed multiplexes (`multiplexes.update`, once per second).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct MuxesUpdate {
    /// Sequence number.
    pub seq: u64,
    /// Full rows of the multiplexes that changed.
    pub changed: Vec<MuxRow>,
    /// Ids of multiplexes that no longer exist.
    pub removed: Vec<String>,
    /// All multiplex ids in config order, only when the order or the set changed.
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub order: Option<Vec<String>>,
}

/// `multiplex.detail`: the numbers of one multiplex, once per second to clients subscribed
/// to `multiplex:<id>`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct MuxDetail {
    /// Multiplex id.
    pub multiplex: String,
    /// Server time, Unix milliseconds.
    pub time_ms: u64,
    /// Everything about the multiplex, as `GET /multiplexes/{id}/status` returns it.
    pub status: MuxStatus,
}

/// `multiplex.psi`: the PSI/SI tree of the outgoing stream changed (or was first sent after
/// subscribing to `multiplex:<id>`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct MuxPsi {
    /// Multiplex id.
    pub multiplex: String,
    /// The tree; absent when it was cleared.
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub tree: Option<PsiDetail>,
}

/// Data of a successful multiplex mutation.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, JsonSchema)]
pub struct MuxWrite {
    /// The multiplex id.
    pub id: String,
    /// The new short revision.
    pub revision: String,
}
