//! The fallback of a stream: what it sends when every input has failed.
//!
//! `settings.failover.fallback` sets one for every stream; `streams[].backup.fallback`
//! overrides it per stream (or opts out with `"none"`). A stream whose last input is already a
//! fallback of its own (an `image` input, or a looping `file` input behind another input)
//! keeps that one. The runtime appends the fallback in force as the stream's last input (the
//! lowest priority); it is never written into the config. See [`crate::fallback`].

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use super::defaults as d;
use super::link::LinkPull;

/// A fallback: a picture, a looping clip, another stream of this server, or a stream of a
/// cluster node or linked server.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum Fallback {
    /// No fallback. On a stream: do not use `settings.failover.fallback`.
    None,
    /// A still picture (PNG or JPEG) with an optional line of text, like an `image` input.
    Image(FallbackImage),
    /// A transport stream file played in a loop, like a `file` input with `loop: true`.
    File(FallbackFile),
    /// The output of another stream of this server (its id), like a `stream` input.
    Stream(String),
    /// A stream of a cluster node or a linked server, pulled over the gammity link, like a
    /// `gammity` input.
    Gammity(FallbackGammity),
}

impl Fallback {
    /// The `snake_case` name of the variant.
    #[must_use]
    pub fn kind(&self) -> &'static str {
        match self {
            Self::None => "none",
            Self::Image(_) => "image",
            Self::File(_) => "file",
            Self::Stream(_) => "stream",
            Self::Gammity(_) => "gammity",
        }
    }
}

/// A picture as fallback. Exactly one of `path` and `url` is required.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct FallbackImage {
    /// Absolute path of a PNG or JPEG file (for example one of the media library).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub path: Option<String>,
    /// `http://` or `https://` URL of a PNG or JPEG picture, fetched when the input starts.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
    /// One line of text drawn over the bottom of the picture, for example "No signal".
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub text: Option<String>,
}

/// A clip as fallback.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct FallbackFile {
    /// Absolute path of the TS file (for example one of the media library).
    pub path: String,
    /// Start over at the end of the file. A fallback has to keep going, so it must be on.
    #[serde(
        rename = "loop",
        default = "d::yes::get",
        skip_serializing_if = "d::yes::is"
    )]
    #[schemars(transform = d::yes::schema)]
    pub looped: bool,
}

/// A stream of another server as fallback: the fields of a `gammity` input that name it.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct FallbackGammity {
    /// The upstreams (ids of `link.upstreams`) or, in a cluster, the nodes or groups that
    /// provide the stream, best first.
    #[schemars(length(min = 1))]
    pub from: Vec<String>,
    /// The id of the stream there.
    pub stream: String,
    /// Inside a cluster: pull only from a node that runs this stage of the stream (`ingest`,
    /// `transcode`, `local`), or from any node that has it (`any`, the default).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stage: Option<String>,
    /// How the transport stream is pulled: `http`, `srt` or `auto` (the default).
    #[serde(default, skip_serializing_if = "d::is_default")]
    #[schemars(transform = d::default_schema::<LinkPull>)]
    pub transport: LinkPull,
    /// SRT latency in milliseconds (only for the SRT transport).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(range(min = 20, max = 10_000))]
    pub latency_ms: Option<u32>,
}
