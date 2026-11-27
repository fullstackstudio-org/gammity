//! End-to-end tests of the UDP/RTP output: mock source -> passthrough stream -> output ->
//! a real socket (and `ffprobe` when it is installed).

#![allow(clippy::unwrap_used, clippy::needless_pass_by_value)]

use std::net::{Ipv4Addr, SocketAddr};
use std::sync::Arc;
use std::time::Duration;

use gammity_config::model::UdpOutput;
use gammity_core::mock::{MockSourceFactory, wait_until};
use gammity_core::{
    ApplyPlan, OutputId, OutputSpec, SourceRegistry, Supervisor, SupervisorConfig, TaskTracker,
    TsChunk,
};
use gammity_output::testing::{
    ffprobe_available, probe_codecs, read_fixture, spawn_feeder, stream_spec,
};
use gammity_output::{UdpOutputFactory, parse_rtp};
use gammity_ts::packet::TS_PACKET_SIZE;
use tokio::net::UdpSocket;

const WAIT: Duration = Duration::from_secs(10);

fn udp_config(port: u16, extra: serde_json::Value) -> UdpOutput {
    let mut v = serde_json::json!({ "id": "u1", "address": "127.0.0.1", "port": port });
    for (k, val) in extra.as_object().into_iter().flatten() {
        v[k] = val.clone();
    }
    serde_json::from_value(v).unwrap()
}

fn udp_spec(cfg: &UdpOutput) -> (OutputSpec, Arc<gammity_output::UdpOutputStats>) {
    let factory = UdpOutputFactory::new(cfg).unwrap();
    let stats = factory.stats();
    (
        OutputSpec {
            id: OutputId::new("u1"),
            fingerprint: 1,
            factory: Arc::new(factory),
        },
        stats,
    )
}

fn setup() -> (SourceRegistry, Supervisor) {
    let registry = SourceRegistry::new(TaskTracker::new());
    let sup = Supervisor::new(registry.clone(), SupervisorConfig::default());
    (registry, sup)
}

/// A receiving socket with a large buffer on a free loopback port.
async fn receiver() -> (UdpSocket, u16) {
    let sock = socket2::Socket::new(
        socket2::Domain::IPV4,
        socket2::Type::DGRAM,
        Some(socket2::Protocol::UDP),
    )
    .unwrap();
    let _ = sock.set_recv_buffer_size(4 << 20);
    sock.bind(&SocketAddr::new(Ipv4Addr::LOCALHOST.into(), 0).into())
        .unwrap();
    sock.set_nonblocking(true).unwrap();
    let sock = UdpSocket::from_std(sock.into()).unwrap();
    let port = sock.local_addr().unwrap().port();
    (sock, port)
}

/// Feeds the fixture once, 7 packets per chunk, paced so the loopback never overflows.
async fn feed_once(source: &MockSourceFactory, data: &[u8]) {
    assert!(wait_until(WAIT, || source.is_running()).await);
    // Give the output a moment to open its socket.
    tokio::time::sleep(Duration::from_millis(200)).await;
    for chunk in data.chunks(7 * TS_PACKET_SIZE) {
        source.feed(TsChunk::new_unchecked(
            bytes::Bytes::copy_from_slice(chunk),
            std::time::Instant::now(),
        ));
        tokio::time::sleep(Duration::from_millis(1)).await;
    }
}

/// Reads datagrams until `want` payload bytes arrived (after removing `header` bytes each).
async fn collect(sock: &UdpSocket, want: usize, header: usize) -> Vec<Vec<u8>> {
    let mut out = Vec::new();
    let mut got = 0;
    let mut buf = vec![0u8; 65536];
    while got < want {
        let n = tokio::time::timeout(WAIT, sock.recv(&mut buf))
            .await
            .expect("timed out waiting for datagrams")
            .unwrap();
        got += n - header;
        out.push(buf[..n].to_vec());
    }
    out
}

#[tokio::test]
async fn plain_udp_delivers_identical_ts_one_chunk_per_datagram() {
    let data = read_fixture("h264_aac_spts.ts");
    let (sock, port) = receiver().await;
    let (spec_out, stats) = udp_spec(&udp_config(port, serde_json::json!({})));
    let source = MockSourceFactory::new("mock://udp-plain");
    let (_r, mut sup) = setup();
    sup.apply(ApplyPlan::Add(stream_spec("s1", &source, vec![spec_out])))
        .await;

    feed_once(&source, &data).await;
    let datagrams = collect(&sock, data.len(), 0).await;
    assert!(
        datagrams
            .iter()
            .all(|d| d.len() <= 7 * TS_PACKET_SIZE && d.len() % TS_PACKET_SIZE == 0)
    );
    assert_eq!(datagrams.concat(), data);
    assert!(stats.datagrams.get() >= datagrams.len() as u64);
    sup.shutdown().await;
}

#[tokio::test]
async fn packets_per_datagram_splits_chunks() {
    let data = read_fixture("h264_aac_spts.ts");
    let (sock, port) = receiver().await;
    let (spec_out, _) = udp_spec(&udp_config(
        port,
        serde_json::json!({ "packets_per_datagram": 2 }),
    ));
    let source = MockSourceFactory::new("mock://udp-ppd");
    let (_r, mut sup) = setup();
    sup.apply(ApplyPlan::Add(stream_spec("s1", &source, vec![spec_out])))
        .await;

    feed_once(&source, &data).await;
    let datagrams = collect(&sock, data.len(), 0).await;
    assert!(datagrams.iter().all(|d| d.len() <= 2 * TS_PACKET_SIZE));
    assert_eq!(datagrams.concat(), data);
    sup.shutdown().await;
}

#[tokio::test]
async fn rtp_output_parsed_back_gives_identical_ts() {
    let data = read_fixture("h264_aac_spts.ts");
    let (sock, port) = receiver().await;
    let (spec_out, _) = udp_spec(&udp_config(port, serde_json::json!({ "rtp": true })));
    let source = MockSourceFactory::new("mock://udp-rtp");
    let (_r, mut sup) = setup();
    sup.apply(ApplyPlan::Add(stream_spec("s1", &source, vec![spec_out])))
        .await;

    feed_once(&source, &data).await;
    let datagrams = collect(&sock, data.len(), 12).await;
    let mut ts = Vec::new();
    let mut prev: Option<(u16, u32)> = None;
    let mut ssrc = None;
    for d in &datagrams {
        let (h, payload) = parse_rtp(d).expect("valid RTP");
        assert_eq!(h.payload_type, 33);
        assert!(payload.len() <= 7 * TS_PACKET_SIZE && payload.len() % TS_PACKET_SIZE == 0);
        assert_eq!(
            *ssrc.get_or_insert(h.ssrc),
            h.ssrc,
            "SSRC must stay constant"
        );
        if let Some((seq, t)) = prev {
            assert_eq!(h.seq, seq.wrapping_add(1), "sequence must increment by one");
            // Timestamps never run backwards (90 kHz, wrapping).
            assert!(h.timestamp.wrapping_sub(t) < u32::MAX / 2);
        }
        prev = Some((h.seq, h.timestamp));
        ts.extend_from_slice(payload);
    }
    assert_eq!(ts, data);
    sup.shutdown().await;
}

#[tokio::test]
async fn multicast_on_loopback_interface() {
    // Multicast routing differs per machine: skip quietly when the group cannot be joined.
    let group: Ipv4Addr = "239.255.77.12".parse().unwrap();
    let sock = socket2::Socket::new(
        socket2::Domain::IPV4,
        socket2::Type::DGRAM,
        Some(socket2::Protocol::UDP),
    )
    .unwrap();
    sock.set_reuse_address(true).unwrap();
    sock.bind(&SocketAddr::new(group.into(), 0).into()).unwrap();
    if sock
        .join_multicast_v4(&group, &Ipv4Addr::LOCALHOST)
        .is_err()
    {
        eprintln!("skipping: cannot join a multicast group on loopback here");
        return;
    }
    sock.set_nonblocking(true).unwrap();
    let port = sock.local_addr().unwrap().as_socket().unwrap().port();
    let sock = UdpSocket::from_std(sock.into()).unwrap();

    let data = read_fixture("h264_aac_spts.ts");
    let mut cfg = udp_config(
        port,
        serde_json::json!({ "address": "239.255.77.12", "ttl": 2, "interface": "127.0.0.1" }),
    );
    cfg.address = group.into();
    let (spec_out, _) = udp_spec(&cfg);
    let source = MockSourceFactory::new("mock://udp-mc");
    let (_r, mut sup) = setup();
    sup.apply(ApplyPlan::Add(stream_spec("s1", &source, vec![spec_out])))
        .await;
    feed_once(&source, &data).await;
    let got = tokio::time::timeout(Duration::from_secs(5), collect(&sock, 7 * 188, 0)).await;
    match got {
        Ok(datagrams) => assert_eq!(datagrams.concat()[..188], data[..188]),
        Err(_) => eprintln!("skipping: no multicast loopback delivery on this machine"),
    }
    sup.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn ffprobe_recognises_the_program_on_udp_and_on_rtp() {
    if !ffprobe_available() {
        eprintln!("skipping: ffprobe not installed");
        return;
    }
    for (rtp, scheme) in [(false, "udp"), (true, "rtp")] {
        let data = read_fixture("h264_aac_spts.ts");
        // Reserve a free port, then let ffprobe bind it.
        let (probe_port, _hold) = {
            let (s, p) = receiver().await;
            (p, s)
        };
        drop(_hold);
        let (spec_out, _) = udp_spec(&udp_config(probe_port, serde_json::json!({ "rtp": rtp })));
        let source = MockSourceFactory::new(&format!("mock://udp-probe-{scheme}"));
        let (_r, mut sup) = setup();
        sup.apply(ApplyPlan::Add(stream_spec("s1", &source, vec![spec_out])))
            .await;
        let feeder = spawn_feeder(source.clone(), data, 2000);

        let url = format!("{scheme}://127.0.0.1:{probe_port}?timeout=15000000");
        let codecs = probe_codecs(url, Duration::from_secs(30)).await;
        assert_eq!(
            codecs,
            Some(vec!["aac".to_owned(), "h264".to_owned()]),
            "ffprobe on {scheme}"
        );
        feeder.abort();
        sup.shutdown().await;
    }
}
