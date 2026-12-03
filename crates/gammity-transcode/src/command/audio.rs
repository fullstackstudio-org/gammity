//! Audio (AD-34, AD-59, AD-63): which source tracks become output tracks, how each is encoded,
//! and the filter graph for the tracks that need one.
//!
//! One output stream per `(audio_tracks[] entry, matching source track)`; an entry's `select`
//! may list fallbacks (`audio:nld | audio#0`) and uses the first that matches a source track;
//! with no entries every source track is mapped once with the default `audio` profile. One source track can feed
//! several entries (AAC stereo plus an AC-3 copy). The profile of an output stream is the
//! transcoder's `audio`, overlaid field by field with the entry's `audio`, overlaid with the
//! rendition's `audio`.
//!
//! A track that needs filters (channel layout, volume, loudness, channel split) is decoded and
//! filtered once per distinct filter chain and fanned out with `asplit` to the renditions that
//! use it; ffmpeg then only encodes per output. A track without filters is mapped straight
//! from the source and encoded or copied per output. Only numbers and enums reach the filter
//! strings.
//!
//! When the source tracks are not known (`SourceFacts::tracks` is `None`) the only thing the
//! builder can do is `-map 0:a?` with the default profile: the filters then go in `-af` per
//! output stream and nothing can be selected, kept or split.

use std::collections::BTreeMap;

use gammity_config::model::{
    AudioCodec, AudioProfile, AudioTrack, ChannelLayout, PidSelector, SelectKind,
};
use gammity_core::stream::stages::lang_eq;

use super::{BuildError, SourceAudio};
use crate::probe::Capabilities;
use crate::profile::{ResolvedTranscoder, merge_audio};

/// What the audio planner needs.
pub(super) struct Context<'a> {
    pub transcoder: &'a ResolvedTranscoder,
    pub capabilities: &'a Capabilities,
    pub source: &'a super::SourceFacts,
}

/// Where an output audio stream comes from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum Origin {
    /// A source stream by PID (`-map 0:i:<pid>`).
    Pid(u16),
    /// Every audio track of the source (`-map 0:a?`); the tracks are not known.
    AllSource,
    /// The output label of the audio filter graph (`-map [<label>]`).
    Label(String),
}

/// One audio stream of one rendition.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct OutAudio {
    pub origin: Origin,
    pub codec: AudioCodec,
    /// Options of the stream as `(name, value)`; written as `-<name>:a:<n> <value>`.
    pub options: Vec<(String, String)>,
    /// The operator's `extra_args`, without the stream specifier (added when written).
    pub extra: Vec<String>,
    /// Language to write on the stream.
    pub language: Option<String>,
    /// PID the operator configured for the stream.
    pub out_pid: Option<u16>,
    /// PID of the source track (a copy keeps it).
    pub source_pid: Option<u16>,
}

impl OutAudio {
    pub(super) fn is_copy(&self) -> bool {
        self.codec == AudioCodec::Copy
    }
}

/// The audio of the whole command.
pub(super) struct AudioPlan {
    /// The audio filter graph (a second `-filter_complex`), if any track needs filters.
    pub graph: Option<String>,
    /// The streams of every rendition, in rendition order and output order.
    pub renditions: Vec<Vec<OutAudio>>,
}

/// How a source track is selected.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Selector {
    All,
    Index(u32),
    Language(String),
    Pid(u16),
    /// `select`: alternatives in order of preference, the first that matches a track is used.
    Select(String, Vec<Alternative>),
}

/// One alternative of `select`.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Alternative {
    /// A source track by PID.
    Pid(u16),
    /// Tracks with this language (bibliographic and terminology codes are equal: `dut` is
    /// `nld`), the `index`-th of them when given (counted from 0).
    Audio {
        lang: Option<[u8; 3]>,
        index: Option<u32>,
    },
}

impl Alternative {
    /// `None` for a selector validation refuses (not audio, or with a codec).
    fn of(sel: &PidSelector) -> Option<Self> {
        if let PidSelector::Pid(p) = sel {
            return Some(Self::Pid(*p));
        }
        let s = sel.as_select()?;
        if s.kind != SelectKind::Audio || s.codec.is_some() {
            return None;
        }
        let lang = match &s.lang {
            Some(l) => Some(l.as_bytes().try_into().ok()?),
            None => None,
        };
        Some(Self::Audio {
            lang,
            index: s.index,
        })
    }

    fn matches<'a>(&self, tracks: &'a [SourceAudio]) -> Vec<&'a SourceAudio> {
        match self {
            Self::Pid(p) => tracks.iter().filter(|t| t.pid == *p).collect(),
            Self::Audio { lang, index } => {
                let mut found = tracks.iter().filter(|t| {
                    lang.is_none_or(|want| {
                        t.language
                            .as_deref()
                            .and_then(|l| <[u8; 3]>::try_from(l.as_bytes()).ok())
                            .is_some_and(|have| lang_eq(want, have))
                    })
                });
                match index {
                    Some(n) => found
                        .nth(usize::try_from(*n).unwrap_or(usize::MAX))
                        .into_iter()
                        .collect(),
                    None => found.collect(),
                }
            }
        }
    }
}

impl Selector {
    fn of(t: &AudioTrack) -> Self {
        // Validation allows at most one selector.
        if let Some(i) = t.index {
            Self::Index(i)
        } else if let Some(l) = &t.language {
            Self::Language(l.clone())
        } else if let Some(p) = t.pid {
            Self::Pid(p)
        } else if let Some(sel) = &t.select {
            Self::Select(
                sel.to_string(),
                sel.alternatives()
                    .iter()
                    .filter_map(Alternative::of)
                    .collect(),
            )
        } else {
            Self::All
        }
    }

    fn describe(&self) -> String {
        match self {
            Self::All => "every track".to_owned(),
            Self::Index(i) => format!("index {i}"),
            Self::Language(l) => format!("language {l}"),
            Self::Pid(p) => format!("pid {p}"),
            Self::Select(text, _) => format!("select {text}"),
        }
    }

    fn matches<'a>(&self, tracks: &'a [SourceAudio]) -> Vec<&'a SourceAudio> {
        match self {
            Self::All => tracks.iter().collect(),
            Self::Index(i) => tracks.get(*i as usize).into_iter().collect(),
            Self::Language(l) => tracks
                .iter()
                .filter(|t| t.language.as_deref() == Some(l.as_str()))
                .collect(),
            Self::Pid(p) => tracks.iter().filter(|t| t.pid == *p).collect(),
            Self::Select(_, alts) => alts
                .iter()
                .map(|a| a.matches(tracks))
                .find(|found| !found.is_empty())
                .unwrap_or_default(),
        }
    }
}

/// One entry of `audio_tracks[]`, or the implicit catch-all.
struct Entry<'a> {
    /// Position in `audio_tracks[]` (0 for the implicit entry).
    position: usize,
    selector: Selector,
    audio: Option<&'a AudioProfile>,
    out_pid: Option<u16>,
    out_language: Option<&'a str>,
}

/// A layout with its channel count.
type Layout = (&'static str, u32);

/// An output stream before the graph labels are known.
struct Prepared {
    codec: AudioCodec,
    options: Vec<(String, String)>,
    extra: Vec<String>,
    /// Filters in order, without the split.
    chain: Vec<String>,
    /// The layout to split into mono tracks.
    split: Option<Layout>,
}

/// What distinguishes two filter graphs of one source track.
type VariantKey = (u16, String, Option<&'static str>);

struct Variant {
    id: usize,
    pid: u16,
    chain: Vec<String>,
    split: Option<Layout>,
    consumers: usize,
}

/// A job whose graph labels are filled in later.
struct Job {
    prepared: Prepared,
    source: Option<u16>,
    language: Option<String>,
    out_pid: Option<u16>,
    /// `(variant id, slot among the consumers of the variant)`.
    variant: Option<(usize, usize)>,
}

fn encoder_name(codec: AudioCodec) -> Option<&'static str> {
    match codec {
        AudioCodec::Copy => None,
        AudioCodec::Aac => Some("aac"),
        AudioCodec::Mp2 => Some("mp2"),
        AudioCodec::Opus => Some("libopus"),
        AudioCodec::Ac3 => Some("ac3"),
        AudioCodec::Eac3 => Some("eac3"),
        AudioCodec::Alaw => Some("pcm_alaw"),
        AudioCodec::Mulaw => Some("pcm_mulaw"),
    }
}

fn is_g711(codec: AudioCodec) -> bool {
    matches!(codec, AudioCodec::Alaw | AudioCodec::Mulaw)
}

/// Most channels the encoder takes.
fn max_channels(codec: AudioCodec) -> u32 {
    match codec {
        AudioCodec::Mp2 => 2,
        AudioCodec::Ac3 | AudioCodec::Eac3 => 6,
        AudioCodec::Alaw | AudioCodec::Mulaw => 1,
        AudioCodec::Aac | AudioCodec::Opus | AudioCodec::Copy => 8,
    }
}

/// Bitrate range in kbit/s of the encoder.
fn bitrate_range(codec: AudioCodec) -> (u32, u32) {
    match codec {
        AudioCodec::Aac => (16, 512),
        AudioCodec::Mp2 => (32, 384),
        AudioCodec::Opus => (6, 510),
        AudioCodec::Ac3 => (32, 640),
        AudioCodec::Eac3 => (32, 1024),
        AudioCodec::Alaw | AudioCodec::Mulaw | AudioCodec::Copy => (64, 64),
    }
}

/// Sample rates the encoder takes (`None`: any of the configurable ones).
fn sample_rates(codec: AudioCodec) -> Option<&'static [u32]> {
    match codec {
        AudioCodec::Mp2 => Some(&[16000, 22050, 24000, 32000, 44100, 48000]),
        AudioCodec::Ac3 | AudioCodec::Eac3 => Some(&[32000, 44100, 48000]),
        AudioCodec::Opus => Some(&[8000, 16000, 24000, 48000]),
        AudioCodec::Alaw | AudioCodec::Mulaw => Some(&[8000]),
        AudioCodec::Aac | AudioCodec::Copy => None,
    }
}

fn layout_name(l: ChannelLayout) -> Layout {
    match l {
        ChannelLayout::Mono => ("mono", 1),
        ChannelLayout::Stereo => ("stereo", 2),
        ChannelLayout::Surround51 => ("5.1", 6),
        ChannelLayout::Surround71 => ("7.1", 8),
    }
}

/// The standard layout of a channel count, where there is an unambiguous one.
fn layout_for_channels(n: u32) -> Option<Layout> {
    match n {
        1 => Some(("mono", 1)),
        2 => Some(("stereo", 2)),
        6 => Some(("5.1", 6)),
        8 => Some(("7.1", 8)),
        _ => None,
    }
}

fn need_filter(caps: &Capabilities, filter: &'static str) -> Result<(), BuildError> {
    if caps.filters.iter().any(|f| f == filter) {
        Ok(())
    } else {
        Err(BuildError::FilterUnavailable { filter })
    }
}

/// A number for a filter string; it must be finite so no `NaN` or `inf` reaches ffmpeg.
fn number(rendition: &str, value: f64, what: &'static str) -> Result<f64, BuildError> {
    if value.is_finite() {
        Ok(value)
    } else {
        Err(BuildError::AudioUnsupported {
            rendition: rendition.to_owned(),
            what,
            codec: AudioCodec::Copy,
        })
    }
}

/// Plans the audio of every rendition.
#[allow(clippy::too_many_lines)] // jobs, variants, graph and streams in one pass each
pub(super) fn plan(ctx: &Context<'_>) -> Result<AudioPlan, BuildError> {
    let t = ctx.transcoder;
    let entries: Vec<Entry<'_>> = if t.audio_tracks.is_empty() {
        vec![Entry {
            position: 0,
            selector: Selector::All,
            audio: None,
            out_pid: None,
            out_language: None,
        }]
    } else {
        t.audio_tracks
            .iter()
            .enumerate()
            .map(|(position, e)| Entry {
                position,
                selector: Selector::of(e),
                audio: e.audio.as_ref(),
                out_pid: e.out_pid,
                out_language: e.out_language.as_deref(),
            })
            .collect()
    };
    let known = ctx.source.tracks.as_ref().map(|tr| tr.audio.as_slice());
    if known.is_none() && entries.iter().any(|e| e.selector != Selector::All) {
        return Err(BuildError::SourceTracksUnknown {
            what: "selecting audio tracks",
        });
    }

    // The tracks every entry matches, and a check that an out_pid names exactly one stream.
    let mut matched: Vec<Vec<Option<&SourceAudio>>> = Vec::new();
    for e in &entries {
        let list: Vec<Option<&SourceAudio>> = match known {
            None => vec![None],
            Some(tracks) => {
                let found = e.selector.matches(tracks);
                if found.is_empty() && e.selector != Selector::All {
                    return Err(BuildError::AudioTrackNotFound {
                        entry: e.position,
                        selector: e.selector.describe(),
                    });
                }
                found.into_iter().map(Some).collect()
            }
        };
        matched.push(list);
    }

    let mut variants: BTreeMap<VariantKey, Variant> = BTreeMap::new();
    let mut jobs: Vec<Vec<Job>> = Vec::new();
    for rendition in &t.renditions {
        let mut list = Vec::new();
        for (e, sources) in entries.iter().zip(&matched) {
            let base = merge_audio(Some(&t.audio), e.audio);
            let eff = merge_audio(Some(&base), rendition.audio.as_ref());
            for src in sources {
                let prepared = prepare(ctx, &rendition.id, &eff, *src)?;
                let streams = prepared.split.map_or(1, |(_, n)| n as usize) * sources.len();
                if e.out_pid.is_some() && (streams > 1 || known.is_none()) {
                    return Err(BuildError::OutPidAmbiguous { entry: e.position });
                }
                let source = src.map(|s| s.pid);
                let variant = match (
                    source,
                    !prepared.chain.is_empty() || prepared.split.is_some(),
                ) {
                    (Some(pid), true) => {
                        let key = (
                            pid,
                            prepared.chain.join(","),
                            prepared.split.map(|(name, _)| name),
                        );
                        let next = variants.len();
                        let v = variants.entry(key).or_insert_with(|| Variant {
                            id: next,
                            pid,
                            chain: prepared.chain.clone(),
                            split: prepared.split,
                            consumers: 0,
                        });
                        v.consumers += 1;
                        Some((v.id, v.consumers - 1))
                    }
                    _ => None,
                };
                let language = e
                    .out_language
                    .map(str::to_owned)
                    .or_else(|| src.and_then(|s| s.language.clone()));
                list.push(Job {
                    prepared,
                    source,
                    language,
                    out_pid: e.out_pid,
                    variant,
                });
            }
        }
        jobs.push(list);
    }

    // The graph, one chain per variant.
    let mut ordered: Vec<&Variant> = variants.values().collect();
    ordered.sort_by_key(|v| v.id);
    let mut parts = Vec::new();
    if !ordered.is_empty() {
        need_filter(ctx.capabilities, "aformat")?;
    }
    for v in &ordered {
        parts.push(variant_graph(ctx, v)?);
    }
    let graph = (!parts.is_empty()).then(|| parts.join(";"));

    let renditions = jobs
        .into_iter()
        .map(|list| {
            let mut out = Vec::new();
            for job in list {
                let consumers = job
                    .variant
                    .map(|(id, _)| ordered[id].consumers)
                    .unwrap_or_default();
                let copy = job.prepared.codec == AudioCodec::Copy;
                let source_pid = job.source;
                let make = |origin: Origin, options: Vec<(String, String)>| OutAudio {
                    origin,
                    codec: job.prepared.codec,
                    options,
                    extra: job.prepared.extra.clone(),
                    language: job.language.clone(),
                    out_pid: job.out_pid,
                    source_pid: if copy { source_pid } else { None },
                };
                match (job.variant, job.source) {
                    (Some((id, slot)), _) => {
                        let channels = job.prepared.split.map_or(1, |(_, n)| n);
                        for c in 0..channels {
                            let label = label(id, job.prepared.split.map(|_| c), slot, consumers);
                            out.push(make(Origin::Label(label), job.prepared.options.clone()));
                        }
                    }
                    (None, Some(pid)) => out.push(make(Origin::Pid(pid), job.prepared.options)),
                    (None, None) => {
                        let mut options = job.prepared.options;
                        if !job.prepared.chain.is_empty() {
                            options.push(("filter".to_owned(), job.prepared.chain.join(",")));
                        }
                        out.push(make(Origin::AllSource, options));
                    }
                }
            }
            out
        })
        .collect();
    Ok(AudioPlan { graph, renditions })
}

/// The label of one channel (or the whole track) of a variant for one consumer.
fn label(variant: usize, channel: Option<u32>, slot: usize, consumers: usize) -> String {
    let mut s = format!("a{variant}");
    if let Some(c) = channel {
        s.push_str(&format!("c{c}"));
    }
    if consumers > 1 {
        s.push_str(&format!("r{slot}"));
    }
    s
}

/// The filter chain of one variant: filters, the optional split into channels, the fan-out.
fn variant_graph(ctx: &Context<'_>, v: &Variant) -> Result<String, BuildError> {
    let caps = ctx.capabilities;
    let mut text = format!("[0:i:{}]", v.pid);
    let mut chain = v.chain.clone();
    let id = v.id;
    if let Some((layout, channels)) = v.split {
        // One mono stream per channel. `channelsplit` leaves each channel with its own
        // single-position layout (`FL`, `LFE`, ...) that encoders do not take, so every
        // channel is relabelled as `mono` (the signal is not touched).
        need_filter(caps, "channelsplit")?;
        need_filter(caps, "channelmap")?;
        chain.push(format!("channelsplit=channel_layout={layout}"));
        text.push_str(&chain.join(","));
        for c in 0..channels {
            text.push_str(&format!("[s{id}c{c}]"));
        }
        for c in 0..channels {
            text.push_str(&format!(";[s{id}c{c}]channelmap=map=0:channel_layout=mono"));
            if v.consumers > 1 {
                need_filter(caps, "asplit")?;
                text.push_str(&format!(",asplit={}", v.consumers));
                for slot in 0..v.consumers {
                    text.push_str(&format!("[a{id}c{c}r{slot}]"));
                }
            } else {
                text.push_str(&format!("[a{id}c{c}]"));
            }
        }
        return Ok(text);
    }
    text.push_str(&chain.join(","));
    if v.consumers > 1 {
        need_filter(caps, "asplit")?;
        text.push_str(&format!(",asplit={}", v.consumers));
        for slot in 0..v.consumers {
            text.push_str(&format!("[a{id}r{slot}]"));
        }
    } else {
        text.push_str(&format!("[a{id}]"));
    }
    Ok(text)
}

/// Resolves one output stream: encoder, options and filters.
#[allow(clippy::too_many_lines)] // one linear walk over the settings
fn prepare(
    ctx: &Context<'_>,
    rendition: &str,
    eff: &AudioProfile,
    src: Option<&SourceAudio>,
) -> Result<Prepared, BuildError> {
    let codec = eff.codec.unwrap_or(AudioCodec::Aac);
    let Some(encoder) = encoder_name(codec) else {
        // A copy passes the track through: nothing else applies.
        return Ok(Prepared {
            codec,
            options: vec![("c".to_owned(), "copy".to_owned())],
            extra: Vec::new(),
            chain: Vec::new(),
            split: None,
        });
    };
    let caps = ctx.capabilities;
    if !caps.has_encoder(encoder) {
        return Err(BuildError::EncoderUnavailable {
            rendition: rendition.to_owned(),
            encoder,
        });
    }
    let unsupported = |what: &'static str| BuildError::AudioUnsupported {
        rendition: rendition.to_owned(),
        what,
        codec,
    };

    let split = eff.split_channels.unwrap_or(false);
    let source_channels = src.and_then(|s| s.channels);
    // The layout the track has before it is split, or the layout asked for.
    let wanted: Option<Layout> = eff.layout.map(layout_name);
    if split && src.is_none() {
        return Err(BuildError::SourceTracksUnknown {
            what: "split_channels",
        });
    }
    let split_layout = if split {
        let layout = match (wanted, eff.channels.or(source_channels)) {
            (Some(l), _) => l,
            (None, Some(n)) => layout_for_channels(n)
                .ok_or_else(|| unsupported("split_channels for this number of channels"))?,
            (None, None) => {
                return Err(BuildError::SourceTracksUnknown {
                    what: "split_channels (the source track has no channel count)",
                });
            }
        };
        Some(layout)
    } else {
        None
    };

    // Channels the encoder receives.
    let g711 = is_g711(codec);
    let encoder_channels: Option<u32> = if split {
        Some(1)
    } else if g711 {
        if eff.channels.is_some_and(|n| n != 1) || wanted.is_some_and(|(_, n)| n != 1) {
            return Err(unsupported("more than one channel"));
        }
        Some(1)
    } else {
        eff.channels.or(wanted.map(|(_, n)| n)).or(source_channels)
    };
    if let Some(n) = encoder_channels
        && n > max_channels(codec)
    {
        return Err(unsupported("this number of channels"));
    }

    let mut options: Vec<(String, String)> = vec![("c".to_owned(), encoder.to_owned())];
    // Bitrate: configured (checked against the encoder), else 128 kbit/s for stereo and the
    // encoder's own default for anything else; G.711 is fixed.
    if !g711 {
        let rate = match eff.bitrate_kbps {
            Some(r) => {
                let (min, max) = bitrate_range(codec);
                if !(min..=max).contains(&r) {
                    return Err(unsupported("this bitrate"));
                }
                Some(r)
            }
            None => (encoder_channels == Some(2)).then_some(128),
        };
        if let Some(r) = rate {
            options.push(("b".to_owned(), format!("{r}k")));
        }
    }
    // Sample rate: always set, so the output does not depend on the source.
    let rate = eff.sample_rate.unwrap_or(if g711 { 8000 } else { 48000 });
    if sample_rates(codec).is_some_and(|ok| !ok.contains(&rate)) {
        return Err(unsupported("this sample rate"));
    }
    options.push(("ar".to_owned(), rate.to_string()));
    // Channels: a layout goes through `aformat`; a count through `-ac`.
    if !split && wanted.is_none() {
        if let Some(n) = eff.channels {
            options.push(("ac".to_owned(), n.to_string()));
        } else if g711 {
            options.push(("ac".to_owned(), "1".to_owned()));
        }
    }
    // Audio has no parameter lists: every key is plain (the validator refuses the rest).
    let family = gammity_config::extra_args::Family::audio(codec)
        .unwrap_or(gammity_config::extra_args::Family::Aac);
    let resolved = super::resolve_encoder_options(rendition, family, &eff.encoder_options)?;
    options.extend(resolved.plain);

    // Filters: the capture clock, layout (downmix first, so the loudness is measured on what
    // is encoded), volume, loudness.
    let mut chain = Vec::new();
    // An ALSA device runs on its own clock: keep the samples on the wall-clock timeline the
    // video is stamped with (AD-74).
    if ctx.source.capture.is_some() {
        chain.push("aresample=async=1".to_owned());
    }
    if let Some((name, _)) = split_layout.or(wanted) {
        chain.push(format!("aformat=channel_layouts={name}"));
    }
    if let Some(db) = eff.volume_db {
        need_filter(caps, "volume")?;
        chain.push(format!("volume={}dB", number(rendition, db, "volume_db")?));
    } else if let Some(factor) = eff.volume {
        need_filter(caps, "volume")?;
        chain.push(format!("volume={}", number(rendition, factor, "volume")?));
    }
    if let Some(l) = &eff.loudness {
        need_filter(caps, "loudnorm")?;
        chain.push(format!(
            "loudnorm=I={}:TP={}:LRA={}",
            number(rendition, l.target_lufs.unwrap_or(-23.0), "target_lufs")?,
            number(rendition, l.true_peak_db.unwrap_or(-1.0), "true_peak_db")?,
            number(rendition, l.range_lu.unwrap_or(7.0), "range_lu")?,
        ));
    }
    Ok(Prepared {
        codec,
        options,
        extra: eff.extra_args.clone(),
        chain,
        split: split_layout,
    })
}
