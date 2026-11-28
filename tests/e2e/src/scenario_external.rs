//! Scenarios with external libsrt peers (ffmpeg, srt-live-transmit). Callers check that the
//! tools exist first (`require_tool!`).

use serde_json::json;

use crate::capture::UdpCapture;
use crate::config::{Transform, file_input, srt_input, srt_output, stream, udp_input, udp_output};
use crate::process::{Gammity, udp_port};
use crate::sender::{
    LoopingStream, ffmpeg_sender, ffmpeg_srt_receiver, srt_live_transmit, udp_sender,
};
use crate::verify::{verify, verify_with, want_bytes, want_bytes_before_wrap};

/// Passphrase of the encrypted SRT output scenarios (a test value).
const SRT_PASS: &str = "gammity-e2e-pass";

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

/// UDP in -> gammity SRT output (listener, encrypted) <- ffmpeg (libsrt, caller, no
/// `pbkeylen`) -> UDP capture. ffmpeg re-muxes, so payloads are not compared byte for byte.
pub async fn udp_to_srt_listener_ffmpeg(fx: &str, t: &Transform) {
    let rx = UdpCapture::start().await;
    let in_port = udp_port();
    let srt = udp_port();
    let mut g = Gammity::start(json!([stream(
        "s1",
        udp_input(in_port),
        vec![srt_output("listener", srt, Some(SRT_PASS))],
        t
    )]));
    let _tx = udp_sender(in_port, LoopingStream::fixture(fx));
    tokio::time::sleep(std::time::Duration::from_millis(500)).await;
    let _ff = ffmpeg_srt_receiver(
        &format!("srt://127.0.0.1:{srt}?mode=caller&latency=200000&passphrase={SRT_PASS}"),
        rx.port,
    );
    let cap = rx.collect(want_bytes(fx, t), &mut g).await;
    verify_with(
        &cap,
        fx,
        t,
        &format!("udp->srt(listener)->ffmpeg(caller) {fx} {t:?}"),
        false,
    );
}

/// File in -> gammity SRT output (caller, encrypted) -> ffmpeg (libsrt, listener) -> UDP
/// capture.
pub async fn file_to_srt_caller_ffmpeg(fx: &str, t: &Transform) {
    let rx = UdpCapture::start().await;
    let srt = udp_port();
    let _ff = ffmpeg_srt_receiver(
        &format!("srt://127.0.0.1:{srt}?mode=listener&latency=200000&passphrase={SRT_PASS}"),
        rx.port,
    );
    tokio::time::sleep(std::time::Duration::from_millis(300)).await;
    let mut g = Gammity::start(json!([stream(
        "s1",
        file_input(fx),
        vec![srt_output("caller", srt, Some(SRT_PASS))],
        t
    )]));
    let cap = rx.collect(want_bytes_before_wrap(fx, t), &mut g).await;
    verify_with(
        &cap,
        fx,
        t,
        &format!("file->srt(caller)->ffmpeg(listener) {fx} {t:?}"),
        false,
    );
}
