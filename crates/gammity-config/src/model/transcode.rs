//! Transcoding: `transcoders[]`, the reusable `transcode_profiles[]`
//! and the typed fields of the video, audio and overlay matrix.
//!
//! Every tunable of a transcoder or a profile is optional: an unset field inherits from the
//! profile a transcoder names and then from the built-in default (documented per field). The
//! command line is built from these typed fields; there is no shell string anywhere (the escape
//! hatches, `encoder_options` and `extra_args`, are checked key by key and
//! argument by argument).

use std::{borrow::Cow, collections::BTreeMap, fmt};

use schemars::{JsonSchema, Schema, SchemaGenerator, json_schema};
use serde::{Deserialize, Deserializer, Serialize, Serializer, de};

use super::defaults::{self as d};

/// Hardware family of the video pipeline.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum HwKind {
    /// Try NVENC, QSV, VAAPI in that order, then software.
    Auto,
    /// Software only (libx264, libx265, ...).
    None,
    /// NVIDIA NVENC with CUDA.
    Nvenc,
    /// Intel Quick Sync.
    Qsv,
    /// VAAPI (Intel and AMD through Mesa).
    Vaapi,
    /// AMD AMF.
    Amf,
}

impl HwKind {
    /// The `snake_case` name used in the config.
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Auto => "auto",
            Self::None => "none",
            Self::Nvenc => "nvenc",
            Self::Qsv => "qsv",
            Self::Vaapi => "vaapi",
            Self::Amf => "amf",
        }
    }
}

/// Where the source is decoded.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum DecodeMode {
    /// On the device when it has a decoder for the source codec, else in software.
    Auto,
    /// Always on the device; the transcoder is `failed` when it cannot.
    Hw,
    /// Always in software.
    Sw,
}

/// Deinterlacing of interlaced sources.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum Deinterlace {
    /// Never.
    Off,
    /// Every frame.
    On,
    /// Only frames the filter flags as interlaced.
    Adaptive,
    /// Follow the interlacing flag of the source (default).
    Auto,
}

/// Output rate of the deinterlacer.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum DeinterlaceRate {
    /// One frame per input frame (default).
    Frame,
    /// One frame per field: doubles the frame rate.
    Field,
}

/// What happens to renditions that do not fit on the GPUs.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum OnFull {
    /// Encode them in software in the same process (default).
    Cpu,
    /// Put them on a second GPU.
    Split,
    /// Do not start the transcoder.
    Fail,
}

/// Copy or drop a kind of ancillary track.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum PassThrough {
    /// Copy the tracks into the renditions (default).
    Copy,
    /// Leave them out.
    Drop,
}

/// Crop applied after decoding, in pixels of the source picture.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Crop {
    /// Left edge of the kept area.
    pub x: u32,
    /// Top edge of the kept area.
    pub y: u32,
    /// Width of the kept area.
    pub width: u32,
    /// Height of the kept area.
    pub height: u32,
}

/// A frame rate as an exact rational: a whole number (`25`) or a string `"30000/1001"`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Fps {
    /// Numerator.
    pub num: u32,
    /// Denominator.
    pub den: u32,
}

impl Fps {
    /// The frame rate as a float.
    #[must_use]
    pub fn as_f64(self) -> f64 {
        f64::from(self.num) / f64::from(self.den.max(1))
    }
}

impl fmt::Display for Fps {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if self.den == 1 {
            write!(f, "{}", self.num)
        } else {
            write!(f, "{}/{}", self.num, self.den)
        }
    }
}

impl Serialize for Fps {
    fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        if self.den == 1 {
            s.serialize_u32(self.num)
        } else {
            s.collect_str(self)
        }
    }
}

impl<'de> Deserialize<'de> for Fps {
    fn deserialize<D: Deserializer<'de>>(de: D) -> Result<Self, D::Error> {
        #[derive(Deserialize)]
        #[serde(untagged)]
        enum Raw {
            Int(u32),
            Text(String),
        }
        match Raw::deserialize(de)? {
            Raw::Int(num) => Ok(Self { num, den: 1 }),
            Raw::Text(text) => {
                let (num, den) = text.split_once('/').unwrap_or((&text, "1"));
                let parse = |v: &str| {
                    v.trim()
                        .parse::<u32>()
                        .map_err(|_| de::Error::custom(format!("invalid frame rate {text:?}")))
                };
                Ok(Self {
                    num: parse(num)?,
                    den: parse(den)?,
                })
            }
        }
    }
}

impl JsonSchema for Fps {
    fn schema_name() -> Cow<'static, str> {
        "Fps".into()
    }

    fn json_schema(_: &mut SchemaGenerator) -> Schema {
        json_schema!({
            "description": "A frame rate: a whole number such as 25, or an exact rational \
                            string such as \"30000/1001\".",
            "anyOf": [
                { "type": "integer", "minimum": 1, "maximum": 240 },
                { "type": "string", "pattern": "^[0-9]{1,6}/[0-9]{1,6}$" }
            ]
        })
    }
}

/// Where a logo or a text is placed on the picture.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum Position {
    /// Top left corner.
    TopLeft,
    /// Top, centred.
    Top,
    /// Top right corner.
    TopRight,
    /// Left, centred vertically.
    Left,
    /// The middle.
    Center,
    /// Right, centred vertically.
    Right,
    /// Bottom left corner.
    BottomLeft,
    /// Bottom, centred.
    Bottom,
    /// Bottom right corner.
    BottomRight,
}

/// Distance from the edge the position names, in pixels of the output picture.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields, default)]
pub struct Offset {
    /// Horizontal distance.
    pub x: i32,
    /// Vertical distance.
    pub y: i32,
}

/// When a logo is applied relative to scaling.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum LogoWhen {
    /// Once on the decoded picture, before it is scaled for the renditions.
    BeforeResize,
    /// On each rendition after scaling (the file can differ per rendition; default).
    AfterResize,
}

/// A logo: a PNG with alpha from `<data_dir>/overlays/`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Logo {
    /// File name or relative path below `<data_dir>/overlays/`.
    pub file: String,
    /// Before or after scaling. Default: `after_resize`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(extend("default" = "after_resize"))]
    pub when: Option<LogoWhen>,
    /// Where the logo sits. Default: `top_right`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(extend("default" = "top_right"))]
    pub position: Option<Position>,
    /// Distance from the edge. Default: 0, 0.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub offset: Option<Offset>,
    /// Opacity from 0 (invisible) to 1 (the PNG as it is). Default: 1.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(range(min = 0.0, max = 1.0))]
    #[schemars(extend("default" = 1))]
    pub opacity: Option<f64>,
}

/// What a burn-in shows.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum BurnKind {
    /// A fixed text, changeable through the API.
    Text,
    /// The wall clock.
    Time,
    /// Subtitles of the source (teletext, DVB bitmap, CEA-608).
    Subtitles,
}

/// A box drawn behind a burned-in text.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct BurnBox {
    /// Colour as `#rrggbb`. Default: `#000000`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(extend("default" = "#000000"))]
    pub color: Option<String>,
    /// Opacity from 0 to 1. Default: 0.5.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(range(min = 0.0, max = 1.0))]
    #[schemars(extend("default" = 0.5))]
    pub opacity: Option<f64>,
    /// Space between the text and the edge of the box, in pixels. Default: 4.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(range(max = 200))]
    #[schemars(extend("default" = 4))]
    pub padding: Option<u32>,
}

/// Text, clock or subtitles burned into the picture. gammity renders the overlay itself and
/// gives it to ffmpeg as a second input.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Burn {
    /// What to show.
    #[serde(rename = "type")]
    pub kind: BurnKind,
    /// Name that `PUT /api/v1/transcoders/{id}/burn/{name}` changes at runtime; unique within
    /// the list. Lowercase letters, digits, `_` and `-`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    /// The text (`type: "text"`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub text: Option<String>,
    /// Clock format with `%H %M %S %Y %m %d %y %e %j %a %A %b %B %p %I %Z %z %%` (`type: "time"`).
    /// Default: `%H:%M:%S`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(extend("default" = "%H:%M:%S"))]
    #[schemars(extend("x-applies-when" = {"type": ["time"]}))]
    pub format: Option<String>,
    /// Time zone of the clock: `utc`, `local` or an IANA name such as `Europe/Amsterdam`
    /// (`type: "time"`). Default: `local`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(extend("default" = "local"))]
    #[schemars(extend("x-applies-when" = {"type": ["time"]}))]
    pub timezone: Option<String>,
    /// Which subtitles to show (`type: "subtitles"`): `auto` (the first track) or a language code
    /// of three lowercase letters. Default: `auto`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(extend("default" = "auto"))]
    #[schemars(extend("x-applies-when" = {"type": ["subtitles"]}))]
    pub track: Option<String>,
    /// Font file below `<data_dir>/fonts/`. Default: the font that comes with gammity.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub font: Option<String>,
    /// Text height in pixels of a 1080-line picture (scaled for other sizes). Default: 36.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(range(min = 8, max = 400))]
    #[schemars(extend("default" = 36))]
    pub size: Option<u32>,
    /// Text colour as `#rrggbb`. Default: `#ffffff`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(extend("default" = "#ffffff"))]
    pub color: Option<String>,
    /// Where the text sits. Default: `bottom`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(extend("default" = "bottom"))]
    pub position: Option<Position>,
    /// Distance from the edge. Default: 0, 0.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub offset: Option<Offset>,
    /// A box behind the text.
    #[serde(default, rename = "box", skip_serializing_if = "Option::is_none")]
    pub box_: Option<BurnBox>,
}

/// Video codec of a rendition.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum VideoCodec {
    /// H.264 / AVC.
    H264,
    /// H.265 / HEVC.
    Hevc,
    /// MPEG-2 video (software only).
    Mpeg2,
    /// AV1 (needs a chain that can carry it).
    Av1,
}

impl VideoCodec {
    /// The `snake_case` name used in the config.
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::H264 => "h264",
            Self::Hevc => "hevc",
            Self::Mpeg2 => "mpeg2",
            Self::Av1 => "av1",
        }
    }
}

/// How the picture is fitted to `width` x `height`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum Resize {
    /// Stretch to the exact size.
    Scale,
    /// Keep the aspect ratio and fill the rest with `background` (letterbox).
    Fit,
    /// Keep the aspect ratio and cut what does not fit.
    Crop,
}

/// Rate control.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum RateControl {
    /// Constant bitrate: needs `bitrate_kbps`.
    Cbr,
    /// Variable bitrate around `bitrate_kbps`, at most `max_bitrate_kbps`.
    Vbr,
    /// Constant quality: needs `crf`; `max_bitrate_kbps` caps the peaks.
    Crf,
}

/// Interlaced output.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum Interlace {
    /// Top field first.
    Tff,
    /// Bottom field first.
    Bff,
    /// Macroblock-adaptive (H.264 only).
    Mbaff,
}

/// Pixel format of the encoder input: 8 or 10 bits.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum PixFmt {
    /// 8-bit planar 4:2:0 (default).
    Yuv420p,
    /// 8-bit semi-planar 4:2:0.
    Nv12,
    /// 10-bit planar 4:2:0.
    Yuv420p10le,
    /// 10-bit semi-planar 4:2:0.
    P010le,
}

impl PixFmt {
    /// Whether the format has 10 bits per component.
    #[must_use]
    pub fn is_10bit(self) -> bool {
        matches!(self, Self::Yuv420p10le | Self::P010le)
    }
}

/// The marker value `"copy"`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum CopyMarker {
    /// Pass the track through untouched.
    Copy,
}

/// Video of one rendition: `"copy"` or an encoder setup.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(untagged)]
pub enum Video {
    /// `"copy"`: the source video is passed through (audio-only transcoding).
    Copy(CopyMarker),
    /// Decode and encode.
    Encode(Box<VideoEncode>),
}

/// The encoder setup of a rendition.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct VideoEncode {
    /// Output codec.
    pub codec: VideoCodec,
    /// Width in pixels (even). Omit one of `width` and `height` to keep the aspect ratio;
    /// omit both to keep the source size.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(range(min = 16, max = 8192))]
    pub width: Option<u32>,
    /// Height in pixels (even).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(range(min = 16, max = 4320))]
    pub height: Option<u32>,
    /// How the picture is fitted when both `width` and `height` are set. Default: `fit`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(extend("default" = "fit"))]
    pub resize: Option<Resize>,
    /// Fill colour of `resize: "fit"` as `#rrggbb`. Default: `#000000`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(extend("default" = "#000000"))]
    pub background: Option<String>,
    /// Sample aspect ratio `N:D` of the output. Default: `1:1` (square pixels).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(extend("default" = "1:1"))]
    pub sar: Option<String>,
    /// Display aspect ratio `N:D` of the output; exclusive with `sar`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dar: Option<String>,
    /// Rate control. Default: `vbr` when `bitrate_kbps` is set, `crf` when only `crf` is.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rc: Option<RateControl>,
    /// Target bitrate in kbit/s.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(range(min = 16, max = 200_000))]
    pub bitrate_kbps: Option<u32>,
    /// Peak bitrate in kbit/s (`vbr`, and `crf` as a cap).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(range(min = 16, max = 400_000))]
    pub max_bitrate_kbps: Option<u32>,
    /// Size of the rate-control buffer in milliseconds of `max_bitrate_kbps` (or
    /// `bitrate_kbps`). Default: 2000.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(range(min = 50, max = 30_000))]
    #[schemars(extend("default" = 2000))]
    pub buffer_ms: Option<u32>,
    /// Constant rate factor (`rc: "crf"`): 0 to 51 for H.264 and HEVC, 0 to 63 for AV1.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(range(max = 63))]
    pub crf: Option<u32>,
    /// Encoder profile: `baseline`, `main`, `high`, `high10` (H.264), `main`, `main10` (HEVC),
    /// `simple`, `main` (MPEG-2), `main` (AV1).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub profile: Option<String>,
    /// Encoder level such as `4.1`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub level: Option<String>,
    /// Speed/quality preset: `ultrafast` to `placebo`, `p1` to `p7` (NVENC), or `0` to `13`
    /// (SVT-AV1). Mapped per encoder.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub preset: Option<String>,
    /// Consecutive B-frames.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(range(max = 16))]
    pub b_frames: Option<u32>,
    /// Reference frames.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(range(min = 1, max = 16))]
    pub refs: Option<u32>,
    /// Interlaced output, where the encoder can.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub interlace: Option<Interlace>,
    /// Pixel format; a 10-bit format makes 10-bit output. Default: `yuv420p`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(extend("default" = "yuv420p"))]
    pub pix_fmt: Option<PixFmt>,
    /// Output frame rate. Default: the source rate.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fps: Option<Fps>,
    /// Logo for this rendition; replaces the logo of the transcoder.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub logo: Option<Logo>,
    /// Burn-ins for this rendition; when set they replace those of the transcoder.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub burn: Vec<Burn>,
    /// Private options of the encoder, passed as separate arguments scoped to this output
    /// stream, each with exactly one value. Keys match `^[a-z0-9_-]{1,32}$` and must not be
    /// options of the ffmpeg program, container options or options that read or write files;
    /// values use `A-Z a-z 0-9 _ . : + , -` and name no file or protocol. `x264-params`,
    /// `x265-params` and `svtav1-params` are checked key by key and merged with gammity's.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub encoder_options: BTreeMap<String, String>,
    /// Extra ffmpeg arguments for this output stream, one list item per argument (never a shell
    /// string): an option such as `-bf`, then its value `0`. Only the tuning options of the
    /// allow-list are accepted (see docs/transcoding.md), each with exactly the value it takes.
    /// gammity adds the stream specifier (`-bf:v`) and places them after its own options;
    /// `-x264-params`, `-x265-params`, `-svtav1-params` and `-flags` are merged into gammity's
    /// own. Options that move keyframes or timestamps are refused: set `gop_s`. At most
    /// 32 items of at most 256 printable ASCII characters.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub extra_args: Vec<String>,
}

impl VideoEncode {
    /// An encoder setup with the codec and every other setting at its default.
    #[must_use]
    pub fn new(codec: VideoCodec) -> Self {
        Self {
            codec,
            width: None,
            height: None,
            resize: None,
            background: None,
            sar: None,
            dar: None,
            rc: None,
            bitrate_kbps: None,
            max_bitrate_kbps: None,
            buffer_ms: None,
            crf: None,
            profile: None,
            level: None,
            preset: None,
            b_frames: None,
            refs: None,
            interlace: None,
            pix_fmt: None,
            fps: None,
            logo: None,
            burn: Vec::new(),
            encoder_options: BTreeMap::new(),
            extra_args: Vec::new(),
        }
    }
}

impl Video {
    /// `"copy"`.
    #[must_use]
    pub fn copy() -> Self {
        Self::Copy(CopyMarker::Copy)
    }

    /// An encode with the given codec and defaults for everything else.
    #[must_use]
    pub fn encode(codec: VideoCodec) -> Self {
        Self::Encode(Box::new(VideoEncode::new(codec)))
    }
}

/// Audio codec of an output track.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum AudioCodec {
    /// Pass the track through untouched.
    Copy,
    /// AAC-LC.
    Aac,
    /// MPEG-1 Layer II.
    Mp2,
    /// Opus.
    Opus,
    /// Dolby Digital (AC-3).
    Ac3,
    /// Dolby Digital Plus (E-AC-3).
    Eac3,
    /// G.711 A-law (8 kHz mono).
    Alaw,
    /// G.711 mu-law (8 kHz mono).
    Mulaw,
}

/// Channel layout of an output track (downmix and upmix are explicit).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub enum ChannelLayout {
    /// One channel.
    #[serde(rename = "mono")]
    Mono,
    /// Two channels.
    #[serde(rename = "stereo")]
    Stereo,
    /// Five channels and a low-frequency channel.
    #[serde(rename = "5.1")]
    Surround51,
    /// Seven channels and a low-frequency channel.
    #[serde(rename = "7.1")]
    Surround71,
}

impl ChannelLayout {
    /// The number of channels.
    #[must_use]
    pub fn channels(self) -> u32 {
        match self {
            Self::Mono => 1,
            Self::Stereo => 2,
            Self::Surround51 => 6,
            Self::Surround71 => 8,
        }
    }
}

/// EBU R128 loudness normalisation (single pass).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct AudioLoudness {
    /// Target integrated loudness in LUFS. Default: -23.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(range(min = -70.0, max = -5.0))]
    #[schemars(extend("default" = -23))]
    pub target_lufs: Option<f64>,
    /// True-peak ceiling in dBTP. Default: -1.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(range(min = -9.0, max = 0.0))]
    #[schemars(extend("default" = -1))]
    pub true_peak_db: Option<f64>,
    /// Target loudness range in LU. Default: 7.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(range(min = 1.0, max = 20.0))]
    #[schemars(extend("default" = 7))]
    pub range_lu: Option<f64>,
}

/// How one audio track is encoded.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct AudioProfile {
    /// Output codec. Default: `aac`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(extend("default" = "aac"))]
    pub codec: Option<AudioCodec>,
    /// Bitrate in kbit/s. Default: 128 per stereo track (a codec default otherwise).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(range(min = 6, max = 1024))]
    pub bitrate_kbps: Option<u32>,
    /// Sample rate in Hz: 8000, 11025, 16000, 22050, 24000, 32000, 44100, 48000 or 96000.
    /// Default: 48000.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(extend("default" = 48000))]
    pub sample_rate: Option<u32>,
    /// Number of channels (1 to 8); exclusive with `layout`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(range(min = 1, max = 8))]
    pub channels: Option<u32>,
    /// Channel layout; exclusive with `channels`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub layout: Option<ChannelLayout>,
    /// Gain in dB; exclusive with `volume`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(range(min = -60.0, max = 30.0))]
    pub volume_db: Option<f64>,
    /// Gain as a factor (1 = unchanged); exclusive with `volume_db`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(range(min = 0.0, max = 20.0))]
    pub volume: Option<f64>,
    /// Loudness normalisation.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(extend("x-inherits" = true))]
    pub loudness: Option<AudioLoudness>,
    /// Turn every channel of the track into its own mono track.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub split_channels: Option<bool>,
    /// Private options of the audio encoder, passed as separate arguments scoped to this
    /// output stream. The same rules as the video `encoder_options`: one value per key, keys
    /// match `^[a-z0-9_-]{1,32}$` and are no program, container or file options; values use
    /// `A-Z a-z 0-9 _ . : + , -`. Not with `codec: "copy"`.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub encoder_options: BTreeMap<String, String>,
    /// Extra ffmpeg arguments for this output stream, one list item per argument: the audio
    /// options of the allow-list (see the video `extra_args`). gammity adds the stream specifier
    /// (`-cutoff:a` for `-cutoff`) and places them after its own options. Not with
    /// `codec: "copy"`. A rendition's audio that sets them replaces the list of the default
    /// audio; one that changes the codec drops the inherited list.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub extra_args: Vec<String>,
}

/// One entry of `audio_tracks[]`: which source track and how to encode it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct AudioTrack {
    /// Select the source track by its position among the audio tracks, from 0.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub index: Option<u32>,
    /// Select the source tracks with this language (ISO 639-2, three letters).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub language: Option<String>,
    /// Select the source track with this PID.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pid: Option<u16>,
    /// Select the source tracks with a PID selector of audio alternatives: `audio:<language>`,
    /// `audio#<position>`, `audio:<language>#<position>`, `audio` or a PID number, with
    /// fallbacks separated by `|` (`audio:nld | audio:eng | audio#0`): the first alternative
    /// that matches a source track is used.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub select: Option<super::PidSelector>,
    /// PID of the output track. Default: derived deterministically, so a restart never
    /// renumbers a rendition.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub out_pid: Option<u16>,
    /// Language written on the output track. Default: the language of the source track.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub out_language: Option<String>,
    /// How to encode it. Default: the `audio` of the transcoder.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(extend("x-inherits" = true))]
    pub audio: Option<AudioProfile>,
}

/// One output of a transcoder: a rendition of the ladder.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Rendition {
    /// Rendition id, unique within the transcoder; `transcode` inputs name it. Lowercase letters,
    /// digits, `_` and `-`.
    pub id: String,
    /// The video: `"copy"` or an encoder setup.
    pub video: Video,
    /// Audio of this rendition; replaces the `audio` of the transcoder.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(extend("x-inherits" = true))]
    pub audio: Option<AudioProfile>,
}

/// A change to one rendition of the profile a transcoder (or a stream's `transcode`) uses
/// (`rendition_overrides[]`): the rendition with the same `id` in the profile, with the fields
/// set here on top. Every field left out keeps following the profile, so a later change of the
/// profile still reaches it. See "Profiles" in docs/transcoding-profiles.md.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct RenditionOverride {
    /// Id of the rendition of the profile this changes.
    pub id: String,
    /// Video settings that replace the profile's, field by field (`bitrate_kbps`, `width`,
    /// `preset`, ...): the fields of a rendition's `video`. `null` removes a field the profile
    /// sets; `"copy"` passes the source video through instead. An override that changes the
    /// `codec` drops the profile's `profile`, `level`, `preset`, `encoder_options` and
    /// `extra_args` (they belong to the other encoder) unless it sets them itself.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub video: Option<VideoOverride>,
    /// Audio settings that replace the profile's rendition audio, field by field.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(extend("x-inherits" = true))]
    pub audio: Option<AudioProfile>,
}

/// The `video` of a rendition override: `"copy"` or the video fields that change.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(untagged)]
pub enum VideoOverride {
    /// `"copy"`: pass the source video through.
    Copy(CopyMarker),
    /// Video fields that replace the profile's (`null` removes one).
    Fields(serde_json::Map<String, serde_json::Value>),
}

/// Defines a struct with the tunables shared by `transcoders[]`, `transcode_profiles[]` and
/// `streams[].transcode` after the fields of `$extra`. All carry the same fields so a
/// transcoder (or a stream) can override any of them; the macro keeps the lists identical.
macro_rules! transcode_params {
    ($(#[$meta:meta])* pub struct $name:ident { $($extra:tt)* }) => {
        $(#[$meta])*
        #[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
        #[serde(deny_unknown_fields)]
        pub struct $name {
            $($extra)*
            /// Hardware pipeline. Default: `auto`.
            #[serde(default, skip_serializing_if = "Option::is_none")]
            #[schemars(extend("default" = "auto"))]
            pub hw: Option<HwKind>,
            /// GPU: `auto`, an index (`0`) or a render node (`/dev/dri/renderD128`). Default: `auto`.
            #[serde(default, skip_serializing_if = "Option::is_none")]
            #[schemars(extend("default" = "auto"))]
            pub device: Option<String>,
            /// Where the source is decoded. Default: `auto`.
            #[serde(default, skip_serializing_if = "Option::is_none")]
            #[schemars(extend("default" = "auto"))]
            pub decode: Option<DecodeMode>,
            /// Deinterlacing. Default: `auto`.
            #[serde(default, skip_serializing_if = "Option::is_none")]
            #[schemars(extend("default" = "auto"))]
            pub deinterlace: Option<Deinterlace>,
            /// Output rate of the deinterlacer. Default: `frame`.
            #[serde(default, skip_serializing_if = "Option::is_none")]
            #[schemars(extend("default" = "frame"))]
            pub deinterlace_rate: Option<DeinterlaceRate>,
            /// Crop after decoding.
            #[serde(default, skip_serializing_if = "Option::is_none")]
            pub crop: Option<Crop>,
            /// Keyframe interval in seconds on the source timeline; exclusive with `gop_frames`.
            /// Default: 2.
            #[serde(default, skip_serializing_if = "Option::is_none")]
            #[schemars(range(min = 0.1, max = 20.0))]
            #[schemars(extend("default" = 2))]
            pub gop_s: Option<f64>,
            /// Keyframe interval in frames; exclusive with `gop_s`.
            #[serde(default, skip_serializing_if = "Option::is_none")]
            #[schemars(range(min = 1, max = 1200))]
            pub gop_frames: Option<u32>,
            /// Open GOPs (software encoders only, not in a ladder that feeds `variants`).
            /// Default: closed.
            #[serde(default, skip_serializing_if = "Option::is_none")]
            pub open_gop: Option<bool>,
            /// Frame rate for every rendition that does not set its own.
            #[serde(default, skip_serializing_if = "Option::is_none")]
            pub fps: Option<Fps>,
            /// Logo for every rendition that does not set its own.
            #[serde(default, skip_serializing_if = "Option::is_none")]
            pub logo: Option<Logo>,
            /// Burn-ins for every rendition that does not set its own.
            #[serde(default, skip_serializing_if = "Vec::is_empty")]
            pub burn: Vec<Burn>,
            /// What to do with renditions that do not fit on the GPUs. Default: `cpu`.
            #[serde(default, skip_serializing_if = "Option::is_none")]
            #[schemars(extend("default" = "cpu"))]
            pub on_full: Option<OnFull>,
            /// Default audio encoding. Default: AAC 128 kbit/s at 48 kHz.
            #[serde(default, skip_serializing_if = "Option::is_none")]
            #[schemars(extend("x-inherits" = true))]
            pub audio: Option<AudioProfile>,
            /// Explicit mapping of audio tracks. Default: every source track with `audio`.
            #[serde(default, skip_serializing_if = "Vec::is_empty")]
            pub audio_tracks: Vec<AudioTrack>,
            /// Teletext and DVB subtitle tracks. Default: `copy`.
            #[serde(default, skip_serializing_if = "Option::is_none")]
            #[schemars(extend("default" = "copy"))]
            pub subtitles: Option<PassThrough>,
            /// Data tracks such as SCTE-35. Default: `copy`.
            #[serde(default, skip_serializing_if = "Option::is_none")]
            #[schemars(extend("default" = "copy"))]
            pub data: Option<PassThrough>,
            /// The ladder. When set it replaces the renditions of the profile.
            #[serde(default, skip_serializing_if = "Vec::is_empty")]
            pub renditions: Vec<Rendition>,
        }
    };
}

transcode_params! {
    /// A transcoder: one ffmpeg process that decodes a stream once and encodes all its
    /// renditions. Each rendition becomes a normal stream through a `transcode`
    /// input.
    pub struct Transcoder {
        /// Transcoder id; lowercase letters, digits, `_` and `-`.
        pub id: String,
        /// Disabled transcoders never run.
        #[serde(default = "d::yes::get", skip_serializing_if = "d::yes::is")]
        #[schemars(transform = d::yes::schema)]
        pub enabled: bool,
        /// Id of the stream whose output is transcoded.
        pub source: String,
        /// Id of a `transcode_profiles[]` entry that supplies every field this transcoder
        /// does not set itself.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub profile: Option<String>,
        /// Changes to single renditions of the profile, matched by rendition id. Only with
        /// `profile` and without `renditions` of its own (those replace the profile's ladder).
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        pub rendition_overrides: Vec<RenditionOverride>,
        /// Where the transcoder runs in a cluster: one node of a group that shares
        /// the role `transcode`, chosen by the controller's scheduler.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub placement: Option<super::TranscoderPlacement>,
    }
}

/// What the archive of a stream with `transcode` records (`streams[].transcode.record`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum TranscodeRecord {
    /// The primary (first) rendition: what viewers get.
    #[default]
    Output,
    /// The stream before transcoding (after descrambling and component selection).
    Source,
}

impl TranscodeRecord {
    /// The name in the config.
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Output => "output",
            Self::Source => "source",
        }
    }
}

transcode_params! {
    /// Inline transcoding of a stream (`streams[].transcode`): the stream itself is
    /// converted. The operator keeps one stream (one id, the same play URLs); the first
    /// rendition is what the stream carries, and with two or more renditions its HLS and
    /// DASH outputs become ABR ladders. See "Two ways to transcode" in docs/transcoding.md.
    pub struct StreamTranscode {
        /// `false` keeps the section but runs the stream untranscoded. Default: true.
        #[serde(default = "d::yes::get", skip_serializing_if = "d::yes::is")]
        #[schemars(transform = d::yes::schema)]
        pub enabled: bool,
        /// Id of a `transcode_profiles[]` entry that supplies every field this section does
        /// not set itself.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub profile: Option<String>,
        /// Changes to single renditions of the profile, matched by rendition id. Only with
        /// `profile` and without `renditions` of its own (those replace the profile's ladder).
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        pub rendition_overrides: Vec<RenditionOverride>,
        /// What the stream's archive (`dvr`) records: `output` (the primary rendition) or
        /// `source` (the stream before transcoding). The archive keeps the stream's name
        /// either way. Default: `output`.
        #[serde(default, skip_serializing_if = "d::is_default")]
        #[schemars(extend("default" = "output"))]
        pub record: TranscodeRecord,
        /// Where the transcoding runs in a cluster: one node of a group with the role
        /// `transcode`. Default for a stream with `placement`: the group of
        /// `placement.ingest`.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub placement: Option<super::TranscoderPlacement>,
        /// When the transcoder stops, viewers get the stream's slate or fallback video instead
        /// of nothing. `auto` sends the stream's fallback (its lowest-priority `image` or
        /// looping `file` input), rendered once per rendition in the rendition's codec, size
        /// and bitrate, without the failed worker; `off` lets the stream go down. A
        /// stream without such an input goes down either way. Default: `auto`.
        #[serde(default, skip_serializing_if = "d::is_default")]
        #[schemars(extend("default" = "auto"))]
        pub fallback: TranscodeFallback,
    }
}

/// What a stream that is transcoded inline sends while its transcoder is down
/// (`streams[].transcode.fallback`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum TranscodeFallback {
    /// The stream's fallback input, rendered per rendition independently of the worker.
    #[default]
    Auto,
    /// Nothing: the stream goes down until the worker is back.
    Off,
}

impl StreamTranscode {
    /// The renditions in force: its own, else those of the profile it names in `config` with
    /// the `rendition_overrides` applied (an override that does not apply is left out here;
    /// validation reports it).
    #[must_use]
    pub fn effective_renditions<'a>(&'a self, config: &'a super::Config) -> Cow<'a, [Rendition]> {
        crate::profile::renditions_lenient(
            &self.renditions,
            self.profile
                .as_deref()
                .and_then(|p| config.transcode_profile(p)),
            &self.rendition_overrides,
        )
    }
}

transcode_params! {
    /// A reusable set of transcoder settings that `transcoders[].profile` and
    /// `streams[].transcode.profile` point at.
    pub struct TranscodeProfile {
        /// Profile id; lowercase letters, digits, `_` and `-`.
        pub id: String,
        /// Free text for people.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub description: Option<String>,
    }
}

/// The transcoding policy of one cluster node (`cluster.nodes[].transcoding`, the
/// `transcoding` of a neighbor node, AD-N13): lighter settings of shared profiles for this
/// node only. Every user of a profile (a transcoder, a stream's `transcode`, a capture input)
/// that runs on the node gets the profile with the node's changes; what the user sets itself
/// still wins (profile, then node, then user). Rendition ids never change per node.
/// Controller-managed like `sync`; needs cluster protocol 1.2 on every node.
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct NodeTranscoding {
    /// The profiles this node runs with other settings, at most one entry per profile.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub profiles: Vec<NodeProfileOverride>,
}

impl NodeTranscoding {
    /// The entry for profile `id`.
    #[must_use]
    pub fn profile(&self, id: &str) -> Option<&NodeProfileOverride> {
        self.profiles.iter().find(|p| p.id == id)
    }
}

/// The changes one node makes to one profile (`transcoding.profiles[]` of a node).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct NodeProfileOverride {
    /// Id of the `transcode_profiles[]` entry this changes.
    pub id: String,
    /// Hardware pipeline on this node, instead of the profile's.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hw: Option<HwKind>,
    /// What happens to renditions that do not fit on a GPU of this node, instead of the
    /// profile's.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub on_full: Option<OnFull>,
    /// Changes to renditions of the profile on this node, by rendition id, like a transcoder's
    /// `rendition_overrides`. A node override cannot switch a rendition between copying and
    /// encoding its video (the streams of the ladder are the same on every node).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub rendition_overrides: Vec<RenditionOverride>,
}

impl NodeProfileOverride {
    /// Whether it changes nothing.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.hw.is_none() && self.on_full.is_none() && self.rendition_overrides.is_empty()
    }
}

/// A GPU limit and switch (`settings.transcoding.gpus[]`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct GpuLimit {
    /// The device: an index (`0`) or a render node (`/dev/dri/renderD128`).
    pub device: String,
    /// Disabled devices are never used. Default: true.
    #[serde(default = "d::yes::get", skip_serializing_if = "d::yes::is")]
    #[schemars(transform = d::yes::schema)]
    pub enabled: bool,
    /// Most encode/decode sessions gammity starts on it. Default: what the probe finds.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(range(min = 1))]
    pub max_sessions: Option<u32>,
    /// Most video memory gammity uses on it, in MiB. Default: what the probe finds.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(range(min = 1))]
    pub max_memory_mb: Option<u32>,
}

/// `settings.transcoding`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields, default)]
pub struct TranscodingSettings {
    /// Most ffmpeg processes at the same time on this node.
    #[serde(skip_serializing_if = "d::transcode_max_processes::is")]
    #[schemars(transform = d::transcode_max_processes::schema)]
    #[schemars(range(min = 1, max = 256))]
    pub max_processes: u32,
    /// Nice value of the ffmpeg processes (0 to 19; higher gives way to other work).
    #[serde(skip_serializing_if = "d::transcode_nice::is")]
    #[schemars(transform = d::transcode_nice::schema)]
    #[schemars(range(max = 19))]
    pub nice: u32,
    /// How long a hardware worker may take to start, in seconds: until its first output (at
    /// most this long) the stdin stall and the other watchdogs do not fire, so a slow GPU
    /// initialisation is not taken for a hang. Software workers get 5 s.
    #[serde(skip_serializing_if = "d::transcode_start_grace_s::is")]
    #[schemars(transform = d::transcode_start_grace_s::schema)]
    #[schemars(range(min = 1, max = 300))]
    pub start_grace_s: u32,
    /// Most workers per GPU in their start phase at once (launched, not delivering yet); on
    /// the CPU at least one per core. A cold start of many transcoders then does not
    /// initialise every GPU context at once.
    #[serde(skip_serializing_if = "d::transcode_max_concurrent_starts::is")]
    #[schemars(transform = d::transcode_max_concurrent_starts::schema)]
    #[schemars(range(min = 1, max = 256))]
    pub max_concurrent_starts: u32,
    /// Limits and switches per GPU. A GPU without an entry gets the limits the probe finds.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub gpus: Vec<GpuLimit>,
    /// Offer the separate-streams model of transcoding (`transcoders[]`, where the source
    /// and every rendition are streams of their own) next to transcoding a stream itself
    /// (`streams[].transcode`). Off: the dashboard offers only `streams[].transcode`. A
    /// config that already has `transcoders[]` keeps them working and shown, as if this
    /// were on. Default: false.
    #[serde(skip_serializing_if = "d::is_false")]
    #[schemars(extend("default" = false))]
    pub separate_streams: bool,
}

impl TranscodingSettings {
    /// Whether the separate-streams model is in use in `config`: the setting, or any
    /// `transcoders[]` entry (existing setups keep working, as if the setting were on).
    #[must_use]
    pub fn separate_streams_in_use(&self, config: &super::Config) -> bool {
        self.separate_streams || !config.transcoders.is_empty()
    }
}

impl Default for TranscodingSettings {
    fn default() -> Self {
        Self {
            max_processes: d::transcode_max_processes::get(),
            nice: d::transcode_nice::get(),
            start_grace_s: d::transcode_start_grace_s::get(),
            max_concurrent_starts: d::transcode_max_concurrent_starts::get(),
            gpus: Vec::new(),
            separate_streams: false,
        }
    }
}
