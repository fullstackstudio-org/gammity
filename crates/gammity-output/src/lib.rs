//! Output drivers (UDP/RTP, HTTP-TS, HLS, SRT, ...) that deliver MPEG-TS from the core.
//!
//! Every driver is an [`OutputFactory`](gammity_core::OutputFactory) built from its
//! `gammity-config` output type; use [`factory_for`] to get the right one for an
//! [`Output`] of the config.
//!
//! - [`UdpOutputFactory`]: UDP or RTP over UDP, unicast or multicast, one chunk per datagram;
//!   with `cbr_kbps` paced at a constant bitrate by the shared [`pacer`] thread.
//! - [`SrtOutputFactory`]: SRT caller or listener (libsrt), one chunk per SRT message;
//!   listener callers are sessions in the session registry of the [`PlayRegistry`].
//! - [`HttpTsFactory`]: MPEG-TS over HTTP. The output does not listen itself; it registers its
//!   URL path in a [`PlayRegistry`] that the play router of `gammity-api` serves from.
//! - [`PreviewFactory`]: JPEG pictures of the stream made with `ffmpeg` (mode `disabled`,
//!   `on_demand` or `enabled`); registers its path in the [`PreviewRegistry`] of the
//!   [`PlayRegistry`].
//! - [`ModulatorFactory`]: a DVB modulator card (experimental); reports itself unavailable on a
//!   host without the device.
//! - [`RtmpOutputFactory`]: RTMP(S) push of H.264/H.265 and AAC to a server (YouTube, Twitch,
//!   another gammity); other codecs give the status `unsupported_codec`. In `listener` mode it
//!   registers a play name in the RTMP registry of the [`PlayRegistry`] and serves the players
//!   of the RTMP server (one session per player); `ad_markers` sends SCTE-35 cues as
//!   `onCuePoint` data messages in both modes.
//! - [`HttpPushFactory`]: MPEG-TS pushed to a server as one long chunked request; HLS and
//!   DASH outputs can also push their files to a server (`push`, see [`mod@push`]).
//! - [`HlsFactory`]: HLS with TS segments kept in memory; registers its base path in the
//!   [`HlsRegistry`] of the [`PlayRegistry`] (playlist and segments are served by the play
//!   router), with one session per HLS client; with `container: "fmp4"` the segments are
//!   remuxed to CMAF like for DASH.
//! - [`IcecastFactory`]: the audio of the stream as an internet radio station (ADTS AAC or
//!   MPEG audio over HTTP with ICY headers and metadata); registers its path in the
//!   [`IcecastRegistry`] of the [`PlayRegistry`], with one session per listener.
//! - [`DashFactory`]: DASH with CMAF (fragmented MP4) segments remuxed from the stream and
//!   kept in memory; registers its base path in the [`DashRegistry`] of the
//!   [`PlayRegistry`], with one session per DASH client.
//!
//! Linux is the only target platform. The code compiles on other Unix systems (so development
//! on macOS works) but the socket behaviour that matters in production is only tested on Linux.

pub(crate) mod ad_markers;
pub mod connect_test;
pub mod dash;
pub mod drm;
mod fanout;
pub mod filter;
pub mod hls;
pub mod http_push;
pub mod http_ts;
pub mod icecast;
pub mod modulator;
#[allow(unsafe_code)] // Interface lookups (`getifaddrs`, `if_nametoindex`) need libc; see `net`.
mod net;
pub mod notice;
mod notice_splice;
pub mod pacer;
pub mod preview;
pub(crate) mod push;
pub mod quality;
pub(crate) mod resolve;
mod rist;
mod rtmp;
mod rtp;
mod rtsp;
mod sap;
mod segmented;
mod srt;
pub mod srt_shared;
pub mod subtitle_insert;
pub mod sync;
#[cfg(any(test, feature = "test-util"))]
pub mod testing;
pub mod tracks;
mod udp;
pub mod webrtc;

use std::sync::Arc;

use gammity_config::model::{HlsContainer, Output, Stream};
use gammity_core::{OutputFactory, OutputResolveGate};

pub use dash::{
    DashClient, DashEndpoint, DashFactory, DashRegistry, DashReply, DashResource, MANIFEST_NAME,
};
pub use hls::{
    HlsAdmission, HlsClient, HlsEndpoint, HlsFactory, HlsKeys, HlsRegistry, HlsReply, HlsResource,
    KEY_DIR, PLAYLIST_NAME,
};
pub use http_push::HttpPushFactory;
pub use http_ts::{
    ClientRequest, ClientStream, FeedObserver, HttpTsFactory, PlayEndpoint, PlayRegistry,
    PlayRegistryError, feed,
};
pub use icecast::{
    AudioFormat, IcecastClient, IcecastEndpoint, IcecastError, IcecastFactory, IcecastHead,
    IcecastRegistry, IcyInterleaver, TitleSource,
};
pub use modulator::ModulatorFactory;
#[cfg(target_os = "linux")]
pub use net::interface_qdiscs;
pub use preview::{
    FfmpegDecoder, PreviewDecoder, PreviewEndpoint, PreviewError, PreviewEvent, PreviewFactory,
    PreviewImage, PreviewParams, PreviewRegistry, PreviewRelay, PreviewReply, PreviewRuntime,
    PreviewState, RelayAnswer,
};
pub use push::{PushRegistry, PushStats, PushStatus};
pub use rist::{RistOutputFactory, RistOutputStats};
pub use rtmp::{RtmpOutputFactory, RtmpOutputStats};
#[cfg(any(test, feature = "test-util"))]
pub use rtp::{RtpHeader, parse_rtp};
pub use rtsp::{
    RtspListenerStatus, RtspOutputFactory, RtspOutputStats, RtspPlayInfo, RtspRegistry, RtspServer,
    RtspServerConfig, RtspServerListener,
};
pub use segmented::{ClientSessions, KnownClient, SegmentAdmission, SegmentClient};
pub use srt::{SrtOutputFactory, SrtOutputStats};
pub use srt_shared::{SrtSharedPort, SrtSharedRoute, SrtSharedStatus};
pub use sync::{Ladder, Numbered, SegmentSync, SyncCursor};
/// The TLS acceptor of an RTSPS listener ([`RtspServerListener::tls`]).
pub use tokio_rustls::TlsAcceptor as RtspTlsAcceptor;
pub use udp::{UdpOutputFactory, UdpOutputStats, warn_without_kernel_pacing};
pub use webrtc::{
    IceLink, IceServerConfig, WebRtcOutputFactory, WebRtcOutputStats, WebRtcPlayInfo,
    WebRtcRegistry, WebRtcServer, WebRtcServerConfig, WhepAnswer, WhepError, WhepOffer,
    WhepResource, WhepTarget,
};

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
/// Supports every output type: `udp` (including RTP), `http_ts`, `hls` (TS and fMP4), `dash`,
/// `srt`, `rtmp`, `icecast`, `preview` and `modulator`. HTTP outputs register their path in `play`; SRT listener callers are
/// recorded in the session registry of `play`. [`OutputBuildError::Unsupported`] is kept for
/// options a build does not implement. Push outputs with `resolve` (`output.resolve`) ask
/// `resolve` for their destination.
pub fn factory_for(
    stream_id: &str,
    output: &Output,
    play: &PlayRegistry,
    resolve: &OutputResolveGate,
) -> Result<Arc<dyn OutputFactory>, OutputBuildError> {
    factory_with_name(stream_id, None, None, output, play, resolve)
}

/// Like [`factory_for`], with the whole stream: its `name` becomes the SAP session name of
/// UDP outputs with `sap` (default: the stream id), and the HLS and DASH outputs of a stream
/// fed by a transcoder (its first input by priority is a `transcode` input) are members of
/// that transcoder's ABR ladder: grid cuts and shared numbering (AD-36).
pub fn factory_for_stream(
    stream: &Stream,
    output: &Output,
    play: &PlayRegistry,
    resolve: &OutputResolveGate,
) -> Result<Arc<dyn OutputFactory>, OutputBuildError> {
    factory_with_name(
        &stream.id,
        stream.name.as_deref(),
        ladder_transcoder(stream),
        output,
        play,
        resolve,
    )
}

/// The transcoder that feeds `stream`: the one of its first enabled input by priority, when
/// that is a `transcode` input.
#[must_use]
pub fn ladder_transcoder(stream: &Stream) -> Option<&str> {
    stream
        .inputs
        .iter()
        .enumerate()
        .filter(|(_, i)| i.enabled())
        .min_by_key(|(n, i)| {
            (
                i.priority()
                    .unwrap_or(u32::try_from(*n + 1).unwrap_or(u32::MAX)),
                *n,
            )
        })
        .and_then(|(_, i)| match i {
            gammity_config::model::Input::Transcode(t) => Some(t.transcoder.as_str()),
            _ => None,
        })
}

/// Whether `stream` may name a variant of a ladder in a play path (`{base}/v/{stream}/...`): a
/// stream id, or the rendition address of a stream transcoded inline (`npo1~sd`, AD-75: two
/// ids joined by one `~`). Anything else is no variant path.
pub(crate) fn variant_stream_ok(stream: &str) -> bool {
    let id = |s: &str| {
        !s.is_empty()
            && s.len() <= 64
            && s.bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-' || b == b'.')
    };
    match stream.split_once(gammity_config::inline::SEPARATOR) {
        Some((parent, part)) => id(parent) && id(part),
        None => id(stream),
    }
}

/// Builds the factory of one output of multiplex `mux_id` (display name `name`) that sends a
/// CBR transport stream of `bitrate_bps`. Only `udp` (paced pre-shaped: no padding, no PCR
/// restamping), `http_ts`, `srt` and `rist` are possible; validation keeps the others out. A
/// multiplex is no stream, so no `output.resolve` binding: its outputs use their configured
/// destination (validation refuses `resolve` on them).
pub fn factory_for_mux(
    mux_id: &str,
    name: Option<&str>,
    bitrate_bps: u64,
    output: &Output,
    play: &PlayRegistry,
) -> Result<Arc<dyn OutputFactory>, OutputBuildError> {
    match output {
        Output::Udp(o) => Ok(Arc::new(
            UdpOutputFactory::new(o)?
                .with_pre_shaped(bitrate_bps)
                .with_session_name(name.map(str::to_owned)),
        )),
        Output::HttpTs(_) | Output::Srt(_) | Output::Rist(_) => factory_with_name(
            mux_id,
            name,
            None,
            output,
            play,
            &OutputResolveGate::default(),
        ),
        Output::Hls(_) => Err(OutputBuildError::Unsupported("hls on a multiplex")),
        Output::Dash(_) => Err(OutputBuildError::Unsupported("dash on a multiplex")),
        Output::Icecast(_) => Err(OutputBuildError::Unsupported("icecast on a multiplex")),
        Output::Preview(_) => Err(OutputBuildError::Unsupported("preview on a multiplex")),
        Output::Rtmp(_) => Err(OutputBuildError::Unsupported("rtmp on a multiplex")),
        Output::Rtsp(_) => Err(OutputBuildError::Unsupported("rtsp on a multiplex")),
        Output::WebRtc(_) => Err(OutputBuildError::Unsupported("webrtc on a multiplex")),
        Output::Modulator(_) => Err(OutputBuildError::Unsupported("modulator on a multiplex")),
        Output::HttpPush(_) => Err(OutputBuildError::Unsupported("http_push on a multiplex")),
        Output::Link(_) => Err(OutputBuildError::Unsupported("link on a multiplex")),
    }
}

fn factory_with_name(
    stream_id: &str,
    stream_name: Option<&str>,
    transcoder: Option<&str>,
    output: &Output,
    play: &PlayRegistry,
    resolve: &OutputResolveGate,
) -> Result<Arc<dyn OutputFactory>, OutputBuildError> {
    let inner = plain_factory(stream_id, stream_name, transcoder, output, play, resolve)?;
    // `subtitles.insert`: the output reads the stream through a subtitle inserter. An HTTP-TS
    // output inserts itself (its clients do not read the output's bus, see `http_ts`).
    let inserts = match output {
        Output::Udp(o) => o.subtitles.insert.as_slice(),
        Output::Srt(o) => o.subtitles.insert.as_slice(),
        Output::Hls(o) if o.container == HlsContainer::Ts => o.subtitles.insert(),
        _ => &[],
    };
    if inserts.is_empty() {
        return Ok(inner);
    }
    Ok(Arc::new(subtitle_insert::InsertingFactory::new(
        inner, inserts, stream_id,
    )))
}

fn plain_factory(
    stream_id: &str,
    stream_name: Option<&str>,
    transcoder: Option<&str>,
    output: &Output,
    play: &PlayRegistry,
    resolve: &OutputResolveGate,
) -> Result<Arc<dyn OutputFactory>, OutputBuildError> {
    let ladder =
        |segment_s: u32, split: bool| transcoder.map(|t| play.segment_sync(t, segment_s, split));
    match output {
        Output::Udp(o) => Ok(Arc::new(
            UdpOutputFactory::new(o)?.with_session_name(stream_name.map(str::to_owned)),
        )),
        Output::HttpTs(o) => Ok(Arc::new(
            HttpTsFactory::new(stream_id, o, play.clone())?.with_inserts(&o.subtitles.insert),
        )),
        Output::Hls(o) => Ok(Arc::new(
            HlsFactory::new(stream_id, o, play.clone())?
                .with_ladder(ladder(o.segment_s, o.split_at_cues))
                .with_resolve(resolve),
        )),
        Output::Dash(o) => Ok(Arc::new(
            DashFactory::new(stream_id, o, play.clone())?
                .with_ladder(ladder(o.segment_s, o.split_at_cues))
                .with_resolve(resolve),
        )),
        Output::Icecast(o) => Ok(Arc::new(IcecastFactory::new(
            stream_id,
            stream_name,
            o,
            play.icecast().clone(),
        )?)),
        Output::Preview(o) => Ok(Arc::new(PreviewFactory::new(
            stream_id,
            o,
            play.previews().clone(),
        )?)),
        Output::Srt(o) => {
            let factory = SrtOutputFactory::new(stream_id, o, play.sessions().clone())?
                .with_shared_port(play.srt_shared().clone())
                .with_resolve(resolve);
            // The status of the stream shows what the hook made of the destination.
            if let Some(report) = factory.stats().resolve_report() {
                play.pushes().register_report(stream_id, &o.id, &report);
            }
            Ok(Arc::new(factory))
        }
        Output::Rtmp(o) => {
            let factory = RtmpOutputFactory::new(stream_id, o)?
                .with_play(play.rtmp().clone(), play.sessions().clone())
                .with_resolve(resolve);
            if let Some(report) = factory.stats().resolve_report() {
                play.pushes().register_report(stream_id, &o.id, &report);
            }
            Ok(Arc::new(factory))
        }
        Output::Rtsp(o) => Ok(Arc::new(RtspOutputFactory::new(
            stream_id,
            o,
            play.rtsp().clone(),
            play.sessions().clone(),
        )?)),
        Output::WebRtc(o) => Ok(Arc::new(WebRtcOutputFactory::new(
            stream_id,
            o,
            play.webrtc().clone(),
            play.sessions().clone(),
        )?)),
        Output::Rist(o) => Ok(Arc::new(RistOutputFactory::new(stream_id, o)?)),
        Output::Modulator(o) => Ok(Arc::new(ModulatorFactory::new(stream_id, o)?)),
        Output::HttpPush(o) => Ok(Arc::new(
            HttpPushFactory::new(stream_id, o, play)?.with_resolve(resolve),
        )),
        // The link output runs no task (the gammity API serves its peers); the engine never
        // asks for a factory of one.
        Output::Link(_) => Err(OutputBuildError::Invalid(
            "the link output runs no task".to_owned(),
        )),
    }
}

/// Test helpers of the HTTP push (`test-util`): a fake origin can check the SigV4 signature
/// of what gammity uploads to it.
#[cfg(any(test, feature = "test-util"))]
pub mod push_testing {
    use std::time::{Duration, SystemTime, UNIX_EPOCH};

    use crate::push::sigv4::{SignRequest, Sigv4Keys, sha256_hex, sign};

    /// The credentials a request must be signed with.
    #[derive(Debug, Clone)]
    pub struct Sigv4Expect<'a> {
        pub access_key: &'a str,
        pub secret_key: &'a str,
        pub session_token: Option<&'a str>,
        pub region: &'a str,
        pub service: &'a str,
    }

    /// Whether a request (`headers` with lower-case names, `body` as received) carries a
    /// valid SigV4 signature of `keys`: the same signature is computed again at the request's
    /// `x-amz-date` over the headers it says it signed, and the payload hash matches the body
    /// (unless it is `UNSIGNED-PAYLOAD`).
    #[must_use]
    pub fn sigv4_valid(
        method: &str,
        path: &str,
        query: &str,
        headers: &[(String, String)],
        body: &[u8],
        keys: &Sigv4Expect<'_>,
    ) -> bool {
        let get = |name: &str| {
            headers
                .iter()
                .find(|(k, _)| k == name)
                .map(|(_, v)| v.as_str())
        };
        let (Some(auth), Some(date), Some(payload), Some(host)) = (
            get("authorization"),
            get("x-amz-date"),
            get("x-amz-content-sha256"),
            get("host"),
        ) else {
            return false;
        };
        if payload != crate::push::sigv4::UNSIGNED_PAYLOAD && payload != sha256_hex([body]) {
            return false;
        }
        let Some(time) = parse_amz_date(date) else {
            return false;
        };
        let Some(names) = auth
            .split("SignedHeaders=")
            .nth(1)
            .and_then(|r| r.split(',').next())
        else {
            return false;
        };
        // The headers the caller added; `sign` adds host and the x-amz ones itself.
        let own: Vec<(&str, &str)> = names
            .split(';')
            .filter(|n| {
                !matches!(
                    *n,
                    "host" | "x-amz-date" | "x-amz-content-sha256" | "x-amz-security-token"
                )
            })
            .filter_map(|n| Some((n, get(n)?)))
            .collect();
        let signed = sign(
            &Sigv4Keys {
                region: keys.region.to_owned(),
                service: keys.service.to_owned(),
                access_key: keys.access_key.to_owned(),
                secret_key: keys.secret_key.to_owned(),
                session_token: keys.session_token.map(str::to_owned),
            },
            &SignRequest {
                method,
                path,
                query,
                host,
                headers: &own,
                payload_hash: payload,
            },
            time,
        );
        let expected = |name: &str| {
            signed
                .iter()
                .find(|(k, _)| k == name)
                .map(|(_, v)| v.as_str())
        };
        expected("authorization") == Some(auth)
            && expected("x-amz-security-token") == get("x-amz-security-token")
    }

    /// The time of `YYYYMMDD'T'HHMMSS'Z'`.
    fn parse_amz_date(text: &str) -> Option<SystemTime> {
        let num = |r: std::ops::Range<usize>| text.get(r)?.parse::<i64>().ok();
        if text.len() != 16 {
            return None;
        }
        let (y, m, d) = (num(0..4)?, num(4..6)?, num(6..8)?);
        let (hh, mm, ss) = (num(9..11)?, num(11..13)?, num(13..15)?);
        // Days since 1970-01-01 of a civil date (Howard Hinnant's algorithm).
        let y = if m <= 2 { y - 1 } else { y };
        let era = y.div_euclid(400);
        let yoe = y - era * 400;
        let mp = if m > 2 { m - 3 } else { m + 9 };
        let doy = (153 * mp + 2) / 5 + d - 1;
        let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
        let days = era * 146_097 + doe - 719_468;
        let secs = u64::try_from(days * 86_400 + hh * 3600 + mm * 60 + ss).ok()?;
        Some(UNIX_EPOCH + Duration::from_secs(secs))
    }

    #[cfg(test)]
    mod tests {
        use super::*;
        use crate::push::sigv4::amz_date;

        #[test]
        fn dates_read_back() {
            let t = UNIX_EPOCH + Duration::from_secs(1_796_000_123);
            assert_eq!(parse_amz_date(&amz_date(t)), Some(t));
        }

        #[test]
        fn a_signature_checks_out_only_with_its_keys() {
            let keys = Sigv4Keys {
                region: "us-east-1".into(),
                service: "s3".into(),
                access_key: "AK1".into(),
                secret_key: "SK1".into(),
                session_token: Some("ST1".into()),
            };
            let body = b"segment";
            let hash = sha256_hex([&body[..]]);
            let signed = sign(
                &keys,
                &SignRequest {
                    method: "PUT",
                    path: "/b/1.ts",
                    query: "",
                    host: "127.0.0.1:9000",
                    headers: &[("content-type", "video/mp2t")],
                    payload_hash: &hash,
                },
                SystemTime::now(),
            );
            let mut headers: Vec<(String, String)> = signed;
            headers.push(("host".into(), "127.0.0.1:9000".into()));
            headers.push(("content-type".into(), "video/mp2t".into()));
            let mut expect = Sigv4Expect {
                access_key: "AK1",
                secret_key: "SK1",
                session_token: Some("ST1"),
                region: "us-east-1",
                service: "s3",
            };
            assert!(sigv4_valid("PUT", "/b/1.ts", "", &headers, body, &expect));
            assert!(!sigv4_valid(
                "PUT", "/b/1.ts", "", &headers, b"other", &expect
            ));
            expect.secret_key = "SK2";
            assert!(!sigv4_valid("PUT", "/b/1.ts", "", &headers, body, &expect));
            expect.secret_key = "SK1";
            expect.session_token = Some("ST2");
            assert!(!sigv4_valid("PUT", "/b/1.ts", "", &headers, body, &expect));
        }
    }
}

#[cfg(test)]
mod ladder_tests;
#[cfg(test)]
mod tracks_tests;
