//! Tests of the SRT output: mock source -> passthrough stream -> SRT output -> SRT peers made
//! with `gammity-srt` (and `ffprobe` when it is installed with SRT support).

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::needless_pass_by_value
)]

use std::net::SocketAddr;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use gammity_config::model::SrtOutput;
use gammity_core::mock::{MockSourceFactory, wait_until};
use gammity_core::{
    ApplyPlan, OutputId, OutputSpec, SessionRegistry, SourceRegistry, Supervisor, SupervisorConfig,
    TaskTracker,
};
use gammity_output::testing::{probe_codecs, read_fixture, spawn_feeder, stream_spec};
use gammity_output::{SrtOutputFactory, SrtOutputStats};
use gammity_srt::{SrtConnection, SrtOptions, SrtPassphrase, SrtServer};
use gammity_ts::packet::TS_PACKET_SIZE;
use tokio::net::UdpSocket;

const PASS: &str = "gammity-out-pass";
const WAIT: Duration = Duration::from_secs(15);

fn free_port() -> u16 {
    std::net::UdpSocket::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port()
}

fn srt_config(extra: serde_json::Value) -> SrtOutput {
    let mut v = serde_json::json!({
        "id": "srt1", "latency_ms": 200, "passphrase": PASS, "connect_timeout_s": 2
    });
    for (k, val) in extra.as_object().into_iter().flatten() {
        v[k] = val.clone();
    }
    serde_json::from_value(v).unwrap()
}

fn peer_opts(streamid: Option<&str>) -> SrtOptions {
    SrtOptions {
        passphrase: Some(SrtPassphrase::new(PASS).unwrap()),
        latency: Duration::from_millis(200),
        connect_timeout: Duration::from_secs(2),
        local_ip: Some("127.0.0.1".parse().unwrap()),
        streamid: streamid.map(str::to_owned),
        ..SrtOptions::default()
    }
}

struct Running {
    sup: Supervisor,
    _registry: SourceRegistry,
    feeder: tokio::task::JoinHandle<()>,
    stats: Arc<SrtOutputStats>,
    sessions: SessionRegistry,
}

/// Starts a stream fed with the fixture at ~2 Mbit/s and one SRT output.
async fn start(cfg: &SrtOutput, name: &str) -> Running {
    start_gated(cfg, name, gammity_core::gate::SendGate::open()).await
}

async fn start_gated(cfg: &SrtOutput, name: &str, gate: gammity_core::gate::SendGate) -> Running {
    let sessions = SessionRegistry::new();
    let factory = SrtOutputFactory::new("s1", cfg, sessions.clone()).unwrap();
    let stats = factory.stats();
    let spec = OutputSpec {
        id: OutputId::new("srt1"),
        fingerprint: 1,
        factory: Arc::new(factory),
        gate,
    };
    let source = MockSourceFactory::new(name);
    let registry = SourceRegistry::new(TaskTracker::new());
    let mut sup = Supervisor::new(registry.clone(), SupervisorConfig::default());
    sup.apply(ApplyPlan::Add(stream_spec("s1", &source, vec![spec])))
        .await;
    assert!(wait_until(WAIT, || source.is_running()).await);
    let feeder = spawn_feeder(source, read_fixture("h264_aac_spts.ts"), 2000);
    Running {
        sup,
        _registry: registry,
        feeder,
        stats,
        sessions,
    }
}

impl Running {
    async fn stop(mut self) {
        self.feeder.abort();
        self.sup.shutdown().await;
    }
}

/// Connects to the output listener, retrying until it listens.
async fn connect_retry(remote: &str, opts: &SrtOptions) -> SrtConnection {
    tokio::time::timeout(WAIT, async {
        loop {
            match gammity_srt::connect(remote, opts).await {
                Ok(c) => return c,
                Err(_) => tokio::time::sleep(Duration::from_millis(100)).await,
            }
        }
    })
    .await
    .expect("output listener never accepted")
}

/// Receives at least `bytes` bytes; checks that every message is whole TS packets.
async fn receive(conn: &mut SrtConnection, bytes: usize) -> usize {
    let mut got = 0;
    while got < bytes {
        let msg = tokio::time::timeout(WAIT, conn.recv())
            .await
            .expect("no data from the SRT output")
            .expect("SRT output closed the connection");
        assert!(msg.len() <= 7 * TS_PACKET_SIZE);
        assert_eq!(msg.len() % TS_PACKET_SIZE, 0);
        assert_eq!(msg.first(), Some(&0x47));
        got += msg.len();
    }
    got
}

#[tokio::test(flavor = "multi_thread")]
async fn listener_serves_several_callers_as_sessions() {
    let port = free_port();
    let run = start(
        &srt_config(serde_json::json!({
            "mode": "listener", "host": "127.0.0.1", "port": port, "max_clients": 2
        })),
        "mock://srt-out-listener",
    )
    .await;
    let remote = format!("127.0.0.1:{port}");
    let mut a = connect_retry(&remote, &peer_opts(Some("viewer-a"))).await;
    let mut b = connect_retry(&remote, &peer_opts(Some("viewer-b"))).await;
    receive(&mut a, 100_000).await;
    receive(&mut b, 100_000).await;

    let sessions = run.sessions.snapshots();
    assert_eq!(sessions.len(), 2);
    let mut agents: Vec<_> = sessions
        .iter()
        .map(|s| s.peer_info.clone().unwrap_or_default())
        .collect();
    agents.sort();
    assert_eq!(agents, ["streamid=viewer-a", "streamid=viewer-b"]);
    assert!(
        sessions
            .iter()
            .all(|s| s.bytes_sent > 0 && s.remote.is_some())
    );

    // A third caller is refused during the handshake (max_clients 2).
    let third = gammity_srt::connect(&remote, &peer_opts(None)).await;
    assert!(
        matches!(
            third,
            Err(gammity_srt::SrtError::Rejected(
                gammity_srt::RejectKind::Busy
            ))
        ),
        "{third:?}"
    );
    // A wrong passphrase is refused and counted.
    let mut wrong = peer_opts(None);
    wrong.passphrase = Some(SrtPassphrase::new("not-the-passphrase").unwrap());
    assert!(gammity_srt::connect(&remote, &wrong).await.is_err());

    // When a caller leaves, its session goes away and a new caller gets in.
    drop(a);
    assert!(wait_until(WAIT, || run.sessions.len() == 1).await);
    let mut c = connect_retry(&remote, &peer_opts(Some("viewer-c"))).await;
    receive(&mut c, 50_000).await;
    assert_eq!(run.sessions.len(), 2);
    assert!(run.stats.rejected.get() >= 1);
    assert!(run.stats.connections.get() >= 3);
    drop(b);
    drop(c);
    assert!(wait_until(WAIT, || run.sessions.is_empty()).await);
    run.stop().await;
}

/// The fixture repeated 16 times with its continuity counters numbered again, so the looped
/// feed is continuous on every PID (each PID carries a multiple of 16 payload packets).
fn continuous_fixture() -> Vec<u8> {
    let one = read_fixture("h264_aac_spts.ts");
    let mut data = Vec::with_capacity(one.len() * 16);
    for _ in 0..16 {
        data.extend_from_slice(&one[..one.len() - one.len() % TS_PACKET_SIZE]);
    }
    let mut cc = std::collections::HashMap::<u16, u8>::new();
    for p in data.as_chunks_mut::<TS_PACKET_SIZE>().0 {
        let pid = (u16::from(p[1] & 0x1F) << 8) | u16::from(p[2]);
        let has_payload = p[3] & 0x10 != 0;
        let next = match (cc.get(&pid), has_payload) {
            (None, _) => 0,
            (Some(&c), true) => (c + 1) & 0x0F,
            (Some(&c), false) => c,
        };
        cc.insert(pid, next);
        p[3] = (p[3] & 0xF0) | next;
    }
    data
}

/// What one caller received, packet by packet.
#[derive(Default)]
struct Received {
    /// Packets per PID.
    pids: std::collections::BTreeMap<u16, usize>,
    /// Payload packets per PID.
    payload: std::collections::BTreeMap<u16, usize>,
    /// Continuity errors (a payload packet whose counter is not the previous one plus 1).
    cc_errors: usize,
    last_cc: std::collections::HashMap<u16, u8>,
}

impl Received {
    fn take(&mut self, msg: &[u8]) {
        for p in msg.as_chunks::<TS_PACKET_SIZE>().0 {
            assert_eq!(p[0], 0x47);
            let pid = (u16::from(p[1] & 0x1F) << 8) | u16::from(p[2]);
            *self.pids.entry(pid).or_default() += 1;
            let cc = p[3] & 0x0F;
            let has_payload = p[3] & 0x10 != 0;
            if has_payload {
                *self.payload.entry(pid).or_default() += 1;
            }
            if let Some(&last) = self.last_cc.get(&pid) {
                let want = if has_payload { (last + 1) & 0x0F } else { last };
                if cc != want {
                    self.cc_errors += 1;
                }
            }
            self.last_cc.insert(pid, cc);
        }
    }
}

/// Receives `bytes` bytes and tells what they were.
async fn receive_all(conn: &mut SrtConnection, bytes: usize) -> Received {
    let mut got = Received::default();
    let mut n = 0;
    while n < bytes {
        let msg = tokio::time::timeout(WAIT, conn.recv())
            .await
            .expect("no data from the SRT output")
            .expect("SRT output closed the connection");
        assert_eq!(msg.len() % TS_PACKET_SIZE, 0);
        got.take(&msg);
        n += msg.len();
    }
    got
}

#[tokio::test(flavor = "multi_thread")]
async fn callers_choose_their_tracks_through_the_stream_id() {
    const PAT: u16 = 0;
    const PMT: u16 = 0x1000;
    const VIDEO: u16 = 0x100;
    const AUDIO: u16 = 0x101;
    let port = free_port();
    let cfg = srt_config(serde_json::json!({
        "mode": "listener", "host": "127.0.0.1", "port": port
    }));
    let sessions = SessionRegistry::new();
    let factory = SrtOutputFactory::new("s1", &cfg, sessions.clone()).unwrap();
    let stats = factory.stats();
    let spec = OutputSpec {
        id: OutputId::new("srt1"),
        fingerprint: 1,
        factory: Arc::new(factory),
        gate: gammity_core::gate::SendGate::open(),
    };
    let source = MockSourceFactory::new("mock://srt-out-tracks");
    let registry = SourceRegistry::new(TaskTracker::new());
    let mut sup = Supervisor::new(registry.clone(), SupervisorConfig::default());
    sup.apply(ApplyPlan::Add(stream_spec("s1", &source, vec![spec])))
        .await;
    assert!(wait_until(WAIT, || source.is_running()).await);
    let feeder = gammity_output::testing::spawn_steady_feeder(source, continuous_fixture(), 2000);
    let remote = format!("127.0.0.1:{port}");

    // The video alone (access control syntax, other fields untouched), the audio alone (plain
    // query form), everything, and a selection that matches nothing.
    let mut video = connect_retry(&remote, &peer_opts(Some("#!::r=s1,u=ann,tracks=v1"))).await;
    let mut audio = connect_retry(&remote, &peer_opts(Some("s1?tracks=a1"))).await;
    let mut all = connect_retry(&remote, &peer_opts(Some("viewer"))).await;
    let mut none = connect_retry(&remote, &peer_opts(Some("tracks=a5"))).await;
    let (v, a, e, n) = tokio::join!(
        receive_all(&mut video, 150_000),
        receive_all(&mut audio, 30_000),
        receive_all(&mut all, 150_000),
        receive_all(&mut none, 3_000),
    );

    // Only the chosen PIDs, continuous; the PAT and PMT rewritten (SDT gone).
    assert_eq!(
        v.pids.keys().copied().collect::<Vec<_>>(),
        [PAT, VIDEO, PMT]
    );
    assert_eq!(v.cc_errors, 0, "video caller: continuity errors");
    // The PCR rides on the video PID: it keeps flowing as adaptation-only packets.
    assert!(a.payload.contains_key(&AUDIO));
    assert!(!a.payload.contains_key(&VIDEO));
    assert!(a.pids.keys().all(|p| [PAT, VIDEO, AUDIO, PMT].contains(p)));
    assert_eq!(a.cc_errors, 0, "audio caller: continuity errors");
    // The caller without a selection gets the stream as it is (SDT included).
    assert!(
        e.pids.contains_key(&VIDEO) && e.pids.contains_key(&AUDIO) && e.pids.contains_key(&0x11)
    );
    assert_eq!(e.cc_errors, 0, "unfiltered caller: continuity errors");
    // A selection that matches nothing: the PSI of an empty programme.
    assert!(
        n.payload.keys().all(|p| [PAT, PMT].contains(p)),
        "{:?}",
        n.payload
    );
    assert!(n.payload.contains_key(&PMT));

    // The selections show in the session records.
    let mut queries: Vec<_> = sessions.snapshots().into_iter().map(|s| s.query).collect();
    queries.sort();
    let q = |t: &str| vec![("tracks".to_owned(), t.to_owned())];
    assert_eq!(queries, [vec![], q("a1"), q("a5"), q("v1")]);
    assert_eq!(stats.selections.get(), 3);

    // A malformed selection is refused during the handshake, with a reason the caller sees.
    for bad in ["#!::r=s1,tracks=x1", "tracks=v1&alang=english"] {
        let refused = gammity_srt::connect(&remote, &peer_opts(Some(bad))).await;
        assert!(
            matches!(
                refused,
                Err(gammity_srt::SrtError::Rejected(
                    gammity_srt::RejectKind::BadRequest
                ))
            ),
            "{bad}: {refused:?}"
        );
    }
    assert_eq!(stats.bad_selections.get(), 2);
    assert_eq!(sessions.len(), 4);

    drop((video, audio, all, none));
    feeder.abort();
    sup.shutdown().await;
}

/// A UDP relay that forwards between a caller and `target` until `stall` is set, then
/// swallows everything (a peer that stopped answering).
async fn stallable_relay(target: SocketAddr) -> (u16, Arc<AtomicBool>) {
    let front = Arc::new(UdpSocket::bind("127.0.0.1:0").await.unwrap());
    let back = Arc::new(UdpSocket::bind("127.0.0.1:0").await.unwrap());
    back.connect(target).await.unwrap();
    let port = front.local_addr().unwrap().port();
    let stall = Arc::new(AtomicBool::new(false));
    let client: Arc<std::sync::Mutex<Option<SocketAddr>>> = Arc::default();
    {
        let (front, back, client, stall) = (
            Arc::clone(&front),
            Arc::clone(&back),
            Arc::clone(&client),
            Arc::clone(&stall),
        );
        tokio::spawn(async move {
            let mut buf = vec![0u8; 2048];
            while let Ok((n, from)) = front.recv_from(&mut buf).await {
                *client.lock().unwrap() = Some(from);
                if !stall.load(Ordering::Relaxed) {
                    let _ = back.send(&buf[..n]).await;
                }
            }
        });
    }
    {
        let stall = Arc::clone(&stall);
        tokio::spawn(async move {
            let mut buf = vec![0u8; 2048];
            while let Ok(n) = back.recv(&mut buf).await {
                let to = *client.lock().unwrap();
                if let Some(to) = to
                    && !stall.load(Ordering::Relaxed)
                {
                    let _ = front.send_to(&buf[..n], to).await;
                }
            }
        });
    }
    (port, stall)
}

#[tokio::test(flavor = "multi_thread")]
async fn stalled_caller_is_dropped_without_hindering_others() {
    let port = free_port();
    let run = start(
        &srt_config(serde_json::json!({
            "mode": "listener", "host": "127.0.0.1", "port": port
        })),
        "mock://srt-out-stall",
    )
    .await;
    let remote = format!("127.0.0.1:{port}");
    let mut healthy = connect_retry(&remote, &peer_opts(Some("healthy"))).await;
    let (relay_port, stall) = stallable_relay(remote.parse().unwrap()).await;
    let mut stalled = connect_retry(
        &format!("127.0.0.1:{relay_port}"),
        &peer_opts(Some("stalled")),
    )
    .await;
    receive(&mut healthy, 50_000).await;
    receive(&mut stalled, 50_000).await;
    assert_eq!(run.sessions.len(), 2);

    stall.store(true, Ordering::Relaxed);
    // The healthy caller keeps receiving at full speed while the other one hangs.
    let started = tokio::time::Instant::now();
    receive(&mut healthy, 500_000).await;
    assert!(
        started.elapsed() < Duration::from_secs(5),
        "healthy caller slowed down"
    );
    // libsrt drops the silent peer after the peer idle timeout (5 s); its session goes.
    assert!(wait_until(Duration::from_secs(15), || run.sessions.len() == 1).await);
    let left = run.sessions.snapshots();
    assert_eq!(left[0].peer_info.as_deref(), Some("streamid=healthy"));
    receive(&mut healthy, 100_000).await;
    run.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn caller_pushes_and_reconnects() {
    let port = free_port();
    let run = start(
        &srt_config(serde_json::json!({
            "mode": "caller", "host": "127.0.0.1", "port": port
        })),
        "mock://srt-out-caller",
    )
    .await;
    for round in 1..=2u64 {
        let mut server = SrtServer::bind(port, &peer_opts(None), None).await.unwrap();
        let request = tokio::time::timeout(WAIT, server.next_request())
            .await
            .expect("output never called")
            .unwrap();
        let mut conn = request.accept().await.unwrap();
        receive(&mut conn, 100_000).await;
        assert_eq!(run.stats.connections.get(), round);
        drop(conn);
        drop(server);
        assert!(wait_until(WAIT, || run.stats.disconnects.get() == round).await);
    }
    assert!(run.stats.chunks.get() > 0);
    assert!(run.stats.packets.get() > 0);
    run.stop().await;
}

static GATE_NOW: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1_000);

fn gate_now() -> u64 {
    GATE_NOW.load(std::sync::atomic::Ordering::SeqCst)
}

/// Task 15.7: a caller whose gate is closed does not call; it calls once the gate opens, and
/// ends the session within the stop budget once the gate's deadline passes.
#[tokio::test(flavor = "multi_thread")]
async fn a_gated_caller_calls_only_while_its_gate_is_open() {
    let port = free_port();
    let gates = gammity_core::gate::Gates::new(gate_now);
    let cell = gates.cell("s1/srt1");
    let run = start_gated(
        &srt_config(serde_json::json!({
            "mode": "caller", "host": "127.0.0.1", "port": port
        })),
        "mock://srt-out-gated",
        gates.gate("s1/srt1"),
    )
    .await;
    let mut server = SrtServer::bind(port, &peer_opts(None), None).await.unwrap();
    assert!(
        tokio::time::timeout(Duration::from_millis(1500), server.next_request())
            .await
            .is_err(),
        "no call while the gate is closed"
    );
    assert_eq!(run.stats.attempts.get(), 0);
    cell.set_until(gate_now() + 60_000);
    let request = tokio::time::timeout(WAIT, server.next_request())
        .await
        .expect("output never called")
        .unwrap();
    let mut conn = request.accept().await.unwrap();
    receive(&mut conn, 50_000).await;
    GATE_NOW.fetch_add(120_000, std::sync::atomic::Ordering::SeqCst);
    let closed = std::time::Instant::now();
    // The session ends (libsrt may deliver what it already holds first).
    let ended = tokio::time::timeout(Duration::from_secs(3), async {
        while conn.recv().await.is_some() {}
    })
    .await;
    assert!(ended.is_ok(), "the session stayed open");
    assert!(closed.elapsed() < Duration::from_secs(3));
    assert!(
        tokio::time::timeout(Duration::from_millis(1500), server.next_request())
            .await
            .is_err(),
        "no new call after the deadline"
    );
    run.stop().await;
}

/// ffprobe with SRT support, if installed.
fn ffprobe_srt() -> bool {
    std::process::Command::new("ffprobe")
        .args(["-hide_banner", "-protocols"])
        .output()
        .is_ok_and(|o| {
            String::from_utf8_lossy(&o.stdout)
                .lines()
                .any(|l| l.trim() == "srt")
        })
}

#[tokio::test(flavor = "multi_thread")]
async fn ffprobe_plays_the_listener_output() {
    if !ffprobe_srt() {
        eprintln!("skipping: ffprobe with SRT not available");
        return;
    }
    let port = free_port();
    let run = start(
        &srt_config(serde_json::json!({
            "mode": "listener", "host": "127.0.0.1", "port": port
        })),
        "mock://srt-out-ffprobe-l",
    )
    .await;
    tokio::time::sleep(Duration::from_millis(300)).await;
    // No pbkeylen on the ffprobe side: the listener takes the caller's default.
    let url = format!("srt://127.0.0.1:{port}?mode=caller&latency=200000&passphrase={PASS}");
    let codecs = probe_codecs(url, Duration::from_secs(20)).await;
    assert_eq!(
        codecs.as_deref(),
        Some(&["aac".to_owned(), "h264".to_owned()][..])
    );
    run.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn ffprobe_plays_the_caller_output() {
    if !ffprobe_srt() {
        eprintln!("skipping: ffprobe with SRT not available");
        return;
    }
    let port = free_port();
    let url = format!(
        "srt://127.0.0.1:{port}?mode=listener&latency=200000&passphrase={PASS}&pbkeylen=32"
    );
    let probe = tokio::spawn(probe_codecs(url, Duration::from_secs(20)));
    tokio::time::sleep(Duration::from_millis(500)).await;
    let run = start(
        &srt_config(serde_json::json!({
            "mode": "caller", "host": "127.0.0.1", "port": port
        })),
        "mock://srt-out-ffprobe-c",
    )
    .await;
    let codecs = probe.await.unwrap();
    assert_eq!(
        codecs.as_deref(),
        Some(&["aac".to_owned(), "h264".to_owned()][..])
    );
    run.stop().await;
}
