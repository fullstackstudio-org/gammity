//! SCTE-35 ad cues: the cues of a stream and manual insertion.

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

/// Out of an ad break or back in.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum Scte35CueType {
    /// Start of a break.
    Out,
    /// End of a break.
    In,
}

/// Command of an inserted cue.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum Scte35InsertCommand {
    /// `splice_insert` (the default).
    #[default]
    SpliceInsert,
    /// `time_signal` with a segmentation descriptor (Provider Placement Opportunity Start or
    /// End).
    TimeSignal,
}

/// When an inserted cue takes effect: `"now"` or a PTS (90 kHz, 33 bits).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(untagged)]
pub enum Scte35At {
    /// `"now"`: at the latest picture of the stream.
    Keyword(Scte35Now),
    /// A PTS.
    Pts(u64),
}

/// The keyword `now`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum Scte35Now {
    /// Now.
    Now,
}

/// `POST /streams/{id}/scte35`: insert a cue into the stream (needs
/// `processing.scte35.insert`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Scte35InsertRequest {
    /// `out` starts an ad break, `in` ends it.
    #[serde(rename = "type")]
    pub kind: Scte35CueType,
    /// Planned break duration in seconds (out cues).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub duration_s: Option<f64>,
    /// Event id. Default: a new one for `out`, the last `out` cue's for `in`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub event_id: Option<u32>,
    /// When. Default: `"now"`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub at: Option<Scte35At>,
    /// Command. Default: `splice_insert`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub command: Option<Scte35InsertCommand>,
}

/// Answer of `POST /streams/{id}/scte35`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct Scte35InsertResult {
    /// The event id used.
    pub event_id: u32,
    /// The splice PTS; `null` for an immediate cue.
    pub pts: Option<u64>,
    /// `splice_insert` or `time_signal`.
    pub command: String,
    /// The PID it goes out on.
    pub pid: u16,
    /// The section, upper-case hex with `0x`.
    pub section: String,
}

/// A segmentation descriptor of a cue.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct Scte35Segmentation {
    /// `segmentation_event_id`.
    pub event_id: u32,
    /// The event is cancelled.
    pub cancel: bool,
    /// `segmentation_type_id`.
    pub type_id: u8,
    /// Its name (`Provider Placement Opportunity Start`, ...).
    pub type_name: String,
    /// `segmentation_duration` in milliseconds.
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub duration_ms: Option<u64>,
    /// `segmentation_upid_type`.
    pub upid_type: u8,
    /// Its name (`Ad-ID`, `EIDR`, ...).
    pub upid_type_name: String,
    /// The UPID in a readable form (empty when none).
    pub upid: String,
    /// `segment_num`.
    pub segment_num: u8,
    /// `segments_expected`.
    pub segments_expected: u8,
}

/// Where a cue of the outgoing stream came from.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum Scte35CueSource {
    /// It arrived with the input.
    #[default]
    Input,
    /// An operator inserted it (`POST /streams/{id}/scte35`).
    Manual,
}

/// One SCTE-35 cue seen in the outgoing stream.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct Scte35CueInfo {
    /// Increases with every cue of the stream's analyzer.
    pub seq: u64,
    /// From the input, or inserted by hand (recognised by command, event id and splice time
    /// among the last cues this server inserted).
    #[serde(default)]
    pub source: Scte35CueSource,
    /// When it was seen, Unix milliseconds.
    pub at_ms: u64,
    /// PID.
    pub pid: u16,
    /// `splice_insert`, `time_signal`, `splice_schedule`, `private_command`, ...;
    /// `encrypted` for an encrypted section.
    pub command: String,
    /// Event id (`splice_event_id`, else the first `segmentation_event_id`).
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub event_id: Option<u32>,
    /// `out` or `in` for a cue that starts or ends an ad break.
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub kind: Option<Scte35CueType>,
    /// Planned break duration in milliseconds.
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub duration_ms: Option<u64>,
    /// Splice PTS with `pts_adjustment` applied.
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub pts: Option<u64>,
    /// `pts_adjustment`.
    pub pts_adjustment: u64,
    /// A `splice_insert` without a splice time (immediate).
    pub immediate: bool,
    /// A cancellation (`splice_event_cancel_indicator`).
    pub cancel: bool,
    /// The section is encrypted (not decoded).
    pub encrypted: bool,
    /// Segmentation descriptors.
    pub segmentations: Vec<Scte35Segmentation>,
    /// One line for people.
    pub summary: String,
    /// The section, upper-case hex with `0x`.
    pub section: String,
}

/// `GET /streams/{id}/scte35`: the latest cues of the outgoing stream.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct Scte35Response {
    /// Stream id.
    pub stream: String,
    /// Manual insertion, when `processing.scte35.insert` is on.
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub insert: Option<Scte35InsertState>,
    /// The latest cues, newest first (at most 50).
    pub cues: Vec<Scte35CueInfo>,
    /// Sections seen per command (repeats not counted).
    pub counts: std::collections::BTreeMap<String, u64>,
}

/// State of manual insertion.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct Scte35InsertState {
    /// PID cues go out on.
    pub pid: u16,
    /// The output PMT has the SCTE-35 stream, so cues can go out now.
    pub ready: bool,
}
