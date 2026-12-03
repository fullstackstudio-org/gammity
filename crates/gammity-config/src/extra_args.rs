//! The allow-list of `extra_args`: the free ffmpeg arguments of a video or audio stream.
//!
//! ffmpeg reads its command line with its own option table: an option that takes no value
//! followed by an item makes that item an output file, and an option that needs a value as the
//! last item swallows the next argument gammity writes. A deny list cannot follow that table, so
//! `extra_args` accepts only the options listed here. Every entry has a fixed arity (the value it
//! takes) and a value rule, per track type and optionally per encoder family. The validator, the
//! command builder and the dashboard (through the JSON export, see [`table_json_pretty`]) all
//! read this one table.
//!
//! Options that move keyframes or timestamps are never listed: gammity owns the keyframe grid
//! the renditions of a ladder share. Parameter lists (`-x264-params`, `-x265-params`,
//! `-svtav1-params`) are parsed key by key against their own allow-list and merged into the
//! parameter string gammity builds, so gammity's keys stay in force.

use std::collections::BTreeSet;

use serde::Serialize;

use crate::model::{AudioCodec, VideoCodec};

/// Most items of one `extra_args` list.
pub const MAX_ITEMS: usize = 32;
/// Longest item, in bytes.
pub const MAX_BYTES: usize = 256;
/// Most `key=value` items of one parameter list.
pub const MAX_PARAMS: usize = 32;

/// The track type an argument list belongs to.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Track {
    /// A video stream.
    Video,
    /// An audio stream.
    Audio,
}

/// An encoder family: the encoders that share option names.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Family {
    /// libx264.
    X264,
    /// libx265.
    X265,
    /// libsvtav1.
    Svtav1,
    /// libaom-av1 (the software AV1 encoder when the build has no libsvtav1).
    Aom,
    /// mpeg2video.
    Mpeg2,
    /// NVIDIA NVENC (`h264_nvenc`, `hevc_nvenc`, `av1_nvenc`).
    Nvenc,
    /// Intel Quick Sync (`h264_qsv`, `hevc_qsv`, `av1_qsv`).
    Qsv,
    /// VAAPI (`h264_vaapi`, `hevc_vaapi`, `av1_vaapi`).
    Vaapi,
    /// AMD AMF (`h264_amf`, `hevc_amf`, `av1_amf`).
    Amf,
    /// The native AAC encoder.
    Aac,
    /// libopus.
    Opus,
    /// The AC-3 and E-AC-3 encoders.
    Ac3,
    /// The MPEG-1 Layer II encoder.
    Mp2,
    /// G.711 A-law and mu-law.
    G711,
}

impl Family {
    /// Every family, in order.
    pub const ALL: &'static [Family] = &[
        Self::X264,
        Self::X265,
        Self::Svtav1,
        Self::Aom,
        Self::Mpeg2,
        Self::Nvenc,
        Self::Qsv,
        Self::Vaapi,
        Self::Amf,
        Self::Aac,
        Self::Opus,
        Self::Ac3,
        Self::Mp2,
        Self::G711,
    ];

    /// The name shown in messages.
    #[must_use]
    pub fn label(self) -> &'static str {
        match self {
            Self::X264 => "libx264",
            Self::X265 => "libx265",
            Self::Svtav1 => "libsvtav1",
            Self::Aom => "libaom-av1",
            Self::Mpeg2 => "mpeg2video",
            Self::Nvenc => "NVENC",
            Self::Qsv => "QSV",
            Self::Vaapi => "VAAPI",
            Self::Amf => "AMF",
            Self::Aac => "aac",
            Self::Opus => "libopus",
            Self::Ac3 => "ac3/eac3",
            Self::Mp2 => "mp2",
            Self::G711 => "G.711",
        }
    }

    /// The track type the family encodes.
    #[must_use]
    pub fn track(self) -> Track {
        match self {
            Self::X264
            | Self::X265
            | Self::Svtav1
            | Self::Aom
            | Self::Mpeg2
            | Self::Nvenc
            | Self::Qsv
            | Self::Vaapi
            | Self::Amf => Track::Video,
            Self::Aac | Self::Opus | Self::Ac3 | Self::Mp2 | Self::G711 => Track::Audio,
        }
    }

    /// The software encoder family of a video codec.
    #[must_use]
    pub fn software_video(codec: VideoCodec) -> Self {
        match codec {
            VideoCodec::H264 => Self::X264,
            VideoCodec::Hevc => Self::X265,
            VideoCodec::Av1 => Self::Svtav1,
            VideoCodec::Mpeg2 => Self::Mpeg2,
        }
    }

    /// The families that can encode a video codec: the software encoders (a GPU transcoder can
    /// fall back to them; AV1 has libsvtav1 and, as the fallback, libaom-av1) and the GPU
    /// families that have an encoder for it.
    #[must_use]
    pub fn video_candidates(codec: VideoCodec) -> Vec<Self> {
        let mut out = vec![Self::software_video(codec)];
        if codec == VideoCodec::Av1 {
            out.push(Self::Aom);
        }
        if codec != VideoCodec::Mpeg2 {
            out.extend([Self::Nvenc, Self::Qsv, Self::Vaapi, Self::Amf]);
        }
        out
    }

    /// The family of an audio codec (`None` for a copy).
    #[must_use]
    pub fn audio(codec: AudioCodec) -> Option<Self> {
        Some(match codec {
            AudioCodec::Copy => return None,
            AudioCodec::Aac => Self::Aac,
            AudioCodec::Opus => Self::Opus,
            AudioCodec::Ac3 | AudioCodec::Eac3 => Self::Ac3,
            AudioCodec::Mp2 => Self::Mp2,
            AudioCodec::Alaw | AudioCodec::Mulaw => Self::G711,
        })
    }
}

/// How a value is checked.
#[derive(Debug, Clone, Copy, PartialEq, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Rule {
    /// A whole number in a range.
    Int {
        /// Smallest value.
        min: i64,
        /// Largest value.
        max: i64,
    },
    /// A decimal number in a range.
    Real {
        /// Smallest value.
        min: f64,
        /// Largest value.
        max: f64,
    },
    /// `0`, `1`, `true` or `false`.
    Bool,
    /// A bitrate: digits with an optional `k` or `M` (`1500k`, `8M`), at most 1000 Mbit/s.
    Bitrate,
    /// One of a fixed set of words.
    Enum {
        /// The accepted values.
        values: &'static [&'static str],
    },
    /// Two decimal numbers in a range, separated by `,` (or `:` outside a parameter list).
    Pair {
        /// Smallest value of each number.
        min: f64,
        /// Largest value of each number.
        max: f64,
    },
    /// A flag set: `+name` and `-name` items. `add` may be switched on, `remove` switched off.
    Flags {
        /// Flags that may be set with `+`.
        add: &'static [&'static str],
        /// Flags that may be cleared with `-`.
        remove: &'static [&'static str],
    },
    /// A `key=value:key=value` parameter list, checked against its own key table.
    Params {
        /// Which list.
        list: ParamList,
    },
}

impl Rule {
    /// Whether `value` may start with `-` under this rule: a negative number, or a flag set
    /// that clears a flag (`-loop`). Both are checked strictly afterwards.
    fn takes_dash(self, value: &str) -> bool {
        match self {
            Self::Int { .. } | Self::Real { .. } | Self::Pair { .. } => {
                value.as_bytes().get(1).is_some_and(u8::is_ascii_digit)
            }
            Self::Flags { .. } => true,
            _ => false,
        }
    }
}

/// The parameter lists `extra_args` can merge.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ParamList {
    /// `-x264-params`.
    X264,
    /// `-x265-params`.
    X265,
    /// `-svtav1-params`.
    Svtav1,
}

impl ParamList {
    /// The ffmpeg option name.
    #[must_use]
    pub fn option(self) -> &'static str {
        match self {
            Self::X264 => "x264-params",
            Self::X265 => "x265-params",
            Self::Svtav1 => "svtav1-params",
        }
    }

    /// The keys that may be set.
    #[must_use]
    pub fn keys(self) -> &'static [ParamKey] {
        match self {
            Self::X264 => X264_KEYS,
            Self::X265 => X265_KEYS,
            Self::Svtav1 => SVTAV1_KEYS,
        }
    }

    /// The keys gammity sets itself, with why they are refused.
    #[must_use]
    pub fn owned(self) -> &'static [(&'static str, &'static str)] {
        match self {
            Self::X264 => X264_OWNED,
            Self::X265 => X265_OWNED,
            Self::Svtav1 => SVTAV1_OWNED,
        }
    }
}

/// One option `extra_args` accepts.
#[derive(Debug, Clone, Copy, PartialEq, Serialize)]
pub struct OptionSpec {
    /// The name without the dash.
    pub name: &'static str,
    /// The track type.
    pub track: Track,
    /// The encoder families it applies to; empty: every encoder of the track.
    pub families: &'static [Family],
    /// The value it takes; `None`: it takes no value (arity 0).
    pub value: Option<Rule>,
    /// What it does, in a few words (shown in the dashboard).
    pub help: &'static str,
}

impl OptionSpec {
    /// The number of items after the option: 0 or 1.
    #[must_use]
    pub fn arity(&self) -> usize {
        usize::from(self.value.is_some())
    }

    /// Whether the option applies to an encoder of `family`.
    #[must_use]
    pub fn applies(&self, family: Family) -> bool {
        family.track() == self.track
            && (self.families.is_empty() || self.families.contains(&family))
    }
}

/// One key of a parameter list.
#[derive(Debug, Clone, Copy, PartialEq, Serialize)]
pub struct ParamKey {
    /// The key.
    pub name: &'static str,
    /// Its value.
    pub rule: Rule,
}

const fn int(min: i64, max: i64) -> Option<Rule> {
    Some(Rule::Int { min, max })
}
const fn real(min: f64, max: f64) -> Option<Rule> {
    Some(Rule::Real { min, max })
}
const fn words(values: &'static [&'static str]) -> Option<Rule> {
    Some(Rule::Enum { values })
}
const BOOL: Option<Rule> = Some(Rule::Bool);
const BITRATE: Option<Rule> = Some(Rule::Bitrate);

const fn video(
    name: &'static str,
    families: &'static [Family],
    value: Option<Rule>,
    help: &'static str,
) -> OptionSpec {
    OptionSpec {
        name,
        track: Track::Video,
        families,
        value,
        help,
    }
}
const fn audio(
    name: &'static str,
    families: &'static [Family],
    value: Option<Rule>,
    help: &'static str,
) -> OptionSpec {
    OptionSpec {
        name,
        track: Track::Audio,
        families,
        value,
        help,
    }
}

use Family::{Aac, Ac3, Amf, Aom, Mpeg2, Nvenc, Opus, Qsv, Svtav1, Vaapi, X264, X265};

const X26X: &[Family] = &[X264, X265];
const X264_PRESETS: &[&str] = &[
    "ultrafast",
    "superfast",
    "veryfast",
    "faster",
    "fast",
    "medium",
    "slow",
    "slower",
    "veryslow",
    "placebo",
];
const NVENC_PRESETS: &[&str] = &[
    "p1", "p2", "p3", "p4", "p5", "p6", "p7", "slow", "medium", "fast", "hq", "ll", "llhq", "llhp",
    "lossless",
];
const QSV_PRESETS: &[&str] = &[
    "veryfast", "faster", "fast", "medium", "slow", "slower", "veryslow",
];
const LEVELS: &[&str] = &[
    "1", "1b", "1.1", "1.2", "1.3", "2", "2.1", "2.2", "3", "3.1", "3.2", "4", "4.1", "4.2", "5",
    "5.1", "5.2", "6", "6.1", "6.2",
];

/// Every option `extra_args` accepts. One name may have several entries for different
/// families (`-preset` takes other words on NVENC than on libx264).
pub const OPTIONS: &[OptionSpec] = &[
    // ---- video, every encoder --------------------------------------------------------------
    video("b", &[], BITRATE, "target bitrate, e.g. 4000k"),
    video("maxrate", &[], BITRATE, "peak bitrate"),
    video("minrate", &[], BITRATE, "lowest bitrate"),
    video("bufsize", &[], BITRATE, "rate control buffer size"),
    video("bf", &[], int(0, 16), "B-frames between reference frames"),
    video("refs", &[], int(1, 16), "reference frames"),
    video("threads", &[], int(0, 64), "encoder threads (0: automatic)"),
    video("slices", &[], int(0, 64), "slices per picture"),
    video("qmin", &[], int(0, 69), "lowest quantiser"),
    video("qmax", &[], int(0, 69), "highest quantiser"),
    video("qcomp", &[], real(0.0, 1.0), "quantiser curve compression"),
    video(
        "flags",
        &[],
        Some(Rule::Flags {
            add: &["cgop", "low_delay", "loop", "mv4", "qpel", "aic"],
            remove: &["low_delay", "loop", "mv4", "qpel", "aic"],
        }),
        "codec flags such as +low_delay, merged with gammity's",
    ),
    // ---- libx264 and libx265 ---------------------------------------------------------------
    video(
        "preset",
        X26X,
        words(X264_PRESETS),
        "speed and quality trade-off",
    ),
    video(
        "tune",
        &[X264],
        words(&[
            "film",
            "animation",
            "grain",
            "stillimage",
            "psnr",
            "ssim",
            "fastdecode",
            "zerolatency",
        ]),
        "tuning for a kind of content",
    ),
    video(
        "tune",
        &[X265],
        words(&[
            "psnr",
            "ssim",
            "grain",
            "zerolatency",
            "fastdecode",
            "animation",
        ]),
        "tuning for a kind of content",
    ),
    video(
        "profile",
        &[X264],
        words(&["baseline", "main", "high", "high10", "high422", "high444"]),
        "H.264 profile",
    ),
    video(
        "profile",
        &[X265],
        words(&["main", "main10", "main444-8", "main422-10", "main444-10"]),
        "HEVC profile",
    ),
    video(
        "level",
        &[X264, Nvenc],
        words(LEVELS),
        "codec level, e.g. 4.1",
    ),
    video(
        "crf",
        X26X,
        real(0.0, 51.0),
        "constant quality (lower is better)",
    ),
    video(
        "qp",
        &[X264, X265, Nvenc, Vaapi],
        int(0, 51),
        "constant quantiser",
    ),
    video(
        "b_strategy",
        &[X264, Mpeg2, Qsv],
        int(0, 2),
        "how B-frames are chosen",
    ),
    video(
        "coder",
        &[X264],
        words(&["cavlc", "cabac"]),
        "entropy coder",
    ),
    video(
        "motion-est",
        &[X264],
        words(&["dia", "hex", "umh", "esa", "tesa"]),
        "motion estimation method",
    ),
    video(
        "me_method",
        &[X264],
        words(&["dia", "hex", "umh", "esa", "tesa"]),
        "motion estimation method",
    ),
    video("me_range", &[X264], int(4, 64), "motion search range"),
    video("subq", &[X264], int(0, 11), "sub-pixel motion quality"),
    video("trellis", &[X264], int(0, 2), "trellis quantisation"),
    video("aq-mode", &[X264], int(0, 3), "adaptive quantisation mode"),
    video(
        "aq-strength",
        &[X264],
        real(0.0, 3.0),
        "adaptive quantisation strength",
    ),
    video(
        "psy-rd",
        &[X264],
        Some(Rule::Pair {
            min: 0.0,
            max: 10.0,
        }),
        "psycho-visual rate distortion and trellis, e.g. 1.0:0.15",
    ),
    video(
        "deblock",
        &[X264],
        Some(Rule::Pair {
            min: -6.0,
            max: 6.0,
        }),
        "deblocking strength and threshold, e.g. -1:-1",
    ),
    video(
        "weightp",
        &[X264],
        int(0, 2),
        "weighted prediction for P-frames",
    ),
    video("weightb", &[X264], BOOL, "weighted prediction for B-frames"),
    video(
        "b-pyramid",
        &[X264],
        words(&["none", "strict", "normal"]),
        "B-frames as references",
    ),
    video("mbtree", &[X264], BOOL, "macroblock tree rate control"),
    video("8x8dct", &[X264], BOOL, "adaptive 8x8 transform"),
    video("fast-pskip", &[X264], BOOL, "early skip on P-frames"),
    video("mixed-refs", &[X264], BOOL, "one reference per partition"),
    video("aud", &[X264, Vaapi], BOOL, "access unit delimiters"),
    video(
        "a53cc",
        &[X264, X265, Mpeg2],
        BOOL,
        "pass on closed captions (A/53)",
    ),
    video(
        "x264-params",
        &[X264],
        Some(Rule::Params {
            list: ParamList::X264,
        }),
        "libx264 settings key=value:..., merged with gammity's",
    ),
    video(
        "x265-params",
        &[X265],
        Some(Rule::Params {
            list: ParamList::X265,
        }),
        "libx265 settings key=value:..., merged with gammity's",
    ),
    // ---- libsvtav1 -------------------------------------------------------------------------
    video(
        "preset",
        &[Svtav1],
        int(0, 13),
        "speed (0 slowest, 13 fastest)",
    ),
    video(
        "crf",
        &[Svtav1],
        int(1, 63),
        "constant quality (lower is better)",
    ),
    video("qp", &[Svtav1], int(1, 63), "constant quantiser"),
    video(
        "svtav1-params",
        &[Svtav1],
        Some(Rule::Params {
            list: ParamList::Svtav1,
        }),
        "SVT-AV1 settings key=value:..., merged with gammity's",
    ),
    // ---- libaom-av1 ------------------------------------------------------------------------
    video(
        "cpu-used",
        &[Aom],
        int(0, 8),
        "speed (0 slowest, 8 fastest)",
    ),
    video(
        "crf",
        &[Aom],
        int(0, 63),
        "constant quality (lower is better)",
    ),
    video(
        "usage",
        &[Aom],
        words(&["good", "realtime"]),
        "good quality or realtime encoding",
    ),
    video("row-mt", &[Aom], BOOL, "row-based multi-threading"),
    video(
        "tile-columns",
        &[Aom],
        int(0, 2),
        "log2 of the tile columns (the picture must be wide enough)",
    ),
    video(
        "tile-rows",
        &[Aom],
        int(0, 2),
        "log2 of the tile rows (the picture must be high enough)",
    ),
    video("aq-mode", &[Aom], int(0, 3), "adaptive quantisation mode"),
    video("enable-cdef", &[Aom], BOOL, "CDEF filtering"),
    video(
        "denoise-noise-level",
        &[Aom],
        int(0, 50),
        "film grain synthesis strength",
    ),
    // ---- mpeg2video ------------------------------------------------------------------------
    video("intra_vlc", &[Mpeg2], BOOL, "intra VLC table"),
    video("alternate_scan", &[Mpeg2], BOOL, "alternate scan order"),
    // ---- NVENC -----------------------------------------------------------------------------
    video(
        "preset",
        &[Nvenc],
        words(NVENC_PRESETS),
        "speed and quality trade-off",
    ),
    video(
        "tune",
        &[Nvenc],
        words(&["hq", "ll", "ull", "lossless"]),
        "tuning: high quality, low latency, ...",
    ),
    video(
        "profile",
        &[Nvenc],
        words(&["baseline", "main", "high", "high444p", "main10", "rext"]),
        "codec profile",
    ),
    video(
        "rc",
        &[Nvenc],
        words(&["constqp", "vbr", "cbr"]),
        "rate control mode",
    ),
    video(
        "multipass",
        &[Nvenc],
        words(&["disabled", "qres", "fullres"]),
        "two-pass encoding within one frame",
    ),
    video(
        "rc-lookahead",
        &[X264, Nvenc],
        int(0, 250),
        "frames to look ahead",
    ),
    video(
        "spatial-aq",
        &[Nvenc],
        BOOL,
        "spatial adaptive quantisation",
    ),
    video(
        "temporal-aq",
        &[Nvenc],
        BOOL,
        "temporal adaptive quantisation",
    ),
    video(
        "aq-strength",
        &[Nvenc],
        int(1, 15),
        "adaptive quantisation strength",
    ),
    video("cq", &[Nvenc], real(0.0, 51.0), "constant quality level"),
    video("zerolatency", &[Nvenc], BOOL, "no reordering delay"),
    video("delay", &[Nvenc], int(0, 32), "frames of output delay"),
    video("surfaces", &[Nvenc], int(0, 64), "concurrent surfaces"),
    video(
        "b_ref_mode",
        &[Nvenc],
        words(&["disabled", "each", "middle"]),
        "B-frames as references",
    ),
    // ---- QSV -------------------------------------------------------------------------------
    video(
        "preset",
        &[Qsv],
        words(QSV_PRESETS),
        "speed and quality trade-off",
    ),
    video("look_ahead", &[Qsv], BOOL, "look-ahead rate control"),
    video(
        "look_ahead_depth",
        &[Qsv],
        int(0, 100),
        "frames to look ahead",
    ),
    video("extbrc", &[Qsv], BOOL, "extended bitrate control"),
    video("mbbrc", &[Qsv], BOOL, "macroblock-level bitrate control"),
    video("low_power", &[Qsv, Vaapi], BOOL, "low-power encoding mode"),
    video(
        "async_depth",
        &[Qsv, Vaapi],
        int(1, 64),
        "parallel frames in flight",
    ),
    // ---- VAAPI -----------------------------------------------------------------------------
    video(
        "rc_mode",
        &[Vaapi],
        words(&["CQP", "CBR", "VBR", "ICQ", "QVBR", "AVBR"]),
        "rate control mode",
    ),
    video(
        "quality",
        &[Vaapi],
        int(0, 100),
        "speed and quality trade-off",
    ),
    // ---- AMF -------------------------------------------------------------------------------
    video(
        "usage",
        &[Amf],
        words(&[
            "transcoding",
            "ultralowlatency",
            "lowlatency",
            "webcam",
            "high_quality",
            "lowlatency_high_quality",
        ]),
        "encoder usage",
    ),
    video(
        "quality",
        &[Amf],
        words(&["speed", "balanced", "quality"]),
        "speed and quality trade-off",
    ),
    video(
        "rc",
        &[Amf],
        words(&[
            "cqp",
            "cbr",
            "vbr_peak",
            "vbr_latency",
            "qvbr",
            "hqvbr",
            "hqcbr",
        ]),
        "rate control mode",
    ),
    video("preanalysis", &[Amf], BOOL, "pre-analysis"),
    video("vbaq", &[Amf], BOOL, "variance based adaptive quantisation"),
    video("enforce_hrd", &[Amf], BOOL, "enforce the HRD buffer model"),
    // ---- audio -----------------------------------------------------------------------------
    audio(
        "cutoff",
        &[Aac, Opus, Ac3],
        int(0, 48000),
        "low-pass cutoff in Hz",
    ),
    audio(
        "aac_coder",
        &[Aac],
        words(&["twoloop", "fast"]),
        "AAC coding method",
    ),
    audio("aac_ms", &[Aac], BOOL, "mid/side stereo"),
    audio("aac_is", &[Aac], BOOL, "intensity stereo"),
    audio("aac_pns", &[Aac], BOOL, "perceptual noise substitution"),
    audio("aac_tns", &[Aac], BOOL, "temporal noise shaping"),
    audio(
        "profile",
        &[Aac],
        words(&["aac_low", "mpeg2_aac_low"]),
        "AAC profile",
    ),
    audio(
        "application",
        &[Opus],
        words(&["voip", "audio", "lowdelay"]),
        "intended use",
    ),
    audio(
        "frame_duration",
        &[Opus],
        words(&["2.5", "5", "10", "20", "40", "60", "80", "100", "120"]),
        "frame length in ms",
    ),
    audio(
        "vbr",
        &[Opus],
        words(&["off", "on", "constrained"]),
        "variable bitrate mode",
    ),
    audio(
        "compression_level",
        &[Opus],
        int(0, 10),
        "encoder complexity",
    ),
    audio(
        "packet_loss",
        &[Opus],
        int(0, 100),
        "expected packet loss in %",
    ),
    audio("fec", &[Opus], BOOL, "in-band forward error correction"),
    audio(
        "apply_phase_inv",
        &[Opus],
        BOOL,
        "intensity stereo phase inversion",
    ),
    audio("dialnorm", &[Ac3], int(-31, -1), "dialogue level in dBFS"),
    audio(
        "dsur_mode",
        &[Ac3],
        words(&["notindicated", "on", "off"]),
        "Dolby Surround mode",
    ),
    audio("stereo_rematrixing", &[Ac3], BOOL, "stereo rematrixing"),
];

/// Options refused with a specific reason, so the message can say why. Every option that is not
/// in [`OPTIONS`] is refused as well.
pub const REFUSED: &[(&str, &str)] = &[
    (
        "g",
        "gammity owns the keyframe interval so every rendition cuts at the same points: set gop_s",
    ),
    (
        "keyint_min",
        "gammity owns the keyframe interval so every rendition cuts at the same points: set gop_s",
    ),
    (
        "force_key_frames",
        "gammity places the keyframes on a shared grid: set gop_s",
    ),
    (
        "forced-idr",
        "gammity places the keyframes on a shared grid: set gop_s",
    ),
    (
        "sc_threshold",
        "scene cuts would add keyframes off the shared grid: set gop_s",
    ),
    (
        "no-scenecut",
        "scene cuts would add keyframes off the shared grid: set gop_s",
    ),
    (
        "strict_gop",
        "gammity owns the keyframe interval: set gop_s",
    ),
    (
        "intra-refresh",
        "periodic intra refresh replaces keyframes: set gop_s",
    ),
    (
        "nal-hrd",
        "gammity sets the HRD signalling from the rate control: set rc",
    ),
    (
        "bsf",
        "a bitstream filter can rewrite timestamps after the encoder",
    ),
    (
        "absf",
        "a bitstream filter can rewrite timestamps after the encoder",
    ),
    (
        "vbsf",
        "a bitstream filter can rewrite timestamps after the encoder",
    ),
    (
        "copyts",
        "gammity owns the timestamps the keyframe alignment relies on",
    ),
    (
        "nocopyts",
        "gammity owns the timestamps the keyframe alignment relies on",
    ),
    (
        "vsync",
        "gammity owns the timestamps the keyframe alignment relies on",
    ),
    (
        "fps_mode",
        "gammity owns the timestamps the keyframe alignment relies on",
    ),
    ("r", "the frame rate is the typed setting fps"),
    ("s", "the size is the typed settings width and height"),
    ("vf", "filters are typed settings"),
    ("af", "filters are typed settings"),
    ("filter", "filters are typed settings"),
    ("filter_complex", "filters are typed settings"),
    ("vstats", "writes a statistics file"),
    ("vstats_file", "writes a statistics file"),
    ("stats", "writes a statistics file"),
    ("pass", "writes a statistics file"),
    ("passlogfile", "writes a statistics file"),
    (
        "x264opts",
        "use -x264-params, which gammity merges key by key",
    ),
    ("target", "changes the container"),
    ("f", "changes the container"),
    ("pre", "reads a preset file"),
    ("fpre", "reads a preset file"),
    ("vpre", "reads a preset file"),
    ("apre", "reads a preset file"),
    ("spre", "reads a preset file"),
    ("i", "adds an input"),
    ("map", "changes which streams are written"),
    ("c", "changes the codec gammity chose: set codec"),
    ("codec", "changes the codec gammity chose: set codec"),
    ("vcodec", "changes the codec gammity chose: set codec"),
    ("acodec", "changes the codec gammity chose: set codec"),
    ("init_hw_device", "changes the device gammity chose"),
    ("vaapi_device", "changes the device gammity chose"),
    ("qsv_device", "changes the device gammity chose"),
    ("gpu", "changes the device gammity chose: set device"),
];

const X264_KEYS: &[ParamKey] = &[
    key("ref", Rule::Int { min: 1, max: 16 }),
    key("bframes", Rule::Int { min: 0, max: 16 }),
    key("b-adapt", Rule::Int { min: 0, max: 2 }),
    key(
        "b-pyramid",
        Rule::Enum {
            values: &["none", "strict", "normal"],
        },
    ),
    key(
        "me",
        Rule::Enum {
            values: &["dia", "hex", "umh", "esa", "tesa"],
        },
    ),
    key("merange", Rule::Int { min: 4, max: 64 }),
    key("subme", Rule::Int { min: 0, max: 11 }),
    key("trellis", Rule::Int { min: 0, max: 2 }),
    key("aq-mode", Rule::Int { min: 0, max: 3 }),
    key("aq-strength", Rule::Real { min: 0.0, max: 3.0 }),
    key("psy", Rule::Bool),
    key(
        "psy-rd",
        Rule::Pair {
            min: 0.0,
            max: 10.0,
        },
    ),
    key(
        "deblock",
        Rule::Pair {
            min: -6.0,
            max: 6.0,
        },
    ),
    key("rc-lookahead", Rule::Int { min: 0, max: 250 }),
    key("mbtree", Rule::Bool),
    key("weightp", Rule::Int { min: 0, max: 2 }),
    key("weightb", Rule::Bool),
    key("8x8dct", Rule::Bool),
    key("cabac", Rule::Bool),
    key(
        "direct",
        Rule::Enum {
            values: &["none", "spatial", "temporal", "auto"],
        },
    ),
    key("mixed-refs", Rule::Bool),
    key("fast-pskip", Rule::Bool),
    key("chroma-me", Rule::Bool),
    key("threads", Rule::Int { min: 0, max: 64 }),
    key("lookahead-threads", Rule::Int { min: 0, max: 16 }),
    key("sliced-threads", Rule::Bool),
    key("slices", Rule::Int { min: 0, max: 32 }),
    key("qcomp", Rule::Real { min: 0.0, max: 1.0 }),
    key("nr", Rule::Int { min: 0, max: 2000 }),
    key("deadzone-inter", Rule::Int { min: 0, max: 32 }),
    key("deadzone-intra", Rule::Int { min: 0, max: 32 }),
    key("chroma-qp-offset", Rule::Int { min: -12, max: 12 }),
    key("aud", Rule::Bool),
];

const KEYFRAMES: &str =
    "gammity owns the keyframe grid every rendition shares: set gop_s or open_gop";
const RATE: &str = "rate control is the typed settings rc, bitrate_kbps and crf";
const INTERLACE: &str = "interlacing is the typed setting interlace";

const X264_OWNED: &[(&str, &str)] = &[
    ("keyint", KEYFRAMES),
    ("min-keyint", KEYFRAMES),
    ("scenecut", KEYFRAMES),
    ("open-gop", KEYFRAMES),
    ("intra-refresh", KEYFRAMES),
    ("nal-hrd", RATE),
    ("bitrate", RATE),
    ("crf", RATE),
    ("qp", RATE),
    ("vbv-maxrate", RATE),
    ("vbv-bufsize", RATE),
    ("tff", INTERLACE),
    ("bff", INTERLACE),
    ("interlaced", INTERLACE),
    ("pic-struct", INTERLACE),
    ("fake-interlaced", INTERLACE),
];

const X265_KEYS: &[ParamKey] = &[
    key("ref", Rule::Int { min: 1, max: 16 }),
    key("bframes", Rule::Int { min: 0, max: 16 }),
    key("b-adapt", Rule::Int { min: 0, max: 2 }),
    key("b-pyramid", Rule::Bool),
    key("rc-lookahead", Rule::Int { min: 0, max: 250 }),
    key("lookahead-slices", Rule::Int { min: 0, max: 16 }),
    key("aq-mode", Rule::Int { min: 0, max: 4 }),
    key("aq-strength", Rule::Real { min: 0.0, max: 3.0 }),
    key("psy-rd", Rule::Real { min: 0.0, max: 5.0 }),
    key(
        "psy-rdoq",
        Rule::Real {
            min: 0.0,
            max: 50.0,
        },
    ),
    key("rd", Rule::Int { min: 1, max: 6 }),
    key("rdoq-level", Rule::Int { min: 0, max: 2 }),
    key(
        "me",
        Rule::Enum {
            values: &["dia", "hex", "umh", "star", "sea", "full"],
        },
    ),
    key("subme", Rule::Int { min: 0, max: 7 }),
    key("merange", Rule::Int { min: 0, max: 1024 }),
    key(
        "ctu",
        Rule::Enum {
            values: &["16", "32", "64"],
        },
    ),
    key(
        "min-cu-size",
        Rule::Enum {
            values: &["8", "16", "32"],
        },
    ),
    key("tu-intra-depth", Rule::Int { min: 1, max: 4 }),
    key("tu-inter-depth", Rule::Int { min: 1, max: 4 }),
    key("sao", Rule::Bool),
    key(
        "deblock",
        Rule::Pair {
            min: -6.0,
            max: 6.0,
        },
    ),
    key("weightp", Rule::Bool),
    key("weightb", Rule::Bool),
    key("frame-threads", Rule::Int { min: 0, max: 16 }),
    key("wpp", Rule::Bool),
    key("pmode", Rule::Bool),
    key("pme", Rule::Bool),
    key("early-skip", Rule::Bool),
    key("rect", Rule::Bool),
    key("amp", Rule::Bool),
    key("limit-modes", Rule::Bool),
    key("rskip", Rule::Int { min: 0, max: 2 }),
    key("strong-intra-smoothing", Rule::Bool),
    key("cutree", Rule::Bool),
    key("qcomp", Rule::Real { min: 0.5, max: 1.0 }),
    key("aud", Rule::Bool),
];

const X265_OWNED: &[(&str, &str)] = &[
    ("keyint", KEYFRAMES),
    ("min-keyint", KEYFRAMES),
    ("scenecut", KEYFRAMES),
    ("scenecut-bias", KEYFRAMES),
    ("hist-scenecut", KEYFRAMES),
    ("open-gop", KEYFRAMES),
    ("radl", KEYFRAMES),
    ("intra-refresh", KEYFRAMES),
    ("bitrate", RATE),
    ("crf", RATE),
    ("qp", RATE),
    ("vbv-maxrate", RATE),
    ("vbv-bufsize", RATE),
    ("strict-cbr", RATE),
    ("hrd", RATE),
    ("level-idc", "the level is the typed setting level"),
    ("field", INTERLACE),
    ("interlace", INTERLACE),
];

const SVTAV1_KEYS: &[ParamKey] = &[
    key("tune", Rule::Int { min: 0, max: 2 }),
    key("film-grain", Rule::Int { min: 0, max: 50 }),
    key("film-grain-denoise", Rule::Bool),
    key("enable-overlays", Rule::Bool),
    key("enable-tf", Rule::Int { min: 0, max: 2 }),
    key("enable-qm", Rule::Bool),
    key("qm-min", Rule::Int { min: 0, max: 15 }),
    key("qm-max", Rule::Int { min: 0, max: 15 }),
    key("sharpness", Rule::Int { min: -7, max: 7 }),
    key("lookahead", Rule::Int { min: -1, max: 120 }),
    key("lp", Rule::Int { min: 0, max: 64 }),
    key("tile-rows", Rule::Int { min: 0, max: 6 }),
    key("tile-columns", Rule::Int { min: 0, max: 6 }),
    key("enable-variance-boost", Rule::Bool),
    key("variance-boost-strength", Rule::Int { min: 1, max: 4 }),
    key("aq-mode", Rule::Int { min: 0, max: 2 }),
    key("fast-decode", Rule::Int { min: 0, max: 2 }),
    key("enable-cdef", Rule::Bool),
    key("enable-restoration", Rule::Bool),
    key("scm", Rule::Int { min: 0, max: 2 }),
];

const SVTAV1_OWNED: &[(&str, &str)] = &[
    ("keyint", KEYFRAMES),
    ("intra-period", KEYFRAMES),
    ("irefresh-type", KEYFRAMES),
    ("scd", KEYFRAMES),
    ("rc", RATE),
    ("tbr", RATE),
    ("mbr", RATE),
    ("crf", RATE),
    ("qp", RATE),
    ("pred-struct", RATE),
    ("level", "the level is the typed setting level"),
];

const fn key(name: &'static str, rule: Rule) -> ParamKey {
    ParamKey { name, rule }
}

/// Options of the ffmpeg program itself (fftools: global, per-file and per-stream options), as
/// `ffmpeg -h full` lists them before the codec options, plus older aliases. An
/// `encoder_options` key always takes one value, but ffmpeg reads these with its own arity and
/// meaning: a boolean such as `vstats` turns the value into an output file, others add inputs,
/// write files or move timestamps. They are refused as `encoder_options` keys, except the few in
/// [`TOOL_OPTIONS_KEPT`]. A real-ffmpeg test checks that the list covers the ffmpeg it runs with.
pub const TOOL_OPTIONS: &[&str] = &[
    "L",
    "ab",
    "abort_on",
    "absf",
    "ac",
    "accurate_seek",
    "acodec",
    "adrift_threshold",
    "af",
    "aframes",
    "an",
    "apad",
    "apply_cropping",
    "apre",
    "aq",
    "ar",
    "aspect",
    "async",
    "atag",
    "attach",
    "auto_conversion_filters",
    "autorotate",
    "autoscale",
    "b",
    "benchmark",
    "benchmark_all",
    "bitexact",
    "bits_per_raw_sample",
    "bsf",
    "bsfs",
    "buildconf",
    "c",
    "canvas_size",
    "ch_layout",
    "channel_layout",
    "chroma_intra_matrix",
    "codec",
    "codecs",
    "colors",
    "content_light",
    "copy_unknown",
    "copyinkf",
    "copypriorss",
    "copytb",
    "copyts",
    "cpucount",
    "cpuflags",
    "dbsf",
    "dc",
    "dcodec",
    "debug_ts",
    "decoders",
    "deinterlace",
    "demuxers",
    "devices",
    "dframes",
    "discard",
    "display_hflip",
    "display_rotation",
    "display_vflip",
    "disposition",
    "dispositions",
    "dn",
    "drop_changed",
    "dts_delta_threshold",
    "dts_error_threshold",
    "dump",
    "dump_attachment",
    "enc_time_base",
    "encoders",
    "f",
    "filter",
    "filter_buffered_frames",
    "filter_complex",
    "filter_complex_script",
    "filter_complex_threads",
    "filter_hw_device",
    "filter_script",
    "filter_threads",
    "filters",
    "find_stream_info",
    "fix_sub_duration",
    "fix_sub_duration_heartbeat",
    "force_fps",
    "force_key_frames",
    "formats",
    "fpre",
    "fps_mode",
    "fpsmax",
    "frame_drop_threshold",
    "frames",
    "fs",
    "guess_layout_max",
    "h",
    "help",
    "hex",
    "hide_banner",
    "hwaccel",
    "hwaccel_device",
    "hwaccel_output_format",
    "hwaccels",
    "ignore_unknown",
    "init_hw_device",
    "inter_matrix",
    "intra",
    "intra_matrix",
    "isync",
    "itsoffset",
    "itsscale",
    "lavfi",
    "layouts",
    "license",
    "loglevel",
    "map",
    "map_channel",
    "map_chapters",
    "map_metadata",
    "mastering_display",
    "max_alloc",
    "max_error_rate",
    "max_muxing_queue_size",
    "metadata",
    "muxdelay",
    "muxers",
    "muxing_queue_data_threshold",
    "muxpreload",
    "n",
    "pass",
    "passlogfile",
    "pix_fmt",
    "pix_fmts",
    "pre",
    "print_graphs",
    "print_graphs_file",
    "print_graphs_format",
    "profile",
    "program",
    "progress",
    "protocols",
    "psnr",
    "q",
    "qphist",
    "qscale",
    "qsv_device",
    "r",
    "rc_override",
    "re",
    "readrate",
    "readrate_catchup",
    "readrate_initial_burst",
    "recast_media",
    "reinit_filter",
    "report",
    "s",
    "sample_fmt",
    "sample_fmts",
    "sbsf",
    "scodec",
    "sdp_file",
    "seek_timestamp",
    "shortest",
    "shortest_buf_duration",
    "sinks",
    "sn",
    "sources",
    "spre",
    "ss",
    "sseof",
    "stag",
    "start_at_zero",
    "stats",
    "stats_enc_post",
    "stats_enc_post_fmt",
    "stats_enc_pre",
    "stats_enc_pre_fmt",
    "stats_mux_pre",
    "stats_mux_pre_fmt",
    "stats_period",
    "stdin",
    "stream_group",
    "stream_loop",
    "streamid",
    "t",
    "tag",
    "target",
    "thread_queue_size",
    "time_base",
    "timecode",
    "timelimit",
    "timestamp",
    "to",
    "top",
    "tvstd",
    "v",
    "vaapi_device",
    "vbsf",
    "vc",
    "vcodec",
    "vdt",
    "version",
    "vf",
    "vframes",
    "vn",
    "vpre",
    "vstats",
    "vstats_file",
    "vstats_version",
    "vsync",
    "vtag",
    "xerror",
    "y",
];

/// Program options that take one value and only set an encoder parameter; kept as
/// `encoder_options` keys so existing configs stay valid.
pub const TOOL_OPTIONS_KEPT: &[&str] = &["aq", "b", "profile", "q", "qscale"];

/// Container (AVFormatContext and MPEG-TS muxer) options: the container is gammity's.
pub const CONTAINER_OPTIONS: &[&str] = &[
    "analyzeduration",
    "audio_preload",
    "avioflags",
    "avoid_negative_ts",
    "chunk_duration",
    "chunk_size",
    "codec_whitelist",
    "correct_ts_overflow",
    "cryptokey",
    "dump_separator",
    "duration_probesize",
    "f_err_detect",
    "f_strict",
    "fdebug",
    "fflags",
    "flush_packets",
    "format_whitelist",
    "formatprobesize",
    "fpsprobesize",
    "indexmem",
    "max_delay",
    "max_interleave_delta",
    "max_probe_packets",
    "max_streams",
    "max_ts_probe",
    "metadata_header_padding",
    "mpegts_copyts",
    "mpegts_flags",
    "mpegts_m2ts_mode",
    "mpegts_original_network_id",
    "mpegts_pmt_start_pid",
    "mpegts_service_id",
    "mpegts_service_type",
    "mpegts_start_pid",
    "mpegts_transport_stream_id",
    "muxrate",
    "nit_period",
    "omit_video_pes_length",
    "output_ts_offset",
    "packetsize",
    "pat_period",
    "pcr_period",
    "pes_payload_size",
    "probesize",
    "protocol_blacklist",
    "protocol_whitelist",
    "rtbufsize",
    "sdt_period",
    "seek2any",
    "skip_estimate_duration_from_pts",
    "skip_initial_bytes",
    "start_time_realtime",
    "tables_version",
    "use_wallclock_as_timestamps",
];

/// Private encoder options that write or read files.
const ENCODER_FILE_OPTIONS: &[&str] = &[
    "analysis-load",
    "analysis-save",
    "csv",
    "dump_extra",
    "log-file",
    "log_file",
    "multi-pass-opt-analysis",
    "multi-pass-opt-distortion",
    "qpfile",
    "stats_enc",
    "stats_file",
    "temporal-layers-file",
    "x264opts",
    "x265-stats",
    "aom-params",
    "rav1e-params",
];

/// The parameter list an option name stands for (`x264-params`), if it is one gammity merges.
#[must_use]
pub fn param_list_named(name: &str) -> Option<ParamList> {
    [ParamList::X264, ParamList::X265, ParamList::Svtav1]
        .into_iter()
        .find(|l| l.option() == name)
}

/// Parses and checks a parameter-list value (`ref=3:me=umh`) against the list's key
/// allow-list: the items in order, or the clause that says what is wrong.
///
/// # Errors
///
/// What is wrong, as a clause that follows "the value".
pub fn check_param_list(list: ParamList, value: &str) -> Result<Vec<(String, String)>, String> {
    check_params(list, value)
}

/// Why an `encoder_options` key is refused, if it is. Parameter lists are not refused here:
/// they are checked with [`check_param_list`] and merged.
#[must_use]
pub fn encoder_option_refused(key: &str) -> Option<&'static str> {
    const TOOL: &str = "is an option of the ffmpeg program, not of the encoder: ffmpeg reads it with its own meaning (it can write files, add inputs or outputs, or change the timing)";
    if let Some((_, why)) = REFUSED.iter().find(|(n, _)| *n == key) {
        return Some(why);
    }
    if ENCODER_FILE_OPTIONS.contains(&key) {
        return Some("writes or reads files, or takes a free-form parameter list");
    }
    if CONTAINER_OPTIONS.contains(&key) {
        return Some("is a container option: the container is gammity's");
    }
    let tool = |k: &str| TOOL_OPTIONS.contains(&k) && !TOOL_OPTIONS_KEPT.contains(&k);
    if tool(key) {
        return Some(TOOL);
    }
    // `-nofoo` negates the program's boolean `foo`.
    if key
        .strip_prefix("no")
        .is_some_and(|rest| TOOL_OPTIONS.contains(&rest))
    {
        return Some(TOOL);
    }
    None
}

/// One option of a parsed list.
#[derive(Debug, Clone, PartialEq)]
pub struct Arg {
    /// Position of the option in the list.
    pub index: usize,
    /// The option name without the dash.
    pub name: &'static str,
    /// Its value, if it takes one.
    pub value: Option<String>,
    /// The entries of [`OPTIONS`] whose rule accepts the value.
    pub specs: Vec<&'static OptionSpec>,
    /// For a parameter list: its `key=value` items, in order.
    pub params: Vec<(String, String)>,
}

impl Arg {
    /// Whether the option applies to an encoder of `family`.
    #[must_use]
    pub fn applies(&self, family: Family) -> bool {
        self.specs.iter().any(|s| s.applies(family))
    }

    /// The families the option applies to (empty: every encoder of the track).
    #[must_use]
    pub fn families(&self) -> Vec<Family> {
        if self.specs.iter().any(|s| s.families.is_empty()) {
            return Vec::new();
        }
        let set: BTreeSet<Family> = self
            .specs
            .iter()
            .flat_map(|s| s.families.iter().copied())
            .collect();
        set.into_iter().collect()
    }

    /// The parameter list it carries, if it is one.
    #[must_use]
    pub fn param_list(&self) -> Option<ParamList> {
        self.specs.iter().find_map(|s| match s.value {
            Some(Rule::Params { list }) => Some(list),
            _ => None,
        })
    }
}

/// A problem of a list: the item it concerns (`None`: the whole list) and what is wrong.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Problem {
    /// Position of the item.
    pub index: Option<usize>,
    /// What is wrong, as a sentence fragment that names the item.
    pub message: String,
}

fn problem(index: Option<usize>, message: String) -> Problem {
    Problem { index, message }
}

/// Whether `s` is a plain decimal number: an optional `-`, digits, an optional fraction.
#[must_use]
pub fn is_number(s: &str) -> bool {
    let body = s.strip_prefix('-').unwrap_or(s);
    let (whole, frac) = body.split_once('.').unwrap_or((body, "0"));
    !whole.is_empty()
        && !frac.is_empty()
        && whole.bytes().all(|b| b.is_ascii_digit())
        && frac.bytes().all(|b| b.is_ascii_digit())
}

/// The entries of [`OPTIONS`] with this name and track.
fn specs_named(track: Track, name: &str) -> Vec<&'static OptionSpec> {
    OPTIONS
        .iter()
        .filter(|s| s.track == track && s.name == name)
        .collect()
}

/// Why a plain (non parameter-list) value is refused, if it is: a path, a leading `.` or `@`,
/// or a protocol prefix.
#[must_use]
pub fn unsafe_value_plain(value: &str) -> Option<&'static str> {
    unsafe_value(value, Rule::Bool)
}

/// Why a value starting like a URL scheme or naming a file is refused, if it is.
fn unsafe_value(value: &str, rule: Rule) -> Option<&'static str> {
    if value.contains('/') || value.contains('\\') {
        return Some("names a path or an address");
    }
    if value.starts_with('.') || value.starts_with('@') {
        return Some("starts with `.` or `@`, which can name a file");
    }
    if !matches!(rule, Rule::Params { .. }) {
        // `scheme:` or `proto,options:` as ffmpeg's protocols read them.
        let mut bytes = value.bytes();
        if bytes.next().is_some_and(|b| b.is_ascii_alphabetic()) {
            for b in bytes {
                if b == b':' {
                    return Some("starts like a protocol (`name:`)");
                }
                if !(b.is_ascii_alphanumeric() || matches!(b, b'+' | b'.' | b',' | b'-')) {
                    break;
                }
            }
        }
    }
    None
}

fn in_range(n: f64, min: f64, max: f64) -> bool {
    (min..=max).contains(&n)
}

/// Checks a value against a rule; `Err` is the clause that follows "the value of -x". `in_params`: inside a parameter
/// list, where `:` separates the items.
fn check(rule: Rule, value: &str, in_params: bool) -> Result<Vec<(String, String)>, String> {
    let fail = |what: String| Err(format!("must be {what}"));
    match rule {
        Rule::Int { min, max } => match value.parse::<i64>() {
            Ok(n) if is_number(value) && (min..=max).contains(&n) => Ok(Vec::new()),
            _ => fail(format!("a whole number from {min} to {max}")),
        },
        Rule::Real { min, max } => match value.parse::<f64>() {
            Ok(n) if is_number(value) && in_range(n, min, max) => Ok(Vec::new()),
            _ => fail(format!("a number from {min} to {max}")),
        },
        Rule::Bool => {
            if matches!(value, "0" | "1" | "true" | "false") {
                Ok(Vec::new())
            } else {
                fail("0, 1, true or false".to_owned())
            }
        }
        Rule::Bitrate => {
            let (digits, scale) = match value.as_bytes().last() {
                Some(b'k' | b'K') => (&value[..value.len() - 1], 1_000.0),
                Some(b'M') => (&value[..value.len() - 1], 1_000_000.0),
                _ => (value, 1.0),
            };
            match digits.parse::<f64>() {
                Ok(n)
                    if is_number(digits)
                        && !digits.starts_with('-')
                        && n * scale >= 1_000.0
                        && n * scale <= 1_000_000_000.0 =>
                {
                    Ok(Vec::new())
                }
                _ => fail("a bitrate from 1k to 1000M, such as 4000k or 8M".to_owned()),
            }
        }
        Rule::Enum { values } => {
            if values.contains(&value) {
                Ok(Vec::new())
            } else {
                fail(format!("one of {}", values.join(", ")))
            }
        }
        Rule::Pair { min, max } => {
            let parts: Vec<&str> = if in_params {
                value.split(',').collect()
            } else {
                value.split([',', ':']).collect()
            };
            let ok = parts.len() == 2
                && parts
                    .iter()
                    .all(|p| is_number(p) && p.parse::<f64>().is_ok_and(|n| in_range(n, min, max)));
            if ok {
                Ok(Vec::new())
            } else {
                let sep = if in_params { "," } else { ":" };
                fail(format!("two numbers from {min} to {max}, such as 0{sep}0"))
            }
        }
        Rule::Flags { add, remove } => {
            let bytes = value.as_bytes();
            if !matches!(bytes.first(), Some(b'+' | b'-')) {
                return fail(
                    "flags with a sign each, such as +low_delay (without a sign ffmpeg would clear gammity's flags)"
                        .to_owned(),
                );
            }
            let mut rest = value;
            while !rest.is_empty() {
                let sign = &rest[..1];
                let body = &rest[1..];
                let end = body.find(['+', '-']).unwrap_or(body.len());
                let name = &body[..end];
                let allowed = if sign == "+" { add } else { remove };
                if !allowed.contains(&name) {
                    let why = match name {
                        "pass1" | "pass2" => " (two-pass encoding writes statistics files)",
                        "cgop" => " (closed GOPs are gammity's: set open_gop)",
                        "ildct" | "ilme" => " (interlacing is the typed setting interlace)",
                        "global_header" => " (the container is gammity's)",
                        _ => "",
                    };
                    return fail(format!(
                        "flags from +{} and -{}; `{sign}{name}` is not allowed{why}",
                        add.join(" +"),
                        remove.join(" -")
                    ));
                }
                rest = &body[end..];
            }
            Ok(Vec::new())
        }
        Rule::Params { list } => check_params(list, value),
    }
}

/// Parses and checks a parameter list: `key=value` items separated by `:`.
fn check_params(list: ParamList, value: &str) -> Result<Vec<(String, String)>, String> {
    let mut out: Vec<(String, String)> = Vec::new();
    let items: Vec<&str> = value.split(':').collect();
    if items.len() > MAX_PARAMS {
        return Err(format!("has more than {MAX_PARAMS} key=value items"));
    }
    for item in items {
        let Some((k, v)) = item.split_once('=') else {
            return Err(format!(
                "has the item `{item}` without `=`: write key=value items separated by `:`"
            ));
        };
        if let Some((_, why)) = list.owned().iter().find(|(o, _)| *o == k) {
            return Err(format!("must not set `{k}`: {why}"));
        }
        let Some(spec) = list.keys().iter().find(|s| s.name == k) else {
            return Err(format!(
                "sets `{k}`, which is not in the allowed set of {} keys (see docs/transcoding.md)",
                list.option()
            ));
        };
        if out.iter().any(|(seen, _)| seen == k) {
            return Err(format!("sets `{k}` twice"));
        }
        if let Err(what) = check(spec.rule, v, true) {
            return Err(format!("sets `{k}={v}`: it {what}"));
        }
        out.push((k.to_owned(), v.to_owned()));
    }
    Ok(out)
}

/// Parses an `extra_args` list of one track type with the arity of the allow-list. Every
/// option must be listed for the track; it takes exactly its arity of values; a value must not
/// start with `-` unless it is a number the rule accepts. Families are not checked here (see
/// [`Arg::applies`]).
///
/// # Errors
///
/// Every problem found, each naming the item.
pub fn parse(track: Track, args: &[String]) -> Result<Vec<Arg>, Vec<Problem>> {
    let mut problems = Vec::new();
    let mut out: Vec<Arg> = Vec::new();
    if args.len() > MAX_ITEMS {
        problems.push(problem(
            None,
            format!(
                "at most {MAX_ITEMS} arguments are allowed (got {})",
                args.len()
            ),
        ));
    }
    let shape = |arg: &str| -> Option<String> {
        if arg.is_empty() || arg.len() > MAX_BYTES {
            return Some(format!("each argument must be 1 to {MAX_BYTES} bytes"));
        }
        if !arg.bytes().all(|b| (0x20..=0x7e).contains(&b)) {
            return Some(format!("{arg:?} must be printable ASCII"));
        }
        None
    };
    let mut i = 0;
    while i < args.len() {
        let arg = args[i].as_str();
        if let Some(why) = shape(arg) {
            problems.push(problem(Some(i), why));
            i += 1;
            continue;
        }
        let Some(name) = arg.strip_prefix('-').filter(|_| !is_number(arg)) else {
            problems.push(problem(
                Some(i),
                format!("{arg:?} is a value without an option: start with an option such as -bf"),
            ));
            i += 1;
            continue;
        };
        let specs = specs_named(track, name);
        if specs.is_empty() {
            let message = if name.contains(':') {
                format!(
                    "{arg:?} has a stream specifier: write the plain option, gammity adds the specifier for this stream"
                )
            } else if let Some((_, why)) = REFUSED.iter().find(|(n, _)| *n == name) {
                format!("{arg:?} is not allowed: {why}")
            } else if !specs_named(other(track), name).is_empty() {
                format!(
                    "{arg:?} is {} option, not {} option",
                    with_article(other(track)),
                    with_article(track)
                )
            } else {
                format!(
                    "{arg:?} is not in the allowed set of {} options (see docs/transcoding.md)",
                    track_word(track)
                )
            };
            problems.push(problem(Some(i), message));
            // The arity is unknown: skip a value that follows, so it is not reported again.
            i += 1;
            if args
                .get(i)
                .is_some_and(|next| !next.starts_with('-') || is_number(next))
            {
                i += 1;
            }
            continue;
        }
        let static_name = specs[0].name;
        if out.iter().any(|a| a.name == static_name) {
            problems.push(problem(Some(i), format!("{arg:?} is given twice")));
        }
        if specs[0].arity() == 0 {
            out.push(Arg {
                index: i,
                name: static_name,
                value: None,
                specs,
                params: Vec::new(),
            });
            i += 1;
            continue;
        }
        let Some(value) = args.get(i + 1) else {
            problems.push(problem(Some(i), format!("{arg:?} needs a value after it")));
            break;
        };
        if let Some(why) = shape(value) {
            problems.push(problem(Some(i + 1), why));
            i += 2;
            continue;
        }
        // A value may start with `-` only as a negative number of a numeric rule (or a flag
        // set); anything else is the next option, and taking it as a value would shift the list.
        if value.starts_with('-')
            && !specs
                .iter()
                .any(|s| s.value.is_some_and(|r| r.takes_dash(value)))
        {
            problems.push(problem(
                Some(i),
                format!("{arg:?} needs a value after it, not the option {value:?}"),
            ));
            i += 1;
            continue;
        }
        let mut accepted = Vec::new();
        let mut params = Vec::new();
        let mut wants = Vec::new();
        for spec in &specs {
            let rule = spec.value.expect("arity 1");
            if let Some(why) = unsafe_value(value, rule) {
                wants.clear();
                wants.push(format!(
                    "{value:?} {why}: values must not name files or addresses"
                ));
                accepted.clear();
                break;
            }
            match check(rule, value, false) {
                Ok(p) => {
                    accepted.push(*spec);
                    if !p.is_empty() {
                        params = p;
                    }
                }
                Err(what) => {
                    let fams = if spec.families.is_empty() || specs.len() == 1 {
                        String::new()
                    } else {
                        format!(
                            " ({})",
                            spec.families
                                .iter()
                                .map(|f| f.label())
                                .collect::<Vec<_>>()
                                .join(", ")
                        )
                    };
                    let want = format!("{what}{fams}");
                    if !wants.contains(&want) {
                        wants.push(want);
                    }
                }
            }
        }
        if accepted.is_empty() {
            let message = if wants.len() == 1 && wants[0].starts_with('"') {
                wants.remove(0)
            } else {
                format!("the value of {arg} {}", wants.join("; or it "))
            };
            problems.push(problem(Some(i + 1), message));
        } else {
            out.push(Arg {
                index: i,
                name: static_name,
                value: Some(value.clone()),
                specs: accepted,
                params,
            });
        }
        i += 2;
    }
    if problems.is_empty() {
        Ok(out)
    } else {
        Err(problems)
    }
}

fn other(track: Track) -> Track {
    match track {
        Track::Video => Track::Audio,
        Track::Audio => Track::Video,
    }
}

fn with_article(track: Track) -> &'static str {
    match track {
        Track::Video => "a video",
        Track::Audio => "an audio",
    }
}

fn track_word(track: Track) -> &'static str {
    match track {
        Track::Video => "video",
        Track::Audio => "audio",
    }
}

/// Merges parameter-list items into gammity's own: an item replaces gammity's item with the same
/// key, others are appended. The keys gammity owns never reach this (the allow-list refuses
/// them), so gammity's correctness settings stay.
#[must_use]
pub fn merge_params(own: &[String], extra: &[(String, String)]) -> Vec<String> {
    let mut out: Vec<String> = own.to_vec();
    for (k, v) in extra {
        let item = format!("{k}={v}");
        match out
            .iter_mut()
            .find(|o| o.split_once('=').is_some_and(|(ok, _)| ok == k))
        {
            Some(slot) => *slot = item,
            None => out.push(item),
        }
    }
    out
}

#[derive(Serialize)]
struct Export {
    max_items: usize,
    max_bytes: usize,
    max_params: usize,
    families: Vec<FamilyExport>,
    options: &'static [OptionSpec],
    refused: Vec<Refused>,
    param_lists: Vec<ParamListExport>,
    encoder_options: EncoderOptionsExport,
}

#[derive(Serialize)]
struct EncoderOptionsExport {
    tool_options: &'static [&'static str],
    tool_options_kept: &'static [&'static str],
    container_options: &'static [&'static str],
    file_options: &'static [&'static str],
}

#[derive(Serialize)]
struct FamilyExport {
    id: Family,
    label: &'static str,
    track: Track,
}

#[derive(Serialize)]
struct Refused {
    name: &'static str,
    reason: &'static str,
}

#[derive(Serialize)]
struct ParamListExport {
    id: ParamList,
    option: &'static str,
    keys: &'static [ParamKey],
    owned: Vec<Refused>,
}

/// The allow-list (and the `encoder_options` key rules) as JSON for the dashboard, which checks the arguments while typing with the
/// same table. The checked-in copy is `ui/src/lib/transcode/extra-args.json`; regenerate it with
/// `cargo run -p gammity -- schema --extra-args > ui/src/lib/transcode/extra-args.json`.
#[must_use]
pub fn table_json_pretty() -> String {
    let refused = |list: &'static [(&'static str, &'static str)]| -> Vec<Refused> {
        list.iter()
            .map(|(name, reason)| Refused { name, reason })
            .collect()
    };
    let export = Export {
        max_items: MAX_ITEMS,
        max_bytes: MAX_BYTES,
        max_params: MAX_PARAMS,
        families: Family::ALL
            .iter()
            .map(|f| FamilyExport {
                id: *f,
                label: f.label(),
                track: f.track(),
            })
            .collect(),
        options: OPTIONS,
        refused: refused(REFUSED),
        param_lists: [ParamList::X264, ParamList::X265, ParamList::Svtav1]
            .into_iter()
            .map(|l| ParamListExport {
                id: l,
                option: l.option(),
                keys: l.keys(),
                owned: refused(l.owned()),
            })
            .collect(),
        encoder_options: EncoderOptionsExport {
            tool_options: TOOL_OPTIONS,
            tool_options_kept: TOOL_OPTIONS_KEPT,
            container_options: CONTAINER_OPTIONS,
            file_options: ENCODER_FILE_OPTIONS,
        },
    };
    let mut text = serde_json::to_string_pretty(&export).expect("the table serialises");
    text.push('\n');
    text
}

#[cfg(test)]
mod tests {
    use super::*;

    fn v(list: &[&str]) -> Vec<String> {
        list.iter().map(|s| (*s).to_owned()).collect()
    }

    #[test]
    fn every_entry_has_consistent_arity_per_name() {
        for a in OPTIONS {
            for b in OPTIONS {
                if a.name == b.name && a.track == b.track {
                    assert_eq!(a.arity(), b.arity(), "{}", a.name);
                    assert_eq!(
                        matches!(a.value, Some(Rule::Params { .. })),
                        matches!(b.value, Some(Rule::Params { .. }))
                    );
                }
            }
            assert!(
                !REFUSED.iter().any(|(n, _)| *n == a.name),
                "{} is both allowed and refused",
                a.name
            );
        }
    }

    #[test]
    fn owned_keys_are_never_allowed_keys() {
        for list in [ParamList::X264, ParamList::X265, ParamList::Svtav1] {
            for (owned, _) in list.owned() {
                assert!(!list.keys().iter().any(|k| k.name == *owned), "{owned}");
            }
        }
    }

    #[test]
    fn numbers() {
        for ok in ["0", "-1", "12", "-0.5", "3.25"] {
            assert!(is_number(ok), "{ok}");
        }
        for bad in ["", "-", ".5", "1.", "1e3", "--1", "0x1", "-x"] {
            assert!(!is_number(bad), "{bad}");
        }
    }

    #[test]
    fn merge_replaces_and_appends() {
        let own = v(&["open-gop=0", "ref=2", "nal-hrd=cbr"]);
        let merged = merge_params(
            &own,
            &[("ref".into(), "4".into()), ("me".into(), "umh".into())],
        );
        assert_eq!(merged, v(&["open-gop=0", "ref=4", "nal-hrd=cbr", "me=umh"]));
    }

    #[test]
    fn negative_numbers_are_values() {
        let parsed = parse(Track::Audio, &v(&["-dialnorm", "-24"])).unwrap();
        assert_eq!(parsed[0].value.as_deref(), Some("-24"));
        let parsed = parse(Track::Video, &v(&["-deblock", "-1:-1"])).unwrap();
        assert_eq!(parsed[0].value.as_deref(), Some("-1:-1"));
    }
}
