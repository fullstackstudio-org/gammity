//! Output drivers (UDP/RTP, HTTP-TS, later HLS, ...) that deliver MPEG-TS from the core.
//!
//! Every driver is an [`OutputFactory`](gammity_core::OutputFactory) built from its
//! `gammity-config` output type; use [`factory_for`] to get the right one for an
//! [`Output`] of the config.
//!
//! - [`UdpOutputFactory`]: UDP or RTP over UDP, unicast or multicast, one chunk per datagram.
//! - [`HttpTsFactory`]: MPEG-TS over HTTP. The output does not listen itself; it registers its
//!   URL path in a [`PlayRegistry`] that the play router of `gammity-api` serves from.
//!
//! Linux is the only target platform. The code compiles on other Unix systems (so development
//! on macOS works) but the socket behaviour that matters in production is only tested on Linux.

pub mod http_ts;
#[allow(unsafe_code)] // Interface lookups (`getifaddrs`, `if_nametoindex`) need libc; see `net`.
mod net;
mod rtp;
#[cfg(any(test, feature = "test-util"))]
pub mod testing;
mod udp;

use std::sync::Arc;

use gammity_config::model::Output;
use gammity_core::OutputFactory;

pub use http_ts::{
    ClientRequest, ClientStream, HttpTsFactory, PlayEndpoint, PlayRegistry, PlayRegistryError,
};
#[cfg(any(test, feature = "test-util"))]
pub use rtp::{RtpHeader, parse_rtp};
pub use udp::{UdpOutputFactory, UdpOutputStats};

/// Errors when building an output factory from configuration.
#[derive(Debug, thiserror::Error)]
pub enum OutputBuildError {
    /// The configuration is not usable for this output type.
    #[error("invalid output configuration: {0}")]
    Invalid(String),
    /// The output type or option is not implemented by this crate (yet).
    #[error("output type `{0}` is not supported by this build")]
    Unsupported(&'static str),
}

/// Builds the output factory for one configured output of stream `stream_id`.
///
/// Supports `udp` (including RTP) and `http_ts`; other output types return
/// [`OutputBuildError::Unsupported`]. HTTP-TS outputs register their path in `play`.
pub fn factory_for(
    stream_id: &str,
    output: &Output,
    play: &PlayRegistry,
) -> Result<Arc<dyn OutputFactory>, OutputBuildError> {
    match output {
        Output::Udp(o) => Ok(Arc::new(UdpOutputFactory::new(o)?)),
        Output::HttpTs(o) => Ok(Arc::new(HttpTsFactory::new(stream_id, o, play.clone())?)),
        other => Err(OutputBuildError::Unsupported(other.kind())),
    }
}
