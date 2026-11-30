//! RTMP types of the API (tasks 9.2, 16.6): the listeners of the RTMP server, the publish
//! names of the listener inputs, the play names of the listener outputs and the connected
//! publishers. Stream keys and the query of a
//! publish name never appear here.

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

/// Answer of `GET /rtmp`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct RtmpOverview {
    /// Whether the RTMP server runs (`rtmp.listeners` has entries).
    pub running: bool,
    /// The application publishers connect to (`rtmp://host/<app>/<name>`).
    pub app: Option<String>,
    /// The listeners of the server.
    pub listeners: Vec<RtmpListenerInfo>,
    /// Publish names of the running listener inputs.
    pub names: Vec<RtmpNameEntry>,
    /// Play names of the running listener outputs (`rtmp://host/<app>/<name>`).
    pub plays: Vec<RtmpPlayEntry>,
    /// Connected publishers.
    pub publishers: Vec<RtmpPublisherEntry>,
}

/// One listener of the RTMP server.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct RtmpListenerInfo {
    /// Configured address.
    pub bind: String,
    /// Whether it speaks RTMPS.
    pub tls: bool,
    /// Whether it is bound.
    pub bound: bool,
    /// Why it is not bound.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

/// A registered publish name.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct RtmpNameEntry {
    /// Publish name.
    pub name: String,
    /// Stream of the input.
    pub stream: String,
    /// Input id.
    pub input: String,
    /// Whether the input requires a stream key.
    pub key_required: bool,
    /// Id of its publisher, when one is connected.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub publisher: Option<u64>,
}

/// A registered play name.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct RtmpPlayEntry {
    /// Play name.
    pub name: String,
    /// Stream of the output.
    pub stream: String,
    /// Output id.
    pub output: String,
}

/// A connected publisher.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct RtmpPublisherEntry {
    /// Publisher id, for `DELETE /rtmp/publishers/{id}`.
    pub id: u64,
    /// Publish name.
    pub name: String,
    /// Stream of the input.
    pub stream: String,
    /// Input id.
    pub input: String,
    /// Client address and port.
    pub remote: String,
    /// Whether it came in over RTMPS.
    pub tls: bool,
    /// The user the publish policy knows it as.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub user: Option<String>,
    /// When it started publishing, Unix milliseconds.
    pub started_ms: u64,
    /// `h264` or `h265`, once the video header arrived.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub video_codec: Option<String>,
    /// `aac`, once the audio header arrived.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub audio_codec: Option<String>,
    /// Media bytes received.
    pub bytes: u64,
    /// Video frames passed on.
    pub video_frames: u64,
    /// Audio frames passed on.
    pub audio_frames: u64,
    /// Video keyframes passed on.
    pub keyframes: u64,
    /// Frames dropped because the publisher sent faster than real time for too long.
    pub dropped_frames: u64,
    /// Timestamp jumps and codec changes.
    pub discontinuities: u64,
}
