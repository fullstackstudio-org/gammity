//! Resolving a transcoder: its own fields, then its profile, then the built-in defaults
//! (AD-59 "settings reuse"). The command builder (task 13.2) works on the result only.

use std::collections::BTreeMap;

use gammity_config::model::{
    AudioLoudness, AudioProfile, AudioTrack, Burn, Config, Crop, DecodeMode, Deinterlace,
    DeinterlaceRate, Fps, HwKind, Logo, OnFull, PassThrough, Rendition, Transcoder,
};

/// Default keyframe interval in seconds (AD-36).
pub const DEFAULT_GOP_S: f64 = 2.0;

/// Which GPU a transcoder asks for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DeviceSelector {
    /// Let the GPU manager pick the device with the most free sessions.
    Auto,
    /// An NVIDIA GPU by index.
    Index(u32),
    /// A DRM render node such as `/dev/dri/renderD128`.
    RenderNode(String),
}

impl DeviceSelector {
    /// Parses the `device` field (`auto`, an index or a render node); `None` for anything else.
    #[must_use]
    pub fn parse(device: &str) -> Option<Self> {
        if device == "auto" {
            return Some(Self::Auto);
        }
        if let Ok(index) = device.parse::<u32>() {
            return Some(Self::Index(index));
        }
        device
            .starts_with("/dev/dri/renderD")
            .then(|| Self::RenderNode(device.to_owned()))
    }
}

/// The keyframe interval.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Gop {
    /// Seconds on the source timeline.
    Seconds(f64),
    /// Frames.
    Frames(u32),
}

/// A transcoder with the profile applied and every default filled in.
#[derive(Debug, Clone, PartialEq)]
pub struct ResolvedTranscoder {
    /// Transcoder id.
    pub id: String,
    /// Id of the source stream.
    pub source: String,
    /// Hardware pipeline.
    pub hw: HwKind,
    /// Requested GPU.
    pub device: DeviceSelector,
    /// Where the source is decoded.
    pub decode: DecodeMode,
    /// Deinterlacing.
    pub deinterlace: Deinterlace,
    /// Output rate of the deinterlacer.
    pub deinterlace_rate: DeinterlaceRate,
    /// Crop after decoding.
    pub crop: Option<Crop>,
    /// Keyframe interval.
    pub gop: Gop,
    /// Open GOPs (software encoders only).
    pub open_gop: bool,
    /// Frame rate for renditions without their own.
    pub fps: Option<Fps>,
    /// Logo for renditions without their own.
    pub logo: Option<Logo>,
    /// Burn-ins for renditions without their own.
    pub burn: Vec<Burn>,
    /// What to do with renditions that do not fit on the GPUs.
    pub on_full: OnFull,
    /// Default audio encoding (fields still unset take the codec defaults of the builder).
    pub audio: AudioProfile,
    /// Explicit audio track mapping; empty maps every source track with `audio`.
    pub audio_tracks: Vec<AudioTrack>,
    /// Teletext and DVB subtitle tracks.
    pub subtitles: PassThrough,
    /// Data tracks such as SCTE-35.
    pub data: PassThrough,
    /// The ladder.
    pub renditions: Vec<Rendition>,
}

/// Why a transcoder cannot be resolved.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum ResolveError {
    /// The transcoder names a profile that does not exist.
    #[error("transcoder {transcoder:?} names the unknown profile {profile:?}")]
    UnknownProfile {
        /// The transcoder.
        transcoder: String,
        /// The profile id it named.
        profile: String,
    },
    /// The `device` field is not `auto`, an index or a render node.
    #[error("transcoder {transcoder:?} has the invalid device {device:?}")]
    InvalidDevice {
        /// The transcoder.
        transcoder: String,
        /// The device value.
        device: String,
    },
}

/// Whether `over` sets a codec other than the one `base` encodes with (AAC when unset).
fn codec_changes(base: &AudioProfile, over: &AudioProfile) -> bool {
    over.codec
        .is_some_and(|c| c != base.codec.unwrap_or(gammity_config::model::AudioCodec::Aac))
}

/// Field-wise overlay: every field `over` sets wins over `base`.
pub(crate) fn merge_audio(
    base: Option<&AudioProfile>,
    over: Option<&AudioProfile>,
) -> AudioProfile {
    let (Some(base), Some(over)) = (base, over) else {
        return over.or(base).cloned().unwrap_or(AudioProfile {
            codec: None,
            bitrate_kbps: None,
            sample_rate: None,
            channels: None,
            layout: None,
            volume_db: None,
            volume: None,
            loudness: None,
            split_channels: None,
            encoder_options: BTreeMap::new(),
            extra_args: Vec::new(),
        });
    };
    AudioProfile {
        codec: over.codec.or(base.codec),
        bitrate_kbps: over.bitrate_kbps.or(base.bitrate_kbps),
        // `channels` and `layout` are one setting: the overlay's wins as a pair.
        sample_rate: over.sample_rate.or(base.sample_rate),
        channels: if over.channels.is_some() || over.layout.is_some() {
            over.channels
        } else {
            base.channels
        },
        layout: if over.channels.is_some() || over.layout.is_some() {
            over.layout
        } else {
            base.layout
        },
        // So are `volume_db` and `volume`.
        volume_db: if over.volume_db.is_some() || over.volume.is_some() {
            over.volume_db
        } else {
            base.volume_db
        },
        volume: if over.volume_db.is_some() || over.volume.is_some() {
            over.volume
        } else {
            base.volume
        },
        loudness: match (&base.loudness, &over.loudness) {
            (Some(b), Some(o)) => Some(AudioLoudness {
                target_lufs: o.target_lufs.or(b.target_lufs),
                true_peak_db: o.true_peak_db.or(b.true_peak_db),
                range_lu: o.range_lu.or(b.range_lu),
            }),
            (b, o) => o.clone().or_else(|| b.clone()),
        },
        split_channels: over.split_channels.or(base.split_channels),
        // Options merge key by key; the overlay wins on a clash.
        encoder_options: base
            .encoder_options
            .iter()
            .chain(&over.encoder_options)
            .map(|(k, v)| (k.clone(), v.clone()))
            .collect(),
        // A list cannot merge item by item (an option and its value belong together): the
        // overlay's list replaces the base's when it has one. An overlay that changes the codec
        // drops the inherited list: its options belong to the other encoder.
        extra_args: if !over.extra_args.is_empty() || codec_changes(base, over) {
            over.extra_args.clone()
        } else {
            base.extra_args.clone()
        },
    }
}

/// Resolves `transcoder` against `config`.
///
/// # Errors
/// [`ResolveError`] when the profile does not exist or `device` is malformed; a validated
/// config never fails.
pub fn resolve(
    config: &Config,
    transcoder: &Transcoder,
) -> Result<ResolvedTranscoder, ResolveError> {
    let profile = match transcoder.profile.as_deref() {
        None => None,
        Some(id) => {
            Some(
                config
                    .transcode_profile(id)
                    .ok_or_else(|| ResolveError::UnknownProfile {
                        transcoder: transcoder.id.clone(),
                        profile: id.to_owned(),
                    })?,
            )
        }
    };
    let t = transcoder;
    // Take the transcoder's value, else the profile's.
    macro_rules! pick {
        ($field:ident) => {
            t.$field.or_else(|| profile.and_then(|p| p.$field))
        };
    }
    macro_rules! pick_clone {
        ($field:ident) => {
            t.$field
                .clone()
                .or_else(|| profile.and_then(|p| p.$field.clone()))
        };
    }
    macro_rules! pick_list {
        ($field:ident) => {
            if t.$field.is_empty() {
                profile.map(|p| p.$field.clone()).unwrap_or_default()
            } else {
                t.$field.clone()
            }
        };
    }
    let device_text = pick_clone!(device);
    let device = match device_text.as_deref() {
        None => DeviceSelector::Auto,
        Some(text) => DeviceSelector::parse(text).ok_or_else(|| ResolveError::InvalidDevice {
            transcoder: t.id.clone(),
            device: text.to_owned(),
        })?,
    };
    // `gop_s` and `gop_frames` are one setting: the transcoder's wins as a pair.
    let gop_source = if t.gop_s.is_some() || t.gop_frames.is_some() {
        (t.gop_s, t.gop_frames)
    } else {
        profile.map_or((None, None), |p| (p.gop_s, p.gop_frames))
    };
    let gop = match gop_source {
        (Some(s), _) => Gop::Seconds(s),
        (None, Some(n)) => Gop::Frames(n),
        (None, None) => Gop::Seconds(DEFAULT_GOP_S),
    };
    Ok(ResolvedTranscoder {
        id: t.id.clone(),
        source: t.source.clone(),
        hw: pick!(hw).unwrap_or(HwKind::Auto),
        device,
        decode: pick!(decode).unwrap_or(DecodeMode::Auto),
        deinterlace: pick!(deinterlace).unwrap_or(Deinterlace::Auto),
        deinterlace_rate: pick!(deinterlace_rate).unwrap_or(DeinterlaceRate::Frame),
        crop: pick!(crop),
        gop,
        open_gop: pick!(open_gop).unwrap_or(false),
        fps: pick!(fps),
        logo: pick_clone!(logo),
        burn: pick_list!(burn),
        on_full: pick!(on_full).unwrap_or(OnFull::Cpu),
        audio: merge_audio(profile.and_then(|p| p.audio.as_ref()), t.audio.as_ref()),
        audio_tracks: pick_list!(audio_tracks),
        subtitles: pick!(subtitles).unwrap_or(PassThrough::Copy),
        data: pick!(data).unwrap_or(PassThrough::Copy),
        renditions: pick_list!(renditions),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use gammity_config::{model::Config, parse_value};
    use serde_json::json;

    fn config(extra: &serde_json::Value) -> Config {
        let mut base = json!({
            "version": 1,
            "streams": [{
                "id": "ch1",
                "inputs": [{ "id": "i", "type": "udp", "address": "239.1.1.1", "port": 5000 }],
                "outputs": [{ "id": "o", "type": "http_ts" }]
            }]
        });
        base.as_object_mut()
            .unwrap()
            .extend(extra.as_object().unwrap().clone());
        parse_value(&base).unwrap()
    }

    #[test]
    fn defaults_apply_without_a_profile() {
        let c = config(&json!({ "transcoders": [{
            "id": "t", "source": "ch1",
            "renditions": [{ "id": "r", "video": "copy" }]
        }]}));
        let r = resolve(&c, &c.transcoders[0]).unwrap();
        assert_eq!(r.hw, HwKind::Auto);
        assert_eq!(r.device, DeviceSelector::Auto);
        assert_eq!(r.gop, Gop::Seconds(2.0));
        assert!(!r.open_gop);
        assert_eq!(r.on_full, OnFull::Cpu);
        assert_eq!(r.subtitles, PassThrough::Copy);
        assert_eq!(r.renditions.len(), 1);
    }

    #[test]
    fn transcoder_overrides_profile_field_by_field() {
        let c = config(&json!({
            "transcode_profiles": [{
                "id": "p", "hw": "vaapi", "device": "/dev/dri/renderD128", "gop_s": 4.0,
                "audio": { "codec": "aac", "bitrate_kbps": 96, "layout": "stereo" },
                "renditions": [{ "id": "hd", "video": { "codec": "h264", "bitrate_kbps": 4000 } }]
            }],
            "transcoders": [{
                "id": "t", "source": "ch1", "profile": "p",
                "hw": "none", "gop_frames": 50,
                "audio": { "bitrate_kbps": 64, "channels": 1 }
            }]
        }));
        let r = resolve(&c, &c.transcoders[0]).unwrap();
        assert_eq!(r.hw, HwKind::None);
        assert_eq!(
            r.device,
            DeviceSelector::RenderNode("/dev/dri/renderD128".into())
        );
        // The pair gop_s/gop_frames of the transcoder replaces the profile's pair.
        assert_eq!(r.gop, Gop::Frames(50));
        assert_eq!(r.audio.codec, Some(gammity_config::model::AudioCodec::Aac));
        assert_eq!(r.audio.bitrate_kbps, Some(64));
        // channels replaced layout as a pair.
        assert_eq!(r.audio.channels, Some(1));
        assert_eq!(r.audio.layout, None);
        // The ladder comes from the profile because the transcoder has none.
        assert_eq!(r.renditions.len(), 1);
        assert_eq!(r.renditions[0].id, "hd");
    }

    #[test]
    fn own_renditions_replace_the_profile_ladder() {
        let c = config(&json!({
            "transcode_profiles": [{
                "id": "p",
                "renditions": [{ "id": "hd", "video": "copy" }, { "id": "sd", "video": "copy" }]
            }],
            "transcoders": [{
                "id": "t", "source": "ch1", "profile": "p",
                "renditions": [{ "id": "only", "video": "copy" }]
            }]
        }));
        let r = resolve(&c, &c.transcoders[0]).unwrap();
        assert_eq!(r.renditions.len(), 1);
        assert_eq!(r.renditions[0].id, "only");
    }

    #[test]
    fn unknown_profile_and_device_are_errors() {
        let c = config(&json!({ "transcoders": [{
            "id": "t", "source": "ch1", "profile": "nope",
            "renditions": [{ "id": "r", "video": "copy" }]
        }]}));
        assert!(matches!(
            resolve(&c, &c.transcoders[0]),
            Err(ResolveError::UnknownProfile { .. })
        ));
        let c = config(&json!({ "transcoders": [{
            "id": "t", "source": "ch1", "device": "gpu-zero",
            "renditions": [{ "id": "r", "video": "copy" }]
        }]}));
        assert!(matches!(
            resolve(&c, &c.transcoders[0]),
            Err(ResolveError::InvalidDevice { .. })
        ));
    }

    #[test]
    fn device_selector_parsing() {
        assert_eq!(DeviceSelector::parse("auto"), Some(DeviceSelector::Auto));
        assert_eq!(DeviceSelector::parse("1"), Some(DeviceSelector::Index(1)));
        assert_eq!(
            DeviceSelector::parse("/dev/dri/renderD129"),
            Some(DeviceSelector::RenderNode("/dev/dri/renderD129".into()))
        );
        assert_eq!(DeviceSelector::parse("/etc/passwd"), None);
    }
}
