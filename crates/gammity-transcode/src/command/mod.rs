//! The ffmpeg command builder (task 13.2, AD-33, AD-34, AD-36, AD-59): a pure function from a
//! [`ResolvedTranscoder`], the probed [`Capabilities`] and the [`SourceFacts`] to the argument
//! vector of one ffmpeg process.
//!
//! The process decodes the source once (`-i pipe:0`, a live MPEG-TS on stdin), applies the
//! shared filters (crop, deinterlace), splits once, and runs a filter chain and an encoder per
//! rendition. Every rendition is written as MPEG-TS to its own `unix:<path>` output.
//!
//! This module is pure: no I/O, no process, no clock. It builds an argv vector, never a shell
//! string. Filter graphs are assembled from numbers and enums only: user text (ids, service
//! names, encoder option values) never ends up inside a filter string, and colours are parsed
//! to `0xRRGGBB`. The socket paths of the outputs are parameters (they can be long, the
//! caller owns the directory layout); the builder only checks that they fit a `sockaddr_un`.
//!
//! Scope: software pipelines for video (`libx264`, `libx265`, `mpeg2video`, `libsvtav1`, and
//! `video: "copy"`) and, from task 13.3, audio (`audio`), the explicit track mapping
//! (`mapping`), ancillary tracks and the identity of the service (`metadata`). Task 13.5 adds
//! the hardware graphs ([`Pipeline::Hardware`], module `hw`): decode, deinterlace, crop, scale
//! and encode on the device, with every copy to system memory listed in
//! [`PipelineSummary::sw_hops`]; [`select`] picks the pipeline from the probe. Logos and
//! burn-ins (13.7) extend the per-rendition chain.

mod audio;
mod filters;
mod hw;
mod input;
mod mapping;
mod metadata;
mod output;
mod overlay;
mod video;

use gammity_config::extra_args::{self, Family, Track};
use gammity_config::model::{AudioCodec, Fps, RateControl, Video, VideoCodec};

pub use hw::{
    Candidate, Choice, CpuRendition, DecodeOn, HwDevice, HwFamily, HwPipeline, PipelineSummary,
    SelectError, Selection, SplitDevice, SwHop, candidates, no_gpu_note, select,
};

pub use video::encoder_name as software_encoder;

use crate::probe::Capabilities;
use crate::profile::ResolvedTranscoder;

/// Longest unix socket path that fits `sockaddr_un` on Linux (108 bytes with the terminator).
pub const MAX_SOCKET_PATH: usize = 107;

/// Field order of the source picture.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum FieldOrder {
    /// Not known (not probed, or the stream does not say).
    #[default]
    Unknown,
    /// Frames are progressive.
    Progressive,
    /// Interlaced, top field first.
    Tff,
    /// Interlaced, bottom field first.
    Bff,
}

/// The codec of the source video, as the PMT names it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SourceCodec {
    /// MPEG-1 or MPEG-2 video.
    Mpeg2,
    /// H.264.
    H264,
    /// HEVC.
    Hevc,
    /// Anything else (MPEG-4 part 2, private formats): decoded in software.
    Other,
}

impl SourceCodec {
    /// The name the probe's decode tests use (`mpeg2`, `h264`, `hevc`); `None` for others.
    #[must_use]
    pub fn probe_name(self) -> Option<&'static str> {
        match self {
            Self::Mpeg2 => Some("mpeg2"),
            Self::H264 => Some("h264"),
            Self::Hevc => Some("hevc"),
            Self::Other => None,
        }
    }
}

/// What is known about the source video and the service it belongs to (from the analyzer or an
/// `ffprobe` of the stream). Everything is optional: the builder uses expressions that ffmpeg
/// evaluates at run time where a fact is missing, and uses the facts to simplify the graph, to
/// check the configuration and to keep the identity of the service (AD-63).
#[derive(Debug, Clone, PartialEq, Default)]
pub struct SourceFacts {
    /// Coded width in pixels.
    pub width: Option<u32>,
    /// Coded height in pixels.
    pub height: Option<u32>,
    /// Frame rate.
    pub fps: Option<Fps>,
    /// Sample aspect ratio `(numerator, denominator)`.
    pub sar: Option<(u32, u32)>,
    /// Field order.
    pub field_order: FieldOrder,
    /// Codec of the source video (decides hardware decoding, task 13.5).
    pub video_codec: Option<SourceCodec>,
    /// Program number of the source service. Written to every rendition.
    pub pnr: Option<u16>,
    /// Service name of the source (SDT). Used where an output target has no name of its own.
    pub service_name: Option<String>,
    /// Service provider of the source (SDT). Used where an output target has none.
    pub service_provider: Option<String>,
    /// The elementary streams of the source service. `None` when they are not known: the
    /// builder then maps every audio track with `-map 0:a?`, cannot select tracks, cannot keep
    /// PIDs and cannot split channels.
    pub tracks: Option<SourceTracks>,
    /// The source is a local capture device (AD-74), not a transport stream on stdin: the
    /// input stage reads the V4L2 and ALSA devices, the video is `0:v:0`, the sound (if any)
    /// is input 1.
    pub capture: Option<crate::capture::CaptureSpec>,
}

/// The elementary streams of the source service (from its PMT).
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct SourceTracks {
    /// PID of the video stream.
    pub video_pid: Option<u16>,
    /// The audio tracks in PMT order (the `index` of `audio_tracks[]` counts here).
    pub audio: Vec<SourceAudio>,
    /// Teletext and DVB subtitle tracks.
    pub subtitles: Vec<SourceSubtitle>,
    /// Data tracks (SCTE-35 and other private data), by PID.
    pub data: Vec<u16>,
    /// The data tracks that carry SCTE-35 (a subset of `data`): the PMT says stream type
    /// `0x86` or a `CUEI` registration.
    pub scte35: Vec<u16>,
}

impl SourceTracks {
    /// Every PID the tracks name.
    #[must_use]
    pub fn pids(&self) -> Vec<u16> {
        self.video_pid
            .into_iter()
            .chain(self.audio.iter().map(|a| a.pid))
            .chain(self.subtitles.iter().map(|s| s.pid))
            .chain(self.data.iter().copied())
            .collect()
    }
}

/// One audio track of the source.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SourceAudio {
    /// Elementary PID.
    pub pid: u16,
    /// Language, three lowercase letters (ISO 639-2), if the PMT has one.
    pub language: Option<String>,
    /// Number of channels, if known.
    pub channels: Option<u32>,
}

/// What a subtitle track carries.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SubtitleKind {
    /// Teletext (text, independent of the picture size).
    Teletext,
    /// DVB subtitles (bitmaps placed for the source picture size).
    Dvb,
}

/// One subtitle track of the source.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SourceSubtitle {
    /// Elementary PID.
    pub pid: u16,
    /// Teletext or DVB subtitles.
    pub kind: SubtitleKind,
}

/// The pipeline family the command is built for.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
#[non_exhaustive]
pub enum Pipeline {
    /// Decode, filter and encode on the CPU.
    #[default]
    Software,
    /// Decode, filter and encode on a GPU (task 13.5, AD-60); renditions listed in
    /// [`HwPipeline::cpu_renditions`] are encoded in software in the same process.
    Hardware(HwPipeline),
}

/// Where one rendition is written.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OutputTarget {
    /// The rendition id this target belongs to.
    pub rendition: String,
    /// Path of the unix socket gammity listens on (at most [`MAX_SOCKET_PATH`] bytes).
    pub path: String,
    /// Service name written into the SDT. Default: `<transcoder>-<rendition>`.
    pub service_name: Option<String>,
    /// Service provider written into the SDT. Default: `gammity`.
    pub service_provider: Option<String>,
}

/// Everything the builder needs.
#[derive(Debug, Clone)]
pub struct BuildRequest<'a> {
    /// The transcoder with profile and defaults applied.
    pub transcoder: &'a ResolvedTranscoder,
    /// What this node's ffmpeg can do.
    pub capabilities: &'a Capabilities,
    /// What is known about the source video.
    pub source: &'a SourceFacts,
    /// One target per rendition, in any order.
    pub outputs: &'a [OutputTarget],
    /// The pipeline family.
    pub pipeline: Pipeline,
}

/// One rendition of a built command.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RenditionCommand {
    /// Rendition id.
    pub id: String,
    /// The video encoder (`None` for `video: "copy"`).
    pub encoder: Option<&'static str>,
    /// The output URL (`unix:<path>`).
    pub url: String,
    /// What the builder left out or could not do for this rendition (for the status).
    pub notes: Vec<BuildNote>,
    /// The PIDs of the rendition that carry SCTE-35, whose PMT entry and packets gammity
    /// restores after ffmpeg (ffmpeg writes them as private PES, see
    /// [`BuildNote::Scte35Restored`]).
    pub scte35_pids: Vec<u16>,
    /// The video is encoded as AV1: gammity rewrites ffmpeg's AV1 into the AOM transport
    /// stream format (registration and video descriptor, start codes, `stream_id` 0xBD).
    pub av1: bool,
}

/// Something the builder decided that the operator should be able to see.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BuildNote {
    /// A subtitle track was not copied into the rendition.
    SubtitlesDropped {
        /// PID of the source track (`None` when the source tracks are not known: all of them).
        pid: Option<u16>,
        /// Why.
        reason: &'static str,
    },
    /// The codec has no stream type in MPEG-TS: ffmpeg muxes it as private data that other
    /// software may not recognise.
    PrivateAudio {
        /// The audio codec.
        codec: AudioCodec,
    },
    /// A data track is copied, but ffmpeg's MPEG-TS muxer writes data tracks as private PES
    /// streams (stream type 0x06), not as sections on the stream type of the source. The
    /// bytes arrive, the signalling does not. (SCTE-35 tracks are restored, see
    /// [`BuildNote::Scte35Restored`].)
    DataAsPrivateStream {
        /// PID of the source track (`None` when the source tracks are not known: all of them).
        pid: Option<u16>,
    },
    /// A SCTE-35 track is copied. ffmpeg's MPEG-TS muxer writes it as a private PES stream
    /// (stream type 0x06) without the `CUEI` registration; gammity writes the PMT entry
    /// (0x86, `CUEI`) and the sections of the track again. The cues follow timeline folds but are
    /// not shifted by the encoding delay of the video.
    Scte35Restored {
        /// PID of the track (the same in the source and the rendition).
        pid: u16,
    },
    /// A setting has no equivalent in the hardware encoder and is not passed on.
    Ignored {
        /// The setting, for example `refs`.
        setting: &'static str,
        /// Why.
        reason: &'static str,
    },
    /// An `extra_args` option the encoder does not have is not passed on.
    ExtraArgSkipped {
        /// The option, for example `-rc`.
        option: String,
        /// The encoder that encodes the stream.
        encoder: &'static str,
    },
    /// The rendition is encoded on the CPU although the transcoder runs on a GPU.
    OnCpu {
        /// Why.
        reason: String,
    },
}

/// The argument vector for one ffmpeg process (without the program name).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FfmpegCommand {
    /// The arguments, one item each, in order. Pass them as they are; there is no shell.
    pub args: Vec<String>,
    /// The renditions in output order.
    pub renditions: Vec<RenditionCommand>,
    /// Where the video is decoded and processed (status fields `hw`, `device`, `decoder`,
    /// `sw_hops`).
    pub pipeline: PipelineSummary,
}

/// Why a command cannot be built.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum BuildError {
    /// The transcoder has no rendition.
    #[error("the transcoder has no renditions")]
    NoRenditions,
    /// A rendition has no output target.
    #[error("rendition {rendition:?} has no output target")]
    MissingOutput {
        /// The rendition.
        rendition: String,
    },
    /// An output target is unusable.
    #[error("rendition {rendition:?}: {reason}")]
    InvalidOutput {
        /// The rendition.
        rendition: String,
        /// What is wrong.
        reason: &'static str,
    },
    /// The ffmpeg build of this node lacks the encoder.
    #[error("rendition {rendition:?} needs the encoder {encoder}, which this ffmpeg does not have")]
    EncoderUnavailable {
        /// The rendition.
        rendition: String,
        /// The ffmpeg encoder name.
        encoder: &'static str,
    },
    /// The ffmpeg build of this node lacks a filter.
    #[error("this ffmpeg has no {filter} filter")]
    FilterUnavailable {
        /// The filter name.
        filter: &'static str,
    },
    /// An `extra_args` list does not pass the allow-list (the validator refuses it first).
    #[error("rendition {rendition:?}: extra_args: {message}")]
    ExtraArgs {
        /// The rendition.
        rendition: String,
        /// The first problem.
        message: String,
    },
    /// An `encoder_options` key or value is refused (the validator refuses it first).
    #[error("rendition {rendition:?}: encoder_options.{key}: {reason}")]
    EncoderOption {
        /// The rendition.
        rendition: String,
        /// The key.
        key: String,
        /// Why.
        reason: String,
    },
    /// Open GOPs and a ladder cannot be combined: renditions would not cut at the same points.
    #[error("open_gop cannot be used with more than one encoded rendition")]
    OpenGopInLadder,
    /// A setting does not exist for the codec.
    #[error("rendition {rendition:?}: {what} is not available for {codec:?}")]
    Unsupported {
        /// The rendition.
        rendition: String,
        /// The setting.
        what: &'static str,
        /// The codec.
        codec: VideoCodec,
    },
    /// The rate control mode needs a bitrate.
    #[error("rendition {rendition:?}: rate control {rc:?} needs bitrate_kbps")]
    MissingBitrate {
        /// The rendition.
        rendition: String,
        /// The mode.
        rc: RateControl,
    },
    /// `crf` mode without a `crf`.
    #[error("rendition {rendition:?}: rate control \"crf\" needs crf")]
    MissingCrf {
        /// The rendition.
        rendition: String,
    },
    /// `dar` can only be turned into a pixel aspect ratio when the output size is known.
    #[error("rendition {rendition:?}: dar needs both width and height")]
    DarNeedsSize {
        /// The rendition.
        rendition: String,
    },
    /// A background colour that is not `#rrggbb`.
    #[error("rendition {rendition:?}: {value:?} is not a colour like #rrggbb")]
    InvalidColor {
        /// The rendition.
        rendition: String,
        /// The value.
        value: String,
    },
    /// A ratio that is not `N:D`.
    #[error("rendition {rendition:?}: {value:?} is not a ratio like 16:9")]
    InvalidRatio {
        /// The rendition.
        rendition: String,
        /// The value.
        value: String,
    },
    /// A preset the encoder cannot map.
    #[error("rendition {rendition:?}: the preset {preset:?} does not apply to {codec:?}")]
    InvalidPreset {
        /// The rendition.
        rendition: String,
        /// The preset.
        preset: String,
        /// The codec.
        codec: VideoCodec,
    },
    /// This ffmpeg cannot write AV1 into MPEG-TS (AD-64).
    #[error("this ffmpeg cannot carry AV1 in MPEG-TS")]
    Av1NotCarried,
    /// The crop does not fit.
    #[error("crop: {0}")]
    InvalidCrop(&'static str),
    /// A setting needs to know the source tracks (`SourceFacts::tracks`).
    #[error("{what} needs the source tracks to be known")]
    SourceTracksUnknown {
        /// The setting.
        what: &'static str,
    },
    /// An `audio_tracks[]` entry selects a track the source does not have.
    #[error("audio_tracks[{entry}] selects {selector}, which the source does not have")]
    AudioTrackNotFound {
        /// Position in `audio_tracks[]`.
        entry: usize,
        /// What it asked for, for example `pid 258`.
        selector: String,
    },
    /// An audio setting does not exist for the codec, or the combination cannot work.
    #[error("rendition {rendition:?}: {what} is not available for audio codec {codec:?}")]
    AudioUnsupported {
        /// The rendition.
        rendition: String,
        /// The setting.
        what: &'static str,
        /// The codec.
        codec: AudioCodec,
    },
    /// An `out_pid` on an entry that produces more than one output stream.
    #[error("audio_tracks[{entry}] has an out_pid but produces more than one stream")]
    OutPidAmbiguous {
        /// Position in `audio_tracks[]`.
        entry: usize,
    },
    /// A hardware pipeline without a rendition the device encodes.
    #[error("the hardware pipeline has no rendition to encode on the device")]
    NoDeviceRendition,
    /// A split ladder on a family other than NVIDIA, or a second device that is the first one.
    #[error("a split ladder needs two different NVIDIA devices")]
    BadSplit,
    /// The device handle does not fit the family (an index for VAAPI, a node for NVIDIA).
    #[error("the device does not fit the {family} pipeline")]
    DeviceMismatch {
        /// The family.
        family: &'static str,
    },
    /// Two streams of one rendition would get the same PID.
    #[error("rendition {rendition:?}: PID {pid} is used by more than one stream")]
    PidConflict {
        /// The rendition.
        rendition: String,
        /// The PID.
        pid: u16,
    },
    /// The overlays cannot be planned (task 13.7).
    #[error("overlays: {0}")]
    Overlay(#[from] crate::overlay::plan::OverlayError),
    /// The filter graph has a shape the overlay stage does not know (a bug).
    #[error("overlays: {0}")]
    OverlayGraph(&'static str),
}

/// The operator's `extra_args` of one output stream, resolved for the encoder that encodes it.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct Extra {
    /// Options written as they are, with the stream specifier: `["-bf:v", "0"]`.
    pub args: Vec<String>,
    /// Items of the encoder's parameter list, merged into gammity's own by key.
    pub params: Vec<(String, String)>,
    /// A `-flags` value, merged into gammity's own `-flags`.
    pub flags: Option<String>,
    /// Options left out because the encoder does not have them.
    pub notes: Vec<BuildNote>,
}

impl Extra {
    /// Adds the arguments after gammity's own `args` of the stream: `-flags` joins gammity's
    /// `-flags<scope>` value (ffmpeg keeps only the last occurrence of an option), everything
    /// else follows, so it can override what gammity set.
    pub(crate) fn apply(&self, args: &mut Vec<String>, scope: &str) {
        if let Some(flags) = &self.flags {
            let name = format!("-flags{scope}");
            match args.iter().position(|a| *a == name) {
                Some(at) if at + 1 < args.len() => args[at + 1].push_str(flags),
                _ => {
                    args.push(name);
                    args.push(flags.clone());
                }
            }
        }
        args.extend(self.args.iter().cloned());
    }
}

/// The `encoder_options` of a stream, resolved for the encoder that encodes it.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct EncoderOptions {
    /// Plain options, written as `-<key><scope> <value>`.
    pub plain: Vec<(String, String)>,
    /// Items of the encoder's parameter list, merged into gammity's own by key.
    pub params: Vec<(String, String)>,
    /// Parameter lists of another encoder, left out.
    pub notes: Vec<BuildNote>,
}

/// Resolves `encoder_options` for the encoder `family`. The keys are checked again (the
/// validator refuses them first), so no program, container or file option reaches ffmpeg.
pub(crate) fn resolve_encoder_options(
    rendition: &str,
    family: Family,
    options: &std::collections::BTreeMap<String, String>,
) -> Result<EncoderOptions, BuildError> {
    let mut out = EncoderOptions::default();
    let refuse = |key: &str, reason: String| BuildError::EncoderOption {
        rendition: rendition.to_owned(),
        key: key.to_owned(),
        reason,
    };
    for (key, value) in options {
        if let Some(list) = extra_args::param_list_named(key) {
            let own = match list {
                extra_args::ParamList::X264 => Family::X264,
                extra_args::ParamList::X265 => Family::X265,
                extra_args::ParamList::Svtav1 => Family::Svtav1,
            };
            if own != family {
                out.notes.push(BuildNote::ExtraArgSkipped {
                    option: format!("encoder_options.{key}"),
                    encoder: family.label(),
                });
                continue;
            }
            out.params = extra_args::check_param_list(list, value)
                .map_err(|what| refuse(key, format!("the value {what}")))?;
            continue;
        }
        if let Some(why) = extra_args::encoder_option_refused(key) {
            return Err(refuse(key, format!("it {why}")));
        }
        if let Some(why) = extra_args::unsafe_value_plain(value) {
            return Err(refuse(key, format!("the value {why}")));
        }
        out.plain.push((key.clone(), value.clone()));
    }
    Ok(out)
}

/// Resolves the `extra_args` of a stream (`track`) for the encoder `family`, with the stream
/// specifier `scope` (`:v`, `:a:0`). The list is read with the arity of the allow-list again,
/// so nothing that did not pass it reaches ffmpeg; options the encoder does not have are left
/// out with a note (a GPU transcoder can fall back to the CPU encoder).
pub(crate) fn resolve_extra(
    rendition: &str,
    track: Track,
    family: Family,
    list: &[String],
    scope: &str,
) -> Result<Extra, BuildError> {
    let mut extra = Extra::default();
    if list.is_empty() {
        return Ok(extra);
    }
    let parsed = extra_args::parse(track, list).map_err(|problems| BuildError::ExtraArgs {
        rendition: rendition.to_owned(),
        message: problems
            .first()
            .map_or_else(String::new, |p| p.message.clone()),
    })?;
    for a in parsed {
        if !a.applies(family) {
            extra.notes.push(BuildNote::ExtraArgSkipped {
                option: format!("-{}", a.name),
                encoder: family.label(),
            });
            continue;
        }
        if a.param_list().is_some() {
            extra.params = a.params;
            continue;
        }
        match (a.name, a.value) {
            ("flags", Some(value)) => extra.flags = Some(value),
            (name, value) => {
                extra.args.push(format!("-{name}{scope}"));
                extra.args.extend(value);
            }
        }
    }
    Ok(extra)
}

/// Builds the argument vector.
///
/// # Errors
/// [`BuildError`] for configurations that cannot work: a missing encoder or filter, settings
/// the codec does not have, an unusable output target or a ladder with open GOPs.
pub fn build(req: &BuildRequest<'_>) -> Result<FfmpegCommand, BuildError> {
    build_with(req, None)
}

/// [`build`] with the overlays of task 13.7: the logos and burn-in planes `overlays` plans go
/// into the filter graph (see [`crate::overlay`]). Without a plan the logo and burn-in settings
/// of the transcoder are not applied.
///
/// # Errors
/// [`BuildError`], as [`build`]; an overlay plan that does not fit the graph is an error too.
pub fn build_with(
    req: &BuildRequest<'_>,
    overlays: Option<&crate::overlay::plan::OverlayPlan>,
) -> Result<FfmpegCommand, BuildError> {
    let t = req.transcoder;
    if t.renditions.is_empty() {
        return Err(BuildError::NoRenditions);
    }
    let encoded = t
        .renditions
        .iter()
        .filter(|r| matches!(r.video, Video::Encode(_)))
        .count();
    if t.open_gop && encoded > 1 {
        return Err(BuildError::OpenGopInLadder);
    }
    let targets = output::resolve_targets(t, req.outputs)?;

    // The video: a graph and one encoder per encoded rendition, on the CPU or on a device.
    let video_part = match &req.pipeline {
        Pipeline::Software => software_video(req)?,
        Pipeline::Hardware(hw) => hw::video(req, hw)?,
    };
    let plans = video_part.plans;
    let mut video_part_summary = video_part.summary;
    // Logos and burn-in planes (task 13.7).
    let mut graph = video_part.graph;
    let mut logo_inputs: Vec<String> = Vec::new();
    if let (Some(overlays), Some(g)) = (overlays, graph.as_deref())
        && !overlays.is_empty()
    {
        let applied = overlay::apply(g, overlays, req)?;
        graph = Some(applied.graph);
        logo_inputs = applied.inputs;
        video_part_summary.sw_hops.extend(applied.hops);
    }

    // Audio is planned for all renditions at once: a source track that needs filters (volume,
    // loudness, layout, channel split) is filtered once and fanned out to the renditions.
    let mut audio = audio::plan(&audio::Context {
        transcoder: t,
        capabilities: req.capabilities,
        source: req.source,
    })?;
    // A capture input without an ALSA device has no audio to map (there is no input 1).
    let capture = req.source.capture.as_ref();
    if capture.is_some_and(|c| c.audio_device.is_none()) {
        audio.graph = None;
        for tracks in &mut audio.renditions {
            tracks.clear();
        }
    }

    let plane_pids: Vec<u16> = overlays
        .map(|o| o.planes().map(|(_, p)| p.pid).collect())
        .unwrap_or_default();
    let mut args = match capture {
        Some(capture) => capture.input_args(&video_part.input),
        None => input::args(&video_part.input),
    };
    if let (Some((w, h)), None) = (overlays.and_then(|o| o.canvas()), capture) {
        // The canvas the plane streams (DVB subtitles of the input) are drawn on: ffmpeg
        // would otherwise take the size of the source video and scale the planes to it. It
        // is an input option, so it goes in front of `-f mpegts -i pipe:0`.
        let at = args.len() - 4;
        args.splice(at..at, ["-canvas_size".to_owned(), format!("{w}x{h}")]);
    }
    args.extend(logo_inputs);
    if let Some(graph) = graph {
        args.push("-filter_complex".into());
        args.push(graph);
    }
    if let Some(graph) = &audio.graph {
        args.push("-filter_complex".into());
        args.push(graph.clone());
    }
    let mut renditions = Vec::new();
    for ((rendition, plan), tracks) in t.renditions.iter().zip(&plans).zip(&audio.renditions) {
        let target = &targets[&rendition.id];
        let mut video_args = Vec::new();
        match plan {
            Some(plan) => {
                video_args.push("-map".into());
                video_args.push(format!("[v{}]", plan.ordinal));
                video_args.extend(plan.args.iter().cloned());
            }
            None => video_args.extend(["-map", "0:v:0", "-c:v", "copy"].map(String::from)),
        }
        let streams = mapping::assemble(&mapping::Rendition {
            id: &rendition.id,
            transcoder: t,
            source: req.source,
            video_args,
            video_copy: plan.is_none(),
            frame_size_changes: mapping::changes_frame_size(t, &rendition.video, req.source),
            audio: tracks,
            audio_input: if capture.is_some() {
                crate::capture::CaptureSpec::AUDIO_INPUT
            } else {
                0
            },
            exclude: &plane_pids,
        })?;
        args.extend(streams.args);
        let scte35_pids = streams.scte35_pids;
        args.extend(output::muxer(
            &t.id,
            &rendition.id,
            target,
            &metadata::Identity {
                facts: req.source,
                pmt_start_pid: streams.pmt_start_pid,
            },
        ));
        let url = output::url(target);
        args.push(url.clone());
        let mut notes = plan.as_ref().map(|p| p.notes.clone()).unwrap_or_default();
        notes.extend(streams.notes);
        renditions.push(RenditionCommand {
            id: rendition.id.clone(),
            encoder: plan.as_ref().map(|p| p.encoder),
            url,
            notes,
            scte35_pids,
            av1: matches!(&rendition.video, Video::Encode(v) if v.codec == VideoCodec::Av1),
        });
    }
    Ok(FfmpegCommand {
        args,
        renditions,
        pipeline: video_part_summary,
    })
}

/// The video part of a command: options before the input, the filter graph, and one plan per
/// rendition (`None` for `video: "copy"`).
pub(in crate::command) struct VideoPart {
    /// Options that go before `-i` (device creation, hardware decoding).
    pub input: Vec<String>,
    /// The `-filter_complex` value of the video, if anything is encoded.
    pub graph: Option<String>,
    /// One entry per rendition, in config order.
    pub plans: Vec<Option<video::EncodePlan>>,
    /// What the status shows about the pipeline.
    pub summary: PipelineSummary,
}

/// Decode, filter and encode on the CPU (task 13.2).
fn software_video(req: &BuildRequest<'_>) -> Result<VideoPart, BuildError> {
    let t = req.transcoder;
    // The shared part of the graph, then one chain and one encoder per encoded rendition.
    let shared = filters::shared_chain(t, req.capabilities, req.source)?;
    let ctx = video::Context {
        transcoder: t,
        capabilities: req.capabilities,
        source: req.source,
        shared: &shared,
    };
    let mut plans = Vec::new();
    let mut ordinal = 0_usize;
    for rendition in &t.renditions {
        match &rendition.video {
            Video::Copy(_) => plans.push(None),
            Video::Encode(v) => {
                plans.push(Some(video::plan(&ctx, &rendition.id, v, ordinal)?));
                ordinal += 1;
            }
        }
    }
    let chains: Vec<&[String]> = plans.iter().flatten().map(|p| p.chain.as_slice()).collect();
    let graph = filters::graph(&shared, &chains);
    Ok(VideoPart {
        input: Vec::new(),
        graph,
        plans,
        summary: PipelineSummary::software(),
    })
}
