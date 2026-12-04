//! Validation of `transcoders[]`, `transcode_profiles[]`, `settings.transcoding` and the
//! `transcode` input (AD-33, AD-34, AD-59, AD-63).

use std::collections::{BTreeMap, HashMap, HashSet};

use super::{ID_RULE, Validator, is_lang, valid_id};
use crate::extra_args::{self, Family, Track};
use crate::model::{
    AudioCodec, AudioProfile, AudioTrack, Burn, BurnKind, Config, Crop, Fps, HwKind, Input, Logo,
    MAX_PID, PidSelector, PixFmt, RateControl, Rendition, RenditionOverride, Resize, SelectKind,
    StreamTranscode, TranscodeInput, TranscodeProfile, Transcoder, Video, VideoCodec, VideoEncode,
};

/// Longest value of an `encoder_options` entry.
const ENCODER_OPTION_VALUE_MAX: usize = 64;

const H264_PROFILES: &[&str] = &["baseline", "main", "high", "high10"];
const HEVC_PROFILES: &[&str] = &["main", "main10"];
const MPEG2_PROFILES: &[&str] = &["simple", "main"];
const AV1_PROFILES: &[&str] = &["main"];

const H264_LEVELS: &[&str] = &[
    "1", "1b", "1.1", "1.2", "1.3", "2", "2.1", "2.2", "3", "3.1", "3.2", "4", "4.1", "4.2", "5",
    "5.1", "5.2", "6", "6.1", "6.2",
];
const HEVC_LEVELS: &[&str] = &[
    "1", "2", "2.1", "3", "3.1", "4", "4.1", "5", "5.1", "5.2", "6", "6.1", "6.2",
];
const MPEG2_LEVELS: &[&str] = &["low", "main", "high1440", "high"];
const AV1_LEVELS: &[&str] = &[
    "2.0", "2.1", "3.0", "3.1", "4.0", "4.1", "5.0", "5.1", "5.2", "5.3", "6.0", "6.1", "6.2",
    "6.3",
];

const PRESET_NAMES: &[&str] = &[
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
    "p1",
    "p2",
    "p3",
    "p4",
    "p5",
    "p6",
    "p7",
];

const SAMPLE_RATES: &[u32] = &[
    8000, 11_025, 16_000, 22_050, 24_000, 32_000, 44_100, 48_000, 96_000,
];

/// Every field both `transcoders[]` and `transcode_profiles[]` carry, borrowed.
struct Params<'a> {
    device: Option<&'a str>,
    crop: Option<&'a Crop>,
    gop_s: Option<f64>,
    gop_frames: Option<u32>,
    fps: Option<Fps>,
    logo: Option<&'a Logo>,
    burn: &'a [Burn],
    audio: Option<&'a AudioProfile>,
    audio_tracks: &'a [AudioTrack],
    renditions: &'a [Rendition],
}

impl<'a> From<&'a Transcoder> for Params<'a> {
    fn from(t: &'a Transcoder) -> Self {
        Self {
            device: t.device.as_deref(),
            crop: t.crop.as_ref(),
            gop_s: t.gop_s,
            gop_frames: t.gop_frames,
            fps: t.fps,
            logo: t.logo.as_ref(),
            burn: &t.burn,
            audio: t.audio.as_ref(),
            audio_tracks: &t.audio_tracks,
            renditions: &t.renditions,
        }
    }
}

impl<'a> From<&'a StreamTranscode> for Params<'a> {
    fn from(t: &'a StreamTranscode) -> Self {
        Self {
            device: t.device.as_deref(),
            crop: t.crop.as_ref(),
            gop_s: t.gop_s,
            gop_frames: t.gop_frames,
            fps: t.fps,
            logo: t.logo.as_ref(),
            burn: &t.burn,
            audio: t.audio.as_ref(),
            audio_tracks: &t.audio_tracks,
            renditions: &t.renditions,
        }
    }
}

impl<'a> From<&'a TranscodeProfile> for Params<'a> {
    fn from(t: &'a TranscodeProfile) -> Self {
        Self {
            device: t.device.as_deref(),
            crop: t.crop.as_ref(),
            gop_s: t.gop_s,
            gop_frames: t.gop_frames,
            fps: t.fps,
            logo: t.logo.as_ref(),
            burn: &t.burn,
            audio: t.audio.as_ref(),
            audio_tracks: &t.audio_tracks,
            renditions: &t.renditions,
        }
    }
}

/// Whether `device` is `auto`, a GPU index or a DRM render node.
fn valid_device(device: &str) -> bool {
    device == "auto"
        || (!device.is_empty() && device.len() <= 3 && device.bytes().all(|b| b.is_ascii_digit()))
        || device
            .strip_prefix("/dev/dri/renderD")
            .is_some_and(|n| !n.is_empty() && n.len() <= 3 && n.bytes().all(|b| b.is_ascii_digit()))
}

/// `#rrggbb`.
fn valid_color(color: &str) -> bool {
    color.len() == 7 && color.starts_with('#') && color[1..].bytes().all(|b| b.is_ascii_hexdigit())
}

/// `N:D` with both parts 1 to 65535.
fn valid_ratio(ratio: &str) -> bool {
    ratio.split_once(':').is_some_and(|(n, d)| {
        [n, d].iter().all(|p| {
            !p.is_empty()
                && p.len() <= 5
                && p.bytes().all(|b| b.is_ascii_digit())
                && p.parse::<u32>().is_ok_and(|v| (1..=65_535).contains(&v))
        })
    })
}

/// What is wrong with a file below `<data_dir>/overlays/` or `<data_dir>/fonts/`: only a plain
/// relative path inside that directory is accepted.
fn data_file_problem(file: &str, extensions: &[&str]) -> Option<String> {
    if file.is_empty() || file.len() > 255 {
        return Some("must be 1 to 255 characters".into());
    }
    if file.starts_with('/') || file.contains('\\') || file.starts_with('~') {
        return Some(
            "must be a relative path inside the data directory (data_dir), not an absolute one"
                .into(),
        );
    }
    if file.chars().any(char::is_control) {
        return Some("must not contain control characters".into());
    }
    if file
        .split('/')
        .any(|part| part.is_empty() || part == "." || part == "..")
    {
        return Some("must not contain empty, `.` or `..` path parts".into());
    }
    let lower = file.to_ascii_lowercase();
    if !extensions.iter().any(|e| lower.ends_with(e)) {
        return Some(format!("must end in {}", extensions.join(", ")));
    }
    None
}

/// What is wrong with a strftime-style clock format.
fn time_format_problem(format: &str) -> Option<String> {
    if format.is_empty() || format.len() > 64 {
        return Some("must be 1 to 64 characters".into());
    }
    if format.chars().any(char::is_control) {
        return Some("must not contain control characters".into());
    }
    let mut chars = format.chars();
    while let Some(c) = chars.next() {
        if c == '%' {
            match chars.next() {
                Some(
                    'H' | 'M' | 'S' | 'Y' | 'm' | 'd' | 'y' | 'e' | 'j' | 'a' | 'A' | 'b' | 'B'
                    | 'p' | 'I' | 'Z' | 'z' | '%',
                ) => {}
                Some(other) => return Some(format!("unsupported directive %{other}")),
                None => return Some("ends in a lone %".into()),
            }
        }
    }
    None
}

/// What is wrong with a time zone name: `utc`, `local` or an IANA name.
fn timezone_problem(zone: &str) -> Option<String> {
    if matches!(zone, "utc" | "local") {
        return None;
    }
    let ok = !zone.is_empty()
        && zone.len() <= 64
        && zone
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'/' | b'+' | b'-'))
        && !zone.starts_with('/')
        && !zone.contains("..");
    (!ok).then(|| "must be `utc`, `local` or an IANA name such as Europe/Amsterdam".to_owned())
}

/// Whether every rendition of the transcoder passes the video and all the audio through.
fn copies_everything(c: &Config, t: &Transcoder) -> bool {
    let renditions = effective_renditions(c, t);
    if renditions.is_empty() {
        return false;
    }
    let profile = t.profile.as_deref().and_then(|p| c.transcode_profile(p));
    let default_audio = t
        .audio
        .as_ref()
        .and_then(|a| a.codec)
        .or_else(|| profile.and_then(|p| p.audio.as_ref()).and_then(|a| a.codec))
        .unwrap_or(AudioCodec::Aac);
    let tracks = if t.audio_tracks.is_empty() {
        profile.map_or(&[][..], |p| p.audio_tracks.as_slice())
    } else {
        t.audio_tracks.as_slice()
    };
    // The builder's order: the rendition's audio over the track's over the default.
    renditions.iter().all(|r| {
        let rendition_codec = r.audio.as_ref().and_then(|a| a.codec);
        let copied = |track_codec: Option<AudioCodec>| {
            rendition_codec.or(track_codec).unwrap_or(default_audio) == AudioCodec::Copy
        };
        matches!(r.video, Video::Copy(_))
            && if tracks.is_empty() {
                copied(None)
            } else {
                tracks
                    .iter()
                    .all(|track| copied(track.audio.as_ref().and_then(|a| a.codec)))
            }
    })
}

/// The effective renditions of a transcoder: its own, else those of its profile with its
/// overrides.
fn effective_renditions<'a>(c: &'a Config, t: &'a Transcoder) -> std::borrow::Cow<'a, [Rendition]> {
    crate::profile::renditions_lenient(
        &t.renditions,
        t.profile.as_deref().and_then(|p| c.transcode_profile(p)),
        &t.rendition_overrides,
    )
}

impl Validator {
    /// Records which transcoders and renditions exist, for the `transcode` inputs of the
    /// streams (which are validated before `transcoding` runs).
    pub(super) fn transcoder_index(&mut self, c: &Config) {
        self.transcoders = c
            .transcoders
            .iter()
            .map(|t| {
                (
                    t.id.clone(),
                    effective_renditions(c, t)
                        .iter()
                        .map(|r| r.id.clone())
                        .collect(),
                    t.enabled,
                )
            })
            .collect();
    }

    pub(super) fn transcode_input(&mut self, base: &str, i: &TranscodeInput) {
        let Some((_, renditions, enabled)) =
            self.transcoders.iter().find(|(id, ..)| *id == i.transcoder)
        else {
            let ids: Vec<&str> = self.transcoders.iter().map(|t| t.0.as_str()).collect();
            let message =
                super::unknown_reference(&i.transcoder, "a transcoder", "Transcoders", &ids);
            self.error(&format!("{base}.transcoder"), message);
            return;
        };
        let enabled = *enabled;
        if !renditions.contains(&i.rendition) {
            let ids: Vec<&str> = renditions.iter().map(String::as_str).collect();
            let message = super::unknown_reference(
                &i.rendition,
                &format!("a rendition of transcoder {:?}", i.transcoder),
                "that transcoder",
                &ids,
            );
            self.error(&format!("{base}.rendition"), message);
        }
        if !enabled {
            self.warn(
                &format!("{base}.transcoder"),
                format!(
                    "transcoder {:?} is disabled: this input never gets data",
                    i.transcoder
                ),
            );
        }
    }

    pub(super) fn transcoding(&mut self, c: &Config) {
        self.transcoding_settings(c);
        let mut profiles: HashMap<&str, usize> = HashMap::new();
        for (i, p) in c.transcode_profiles.iter().enumerate() {
            let base = format!("transcode_profiles[{i}]");
            if !valid_id(&p.id) {
                self.error(&format!("{base}.id"), ID_RULE);
            } else if let Some(first) = profiles.insert(&p.id, i) {
                self.error(
                    &format!("{base}.id"),
                    format!(
                        "profile id {:?} also appears in transcode_profiles[{first}]",
                        p.id
                    ),
                );
            }
            if p.description.as_deref().is_some_and(|d| d.len() > 500) {
                self.error(
                    &format!("{base}.description"),
                    "must be at most 500 characters",
                );
            }
            self.params(&base, &Params::from(p));
        }
        let mut seen: HashMap<&str, usize> = HashMap::new();
        for (i, t) in c.transcoders.iter().enumerate() {
            let base = format!("transcoders[{i}]");
            if !valid_id(&t.id) && !self.internal_ids.contains(&t.id) {
                self.error(&format!("{base}.id"), ID_RULE);
            } else if let Some(first) = seen.insert(&t.id, i) {
                self.error(
                    &format!("{base}.id"),
                    format!(
                        "transcoder id {:?} also appears in transcoders[{first}]",
                        t.id
                    ),
                );
            }
            if c.stream(&t.source).is_none() {
                let message = self.unknown_stream(&t.source);
                self.error(&format!("{base}.source"), message);
            }
            if let Some(profile) = &t.profile
                && c.transcode_profile(profile).is_none()
            {
                let ids: Vec<&str> = c.transcode_profiles.iter().map(|p| p.id.as_str()).collect();
                let message = super::unknown_reference(
                    profile,
                    "a transcode profile",
                    "Transcode profiles",
                    &ids,
                );
                self.error(&format!("{base}.profile"), message);
            }
            self.params(&base, &Params::from(t));
            self.rendition_overrides(
                c,
                &base,
                t.profile.as_deref(),
                &t.renditions,
                &t.rendition_overrides,
            );
            let effective = effective_renditions(c, t);
            if t.enabled && effective.is_empty() {
                self.error(
                    &format!("{base}.renditions"),
                    "at least one rendition is required (set it here or in the profile)",
                );
            }
            self.effective_checks(c, &base, t);
        }
        self.transcoder_cycles(c);
        self.rendition_backups(c);
        self.node_transcoding(c);
    }

    /// The transcoding policies of the cluster nodes (`cluster.nodes[].transcoding`, AD-N13):
    /// each entry names a profile that exists, once per node, and its rendition overrides
    /// apply to that profile like a user's would (same messages), without switching a
    /// rendition between copying and encoding.
    fn node_transcoding(&mut self, c: &Config) {
        let Some(cluster) = c.cluster.as_ref() else {
            return;
        };
        for (j, n) in cluster.nodes.iter().enumerate() {
            let Some(policy) = &n.transcoding else {
                continue;
            };
            let mut seen: HashMap<&str, usize> = HashMap::new();
            for (k, o) in policy.profiles.iter().enumerate() {
                let base = format!("cluster.nodes[{j}].transcoding.profiles[{k}]");
                let Some(p) = c.transcode_profile(&o.id) else {
                    let ids: Vec<&str> =
                        c.transcode_profiles.iter().map(|p| p.id.as_str()).collect();
                    let message = super::unknown_reference(
                        &o.id,
                        "a transcode profile",
                        "Transcode profiles",
                        &ids,
                    );
                    self.error(&format!("{base}.id"), message);
                    continue;
                };
                if let Some(first) = seen.insert(&o.id, k) {
                    self.error(
                        &format!("{base}.id"),
                        format!(
                            "profile {:?} is already changed for this node in profiles[{first}]",
                            o.id
                        ),
                    );
                    continue;
                }
                if o.is_empty() {
                    self.warn(
                        &base,
                        format!("changes nothing of profile {:?}; remove it", o.id),
                    );
                    continue;
                }
                let switched: Vec<(usize, String)> = o
                    .rendition_overrides
                    .iter()
                    .enumerate()
                    .filter_map(|(i, r)| {
                        crate::profile::node_override_problem(p, r).map(|m| (i, m))
                    })
                    .collect();
                if switched.is_empty() {
                    self.rendition_overrides(c, &base, Some(&o.id), &[], &o.rendition_overrides);
                }
                for (i, message) in switched {
                    self.error(&format!("{base}.rendition_overrides[{i}]"), message);
                }
            }
        }
    }

    /// A rendition stream (with a `transcode` input) whose backup is not a rendition: while
    /// the stream is on it, the stream leaves the rendition's codec, PIDs and ladder (task
    /// 13.12). A fallback belongs on the transcoder's source stream, where it goes through
    /// the transcoder.
    fn rendition_backups(&mut self, c: &Config) {
        for (si, s) in c.streams.iter().enumerate() {
            let Some(transcoder) = s.inputs.iter().find_map(|i| match i {
                Input::Transcode(t) if t.enabled => Some(t.transcoder.as_str()),
                _ => None,
            }) else {
                continue;
            };
            let source = c
                .transcoders
                .iter()
                .find(|t| t.id == transcoder)
                .map(|t| t.source.as_str());
            for (ii, input) in s.inputs.iter().enumerate() {
                if !input.enabled() || matches!(input, Input::Transcode(_) | Input::Fallback(_)) {
                    continue;
                }
                let advice = match source {
                    Some(src) => format!(
                        "put the fallback on the source stream {src:?} instead, so it goes \
                         through the transcoder"
                    ),
                    None => "put the fallback on the transcoder's source stream instead, so it \
                             goes through the transcoder"
                        .to_owned(),
                };
                self.warn(
                    &format!("streams[{si}].inputs[{ii}]"),
                    format!(
                        "stream {:?} is a rendition of transcoder {transcoder:?}; this input \
                         bypasses the transcoder, so while it is used the stream leaves the \
                         rendition's codec, PIDs and ABR ladder: {advice}",
                        s.id
                    ),
                );
            }
        }
    }

    /// Rules over the merged settings of a transcoder and its profile.
    fn effective_checks(&mut self, c: &Config, base: &str, t: &Transcoder) {
        let profile = t.profile.as_deref().and_then(|p| c.transcode_profile(p));
        let hw = t.hw.or(profile.and_then(|p| p.hw));
        let device = t
            .device
            .as_deref()
            .or(profile.and_then(|p| p.device.as_deref()));
        let open_gop = t.open_gop.or(profile.and_then(|p| p.open_gop));
        if hw == Some(HwKind::None) && device.is_some_and(|d| d != "auto") && t.device.is_some() {
            self.warn(
                &format!("{base}.device"),
                "has no effect with hw \"none\" (software encoding)",
            );
        }
        if open_gop == Some(true)
            && matches!(
                hw,
                Some(HwKind::Nvenc | HwKind::Qsv | HwKind::Vaapi | HwKind::Amf)
            )
        {
            self.error(
                &format!("{base}.open_gop"),
                "open GOPs need a software encoder: set hw to \"none\" or \"auto\"",
            );
        }
        // `open_gop` is also refused for a transcoder that feeds `variants` of an HLS or DASH
        // output (AD-36): see `ladders`.
        if copies_everything(c, t) {
            self.warn(
                &format!("{base}.renditions"),
                "every rendition copies both video and audio: nothing is transcoded. Encode the video or the audio of at least one rendition, or read the stream directly",
            );
        }
    }

    /// A transcoder whose source depends, through `transcode` inputs, on one of its own
    /// renditions would feed on itself.
    fn transcoder_cycles(&mut self, c: &Config) {
        // transcoder -> transcoders that the inputs of its source stream read from
        let edges: HashMap<&str, Vec<&str>> = c
            .transcoders
            .iter()
            .map(|t| {
                let next = c
                    .stream(&t.source)
                    .map(|s| {
                        s.inputs
                            .iter()
                            .filter_map(|i| match i {
                                Input::Transcode(ti) if ti.enabled => Some(ti.transcoder.as_str()),
                                _ => None,
                            })
                            .collect()
                    })
                    .unwrap_or_default();
                (t.id.as_str(), next)
            })
            .collect();
        let mut reported: HashSet<&str> = HashSet::new();
        for (i, t) in c.transcoders.iter().enumerate() {
            if reported.contains(t.id.as_str()) {
                continue;
            }
            // Walk from `t`; a way back to `t` is a cycle through `t`.
            let mut stack = vec![(t.id.as_str(), vec![t.id.as_str()])];
            let mut visited: HashSet<&str> = HashSet::new();
            while let Some((node, path)) = stack.pop() {
                for &next in edges.get(node).map(Vec::as_slice).unwrap_or_default() {
                    if next == t.id {
                        for member in &path {
                            reported.insert(member);
                        }
                        self.error(
                            &format!("transcoders[{i}].source"),
                            format!(
                                "transcoder {:?} would feed on its own output: {} -> {}",
                                t.id,
                                path.join(" -> "),
                                t.id
                            ),
                        );
                        stack.clear();
                        break;
                    }
                    if visited.insert(next) && edges.contains_key(next) {
                        let mut longer = path.clone();
                        longer.push(next);
                        stack.push((next, longer));
                    }
                }
            }
        }
    }

    fn transcoding_settings(&mut self, c: &Config) {
        let t = &c.settings.transcoding;
        self.range(
            "settings.transcoding.max_processes",
            t.max_processes.into(),
            1,
            256,
        );
        self.range("settings.transcoding.nice", t.nice.into(), 0, 19);
        self.range(
            "settings.transcoding.start_grace_s",
            t.start_grace_s.into(),
            1,
            300,
        );
        self.range(
            "settings.transcoding.max_concurrent_starts",
            t.max_concurrent_starts.into(),
            1,
            256,
        );
        let mut seen: HashMap<&str, usize> = HashMap::new();
        for (i, g) in t.gpus.iter().enumerate() {
            let base = format!("settings.transcoding.gpus[{i}]");
            if !valid_device(&g.device) || g.device == "auto" {
                self.error(
                    &format!("{base}.device"),
                    "must be a GPU index such as 0 or a render node such as /dev/dri/renderD128",
                );
            } else if let Some(first) = seen.insert(&g.device, i) {
                self.error(
                    &format!("{base}.device"),
                    format!(
                        "device {:?} also appears in settings.transcoding.gpus[{first}]",
                        g.device
                    ),
                );
            }
            if let Some(n) = g.max_sessions {
                self.min(&format!("{base}.max_sessions"), n, 1);
            }
            if let Some(n) = g.max_memory_mb {
                self.min(&format!("{base}.max_memory_mb"), n, 1);
            }
        }
    }

    /// The `transcode_params!` fields of a `streams[].transcode` section at `base` (checked on
    /// the file while the section is disabled; an enabled one is checked as its lowered
    /// transcoder).
    pub(super) fn stream_transcode_params(&mut self, c: &Config, base: &str, t: &StreamTranscode) {
        self.params(base, &Params::from(t));
        self.rendition_overrides(
            c,
            base,
            t.profile.as_deref(),
            &t.renditions,
            &t.rendition_overrides,
        );
    }

    /// `rendition_overrides`: each one names a rendition of the profile, and the rendition it
    /// makes is checked like any other. A problem the profile's rendition has by itself is
    /// reported on the profile only; one the override causes is reported here and says so.
    fn rendition_overrides(
        &mut self,
        c: &Config,
        base: &str,
        profile: Option<&str>,
        own: &[Rendition],
        overrides: &[RenditionOverride],
    ) {
        if overrides.is_empty() {
            return;
        }
        let p = profile.and_then(|id| c.transcode_profile(id));
        if profile.is_some() && p.is_none() {
            // Reported at `profile`.
            return;
        }
        let merged = match crate::profile::renditions(own, p, overrides) {
            Ok(m) => m,
            Err(crate::profile::ProfileError::Override { index, message }) => {
                self.error(&format!("{base}.rendition_overrides[{index}]"), message);
                return;
            }
            Err(e) => {
                self.error(&format!("{base}.profile"), e.to_string());
                return;
            }
        };
        let Some(p) = p else { return };
        for (i, o) in overrides.iter().enumerate() {
            let path = format!("{base}.rendition_overrides[{i}]");
            let (Some(before), Some(after)) = (
                p.renditions.iter().find(|r| r.id == o.id),
                merged.iter().find(|r| r.id == o.id),
            ) else {
                continue;
            };
            // What the profile's rendition reports by itself, at the same place.
            let start = self.issues.len();
            self.one_rendition(&path, before);
            let inherited: Vec<(String, String)> = self
                .issues
                .drain(start..)
                .map(|i| (i.path, i.message))
                .collect();
            self.one_rendition(&path, after);
            let mut k = start;
            while k < self.issues.len() {
                let issue = &self.issues[k];
                if inherited
                    .iter()
                    .any(|(path, message)| *path == issue.path && *message == issue.message)
                {
                    self.issues.remove(k);
                } else {
                    let note = format!(
                        " (set by the override of rendition {:?} of profile {:?})",
                        o.id, p.id
                    );
                    self.issues[k].message.push_str(&note);
                    k += 1;
                }
            }
        }
    }

    /// The video and audio checks of one rendition at `path`.
    fn one_rendition(&mut self, path: &str, r: &Rendition) {
        if let Video::Encode(v) = &r.video {
            self.video(&format!("{path}.video"), v);
        }
        if let Some(a) = &r.audio {
            self.audio_profile(&format!("{path}.audio"), a);
        }
    }

    /// The fields shared by transcoders and profiles.
    fn params(&mut self, base: &str, p: &Params<'_>) {
        if let Some(device) = p.device
            && !valid_device(device)
        {
            self.error(
                &format!("{base}.device"),
                "must be `auto`, a GPU index such as 0 or a render node such as /dev/dri/renderD128",
            );
        }
        if let Some(crop) = p.crop {
            self.crop(&format!("{base}.crop"), crop);
        }
        if p.gop_s.is_some() && p.gop_frames.is_some() {
            self.error(
                &format!("{base}.gop_frames"),
                "gop_s and gop_frames are exclusive: set only one",
            );
        }
        self.real(&format!("{base}.gop_s"), p.gop_s, 0.1, 20.0);
        if let Some(n) = p.gop_frames {
            self.range(&format!("{base}.gop_frames"), n.into(), 1, 1200);
        }
        if let Some(fps) = p.fps {
            self.fps(&format!("{base}.fps"), fps);
        }
        if let Some(logo) = p.logo {
            self.logo(&format!("{base}.logo"), logo);
        }
        self.burns(&format!("{base}.burn"), p.burn);
        if let Some(audio) = p.audio {
            self.audio_profile(&format!("{base}.audio"), audio);
        }
        self.audio_tracks(&format!("{base}.audio_tracks"), p.audio_tracks);
        self.renditions(base, p.renditions);
    }

    fn crop(&mut self, path: &str, crop: &Crop) {
        for (name, v) in [("x", crop.x), ("y", crop.y)] {
            if v % 2 != 0 || v > 16_384 {
                self.error(
                    &format!("{path}.{name}"),
                    "must be an even number up to 16384",
                );
            }
        }
        for (name, v) in [("width", crop.width), ("height", crop.height)] {
            if !(16..=16_384).contains(&v) || v % 2 != 0 {
                self.error(
                    &format!("{path}.{name}"),
                    "must be an even number between 16 and 16384",
                );
            }
        }
    }

    fn fps(&mut self, path: &str, fps: Fps) {
        if fps.num == 0 || fps.den == 0 || !(1.0..=240.0).contains(&fps.as_f64()) {
            self.error(
                path,
                format!(
                    "must be a frame rate from 1 to 240 with a non-zero denominator (got {fps})"
                ),
            );
        }
    }

    fn logo(&mut self, path: &str, logo: &Logo) {
        if let Some(problem) = data_file_problem(&logo.file, &[".png"]) {
            self.error(&format!("{path}.file"), problem);
        }
        if let Some(opacity) = logo.opacity {
            self.real(&format!("{path}.opacity"), Some(opacity), 0.0, 1.0);
        }
        if let Some(o) = logo.offset
            && (o.x.abs() > 8192 || o.y.abs() > 8192)
        {
            self.error(&format!("{path}.offset"), "must be within 8192 pixels");
        }
    }

    fn burns(&mut self, path: &str, burns: &[Burn]) {
        let mut names: HashMap<&str, usize> = HashMap::new();
        for (i, b) in burns.iter().enumerate() {
            let base = format!("{path}[{i}]");
            if let Some(name) = b.name.as_deref() {
                let ok = !name.is_empty()
                    && name.len() <= 32
                    && name.bytes().all(|c| {
                        c.is_ascii_lowercase() || c.is_ascii_digit() || matches!(c, b'_' | b'-')
                    });
                if !ok {
                    self.error(
                        &format!("{base}.name"),
                        "must be 1 to 32 characters: a-z, 0-9, _ and -",
                    );
                } else if let Some(first) = names.insert(name, i) {
                    self.error(
                        &format!("{base}.name"),
                        format!("name {name:?} also appears in {path}[{first}]"),
                    );
                }
            }
            let only = |field: &str, present: bool, allowed: BurnKind| {
                (field.to_owned(), present, allowed)
            };
            for (field, present, allowed) in [
                only("text", b.text.is_some(), BurnKind::Text),
                only("format", b.format.is_some(), BurnKind::Time),
                only("timezone", b.timezone.is_some(), BurnKind::Time),
                only("track", b.track.is_some(), BurnKind::Subtitles),
            ] {
                if present && b.kind != allowed {
                    self.error(
                        &format!("{base}.{field}"),
                        format!("only applies to burn-ins of type {allowed:?}").to_lowercase(),
                    );
                }
            }
            match b.kind {
                BurnKind::Text => match b.text.as_deref() {
                    None => self.error(&format!("{base}.text"), "is required for type \"text\""),
                    Some(t)
                        if t.is_empty()
                            || t.chars().count() > 200
                            || t.chars().any(char::is_control) =>
                    {
                        self.error(
                            &format!("{base}.text"),
                            "must be 1 to 200 characters of single-line text",
                        );
                    }
                    Some(_) => {}
                },
                BurnKind::Time => {
                    if let Some(problem) = b.format.as_deref().and_then(time_format_problem) {
                        self.error(&format!("{base}.format"), problem);
                    }
                    if let Some(problem) = b.timezone.as_deref().and_then(timezone_problem) {
                        self.error(&format!("{base}.timezone"), problem);
                    }
                }
                BurnKind::Subtitles => {
                    if let Some(track) = b.track.as_deref()
                        && track != "auto"
                        && !is_lang(track)
                    {
                        self.error(
                            &format!("{base}.track"),
                            "must be `auto` or a language code of 3 lowercase letters (ISO 639-2)",
                        );
                    }
                }
            }
            if let Some(font) = b.font.as_deref()
                && let Some(problem) = data_file_problem(font, &[".ttf", ".otf", ".ttc"])
            {
                self.error(&format!("{base}.font"), problem);
            }
            if let Some(color) = b.color.as_deref()
                && !valid_color(color)
            {
                self.error(&format!("{base}.color"), "must be a colour like #ffffff");
            }
            if let Some(o) = b.offset
                && (o.x.abs() > 8192 || o.y.abs() > 8192)
            {
                self.error(&format!("{base}.offset"), "must be within 8192 pixels");
            }
            if let Some(bx) = &b.box_ {
                if let Some(color) = bx.color.as_deref()
                    && !valid_color(color)
                {
                    self.error(
                        &format!("{base}.box.color"),
                        "must be a colour like #000000",
                    );
                }
                self.real(&format!("{base}.box.opacity"), bx.opacity, 0.0, 1.0);
            }
        }
    }

    fn audio_profile(&mut self, path: &str, a: &AudioProfile) {
        let codec = a.codec.unwrap_or(AudioCodec::Aac);
        if codec == AudioCodec::Copy {
            for (field, present) in [
                ("bitrate_kbps", a.bitrate_kbps.is_some()),
                ("sample_rate", a.sample_rate.is_some()),
                ("channels", a.channels.is_some()),
                ("layout", a.layout.is_some()),
                ("volume_db", a.volume_db.is_some()),
                ("volume", a.volume.is_some()),
                ("loudness", a.loudness.is_some()),
                ("split_channels", a.split_channels.is_some()),
                ("encoder_options", !a.encoder_options.is_empty()),
                ("extra_args", !a.extra_args.is_empty()),
            ] {
                if present {
                    self.error(
                        &format!("{path}.{field}"),
                        "cannot be set with codec \"copy\": the track is passed through untouched",
                    );
                }
            }
            return;
        }
        if let Some(rate) = a.bitrate_kbps {
            let (min, max) = match codec {
                AudioCodec::Aac => (16, 512),
                AudioCodec::Mp2 => (32, 384),
                AudioCodec::Opus => (6, 510),
                AudioCodec::Ac3 => (32, 640),
                AudioCodec::Eac3 => (32, 1024),
                AudioCodec::Alaw | AudioCodec::Mulaw | AudioCodec::Copy => (64, 64),
            };
            if matches!(codec, AudioCodec::Alaw | AudioCodec::Mulaw) {
                self.error(
                    &format!("{path}.bitrate_kbps"),
                    "G.711 has a fixed bitrate of 64 kbit/s: leave it out",
                );
            } else {
                self.range(&format!("{path}.bitrate_kbps"), rate.into(), min, max);
            }
        }
        if let Some(rate) = a.sample_rate {
            if !SAMPLE_RATES.contains(&rate) {
                self.error(
                    &format!("{path}.sample_rate"),
                    "must be one of 8000, 11025, 16000, 22050, 24000, 32000, 44100, 48000, 96000",
                );
            } else if matches!(codec, AudioCodec::Alaw | AudioCodec::Mulaw) && rate != 8000 {
                self.error(&format!("{path}.sample_rate"), "G.711 is 8000 Hz");
            }
        }
        if a.channels.is_some() && a.layout.is_some() {
            self.error(
                &format!("{path}.layout"),
                "channels and layout are exclusive: set only one",
            );
        }
        if let Some(n) = a.channels {
            self.range(&format!("{path}.channels"), n.into(), 1, 8);
        }
        let channels = a
            .channels
            .or(a.layout.map(crate::model::ChannelLayout::channels));
        if let Some(n) = channels {
            if matches!(codec, AudioCodec::Alaw | AudioCodec::Mulaw) && n != 1 {
                self.error(&format!("{path}.channels"), "G.711 is mono");
            }
            if matches!(codec, AudioCodec::Mp2) && n > 2 {
                self.error(
                    &format!("{path}.channels"),
                    "MP2 carries at most 2 channels",
                );
            }
            if matches!(codec, AudioCodec::Opus) && n > 8 {
                self.error(
                    &format!("{path}.channels"),
                    "Opus carries at most 8 channels",
                );
            }
        }
        if a.volume_db.is_some() && a.volume.is_some() {
            self.error(
                &format!("{path}.volume"),
                "volume_db and volume are exclusive: set only one",
            );
        }
        self.real(&format!("{path}.volume_db"), a.volume_db, -60.0, 30.0);
        self.real(&format!("{path}.volume"), a.volume, 0.0, 20.0);
        if let Some(l) = &a.loudness {
            self.real(
                &format!("{path}.loudness.target_lufs"),
                l.target_lufs,
                -70.0,
                -5.0,
            );
            self.real(
                &format!("{path}.loudness.true_peak_db"),
                l.true_peak_db,
                -9.0,
                0.0,
            );
            self.real(&format!("{path}.loudness.range_lu"), l.range_lu, 1.0, 20.0);
        }
        let families: Vec<Family> = match a.codec {
            Some(codec) => Family::audio(codec).into_iter().collect(),
            // Inherited: any audio encoder.
            None => Family::ALL
                .iter()
                .copied()
                .filter(|f| f.track() == Track::Audio)
                .collect(),
        };
        self.encoder_options(
            &format!("{path}.encoder_options"),
            &families,
            &a.encoder_options,
        );
        self.extra_args(
            &format!("{path}.extra_args"),
            Track::Audio,
            &families,
            &a.extra_args,
        );
    }

    fn audio_tracks(&mut self, path: &str, tracks: &[AudioTrack]) {
        let mut catch_all = None;
        let mut out_pids: HashMap<u16, usize> = HashMap::new();
        for (i, t) in tracks.iter().enumerate() {
            let base = format!("{path}[{i}]");
            let selectors = usize::from(t.index.is_some())
                + usize::from(t.language.is_some())
                + usize::from(t.pid.is_some())
                + usize::from(t.select.is_some());
            if selectors > 1 {
                self.error(
                    &base,
                    "select the source track with one of index, language, pid or select, not several",
                );
            }
            if let Some(sel) = &t.select {
                self.audio_track_select(&format!("{base}.select"), sel);
            }
            if selectors == 0
                && let Some(first) = catch_all.replace(i)
            {
                self.error(
                    &base,
                    format!(
                        "{path}[{first}] already applies to every track: only one entry may select none"
                    ),
                );
            }
            if let Some(lang) = t.language.as_deref() {
                self.lang(&format!("{base}.language"), lang);
            }
            if let Some(lang) = t.out_language.as_deref() {
                self.lang(&format!("{base}.out_language"), lang);
            }
            for (field, pid) in [("pid", t.pid), ("out_pid", t.out_pid)] {
                if let Some(pid) = pid {
                    self.range(&format!("{base}.{field}"), pid.into(), 32, MAX_PID.into());
                }
            }
            if let Some(pid) = t.out_pid
                && let Some(first) = out_pids.insert(pid, i)
            {
                self.error(
                    &format!("{base}.out_pid"),
                    format!("PID {pid} is also the out_pid of {path}[{first}]"),
                );
            }
            if let Some(a) = &t.audio {
                self.audio_profile(&format!("{base}.audio"), a);
            }
        }
    }

    /// The `select` of an `audio_tracks[]` entry: every alternative names audio tracks by
    /// language and/or position, or is a PID number (the transcoder does not know the codec of
    /// a source track).
    fn audio_track_select(&mut self, path: &str, sel: &PidSelector) {
        for alt in sel.alternatives() {
            let ok = match alt {
                PidSelector::Pid(pid) => {
                    self.range(path, (*pid).into(), 32, MAX_PID.into());
                    true
                }
                other => other
                    .as_select()
                    .is_some_and(|s| s.kind == SelectKind::Audio && s.codec.is_none()),
            };
            if !ok {
                self.error(
                    path,
                    format!(
                        "{alt} cannot select a source audio track: use audio, audio:<language>, audio#<position>, audio:<language>#<position> or a PID number"
                    ),
                );
            }
        }
        self.selector_alternatives(path, sel);
    }

    fn renditions(&mut self, base: &str, renditions: &[Rendition]) {
        let mut seen: HashMap<&str, usize> = HashMap::new();
        for (i, r) in renditions.iter().enumerate() {
            let path = format!("{base}.renditions[{i}]");
            if !valid_id(&r.id) {
                self.error(&format!("{path}.id"), ID_RULE);
            } else if let Some(first) = seen.insert(&r.id, i) {
                self.error(
                    &format!("{path}.id"),
                    format!(
                        "rendition id {:?} also appears in {base}.renditions[{first}]",
                        r.id
                    ),
                );
            }
            if let Video::Encode(v) = &r.video {
                self.video(&format!("{path}.video"), v);
            }
            if let Some(a) = &r.audio {
                self.audio_profile(&format!("{path}.audio"), a);
            }
        }
    }

    fn video(&mut self, path: &str, v: &VideoEncode) {
        for (field, value, max) in [("width", v.width, 8192), ("height", v.height, 4320)] {
            if let Some(n) = value
                && (!(16..=max).contains(&n) || n % 2 != 0)
            {
                self.error(
                    &format!("{path}.{field}"),
                    format!("must be an even number between 16 and {max} (got {n})"),
                );
            }
        }
        let both = v.width.is_some() && v.height.is_some();
        if v.resize.is_some() && !both {
            self.error(
                &format!("{path}.resize"),
                "needs both width and height: with one of them the picture keeps its aspect ratio",
            );
        }
        if let Some(bg) = v.background.as_deref() {
            if !valid_color(bg) {
                self.error(
                    &format!("{path}.background"),
                    "must be a colour like #000000",
                );
            }
            if v.resize.is_some_and(|r| r != Resize::Fit) || !both {
                self.error(
                    &format!("{path}.background"),
                    "only applies to resize \"fit\" with both width and height",
                );
            }
        }
        for (field, ratio) in [("sar", &v.sar), ("dar", &v.dar)] {
            if let Some(r) = ratio
                && !valid_ratio(r)
            {
                self.error(
                    &format!("{path}.{field}"),
                    "must be a ratio N:D with both parts from 1 to 65535, for example 16:9",
                );
            }
        }
        if v.sar.is_some() && v.dar.is_some() {
            self.error(
                &format!("{path}.dar"),
                "sar and dar are exclusive: set only one",
            );
        }
        self.rate_control(path, v);
        if let Some(fps) = v.fps {
            self.fps(&format!("{path}.fps"), fps);
        }
        self.codec_fields(path, v);
        if let Some(logo) = &v.logo {
            self.logo(&format!("{path}.logo"), logo);
        }
        self.burns(&format!("{path}.burn"), &v.burn);
        self.encoder_options(
            &format!("{path}.encoder_options"),
            &Family::video_candidates(v.codec),
            &v.encoder_options,
        );
        self.extra_args(
            &format!("{path}.extra_args"),
            Track::Video,
            &Family::video_candidates(v.codec),
            &v.extra_args,
        );
    }

    fn rate_control(&mut self, path: &str, v: &VideoEncode) {
        let rc = v.rc.unwrap_or(if v.bitrate_kbps.is_some() {
            RateControl::Vbr
        } else {
            RateControl::Crf
        });
        if let Some(n) = v.bitrate_kbps {
            self.range(&format!("{path}.bitrate_kbps"), n.into(), 16, 200_000);
        }
        if let Some(n) = v.max_bitrate_kbps {
            self.range(&format!("{path}.max_bitrate_kbps"), n.into(), 16, 400_000);
        }
        if let Some(n) = v.buffer_ms {
            self.range(&format!("{path}.buffer_ms"), n.into(), 50, 30_000);
            if v.bitrate_kbps.is_none() && v.max_bitrate_kbps.is_none() {
                self.error(
                    &format!("{path}.buffer_ms"),
                    "needs bitrate_kbps or max_bitrate_kbps: the buffer is sized in time at that rate",
                );
            }
        }
        match rc {
            RateControl::Cbr => {
                if v.bitrate_kbps.is_none() {
                    self.error(
                        &format!("{path}.bitrate_kbps"),
                        "is required for rc \"cbr\"",
                    );
                }
                if v.max_bitrate_kbps.is_some() {
                    self.error(
                        &format!("{path}.max_bitrate_kbps"),
                        "cbr has no peak above the bitrate: leave it out",
                    );
                }
                if v.crf.is_some() {
                    self.error(&format!("{path}.crf"), "does not apply to rc \"cbr\"");
                }
            }
            RateControl::Vbr => {
                if v.bitrate_kbps.is_none() {
                    self.error(
                        &format!("{path}.bitrate_kbps"),
                        "is required for rc \"vbr\"",
                    );
                }
                if let (Some(rate), Some(max)) = (v.bitrate_kbps, v.max_bitrate_kbps)
                    && max < rate
                {
                    self.error(
                        &format!("{path}.max_bitrate_kbps"),
                        format!("must be at least bitrate_kbps ({rate})"),
                    );
                }
                if v.crf.is_some() {
                    self.error(&format!("{path}.crf"), "does not apply to rc \"vbr\"");
                }
            }
            RateControl::Crf => {
                if v.bitrate_kbps.is_some() {
                    self.error(
                        &format!("{path}.bitrate_kbps"),
                        "does not apply to rc \"crf\": cap the peaks with max_bitrate_kbps",
                    );
                }
                if v.crf.is_none() && v.rc == Some(RateControl::Crf) {
                    self.error(&format!("{path}.crf"), "is required for rc \"crf\"");
                } else if v.crf.is_none() && v.rc.is_none() && v.bitrate_kbps.is_none() {
                    self.error(
                        &format!("{path}.bitrate_kbps"),
                        "set bitrate_kbps (or rc \"crf\" with crf): the rendition has no rate control",
                    );
                }
                if v.codec == VideoCodec::Mpeg2 {
                    self.error(
                        &format!("{path}.rc"),
                        "MPEG-2 has no constant-quality mode: use rc \"vbr\" or \"cbr\" with bitrate_kbps",
                    );
                }
            }
        }
        if let Some(crf) = v.crf {
            let max = match v.codec {
                VideoCodec::H264 | VideoCodec::Hevc => 51,
                VideoCodec::Av1 => 63,
                VideoCodec::Mpeg2 => 0,
            };
            if v.codec != VideoCodec::Mpeg2 {
                self.range(&format!("{path}.crf"), crf.into(), 0, max);
            }
        }
    }

    /// Profile, level, preset, B-frames, references, interlacing and pixel format per codec.
    fn codec_fields(&mut self, path: &str, v: &VideoEncode) {
        let (profiles, levels, name): (&[&str], &[&str], &str) = match v.codec {
            VideoCodec::H264 => (H264_PROFILES, H264_LEVELS, "H.264"),
            VideoCodec::Hevc => (HEVC_PROFILES, HEVC_LEVELS, "HEVC"),
            VideoCodec::Mpeg2 => (MPEG2_PROFILES, MPEG2_LEVELS, "MPEG-2"),
            VideoCodec::Av1 => (AV1_PROFILES, AV1_LEVELS, "AV1"),
        };
        if let Some(p) = v.profile.as_deref()
            && !profiles.contains(&p)
        {
            self.error(
                &format!("{path}.profile"),
                format!(
                    "is not a {name} profile: use one of {}",
                    profiles.join(", ")
                ),
            );
        }
        if let Some(l) = v.level.as_deref()
            && !levels.contains(&l)
        {
            self.error(
                &format!("{path}.level"),
                format!("is not a {name} level: use one of {}", levels.join(", ")),
            );
        }
        if let Some(preset) = v.preset.as_deref() {
            let numeric = v.codec == VideoCodec::Av1
                && preset.parse::<u32>().is_ok_and(|n| n <= 13)
                && !preset.starts_with('+');
            if !PRESET_NAMES.contains(&preset) && !numeric {
                self.error(
                    &format!("{path}.preset"),
                    "must be ultrafast, superfast, veryfast, faster, fast, medium, slow, slower, \
                     veryslow, placebo, p1 to p7, or 0 to 13 for AV1",
                );
            }
        }
        if v.b_frames.is_some() && v.codec == VideoCodec::Av1 {
            self.error(
                &format!("{path}.b_frames"),
                "AV1 encoders decide their own frame structure: leave b_frames out",
            );
        }
        if let Some(n) = v.b_frames {
            self.range(&format!("{path}.b_frames"), n.into(), 0, 16);
        }
        if let Some(n) = v.refs {
            self.range(&format!("{path}.refs"), n.into(), 1, 16);
            if matches!(v.codec, VideoCodec::Mpeg2 | VideoCodec::Av1) {
                self.error(
                    &format!("{path}.refs"),
                    format!("{name} has no configurable reference count: leave refs out"),
                );
            }
        }
        if let Some(i) = v.interlace {
            match v.codec {
                VideoCodec::Av1 => self.error(
                    &format!("{path}.interlace"),
                    "AV1 has no interlaced coding: leave interlace out",
                ),
                VideoCodec::Hevc | VideoCodec::Mpeg2 if i == crate::model::Interlace::Mbaff => {
                    self.error(&format!("{path}.interlace"), "mbaff is H.264 only");
                }
                _ => {}
            }
        }
        if let Some(fmt) = v.pix_fmt
            && fmt.is_10bit()
        {
            let profile = v.profile.as_deref();
            match v.codec {
                VideoCodec::Mpeg2 => {
                    self.error(&format!("{path}.pix_fmt"), "MPEG-2 video is 8-bit only")
                }
                VideoCodec::H264 if profile.is_some_and(|p| p != "high10") => self.error(
                    &format!("{path}.pix_fmt"),
                    "10-bit H.264 needs profile \"high10\"",
                ),
                VideoCodec::Hevc if profile.is_some_and(|p| p != "main10") => self.error(
                    &format!("{path}.pix_fmt"),
                    "10-bit HEVC needs profile \"main10\"",
                ),
                _ => {}
            }
        } else if let Some(fmt @ (PixFmt::Yuv420p | PixFmt::Nv12)) = v.pix_fmt {
            let profile = v.profile.as_deref();
            if (v.codec == VideoCodec::H264 && profile == Some("high10"))
                || (v.codec == VideoCodec::Hevc && profile == Some("main10"))
            {
                self.error(
                    &format!("{path}.pix_fmt"),
                    format!("{fmt:?} is 8-bit but the profile is a 10-bit profile").to_lowercase(),
                );
            }
        }
    }

    /// `extra_args`: separate ffmpeg arguments for one output stream, read with the arity of
    /// the allow-list ([`extra_args::OPTIONS`]). `families`: the encoders the stream can end up
    /// with; an option none of them has is refused.
    fn extra_args(&mut self, path: &str, track: Track, families: &[Family], args: &[String]) {
        match extra_args::parse(track, args) {
            Err(problems) => {
                for p in problems {
                    let at = p
                        .index
                        .map_or_else(|| path.to_owned(), |i| format!("{path}[{i}]"));
                    self.error(&at, p.message);
                }
            }
            Ok(parsed) => {
                for a in parsed {
                    if families.iter().any(|f| a.applies(*f)) {
                        continue;
                    }
                    let has = a
                        .families()
                        .iter()
                        .map(|f| f.label())
                        .collect::<Vec<_>>()
                        .join(", ");
                    let here = families
                        .iter()
                        .map(|f| f.label())
                        .collect::<Vec<_>>()
                        .join(" or ");
                    self.error(
                        &format!("{path}[{}]", a.index),
                        format!(
                            "\"-{}\" applies to {has} only; this stream encodes with {here}",
                            a.name
                        ),
                    );
                }
            }
        }
    }

    /// `encoder_options`: private encoder options, each `-<key>:<scope> <value>`. A key always
    /// takes exactly one value, so every key ffmpeg reads otherwise (its own program options,
    /// container options, file options) is refused; parameter lists are checked key by key and
    /// merged like those of `extra_args`.
    fn encoder_options(
        &mut self,
        path: &str,
        families: &[Family],
        options: &BTreeMap<String, String>,
    ) {
        for (key, value) in options {
            let at = format!("{path}.{key}");
            let key_ok = !key.is_empty()
                && key.len() <= 32
                && key.bytes().all(|b| {
                    b.is_ascii_lowercase() || b.is_ascii_digit() || matches!(b, b'_' | b'-')
                });
            if !key_ok {
                self.error(&at, "option names match ^[a-z0-9_-]{1,32}$");
                continue;
            }
            if let Some(list) = extra_args::param_list_named(key) {
                let family = match list {
                    extra_args::ParamList::X264 => Family::X264,
                    extra_args::ParamList::X265 => Family::X265,
                    extra_args::ParamList::Svtav1 => Family::Svtav1,
                };
                if !families.contains(&family) {
                    self.error(&at, format!("applies to {} only", family.label()));
                } else if value.len() > extra_args::MAX_BYTES {
                    self.error(
                        &at,
                        format!("the value must be at most {} bytes", extra_args::MAX_BYTES),
                    );
                } else if let Err(what) = extra_args::check_param_list(list, value) {
                    self.error(&at, format!("the value {what}"));
                }
                continue;
            }
            if let Some(why) = extra_args::encoder_option_refused(key) {
                self.error(&at, format!("this option is not allowed: it {why}"));
                continue;
            }
            let value_ok = !value.is_empty()
                && value.len() <= ENCODER_OPTION_VALUE_MAX
                && value.bytes().all(|b| {
                    b.is_ascii_alphanumeric()
                        || matches!(b, b'_' | b'.' | b':' | b'+' | b',' | b'-')
                });
            if !value_ok {
                self.error(
                    &at,
                    format!(
                        "the value must be 1 to {ENCODER_OPTION_VALUE_MAX} characters from A-Z a-z 0-9 _ . : + , -"
                    ),
                );
            } else if let Some(why) = extra_args::unsafe_value_plain(value) {
                self.error(
                    &at,
                    format!("the value {why}: values must not name files or addresses"),
                );
            } else if key == "flags" && (value.contains("pass1") || value.contains("pass2")) {
                self.error(
                    &at,
                    "the flags pass1 and pass2 are not allowed: two-pass encoding writes statistics files",
                );
            }
        }
    }
}

/// Whether `path` is a V4L2 device path gammity accepts: `/dev/videoN`, or one entry below
/// `/dev/v4l/by-id/` or `/dev/v4l/by-path/` (stable names; the udev rules make them symlinks).
fn valid_video_device(path: &str) -> bool {
    if let Some(n) = path.strip_prefix("/dev/video") {
        return !n.is_empty() && n.len() <= 4 && n.bytes().all(|b| b.is_ascii_digit());
    }
    ["/dev/v4l/by-id/", "/dev/v4l/by-path/"]
        .iter()
        .find_map(|p| path.strip_prefix(p))
        .is_some_and(|name| {
            !name.is_empty()
                && name.len() <= 200
                && name != "."
                && name != ".."
                && name.bytes().all(|b| {
                    b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'.' | b':' | b'+')
                })
        })
}

/// Whether `name` is an ALSA PCM name gammity passes to ffmpeg: letters, digits and `_ : , = . -`
/// (`hw:1,0`, `plughw:CARD=Device,DEV=0`), not starting with `-` (it would read as an option).
fn valid_alsa_device(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 100
        && !name.starts_with('-')
        && name.bytes().all(|b| {
            b.is_ascii_alphanumeric() || matches!(b, b'_' | b':' | b',' | b'=' | b'.' | b'-')
        })
}

impl Validator {
    /// Validates every `capture` input of every stream (AD-74), and that no device feeds two
    /// inputs.
    pub(super) fn capture_inputs(&mut self, c: &Config) {
        self.capture_inputs_for(c, cfg!(target_os = "linux"));
    }

    /// [`Validator::capture_inputs`] with the platform as a parameter, so the rules can be
    /// tested on any host.
    pub(super) fn capture_inputs_for(&mut self, c: &Config, linux: bool) {
        let mut video: HashMap<&str, String> = HashMap::new();
        let mut audio: HashMap<&str, String> = HashMap::new();
        for (si, s) in c.streams.iter().enumerate() {
            for (ii, input) in s.inputs.iter().enumerate() {
                let Input::Capture(i) = input else { continue };
                let base = format!("streams[{si}].inputs[{ii}]");
                if !i.enabled {
                    continue;
                }
                if !linux {
                    self.error(
                        &format!("{base}.type"),
                        "capture inputs need Linux (V4L2 and ALSA)",
                    );
                    continue;
                }
                if !valid_video_device(&i.video_device) {
                    self.error(
                        &format!("{base}.video_device"),
                        "must be /dev/videoN, or a path below /dev/v4l/by-id/ or /dev/v4l/by-path/",
                    );
                } else if let Some(first) = video.insert(&i.video_device, base.clone()) {
                    self.error(
                        &format!("{base}.video_device"),
                        format!(
                            "{:?} is already used by {first}: one device feeds one input",
                            i.video_device
                        ),
                    );
                }
                if let Some(a) = i.audio_device.as_deref() {
                    if !valid_alsa_device(a) {
                        self.error(
                            &format!("{base}.audio_device"),
                            "must be an ALSA device name such as hw:1,0 or plughw:CARD=Device,DEV=0",
                        );
                    } else if let Some(first) = audio.insert(a, base.clone()) {
                        self.error(
                            &format!("{base}.audio_device"),
                            format!("{a:?} is already used by {first}: one device feeds one input"),
                        );
                    }
                }
                if i.width.is_some() != i.height.is_some() {
                    self.error(
                        &format!("{base}.height"),
                        "width and height are set together or not at all",
                    );
                }
                for (name, value) in [("width", i.width), ("height", i.height)] {
                    if let Some(n) = value
                        && (!(16..=8192).contains(&n) || n % 2 != 0)
                    {
                        self.error(
                            &format!("{base}.{name}"),
                            format!("must be an even number between 16 and 8192 (got {n})"),
                        );
                    }
                }
                if let Some(fps) = i.fps {
                    self.range(&format!("{base}.fps"), fps.into(), 1, 120);
                }
                if let Some(profile) = &i.profile
                    && c.transcode_profile(profile).is_none()
                {
                    let ids: Vec<&str> =
                        c.transcode_profiles.iter().map(|p| p.id.as_str()).collect();
                    let message = super::unknown_reference(
                        profile,
                        "a transcode profile",
                        "Transcode profiles",
                        &ids,
                    );
                    self.error(&format!("{base}.profile"), message);
                }
                if let Some(device) = i.device.as_deref()
                    && !valid_device(device)
                {
                    self.error(
                        &format!("{base}.device"),
                        "must be `auto`, a GPU index such as 0 or a render node such as /dev/dri/renderD128",
                    );
                }
                self.real(&format!("{base}.gop_s"), i.gop_s, 0.1, 20.0);
                let transcoder = i.as_transcoder(&s.id, c);
                if let Some(a) = &i.audio {
                    self.audio_profile(&format!("{base}.audio"), a);
                    if a.codec == Some(AudioCodec::Copy) {
                        self.error(
                            &format!("{base}.audio.codec"),
                            "a capture device delivers raw PCM, which cannot be copied into MPEG-TS: pick an encoder",
                        );
                    }
                }
                match transcoder.renditions.first().map(|r| &r.video) {
                    Some(Video::Encode(v)) => self.video(&format!("{base}.video"), v),
                    Some(Video::Copy(_)) if i.format != crate::model::CaptureFormat::H264 => {
                        self.error(
                            &format!("{base}.video"),
                            "\"copy\" needs format \"h264\": raw and MJPEG frames cannot be copied into MPEG-TS",
                        );
                    }
                    _ => {}
                }
                self.effective_checks(c, &base, &transcoder);
            }
        }
    }
}

#[cfg(test)]
#[allow(clippy::needless_pass_by_value)]
mod capture_tests {
    use super::*;
    use crate::{Issue, parse_value};
    use serde_json::json;

    fn config(inputs: &serde_json::Value) -> Config {
        parse_value(&json!({
            "version": 1,
            "streams": [{
                "id": "cam",
                "inputs": inputs,
                "outputs": [{ "id": "o", "type": "http_ts" }]
            }]
        }))
        .expect("parses")
    }

    fn errors(inputs: serde_json::Value) -> Vec<(String, String)> {
        let c = config(&inputs);
        let mut v = Validator::default();
        v.capture_inputs_for(&c, true);
        v.issues
            .into_iter()
            .filter(Issue::is_error)
            .map(|i| (i.path, i.message))
            .collect()
    }

    fn has(found: &[(String, String)], suffix: &str) -> bool {
        found.iter().any(|(p, _)| p.ends_with(suffix))
    }

    #[test]
    fn a_plain_capture_input_is_valid() {
        let found = errors(json!([{
            "id": "c", "type": "capture",
            "video_device": "/dev/v4l/by-id/usb-Elgato_Cam_Link_4K-video-index0",
            "audio_device": "hw:CARD=Link,DEV=0",
            "format": "mjpeg", "width": 1280, "height": 720, "fps": 30
        }]));
        assert!(found.is_empty(), "{found:?}");
    }

    #[test]
    fn devices_are_checked_for_shape() {
        for device in [
            "/dev/video",
            "/dev/video0x",
            "/dev/sda",
            "video0",
            "/dev/v4l/by-id/",
            "/dev/v4l/by-id/..",
        ] {
            let found = errors(json!([{ "id": "c", "type": "capture", "video_device": device }]));
            assert!(has(&found, "video_device"), "{device}: {found:?}");
        }
        for device in ["-f", "hw:1,0;x", "", "a b"] {
            let found = errors(json!([{
                "id": "c", "type": "capture", "video_device": "/dev/video0", "audio_device": device
            }]));
            assert!(has(&found, "audio_device"), "{device:?}: {found:?}");
        }
    }

    #[test]
    fn size_comes_in_pairs_and_is_even() {
        let found = errors(json!([{
            "id": "c", "type": "capture", "video_device": "/dev/video0", "width": 1280
        }]));
        assert!(has(&found, ".height"), "{found:?}");
        let found = errors(json!([{
            "id": "c", "type": "capture", "video_device": "/dev/video0",
            "width": 1281, "height": 720, "fps": 0
        }]));
        assert!(has(&found, ".width"), "{found:?}");
        assert!(has(&found, ".fps"), "{found:?}");
    }

    #[test]
    fn copy_needs_an_h264_device_and_audio_cannot_be_copied() {
        let found = errors(json!([{
            "id": "c", "type": "capture", "video_device": "/dev/video0", "video": "copy"
        }]));
        assert!(has(&found, ".video"), "{found:?}");
        let found = errors(json!([{
            "id": "c", "type": "capture", "video_device": "/dev/video0",
            "format": "h264", "video": "copy", "audio": { "codec": "copy" }
        }]));
        assert!(!has(&found, ".video"), "{found:?}");
        assert!(has(&found, "audio.codec"), "{found:?}");
    }

    #[test]
    fn one_device_feeds_one_input() {
        let found = errors(json!([
            { "id": "a", "type": "capture", "video_device": "/dev/video0", "audio_device": "hw:1,0" },
            { "id": "b", "type": "capture", "video_device": "/dev/video0", "audio_device": "hw:1,0" }
        ]));
        assert!(has(&found, "inputs[1].video_device"), "{found:?}");
        assert!(has(&found, "inputs[1].audio_device"), "{found:?}");
    }

    #[test]
    fn the_profile_must_exist_and_other_platforms_refuse() {
        let found = errors(json!([{
            "id": "c", "type": "capture", "video_device": "/dev/video0", "profile": "nope"
        }]));
        assert!(has(&found, ".profile"), "{found:?}");
        let c = config(&json!([{ "id": "c", "type": "capture", "video_device": "/dev/video0" }]));
        let mut v = Validator::default();
        v.capture_inputs_for(&c, false);
        assert!(
            v.issues
                .iter()
                .any(|i| i.is_error() && i.path.ends_with(".type"))
        );
    }

    #[test]
    fn a_disabled_input_is_not_checked() {
        let found = errors(json!([{
            "id": "c", "type": "capture", "video_device": "nonsense", "enabled": false
        }]));
        assert!(found.is_empty(), "{found:?}");
    }
}
