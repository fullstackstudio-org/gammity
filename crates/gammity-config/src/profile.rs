//! Transcode profiles applied to their users: the effective settings of a transcoder or a
//! stream's `transcode` section.
//!
//! The model (docs/transcoding-profiles.md): a user names a profile with `profile`; every
//! setting it sets itself is an override of the profile's, every setting it leaves out follows
//! the profile (so a change of the profile reaches every user that did not override that
//! setting). Scalar settings replace the profile's; the pairs `gop_s`/`gop_frames`,
//! `channels`/`layout` and `volume`/`volume_db` replace as a pair; `audio` merges field by field;
//! lists (`burn`, `audio_tracks`) replace as a whole. The ladder: own `renditions` replace the
//! profile's; otherwise the profile's renditions apply with `rendition_overrides` merged into
//! them by rendition id.
//!
//! A cluster node can change a profile for itself (`cluster.nodes[].transcoding.profiles[]`,
//! AD-N13): [`node_profile`] applies those changes to the profile with the same merge
//! ([`merge_rendition`]), and the user's own settings are merged on top of that result as
//! usual. The merge order is profile, then node, then user.

use std::{borrow::Cow, collections::BTreeMap, fmt};

use serde_json::{Map, Value};

use crate::model::{
    AudioCodec, AudioLoudness, AudioProfile, Config, Input, NodeProfileOverride, NodeTranscoding,
    Rendition, RenditionOverride, StreamTranscode, TranscodeProfile, Transcoder, Video,
    VideoEncode, VideoOverride,
};

/// Why the effective settings of a profile user cannot be made.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ProfileError {
    /// The user names a profile that does not exist.
    UnknownProfile(String),
    /// `rendition_overrides[index]` does not apply.
    Override {
        /// Position in `rendition_overrides`.
        index: usize,
        /// What is wrong, naming the rendition and the profile.
        message: String,
    },
}

impl fmt::Display for ProfileError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::UnknownProfile(p) => write!(f, "the profile {p:?} does not exist"),
            Self::Override { index, message } => {
                write!(f, "rendition_overrides[{index}]: {message}")
            }
        }
    }
}

impl std::error::Error for ProfileError {}

/// Whether `over` sets a codec other than the one `base` encodes with (AAC when unset).
fn audio_codec_changes(base: &AudioProfile, over: &AudioProfile) -> bool {
    over.codec
        .is_some_and(|c| c != base.codec.unwrap_or(AudioCodec::Aac))
}

/// An audio setup with nothing set.
#[must_use]
pub fn empty_audio() -> AudioProfile {
    AudioProfile {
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
    }
}

/// Field-wise overlay: every field `over` sets wins over `base`.
#[must_use]
pub fn merge_audio(base: Option<&AudioProfile>, over: Option<&AudioProfile>) -> AudioProfile {
    let (Some(base), Some(over)) = (base, over) else {
        return over.or(base).cloned().unwrap_or_else(empty_audio);
    };
    let pair_channels = over.channels.is_some() || over.layout.is_some();
    let pair_volume = over.volume_db.is_some() || over.volume.is_some();
    AudioProfile {
        codec: over.codec.or(base.codec),
        bitrate_kbps: over.bitrate_kbps.or(base.bitrate_kbps),
        sample_rate: over.sample_rate.or(base.sample_rate),
        // `channels` and `layout` are one setting: the overlay's wins as a pair.
        channels: if pair_channels {
            over.channels
        } else {
            base.channels
        },
        layout: if pair_channels {
            over.layout
        } else {
            base.layout
        },
        // So are `volume_db` and `volume`.
        volume_db: if pair_volume {
            over.volume_db
        } else {
            base.volume_db
        },
        volume: if pair_volume {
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
        extra_args: if !over.extra_args.is_empty() || audio_codec_changes(base, over) {
            over.extra_args.clone()
        } else {
            base.extra_args.clone()
        },
    }
}

/// The video settings that belong to one encoder: dropped when an override changes the codec.
const ENCODER_BOUND: &[&str] = &[
    "profile",
    "level",
    "preset",
    "encoder_options",
    "extra_args",
];

/// JSON merge patch (RFC 7396): `null` removes, objects merge recursively, the rest replaces.
fn merge_patch(base: &mut Map<String, Value>, patch: &Map<String, Value>) {
    for (k, v) in patch {
        match v {
            Value::Null => {
                base.remove(k);
            }
            Value::Object(p) => {
                if let Some(Value::Object(b)) = base.get_mut(k) {
                    merge_patch(b, p);
                } else {
                    let mut fresh = Map::new();
                    merge_patch(&mut fresh, p);
                    base.insert(k.clone(), Value::Object(fresh));
                }
            }
            other => {
                base.insert(k.clone(), other.clone());
            }
        }
    }
}

/// The video of a profile rendition with an override applied.
///
/// # Errors
/// A message when the result is no valid video setup.
pub fn merge_video(base: &Video, over: &VideoOverride) -> Result<Video, String> {
    let fields = match over {
        VideoOverride::Copy(_) => return Ok(Video::copy()),
        VideoOverride::Fields(fields) => fields,
    };
    let mut merged = match base {
        Video::Copy(_) => {
            if !fields.contains_key("codec") {
                return Err(
                    "the profile copies this rendition's video; an override that encodes it \
                     must set codec"
                        .to_owned(),
                );
            }
            Map::new()
        }
        Video::Encode(e) => match serde_json::to_value(e.as_ref()) {
            Ok(Value::Object(m)) => m,
            _ => Map::new(),
        },
    };
    if let Some(codec) = fields.get("codec").filter(|c| !c.is_null())
        && merged.get("codec").is_some_and(|old| old != codec)
    {
        for key in ENCODER_BOUND {
            merged.remove(*key);
        }
    }
    merge_patch(&mut merged, fields);
    serde_json::from_value::<VideoEncode>(Value::Object(merged))
        .map(|e| Video::Encode(Box::new(e)))
        .map_err(|e| format!("the video does not fit: {e}"))
}

/// One profile rendition with its override applied.
///
/// # Errors
/// A message when the video of the result is no valid setup.
pub fn merge_rendition(base: &Rendition, over: &RenditionOverride) -> Result<Rendition, String> {
    let video = match &over.video {
        None => base.video.clone(),
        Some(v) => merge_video(&base.video, v)?,
    };
    let audio = match (&base.audio, &over.audio) {
        (None, None) => None,
        (b, o) => Some(merge_audio(b.as_ref(), o.as_ref())),
    };
    Ok(Rendition {
        id: base.id.clone(),
        video,
        audio,
    })
}

/// The ladder in force, strictly: own renditions, else the profile's with the overrides.
///
/// # Errors
/// [`ProfileError::Override`] for the first override that does not apply: one without a profile,
/// next to own renditions, naming no rendition of the profile, a second one for the same
/// rendition, or one whose result is no valid video.
pub fn renditions(
    own: &[Rendition],
    profile: Option<&TranscodeProfile>,
    overrides: &[RenditionOverride],
) -> Result<Vec<Rendition>, ProfileError> {
    let fail = |index: usize, message: String| ProfileError::Override { index, message };
    if !own.is_empty() {
        if !overrides.is_empty() {
            return Err(fail(
                0,
                "rendition overrides apply to the renditions of the profile; with renditions of \
                 its own (which replace the profile's) change those instead"
                    .to_owned(),
            ));
        }
        return Ok(own.to_vec());
    }
    let Some(profile) = profile else {
        if overrides.is_empty() {
            return Ok(Vec::new());
        }
        return Err(fail(
            0,
            "rendition overrides need a profile to override".to_owned(),
        ));
    };
    let mut by_id: BTreeMap<&str, usize> = BTreeMap::new();
    for (i, o) in overrides.iter().enumerate() {
        if let Some(first) = by_id.insert(o.id.as_str(), i) {
            return Err(fail(
                i,
                format!(
                    "rendition {:?} is already overridden in rendition_overrides[{first}]",
                    o.id
                ),
            ));
        }
        if !profile.renditions.iter().any(|r| r.id == o.id) {
            let ids: Vec<&str> = profile.renditions.iter().map(|r| r.id.as_str()).collect();
            return Err(fail(
                i,
                format!(
                    "profile {:?} has no rendition {:?} (it has {})",
                    profile.id,
                    o.id,
                    if ids.is_empty() {
                        "none".to_owned()
                    } else {
                        ids.join(", ")
                    }
                ),
            ));
        }
    }
    profile
        .renditions
        .iter()
        .map(|r| match by_id.get(r.id.as_str()) {
            None => Ok(r.clone()),
            Some(&i) => merge_rendition(r, &overrides[i]).map_err(|m| {
                fail(
                    i,
                    format!(
                        "rendition {:?} of profile {:?} with this override: {m}",
                        r.id, profile.id
                    ),
                )
            }),
        })
        .collect()
}

/// The ladder in force for display and lowering: like [`renditions`], but an override that
/// does not apply is skipped (validation reports it).
#[must_use]
pub fn renditions_lenient<'a>(
    own: &'a [Rendition],
    profile: Option<&'a TranscodeProfile>,
    overrides: &[RenditionOverride],
) -> Cow<'a, [Rendition]> {
    if !own.is_empty() {
        return Cow::Borrowed(own);
    }
    let Some(profile) = profile else {
        return Cow::Borrowed(&[]);
    };
    if overrides.is_empty() {
        return Cow::Borrowed(&profile.renditions);
    }
    Cow::Owned(
        profile
            .renditions
            .iter()
            .map(|r| {
                overrides
                    .iter()
                    .find(|o| o.id == r.id)
                    .and_then(|o| merge_rendition(r, o).ok())
                    .unwrap_or_else(|| r.clone())
            })
            .collect(),
    )
}

/// Why a node's override of a rendition of `profile` cannot apply on that node, before any
/// merge: it would switch the rendition between copying and encoding its video. The streams
/// of a ladder (and their fallbacks) are made from the profile the same way on every node, so
/// a node may only change how a rendition is encoded, not whether.
#[must_use]
pub fn node_override_problem(profile: &TranscodeProfile, o: &RenditionOverride) -> Option<String> {
    let base = profile.renditions.iter().find(|r| r.id == o.id)?;
    match (&base.video, &o.video) {
        (Video::Encode(_), Some(VideoOverride::Copy(_))) => Some(format!(
            "rendition {:?} of profile {:?} is encoded; a node cannot make it copy the video \
             (the streams of the ladder are the same on every node)",
            o.id, profile.id
        )),
        (Video::Copy(_), Some(_)) => Some(format!(
            "rendition {:?} of profile {:?} copies the video; a node cannot encode it \
             (the streams of the ladder are the same on every node)",
            o.id, profile.id
        )),
        _ => None,
    }
}

/// `profile` with the changes of one node applied (AD-N13): `hw` and `on_full` replace the
/// profile's, `rendition_overrides` merge into its renditions by id ([`renditions`], so the
/// same rules and messages as a user's overrides). The id, the rendition ids and every other
/// setting stay the profile's.
///
/// # Errors
/// [`ProfileError::Override`] for the first rendition override that does not apply (also
/// one that switches between copying and encoding, [`node_override_problem`]).
pub fn node_profile(
    profile: &TranscodeProfile,
    over: &NodeProfileOverride,
) -> Result<TranscodeProfile, ProfileError> {
    for (index, o) in over.rendition_overrides.iter().enumerate() {
        if let Some(message) = node_override_problem(profile, o) {
            return Err(ProfileError::Override { index, message });
        }
    }
    let renditions = renditions(&[], Some(profile), &over.rendition_overrides)?;
    Ok(with_node(profile, over, renditions))
}

/// [`node_profile`], with every override that does not apply left out (validation reports it).
#[must_use]
pub fn node_profile_lenient(
    profile: &TranscodeProfile,
    over: &NodeProfileOverride,
) -> TranscodeProfile {
    let usable: Vec<RenditionOverride> = over
        .rendition_overrides
        .iter()
        .filter(|o| node_override_problem(profile, o).is_none())
        .cloned()
        .collect();
    let renditions = renditions_lenient(&[], Some(profile), &usable).into_owned();
    with_node(profile, over, renditions)
}

fn with_node(
    profile: &TranscodeProfile,
    over: &NodeProfileOverride,
    renditions: Vec<Rendition>,
) -> TranscodeProfile {
    let mut out = profile.clone();
    out.hw = over.hw.or(profile.hw);
    out.on_full = over.on_full.or(profile.on_full);
    out.renditions = renditions;
    out
}

/// The profiles of `config` as node `policy` runs them (lenient). `None` when the policy
/// changes no profile of `config`, so a node without overrides is unaffected.
#[must_use]
pub fn node_profiles(config: &Config, policy: &NodeTranscoding) -> Option<Vec<TranscodeProfile>> {
    let mut changed = false;
    let profiles = config
        .transcode_profiles
        .iter()
        .map(|p| match policy.profile(&p.id) {
            Some(over) => {
                let next = node_profile_lenient(p, over);
                changed |= next != *p;
                next
            }
            None => p.clone(),
        })
        .collect();
    changed.then_some(profiles)
}

/// The effective settings of `t`: the profile applied, `profile` kept as the name of where the
/// inherited settings come from and `rendition_overrides` folded into `renditions`. Built-in
/// defaults are not filled in (an unset field stays unset).
///
/// # Errors
/// [`ProfileError`] when the profile does not exist or an override does not apply.
pub fn effective(config: &Config, t: &Transcoder) -> Result<Transcoder, ProfileError> {
    let profile = match t.profile.as_deref() {
        None => None,
        Some(id) => Some(
            config
                .transcode_profile(id)
                .ok_or_else(|| ProfileError::UnknownProfile(id.to_owned()))?,
        ),
    };
    let renditions = renditions(&t.renditions, profile, &t.rendition_overrides)?;
    let Some(p) = profile else {
        let mut out = t.clone();
        out.renditions = renditions;
        out.rendition_overrides.clear();
        return Ok(out);
    };
    macro_rules! pick {
        ($field:ident) => {
            t.$field.clone().or_else(|| p.$field.clone())
        };
    }
    macro_rules! pick_list {
        ($field:ident) => {
            if t.$field.is_empty() {
                p.$field.clone()
            } else {
                t.$field.clone()
            }
        };
    }
    // `gop_s` and `gop_frames` are one setting: the user's wins as a pair.
    let (gop_s, gop_frames) = if t.gop_s.is_some() || t.gop_frames.is_some() {
        (t.gop_s, t.gop_frames)
    } else {
        (p.gop_s, p.gop_frames)
    };
    let audio = match (&p.audio, &t.audio) {
        (None, None) => None,
        (b, o) => Some(merge_audio(b.as_ref(), o.as_ref())),
    };
    Ok(Transcoder {
        id: t.id.clone(),
        enabled: t.enabled,
        source: t.source.clone(),
        profile: t.profile.clone(),
        rendition_overrides: Vec::new(),
        placement: t.placement.clone(),
        hw: pick!(hw),
        device: pick!(device),
        decode: pick!(decode),
        deinterlace: pick!(deinterlace),
        deinterlace_rate: pick!(deinterlace_rate),
        crop: pick!(crop),
        gop_s,
        gop_frames,
        open_gop: pick!(open_gop),
        fps: pick!(fps),
        logo: pick!(logo),
        burn: pick_list!(burn),
        on_full: pick!(on_full),
        audio,
        audio_tracks: pick_list!(audio_tracks),
        subtitles: pick!(subtitles),
        data: pick!(data),
        renditions,
    })
}

/// The transcoder a stream's `transcode` section stands for: the same settings under `id`
/// (the lowering of inline transcoding builds the same, see `inline`).
#[must_use]
pub fn transcoder_of(id: &str, source: &str, enabled: bool, t: &StreamTranscode) -> Transcoder {
    Transcoder {
        id: id.to_owned(),
        enabled: enabled && t.enabled,
        source: source.to_owned(),
        profile: t.profile.clone(),
        rendition_overrides: t.rendition_overrides.clone(),
        placement: t.placement.clone(),
        hw: t.hw,
        device: t.device.clone(),
        decode: t.decode,
        deinterlace: t.deinterlace,
        deinterlace_rate: t.deinterlace_rate,
        crop: t.crop,
        gop_s: t.gop_s,
        gop_frames: t.gop_frames,
        open_gop: t.open_gop,
        fps: t.fps,
        logo: t.logo.clone(),
        burn: t.burn.clone(),
        on_full: t.on_full,
        audio: t.audio.clone(),
        audio_tracks: t.audio_tracks.clone(),
        subtitles: t.subtitles,
        data: t.data,
        renditions: t.renditions.clone(),
    }
}

/// Keys of a transcoder that are not transcode settings (they never come from a profile).
const NOT_SETTINGS: &[&str] = &[
    "id",
    "enabled",
    "source",
    "profile",
    "placement",
    "rendition_overrides",
    "record",
    "fallback",
];

/// The settings `t` sets itself while it uses a profile, as paths: top-level keys (`hw`,
/// `audio.bitrate_kbps`) and fields of rendition overrides (`renditions[hd].video.bitrate_kbps`).
/// Empty without a profile. These are the overrides: every other setting follows the profile.
#[must_use]
pub fn overrides(t: &Transcoder) -> Vec<String> {
    if t.profile.is_none() {
        return Vec::new();
    }
    let mut out = Vec::new();
    if let Ok(Value::Object(m)) = serde_json::to_value(t) {
        for (k, v) in &m {
            if NOT_SETTINGS.contains(&k.as_str()) {
                continue;
            }
            match (k.as_str(), v) {
                ("audio", Value::Object(a)) => {
                    out.extend(a.keys().map(|f| format!("audio.{f}")));
                }
                _ => out.push(k.clone()),
            }
        }
    }
    for o in &t.rendition_overrides {
        match &o.video {
            Some(VideoOverride::Copy(_)) => out.push(format!("renditions[{}].video", o.id)),
            Some(VideoOverride::Fields(f)) => {
                out.extend(f.keys().map(|k| format!("renditions[{}].video.{k}", o.id)));
            }
            None => {}
        }
        if let Some(Ok(Value::Object(a))) = o.audio.as_ref().map(serde_json::to_value) {
            out.extend(a.keys().map(|k| format!("renditions[{}].audio.{k}", o.id)));
        }
    }
    out
}

/// What uses a profile.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub struct ProfileUser {
    /// `stream` (its `transcode`), `transcoder` or `capture` (a capture input of a stream).
    pub kind: &'static str,
    /// The stream or transcoder id.
    pub id: String,
    /// The input id of a capture input.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub input: Option<String>,
}

impl fmt::Display for ProfileUser {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match (self.kind, &self.input) {
            ("transcoder", _) => write!(f, "transcoder {}", self.id),
            (_, Some(input)) => write!(f, "stream {} (input {input})", self.id),
            _ => write!(f, "stream {}", self.id),
        }
    }
}

/// Every stream, transcoder and capture input that names the profile `id`.
#[must_use]
pub fn users(config: &Config, id: &str) -> Vec<ProfileUser> {
    let mut out = Vec::new();
    for s in &config.streams {
        if s.transcode
            .as_ref()
            .is_some_and(|t| t.profile.as_deref() == Some(id))
        {
            out.push(ProfileUser {
                kind: "stream",
                id: s.id.clone(),
                input: None,
            });
        }
        for input in &s.inputs {
            if let Input::Capture(c) = input
                && c.profile.as_deref() == Some(id)
            {
                out.push(ProfileUser {
                    kind: "capture",
                    id: s.id.clone(),
                    input: Some(c.id.clone()),
                });
            }
        }
    }
    for t in &config.transcoders {
        if t.profile.as_deref() == Some(id) {
            out.push(ProfileUser {
                kind: "transcoder",
                id: t.id.clone(),
                input: None,
            });
        }
    }
    out
}

#[cfg(test)]
mod tests;
