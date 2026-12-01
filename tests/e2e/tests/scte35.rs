//! SCTE-35 end to end: `tests/fixtures/scte35_spts.ts` (four cues on PID 500, see
//! `tests/fixtures/README.md`) looped into the real binary.
//!
//! - UDP: TSDuck's `splicemonitor` sees the same cues with the same splice times.
//! - HLS (`ad_markers: both`, `split_at_cues`): `EXT-X-CUE-OUT`/`-IN` and `EXT-X-DATERANGE`
//!   tags, and the segment after the out tag starts exactly at the splice point.
//! - DASH (`ad_markers: event_stream`): the manifest carries an SCTE-35 `EventStream`.
//! - A cue inserted through `POST /api/v1/streams/{id}/scte35` shows up in the UDP output
//!   (TSDuck), in the HLS playlist and in `GET /api/v1/streams/{id}/scte35`.
//! - Pass-through survives a PID remap and the MPTS multiplexer.

use std::time::{Duration, Instant};

use gammity_e2e::capture::UdpCapture;
use gammity_e2e::hls::{get, wait_playlist};
use gammity_e2e::process::{Gammity, StartOptions, fixture_path};
use gammity_e2e::require_tool;
use gammity_e2e::tools::tsp_tables;
use gammity_ts::packet::TS_PACKET_SIZE;
use gammity_ts::{PesHeader, TsPacket};
use serde_json::{Value, json};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;

/// Splice times of the fixture's `splice_insert` cues, as TSDuck prints them.
const SPLICE_PTS: [&str; 2] = ["307,920", "667,920"];
/// Events TSDuck follows to their splice time (`splicemonitor` shows no details of the
/// `time_signal` cues, but their out and in events must occur).
const EVENTS: [&str; 4] = [
    "event 0x00000064 (100) out, occurred",
    "event 0x00000064 (100) in, occurred",
    "event 0x000000C8 (200) out, occurred",
    "event 0x000000C8 (200) in, occurred",
];

fn check_cues(report: &str, what: &str) {
    for pts in SPLICE_PTS {
        assert!(
            report.contains(&format!("({pts},")),
            "{what}: splicemonitor does not show the splice at {pts}:\n{report}"
        );
    }
    for e in EVENTS {
        assert!(report.contains(e), "{what}: no \"{e}\":\n{report}");
    }
}
const OUT_PTS: u64 = 307_920;
/// About two passes of the 12 s fixture.
const TWO_LOOPS: usize = 2 * 410_404;

fn splicemonitor(path: &std::path::Path) -> String {
    let out = std::process::Command::new("tsp")
        .args(["-I", "file"])
        .arg(path)
        .args(["-P", "splicemonitor", "--display-commands", "-O", "drop"])
        .output()
        .expect("run tsp");
    format!(
        "{}\n{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    )
}

/// The PTS of the first video PES of a TS segment (PID `video`).
fn first_pts(data: &[u8], video: u16) -> Option<u64> {
    data.as_chunks::<TS_PACKET_SIZE>().0.iter().find_map(|p| {
        let p = TsPacket::new(p);
        (p.pid() == video && p.pusi())
            .then(|| p.payload().and_then(|pl| PesHeader::parse(pl).ok()))
            .flatten()
            .and_then(|h| h.pts)
    })
}

async fn post(port: u16, path: &str, body: &Value) -> (u16, Value) {
    let body = body.to_string();
    let mut s = TcpStream::connect(("127.0.0.1", port)).await.unwrap();
    s.write_all(
        format!(
            "POST {path} HTTP/1.1\r\nHost: 127.0.0.1\r\n{}Content-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
            gammity_e2e::auth::header_for(path),
            body.len()
        )
        .as_bytes(),
    )
    .await
    .unwrap();
    let mut raw = Vec::new();
    s.read_to_end(&mut raw).await.unwrap();
    let text = String::from_utf8_lossy(&raw);
    let (head, body) = text.split_once("\r\n\r\n").unwrap();
    let status = head.split_whitespace().nth(1).unwrap().parse().unwrap();
    // The body may be chunked; take the JSON object in it.
    let json = body
        .find('{')
        .and_then(|a| body.rfind('}').map(|b| &body[a..=b]))
        .and_then(|j| serde_json::from_str(j).ok())
        .unwrap_or(Value::Null);
    (status, json)
}

async fn api_get(port: u16, path: &str) -> Value {
    let r = get(port, path, "gammity-e2e").await.unwrap();
    serde_json::from_slice::<Value>(&r.body)
        .ok()
        .map_or(Value::Null, |v| v["data"].clone())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn fixture_cues_reach_udp_hls_and_dash() {
    require_tool!("tsp");
    let rx = UdpCapture::start().await;
    let mut g = Gammity::start(json!([{
        "id": "s1",
        "inputs": [{ "type": "file", "id": "in", "path": fixture_path("scte35_spts.ts"), "loop": true }],
        "outputs": [
            { "type": "udp", "id": "udp", "address": "127.0.0.1", "port": rx.port },
            { "type": "hls", "id": "hls", "segment_s": 2, "window": 12,
              "ad_markers": "both", "split_at_cues": true },
            { "type": "dash", "id": "dash", "segment_s": 2, "window": 12, "ad_markers": "event_stream" }
        ]
    }]));
    let port = g.http_port;

    // UDP: the cues with their splice times, as TSDuck reads them.
    let capture = rx.collect(TWO_LOOPS, &mut g).await;
    rx.assert_no_receiver_loss("UDP");
    let report = splicemonitor(&capture.path());
    check_cues(&report, "UDP");
    assert!(
        report.contains("Splice event id: 0x00000064 (100)"),
        "{report}"
    );
    let pmt = tsp_tables(&capture.path(), 0x1000);
    assert!(
        pmt.contains("type 0x86") && pmt.contains("PID: 0x01F4"),
        "{pmt}"
    );

    // HLS: markers at the right segments.
    let deadline = Instant::now() + Duration::from_secs(40);
    let (text, out_uri) = loop {
        let (r, _) = wait_playlist(port, "/hls/s1/index.m3u8", 3, Duration::from_secs(30)).await;
        let text = String::from_utf8_lossy(&r.body).into_owned();
        let out_uri = text
            .split("#EXT-X-CUE-OUT:4.000\n")
            .nth(1)
            .and_then(|rest| rest.lines().find(|l| !l.starts_with('#')))
            .map(str::to_owned);
        if let Some(uri) = out_uri
            && text.contains("#EXT-X-CUE-IN")
        {
            break (text, uri);
        }
        assert!(
            Instant::now() < deadline,
            "no complete ad break in the playlist:\n{text}"
        );
        tokio::time::sleep(Duration::from_secs(1)).await;
    };
    assert!(text.contains("#EXT-X-PROGRAM-DATE-TIME:"), "{text}");
    assert!(
        text.contains(",PLANNED-DURATION=4.000,SCTE35-OUT=0xFC30"),
        "{text}"
    );
    assert!(text.contains(",DURATION=4.000,SCTE35-IN=0xFC30"), "{text}");
    assert!(text.contains("#EXT-X-CUE-OUT-CONT:2.000/4.000"), "{text}");
    let seg = get(port, &format!("/hls/s1/{out_uri}"), "gammity-e2e")
        .await
        .unwrap();
    assert_eq!(seg.status, 200);
    assert_eq!(
        first_pts(&seg.body, 0x100),
        Some(OUT_PTS),
        "the segment after CUE-OUT starts at the splice point"
    );

    // DASH: the event stream.
    let deadline = Instant::now() + Duration::from_secs(20);
    loop {
        let r = get(port, "/dash/s1/manifest.mpd", "gammity-e2e")
            .await
            .unwrap();
        let mpd = String::from_utf8_lossy(&r.body).into_owned();
        if r.status == 200 && mpd.contains("<Event presentationTime=") {
            assert!(
                mpd.contains("<EventStream schemeIdUri=\"urn:scte:scte35:2014:xml+bin\""),
                "{mpd}"
            );
            assert!(
                mpd.contains("<Signal xmlns=\"http://www.scte.org/schemas/35/2016\"><Binary>/DA"),
                "{mpd}"
            );
            break;
        }
        assert!(
            Instant::now() < deadline,
            "no SCTE-35 event in the manifest:\n{mpd}"
        );
        tokio::time::sleep(Duration::from_secs(1)).await;
    }

    // The API lists the cues; the counter is in the metrics.
    let cues = api_get(port, "/api/v1/streams/s1/scte35").await;
    assert!(
        cues["cues"].as_array().is_some_and(|c| !c.is_empty()),
        "{cues}"
    );
    let metrics = get(port, "/metrics", "gammity-e2e").await.unwrap();
    let metrics = String::from_utf8_lossy(&metrics.body);
    assert!(
        metrics.contains("gammity_scte35_cues_total{stream=\"s1\",command=\"splice_insert\"}"),
        "{metrics}"
    );
    g.assert_alive();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_manual_cue_reaches_ts_hls_and_the_api() {
    require_tool!("tsp");
    let rx = UdpCapture::start().await;
    let mut g = Gammity::start_with(
        json!([{
            "id": "s2",
            "inputs": [{ "type": "file", "id": "in", "path": fixture_path("h264_aac_spts.ts"), "loop": true }],
            "processing": { "scte35": { "pid": 500, "insert": true } },
            "outputs": [
                { "type": "udp", "id": "udp", "address": "127.0.0.1", "port": rx.port },
                { "type": "hls", "id": "hls", "segment_s": 1, "window": 10, "ad_markers": "cue" }
            ]
        }]),
        StartOptions {
            settings: Some(json!({ "manual_ad_breaks": true })),
            ..StartOptions::default()
        },
    );
    let port = g.http_port;
    wait_playlist(port, "/hls/s2/index.m3u8", 2, Duration::from_secs(20)).await;
    let state = api_get(port, "/api/v1/streams/s2/scte35").await;
    assert_eq!(state["insert"]["pid"], 500, "{state}");
    assert_eq!(state["insert"]["ready"], true, "{state}");

    let (status, reply) = post(
        port,
        "/api/v1/streams/s2/scte35",
        &json!({ "type": "out", "duration_s": 10, "event_id": 4242 }),
    )
    .await;
    assert_eq!(status, 200, "{reply}");
    assert_eq!(reply["data"]["event_id"], 4242);
    assert_eq!(reply["data"]["command"], "splice_insert");
    let (status, reply) = post(
        port,
        "/api/v1/streams/s2/scte35",
        &json!({ "type": "sideways" }),
    )
    .await;
    assert_eq!(status, 400, "{reply}");

    // HLS: the break starts.
    let deadline = Instant::now() + Duration::from_secs(20);
    loop {
        let r = get(port, "/hls/s2/index.m3u8", "gammity-e2e")
            .await
            .unwrap();
        let text = String::from_utf8_lossy(&r.body).into_owned();
        if text.contains("#EXT-X-CUE-OUT:10.000") {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "no CUE-OUT in the playlist:\n{text}"
        );
        tokio::time::sleep(Duration::from_millis(500)).await;
    }
    // TS: TSDuck sees the cue on the new PID, and the PMT lists it.
    let capture = rx.collect(rx.len() + 50_000, &mut g).await;
    let report = splicemonitor(&capture.path());
    assert!(
        report.contains("Splice event id: 0x00001092 (4242)")
            && report.contains("Out of network: yes"),
        "{report}"
    );
    let pmt = tsp_tables(&capture.path(), 0x1000);
    assert!(
        pmt.contains("type 0x86") && pmt.contains("PID: 0x01F4"),
        "{pmt}"
    );
    assert!(pmt.contains("\"CUEI\""), "{pmt}");
    // The API lists it.
    let cues = api_get(port, "/api/v1/streams/s2/scte35").await;
    let first = &cues["cues"][0];
    assert_eq!(first["event_id"], 4242, "{cues}");
    assert_eq!(first["kind"], "out", "{cues}");
    assert_eq!(first["duration_ms"], 10_000, "{cues}");
    g.assert_alive();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn pass_through_survives_pid_remap_and_the_mpts() {
    require_tool!("tsp");
    let spts = UdpCapture::start().await;
    let mpts = UdpCapture::start().await;
    let mut g = Gammity::start_with(
        json!([{
            "id": "s3",
            "inputs": [{ "type": "file", "id": "in", "path": fixture_path("scte35_spts.ts"), "loop": true }],
            "processing": { "pid_map": [{ "from": "scte35", "to": 1536 }] },
            "outputs": [{ "type": "udp", "id": "udp", "address": "127.0.0.1", "port": spts.port }]
        }]),
        StartOptions {
            extra: Some(json!({ "multiplexes": [{
                "id": "mux1", "tsid": 7, "onid": 8720, "network_id": 8720,
                "network_name": "Test Net", "bitrate_kbps": 4000,
                "services": [{ "stream": "s3", "service_id": 101 }],
                "outputs": [{ "id": "udp", "type": "udp", "address": "127.0.0.1", "port": mpts.port }]
            }] })),
            ..StartOptions::default()
        },
    );
    let capture = spts.collect(TWO_LOOPS, &mut g).await;
    let report = splicemonitor(&capture.path());
    check_cues(&report, "remapped");
    assert!(report.contains("PID 0x0600"), "{report}");
    let pmt = tsp_tables(&capture.path(), 0x1000);
    assert!(
        pmt.contains("type 0x86") && pmt.contains("PID: 0x0600"),
        "{pmt}"
    );

    // The MPTS: 4 Mbit/s; two passes of the fixture take about 25 s.
    let capture = mpts.collect(TWO_LOOPS * 4_000 / 280, &mut g).await;
    let report = splicemonitor(&capture.path());
    check_cues(&report, "MPTS");
    let tables = std::process::Command::new("tsp")
        .args(["-I", "file"])
        .arg(capture.path())
        .args(["-P", "psi", "-O", "drop"])
        .output()
        .expect("run tsp");
    let tables = String::from_utf8_lossy(&tables.stdout);
    assert!(
        tables.contains("SCTE 35 Splice Info"),
        "the service PMT lists the SCTE-35 stream:\n{tables}"
    );
    g.assert_alive();
}
