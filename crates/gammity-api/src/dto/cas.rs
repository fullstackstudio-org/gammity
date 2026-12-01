//! Conditional-access types of the API (tasks 8.7 and 8.13): the descrambling of an input, the
//! softcams, the Simulcrypt scrambling of streams and multiplex services, and the CA systems
//! with their ECMG channels and EMM generators. Only counters, states, PIDs and CAIDs: never keys, control words, ECM or EMM
//! content, passwords or DES keys (CAS-AD-10).

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

/// How an input descrambles.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum DescrambleModeInfo {
    /// BISS mode 1.
    Biss,
    /// BISS mode E.
    BissE,
    /// Softcam (newcamd).
    Cam,
    /// DVB-CI module.
    Ci,
}

/// State of the descrambling of an input.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum DescrambleStateInfo {
    /// The input is not on air.
    Off,
    /// No usable key yet.
    WaitingKey,
    /// Scrambled packets are descrambled.
    Descrambling,
    /// The key does not descramble the stream.
    BadKey,
    /// This build cannot descramble with this mode.
    NotSupported,
    /// DVB-CI: the program does not fit `max_services` of the module.
    CiLimit,
}

/// Trust in the key of the packets last seen scrambled.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum KeyStateInfo {
    /// No key for that parity.
    Missing,
    /// A key that has not produced a PES start yet; its packets are held back.
    Unverified,
    /// A changed key from an already verified source, used before its first PES start.
    Provisional,
    /// The key produced a PES start.
    Verified,
    /// The key was recognised as wrong.
    Bad,
}

/// Why a `cam` input has no control words. newcamd answers carry no reason text, so this is
/// the kind of answer.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum EcmFailureInfo {
    /// The softcam answered without control words (OSCam: not found, an unsubscribed channel,
    /// a rejected group, no matching reader).
    NotFound,
    /// No answer within `ecm_timeout_ms`.
    Timeout,
    /// The connection went down before the answer.
    ConnectionLost,
    /// The ECM could not be sent.
    Rejected,
    /// No connected softcam accepts the CAID.
    NoSoftcam,
}

/// Since when and why an input is served by a backup softcam instead of its primary.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct CamFailoverInfo {
    /// When the input left its primary softcam, Unix milliseconds.
    pub since_ms: u64,
    /// The primary softcam (the first of `cams`).
    pub primary: String,
    /// Why the primary is not in charge (the kind of answer it gave).
    pub reason: EcmFailureInfo,
}

/// Softcam numbers of one `cam` input.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct DescrambleEcmInfo {
    /// Requests sent to a softcam (retries included).
    pub requests: u64,
    /// ECMs not sent because the same ECM was answered, in flight or waiting already.
    pub deduped: u64,
    /// ECMs not sent (yet) because their channel waited (backoff or demotion) or another
    /// channel delivered.
    pub suppressed: u64,
    /// Requests a full softcam connection queue did not take (asked again shortly).
    pub busy: u64,
    /// Why the input has no control words now (absent while they arrive).
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub failure: Option<EcmFailureInfo>,
    /// Answers with control words (cache hits included).
    pub ok: u64,
    /// Empty answers.
    pub empty: u64,
    /// Requests that timed out (in `parallel` mode: neither softcam answered).
    pub timeouts: u64,
    /// `parallel` mode: time-outs of one softcam of the pair while the other answered (they
    /// count against that softcam, not as failed requests).
    #[serde(default)]
    pub leg_timeouts: u64,
    /// Requests lost to a connection that went down.
    pub failed: u64,
    /// ECMs without a connected softcam that fits.
    pub no_cam: u64,
    /// ECMs answered from the cache.
    pub cache_hits: u64,
    /// ECMs that joined a request already in flight.
    pub joined: u64,
    /// ECMs not sent because of `skip_ecm`.
    pub skipped: u64,
    /// Changes of the softcam in charge.
    pub cam_switches: u64,
    /// Response time of the last answer, in ms.
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub last_ms: Option<u64>,
}

/// Where the descrambling of an input is set.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum DescrambleSourceInfo {
    /// The input's own `descramble`.
    Input,
    /// The default of the input's adapter.
    Adapter,
    /// The global default.
    Global,
}

/// The descrambling of one input (`descramble` in an input of the stream status).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct DescrambleInfo {
    /// Mode.
    pub mode: DescrambleModeInfo,
    /// Whether the mode was verified against real equipment (BISS mode E is not).
    pub hardware_verified: bool,
    /// State.
    pub state: DescrambleStateInfo,
    /// Trust in the key in use.
    pub key: KeyStateInfo,
    /// The input's raw TS carries scrambled packets.
    pub scrambled_before: bool,
    /// The outgoing stream still carries scrambled packets.
    pub scrambled_after: bool,
    /// Scrambled packets that reached the descrambler.
    pub scrambled_packets: u64,
    /// Packets descrambled.
    pub descrambled_packets: u64,
    /// Scrambled packets without a usable key (missing, unverified or wrong).
    pub missing_key_packets: u64,
    /// Of those, removed (`on_missing_key = "drop"`).
    pub dropped_packets: u64,
    /// Times a key was recognised as wrong.
    pub bad_key: u64,
    /// Key changes.
    pub cw_changes: u64,
    /// Key halves used provisionally (from the source of an already verified key).
    pub provisional_keys: u64,
    /// ECM sections with new content.
    pub ecm_sections: u64,
    /// The last key change, Unix milliseconds.
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub last_cw_change_ms: Option<u64>,
    /// ECM PID of the key in use (softcam).
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub ecm_pid: Option<u16>,
    /// CAID of that ECM (softcam).
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub caid: Option<u16>,
    /// The softcam in charge.
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub active_cam: Option<String>,
    /// The softcams of a `cam` input, in order of preference.
    #[serde(skip_serializing_if = "Vec::is_empty", default)]
    pub cams: Vec<String>,
    /// The input asks the first two connected softcams at once (`mode: parallel`).
    #[serde(skip_serializing_if = "std::ops::Not::not", default)]
    pub parallel: bool,
    /// Set while a backup softcam is in charge: since when, and why the primary is not.
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub failover: Option<CamFailoverInfo>,
    /// Where the descrambling in force is set: `input` (its own `descramble`), `adapter` (the
    /// default of its adapter) or `global` (the top-level `descramble`).
    pub source: DescrambleSourceInfo,
    /// The adapter whose default this input uses (`source` is `adapter`).
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub inherited_from: Option<String>,
    /// Softcam numbers of a `cam` input.
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub ecm: Option<DescrambleEcmInfo>,
}

/// Conditional access of a stream at a glance (`ca` in the stream rows).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum CaBadge {
    /// The input on air is clear.
    Clear,
    /// The input on air is descrambled and the output is clear.
    Descrambled,
    /// The outgoing stream carries scrambled packets.
    ScrambledOut,
    /// The input on air descrambles but has no usable key.
    KeyProblem,
}

/// Connection state of a softcam.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum SoftcamState {
    /// Connecting or logging in.
    Connecting,
    /// Logged in; ECMs are served.
    Connected,
    /// The server refused the login (user, password or DES key).
    LoginFailed,
    /// Not connected; a new attempt follows.
    Down,
    /// Disabled in the config.
    Disabled,
}

/// ECM numbers of a softcam (all its connections).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct SoftcamEcmStats {
    /// ECM requests sent.
    pub requests: u64,
    /// Answers with control words.
    pub ok: u64,
    /// Empty answers.
    pub empty: u64,
    /// Requests without an answer in time.
    pub timeouts: u64,
    /// ECMs not sent because the same ECM was answered, in flight or waiting already.
    pub deduped: u64,
    /// ECMs not sent (yet) because their channel waited (backoff or demotion) or another
    /// channel delivered.
    pub suppressed: u64,
    /// Requests that had to wait for the cap `max_ecm_per_s` of the connection.
    pub capped: u64,
    /// Response time of the last answer, in ms.
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub last_ms: Option<u32>,
    /// Mean response time, in ms.
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub avg_ms: Option<u32>,
    /// 95th percentile of the last 128 response times, in ms.
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub p95_ms: Option<u32>,
}

/// A stream input that uses a softcam.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct SoftcamUser {
    /// Stream id.
    pub stream: String,
    /// Input id.
    pub input: String,
    /// Position of this softcam in the input's `cams` (0 = first choice).
    pub rank: u32,
    /// This softcam is in charge for the input now.
    pub active: bool,
    /// The input is served by a later softcam because this one failed.
    pub failed_over: bool,
}

/// One softcam (`GET /softcams`, `cas.snapshot`, `cas.update`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct SoftcamInfo {
    /// Softcam id.
    pub id: String,
    /// Display name.
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub name: Option<String>,
    /// Enabled in the config.
    pub enabled: bool,
    /// Protocol (`newcamd`).
    pub kind: String,
    /// Server host.
    pub host: String,
    /// Server port.
    pub port: u16,
    /// Connection state (of the first connection with `split_cam`).
    pub state: SoftcamState,
    /// Open connections (more than one with `split_cam`).
    pub connections: u32,
    /// One connection per input.
    pub split_cam: bool,
    /// CAID of the card.
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub caid: Option<u16>,
    /// Provider idents of the card.
    pub providers: Vec<u32>,
    /// Successful logins.
    pub connects: u64,
    /// ECM numbers.
    pub ecm: SoftcamEcmStats,
    /// EMMs sent.
    pub emm_sent: u64,
    /// Response time of the last answer in each second of the last minute, in ms (oldest
    /// first; 0 = no answer in that second).
    pub ecm_ms_history: Vec<u32>,
    /// The inputs that name this softcam.
    pub users: Vec<SoftcamUser>,
    /// Last error.
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub last_error: Option<String>,
}

/// All softcams and CA systems (`cas.snapshot` after subscribing to `cas`, and `cas.update`
/// once per second while something changed).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct CasSnapshot {
    /// Server time, Unix milliseconds.
    pub time_ms: u64,
    /// Softcams in id order.
    pub softcams: Vec<SoftcamInfo>,
    /// Simulcrypt CA systems in id order.
    pub systems: Vec<CasSystemInfo>,
}

/// State of the Simulcrypt scrambling of a stream or multiplex service.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ScrambleStateInfo {
    /// Scrambled, and at least one CA system has an ECM on air.
    Scrambling,
    /// Scrambled with a control word no ECM carries (`fail: "closed"` without ECMs): viewers
    /// see nothing.
    FailClosed,
    /// Sent in clear because no ECM is on air yet (`fail: "open"`).
    Clear,
}

/// Connection state of an ECMG channel.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum EcmgStateInfo {
    /// Connecting or setting up the channel.
    Connecting,
    /// The channel is open.
    Open,
    /// The last attempt failed; a new one follows.
    Down,
    /// Stopped (disabled, or no Simulcrypt service).
    Stopped,
    /// Not connected on purpose: this node is the passive node of a hot-standby pair.
    Standby,
}

/// One CA system of a scrambled stream or service.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ScrambleCasInfo {
    /// `cas[].id`.
    pub id: String,
    /// ECM PID in the output.
    pub ecm_pid: u16,
    /// EMM PID in the output, when EMMs are sent.
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub emm_pid: Option<u16>,
    /// State of the ECMG channel of the CA system.
    pub ecmg: EcmgStateInfo,
    /// `fail` of the CA system: `closed` or `open`.
    pub fail: String,
}

/// The Simulcrypt scrambling of a stream (`scramble` in the stream status) or a multiplex
/// service (`scramble` in the service rows). Counters, states and PIDs only (CAS-AD-10).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ScrambleInfo {
    /// State.
    pub state: ScrambleStateInfo,
    /// Whether an ECM of at least one CA system is on air.
    pub ecm_on_air: bool,
    /// Number of the current crypto period (counts the key changes).
    pub cp_number: u64,
    /// Nominal crypto period, seconds.
    pub cp_s: u32,
    /// Crypto periods extended because an ECM was missing or late.
    pub cp_extended: u64,
    /// When the key last changed, Unix milliseconds (the age of the control word in use).
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub last_cp_change_ms: Option<u64>,
    /// ECMs received from the ECMGs.
    pub ecms: u64,
    /// `CW_provision`s sent.
    pub provisions: u64,
    /// Packets scrambled.
    pub scrambled_packets: u64,
    /// ECM packets sent.
    pub ecm_packets: u64,
    /// EMM packets sent (in a stream with `emm`; a multiplex counts them per multiplex).
    pub emm_packets: u64,
    /// EMM packets dropped (over the bitrate cap or the backlog).
    pub emm_dropped: u64,
    /// The CA systems.
    pub cas: Vec<ScrambleCasInfo>,
}

/// Where a CA system is used.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct CasUser {
    /// Stream id, or multiplex id for a multiplex service.
    pub publisher: String,
    /// `service_id` of a multiplex service.
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub service_id: Option<u16>,
    /// ECM PID it uses there.
    pub ecm_pid: u16,
    /// State of the scrambling there.
    pub state: ScrambleStateInfo,
    /// Current crypto period number there.
    pub cp_number: u64,
}

/// Channel parameters the ECMG gave in `channel_status`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct EcmgChannelInfo {
    /// `delay_start`, ms (negative: ECM before the start of its period).
    pub delay_start_ms: i32,
    /// `delay_stop`, ms.
    pub delay_stop_ms: i32,
    /// `ECM_rep_period`, ms.
    pub ecm_rep_period_ms: u32,
    /// `min_CP_duration`, ms.
    pub min_cp_ms: u32,
    /// `max_streams` (0: no limit).
    pub max_streams: u16,
    /// `lead_CW`.
    pub lead_cw: u8,
    /// `CW_per_msg`.
    pub cw_per_msg: u8,
    /// `max_comp_time`, ms.
    pub max_comp_time_ms: u32,
    /// ECMs come as TS packets (`true`) or as sections.
    pub ts_packets: bool,
}

/// The ECMG side of a CA system.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct EcmgInfo {
    /// ECMG host.
    pub host: String,
    /// ECMG port.
    pub port: u16,
    /// `ECM_channel_id`.
    pub channel_id: u16,
    /// Protocol version.
    pub protocol_version: u8,
    /// Nominal crypto period, seconds.
    pub cp_s: u32,
    /// Channel state.
    pub state: EcmgStateInfo,
    /// Channel parameters, while open.
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub channel: Option<EcmgChannelInfo>,
    /// ECM streams on the channel now (one per scrambled stream or service).
    pub ecm_streams: u64,
    /// Connections that reached an open channel.
    pub connects: u64,
    /// Failed or lost connections.
    pub failures: u64,
    /// `stream_error` messages from the ECMG.
    pub stream_errors: u64,
    /// `CW_provision`s sent.
    pub provisions: u64,
    /// ECMs received.
    pub ecms: u64,
    /// Latency of the last ECM (`CW_provision` to `ECM_response`), ms.
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub ecm_latency_ms: Option<f64>,
    /// Mean ECM latency, ms.
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub ecm_latency_avg_ms: Option<f64>,
    /// Why the last connection attempt failed.
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub last_error: Option<String>,
}

/// An EMM generator connected to a CA system.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct EmmgClientDto {
    /// `client_id`.
    pub client_id: u32,
    /// Address it connects from.
    pub peer: String,
    /// When its channel opened, Unix milliseconds.
    pub since_ms: u64,
    /// Open streams.
    pub streams: u32,
    /// Bandwidth granted to its streams, kbit/s.
    pub granted_kbps: u32,
    /// Bitrate it sent over the last second, kbit/s.
    pub kbps: f64,
    /// Datagrams received.
    pub datagrams: u64,
    /// Bytes received.
    pub bytes: u64,
}

/// The EMMG listener of a CA system.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct EmmgInfo {
    /// Configured listen address.
    pub listen: String,
    /// `tcp` or `udp` (for `data_provision`).
    pub protocol: String,
    /// The listener is bound.
    pub listening: bool,
    /// Why it could not listen.
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub error: Option<String>,
    /// Bitrate cap of the EMMs in the output, kbit/s.
    pub max_kbps: u32,
    /// Configured EMM PID (absent: automatic).
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub pid: Option<u16>,
    /// Open channels.
    pub channels: u64,
    /// Accepted connections.
    pub connections: u64,
    /// Refused connections (allow list, too many).
    pub refused: u64,
    /// Datagrams received.
    pub datagrams: u64,
    /// Datagrams dropped (too large, unknown client).
    pub dropped: u64,
    /// Bytes received.
    pub bytes: u64,
    /// EMM bitrate received over the last second, kbit/s.
    pub kbps: f64,
    /// The connected EMM generators.
    pub clients: Vec<EmmgClientDto>,
}

/// One CA system (`GET /cas`, `cas.snapshot`, `cas.update`). No key material.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct CasSystemInfo {
    /// `cas[].id`.
    pub id: String,
    /// Display name.
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub name: Option<String>,
    /// Enabled in the config.
    pub enabled: bool,
    /// `super_cas_id`, eight hex digits.
    pub super_cas_id: String,
    /// `CA_system_ID` (upper 16 bits of the `super_cas_id`).
    pub caid: u16,
    /// `closed` or `open`.
    pub fail: String,
    /// The ECMG channel.
    pub ecmg: EcmgInfo,
    /// The EMMG listener, when configured.
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub emmg: Option<EmmgInfo>,
    /// Crypto periods extended on all its streams and services together.
    pub cp_extended: u64,
    /// The streams and multiplex services that use it.
    pub users: Vec<CasUser>,
}
