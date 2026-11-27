//! Scenarios with external libsrt peers (ffmpeg, srt-live-transmit). Callers check that the
//! tools exist first (`require_tool!`).

use serde_json::json;

use crate::capture::UdpCapture;
use crate::config::{Transform, srt_input, stream, udp_output};
use crate::process::{Gammity, udp_port};
use crate::sender::{LoopingStream, ffmpeg_sender, srt_live_transmit, udp_sender};
use crate::verify::{verify, verify_with, want_bytes};

/// ffmpeg (libsrt, caller) -> gammity SRT listener -> UDP out. ffmpeg re-muxes the fixture,
/// so payloads are not compared byte for byte.
pub async fn ffmpeg_caller_to_udp(fx: &str, t: &Transform) {
    let rx = UdpCapture::start().await;
    let port = udp_port();
    let mut g = Gammity::start(json!([stream(
        "s1",
        srt_input("listener", port),
        vec![udp_output(rx.port)],
        t
    )]));
    let _tx = ffmpeg_sender(
        fx,
        &format!(
            "srt://127.0.0.1:{port}?mode=caller&latency=200000&pkt_size=1316&connect_timeout=5000"
        ),
    );
    let cap = rx.collect(want_bytes(fx, t), &mut g).await;
    verify_with(
        &cap,
        fx,
        t,
        &format!("ffmpeg(caller)->srt->udp {fx} {t:?}"),
        false,
    );
}

/// ffmpeg (libsrt, listener) <- gammity SRT caller -> UDP out.
pub async fn ffmpeg_listener_to_udp(fx: &str, t: &Transform) {
    let rx = UdpCapture::start().await;
    let port = udp_port();
    let _tx = ffmpeg_sender(
        fx,
        &format!("srt://127.0.0.1:{port}?mode=listener&latency=200000&pkt_size=1316"),
    );
    let mut g = Gammity::start(json!([stream(
        "s1",
        srt_input("caller", port),
        vec![udp_output(rx.port)],
        t
    )]));
    let cap = rx.collect(want_bytes(fx, t), &mut g).await;
    verify_with(
        &cap,
        fx,
        t,
        &format!("ffmpeg(listener)<-srt->udp {fx} {t:?}"),
        false,
    );
}

/// Harness UDP sender -> `srt-live-transmit` -> gammity SRT input -> UDP out. `slt_calls` is
/// the SRT mode of `srt-live-transmit` (caller: gammity listens; else gammity calls).
pub async fn srt_live_transmit_to_udp(fx: &str, t: &Transform, slt_calls: bool) {
    let rx = UdpCapture::start().await;
    let srt = udp_port();
    let slt_in = udp_port();
    let (mode, gammity_mode) = if slt_calls {
        ("caller", "listener")
    } else {
        ("listener", "caller")
    };
    let _slt = srt_live_transmit(slt_in, srt, mode);
    let mut g = Gammity::start(json!([stream(
        "s1",
        srt_input(gammity_mode, srt),
        vec![udp_output(rx.port)],
        t
    )]));
    let _tx = udp_sender(slt_in, LoopingStream::fixture(fx));
    let cap = rx.collect(want_bytes(fx, t), &mut g).await;
    verify(
        &cap,
        fx,
        t,
        &format!("srt-live-transmit({mode})->srt->udp {fx} {t:?}"),
    );
}
