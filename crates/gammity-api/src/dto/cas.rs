//! Conditional-access types of the API (task 8.7): the descrambling of an input and the
//! softcams. Only counters, states, PIDs and CAIDs: never keys, control words, ECM or EMM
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
    /// This build cannot descramble with this mode yet.
    NotSupported,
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

/// Softcam numbers of one `cam` input.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct DescrambleEcmInfo {
    /// Requests sent to a softcam (retries included).
    pub requests: u64,
    /// Answers with control words (cache hits included).
    pub ok: u64,
    /// Empty answers.
    pub empty: u64,
    /// Requests that timed out.
    pub timeouts: u64,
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

/// All softcams (`cas.snapshot` after subscribing to `cas`, and `cas.update` once per second
/// while something changed).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct CasSnapshot {
    /// Server time, Unix milliseconds.
    pub time_ms: u64,
    /// Softcams in id order.
    pub softcams: Vec<SoftcamInfo>,
}
