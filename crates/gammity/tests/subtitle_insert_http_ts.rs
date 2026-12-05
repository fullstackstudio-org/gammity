//! `subtitles.insert` on an HTTP-TS output: the viewers (and the shared fan-out hub that feeds
//! them) get the stream with the inserted subtitle PIDs, a viewer's own `?tracks=` selection
//! counts over that stream, and a packet capture of the output records the same.
//!
//! Source: `tests/fixtures/subtitles_spts.ts` (PMT 0x1000, H.264 0x100, AAC 0x101, teletext
//! page 888 on 0x102, DVB subtitles on 0x103, CC1 in the video). Inserted: CC1 as teletext page
//! 777 on PID 0x300, and teletext page 888 as DVB subtitles on a free PID.

#![allow(clippy::unwrap_used, clippy::expect_used)]

mod common;

use std::collections::BTreeSet;
use std::net::SocketAddr;
use std::time::{Duration, Instant};

use axum::body::Body;
use axum::http::{Method, Request, StatusCode};
use common::{Server, fixture};
use gammity_ts::packet::TS_PACKET_SIZE;
use gammity_ts::{KnownDescriptor, Pat, Pmt, SectionAssembler, TsPacket};
use http_body_util::BodyExt;
use serde_json::json;
use tower::ServiceExt;

const TELETEXT_PID: u16 = 0x300;

async fn start(tag: &str, flush_ms: Option<u32>) -> Server {
    let mut config = json!({
        "version": 1,
        "http": { "listeners": [{ "bind": "127.0.0.1:18997",
                                   "roles": ["api", "ui", "play"] }] },
        "streams": [{
            "id": "a",
            "inputs": [{ "type": "file", "id": "f", "loop": true,
                         "path": fixture("subtitles_spts.ts") }],
            "outputs": [{
                "type": "http_ts", "id": "http",
                "subtitles": { "insert": [
                    { "as": "teletext", "page": 777, "pid": TELETEXT_PID,
                      "from": { "source": "cea608", "channel": 1 }, "language": "eng" },
                    { "as": "dvb", "from": { "source": "teletext", "page": 888 } }
                ] }
            }]
        }]
    });
    if let Some(ms) = flush_ms {
        config["settings"] = json!({ "http_flush_ms": ms });
    }
    let server = Server::start(tag, &config.to_string()).await;
    server
        .wait_until("stream a on air", async |s| {
            s.row("a").await["status"] == "onair"
        })
        .await;
    server
}

/// Reads `/play/a{query}` until `done` holds for what arrived (or 20 s pass) and returns it.
async fn watch(server: &Server, query: &str, done: impl Fn(&[u8]) -> bool) -> Vec<u8> {
    let mut request = Request::builder()
        .uri(format!("/play/a{query}"))
        .body(Body::empty())
        .unwrap();
    request.extensions_mut().insert(axum::extract::ConnectInfo(
        "127.0.0.1:50001".parse::<SocketAddr>().unwrap(),
    ));
    let response = server.app.clone().oneshot(request).await.unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let mut body = response.into_body();
    let mut data = Vec::new();
    let deadline = Instant::now() + Duration::from_secs(20);
    while Instant::now() < deadline {
        let Ok(Some(frame)) = tokio::time::timeout(Duration::from_secs(5), body.frame()).await
        else {
            break;
        };
        if let Ok(bytes) = frame.unwrap().into_data() {
            data.extend_from_slice(&bytes);
        }
        if data.len() % TS_PACKET_SIZE == 0 && done(&data) {
            break;
        }
    }
    data.truncate(data.len() / TS_PACKET_SIZE * TS_PACKET_SIZE);
    data
}

/// The PMTs of the programme in `ts`, in order.
fn pmts(ts: &[u8]) -> Vec<Pmt> {
    let mut pat = SectionAssembler::new();
    let mut pmt_asm = SectionAssembler::new();
    let mut pmt_pid = None;
    let mut found = Vec::new();
    for raw in ts.as_chunks::<TS_PACKET_SIZE>().0 {
        let p = TsPacket::new(raw);
        if p.pid() == 0 {
            pat.push(&p, |s| {
                if let Ok(t) = Pat::parse(s) {
                    pmt_pid = t
                        .entries
                        .iter()
                        .find(|e| e.program_number != 0)
                        .map(|e| e.pid);
                }
            });
        } else if Some(p.pid()) == pmt_pid {
            pmt_asm.push(&p, |s| {
                if let Ok(pmt) = Pmt::parse(s) {
                    found.push(pmt);
                }
            });
        }
    }
    found
}

/// The PIDs of the payload-carrying packets of `ts`.
fn payload_pids(ts: &[u8]) -> BTreeSet<u16> {
    ts.as_chunks::<TS_PACKET_SIZE>()
        .0
        .iter()
        .map(TsPacket::new)
        .filter(|p| p.payload().is_some_and(|b| !b.is_empty()))
        .map(|p| p.pid())
        .collect()
}

/// The PID of the inserted DVB subtitles: a subtitling stream other than the source's 0x103.
fn dvb_insert_pid(pmt: &Pmt) -> Option<u16> {
    pmt.streams
        .iter()
        .filter(|s| s.pid != 0x103)
        .find(|s| {
            s.descriptors
                .iter()
                .any(|d| matches!(d.known(), Ok(Some(KnownDescriptor::Subtitling(_)))))
        })
        .map(|s| s.pid)
}

/// The inserted PIDs are in the PMT (teletext page 777 on 0x300, the DVB subtitles on a free
/// PID) and carry packets.
fn has_inserts(ts: &[u8]) -> bool {
    let Some(pmt) = pmts(ts).pop() else {
        return false;
    };
    let pids = payload_pids(ts);
    let Some(dvb) = dvb_insert_pid(&pmt) else {
        return false;
    };
    pmt.stream(TELETEXT_PID).is_some() && pids.contains(&TELETEXT_PID) && pids.contains(&dvb)
}

fn assert_inserts(ts: &[u8]) {
    let all = pmts(ts);
    let pmt = all.last().expect("a PMT");
    let ttx = pmt
        .stream(TELETEXT_PID)
        .expect("inserted teletext PID in the PMT");
    assert_eq!(ttx.stream_type, 0x06);
    let Ok(Some(KnownDescriptor::Teletext(e))) = ttx.descriptors[0].known() else {
        panic!("no teletext descriptor");
    };
    assert_eq!((e[0].magazine, e[0].page), (7, 0x77));
    let dvb = dvb_insert_pid(pmt).expect("inserted DVB subtitle PID in the PMT");
    let pids = payload_pids(ts);
    assert!(pids.contains(&TELETEXT_PID), "teletext packets: {pids:x?}");
    assert!(
        pids.contains(&dvb),
        "DVB subtitle packets on {dvb:#x}: {pids:x?}"
    );
    // The source streams pass as they are.
    for pid in [0x100, 0x101, 0x102, 0x103] {
        assert!(pmt.stream(pid).is_some(), "{pid:#x} in the PMT");
    }
}

async fn viewers_get_the_inserted_subtitles(tag: &str, flush_ms: Option<u32>) {
    let server = start(tag, flush_ms).await;
    let ts = watch(&server, "", has_inserts).await;
    assert_inserts(&ts);

    // A viewer that joins now starts with a PMT that already lists the inserted PIDs.
    let ts = watch(&server, "", |d| !pmts(d).is_empty()).await;
    let first = pmts(&ts).remove(0);
    assert!(first.stream(TELETEXT_PID).is_some(), "first PMT: {first:?}");

    // `?tracks=` counts over the stream the output sends: `t2` is the inserted teletext.
    let ts = watch(&server, "?tracks=v1t2", |d| {
        payload_pids(d).contains(&TELETEXT_PID) && !pmts(d).is_empty()
    })
    .await;
    let pmt = pmts(&ts).pop().expect("a PMT");
    let listed: BTreeSet<u16> = pmt.streams.iter().map(|s| s.pid).collect();
    assert_eq!(listed, BTreeSet::from([0x100, TELETEXT_PID]), "{pmt:?}");
    let pids = payload_pids(&ts);
    assert!(pids.contains(&TELETEXT_PID), "{pids:x?}");
    assert!(
        pids.is_subset(&BTreeSet::from([0, 0x1000, 0x100, TELETEXT_PID])),
        "{pids:x?}"
    );
}

#[tokio::test]
async fn http_ts_viewers_get_the_inserted_subtitles() {
    viewers_get_the_inserted_subtitles("sub-ins-http", None).await;
}

/// `settings.http_flush_ms: 0`: no hub, every viewer reads the stream itself.
#[tokio::test]
async fn http_ts_viewers_without_the_hub_get_the_inserted_subtitles() {
    viewers_get_the_inserted_subtitles("sub-ins-http-direct", Some(0)).await;
}

#[tokio::test]
async fn a_capture_of_the_http_ts_output_records_the_inserted_subtitles() {
    let server = start("sub-ins-capture", None).await;
    let r = server
        .call_json(
            Method::POST,
            "/api/v1/captures",
            None,
            &json!({ "stream": "a", "side": "output", "target": "http",
                     "format": "ts", "seconds": 6 }),
        )
        .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text);
    let id = r.json()["data"]["id"].as_str().unwrap().to_owned();
    let deadline = Instant::now() + Duration::from_secs(30);
    loop {
        let c = server.get(&format!("/api/v1/captures/{id}")).await.json()["data"].clone();
        if c["state"] != "running" {
            assert_eq!(c["state"], "done", "{c}");
            break;
        }
        assert!(Instant::now() < deadline, "capture never ended: {c}");
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    let mut request = Request::builder()
        .uri(format!("/api/v1/captures/{id}/download"))
        .header("authorization", common::test_auth::BEARER)
        .body(Body::empty())
        .unwrap();
    request.extensions_mut().insert(axum::extract::ConnectInfo(
        "127.0.0.1:50000".parse::<SocketAddr>().unwrap(),
    ));
    let response = server.app.clone().oneshot(request).await.unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let file = response.into_body().collect().await.unwrap().to_bytes();
    assert_inserts(&file);
}
