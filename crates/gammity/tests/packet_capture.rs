//! Packet captures of a stream (`/api/v1/captures`): record what an input receives or an output
//! sends, as a pcap or a plain `.ts` file, and open the result again with the pcap reader.

#![allow(clippy::unwrap_used, clippy::expect_used)]

mod common;

use std::net::SocketAddr;
use std::time::Duration;

use axum::http::{Method, StatusCode};
use common::{Server, fixture};
use gammity_ts::pcap::{PcapReader, decode_udp, is_plain_ts};
use serde_json::{Value, json};

fn free_udp_port() -> u16 {
    std::net::UdpSocket::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port()
}

struct Rig {
    server: Server,
    /// Where the UDP output of stream `a` sends to.
    out_port: u16,
    /// Where the UDP input of stream `r` listens.
    in_port: u16,
    tasks: Vec<tokio::task::JoinHandle<()>>,
}

impl Rig {
    async fn start(tag: &str) -> Self {
        let out_port = free_udp_port();
        let in_port = free_udp_port();
        // A receiver for the UDP output (nothing is refused, so every datagram is sent).
        let rx = tokio::net::UdpSocket::bind(("127.0.0.1", out_port))
            .await
            .unwrap();
        let drain = tokio::spawn(async move {
            let mut buf = vec![0u8; 2048];
            while rx.recv_from(&mut buf).await.is_ok() {}
        });
        // A sender for the UDP input: RTP packets of 7 TS packets, 5 ms apart.
        let ts = std::fs::read(fixture("h264_aac_spts.ts")).unwrap();
        let feed = tokio::spawn(async move {
            let socket = tokio::net::UdpSocket::bind("127.0.0.1:0").await.unwrap();
            let mut seq = 0u16;
            loop {
                for part in ts.chunks(7 * 188) {
                    let mut rtp = vec![0x80, 33];
                    rtp.extend_from_slice(&seq.to_be_bytes());
                    rtp.extend_from_slice(&[0, 0, 0, 0, 0, 0, 0, 1]);
                    rtp.extend_from_slice(part);
                    let _ = socket.send_to(&rtp, ("127.0.0.1", in_port)).await;
                    seq = seq.wrapping_add(1);
                    tokio::time::sleep(Duration::from_millis(5)).await;
                }
            }
        });
        let text = json!({
            "version": 1,
            "http": { "listeners": [{ "bind": "127.0.0.1:18998",
                                       "roles": ["api", "ui", "play"] }] },
            "streams": [
                { "id": "a",
                  "inputs": [{ "type": "file", "id": "f", "loop": true,
                               "path": fixture("h264_aac_spts.ts") }],
                  "outputs": [
                      { "type": "http_ts", "id": "http" },
                      { "type": "udp", "id": "u1", "address": "127.0.0.1", "port": out_port },
                      { "type": "hls", "id": "hls", "segment_s": 1, "window": 4 },
                      { "type": "dash", "id": "dash", "segment_s": 1, "window": 4 }
                  ] },
                { "id": "r",
                  "inputs": [{ "type": "udp", "id": "rin", "address": "127.0.0.1",
                               "port": in_port }],
                  "outputs": [{ "type": "http_ts", "id": "http" }] }
            ]
        })
        .to_string();
        let server = Server::start(tag, &text).await;
        for id in ["a", "r"] {
            server
                .wait_until(&format!("stream {id} on air"), async |s| {
                    s.row(id).await["status"] == "onair"
                })
                .await;
        }
        Self {
            server,
            out_port,
            in_port,
            tasks: vec![drain, feed],
        }
    }

    async fn post(&self, path: &str, body: &Value) -> common::Reply {
        self.server
            .call_json(Method::POST, &format!("/api/v1{path}"), None, body)
            .await
    }

    async fn get(&self, path: &str) -> common::Reply {
        self.server.get(&format!("/api/v1{path}")).await
    }

    /// Starts a capture and returns its record.
    async fn start_capture(&self, body: &Value) -> Value {
        let r = self.post("/captures", body).await;
        assert_eq!(r.status, StatusCode::OK, "{}", r.text);
        r.json()["data"].clone()
    }

    /// Waits until the capture is over and returns its record.
    async fn finished(&self, id: &str) -> Value {
        let deadline = std::time::Instant::now() + Duration::from_secs(20);
        loop {
            let r = self.get(&format!("/captures/{id}")).await;
            let c = r.json()["data"].clone();
            if c["state"] != "running" {
                return c;
            }
            assert!(
                std::time::Instant::now() < deadline,
                "capture never ended: {c}"
            );
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    }

    async fn download(&self, id: &str) -> Vec<u8> {
        let mut request = axum::http::Request::builder()
            .uri(format!("/api/v1/captures/{id}/download"))
            .header("authorization", common::test_auth::BEARER)
            .body(axum::body::Body::empty())
            .unwrap();
        request.extensions_mut().insert(axum::extract::ConnectInfo(
            "127.0.0.1:50000".parse::<SocketAddr>().unwrap(),
        ));
        let response = tower::ServiceExt::oneshot(self.server.app.clone(), request)
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        http_body_util::BodyExt::collect(response.into_body())
            .await
            .unwrap()
            .to_bytes()
            .to_vec()
    }
}

impl Drop for Rig {
    fn drop(&mut self) {
        for t in &self.tasks {
            t.abort();
        }
    }
}

/// The datagrams of a pcap file: `(dst, payload)`.
fn datagrams(file: &[u8]) -> Vec<(SocketAddr, Vec<u8>)> {
    let mut reader = PcapReader::new();
    reader.push(file);
    let mut out = Vec::new();
    while let Some(record) = reader.next_record().unwrap() {
        let d = decode_udp(record.linktype, &record.data).expect("every record is UDP");
        out.push((d.dst, d.payload.to_vec()));
    }
    out
}

#[tokio::test]
async fn a_udp_output_is_captured_as_the_real_datagrams() {
    let rig = Rig::start("pc-udp-out").await;
    let c = rig
        .start_capture(&json!({ "stream": "a", "side": "output", "target": "u1", "seconds": 2 }))
        .await;
    assert_eq!(c["state"], "running");
    let done = rig.finished(c["id"].as_str().unwrap()).await;
    assert_eq!(done["state"], "done", "{done}");
    assert_eq!(done["ended_by"], "time");
    assert_eq!(done["content"], "udp");
    assert!(done["records"].as_u64().unwrap() > 20, "{done}");
    let file = rig.download(done["id"].as_str().unwrap()).await;
    assert_eq!(file.len() as u64, done["size_bytes"].as_u64().unwrap());
    let found = datagrams(&file);
    assert_eq!(found.len() as u64, done["records"].as_u64().unwrap());
    for (dst, payload) in &found {
        assert_eq!(dst.port(), rig.out_port);
        assert!(
            is_plain_ts(payload),
            "datagrams of the output are whole TS packets"
        );
    }
}

#[tokio::test]
async fn a_udp_input_is_captured_with_its_rtp_headers() {
    let rig = Rig::start("pc-udp-in").await;
    let c = rig
        .start_capture(&json!({ "stream": "r", "side": "input", "target": "rin", "seconds": 2 }))
        .await;
    let done = rig.finished(c["id"].as_str().unwrap()).await;
    assert_eq!(done["state"], "done", "{done}");
    assert_eq!(done["content"], "udp");
    let found = datagrams(&rig.download(done["id"].as_str().unwrap()).await);
    assert!(found.len() > 20, "{}", found.len());
    for (dst, payload) in &found {
        assert_eq!(dst.port(), rig.in_port);
        // An RTP header (version 2, payload type 33) in front of 7 TS packets, as received.
        assert_eq!(payload[0], 0x80);
        assert!(payload.len() > 12 && (payload.len() - 12) % 188 == 0);
        assert!(is_plain_ts(&payload[12..]));
    }
}

#[tokio::test]
async fn other_protocols_and_ts_files_are_captured_as_the_stream_carries_them() {
    let rig = Rig::start("pc-other").await;
    // A file input (any protocol but UDP): the TS in synthetic UDP/IP.
    let pcap = rig
        .start_capture(&json!({ "stream": "a", "side": "input", "target": "f", "seconds": 2 }))
        .await;
    // The file input: a plain .ts.
    let ts = rig
        .start_capture(&json!({
            "stream": "a", "side": "input", "target": "f", "format": "ts", "seconds": 2
        }))
        .await;
    let pcap = rig.finished(pcap["id"].as_str().unwrap()).await;
    assert_eq!(pcap["content"], "ts_in_udp", "{pcap}");
    let found = datagrams(&rig.download(pcap["id"].as_str().unwrap()).await);
    assert!(!found.is_empty());
    assert!(
        found
            .iter()
            .all(|(_, p)| is_plain_ts(p) && p.len() <= 7 * 188)
    );

    let ts = rig.finished(ts["id"].as_str().unwrap()).await;
    assert_eq!(ts["content"], "ts", "{ts}");
    assert!(ts["file_name"].as_str().unwrap().ends_with(".ts"));
    let bytes = rig.download(ts["id"].as_str().unwrap()).await;
    assert!(!bytes.is_empty() && bytes.len() % 188 == 0);
    assert!(bytes.chunks(188).all(|p| p[0] == 0x47));
    assert_eq!(bytes.len() as u64, ts["size_bytes"].as_u64().unwrap());
}

#[tokio::test]
async fn limits_mistakes_listing_stopping_and_deleting() {
    let rig = Rig::start("pc-limits").await;
    for (body, status, code) in [
        (
            json!({ "stream": "a", "side": "output", "target": "u1", "seconds": 601 }),
            400,
            "bad_request",
        ),
        (
            json!({ "stream": "a", "side": "output", "target": "u1", "seconds": 0 }),
            400,
            "bad_request",
        ),
        (
            json!({ "stream": "a", "side": "output", "target": "u1", "max_mb": 2000 }),
            400,
            "bad_request",
        ),
        (
            json!({ "stream": "nope", "side": "output", "target": "u1" }),
            404,
            "stream_not_found",
        ),
        (
            json!({ "stream": "a", "side": "output", "target": "zzz" }),
            404,
            "output_not_found",
        ),
        (
            json!({ "stream": "a", "side": "input", "target": "zzz" }),
            404,
            "input_not_found",
        ),
    ] {
        let r = rig.post("/captures", &body).await;
        assert_eq!(r.status.as_u16(), status, "{body}: {}", r.text);
        assert_eq!(r.json()["error"]["code"], code, "{body}");
    }
    // Three run at the same time, the fourth is refused.
    let mut ids = Vec::new();
    for _ in 0..3 {
        let c = rig
            .start_capture(&json!({
                "stream": "a", "side": "output", "target": "u1", "seconds": 60, "format": "ts"
            }))
            .await;
        ids.push(c["id"].as_str().unwrap().to_owned());
    }
    let r = rig
        .post(
            "/captures",
            &json!({ "stream": "a", "side": "output", "target": "u1", "seconds": 5 }),
        )
        .await;
    assert_eq!(r.status, StatusCode::TOO_MANY_REQUESTS, "{}", r.text);
    // The list shows them, newest first, with the limits.
    let list = rig.get("/captures").await.json()["data"].clone();
    assert_eq!(list["captures"].as_array().unwrap().len(), 3);
    assert_eq!(list["max_running"], 3);
    assert_eq!(list["max_seconds"], 600);
    // A stop keeps what was recorded; the rest is deleted.
    tokio::time::sleep(Duration::from_millis(600)).await;
    let r = rig
        .post(&format!("/captures/{}/stop", ids[0]), &json!({}))
        .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text);
    let stopped = rig.finished(&ids[0]).await;
    assert_eq!(stopped["state"], "stopped");
    assert!(stopped["size_bytes"].as_u64().unwrap() > 0, "{stopped}");
    for id in &ids {
        let r = rig
            .server
            .call(
                Method::DELETE,
                &format!("/api/v1/captures/{id}"),
                "127.0.0.1",
                &[],
            )
            .await;
        assert_eq!(r.status, StatusCode::OK, "{}", r.text);
    }
    let gone = rig.get(&format!("/captures/{}", ids[0])).await;
    assert_eq!(gone.status, StatusCode::NOT_FOUND);
    // The stream was not held back: it is still on air.
    assert_eq!(rig.server.row("a").await["status"], "onair");
}

/// The TS packets of a `.ts` capture, after checking that it holds nothing but whole packets.
fn ts_packets(bytes: &[u8]) -> usize {
    assert!(!bytes.is_empty(), "the capture is empty");
    assert_eq!(bytes.len() % 188, 0, "whole TS packets only");
    assert!(
        bytes.chunks(188).all(|p| p[0] == 0x47),
        "every packet starts with 0x47"
    );
    bytes.len() / 188
}

/// Captures `target` of stream `a` for two seconds as a plain `.ts` and returns the file.
async fn capture_ts(rig: &Rig, target: &str) -> Vec<u8> {
    let c = rig
        .start_capture(&json!({
            "stream": "a", "side": "output", "target": target, "format": "ts", "seconds": 2
        }))
        .await;
    let done = rig.finished(c["id"].as_str().unwrap()).await;
    assert_eq!(done["state"], "done", "{done}");
    assert_eq!(done["content"], "ts", "{done}");
    let bytes = rig.download(done["id"].as_str().unwrap()).await;
    assert_eq!(bytes.len() as u64, done["size_bytes"].as_u64().unwrap());
    bytes
}

#[tokio::test]
async fn an_http_ts_output_with_a_viewer_is_captured_once_for_the_output() {
    let rig = Rig::start("pc-http-viewer").await;
    // One viewer that keeps reading.
    let (_, mut tcp) = rig.server.open_stream("/play/a", 188).await;
    let viewer = tokio::spawn(async move {
        use tokio::io::AsyncReadExt;
        let mut buf = vec![0u8; 64 * 1024];
        while matches!(tcp.read(&mut buf).await, Ok(n) if n > 0) {}
    });
    let packets = ts_packets(&capture_ts(&rig, "http").await);
    viewer.abort();
    // Two seconds of the fixture: far more than a handful of packets.
    assert!(packets > 100, "{packets} packets");

    // A pcap of the same output: the TS in synthetic UDP/IP, like any non-UDP output.
    let c = rig
        .start_capture(&json!({ "stream": "a", "side": "output", "target": "http", "seconds": 1 }))
        .await;
    let done = rig.finished(c["id"].as_str().unwrap()).await;
    assert_eq!(done["content"], "ts_in_udp", "{done}");
    let found = datagrams(&rig.download(done["id"].as_str().unwrap()).await);
    assert!(found.len() > 10, "{} datagrams", found.len());
    assert!(
        found
            .iter()
            .all(|(_, p)| is_plain_ts(p) && p.len() <= 7 * 188)
    );
}

#[tokio::test]
async fn an_http_ts_output_without_viewers_still_records_what_it_would_send() {
    let rig = Rig::start("pc-http-idle").await;
    let packets = ts_packets(&capture_ts(&rig, "http").await);
    assert!(packets > 100, "{packets} packets");
}

#[tokio::test]
async fn hls_and_dash_outputs_are_captured_as_the_ts_they_segment() {
    let rig = Rig::start("pc-segmented").await;
    for target in ["hls", "dash"] {
        let packets = ts_packets(&capture_ts(&rig, target).await);
        assert!(packets > 100, "{target}: {packets} packets");
    }
}
