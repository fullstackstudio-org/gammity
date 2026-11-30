//! T2-MI decapsulation in the udp and file inputs, with the synthetic encapsulator of
//! `gammity_ts::t2mi::testing` (no T2-MI feed exists to test with: untested on real feeds).
//!
//! The outer stream is the h264+aac fixture encapsulated into a T2-MI PID with other PIDs
//! interleaved; the input must publish exactly the fixture again, and its analyzer must see
//! the services of the fixture without continuity errors.

#![allow(clippy::unwrap_used, clippy::needless_pass_by_value)]

mod common;

use std::net::SocketAddr;
use std::time::Duration;

use common::{collect, fixture, free_udp_port, pcr_span, registry, subscribe, wait_running};
use gammity_config::model::{FileInput, HttpInput, SrtInput, UdpInput};
use gammity_core::{Analyzer, AnalyzerHandle, SourceFactory};
use gammity_input::{FileFactory, HttpFactory, SrtFactory, UdpFactory};
use gammity_ts::t2mi::testing::{Mode, OuterOptions, PlpConfig, PlpInput, encapsulate};
use socket2::{Domain, Protocol, Socket, Type};

const PID: u16 = 0x1000;
const PLP: u8 = 5;
const TIMEOUT: Duration = Duration::from_secs(15);

fn outer(mode: Mode, npd: bool) -> Vec<u8> {
    let plps = [
        // A second PLP with other content: it must not leak into the selected one.
        PlpInput {
            config: PlpConfig::new(1).data_field_bytes(900),
            inner: gammity_ts::t2mi::testing::inner_stream(500, 11),
        },
        PlpInput {
            config: PlpConfig::new(PLP)
                .mode(mode)
                .npd(npd)
                .data_field_bytes(1500),
            inner: fixture(),
        },
    ];
    encapsulate(&plps, &OuterOptions::new(PID))
}

/// The analyzer of a published stream: services seen and continuity errors.
fn analyze(data: &[u8]) -> (usize, u64) {
    let handle = AnalyzerHandle::new();
    let mut analyzer = Analyzer::new(handle.clone());
    analyzer.feed(data, tokio::time::Instant::now());
    let snap = handle.snapshot();
    let services = snap.psi.as_ref().map_or(0, |p| p.pmts.len());
    (services, snap.cc_errors)
}

fn t2mi_udp(port: u16, t2mi: serde_json::Value) -> UdpInput {
    serde_json::from_value(serde_json::json!({
        "id": "u", "address": "127.0.0.1", "port": port, "t2mi": t2mi,
    }))
    .unwrap()
}

/// The report of a running source is refreshed a few times per second: waits for one that
/// satisfies `ready`.
async fn report_when(
    slot: &gammity_core::T2miSlot,
    ready: impl Fn(&gammity_core::T2miReport) -> bool,
) -> gammity_core::T2miReport {
    for _ in 0..100 {
        if let Some(report) = slot.get()
            && ready(&report)
        {
            return report;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    panic!("no matching T2-MI report: {:?}", slot.get());
}

async fn send(dest: SocketAddr, data: &[u8]) {
    let socket = Socket::new(Domain::IPV4, Type::DGRAM, Some(Protocol::UDP)).unwrap();
    socket
        .bind(&"127.0.0.1:0".parse::<SocketAddr>().unwrap().into())
        .unwrap();
    for (i, part) in data.chunks(7 * 188).enumerate() {
        socket.send_to(part, &dest.into()).unwrap();
        if i % 8 == 7 {
            tokio::time::sleep(Duration::from_millis(1)).await;
        }
    }
}

async fn udp_roundtrip(mode: Mode, npd: bool) {
    let port = free_udp_port();
    let factory = UdpFactory::new(&t2mi_udp(
        port,
        serde_json::json!({ "pid": PID, "plp": PLP }),
    ))
    .unwrap();
    let slot = factory.t2mi_slot().expect("a t2mi input has a slot");
    let registry = registry();
    let mut sub = subscribe(&registry, factory);
    wait_running(&sub).await;

    send(SocketAddr::from(([127, 0, 0, 1], port)), &outer(mode, npd)).await;
    let want = fixture();
    let (got, _, _) = collect(&mut sub, want.len(), TIMEOUT).await;
    assert_eq!(got.len(), want.len(), "{mode:?} npd={npd}");
    assert!(got == want, "inner TS differs from the fixture");

    let (services, cc_errors) = analyze(&got);
    assert_eq!(services, 1, "the inner service is found");
    assert_eq!(cc_errors, 0, "a clean analyzer");

    // The status: counters and the PLPs of the outer stream.
    let report = report_when(&slot, |r| r.stats.inner_packets > 0).await;
    assert_eq!((report.pid, report.plp), (PID, PLP));
    assert_eq!(report.stats.crc_errors, 0);
    assert_eq!(report.stats.count_gaps, 0);
    let plps: Vec<u8> = report.plps.iter().map(|p| p.plp).collect();
    assert_eq!(plps, [1, PLP]);
}

#[tokio::test(flavor = "multi_thread")]
async fn udp_delivers_the_inner_stream_in_normal_mode() {
    udp_roundtrip(Mode::Normal, false).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn udp_delivers_the_inner_stream_in_high_efficiency_mode() {
    udp_roundtrip(Mode::HighEfficiency, false).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn udp_restores_deleted_null_packets() {
    udp_roundtrip(Mode::HighEfficiency, true).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_plp_that_is_not_there_delivers_nothing() {
    let port = free_udp_port();
    let factory = UdpFactory::new(&t2mi_udp(
        port,
        serde_json::json!({ "pid": PID, "plp": 77 }),
    ))
    .unwrap();
    let slot = factory.t2mi_slot().unwrap();
    let registry = registry();
    let mut sub = subscribe(&registry, factory);
    wait_running(&sub).await;

    send(
        SocketAddr::from(([127, 0, 0, 1], port)),
        &outer(Mode::Normal, false),
    )
    .await;
    let (got, _, _) = collect(&mut sub, 188, Duration::from_millis(1500)).await;
    assert!(got.is_empty());
    // The status still tells which PLPs the feed has, so the setting can be corrected.
    let report = report_when(&slot, |r| r.plps.len() == 2).await;
    let plps: Vec<u8> = report.plps.iter().map(|p| p.plp).collect();
    assert_eq!(plps, [1, PLP]);
    assert_eq!(report.stats.plp_frames, 0);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_plain_stream_on_a_t2mi_input_delivers_nothing_and_counts_nothing() {
    let port = free_udp_port();
    let factory = UdpFactory::new(&t2mi_udp(
        port,
        serde_json::json!({ "pid": PID, "plp": PLP }),
    ))
    .unwrap();
    let slot = factory.t2mi_slot().unwrap();
    let registry = registry();
    let mut sub = subscribe(&registry, factory);
    wait_running(&sub).await;

    send(SocketAddr::from(([127, 0, 0, 1], port)), &fixture()).await;
    let (got, _, _) = collect(&mut sub, 188, Duration::from_millis(1500)).await;
    assert!(got.is_empty(), "no T2-MI PID in the stream: no inner TS");
    assert_eq!(slot.get().unwrap().stats.bb_frames, 0);
    assert_eq!(slot.get().unwrap().stats.t2mi_packets, 0);
}

#[tokio::test(flavor = "multi_thread")]
async fn file_plays_the_inner_stream_paced_on_its_pcr() {
    let want = fixture();
    let path = std::env::temp_dir().join(format!("gammity-t2mi-{}.ts", std::process::id()));
    std::fs::write(&path, outer(Mode::HighEfficiency, true)).unwrap();
    let input: FileInput = serde_json::from_value(serde_json::json!({
        "id": "f", "path": path, "loop": false, "t2mi": { "pid": PID, "plp": PLP },
    }))
    .unwrap();
    let factory = FileFactory::new(&input).unwrap();
    let slot = factory.t2mi_slot().unwrap();
    let registry = registry();
    let mut sub = subscribe(&registry, factory);

    let duration = pcr_span(&want);
    let (got, first, last) = collect(&mut sub, want.len(), duration + Duration::from_secs(5)).await;
    let _ = std::fs::remove_file(&path);
    assert!(got == want, "played inner TS differs from the fixture");
    // Paced on the inner PCR: as long as the fixture lasts.
    let played = last.unwrap().duration_since(first.unwrap());
    assert!(
        played.abs_diff(duration) < Duration::from_millis(400),
        "played {played:?}, PCR duration {duration:?}"
    );
    let (services, cc_errors) = analyze(&got);
    assert_eq!((services, cc_errors), (1, 0));
    report_when(&slot, |r| r.stats.inner_packets > 0).await;
}

#[test]
fn inputs_with_another_t2mi_setting_are_other_sources() {
    let udp = |t2mi: serde_json::Value| -> UdpInput {
        let mut v = serde_json::json!({ "id": "u", "address": "239.255.1.1", "port": 5000 });
        if !t2mi.is_null() {
            v["t2mi"] = t2mi;
        }
        serde_json::from_value(v).unwrap()
    };
    let key = |t2mi: serde_json::Value| UdpFactory::new(&udp(t2mi)).unwrap().key();
    let plain = key(serde_json::Value::Null);
    let a = key(serde_json::json!({ "pid": 4096 }));
    let b = key(serde_json::json!({ "pid": 4096, "plp": 1 }));
    let c = key(serde_json::json!({ "pid": 4097, "plp": 1 }));
    let a_again = key(serde_json::json!({ "pid": 4096, "plp": 0 }));
    assert_eq!(plain.as_str(), "udp://239.255.1.1:5000");
    assert_eq!(a.as_str(), "udp://239.255.1.1:5000?t2mi=4096:0");
    assert_eq!(a, a_again, "plp 0 is the default");
    assert!(a != plain && a != b && b != c);

    let http = |t2mi: Option<serde_json::Value>| -> HttpInput {
        let mut v =
            serde_json::json!({ "id": "h", "url": "http://user:pw@host.test/feed.ts?token=s" });
        if let Some(t) = t2mi {
            v["t2mi"] = t;
        }
        serde_json::from_value(v).unwrap()
    };
    let h_plain = HttpFactory::new(&http(None)).unwrap().key();
    let h_t2mi = HttpFactory::new(&http(Some(serde_json::json!({ "pid": 4096 }))))
        .unwrap()
        .key();
    assert!(h_plain != h_t2mi);
    // The display form drops the credentials but keeps the setting.
    assert_eq!(h_t2mi.display(), "http://host.test/feed.ts t2mi=4096:0");

    let srt = |t2mi: Option<serde_json::Value>| -> SrtInput {
        let mut v = serde_json::json!({
            "id": "s", "mode": "caller", "host": "198.51.100.7", "port": 9000,
        });
        if let Some(t) = t2mi {
            v["t2mi"] = t;
        }
        serde_json::from_value(v).unwrap()
    };
    let s_plain = SrtFactory::new(&srt(None)).unwrap().key();
    let s_t2mi = SrtFactory::new(&srt(Some(serde_json::json!({ "pid": 100, "plp": 2 }))))
        .unwrap()
        .key();
    assert!(s_plain != s_t2mi);
    assert!(s_t2mi.as_str().contains("&t2mi=100:2"));

    let file = |loop_: bool, t2mi: Option<serde_json::Value>| -> FileInput {
        let mut v = serde_json::json!({ "id": "f", "path": "/srv/feed.ts", "loop": loop_ });
        if let Some(t) = t2mi {
            v["t2mi"] = t;
        }
        serde_json::from_value(v).unwrap()
    };
    let f1 = FileFactory::new(&file(true, Some(serde_json::json!({ "pid": 4096 }))))
        .unwrap()
        .key();
    let f2 = FileFactory::new(&file(false, Some(serde_json::json!({ "pid": 4096 }))))
        .unwrap()
        .key();
    assert_eq!(f1.as_str(), "file:///srv/feed.ts?t2mi=4096:0");
    assert_eq!(f2.as_str(), "file:///srv/feed.ts?loop=off&t2mi=4096:0");
}

#[test]
fn inputs_without_t2mi_have_no_slot() {
    let udp: UdpInput = serde_json::from_value(
        serde_json::json!({ "id": "u", "address": "127.0.0.1", "port": 5000 }),
    )
    .unwrap();
    assert!(UdpFactory::new(&udp).unwrap().t2mi_slot().is_none());
}
