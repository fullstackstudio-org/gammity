//! Complete scenarios: start gammity, feed it, capture the output, verify.
//!
//! Every function runs one `input type -> output type` path for a fixture and a
//! [`Transform`]. The tests in `tests/` combine them over fixtures and transforms.

use serde_json::json;

use crate::analyze::analyze;
use crate::capture::{UdpCapture, play};
use crate::config::{
    Transform, file_input, http_input, http_output, srt_input, stream, udp_input, udp_output,
};
use crate::process::{Gammity, udp_port};
use crate::sender::{
    HttpTsServer, LoopingStream, srt_caller_sender, srt_listener_sender, udp_sender,
};
use crate::verify::{verify, want_bytes, want_bytes_before_wrap};

/// UDP in -> UDP out.
pub async fn udp_to_udp(fx: &str, t: &Transform) {
    let rx = UdpCapture::start().await;
    let in_port = udp_port();
    let mut g = Gammity::start(json!([stream(
        "s1",
        udp_input(in_port),
        vec![udp_output(rx.port)],
        t
    )]));
    let _tx = udp_sender(in_port, LoopingStream::fixture(fx));
    let cap = rx.collect(want_bytes(fx, t), &mut g).await;
    verify(&cap, fx, t, &format!("udp->udp {fx} {t:?}"));
}

/// UDP in -> HTTP-TS out.
pub async fn udp_to_http(fx: &str, t: &Transform) {
    let in_port = udp_port();
    let mut g = Gammity::start(json!([stream(
        "s1",
        udp_input(in_port),
        vec![http_output()],
        t
    )]));
    let _tx = udp_sender(in_port, LoopingStream::fixture(fx));
    let cap = play(&mut g, "s1", want_bytes(fx, t)).await;
    verify(&cap, fx, t, &format!("udp->http {fx} {t:?}"));
}

/// UDP in -> HTTP-TS out, viewed by clients that join a stream that has been running for a
/// while, at different moments. Every capture must be continuity-clean from its first byte:
/// the cached PAT/PMT a joining client starts with must lead straight into the live ones.
pub async fn udp_to_http_late_joiners(fx: &str, t: &Transform) {
    let in_port = udp_port();
    let mut g = Gammity::start(json!([stream(
        "s1",
        udp_input(in_port),
        vec![http_output()],
        t
    )]));
    let _tx = udp_sender(in_port, LoopingStream::fixture(fx));
    // The first viewer waits for the stream to come up; the ones after it join mid-stream.
    let first = play(&mut g, "s1", want_bytes(fx, t)).await;
    verify(&first, fx, t, &format!("late join (first) {fx} {t:?}"));
    for (n, pause_ms) in [0u64, 37, 113, 251, 400].into_iter().enumerate() {
        tokio::time::sleep(std::time::Duration::from_millis(pause_ms)).await;
        let cap = play(&mut g, "s1", want_bytes(fx, t)).await;
        let what = format!("late join #{n} {fx} {t:?}");
        let a = analyze(&cap.data);
        // From the very first byte: no counter jump on any PID, PSI included.
        assert!(
            a.cc_errors.is_empty(),
            "{what}: continuity errors per PID {:?} at packets {:?}",
            a.cc_errors,
            a.cc_error_at
        );
        verify(&cap, fx, t, &what);
    }
}

/// HTTP-TS in (a local server) -> UDP out.
pub async fn http_to_udp(fx: &str, t: &Transform) {
    let server = HttpTsServer::start(LoopingStream::fixture(fx)).await;
    let rx = UdpCapture::start().await;
    let mut g = Gammity::start(json!([stream(
        "s1",
        http_input(&server.url()),
        vec![udp_output(rx.port)],
        t
    )]));
    let cap = rx.collect(want_bytes(fx, t), &mut g).await;
    verify(&cap, fx, t, &format!("http->udp {fx} {t:?}"));
}

/// File in -> HTTP-TS out.
pub async fn file_to_http(fx: &str, t: &Transform) {
    let mut g = Gammity::start(json!([stream(
        "s1",
        file_input(fx),
        vec![http_output()],
        t
    )]));
    let cap = play(&mut g, "s1", want_bytes_before_wrap(fx, t)).await;
    verify(&cap, fx, t, &format!("file->http {fx} {t:?}"));
}

/// File in -> UDP out.
pub async fn file_to_udp(fx: &str, t: &Transform) {
    let rx = UdpCapture::start().await;
    let mut g = Gammity::start(json!([stream(
        "s1",
        file_input(fx),
        vec![udp_output(rx.port)],
        t
    )]));
    let cap = rx.collect(want_bytes_before_wrap(fx, t), &mut g).await;
    verify(&cap, fx, t, &format!("file->udp {fx} {t:?}"));
}

/// SRT in (gammity listens, the harness calls with `gammity-srt`) -> UDP out.
pub async fn srt_listener_to_udp(fx: &str, t: &Transform) {
    let rx = UdpCapture::start().await;
    let port = udp_port();
    let mut g = Gammity::start(json!([stream(
        "s1",
        srt_input("listener", port),
        vec![udp_output(rx.port)],
        t
    )]));
    let _tx = srt_caller_sender(port, LoopingStream::fixture(fx));
    let cap = rx.collect(want_bytes(fx, t), &mut g).await;
    verify(&cap, fx, t, &format!("srt(listener)->udp {fx} {t:?}"));
}

/// SRT in (gammity calls the harness' `gammity-srt` listener) -> UDP out.
pub async fn srt_caller_to_udp(fx: &str, t: &Transform) {
    let rx = UdpCapture::start().await;
    let port = udp_port();
    let _tx = srt_listener_sender(port, LoopingStream::fixture(fx));
    let mut g = Gammity::start(json!([stream(
        "s1",
        srt_input("caller", port),
        vec![udp_output(rx.port)],
        t
    )]));
    let cap = rx.collect(want_bytes(fx, t), &mut g).await;
    verify(&cap, fx, t, &format!("srt(caller)->udp {fx} {t:?}"));
}

/// A looping file source over two wraps (2.5 passes): every PCR PID of the selected program
/// is flagged with the discontinuity indicator at each wrap, but the continuity counters keep
/// counting (also on the flagged packets) and the stream keeps flowing.
pub async fn file_loop_is_continuous(fx: &str, t: &Transform) {
    let mut g = Gammity::start(json!([stream(
        "s1",
        file_input(fx),
        vec![http_output()],
        t
    )]));
    let want = want_bytes(fx, t) * 5 / 3;
    let cap = play(&mut g, "s1", want).await;
    let a = analyze(&cap.data);
    assert!(
        a.discontinuity_at.len() >= 2,
        "file loop: expected a discontinuity indicator per wrap, saw {}",
        a.discontinuity_at.len()
    );
    assert_eq!(
        a.cc_jumps_flagged, 0,
        "file loop {fx}: counters jumped at the wrap"
    );
    a.assert_clean(&format!("file loop {fx} {t:?}"));
}
