//! Picture and audio quality monitoring (`settings.quality`, `streams[].quality`).
//!
//! The checks run in an external `ffmpeg` (see `docs/quality.md`); these types only say what
//! to check and with which thresholds. Every field of a stream's `quality` is optional and
//! falls back to `settings.quality`, which falls back to the built-in default. Changes apply
//! live: only the stream's monitor restarts, never the stream.

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use super::defaults::{is_default, is_false};

/// Built-in defaults.
pub mod defaults {
    /// Luma threshold of a black pixel, as a share of the luma range.
    pub const BLACK_THRESHOLD: f64 = 0.10;
    /// Seconds of black before `black_start`.
    pub const BLACK_MIN_DURATION_S: f64 = 2.0;
    /// Seconds of an unchanged picture before `freeze_start`.
    pub const FREEZE_MIN_DURATION_S: f64 = 5.0;
    /// Level below which audio counts as silent, dBFS.
    pub const SILENCE_THRESHOLD_DB: f64 = -60.0;
    /// Seconds of silence before `silence_start`.
    pub const SILENCE_MIN_DURATION_S: f64 = 5.0;
    /// Target loudness, LUFS (EBU R128).
    pub const LOUDNESS_TARGET_LUFS: f64 = -23.0;
    /// Allowed distance of the short-term loudness from the target, LU.
    pub const LOUDNESS_TOLERANCE_LU: f64 = 5.0;
    /// Seconds out of range before `loudness_out_of_range`.
    pub const LOUDNESS_MIN_DURATION_S: f64 = 10.0;
    /// Seconds between two keyframe checks in `video: keyframes`.
    pub const KEYFRAME_INTERVAL_S: u32 = 2;
}

/// How the picture is checked.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum VideoCheck {
    /// No picture checks.
    Off,
    /// Decode one keyframe every `keyframe_interval_s` seconds into a small grey picture and
    /// check that for black and for an unchanged picture. Cheap: one short ffmpeg run per
    /// check.
    #[default]
    Keyframes,
    /// Decode every picture and run ffmpeg's `blackdetect` and `freezedetect`. Precise, but
    /// costs about as much CPU as decoding the video (see `docs/perf.md`).
    Full,
}

/// How the audio is checked.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum AudioCheck {
    /// No audio checks.
    Off,
    /// Detect silence (ffmpeg `silencedetect`).
    Silence,
    /// Detect silence and measure the loudness (EBU R128 momentary, short-term and integrated
    /// loudness and true peak, ffmpeg `ebur128`).
    #[default]
    Loudness,
}

/// Black picture detection.
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields, default)]
pub struct BlackCheck {
    /// A pixel is black when its luma is below this share of the luma range (0 to 1). The
    /// picture is black when 98 % of its pixels are. Default: 0.1.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schemars(range(min = 0.0, max = 1.0))]
    #[schemars(extend("default" = 0.1))]
    pub threshold: Option<f64>,
    /// Seconds of black picture before it is reported. Default: 2.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schemars(range(min = 0.1, max = 3600.0))]
    #[schemars(extend("default" = 2.0))]
    pub min_duration_s: Option<f64>,
}

impl Eq for BlackCheck {}

/// Frozen picture detection.
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields, default)]
pub struct FreezeCheck {
    /// Seconds of an unchanged picture before it is reported. Default: 5.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schemars(range(min = 0.1, max = 3600.0))]
    #[schemars(extend("default" = 5.0))]
    pub min_duration_s: Option<f64>,
}

impl Eq for FreezeCheck {}

/// Silence detection.
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields, default)]
pub struct SilenceCheck {
    /// Audio below this level (dBFS) counts as silent. Default: -60.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schemars(range(min = -120.0, max = 0.0))]
    #[schemars(extend("default" = -60.0))]
    pub threshold_db: Option<f64>,
    /// Seconds of silence before it is reported. Default: 5.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schemars(range(min = 0.1, max = 3600.0))]
    #[schemars(extend("default" = 5.0))]
    pub min_duration_s: Option<f64>,
}

impl Eq for SilenceCheck {}

/// Loudness check (EBU R128, only with `audio: loudness`).
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields, default)]
pub struct LoudnessCheck {
    /// Target loudness in LUFS. Default: -23 (EBU R128).
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schemars(range(min = -70.0, max = 0.0))]
    #[schemars(extend("default" = -23.0))]
    pub target_lufs: Option<f64>,
    /// How far the short-term loudness (3 s) may be from the target, in LU. Further away for
    /// `min_duration_s` is reported as `loud` or `quiet`. Default: 5.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schemars(range(min = 0.5, max = 40.0))]
    #[schemars(extend("default" = 5.0))]
    pub tolerance_lu: Option<f64>,
    /// Seconds out of range before it is reported. Default: 10.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schemars(range(min = 1.0, max = 3600.0))]
    #[schemars(extend("default" = 10.0))]
    pub min_duration_s: Option<f64>,
}

impl Eq for LoudnessCheck {}

/// Defaults of the quality monitoring for every stream (`settings.quality`);
/// `streams[].quality` overrides any of them per stream. Applies live.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields, default)]
pub struct QualityDefaults {
    /// Monitor every stream (a stream's `quality.enabled` overrides it). Default: off.
    #[serde(skip_serializing_if = "is_false")]
    #[schemars(extend("default" = false))]
    pub enabled: bool,
    /// How the picture is checked. Default: `keyframes`.
    #[serde(skip_serializing_if = "is_default")]
    #[schemars(transform = super::defaults::default_schema::<VideoCheck>)]
    pub video: VideoCheck,
    /// How the audio is checked. Default: `loudness`.
    #[serde(skip_serializing_if = "is_default")]
    #[schemars(transform = super::defaults::default_schema::<AudioCheck>)]
    pub audio: AudioCheck,
    /// Seconds between two keyframe checks (`video: keyframes`). Default: 2.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schemars(range(min = 1, max = 60))]
    #[schemars(extend("default" = 2))]
    pub keyframe_interval_s: Option<u32>,
    /// Black picture detection.
    #[serde(skip_serializing_if = "is_default")]
    pub black: BlackCheck,
    /// Frozen picture detection.
    #[serde(skip_serializing_if = "is_default")]
    pub freeze: FreezeCheck,
    /// Silence detection.
    #[serde(skip_serializing_if = "is_default")]
    pub silence: SilenceCheck,
    /// Loudness check.
    #[serde(skip_serializing_if = "is_default")]
    pub loudness: LoudnessCheck,
}

/// Quality monitoring of one stream: overrides of `settings.quality`. Every field is optional.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields, default)]
pub struct StreamQuality {
    /// Monitor this stream. Default: `settings.quality.enabled` (off).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub enabled: Option<bool>,
    /// How the picture is checked. Default: `settings.quality.video` (`keyframes`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub video: Option<VideoCheck>,
    /// How the audio is checked. Default: `settings.quality.audio` (`loudness`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub audio: Option<AudioCheck>,
    /// Seconds between two keyframe checks (`video: keyframes`).
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schemars(range(min = 1, max = 60))]
    pub keyframe_interval_s: Option<u32>,
    /// PID of the video to check. Default: the first video of the program.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schemars(range(min = 16, max = 8190))]
    pub video_pid: Option<u16>,
    /// PIDs of the audio tracks to check. Default: every audio track (or those of
    /// `audio_languages`).
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub audio_pids: Vec<u16>,
    /// Check only the audio tracks with these ISO 639 language codes (for example `deu`).
    /// Ignored when `audio_pids` is set.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub audio_languages: Vec<String>,
    /// Black picture detection.
    #[serde(skip_serializing_if = "is_default")]
    pub black: BlackCheck,
    /// Frozen picture detection.
    #[serde(skip_serializing_if = "is_default")]
    pub freeze: FreezeCheck,
    /// Silence detection.
    #[serde(skip_serializing_if = "is_default")]
    pub silence: SilenceCheck,
    /// Loudness check.
    #[serde(skip_serializing_if = "is_default")]
    pub loudness: LoudnessCheck,
}

/// The quality settings in force for one stream, every value resolved.
#[derive(Debug, Clone, PartialEq)]
pub struct EffectiveQuality {
    /// How the picture is checked.
    pub video: VideoCheck,
    /// How the audio is checked.
    pub audio: AudioCheck,
    /// Seconds between keyframe checks.
    pub keyframe_interval_s: u32,
    /// Video PID to check (`None`: the first video).
    pub video_pid: Option<u16>,
    /// Audio PIDs to check (empty: all, or by language).
    pub audio_pids: Vec<u16>,
    /// Audio languages to check (empty: all).
    pub audio_languages: Vec<String>,
    /// Black pixel threshold (0 to 1).
    pub black_threshold: f64,
    /// Seconds of black before it is reported.
    pub black_min_duration_s: f64,
    /// Seconds of a frozen picture before it is reported.
    pub freeze_min_duration_s: f64,
    /// Silence level, dBFS.
    pub silence_threshold_db: f64,
    /// Seconds of silence before it is reported.
    pub silence_min_duration_s: f64,
    /// Target loudness, LUFS.
    pub loudness_target_lufs: f64,
    /// Allowed distance from the target, LU.
    pub loudness_tolerance_lu: f64,
    /// Seconds out of range before it is reported.
    pub loudness_min_duration_s: f64,
}

impl StreamQuality {
    /// The settings in force, or `None` when the stream is not monitored (or nothing is
    /// checked).
    #[must_use]
    pub fn resolve(&self, global: &QualityDefaults) -> Option<EffectiveQuality> {
        use defaults as d;
        if !self.enabled.unwrap_or(global.enabled) {
            return None;
        }
        let video = self.video.unwrap_or(global.video);
        let audio = self.audio.unwrap_or(global.audio);
        if video == VideoCheck::Off && audio == AudioCheck::Off {
            return None;
        }
        let pick = |s: Option<f64>, g: Option<f64>, dflt: f64| s.or(g).unwrap_or(dflt);
        Some(EffectiveQuality {
            video,
            audio,
            keyframe_interval_s: self
                .keyframe_interval_s
                .or(global.keyframe_interval_s)
                .unwrap_or(d::KEYFRAME_INTERVAL_S)
                .max(1),
            video_pid: self.video_pid,
            audio_pids: self.audio_pids.clone(),
            audio_languages: self.audio_languages.clone(),
            black_threshold: pick(
                self.black.threshold,
                global.black.threshold,
                d::BLACK_THRESHOLD,
            ),
            black_min_duration_s: pick(
                self.black.min_duration_s,
                global.black.min_duration_s,
                d::BLACK_MIN_DURATION_S,
            ),
            freeze_min_duration_s: pick(
                self.freeze.min_duration_s,
                global.freeze.min_duration_s,
                d::FREEZE_MIN_DURATION_S,
            ),
            silence_threshold_db: pick(
                self.silence.threshold_db,
                global.silence.threshold_db,
                d::SILENCE_THRESHOLD_DB,
            ),
            silence_min_duration_s: pick(
                self.silence.min_duration_s,
                global.silence.min_duration_s,
                d::SILENCE_MIN_DURATION_S,
            ),
            loudness_target_lufs: pick(
                self.loudness.target_lufs,
                global.loudness.target_lufs,
                d::LOUDNESS_TARGET_LUFS,
            ),
            loudness_tolerance_lu: pick(
                self.loudness.tolerance_lu,
                global.loudness.tolerance_lu,
                d::LOUDNESS_TOLERANCE_LU,
            ),
            loudness_min_duration_s: pick(
                self.loudness.min_duration_s,
                global.loudness.min_duration_s,
                d::LOUDNESS_MIN_DURATION_S,
            ),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stream_values_override_global_ones_field_by_field() {
        let global = QualityDefaults {
            enabled: true,
            video: VideoCheck::Full,
            black: BlackCheck {
                threshold: Some(0.2),
                min_duration_s: Some(4.0),
            },
            ..QualityDefaults::default()
        };
        let stream = StreamQuality {
            black: BlackCheck {
                threshold: None,
                min_duration_s: Some(1.0),
            },
            audio: Some(AudioCheck::Silence),
            ..StreamQuality::default()
        };
        let q = stream.resolve(&global).expect("enabled");
        assert_eq!(q.video, VideoCheck::Full);
        assert_eq!(q.audio, AudioCheck::Silence);
        assert!((q.black_threshold - 0.2).abs() < 1e-9);
        assert!((q.black_min_duration_s - 1.0).abs() < 1e-9);
        assert!((q.silence_threshold_db + 60.0).abs() < 1e-9);
        assert_eq!(q.keyframe_interval_s, 2);
    }

    #[test]
    fn disabled_by_default_and_off_when_nothing_is_checked() {
        let global = QualityDefaults::default();
        assert!(StreamQuality::default().resolve(&global).is_none());
        let on = StreamQuality {
            enabled: Some(true),
            ..StreamQuality::default()
        };
        assert!(on.resolve(&global).is_some());
        let nothing = StreamQuality {
            enabled: Some(true),
            video: Some(VideoCheck::Off),
            audio: Some(AudioCheck::Off),
            ..StreamQuality::default()
        };
        assert!(nothing.resolve(&global).is_none());
    }
}
