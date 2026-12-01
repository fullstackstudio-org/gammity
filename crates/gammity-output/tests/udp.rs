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
            gate: gammity_core::gate::SendGate::open(),
        },
        stats,
    )
}

/// `GAMMITY_TEST_NET_TXTIME=1` runs these tests with `settings.net.txtime` on (run them in a
/// network namespace whose `lo` has an `fq` qdisc to exercise kernel pacing; elsewhere every
/// output falls back to the user-space pacer).
fn txtime_on() -> bool {
    std::env::var_os("GAMMITY_TEST_NET_TXTIME").is_some_and(|v| v == "1")
}

fn setup() -> (SourceRegistry, Supervisor) {
    if txtime_on() {
        gammity_core::tuning::set_net_txtime(true);
    }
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

/// Large input chunks (like a batched SRT read) become bursts of many stream chunks; the
/// output sends each burst in batches and must keep every datagram, in order.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn bursts_are_sent_complete_and_in_order() {
    let data = read_fixture("h264_aac_spts.ts");
    let (sock, port) = receiver().await;
    let (spec_out, stats) = udp_spec(&udp_config(port, serde_json::json!({})));
    let source = MockSourceFactory::new("mock://udp-burst");
    let (_r, mut sup) = setup();
    sup.apply(ApplyPlan::Add(stream_spec("s1", &source, vec![spec_out])))
        .await;
    assert!(wait_until(WAIT, || source.is_running()).await);
    tokio::time::sleep(Duration::from_millis(200)).await;
    let reader = tokio::spawn(async move { collect(&sock, data.len(), 0).await });
    let data = read_fixture("h264_aac_spts.ts");
    // 140 packets (20 datagrams) per input chunk, every 5 ms.
    for chunk in data.chunks(140 * TS_PACKET_SIZE) {
        source.feed(TsChunk::new_unchecked(
            bytes::Bytes::copy_from_slice(chunk),
            std::time::Instant::now(),
        ));
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    let datagrams = reader.await.unwrap();
    assert!(
        datagrams
            .iter()
            .all(|d| d.len() <= 7 * TS_PACKET_SIZE && d.len() % TS_PACKET_SIZE == 0)
    );
    assert_eq!(datagrams.concat(), data);
    assert_eq!(stats.datagrams.get(), datagrams.len() as u64);
    assert_eq!(stats.send_errors.get(), 0);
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

#[tokio::test]
async fn ts_size_204_appends_zero_bytes_to_every_packet() {
    let data = read_fixture("h264_aac_spts.ts");
    let (sock, port) = receiver().await;
    let (spec_out, _) = udp_spec(&udp_config(port, serde_json::json!({ "ts_size": 204 })));
    let source = MockSourceFactory::new("mock://udp-204");
    let (_r, mut sup) = setup();
    sup.apply(ApplyPlan::Add(stream_spec("s1", &source, vec![spec_out])))
        .await;

    feed_once(&source, &data).await;
    let want = data.len() / TS_PACKET_SIZE * 204;
    let datagrams = collect(&sock, want, 0).await;
    let mut ts = Vec::new();
    for d in &datagrams {
        assert!(d.len() <= 7 * 204 && d.len() % 204 == 0, "{}", d.len());
        for p in d.chunks(204) {
            assert_eq!(p[0], 0x47);
            assert!(p[188..].iter().all(|&b| b == 0));
            ts.extend_from_slice(&p[..188]);
        }
    }
    assert_eq!(ts, data);
    sup.shutdown().await;
}

/// Positions and PCRs of every PCR packet in a received CBR capture.
fn pcrs(capture: &[u8]) -> Vec<(u64, u16, gammity_ts::pcr::Pcr, bool)> {
    capture
        .chunks(TS_PACKET_SIZE)
        .enumerate()
        .filter_map(|(n, p)| {
            let p = gammity_ts::packet::TsPacket::from_slice(p)?;
            Some((n as u64, p.pid(), p.pcr()?, p.discontinuity()))
        })
        .collect()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn cbr_output_is_padded_to_the_bitrate_with_pcrs_on_the_grid() {
    const KBPS: u64 = 3000;
    let data = read_fixture("h264_aac_spts.ts");
    let (sock, port) = receiver().await;
    let (spec_out, stats) = udp_spec(&udp_config(port, serde_json::json!({ "cbr_kbps": KBPS })));
    let source = MockSourceFactory::new("mock://udp-cbr");
    let (_r, mut sup) = setup();
    sup.apply(ApplyPlan::Add(stream_spec("s1", &source, vec![spec_out])))
        .await;
    let feeder = spawn_feeder(source.clone(), data, 1000);

    // Skip the first datagrams (start-up), then capture two seconds.
    let mut buf = vec![0u8; 65536];
    for _ in 0..50 {
        tokio::time::timeout(WAIT, sock.recv(&mut buf))
            .await
            .unwrap()
            .unwrap();
    }
    let start = std::time::Instant::now();
    let mut capture = Vec::new();
    let mut datagrams = 0u64;
    while start.elapsed() < Duration::from_secs(2) {
        let n = tokio::time::timeout(WAIT, sock.recv(&mut buf))
            .await
            .unwrap()
            .unwrap();
        assert_eq!(n, 7 * TS_PACKET_SIZE, "CBR datagrams are always full");
        capture.extend_from_slice(&buf[..n]);
        datagrams += 1;
    }
    let elapsed = start.elapsed().as_secs_f64();
    feeder.abort();

    #[allow(clippy::cast_precision_loss)]
    let kbps = (datagrams * 7 * 188 * 8) as f64 / elapsed / 1000.0;
    // Loopback timing in a test process: a loose bound (the 0.1 % check runs over 60 s on
    // the VM, see docs/decisions/cbr-pacer.md).
    #[allow(clippy::cast_precision_loss)]
    let target = KBPS as f64;
    assert!((kbps - target).abs() < target * 0.03, "{kbps} kbit/s");

    // PCRs fit their position exactly (to one 27 MHz tick) between discontinuities.
    let seen = pcrs(&capture);
    assert!(seen.len() > 10, "{} PCRs", seen.len());
    let mut checked = 0;
    for pair in seen.windows(2) {
        let ((n1, pid1, p1, _), (n2, pid2, p2, disc)) = (pair[0], pair[1]);
        if pid1 != pid2 || disc {
            continue;
        }
        let expected = u128::from(n2 - n1) * 1504 * 27_000_000 / (u128::from(KBPS) * 1000);
        let got = u128::from(p2.ticks_since(p1));
        assert!(
            got.abs_diff(expected) <= 1,
            "PCR {got} vs {expected} at {n2}"
        );
        checked += 1;
    }
    assert!(checked > 5);
    let cbr = stats.cbr.load_full().expect("CBR stats");
    assert!(cbr.null_packets.get() > 0);
    assert!(cbr.payload_packets.get() > 0);
    assert!(cbr.pcr_restamped.get() > 0);
    assert_eq!(cbr.dropped_packets.get(), 0);
    let pacing = stats.pacing.load_full().expect("pacing status");
    if txtime_on() && std::env::var_os("GAMMITY_TEST_EXPECT_KERNEL_PACING").is_some() {
        assert!(pacing.starts_with("kernel"), "{pacing}");
    } else if !txtime_on() {
        assert_eq!(pacing.as_str(), "user space");
    }
    sup.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn cbr_overrun_is_counted_and_bounded() {
    let data = read_fixture("h264_aac_spts.ts");
    let (_sock, port) = receiver().await;
    // 200 kbit/s target, fed at 2 Mbit/s: the queue fills, then packets are dropped.
    let (spec_out, stats) = udp_spec(&udp_config(
        port,
        serde_json::json!({ "cbr_kbps": 200, "cbr_buffer_ms": 100 }),
    ));
    let source = MockSourceFactory::new("mock://udp-cbr-over");
    let (_r, mut sup) = setup();
    sup.apply(ApplyPlan::Add(stream_spec("s1", &source, vec![spec_out])))
        .await;
    let feeder = spawn_feeder(source.clone(), data, 2000);
    assert!(
        wait_until(WAIT, || stats
            .cbr
            .load()
            .as_ref()
            .is_some_and(|c| c.dropped_packets.get() > 100))
        .await
    );
    feeder.abort();
    let cbr = stats.cbr.load_full().unwrap();
    assert!(cbr.overruns.get() >= 1);
    sup.shutdown().await;
}

#[tokio::test]
async fn sap_announces_the_stream_on_the_sap_group() {
    // Needs multicast on loopback; skip quietly when the group cannot be joined.
    let group: Ipv4Addr = "224.2.127.254".parse().unwrap();
    let sock = socket2::Socket::new(
        socket2::Domain::IPV4,
        socket2::Type::DGRAM,
        Some(socket2::Protocol::UDP),
    )
    .unwrap();
    sock.set_reuse_address(true).unwrap();
    #[cfg(unix)]
    let _ = sock.set_reuse_port(true);
    if sock
        .bind(&SocketAddr::new(group.into(), 9875).into())
        .is_err()
        || sock
            .join_multicast_v4(&group, &Ipv4Addr::LOCALHOST)
            .is_err()
    {
        eprintln!("skipping: cannot join the SAP group on loopback here");
        return;
    }
    sock.set_nonblocking(true).unwrap();
    let sock = UdpSocket::from_std(sock.into()).unwrap();

    let mut cfg = udp_config(
        40_000,
        serde_json::json!({
            "address": "239.255.77.13", "ttl": 1, "interface": "127.0.0.1",
            "sap": true, "join": true
        }),
    );
    cfg.address = "239.255.77.13".parse().unwrap();
    let factory = UdpOutputFactory::new(&cfg)
        .unwrap()
        .with_session_name(Some("SAP test channel".into()));
    let stats = factory.stats();
    let spec_out = OutputSpec {
        id: OutputId::new("u1"),
        fingerprint: 1,
        factory: Arc::new(factory),
        gate: gammity_core::gate::SendGate::open(),
    };
    let source = MockSourceFactory::new("mock://udp-sap");
    let (_r, mut sup) = setup();
    sup.apply(ApplyPlan::Add(stream_spec("s1", &source, vec![spec_out])))
        .await;

    let mut buf = vec![0u8; 2048];
    let deadline = std::time::Instant::now() + Duration::from_secs(5);
    let mut found = None;
    while std::time::Instant::now() < deadline {
        let Ok(Ok(n)) = tokio::time::timeout(Duration::from_secs(1), sock.recv(&mut buf)).await
        else {
            continue;
        };
        let text = String::from_utf8_lossy(&buf[..n]).into_owned();
        if text.contains("s=SAP test channel") {
            found = Some((buf[0], text));
            break;
        }
    }
    match found {
        Some((flags, text)) => {
            assert_eq!(flags & 0xE4, 0x20, "SAP v1 announcement");
            assert!(text.contains("c=IN IP4 239.255.77.13/1"), "{text}");
            assert!(text.contains("m=video 40000 udp mpeg"), "{text}");
            assert!(stats.sap_announcements.get() >= 1);
        }
        None => eprintln!("skipping: no multicast loopback delivery on this machine"),
    }
    sup.shutdown().await;
}

fn pre_shaped_spec(port: u16, bitrate_bps: u64, fingerprint: u64) -> OutputSpec {
    let factory = UdpOutputFactory::new(&udp_config(
        port,
        serde_json::json!({ "cbr_kbps": 1000, "cbr_buffer_ms": 3000 }),
    ))
    .unwrap()
    .with_pre_shaped(bitrate_bps);
    OutputSpec {
        id: OutputId::new("u1"),
        fingerprint,
        factory: Arc::new(factory),
        gate: gammity_core::gate::SendGate::open(),
    }
}

/// A pre-shaped (multiplex) UDP output that is replaced (its bitrate changed, so its
/// fingerprint did) hands its pacer flow and its bus position to its successor: the packets
/// still queued in the pacer and the chunks published between the stop of the old output and
/// the start of the new one all go out, once and in order.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_replaced_pre_shaped_output_loses_no_packet() {
    const PID: u16 = 0x100;
    let (sock, port) = receiver().await;
    let source = MockSourceFactory::new("mock://udp-handover");
    let (_r, mut sup) = setup();
    // 2 Mbit/s out while about 4 to 5 Mbit/s come in: the pacer queue (3 s deep) fills up
    // to several hundred packets before the output is replaced.
    let base = stream_spec("s1", &source, vec![pre_shaped_spec(port, 2_000_000, 1)]);
    sup.apply(ApplyPlan::Add(base.clone())).await;
    assert!(wait_until(WAIT, || source.is_running()).await);
    tokio::time::sleep(Duration::from_millis(200)).await;

    let feeding = {
        let source = source.clone();
        tokio::spawn(async move {
            for i in 0..400u64 {
                source.feed(gammity_core::mock::chunk(PID, i * 7, 7));
                tokio::time::sleep(Duration::from_millis(2)).await;
            }
        })
    };
    tokio::time::sleep(Duration::from_millis(300)).await;
    let mut next = base.clone();
    next.outputs = vec![pre_shaped_spec(port, 8_000_000, 2)];
    sup.apply(ApplyPlan::ReconcileOutputs(next)).await;
    feeding.await.unwrap();

    let mut seqs = Vec::new();
    let mut buf = vec![0u8; 65536];
    while let Ok(Ok(n)) = tokio::time::timeout(Duration::from_secs(1), sock.recv(&mut buf)).await {
        for p in buf[..n].as_chunks::<TS_PACKET_SIZE>().0 {
            if let Some(s) = gammity_core::mock::seq(p) {
                seqs.push(s);
            }
        }
    }
    sup.shutdown().await;
    let missing: Vec<u64> = (0..400 * 7).filter(|s| !seqs.contains(s)).collect();
    assert!(
        missing.is_empty(),
        "{} of {} packets missing, first {:?}",
        missing.len(),
        400 * 7,
        &missing[..missing.len().min(10)]
    );
    assert!(
        seqs.windows(2).all(|w| w[1] == w[0] + 1),
        "packets out of order or duplicated"
    );
}

/// A pre-shaped output whose component filter changes must not adopt its predecessor's bus
/// receiver: that one carries the old filter. Here the old output passes PID 0x14 (no filter)
/// and the new one removes the TDT/TOT PID: nothing of PID 0x14 that is fed after the
/// replacement may arrive.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_pre_shaped_output_with_a_new_filter_does_not_adopt_the_old_one() {
    const PID: u16 = 0x14;
    let (sock, port) = receiver().await;
    let source = MockSourceFactory::new("mock://udp-handover-filter");
    let (_r, mut sup) = setup();
    let base = stream_spec("s1", &source, vec![pre_shaped_spec(port, 8_000_000, 1)]);
    sup.apply(ApplyPlan::Add(base.clone())).await;
    assert!(wait_until(WAIT, || source.is_running()).await);
    tokio::time::sleep(Duration::from_millis(200)).await;
    for i in 0..20u64 {
        source.feed(gammity_core::mock::chunk(PID, i * 7, 7));
        tokio::time::sleep(Duration::from_millis(2)).await;
    }
    tokio::time::sleep(Duration::from_millis(300)).await;

    let filter: gammity_config::model::ComponentFilter =
        serde_json::from_value(serde_json::json!({ "drop": ["tdt", "tot"] })).unwrap();
    let mut filtered = pre_shaped_spec(port, 8_000_000, 2);
    filtered.factory = gammity_core::filtered_output(
        filtered.factory,
        gammity_output::filter::component_filter(&filter),
    );
    let mut next = base.clone();
    next.outputs = vec![filtered];
    sup.apply(ApplyPlan::ReconcileOutputs(next)).await;
    tokio::time::sleep(Duration::from_millis(500)).await;
    for i in 100..120u64 {
        source.feed(gammity_core::mock::chunk(PID, i * 7, 7));
        tokio::time::sleep(Duration::from_millis(2)).await;
    }

    let mut seqs = Vec::new();
    let mut buf = vec![0u8; 65536];
    while let Ok(Ok(n)) = tokio::time::timeout(Duration::from_secs(1), sock.recv(&mut buf)).await {
        for p in buf[..n].as_chunks::<TS_PACKET_SIZE>().0 {
            if let Some(s) = gammity_core::mock::seq(p) {
                seqs.push(s);
            }
        }
    }
    sup.shutdown().await;
    assert!(
        seqs.iter().any(|s| *s < 20 * 7),
        "the unfiltered output delivered PID 0x14"
    );
    let leaked: Vec<u64> = seqs.into_iter().filter(|s| *s >= 100 * 7).collect();
    assert!(
        leaked.is_empty(),
        "the new filter is ignored: {} packets of PID 0x14 after the change",
        leaked.len()
    );
}

static GATE_NOW: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1_000);
/// Tests that move `GATE_NOW` or change `settings.udp_flush_ms` run one at a time.
static GATE_TESTS: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

fn gate_now() -> u64 {
    GATE_NOW.load(std::sync::atomic::Ordering::SeqCst)
}

/// Counts the datagrams that arrive within `window`.
async fn count_for(sock: &UdpSocket, window: Duration) -> usize {
    let mut buf = vec![0u8; 65536];
    let mut n = 0;
    let end = tokio::time::Instant::now() + window;
    while let Ok(Ok(_)) = tokio::time::timeout_at(end, sock.recv(&mut buf)).await {
        n += 1;
    }
    n
}

/// Task 15.7: a gated output sends nothing while its gate is closed, sends once it opens,
/// and stops by itself when the gate's deadline passes (no event, no restart), on the direct
/// path and on the CBR path (whose pacer keeps sending padding on its own clock).
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_closed_gate_sends_nothing_and_a_lapsed_one_stops_by_itself() {
    let _serial = GATE_TESTS.lock().await;
    for extra in [
        serde_json::json!({}),
        serde_json::json!({ "cbr_kbps": 2000 }),
    ] {
        let (sock, port) = receiver().await;
        let gates = gammity_core::gate::Gates::new(gate_now);
        let cell = gates.cell("s1/u1");
        let cfg = udp_config(port, extra.clone());
        let factory = UdpOutputFactory::new(&cfg).unwrap();
        let stats = factory.stats();
        let spec_out = OutputSpec {
            id: OutputId::new("u1"),
            fingerprint: 1,
            factory: Arc::new(factory),
            gate: gates.gate("s1/u1"),
        };
        let source = MockSourceFactory::new("mock://udp-gate");
        let (_r, mut sup) = setup();
        sup.apply(ApplyPlan::Add(stream_spec("s1", &source, vec![spec_out])))
            .await;
        assert!(wait_until(WAIT, || source.is_running()).await);
        let data = read_fixture("h264_aac_spts.ts");
        let feeder = {
            let source = source.clone();
            tokio::spawn(async move {
                loop {
                    for chunk in data.chunks(7 * TS_PACKET_SIZE) {
                        source.feed(TsChunk::new_unchecked(
                            bytes::Bytes::copy_from_slice(chunk),
                            std::time::Instant::now(),
                        ));
                        tokio::time::sleep(Duration::from_millis(2)).await;
                    }
                }
            })
        };
        // Closed (a new cell): nothing leaves.
        assert_eq!(
            count_for(&sock, Duration::from_millis(500)).await,
            0,
            "{extra}"
        );
        // Open until a deadline: it sends.
        cell.set_until(gate_now() + 60_000);
        assert!(
            count_for(&sock, Duration::from_millis(500)).await > 0,
            "{extra}"
        );
        // The deadline passes: it stops within a flush, without being told.
        GATE_NOW.fetch_add(120_000, std::sync::atomic::Ordering::SeqCst);
        tokio::time::sleep(Duration::from_millis(100)).await;
        let _ = count_for(&sock, Duration::from_millis(50)).await;
        assert_eq!(
            count_for(&sock, Duration::from_millis(500)).await,
            0,
            "{extra}"
        );
        assert!(stats.gated_datagrams.get() > 0 || extra.get("cbr_kbps").is_none());
        feeder.abort();
        sup.shutdown().await;
        GATE_NOW.store(1_000, std::sync::atomic::Ordering::SeqCst);
    }
}

/// A TS packet of `pid` with payload and continuity counter `cc`.
fn ts_packet(pid: u16, cc: u8) -> [u8; TS_PACKET_SIZE] {
    let mut p = [0xFFu8; TS_PACKET_SIZE];
    p[0] = 0x47;
    p[1] = ((pid >> 8) as u8) & 0x1F;
    p[2] = (pid & 0xFF) as u8;
    p[3] = 0x10 | (cc & 0x0F);
    p
}

/// Task 15.12: on the active gate of a hot-standby pair (all cells open or all closed) a
/// passive output sends zero datagrams, keeps its socket, and resumes within one flush
/// interval of the switch to active; after the resume the continuity counters run on
/// without a break (one jump at the resume, as after a restart of the output).
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_passive_standby_output_sends_nothing_and_resumes_at_once() {
    let (sock, port) = receiver().await;
    let gates = gammity_core::gate::Gates::new(gate_now);
    gates.set_all(gammity_core::gate::CLOSED);
    let cfg = udp_config(port, serde_json::json!({}));
    let factory = UdpOutputFactory::new(&cfg).unwrap();
    let stats = factory.stats();
    let spec_out = OutputSpec {
        id: OutputId::new("u1"),
        fingerprint: 1,
        factory: Arc::new(factory),
        gate: gates.gate("s1/u1"),
    };
    let source = MockSourceFactory::new("mock://udp-standby");
    let (_r, mut sup) = setup();
    sup.apply(ApplyPlan::Add(stream_spec("s1", &source, vec![spec_out])))
        .await;
    assert!(wait_until(WAIT, || source.is_running()).await);
    let feeder = {
        let source = source.clone();
        tokio::spawn(async move {
            let mut cc = 0u8;
            loop {
                let mut chunk = Vec::with_capacity(7 * TS_PACKET_SIZE);
                for _ in 0..7 {
                    chunk.extend_from_slice(&ts_packet(0x100, cc));
                    cc = (cc + 1) & 0x0F;
                }
                source.feed(TsChunk::new_unchecked(
                    bytes::Bytes::from(chunk),
                    std::time::Instant::now(),
                ));
                tokio::time::sleep(Duration::from_millis(2)).await;
            }
        })
    };
    // Passive: nothing leaves, the output keeps running.
    assert_eq!(count_for(&sock, Duration::from_millis(600)).await, 0);
    assert_eq!(stats.datagrams.get(), 0);
    // Active: the first datagram arrives within a flush interval.
    let switched = tokio::time::Instant::now();
    gates.set_all(gammity_core::gate::OPEN);
    let mut buf = vec![0u8; 65536];
    let n = tokio::time::timeout(Duration::from_secs(2), sock.recv(&mut buf))
        .await
        .expect("a datagram after the switch")
        .unwrap();
    assert!(
        switched.elapsed() < Duration::from_millis(100),
        "resumed after {:?}",
        switched.elapsed()
    );
    // The counters run on from the first resumed packet.
    let mut last: Option<u8> = None;
    let mut packets = 0;
    let mut breaks = 0;
    let mut check = |data: &[u8]| {
        for p in data.chunks(TS_PACKET_SIZE) {
            let cc = p[3] & 0x0F;
            if let Some(prev) = last
                && cc != (prev + 1) & 0x0F
            {
                breaks += 1;
            }
            last = Some(cc);
            packets += 1;
        }
    };
    check(&buf[..n]);
    let end = tokio::time::Instant::now() + Duration::from_millis(300);
    while let Ok(Ok(n)) = tokio::time::timeout_at(end, sock.recv(&mut buf)).await {
        check(&buf[..n]);
    }
    assert!(packets > 100, "{packets} packets");
    assert_eq!(breaks, 0, "continuity breaks after the resume");
    // Passive again: it stops within a flush.
    gates.set_all(gammity_core::gate::CLOSED);
    tokio::time::sleep(Duration::from_millis(50)).await;
    let _ = count_for(&sock, Duration::from_millis(30)).await;
    assert_eq!(count_for(&sock, Duration::from_millis(400)).await, 0);
    feeder.abort();
    sup.shutdown().await;
}

/// `source_address` (task 15.12): the datagrams leave with it. Linux only: there the whole
/// of 127.0.0.0/8 is local, so 127.0.0.2 can be bound without configuring anything.
#[cfg(target_os = "linux")]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn source_address_is_the_source_of_the_datagrams() {
    let (sock, port) = receiver().await;
    let cfg = udp_config(port, serde_json::json!({ "source_address": "127.0.0.2" }));
    let (spec_out, _stats) = udp_spec(&cfg);
    let source = MockSourceFactory::new("mock://udp-source-address");
    let (_r, mut sup) = setup();
    sup.apply(ApplyPlan::Add(stream_spec("s1", &source, vec![spec_out])))
        .await;
    let data = read_fixture("h264_aac_spts.ts");
    feed_once(&source, &data).await;
    let mut buf = vec![0u8; 65536];
    let (_, from) = tokio::time::timeout(WAIT, sock.recv_from(&mut buf))
        .await
        .expect("a datagram")
        .unwrap();
    assert_eq!(from.ip(), std::net::IpAddr::from([127, 0, 0, 2]));
    sup.shutdown().await;
}

/// Puts `settings.udp_flush_ms` back when a test ends, also when it fails.
struct FlushMs;

impl Drop for FlushMs {
    fn drop(&mut self) {
        gammity_core::tuning::set_udp_flush_ms(gammity_core::tuning::DEFAULT_UDP_FLUSH_MS);
    }
}

/// A fence that lapses while the direct path holds a batch (a burst from a read window):
/// the held datagrams and the rest of the burst are dropped and counted, none of it leaves.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_gate_closing_mid_batch_drops_the_whole_batch() {
    let _serial = GATE_TESTS.lock().await;
    let _guard = FlushMs;
    let (sock, port) = receiver().await;
    let gates = gammity_core::gate::Gates::new(gate_now);
    let cell = gates.cell("s1/u1");
    cell.set_until(gate_now() + 60_000);
    let cfg = udp_config(port, serde_json::json!({}));
    let factory = UdpOutputFactory::new(&cfg).unwrap();
    let stats = factory.stats();
    let spec_out = OutputSpec {
        id: OutputId::new("u1"),
        fingerprint: 1,
        factory: Arc::new(factory),
        gate: gates.gate("s1/u1"),
    };
    let source = MockSourceFactory::new("mock://udp-gate-batch");
    let (_r, mut sup) = setup();
    sup.apply(ApplyPlan::Add(stream_spec("s1", &source, vec![spec_out])))
        .await;
    assert!(wait_until(WAIT, || source.is_running()).await);
    let data = read_fixture("h264_aac_spts.ts");
    let chunks: Vec<&[u8]> = data.chunks(7 * TS_PACKET_SIZE).collect();
    let feed = |c: &[u8]| {
        source.feed(TsChunk::new_unchecked(
            bytes::Bytes::copy_from_slice(c),
            std::time::Instant::now(),
        ));
    };
    // Bring the stream on air, then let it go quiet.
    for c in &chunks[..20] {
        feed(c);
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    assert!(count_for(&sock, Duration::from_millis(300)).await > 0);
    tokio::time::sleep(Duration::from_millis(200)).await;
    let _ = count_for(&sock, Duration::from_millis(50)).await;
    gammity_core::tuning::set_udp_flush_ms(300);
    // The next chunk goes out at once and opens a 300 ms window.
    feed(chunks[20]);
    assert_eq!(count_for(&sock, Duration::from_millis(150)).await, 1);
    let gated_before = stats.gated_datagrams.get();
    // A burst inside the window is held; the fence lapses before the window ends.
    for c in &chunks[21..31] {
        feed(c);
    }
    tokio::time::sleep(Duration::from_millis(20)).await;
    GATE_NOW.fetch_add(120_000, std::sync::atomic::Ordering::SeqCst);
    assert_eq!(
        count_for(&sock, Duration::from_millis(600)).await,
        0,
        "nothing of the held batch may leave"
    );
    assert!(
        // What the window already held is dropped at the flush; what was still on the bus
        // is dropped by the output context (`gated_chunks`).
        stats.gated_datagrams.get() - gated_before >= 1,
        "gated {} sent {}",
        stats.gated_datagrams.get(),
        stats.datagrams.get()
    );
    sup.shutdown().await;
    GATE_NOW.store(1_000, std::sync::atomic::Ordering::SeqCst);
}
