//! Loopback tests for the SRT source (caller and listener).
//!
//! The first group uses gammity's own SRT transport as the peer and always runs. The interop
//! group uses ffmpeg (built with libsrt) and srt-live-transmit as the peer; those tests print
//! a message and pass when the tools are missing, so they only prove something on a machine
//! that has them (the Linux test VM). See `docs/decisions/srt.md`.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::needless_pass_by_value
)]

mod common;

use std::collections::HashMap;
use std::net::SocketAddr;
use std::process::{Child, Command, Stdio};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use common::{collect, fixture, free_udp_port, registry, subscribe};
use gammity_config::model::SrtInput;
use gammity_core::{RecvError, SourceStatus, SourceSubscription};
use gammity_input::{SrtFactory, SrtStats};
use gammity_srt::{SrtOptions, SrtPassphrase, SrtServer};
use gammity_ts::packet::{PID_NULL, TS_PACKET_SIZE, TsPacket};
use tokio::net::UdpSocket;

const PASS: &str = "gammity-test-pass";
const WRONG: &str = "wrong-test-pass";
const TIMEOUT: Duration = Duration::from_secs(15);

fn srt_input(extra: serde_json::Value) -> SrtInput {
    let mut base = serde_json::json!({ "id": "s", "latency_ms": 200 });
    base.as_object_mut()
        .unwrap()
        .extend(extra.as_object().unwrap().clone());
    serde_json::from_value(base).unwrap()
}

fn listener(port: u16, pass: Option<&str>) -> SrtInput {
    let mut v = serde_json::json!({ "mode": "listener", "host": "127.0.0.1", "port": port });
    if let Some(p) = pass {
        v["passphrase"] = p.into();
    }
    srt_input(v)
}

fn caller(port: u16, pass: Option<&str>) -> SrtInput {
    let mut v = serde_json::json!({
        "mode": "caller", "host": "127.0.0.1", "port": port, "connect_timeout_s": 2
    });
    if let Some(p) = pass {
        v["passphrase"] = p.into();
    }
    srt_input(v)
}

fn peer_opts(pass: Option<&str>) -> SrtOptions {
    SrtOptions {
        passphrase: pass.map(|p| SrtPassphrase::new(p).unwrap()),
        latency: Duration::from_millis(200),
        connect_timeout: Duration::from_secs(2),
        local_ip: Some("127.0.0.1".parse().unwrap()),
        ..SrtOptions::default()
    }
}

/// Waits until the status matches `pred`; returns it.
async fn wait_status(
    sub: &SourceSubscription,
    what: &str,
    pred: impl Fn(&SourceStatus) -> bool,
) -> SourceStatus {
    let mut status = sub.status();
    tokio::time::timeout(TIMEOUT, async {
        loop {
            {
                let s = status.borrow_and_update();
                if pred(&s) {
                    return s.clone();
                }
            }
            status.changed().await.expect("status channel open");
        }
    })
    .await
    .unwrap_or_else(|_| panic!("status never became {what}; last: {:?}", *status.borrow()))
}

fn failed_with(text: &'static str) -> impl Fn(&SourceStatus) -> bool {
    move |s| matches!(s, SourceStatus::Failed { reason } if reason.contains(text))
}

async fn wait_counter(c: &gammity_core::stats::Counter, at_least: u64, what: &str) {
    tokio::time::timeout(TIMEOUT, async {
        while c.get() < at_least {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .unwrap_or_else(|_| panic!("{what} stayed at {} (< {at_least})", c.get()));
}

/// Sends the fixture over an established connection in 7-packet messages, paced so the
/// receive buffers never overflow.
async fn send_fixture(conn: &gammity_srt::SrtConnection) {
    for part in fixture().chunks(7 * TS_PACKET_SIZE) {
        assert_eq!(conn.send(part).unwrap(), gammity_srt::Sent::Queued);
        tokio::time::sleep(Duration::from_millis(2)).await;
    }
}

// ---------------------------------------------------------------------------------------
// gammity <-> gammity
// ---------------------------------------------------------------------------------------

#[tokio::test(flavor = "multi_thread")]
async fn listener_delivers_fixture_byte_identical_encrypted() {
    let port = free_udp_port();
    let reg = registry();
    let factory = SrtFactory::new(&listener(port, Some(PASS))).unwrap();
    let stats = factory.stats();
    let mut sub = subscribe(&reg, factory);
    tokio::time::sleep(Duration::from_millis(200)).await;

    let conn = gammity_srt::connect(&format!("127.0.0.1:{port}"), &peer_opts(Some(PASS)))
        .await
        .unwrap();
    wait_status(&sub, "Running", |s| *s == SourceStatus::Running).await;
    let data = fixture();
    let sender = tokio::spawn(async move {
        send_fixture(&conn).await;
        conn
    });
    let (got, _, _) = collect(&mut sub, data.len(), TIMEOUT).await;
    assert_eq!(got.len(), data.len());
    assert!(got == data, "payload differs");
    let _conn = sender.await.unwrap();
    assert_eq!(stats.connections.get(), 1);
    wait_counter(&stats.packets, 1, "SRT packet counter").await;
}

/// Waits until the factory reports `want` listening addresses (sorted), returns them.
async fn wait_listening(factory: &SrtFactory, want: usize) -> Vec<SocketAddr> {
    use gammity_core::SourceFactory;
    tokio::time::timeout(TIMEOUT, async {
        loop {
            let mut l = factory.listening();
            if l.len() >= want {
                l.sort();
                return l;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("the listener never reported its addresses")
}

fn has_ipv6_loopback() -> bool {
    std::net::UdpSocket::bind("[::1]:0").is_ok()
}

/// An IPv6 listener (`host: "::1"`) takes a caller over IPv6, byte identical, and lists its
/// address as `[::1]:port`.
#[tokio::test(flavor = "multi_thread")]
async fn ipv6_listener_delivers_fixture() {
    if !has_ipv6_loopback() {
        eprintln!("no IPv6 loopback, skipped");
        return;
    }
    let port = free_udp_port();
    let reg = registry();
    let input = srt_input(serde_json::json!({ "mode": "listener", "host": "::1", "port": port }));
    let factory = SrtFactory::new(&input).unwrap();
    let probe = factory.clone();
    let mut sub = subscribe(&reg, factory);
    let addrs = wait_listening(&probe, 1).await;
    assert_eq!(addrs, vec![format!("[::1]:{port}").parse().unwrap()]);
    let mut o = peer_opts(None);
    o.local_ip = Some("::1".parse().unwrap());
    let conn = gammity_srt::connect(&format!("[::1]:{port}"), &o)
        .await
        .unwrap();
    wait_status(&sub, "Running", |s| *s == SourceStatus::Running).await;
    let data = fixture();
    let sender = tokio::spawn(async move {
        send_fixture(&conn).await;
        conn
    });
    let (got, _, _) = collect(&mut sub, data.len(), TIMEOUT).await;
    assert!(got == data, "payload differs");
    let _conn = sender.await.unwrap();
}

/// `interface: <loopback>` with `ip_version: "both"` listens on its IPv4 and IPv6 addresses
/// at one port; the default (no `ip_version`) still listens on IPv4 only.
#[tokio::test(flavor = "multi_thread")]
async fn interface_listener_follows_ip_version() {
    if !has_ipv6_loopback() {
        eprintln!("no IPv6 loopback, skipped");
        return;
    }
    let lo = if cfg!(target_os = "linux") {
        "lo"
    } else {
        "lo0"
    };
    let reg = registry();

    let port = free_udp_port();
    let default =
        srt_input(serde_json::json!({ "mode": "listener", "interface": lo, "port": port }));
    let factory = SrtFactory::new(&default).unwrap();
    let probe = factory.clone();
    let _sub = subscribe(&reg, factory);
    let addrs = wait_listening(&probe, 1).await;
    assert!(addrs.iter().all(SocketAddr::is_ipv4), "{addrs:?}");

    let port = free_udp_port();
    let both = srt_input(serde_json::json!({
        "id": "s2", "mode": "listener", "interface": lo, "ip_version": "both", "port": port
    }));
    let factory = SrtFactory::new(&both).unwrap();
    let probe = factory.clone();
    let _sub2 = subscribe(&reg, factory);
    let addrs = wait_listening(&probe, 2).await;
    assert!(addrs.iter().any(SocketAddr::is_ipv4), "{addrs:?}");
    assert!(
        addrs
            .iter()
            .any(|a| a.is_ipv6() && a.ip() == std::net::Ipv6Addr::LOCALHOST),
        "{addrs:?}"
    );
    assert!(addrs.iter().all(|a| a.port() == port));
}

#[tokio::test(flavor = "multi_thread")]
async fn listener_rejects_second_sender_and_wrong_passphrase() {
    let port = free_udp_port();
    let reg = registry();
    let factory = SrtFactory::new(&listener(port, Some(PASS))).unwrap();
    let stats = factory.stats();
    let sub = subscribe(&reg, factory);
    tokio::time::sleep(Duration::from_millis(200)).await;
    let remote = format!("127.0.0.1:{port}");

    // Wrong passphrase: refused with a clear status, the listener keeps running.
    let bad = gammity_srt::connect(&remote, &peer_opts(Some(WRONG))).await;
    assert!(bad.is_err(), "wrong passphrase must not connect");
    wait_status(
        &sub,
        "Failed(wrong passphrase)",
        failed_with("wrong passphrase"),
    )
    .await;
    assert_eq!(stats.auth_failures.get(), 1);

    // No passphrase at all: refused without crashing the listener.
    assert!(
        gammity_srt::connect(&remote, &peer_opts(None))
            .await
            .is_err()
    );
    wait_status(
        &sub,
        "Failed(encryption mismatch)",
        failed_with("encryption mismatch"),
    )
    .await;

    // A correct sender gets in; a second one is refused while the first is connected.
    let first = gammity_srt::connect(&remote, &peer_opts(Some(PASS)))
        .await
        .unwrap();
    wait_status(&sub, "Running", |s| *s == SourceStatus::Running).await;
    let second = gammity_srt::connect(&remote, &peer_opts(Some(PASS))).await;
    assert!(
        matches!(
            second,
            Err(gammity_srt::SrtError::Rejected(
                gammity_srt::RejectKind::Busy
            ))
        ),
        "{second:?}"
    );
    assert_eq!(*sub.status().borrow(), SourceStatus::Running);
    assert_eq!(stats.connections.get(), 1);
    assert_eq!(stats.rejected.get(), 3);

    // After the first sender leaves, a new one is accepted.
    first.close().await;
    wait_status(&sub, "Failed(sender gone)", failed_with("sender")).await;
    let _third = gammity_srt::connect(&remote, &peer_opts(Some(PASS)))
        .await
        .unwrap();
    wait_status(&sub, "Running", |s| *s == SourceStatus::Running).await;
    assert_eq!(stats.connections.get(), 2);
}

#[tokio::test(flavor = "multi_thread")]
async fn caller_reconnects_after_listener_restart() {
    let port = free_udp_port();
    let reg = registry();
    let factory = SrtFactory::new(&caller(port, Some(PASS))).unwrap();
    let stats = factory.stats();
    let mut sub = subscribe(&reg, factory);

    // Nobody listens yet: the caller keeps retrying and says why.
    wait_status(&sub, "Failed(timed out)", failed_with("timed out")).await;

    for round in 1..=2u64 {
        let mut server = SrtServer::bind(port, &peer_opts(Some(PASS)), None)
            .await
            .unwrap();
        let request = tokio::time::timeout(TIMEOUT, server.next_request())
            .await
            .unwrap()
            .unwrap();
        let conn = request.accept().await.unwrap();
        wait_status(&sub, "Running", |s| *s == SourceStatus::Running).await;
        send_fixture(&conn).await;
        let (got, _, _) = collect(&mut sub, fixture().len(), TIMEOUT).await;
        assert!(got == fixture(), "round {round}: payload differs");
        assert_eq!(stats.connections.get(), round);
        conn.close().await;
        drop(server);
        wait_status(&sub, "Failed", |s| matches!(s, SourceStatus::Failed { .. })).await;
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn caller_reports_wrong_passphrase() {
    // Bind first and retry on a fresh port: under a parallel test load the port picked by
    // `free_udp_port` can be taken by another socket before we bind it.
    let mut bound = None;
    for _ in 0..20 {
        let port = free_udp_port();
        if let Ok(server) = SrtServer::bind(port, &peer_opts(Some(PASS)), None).await {
            bound = Some((port, server));
            break;
        }
    }
    let (port, mut server) = bound.expect("no free UDP port for the SRT listener");
    let reg = registry();
    let factory = SrtFactory::new(&caller(port, Some(WRONG))).unwrap();
    let stats = factory.stats();
    let sub = subscribe(&reg, factory);
    let request = tokio::time::timeout(TIMEOUT, server.next_request())
        .await
        .unwrap()
        .unwrap();
    assert!(request.accept().await.is_err());
    wait_status(
        &sub,
        "Failed(wrong passphrase)",
        failed_with("wrong passphrase"),
    )
    .await;
    assert!(stats.auth_failures.get() >= 1);
}

// ---------------------------------------------------------------------------------------
// Interop with libsrt (ffmpeg, srt-live-transmit)
// ---------------------------------------------------------------------------------------

fn have(tool: &str, probe: &[&str]) -> bool {
    Command::new(tool)
        .args(probe)
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .is_ok()
}

/// ffmpeg with the SRT protocol compiled in.
fn have_ffmpeg_srt() -> bool {
    let Ok(out) = Command::new("ffmpeg")
        .args(["-hide_banner", "-protocols"])
        .output()
    else {
        return false;
    };
    String::from_utf8_lossy(&out.stdout)
        .lines()
        .any(|l| l.trim() == "srt")
}

macro_rules! require {
    ($cond:expr, $what:literal) => {
        if !$cond {
            eprintln!(concat!("skipping: ", $what, " not available"));
            return;
        }
    };
}

fn fixture_path() -> String {
    concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../tests/fixtures/h264_aac_spts.ts"
    )
    .to_owned()
}

/// ffmpeg SRT URL query (ffmpeg takes the latency in microseconds).
fn ffmpeg_query(mode: &str, pass: Option<&str>) -> String {
    let mut q = ffmpeg_query_no_keylen(mode, pass);
    if pass.is_some() {
        q.push_str("&pbkeylen=16");
    }
    q
}

/// Like [`ffmpeg_query`] but without `pbkeylen` (ffmpeg's default).
fn ffmpeg_query_no_keylen(mode: &str, pass: Option<&str>) -> String {
    let mut q = format!("mode={mode}&latency=200000&pkt_size=1316&connect_timeout=5000");
    if let Some(p) = pass {
        q.push_str(&format!("&passphrase={p}"));
    }
    q
}

/// Starts ffmpeg sending the fixture (looped `loops` extra times) in real time.
fn ffmpeg_send(url: &str, loops: u32) -> Child {
    Command::new("ffmpeg")
        .args(["-hide_banner", "-loglevel", "error", "-re"])
        .args(["-stream_loop", &loops.to_string()])
        .args(["-i", &fixture_path(), "-c", "copy", "-f", "mpegts", url])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .expect("spawn ffmpeg")
}

/// Kills a peer process when the test ends, also on panic.
struct Peer(Child);

impl Drop for Peer {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

impl Peer {
    async fn wait_exit(&mut self, timeout: Duration) -> bool {
        let deadline = tokio::time::Instant::now() + timeout;
        while tokio::time::Instant::now() < deadline {
            if self.0.try_wait().unwrap().is_some() {
                return true;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        false
    }
}

/// Collects published chunks until nothing arrives for `idle` (or `max` passes).
async fn collect_until_idle(
    sub: &mut SourceSubscription,
    idle: Duration,
    max: Duration,
) -> Vec<u8> {
    let mut out = Vec::new();
    let deadline = tokio::time::Instant::now() + max;
    loop {
        let wait = idle.min(deadline.saturating_duration_since(tokio::time::Instant::now()));
        match tokio::time::timeout(wait, sub.rx().recv()).await {
            Ok(Ok(chunk)) => out.extend_from_slice(chunk.data()),
            Ok(Err(RecvError::Lagged(n))) => panic!("test receiver lagged by {n}"),
            Ok(Err(RecvError::Closed)) | Err(_) => return out,
        }
    }
}

/// Continuity counter errors in an aligned TS buffer (null packets ignored; one duplicate
/// packet and packets with the discontinuity indicator are allowed).
fn cc_errors(data: &[u8]) -> usize {
    let mut last: HashMap<u16, u8> = HashMap::new();
    let mut errors = 0;
    for raw in data.as_chunks::<TS_PACKET_SIZE>().0 {
        let p = TsPacket::new(raw);
        if p.pid() == PID_NULL || !p.has_payload() {
            continue;
        }
        let cc = p.cc();
        if let Some(prev) = last.insert(p.pid(), cc)
            && !p.discontinuity()
            && cc != (prev + 1) & 0x0f
            && cc != prev
        {
            errors += 1;
        }
    }
    errors
}

fn assert_clean_ts(data: &[u8], min_packets: usize, what: &str) {
    assert!(
        data.len().is_multiple_of(TS_PACKET_SIZE),
        "{what}: not aligned"
    );
    let packets = data.len() / TS_PACKET_SIZE;
    assert!(
        packets >= min_packets,
        "{what}: only {packets} packets (want >= {min_packets})"
    );
    assert_eq!(cc_errors(data), 0, "{what}: continuity errors");
}

/// Lower bound for the packets of one pass of the fixture as ffmpeg sends it: ffmpeg
/// remuxes (it drops the fixture's stuffing), so the count of an ffmpeg remux to stdout is
/// measured once; 90 % of it allows for the tail that a closing peer may cut off (libsrt
/// senders such as ffmpeg close without lingering, so unacknowledged last packets are gone).
fn fixture_packets() -> usize {
    static COUNT: std::sync::OnceLock<usize> = std::sync::OnceLock::new();
    *COUNT.get_or_init(|| {
        let out = Command::new("ffmpeg")
            .args(["-hide_banner", "-loglevel", "error", "-i", &fixture_path()])
            .args(["-c", "copy", "-f", "mpegts", "pipe:1"])
            .output()
            .expect("run ffmpeg");
        out.stdout.len() / TS_PACKET_SIZE * 90 / 100
    })
}

async fn ffmpeg_caller_to_listener(pass: Option<&str>) {
    let port = free_udp_port();
    let reg = registry();
    let factory = SrtFactory::new(&listener(port, pass)).unwrap();
    let stats = factory.stats();
    let mut sub = subscribe(&reg, factory);
    tokio::time::sleep(Duration::from_millis(200)).await;

    let url = format!("srt://127.0.0.1:{port}?{}", ffmpeg_query("caller", pass));
    let mut peer = Peer(ffmpeg_send(&url, 1));
    let data = collect_until_idle(&mut sub, Duration::from_secs(3), Duration::from_secs(20)).await;
    assert!(
        peer.wait_exit(Duration::from_secs(5)).await,
        "ffmpeg did not finish"
    );
    assert_clean_ts(&data, 2 * fixture_packets(), "ffmpeg -> listener");
    assert_eq!(stats.connections.get(), 1);

    // Reconnect: a new ffmpeg run after the first one stopped.
    let mut peer = Peer(ffmpeg_send(&url, 0));
    let data = collect_until_idle(&mut sub, Duration::from_secs(3), Duration::from_secs(20)).await;
    assert!(peer.wait_exit(Duration::from_secs(5)).await);
    assert_clean_ts(&data, fixture_packets(), "ffmpeg -> listener, second run");
    assert_eq!(stats.connections.get(), 2);
}

#[tokio::test(flavor = "multi_thread")]
async fn interop_ffmpeg_caller_to_listener() {
    require!(have_ffmpeg_srt(), "ffmpeg with SRT");
    ffmpeg_caller_to_listener(None).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn interop_ffmpeg_caller_to_listener_encrypted() {
    require!(have_ffmpeg_srt(), "ffmpeg with SRT");
    ffmpeg_caller_to_listener(Some(PASS)).await;
}

async fn caller_to_ffmpeg_listener(pass: Option<&str>) {
    let port = free_udp_port();
    let url = format!("srt://127.0.0.1:{port}?{}", ffmpeg_query("listener", pass));
    let mut peer = Peer(ffmpeg_send(&url, 1));
    tokio::time::sleep(Duration::from_millis(300)).await;

    let reg = registry();
    let factory = SrtFactory::new(&caller(port, pass)).unwrap();
    let stats = factory.stats();
    let mut sub = subscribe(&reg, factory);
    let data = collect_until_idle(&mut sub, Duration::from_secs(3), Duration::from_secs(20)).await;
    assert!(
        peer.wait_exit(Duration::from_secs(5)).await,
        "ffmpeg did not finish"
    );
    assert_clean_ts(&data, 2 * fixture_packets(), "caller <- ffmpeg");
    assert_eq!(stats.connections.get(), 1);

    // Reconnect: ffmpeg listens again; the caller retries with backoff and gets back in.
    let mut peer = Peer(ffmpeg_send(&url, 0));
    wait_counter(&stats.connections, 2, "connections").await;
    let data = collect_until_idle(&mut sub, Duration::from_secs(3), Duration::from_secs(20)).await;
    assert!(peer.wait_exit(Duration::from_secs(5)).await);
    assert_clean_ts(&data, fixture_packets() / 2, "caller <- ffmpeg, second run");
}

#[tokio::test(flavor = "multi_thread")]
async fn interop_caller_to_ffmpeg_listener() {
    require!(have_ffmpeg_srt(), "ffmpeg with SRT");
    caller_to_ffmpeg_listener(None).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn interop_caller_to_ffmpeg_listener_encrypted() {
    require!(have_ffmpeg_srt(), "ffmpeg with SRT");
    caller_to_ffmpeg_listener(Some(PASS)).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn interop_wrong_passphrase_with_ffmpeg() {
    require!(have_ffmpeg_srt(), "ffmpeg with SRT");

    // ffmpeg caller with a wrong passphrase -> gammity listener.
    let port = free_udp_port();
    let reg = registry();
    let factory = SrtFactory::new(&listener(port, Some(PASS))).unwrap();
    let stats = factory.stats();
    let sub = subscribe(&reg, factory);
    tokio::time::sleep(Duration::from_millis(200)).await;
    let url = format!(
        "srt://127.0.0.1:{port}?{}",
        ffmpeg_query("caller", Some(WRONG))
    );
    let mut peer = Peer(ffmpeg_send(&url, 0));
    wait_status(
        &sub,
        "Failed(wrong passphrase)",
        failed_with("wrong passphrase"),
    )
    .await;
    assert!(
        peer.wait_exit(Duration::from_secs(10)).await,
        "ffmpeg should give up"
    );
    assert!(stats.auth_failures.get() >= 1);
    assert_eq!(stats.connections.get(), 0);

    // gammity caller with a wrong passphrase -> ffmpeg listener.
    let port = free_udp_port();
    let url = format!(
        "srt://127.0.0.1:{port}?{}",
        ffmpeg_query("listener", Some(PASS))
    );
    let _peer = Peer(ffmpeg_send(&url, 0));
    tokio::time::sleep(Duration::from_millis(300)).await;
    let factory = SrtFactory::new(&caller(port, Some(WRONG))).unwrap();
    let stats = factory.stats();
    let sub = subscribe(&reg, factory);
    wait_status(
        &sub,
        "Failed(wrong passphrase)",
        failed_with("wrong passphrase"),
    )
    .await;
    assert!(stats.auth_failures.get() >= 1);
    assert_eq!(stats.connections.get(), 0);
}

/// Byte-exact transfer from srt-live-transmit (libsrt, 1456-byte messages by default) to
/// the listener: what arrives must be one contiguous piece of the fixture.
#[tokio::test(flavor = "multi_thread")]
async fn interop_srt_live_transmit_byte_exact() {
    require!(
        have("srt-live-transmit", &["-version"]),
        "srt-live-transmit"
    );
    let port = free_udp_port();
    let reg = registry();
    let factory = SrtFactory::new(&listener(port, Some(PASS))).unwrap();
    let mut sub = subscribe(&reg, factory);
    tokio::time::sleep(Duration::from_millis(200)).await;

    let url =
        format!("srt://127.0.0.1:{port}?mode=caller&latency=200&passphrase={PASS}&pbkeylen=16");
    let mut child = Command::new("srt-live-transmit")
        .args(["-q", "file://con", &url])
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .expect("spawn srt-live-transmit");
    let mut stdin = child.stdin.take().unwrap();
    let mut peer = Peer(child);
    // srt-live-transmit drops input while it is not connected yet: wait for the connection,
    // then feed the fixture at a modest pace.
    wait_status(&sub, "Running", |s| *s == SourceStatus::Running).await;
    let data = fixture();
    let feeder = std::thread::spawn(move || {
        use std::io::Write;
        for part in data.chunks(1456) {
            stdin.write_all(part).unwrap();
            std::thread::sleep(Duration::from_millis(2));
        }
    });
    // 1456-byte messages are not packet aligned: the aligner holds the last packet back until
    // a following sync byte confirms it, so the final packet may be missing.
    let want = fixture().len() - TS_PACKET_SIZE;
    let (got, _, _) = collect(&mut sub, want, TIMEOUT).await;
    feeder.join().unwrap();
    assert!(got.len() >= want, "only {} bytes arrived", got.len());
    assert!(fixture().starts_with(&got), "payload differs");
    peer.wait_exit(Duration::from_secs(3)).await;
}

/// A UDP relay between an SRT caller and listener that drops `loss_per_mille` of the
/// datagrams in each direction (deterministic pseudo-random sequence).
async fn lossy_relay(target: SocketAddr, loss_per_mille: u64) -> (u16, Arc<AtomicU64>) {
    let front = Arc::new(UdpSocket::bind("127.0.0.1:0").await.unwrap());
    let back = Arc::new(UdpSocket::bind("127.0.0.1:0").await.unwrap());
    back.connect(target).await.unwrap();
    let port = front.local_addr().unwrap().port();
    let dropped = Arc::new(AtomicU64::new(0));
    let client: Arc<std::sync::Mutex<Option<SocketAddr>>> = Arc::default();

    let drop_it = {
        let dropped = Arc::clone(&dropped);
        move |state: &mut u64| {
            // xorshift64
            *state ^= *state << 13;
            *state ^= *state >> 7;
            *state ^= *state << 17;
            let hit = *state % 1000 < loss_per_mille;
            if hit {
                dropped.fetch_add(1, Ordering::Relaxed);
            }
            hit
        }
    };
    {
        let (front, back, client, drop_it) = (
            Arc::clone(&front),
            Arc::clone(&back),
            Arc::clone(&client),
            drop_it.clone(),
        );
        tokio::spawn(async move {
            let mut buf = vec![0u8; 2048];
            let mut state = 0x9E37_79B9_7F4A_7C15u64;
            while let Ok((n, from)) = front.recv_from(&mut buf).await {
                *client.lock().unwrap() = Some(from);
                if !drop_it(&mut state) {
                    let _ = back.send(&buf[..n]).await;
                }
            }
        });
    }
    tokio::spawn(async move {
        let mut buf = vec![0u8; 2048];
        let mut state = 0xD1B5_4A32_D192_ED03u64;
        while let Ok(n) = back.recv(&mut buf).await {
            let to = *client.lock().unwrap();
            if let Some(to) = to
                && !drop_it(&mut state)
            {
                let _ = front.send_to(&buf[..n], to).await;
            }
        }
    });
    (port, dropped)
}

/// ffmpeg (libsrt) caller -> 2% loss each way -> encrypted gammity listener: SRT recovers
/// the losses, the TS arrives without continuity errors.
#[tokio::test(flavor = "multi_thread")]
async fn interop_ffmpeg_with_two_percent_loss() {
    require!(have_ffmpeg_srt(), "ffmpeg with SRT");
    let port = free_udp_port();
    let reg = registry();
    let factory = SrtFactory::new(&listener(port, Some(PASS))).unwrap();
    let stats: Arc<SrtStats> = factory.stats();
    let mut sub = subscribe(&reg, factory);
    let (relay_port, dropped) = lossy_relay(format!("127.0.0.1:{port}").parse().unwrap(), 20).await;
    tokio::time::sleep(Duration::from_millis(200)).await;

    let url = format!(
        "srt://127.0.0.1:{relay_port}?{}",
        ffmpeg_query("caller", Some(PASS))
    );
    let mut peer = Peer(ffmpeg_send(&url, 4));
    let data = collect_until_idle(&mut sub, Duration::from_secs(3), Duration::from_secs(30)).await;
    assert!(
        peer.wait_exit(Duration::from_secs(5)).await,
        "ffmpeg did not finish"
    );
    assert!(
        dropped.load(Ordering::Relaxed) > 10,
        "relay dropped too little"
    );
    assert_clean_ts(
        &data,
        5 * fixture_packets(),
        "ffmpeg -> 2% loss -> listener",
    );
    assert!(stats.retransmitted.get() > 0, "no retransmissions counted");
    assert!(stats.lost.get() > 0, "no losses counted");
    eprintln!(
        "relay dropped {} datagrams; srt: packets={} lost={} retransmitted={} loss_reports={} dropped={}",
        dropped.load(Ordering::Relaxed),
        stats.packets.get(),
        stats.lost.get(),
        stats.retransmitted.get(),
        stats.loss_reports.get(),
        stats.dropped.get()
    );
}

/// gammity caller (AES-128) -> ffmpeg listener with a passphrase but no `pbkeylen`: the
/// libsrt listener adopts the caller's key length.
#[tokio::test(flavor = "multi_thread")]
async fn interop_caller_to_ffmpeg_listener_default_keylen() {
    require!(have_ffmpeg_srt(), "ffmpeg with SRT");
    let port = free_udp_port();
    let url = format!(
        "srt://127.0.0.1:{port}?{}",
        ffmpeg_query_no_keylen("listener", Some(PASS))
    );
    let mut peer = Peer(ffmpeg_send(&url, 1));
    tokio::time::sleep(Duration::from_millis(300)).await;
    let reg = registry();
    let mut sub = subscribe(&reg, SrtFactory::new(&caller(port, Some(PASS))).unwrap());
    let data = collect_until_idle(&mut sub, Duration::from_secs(3), Duration::from_secs(20)).await;
    assert!(peer.wait_exit(Duration::from_secs(5)).await);
    assert_clean_ts(
        &data,
        2 * fixture_packets(),
        "caller <- ffmpeg without pbkeylen",
    );
}

/// An encrypted ffmpeg caller without `pbkeylen` (ffmpeg's default) connects to an
/// encrypted listener: the listener takes the caller's key length. (srt-tokio could not do
/// this; libsrt can.) A second run with an explicit `pbkeylen` works as well.
#[tokio::test(flavor = "multi_thread")]
async fn interop_ffmpeg_caller_without_pbkeylen_connects() {
    require!(have_ffmpeg_srt(), "ffmpeg with SRT");
    let port = free_udp_port();
    let reg = registry();
    let factory = SrtFactory::new(&listener(port, Some(PASS))).unwrap();
    let stats = factory.stats();
    let mut sub = subscribe(&reg, factory);
    tokio::time::sleep(Duration::from_millis(200)).await;
    let url = format!(
        "srt://127.0.0.1:{port}?{}",
        ffmpeg_query_no_keylen("caller", Some(PASS))
    );
    let mut peer = Peer(ffmpeg_send(&url, 0));
    let data = collect_until_idle(&mut sub, Duration::from_secs(3), Duration::from_secs(20)).await;
    assert!(peer.wait_exit(Duration::from_secs(5)).await);
    assert_clean_ts(&data, fixture_packets(), "ffmpeg without pbkeylen");
    assert_eq!(stats.connections.get(), 1);

    let url = format!(
        "srt://127.0.0.1:{port}?{}",
        ffmpeg_query("caller", Some(PASS))
    );
    let mut peer = Peer(ffmpeg_send(&url, 0));
    let data = collect_until_idle(&mut sub, Duration::from_secs(3), Duration::from_secs(20)).await;
    assert!(peer.wait_exit(Duration::from_secs(5)).await);
    assert_clean_ts(&data, fixture_packets(), "ffmpeg with pbkeylen");
}

// ---------------------------------------------------------------------------------------
// input.resolve
// ---------------------------------------------------------------------------------------

fn bound_caller() -> gammity_config::model::Input {
    serde_json::from_value(serde_json::json!({
        "type": "srt", "id": "s", "mode": "caller", "latency_ms": 200,
        // Never contacted: the hook gives the address.
        "host": "192.0.2.1", "port": 9,
        "connect_timeout_s": 2,
        "resolve": { "hook": "provider" }
    }))
    .unwrap()
}

#[tokio::test(flavor = "multi_thread")]
async fn resolve_gives_address_streamid_and_passphrase_and_a_refusal_asks_again() {
    let mut bound = None;
    for _ in 0..20 {
        let port = free_udp_port();
        if let Ok(server) = SrtServer::bind(port, &peer_opts(Some(PASS)), None).await {
            bound = Some((port, server));
            break;
        }
    }
    let (port, mut server) = bound.expect("no free UDP port for the SRT listener");
    let url = format!("srt://127.0.0.1:{port}");
    // The first answer carries a passphrase the listener no longer takes.
    let resolver = common::Scripted::new(move |n| {
        common::target(
            &url,
            gammity_core::ResolvedCredentials {
                streamid: Some("#!::r=news".into()),
                passphrase: Some(if n == 0 { WRONG } else { PASS }.into()),
                ..Default::default()
            },
            true,
        )
    });
    let factory = common::bound(&bound_caller(), Arc::clone(&resolver));
    let reg = registry();
    let mut sub = common::subscribe_arc(&reg, &factory);
    // The first handshake fails on the passphrase, the second one is accepted.
    let first = tokio::time::timeout(TIMEOUT, server.next_request())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(first.stream_id().as_deref(), Some("#!::r=news"));
    assert!(first.accept().await.is_err());
    let conn = loop {
        let request = tokio::time::timeout(TIMEOUT, server.next_request())
            .await
            .unwrap()
            .unwrap();
        if let Ok(conn) = request.accept().await {
            break conn;
        }
    };
    assert_eq!(conn.stream_id().as_deref(), Some("#!::r=news"));
    send_fixture(&conn).await;
    let (got, _, _) = collect(&mut sub, fixture().len(), TIMEOUT).await;
    assert!(got == fixture(), "payload differs");
    let reasons = resolver.reasons();
    assert_eq!(reasons[0], gammity_core::ResolveReason::Start);
    assert_eq!(reasons[1], gammity_core::ResolveReason::Rejected);
    assert!(!factory.key().as_str().contains(PASS));
    let status = format!("{:?}", *sub.status().borrow());
    assert!(
        !status.contains(PASS) && !status.contains(WRONG),
        "{status}"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn a_resolved_srt_address_the_guard_refuses_is_never_contacted() {
    let port = free_udp_port();
    let url = format!("srt://localhost:{port}");
    let resolver = common::Scripted::new(move |_| {
        common::target(&url, gammity_core::ResolvedCredentials::default(), false)
    });
    let factory = common::bound(&bound_caller(), resolver);
    let reg = registry();
    let sub = common::subscribe_arc(&reg, &factory);
    let reason = common::failed_reason(&sub).await;
    assert!(reason.contains("address not allowed"), "{reason}");
}
