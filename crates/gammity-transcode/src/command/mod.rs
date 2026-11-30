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
//! Scope of this package: software pipelines for video (`libx264`, `libx265`, `mpeg2video`,
//! `libsvtav1`, and `video: "copy"`). Hardware graphs (13.5) add a variant to [`Pipeline`];
//! audio encoding, track mapping and ancillary tracks (13.3) replace the placeholder in
//! `output`; logos and burn-ins (13.7) extend the per-rendition chain.

mod filters;
mod input;
mod output;
mod video;

use gammity_config::model::{Fps, RateControl, Video, VideoCodec};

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

/// What is known about the source video (from the analyzer or an `ffprobe` of the stream).
/// Everything is optional: the builder uses expressions that ffmpeg evaluates at run time where
/// a fact is missing, and uses the facts to simplify the graph or to check the configuration.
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
}

/// The pipeline family the command is built for. Hardware families arrive with 13.5.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
#[non_exhaustive]
pub enum Pipeline {
    /// Decode, filter and encode on the CPU.
    #[default]
    Software,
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
#[derive(Debug, Clone, Copy)]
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
}

/// The argument vector for one ffmpeg process (without the program name).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FfmpegCommand {
    /// The arguments, one item each, in order. Pass them as they are; there is no shell.
    pub args: Vec<String>,
    /// The renditions in output order.
    pub renditions: Vec<RenditionCommand>,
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
}

/// Builds the argument vector.
///
/// # Errors
/// [`BuildError`] for configurations that cannot work: a missing encoder or filter, settings
/// the codec does not have, an unusable output target or a ladder with open GOPs.
pub fn build(req: &BuildRequest<'_>) -> Result<FfmpegCommand, BuildError> {
    let t = req.transcoder;
    let Pipeline::Software = req.pipeline;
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

    let mut args = input::args();
    let chains: Vec<&[String]> = plans.iter().flatten().map(|p| p.chain.as_slice()).collect();
    if let Some(graph) = filters::graph(&shared, &chains) {
        args.push("-filter_complex".into());
        args.push(graph);
    }
    let mut renditions = Vec::new();
    for (rendition, plan) in t.renditions.iter().zip(&plans) {
        let target = &targets[&rendition.id];
        match plan {
            Some(plan) => {
                args.push("-map".into());
                args.push(format!("[v{}]", plan.ordinal));
                args.extend(plan.args.iter().cloned());
            }
            None => args.extend(["-map", "0:v:0", "-c:v", "copy"].map(String::from)),
        }
        args.extend(output::audio_placeholder());
        args.extend(output::muxer(&t.id, &rendition.id, target));
        let url = output::url(target);
        args.push(url.clone());
        renditions.push(RenditionCommand {
            id: rendition.id.clone(),
            encoder: plan.as_ref().map(|p| p.encoder),
            url,
        });
    }
    Ok(FfmpegCommand { args, renditions })
}
