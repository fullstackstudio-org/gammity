//! ffmpeg transcoding for gammity (AD-33..AD-36, AD-59..AD-64).
//!
//! All transcoding runs in ffmpeg worker processes; nothing is decoded or encoded in-process.
//! This crate holds what that needs, one task at a time: the capability [`probe`] that knows what
//! this node's ffmpeg and devices can really do, and the [`profile`] resolution that turns a
//! `transcoders[]` entry plus its `transcode_profiles[]` entry into concrete settings, and the
//! [`command`] builder that turns the result into an ffmpeg argument vector. The process
//! supervision comes in a later package.
//!
//! Without ffmpeg nothing here fails: the probe reports that ffmpeg is missing, and a transcoder
//! is `unavailable` while everything else keeps running.

pub mod command;
pub mod probe;
pub mod profile;

pub use command::{
    BuildError, BuildNote, BuildRequest, FfmpegCommand, FieldOrder, OutputTarget, Pipeline,
    RenditionCommand, SourceAudio, SourceFacts, SourceSubtitle, SourceTracks, SubtitleKind, build,
};
pub use probe::{
    Av1TsMux, Av1TsStatus, Capabilities, CodecEntry, CodecKind, EncodeTest, EncoderFamily,
    FfmpegInfo, GpuDevice, GpuVendor, ProbeCache, ProbeOptions, probe,
};
pub use profile::{DeviceSelector, Gop, ResolveError, ResolvedTranscoder, resolve};
