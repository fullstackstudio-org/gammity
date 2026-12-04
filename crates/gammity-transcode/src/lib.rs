//! ffmpeg transcoding for gammity (AD-33..AD-36, AD-59..AD-64).
//!
//! All transcoding runs in ffmpeg worker processes; nothing is decoded or encoded in-process.
//! This crate holds what that needs, one task at a time: the capability [`probe`] that knows what
//! this node's ffmpeg and devices can really do, and the [`profile`] resolution that turns a
//! `transcoders[]` entry plus its `transcode_profiles[]` entry into concrete settings, and the
//! [`command`] builder that turns the result into an ffmpeg argument vector, and the
//! [`manager`] that runs one supervised ffmpeg [`worker`] per transcoder and publishes its
//! renditions for the `transcode` [`source`].
//!
//! Without ffmpeg nothing here fails: the probe reports that ffmpeg is missing, and a transcoder
//! is `unavailable` while everything else keeps running.

mod av1ts;
pub mod capture;
pub mod command;
pub mod fallback;
pub mod gpu;
pub mod manager;
mod mark;
pub mod normalize;
pub mod overlay;
pub mod probe;
pub mod profile;
pub mod report;
mod scte35;
pub mod source;
pub mod stats;
pub mod testing;
pub mod worker;

pub use command::{
    BuildError, BuildNote, BuildRequest, Candidate, Choice, CpuRendition, DecodeOn, FfmpegCommand,
    FieldOrder, HwDevice, HwFamily, HwPipeline, OutputTarget, Pipeline, PipelineSummary,
    RenditionCommand, SelectError, Selection, SourceAudio, SourceCodec, SourceFacts,
    SourceSubtitle, SourceTracks, SplitDevice, SubtitleKind, SwHop, build, build_with, candidates,
    select,
};
pub use gpu::{
    FaultKind, GpuHold, GpuManager, GpuStatus, GpuUsage, PlaceError, Placement, Reservation,
    UsageSources, classify_failure,
};
pub use manager::{
    BurnTextError, ManagerOptions, RenditionLease, SubscribeError, Timing, TranscoderManager,
    socket_base,
};
pub use probe::{
    Av1TsMux, Av1TsStatus, Capabilities, CodecEntry, CodecKind, ComponentOptions, DeviceTest,
    DeviceTestKind, EncodeTest, EncoderFamily, FfmpegInfo, GpuDevice, GpuVendor, OptionProbe,
    ProbeCache, ProbeOptions, probe,
};
pub use profile::{DeviceSelector, Gop, ResolveError, ResolvedTranscoder, resolve};
pub use source::{SourceLookup, SourceView, TranscodeSourceFactory, facts_from_psi};
pub use stats::{TranscoderState, TranscoderStatus};
pub use worker::{FfmpegLauncher, Launcher};
