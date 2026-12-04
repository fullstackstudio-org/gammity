//! Input drivers (UDP, RTP, HTTP-TS, HLS, SRT, RTSP, RTMP, file) that feed aligned MPEG-TS into the core.
//!
//! Every driver is a [`gammity_core::SourceFactory`] built from its `gammity-config` input
//! type; use [`factory_for`] to get the right one for an [`Input`]. The factories normalise
//! their [`SourceKey`](gammity_core::SourceKey), so two inputs that point at the same
//! socket/URL/file with the same processing share one running source.
//!
//! Hot-path rules (see the data path in the plan): reads go into a 64 KiB `BytesMut` slab that
//! is split into `Bytes` per datagram or read, so there is one allocation per slab and none
//! per packet. Aligned runs are published as zero-copy slices of those buffers.
//!
//! Linux is the only target platform. The code compiles on other Unix systems (so development
//! on macOS works) but the socket behaviour that matters in production is only tested on Linux.

/// Logs at `warn` while the source is on air and at `debug` otherwise: a standby input stays
/// out of the log about its own trouble (the API and the metrics still show it).
macro_rules! warn_on_air {
    ($ctx:expr, $($arg:tt)+) => {
        if $ctx.on_air() {
            tracing::warn!($($arg)+);
        } else {
            tracing::debug!($($arg)+);
        }
    };
}

/// Like `warn_on_air!`, for `info`.
macro_rules! info_on_air {
    ($ctx:expr, $($arg:tt)+) => {
        if $ctx.on_air() {
            tracing::info!($($arg)+);
        } else {
            tracing::debug!($($arg)+);
        }
    };
}

mod fetch;
mod file;
mod hls;
mod hls_playlist;
mod http_ts;
mod image;
#[allow(unsafe_code)] // Interface lookups and `recvmmsg` need libc; see `net`.
mod net;
mod pcap;
mod resolve;
mod rist;
pub mod rtmp;
mod rtp;
mod rtsp;
mod srt;
mod udp;

use std::sync::Arc;

use gammity_config::model::Input;
use gammity_core::SourceFactory;
use gammity_core::stats::Counter;
use gammity_ts::aligner::TsAligner;

pub use file::{FileFactory, FileStats};
pub use hls::{HlsFactory, HlsStats, MAX_PLAYLIST_BYTES, MAX_SEGMENT_BYTES};
pub use http_ts::{HttpFactory, HttpStats, TsBodyReader};
pub use image::{
    ImageFactory, ImageStats, LOOP_SECONDS, LoopFileFactory, MAX_PICTURE_BYTES, RenderedLoop,
    fetch_picture_bytes, find_ffmpeg, is_png_or_jpeg,
};
pub use net::{NetInterface, list_interfaces};
pub use pcap::{PcapFactory, PcapStats};
pub use rist::{RistFactory, RistInputStats};
pub use rtmp::{
    RtmpCallerFactory, RtmpCallerStats, RtmpFactory, RtmpRegistry, RtmpServer, RtmpServerConfig,
    RtmpServerListener,
};
pub use rtp::RtpStats;
pub use rtsp::{RtspFactory, RtspStats, RtspTrackStats};
pub use srt::{PublishAccess, SrtFactory, SrtStats};
pub use udp::{UdpFactory, UdpStats};

/// Size of the receive slab: one allocation serves many reads.
pub(crate) const SLAB_SIZE: usize = 64 * 1024;

/// A hasher for secret values that go into a [`gammity_core::SourceKey`] as an identity
/// token (passphrases, headers).
///
/// It is SipHash keyed with random bytes drawn once per process, so the token is stable for
/// the life of the process (equal secrets give equal keys, which sources are shared by) but
/// reveals nothing about the secret: unlike an unkeyed hash it cannot be brute-forced
/// offline from a log line.
pub(crate) fn secret_hasher() -> std::hash::DefaultHasher {
    use std::hash::{BuildHasher, RandomState};
    use std::sync::OnceLock;
    static STATE: OnceLock<RandomState> = OnceLock::new();
    STATE.get_or_init(RandomState::new).build_hasher()
}

/// Errors when building a source factory from configuration.
#[derive(Debug, thiserror::Error)]
pub enum InputError {
    /// The configuration is not usable for this input type.
    #[error("invalid input configuration: {0}")]
    Invalid(String),
    /// The input type is not implemented by this crate (yet).
    #[error("input type `{0}` is not supported by this build")]
    Unsupported(&'static str),
}

/// Builds the source factory for input `input` of stream `stream`, like [`factory_for`];
/// SRT listener inputs get `gate` to decide about publishers ([`PublishAccess`]), and inputs
/// with `resolve` ask `resolve` for their address before they connect (`input.resolve`).
pub fn factory_for_stream(
    stream: &str,
    input: &Input,
    gate: &gammity_core::AccessGate,
    resolve: &gammity_core::ResolveGate,
) -> Result<Arc<dyn SourceFactory>, InputError> {
    if input.resolve().is_some() {
        return bound_factory(stream, input, resolve, false);
    }
    match input {
        Input::Srt(i) if i.mode == gammity_config::model::SrtMode::Listener => Ok(Arc::new(
            SrtFactory::new(i)?.with_publish_access(PublishAccess {
                stream: gammity_core::StreamId::new(stream),
                input: i.id.clone(),
                gate: gate.clone(),
            }),
        )),
        Input::Rist(i) => Ok(Arc::new(RistFactory::new(i)?.with_publish_access(
            PublishAccess {
                stream: gammity_core::StreamId::new(stream),
                input: i.id.clone(),
                gate: gate.clone(),
            },
        ))),
        other => factory_for(other),
    }
}

/// Builds the factory of a source that feeds a stable group (`stable.redundant`): like
/// [`factory_for_stream`], but the driver runs in stable mode (it delivers as fast as it
/// fetches and leaves pacing and continuity to the stable source) even when the input has no
/// `stable` block of its own.
pub fn stable_member_factory(
    stream: &str,
    input: &Input,
    gate: &gammity_core::AccessGate,
    resolve: &gammity_core::ResolveGate,
) -> Result<Arc<dyn SourceFactory>, InputError> {
    let mut input = input.clone();
    match &mut input {
        Input::Hls(i) => {
            i.stable
                .get_or_insert_with(Default::default)
                .redundant
                .clear();
        }
        Input::Http(i) => {
            i.stable
                .get_or_insert_with(Default::default)
                .redundant
                .clear();
        }
        Input::Udp(_) | Input::Srt(_) => {}
        other => {
            return Err(InputError::Invalid(format!(
                "a {} input cannot be merged",
                other.kind()
            )));
        }
    }
    factory_for_stream(stream, &input, gate, resolve)
}

/// The factory of `POST /inputs/probe`: like [`factory_for`], and an input with `resolve`
/// asks `resolve` for its address with the reason `probe` (skipping the cache).
pub fn probe_factory(
    stream: &str,
    input: &Input,
    resolve: &gammity_core::ResolveGate,
) -> Result<Arc<dyn SourceFactory>, InputError> {
    if input.resolve().is_some() {
        return bound_factory(stream, input, resolve, true);
    }
    factory_for(input)
}

/// The factory of an input with `resolve` (`input.resolve`, docs/hooks.md).
fn bound_factory(
    stream: &str,
    input: &Input,
    gate: &gammity_core::ResolveGate,
    probe: bool,
) -> Result<Arc<dyn SourceFactory>, InputError> {
    use gammity_core::ResolveKind;
    let Some(r) = input.resolve() else {
        return factory_for(input);
    };
    let bind = |kind: ResolveKind, url: &str| {
        let binding = resolve::Binding::new(gate, stream, input.id(), r, kind, url);
        if probe { binding.for_probe() } else { binding }
    };
    match input {
        Input::Http(i) => Ok(Arc::new(
            HttpFactory::new(i)?.bind(bind(ResolveKind::Http, &i.url)),
        )),
        Input::Hls(i) => Ok(Arc::new(
            HlsFactory::new(i)?.bind(bind(ResolveKind::Hls, &i.url)),
        )),
        Input::Rtsp(i) => Ok(Arc::new(
            RtspFactory::new(i)?.bind(bind(ResolveKind::Rtsp, &i.url)),
        )),
        Input::Rtmp(i) if i.mode == gammity_config::model::RtmpMode::Caller => {
            let url = i.url.clone().unwrap_or_default();
            Ok(Arc::new(
                RtmpCallerFactory::new(i)?.bind(bind(ResolveKind::Rtmp, &url)),
            ))
        }
        Input::Srt(i) if i.mode == gammity_config::model::SrtMode::Caller => {
            let host = i.host.as_deref().unwrap_or("");
            let host = if host.contains(':') && !host.starts_with('[') {
                format!("[{host}]")
            } else {
                host.to_owned()
            };
            let url = format!("srt://{host}:{}", i.port);
            Ok(Arc::new(
                SrtFactory::new(i)?.bind(bind(ResolveKind::Srt, &url)),
            ))
        }
        // Validation refuses `resolve` on listener inputs; never let one through.
        Input::Rtmp(_) | Input::Srt(_) => Err(InputError::Invalid(
            "`resolve` needs an input in caller mode".into(),
        )),
        other => Err(InputError::Invalid(format!(
            "`resolve` is not supported on a {} input",
            other.kind()
        ))),
    }
}

/// Builds the source factory for a configured input.
///
/// Supports `udp` (including RTP), `http`, `hls`, `srt`, `rist`, `rtsp`, `rtmp` in caller mode, `file` and `pcap`; other input types return
/// [`InputError::Unsupported`].
pub fn factory_for(input: &Input) -> Result<Arc<dyn SourceFactory>, InputError> {
    match input {
        Input::Udp(i) => Ok(Arc::new(UdpFactory::new(i)?)),
        Input::Http(i) => Ok(Arc::new(HttpFactory::new(i)?)),
        Input::Hls(i) => Ok(Arc::new(HlsFactory::new(i)?)),
        Input::Srt(i) => Ok(Arc::new(SrtFactory::new(i)?)),
        Input::Rist(i) => Ok(Arc::new(RistFactory::new(i)?)),
        Input::Rtsp(i) => Ok(Arc::new(RtspFactory::new(i)?)),
        Input::Rtmp(i) if i.mode == gammity_config::model::RtmpMode::Caller => {
            Ok(Arc::new(RtmpCallerFactory::new(i)?))
        }
        Input::File(i) => Ok(Arc::new(FileFactory::new(i)?)),
        Input::Pcap(i) => Ok(Arc::new(PcapFactory::new(i)?)),
        other => Err(InputError::Unsupported(other.kind())),
    }
}

/// Counters of the [`TsAligner`] of a source; they survive restarts of the source.
#[derive(Debug, Default)]
pub struct AlignStats {
    /// Times an established packet lock was lost (garbage in the stream).
    pub sync_losses: Counter,
    /// Bytes thrown away because they were not part of an aligned packet.
    pub dropped_bytes: Counter,
}

/// Copies the cumulative counters of one aligner into [`AlignStats`] as deltas.
#[derive(Debug, Default)]
pub(crate) struct AlignerSync {
    losses: u64,
    dropped: u64,
}

impl AlignerSync {
    pub(crate) fn sync(&mut self, aligner: &TsAligner, stats: &AlignStats) {
        let losses = aligner.sync_losses();
        let dropped = aligner.dropped_bytes();
        if losses != self.losses {
            stats.sync_losses.add(losses.saturating_sub(self.losses));
            self.losses = losses;
        }
        if dropped != self.dropped {
            stats
                .dropped_bytes
                .add(dropped.saturating_sub(self.dropped));
            self.dropped = dropped;
        }
    }
}
