//! `GET /streams/{id}/media`: what the stream takes in and what it sends, track by track.

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

/// What a track carries.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum MediaTrackKind {
    /// A video stream (`v1`).
    Video,
    /// An audio stream (`a1`).
    Audio,
    /// A DVB subtitle stream (`l1`).
    Subtitle,
    /// A teletext stream (`t1`).
    Teletext,
}

/// One elementary stream of the programme. Fields gammity does not know (it has not seen enough
/// of the stream yet, or the codec does not tell) are left out, never guessed.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct MediaTrack {
    /// The track id: a letter (`v`, `a`, `l`, `t`) and the number of the stream among those of
    /// its kind, counted from 1 in PMT order. These are the selectors of `?tracks=` of a play
    /// request and the `track_id` of `/{stream}/media_info.json`.
    pub id: String,
    /// What the track carries.
    pub kind: MediaTrackKind,
    /// Short codec name: `h264`, `hevc`, `mpeg2video`, `mpeg1video`, `mpeg4`, `aac`, `ac3`,
    /// `eac3`, `dts`, `opus`, `mp1`, `mp2`, `mp3`, `subtitle`, `teletext`.
    pub codec: String,
    /// The PID in this side's transport stream.
    pub pid: u16,
    /// Output side only: the PID the matching track has at the input, when it differs (PID
    /// remapping, transcoding). Absent when the PIDs are equal or no input track matches.
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub source_pid: Option<u16>,
    /// Bit rate of the PID over the last second or so, bits per second.
    pub bitrate_bps: u64,
    /// ISO 639-2 language from the descriptors.
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub language: Option<String>,
    /// Video: picture width in pixels.
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub width: Option<u32>,
    /// Video: picture height in pixels.
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub height: Option<u32>,
    /// Video: pictures per second.
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub fps: Option<f64>,
    /// Video: `true` for progressive pictures, `false` for interlaced ones; absent when the
    /// codec header does not tell (HEVC, MPEG-4 part 2).
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub progressive: Option<bool>,
    /// Video: profile name (`Main`, `High`).
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub profile: Option<String>,
    /// Video: level (`4.1`).
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub level: Option<String>,
    /// Video: pixel format in ffmpeg's name (`yuv420p`).
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub pix_fmt: Option<String>,
    /// Video: mean pictures between keyframes.
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub gop: Option<u32>,
    /// Video: closed captions seen in the picture (`CC1`..`CC4`, `CEA-708`).
    #[serde(skip_serializing_if = "Vec::is_empty", default)]
    pub captions: Vec<String>,
    /// Audio: number of channels.
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub channels: Option<u16>,
    /// Audio: sampling rate in Hz.
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub sample_rate: Option<u32>,
}

/// What the active input delivers, before processing.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct InputMedia {
    /// The input on air; absent while no input runs.
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub input: Option<String>,
    /// The programme the tracks belong to (the one the output carries, else the first).
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub program: Option<u16>,
    /// Tracks in the order of the PMT.
    pub tracks: Vec<MediaTrack>,
}

/// One rendition of a stream that is transcoded inline.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct MediaRendition {
    /// Rendition id.
    pub id: String,
    /// The primary rendition is the stream itself: its tracks are the output tracks.
    pub primary: bool,
    /// Bit rate of the whole rendition, bits per second.
    pub bitrate_bps: u64,
    /// Its video track (`id` is `v1` within the rendition); absent while nothing runs.
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub video: Option<MediaTrack>,
}

/// What the stream sends to viewers, after processing (for a stream transcoded inline: the
/// primary rendition).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct OutputMedia {
    /// The programme the tracks belong to.
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub program: Option<u16>,
    /// Tracks in the order of the PMT.
    pub tracks: Vec<MediaTrack>,
    /// The renditions of a stream that is transcoded inline, primary first; empty otherwise.
    #[serde(skip_serializing_if = "Vec::is_empty", default)]
    pub renditions: Vec<MediaRendition>,
}

/// `GET /streams/{id}/media`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct StreamMedia {
    /// Stream id.
    pub stream: String,
    /// The stream runs on this node; without it both sides are empty.
    pub running: bool,
    /// What the active input delivers.
    pub input: InputMedia,
    /// What the stream sends.
    pub output: OutputMedia,
}
