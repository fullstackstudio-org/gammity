//! Streams: inputs, redundancy, processing, EPG and outputs.

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use super::{
    auth::PlayPolicy,
    defaults::{self as d, is_default, is_false},
    epg::StreamEpg,
    input::Input,
    output::Output,
    pid::PidSelector,
};

/// One stream: a set of redundant inputs, processing, and outputs.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Stream {
    /// Unique id (`a-z`, `0-9`, `_`, `-`, at most 64 characters); appears in URLs.
    #[schemars(regex(pattern = r"^[a-z0-9][a-z0-9_-]{0,63}$"))]
    pub id: String,
    /// Display name.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    /// Free-form description.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    /// Free-form tags for grouping and filtering.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tags: Vec<String>,
    /// Disabled streams are not started.
    #[serde(default = "d::yes::get", skip_serializing_if = "d::yes::is")]
    #[schemars(transform = d::yes::schema)]
    pub enabled: bool,
    /// Start the stream only while someone is watching.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub on_demand: Option<OnDemand>,
    /// Inputs in priority order; at least one.
    #[schemars(length(min = 1))]
    pub inputs: Vec<Input>,
    /// Redundancy between the inputs.
    #[serde(default, skip_serializing_if = "is_default")]
    #[schemars(transform = d::default_schema::<Backup>)]
    pub backup: Backup,
    /// Processing of the transport stream.
    #[serde(default, skip_serializing_if = "is_default")]
    #[schemars(transform = d::default_schema::<Processing>)]
    pub processing: Processing,
    /// EPG for this stream.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub epg: Option<StreamEpg>,
    /// Outputs.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub outputs: Vec<Output>,
    /// Access policy for this stream; replaces `auth.play`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub play: Option<PlayPolicy>,
}

/// On-demand operation of a stream.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields, default)]
pub struct OnDemand {
    /// Stop the stream after this many seconds without viewers.
    #[serde(skip_serializing_if = "d::on_demand_idle_s::is")]
    #[schemars(transform = d::on_demand_idle_s::schema)]
    #[schemars(range(min = 1))]
    pub idle_timeout_s: u32,
}

impl Default for OnDemand {
    fn default() -> Self {
        Self {
            idle_timeout_s: d::on_demand_idle_s::get(),
        }
    }
}

/// How the active input is chosen.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum BackupMode {
    /// Fail over to the next healthy input and return to a higher priority input when it recovers.
    #[default]
    Active,
    /// Fail over and stop the previous input; no automatic return.
    Passive,
    /// Only manual switching.
    Disabled,
}

/// What to do when every input has failed.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum OnAllFailed {
    /// Stay on the last input.
    #[default]
    KeepLast,
    /// Stop the outputs.
    Stop,
}

/// A condition that makes an input count as failed.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum FailOn {
    /// No packets within the input timeout.
    NoData,
    /// No PAT/PMT for the selected program.
    NoPsi,
    /// The selected program is scrambled.
    Scrambled,
    /// Continuity counter errors above a threshold.
    CcErrors,
}

/// Redundancy between the inputs of a stream.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields, default)]
pub struct Backup {
    /// How the active input is chosen.
    #[serde(skip_serializing_if = "is_default")]
    #[schemars(transform = d::default_schema::<BackupMode>)]
    pub mode: BackupMode,
    /// Seconds to wait for an input to come up at start. Default per input type: udp, srt and
    /// file 5, http and hls 10.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub initial_delay_s: Option<u32>,
    /// Seconds to wait before starting a lower priority input.
    #[serde(skip_serializing_if = "d::backup_start_delay_s::is")]
    #[schemars(transform = d::backup_start_delay_s::schema)]
    pub start_delay_s: u32,
    /// Seconds an input must be healthy before returning to it.
    #[serde(skip_serializing_if = "d::backup_return_delay_s::is")]
    #[schemars(transform = d::backup_return_delay_s::schema)]
    pub return_delay_s: u32,
    /// Seconds without data before an input counts as failed; overrides the input's `timeout_s`.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schemars(range(min = 1))]
    pub timeout_s: Option<u32>,
    /// Behaviour when every input has failed.
    #[serde(skip_serializing_if = "is_default")]
    #[schemars(transform = d::default_schema::<OnAllFailed>)]
    pub on_all_failed: OnAllFailed,
    /// Keep lower priority inputs running so a switch is instant.
    #[serde(skip_serializing_if = "is_false")]
    pub warm_standby: bool,
    /// Conditions that make an input fail. Default: `no_data` and `no_psi`.
    #[serde(skip_serializing_if = "d::fail_on::is")]
    #[schemars(transform = d::fail_on::schema)]
    pub fail_on: Vec<FailOn>,
}

impl Default for Backup {
    fn default() -> Self {
        Self {
            mode: BackupMode::default(),
            initial_delay_s: None,
            start_delay_s: d::backup_start_delay_s::get(),
            return_delay_s: d::backup_return_delay_s::get(),
            timeout_s: None,
            on_all_failed: OnAllFailed::default(),
            warm_standby: false,
            fail_on: d::fail_on::get(),
        }
    }
}

/// Whether PSI is rebuilt or passed through.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum PsiMode {
    /// Rebuild PAT, PMT and SDT.
    #[default]
    Regenerate,
    /// Pass PSI through; only `drop_pids` applies.
    Passthrough,
}

/// Pass or drop a table.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum PassDrop {
    /// Pass the table from the input.
    #[default]
    Pass,
    /// Remove the table.
    Drop,
}

/// Handling of the time tables (TDT/TOT).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum TdtMode {
    /// Pass from the input.
    #[default]
    Pass,
    /// Remove.
    Drop,
    /// Generate from the system clock.
    Generate,
}

/// PSI handling.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields, default)]
pub struct Psi {
    /// Regenerate or pass through.
    #[serde(skip_serializing_if = "is_default")]
    #[schemars(transform = d::default_schema::<PsiMode>)]
    pub mode: PsiMode,
    /// PAT repetition interval in milliseconds.
    #[serde(skip_serializing_if = "d::pat_interval_ms::is")]
    #[schemars(transform = d::pat_interval_ms::schema)]
    #[schemars(range(min = 10, max = 10000))]
    pub pat_interval_ms: u32,
    /// PMT repetition interval in milliseconds.
    #[serde(skip_serializing_if = "d::pmt_interval_ms::is")]
    #[schemars(transform = d::pmt_interval_ms::schema)]
    #[schemars(range(min = 10, max = 10000))]
    pub pmt_interval_ms: u32,
    /// SDT repetition interval in milliseconds.
    #[serde(skip_serializing_if = "d::sdt_interval_ms::is")]
    #[schemars(transform = d::sdt_interval_ms::schema)]
    #[schemars(range(min = 10, max = 10000))]
    pub sdt_interval_ms: u32,
    /// NIT handling. Default: `drop`.
    #[serde(skip_serializing_if = "is_nit_default")]
    #[schemars(extend("default" = "drop"))]
    pub nit: PassDrop,
    /// EIT handling. Default: `pass`, or `drop` when the stream has an `epg`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub eit: Option<PassDrop>,
    /// CAT handling. Default: `drop`.
    #[serde(skip_serializing_if = "is_nit_default")]
    #[schemars(extend("default" = "drop"))]
    pub cat: PassDrop,
    /// TDT/TOT handling. Default: `pass`.
    #[serde(skip_serializing_if = "is_default")]
    #[schemars(transform = d::default_schema::<TdtMode>)]
    pub tdt: TdtMode,
}

// NIT and CAT default to `drop`, the opposite of `PassDrop::default()`.
fn is_nit_default(v: &PassDrop) -> bool {
    *v == PassDrop::Drop
}

impl Default for Psi {
    fn default() -> Self {
        Self {
            mode: PsiMode::default(),
            pat_interval_ms: d::pat_interval_ms::get(),
            pmt_interval_ms: d::pmt_interval_ms::get(),
            sdt_interval_ms: d::sdt_interval_ms::get(),
            nit: PassDrop::Drop,
            eit: None,
            cat: PassDrop::Drop,
            tdt: TdtMode::default(),
        }
    }
}

impl Psi {
    /// The effective EIT handling for a stream that does (or does not) have an `epg` section.
    #[must_use]
    pub fn eit_or_default(&self, stream_has_epg: bool) -> PassDrop {
        self.eit.unwrap_or(if stream_has_epg {
            PassDrop::Drop
        } else {
            PassDrop::Pass
        })
    }
}

/// Service description written to the SDT.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields, default)]
pub struct ServiceInfo {
    /// Service name.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    /// Service provider name.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub provider: Option<String>,
    /// DVB service type (1 = digital television).
    #[serde(rename = "type", skip_serializing_if = "Option::is_none")]
    pub service_type: Option<u8>,
}

/// PID layout of the output.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum PidLayout {
    /// Keep the PIDs of the input.
    #[default]
    Preserve,
    /// Renumber PIDs to a fixed layout.
    Normalize,
}

/// Rewrite one PID.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct PidMapEntry {
    /// The PID or selector to rewrite.
    pub from: PidSelector,
    /// The new PID (32..=8190).
    #[schemars(range(min = 32, max = 8190))]
    pub to: u16,
}

/// Which languages to keep, most preferred first.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields, default)]
pub struct Languages {
    /// Audio languages to keep (ISO 639-2, lowercase), most preferred first; the audio streams
    /// are ordered by this list. Empty keeps all audio. When no audio stream matches, all audio
    /// is kept.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub audio: Vec<String>,
    /// DVB subtitle languages to keep (ISO 639-2, lowercase), most preferred first. Empty
    /// keeps all subtitles.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub subtitle: Vec<String>,
}

/// Processing of the transport stream.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields, default)]
pub struct Processing {
    /// PSI handling.
    #[serde(skip_serializing_if = "is_default")]
    #[schemars(transform = d::default_schema::<Psi>)]
    pub psi: Psi,
    /// Output program number.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schemars(range(min = 1, max = 65535))]
    pub set_pnr: Option<u16>,
    /// Output transport stream id.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schemars(range(min = 1, max = 65535))]
    pub set_tsid: Option<u16>,
    /// Output original network id.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schemars(range(min = 1, max = 65535))]
    pub set_onid: Option<u16>,
    /// Service description for the SDT.
    #[serde(skip_serializing_if = "is_default")]
    #[schemars(transform = d::default_schema::<ServiceInfo>)]
    pub service: ServiceInfo,
    /// PID layout.
    #[serde(skip_serializing_if = "is_default")]
    #[schemars(transform = d::default_schema::<PidLayout>)]
    pub pid_layout: PidLayout,
    /// Explicit PID rewrites.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub pid_map: Vec<PidMapEntry>,
    /// PIDs or selectors to remove. Cannot be combined with `keep_pids`.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub drop_pids: Vec<PidSelector>,
    /// PIDs or selectors to keep; everything else is removed.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub keep_pids: Vec<PidSelector>,
    /// Languages to keep.
    #[serde(skip_serializing_if = "is_default")]
    #[schemars(transform = d::default_schema::<Languages>)]
    pub languages: Languages,
}
