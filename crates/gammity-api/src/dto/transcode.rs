//! Types of inline stream transcoding in the API: the transcoding of a stream at a
//! glance in its row, its parts in the stream status, `GET /streams/{id}/transcode`, the
//! kind of a transcoder and whether the separate-streams model is offered.

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use super::StreamState;

/// The transcoding of a stream that is transcoded inline, in its row of `GET /streams`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct StreamTranscodeBadge {
    /// State of the transcoder worker (`idle`, `queued`, `starting`, `running`, `backoff`,
    /// `failed`, `unavailable`, `disabled`); `unknown` when this server runs no transcoders.
    pub state: String,
    /// Number of renditions.
    pub renditions: u32,
    /// Speed of the worker relative to real time (1.0 is real time).
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub speed: Option<f64>,
    /// Encoding frame rate.
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub fps: Option<f64>,
    /// The pipeline: `none` (software) or the hardware family (`nvenc`, `qsv`, `vaapi`,
    /// `amf`).
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub hw: Option<String>,
    /// The GPU it runs on.
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub device: Option<String>,
    /// Why the worker does not run (in `backoff`, `failed`, `unavailable`, `queued`).
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub error: Option<String>,
}

// The rows that carry the badge are compared for changes every tick; the numbers come from
// ffmpeg's progress lines and are never NaN in practice (a NaN only makes a row look changed).
impl Eq for StreamTranscodeBadge {}

/// A part of a stream that is transcoded inline (`parts` of `GET /streams/{id}/status`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct StreamPartInfo {
    /// The internal id of the part (`tv~source`, `tv~sd`; the primary rendition has the
    /// stream's own id). Read-only in `GET /streams/{id}/status` and the analyzer routes.
    pub id: String,
    /// `source` (the stream before the transcoder) or `rendition`.
    pub role: String,
    /// The rendition id (for `role: "rendition"`).
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub rendition: Option<String>,
    /// Whether it is the primary rendition (the stream itself).
    #[serde(default)]
    pub primary: bool,
    /// State of the part.
    pub state: StreamState,
    /// Bitrate of the part's transport stream, kbit/s.
    pub bitrate_kbps: u64,
    /// Client sessions on the part.
    pub sessions: u32,
}

/// One rendition of an inline stream in `GET /streams/{id}/transcode`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct InlineRenditionStatus {
    /// Rendition id.
    pub id: String,
    /// The part that carries it (the stream's own id for the primary rendition).
    pub stream: String,
    /// Whether it is the primary rendition.
    pub primary: bool,
    /// State of the rendition's part.
    pub state: StreamState,
    /// The video encoder (`null` for `video: "copy"` or while nothing runs).
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub encoder: Option<String>,
    /// The pipeline of the worker.
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub hw: Option<String>,
    /// The GPU of the worker.
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub device: Option<String>,
    /// Encoding frame rate of the worker.
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub fps: Option<f64>,
    /// Speed of the worker.
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub speed: Option<f64>,
    /// Bitrate of the rendition's transport stream, kbit/s.
    pub bitrate_kbps: u64,
    /// Parts that read the rendition from the worker right now.
    pub readers: u64,
    /// Client sessions on the rendition.
    pub sessions: u32,
    /// What the command builder left out or could not do for this rendition.
    pub notes: Vec<String>,
    /// The last error of the worker, while it does not run.
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub last_error: Option<String>,
}

/// `GET /streams/{id}/transcode`: the transcoding of a stream that is transcoded inline.
#[derive(Debug, Clone, Serialize, JsonSchema)]
pub struct StreamTranscodeStatus {
    /// Always `inline`.
    pub kind: String,
    /// The stream.
    pub stream: String,
    /// The worker as `GET /transcoders/{id}` shows it; `null` when this server runs no
    /// transcoders or the worker is not known yet.
    #[schemars(with = "Option<serde_json::Value>")]
    pub transcoder: Option<TranscoderView>,
    /// The renditions, primary first.
    pub renditions: Vec<InlineRenditionStatus>,
}

/// A transcoder in `GET /transcoders` and `GET /transcoders/{id}`: the status of the worker
/// plus which model it belongs to.
#[derive(Debug, Clone, Serialize)]
pub struct TranscoderView {
    /// The status of the worker.
    #[serde(flatten)]
    pub status: gammity_transcode::TranscoderStatus,
    /// `standalone` (an entry of `transcoders[]`) or `inline` (the transcoder of a stream with
    /// `transcode`, see `stream`).
    pub kind: &'static str,
}

/// Whether the dashboard offers the separate-streams model of transcoding
/// (`transcoders[]`), in `GET /transcoding/capabilities`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct SeparateStreamsInfo {
    /// Offer it: the setting is on, or the config already has `transcoders[]`.
    pub offered: bool,
    /// `settings.transcoding.separate_streams`.
    pub setting: bool,
    /// Why it is offered although the setting is off.
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub note: Option<String>,
}

/// `GET /transcoding/profiles`: every transcode profile with what uses it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct TranscodeProfilesView {
    /// The profiles in config order.
    pub profiles: Vec<TranscodeProfileUsage>,
}

/// One profile of `GET /transcoding/profiles`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct TranscodeProfileUsage {
    /// Profile id.
    pub id: String,
    /// Its description.
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub description: Option<String>,
    /// Ids of its renditions.
    pub renditions: Vec<String>,
    /// What uses it. A profile in use cannot be removed (the config would not validate).
    pub users: Vec<TranscodeProfileUser>,
}

/// A user of a profile.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct TranscodeProfileUser {
    /// `stream` (its `transcode`), `transcoder` or `capture` (a capture input of a stream).
    pub kind: String,
    /// The stream or transcoder id.
    pub id: String,
    /// The input id of a capture input.
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub input: Option<String>,
    /// How many settings it overrides (see `EffectiveTranscode.overrides`).
    pub overrides: u32,
}

/// `GET /transcoders/{id}/effective` and `GET /streams/{id}/transcode/effective`: the transcode
/// settings in force (read-only), with the profile applied and the rendition overrides merged
/// in. Built-in defaults are not filled in: a setting nobody sets stays out.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct EffectiveTranscode {
    /// The profile it uses.
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub profile: Option<String>,
    /// The settings it sets itself on top of the profile, as paths (`hw`, `audio.bitrate_kbps`,
    /// `renditions[720p].video.bitrate_kbps`); empty without a profile.
    pub overrides: Vec<String>,
    /// The effective settings: the fields of a transcoder (`hw`, `gop_s`, `audio`,
    /// `renditions`, ...); `null` when they cannot be made (see `error`).
    #[schemars(with = "Option<serde_json::Map<String, serde_json::Value>>")]
    pub settings: Option<serde_json::Value>,
    /// Why the settings cannot be made: an unknown profile or an override that does not apply.
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub error: Option<String>,
}
