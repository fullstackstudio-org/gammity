//! Everything around a stream that is transcoded inline speaks of the stream (AD-75, package
//! 13.13b.4), end to end: a real `gammity run` process with the fake transcoding backend (no
//! ffmpeg) runs the stream `tv` (parts `tv~source`, `tv~sd` and the transcoder `tv~transcode`)
//! next to a standalone transcoder, and:
//!
//! - the alert events and the WebSocket events carry the stream and the part, never a
//!   (internal) id;
//! - the sessions on another rendition are the stream's, with `rendition`, live (REST and
//!   WebSocket) and in the statistics (records and CSV);
//! - the `gammity_transcoder_*` metrics gain the `stream` label of an inline transcoder and
//!   leave a standalone one as it was; metrics of the parts keep their real ids;
//! - the log lines of a part are lines of the stream, with the internal id in `part`;
//! - the EPG export has one channel per stream, and bulk actions answer `409
//!   managed_by_stream` for a part.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::needless_pass_by_value
)]

mod support;

use std::io::{Read, Write};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use futures_util::{SinkExt, StreamExt};
use serde_json::{Value, json};
use support::cluster::{get, send};
use support::link::{LinkNode, LinkRig, Ports, fixture, wait_until};
use tokio_tungstenite::tungstenite::Message as WsMessage;
use tokio_tungstenite::tungstenite::client::IntoClientRequest;

const FAKE: [(&str, &str); 1] = [("GAMMITY_TRANSCODE_BACKEND", "fake:{}")];
const LONG: Duration = Duration::from_secs(30);

fn file(id: &str) -> Value {
    json!({ "type": "file", "id": id, "path": fixture("h264_aac_spts.ts") })
}

fn rendition(id: &str, height: u32, kbps: u32) -> Value {
    json!({ "id": id, "video": { "codec": "h264", "height": height, "bitrate_kbps": kbps } })
}

fn streams() -> Value {
    json!([
        {
            "id": "tv", "inputs": [file("f")],
            "epg": { "source": "guide", "channel": "ch1", "xmltv_id": "tv.example.net" },
            "transcode": { "gop_s": 2, "renditions": [rendition("hd", 720, 2000), rendition("sd", 360, 800)] },
            "outputs": [
                { "type": "http_ts", "id": "play" },
                { "type": "http_ts", "id": "lite", "rendition": "sd", "path": "/play/tv-sd" }
            ]
        },
        { "id": "plain", "inputs": [file("f")], "outputs": [{ "type": "http_ts", "id": "play" }] },
        {
            "id": "plain_sd",
            "inputs": [{ "type": "transcode", "id": "t", "transcoder": "ladder", "rendition": "sd" }]
        }
    ])
}

fn extra(hook: Option<u16>) -> Value {
    let mut extra = json!({
        "transcoders": [{ "id": "ladder", "source": "plain", "renditions": [rendition("sd", 360, 500)] }],
        "epg": {
            "sources": [{ "id": "guide", "type": "xmltv", "path": "/nonexistent/guide.xml" }],
            "exports": [{ "id": "all", "http": true }]
        },
        "settings": { "sessions": { "enabled": true } }
    });
    if let Some(port) = hook {
        extra["monitoring"] = json!({ "exporters": [{
            "type": "webhook", "id": "hook", "url": format!("http://127.0.0.1:{port}/hook"),
            "events": ["input_switch", "input_down", "input_up", "stream_onair", "stream_offair"]
        }] });
    }
    extra
}

fn node(rig: &LinkRig, name: &str, hook: Option<u16>) -> LinkNode {
    LinkNode::start_full(
        rig.root(),
        name,
        Ports::new(),
        json!({}),
        streams(),
        &json!(["api", "play"]),
        &extra(hook),
        &FAKE,
    )
}

fn running(n: &LinkNode) -> bool {
    n.data("/api/v1/transcoders/tv~transcode")["state"] == "running"
}

fn on_air(n: &LinkNode) {
    wait_until("the worker runs", LONG, || running(n));
    wait_until("the stream is on air", LONG, || {
        n.data("/api/v1/streams")
            .as_array()
            .and_then(|l| l.iter().find(|r| r["id"] == "tv").cloned())
            .is_some_and(|r| r["status"] == "onair")
    });
}

/// A receiver of webhook posts on loopback: the bodies it got.
fn webhook() -> (u16, Arc<Mutex<Vec<String>>>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let bodies: Arc<Mutex<Vec<String>>> = Arc::default();
    let seen = Arc::clone(&bodies);
    std::thread::spawn(move || {
        for conn in listener.incoming() {
            let Ok(mut conn) = conn else { return };
            let _ = conn.set_read_timeout(Some(Duration::from_secs(5)));
            let mut raw = Vec::new();
            let mut chunk = [0u8; 4096];
            let (head_end, length) = loop {
                let n = conn.read(&mut chunk).unwrap_or(0);
                if n == 0 {
                    break (0, 0);
                }
                raw.extend_from_slice(&chunk[..n]);
                if let Some(i) = raw.windows(4).position(|w| w == b"\r\n\r\n") {
                    let head = String::from_utf8_lossy(&raw[..i]).to_lowercase();
                    let length = head
                        .lines()
                        .find_map(|l| l.strip_prefix("content-length:"))
                        .and_then(|v| v.trim().parse::<usize>().ok())
                        .unwrap_or(0);
                    break (i + 4, length);
                }
            };
            if head_end == 0 {
                continue;
            }
            while raw.len() < head_end + length {
                let n = conn.read(&mut chunk).unwrap_or(0);
                if n == 0 {
                    break;
                }
                raw.extend_from_slice(&chunk[..n]);
            }
            seen.lock()
                .unwrap()
                .push(String::from_utf8_lossy(&raw[head_end..]).into_owned());
            let _ = conn
                .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 0\r\nConnection: close\r\n\r\n");
        }
    });
    (port, bodies)
}

/// A client that watches `path` and keeps the connection open: its session lasts until the
/// returned stream is dropped.
fn watch(addr: SocketAddr, path: &str) -> TcpStream {
    let mut stream = TcpStream::connect_timeout(&addr, Duration::from_secs(2)).unwrap();
    stream
        .set_read_timeout(Some(Duration::from_secs(10)))
        .unwrap();
    stream
        .write_all(format!("GET {path} HTTP/1.1\r\nHost: 127.0.0.1\r\n\r\n").as_bytes())
        .unwrap();
    let mut head = [0u8; 12];
    stream.read_exact(&mut head).unwrap();
    assert!(
        String::from_utf8_lossy(&head).starts_with("HTTP/1.1 200"),
        "{path} did not answer 200"
    );
    stream
}

/// The body of a chunked response (the CSV is streamed), without the chunk framing.
fn dechunk(body: &str) -> String {
    let mut out = String::new();
    let mut rest = body;
    while let Some((size, tail)) = rest.split_once("\r\n") {
        let Ok(size) = usize::from_str_radix(size.trim(), 16) else {
            break;
        };
        if size == 0 || tail.len() < size {
            break;
        }
        out.push_str(&tail[..size]);
        rest = tail[size..].strip_prefix("\r\n").unwrap_or(&tail[size..]);
    }
    out
}

fn sessions(n: &LinkNode) -> Vec<Value> {
    n.data("/api/v1/sessions")
        .as_array()
        .cloned()
        .unwrap_or_default()
}

#[test]
fn alerts_name_the_stream_and_the_part() {
    let rig = LinkRig::new("inline-sat-alerts");
    let (port, bodies) = webhook();
    let n = node(&rig, "n", Some(port));
    on_air(&n);
    // Restarting the stream restarts its parts: the source part selects its input again.
    let r = send(n.api(), "POST", "/api/v1/streams/tv/restart", None, &[]).unwrap();
    assert_eq!(r.status, 200, "{}", r.body);
    wait_until("an input_switch alert arrives", LONG, || {
        bodies
            .lock()
            .unwrap()
            .iter()
            .any(|b| b.contains("\"input_switch\"") && b.contains("\"stream\":\"tv\""))
    });
    let all = bodies.lock().unwrap().clone();
    for body in &all {
        assert!(!body.contains('~'), "an alert names an internal id: {body}");
    }
    let switch: Value = all
        .iter()
        .map(|b| serde_json::from_str::<Value>(b).unwrap())
        .find(|v| v["event"] == "input_switch" && v["stream"] == "tv")
        .expect("the switch of the stream");
    assert_eq!(switch["part"], "source", "{switch}");
    assert_eq!(switch["input"], "f", "{switch}");
    // A stream without parts has no `part`.
    let plain: Option<Value> = all
        .iter()
        .map(|b| serde_json::from_str::<Value>(b).unwrap())
        .find(|v| v["event"] == "input_switch" && v["stream"] == "plain");
    if let Some(plain) = plain {
        assert!(plain.get("part").is_none(), "{plain}");
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_websocket_speaks_of_the_stream() {
    let rig = LinkRig::new("inline-sat-ws");
    let n = node(&rig, "n", None);
    on_air(&n);
    let _watcher = watch(n.api(), "/play/tv-sd");

    let mut request = format!("ws://{}/api/v1/ws", n.api())
        .into_client_request()
        .unwrap();
    request
        .headers_mut()
        .insert("authorization", support::test_auth::BEARER.parse().unwrap());
    let (mut client, _) = tokio_tungstenite::connect_async(request).await.unwrap();
    client
        .send(WsMessage::text(
            json!({ "type": "subscribe", "topics": ["streams", "sessions", "logs"] }).to_string(),
        ))
        .await
        .unwrap();
    // Restarting the stream restarts its parts: the source part selects its input again.
    let (code, _) = {
        let r = send(n.api(), "POST", "/api/v1/streams/tv/restart", None, &[]).unwrap();
        (r.status, r.json())
    };
    assert_eq!(code, 200);

    let (mut event, mut sessions_seen, mut snapshot) = (None, None, None);
    let deadline = tokio::time::Instant::now() + LONG;
    while (event.is_none() || sessions_seen.is_none() || snapshot.is_none())
        && tokio::time::Instant::now() < deadline
    {
        let Ok(Some(Ok(WsMessage::Text(text)))) =
            tokio::time::timeout(Duration::from_secs(5), client.next()).await
        else {
            continue;
        };
        let v: Value = serde_json::from_str(text.as_str()).unwrap();
        // No message of any kind names an internal id as a stream or a session's stream.
        match v["type"].as_str().unwrap_or_default() {
            "stream.event" => {
                assert!(
                    !v["stream"].as_str().unwrap().contains('~'),
                    "an event names an internal id: {v}"
                );
                if v["kind"] == "input_switch" && v["stream"] == "tv" {
                    event = Some(v);
                }
            }
            "sessions.snapshot" | "sessions.update" => {
                let list = v["sessions"].as_array().or(v["added"].as_array());
                if let Some(s) = list.and_then(|l| l.iter().find(|s| s["rendition"] == "sd")) {
                    sessions_seen = Some(s.clone());
                }
            }
            "streams.snapshot" => {
                let rows = v["streams"].as_array().unwrap();
                assert!(
                    rows.iter()
                        .all(|r| !r["id"].as_str().unwrap().contains('~')),
                    "{v}"
                );
                snapshot = Some(v);
            }
            "log" => {
                for line in v["lines"].as_array().unwrap() {
                    if let Some(stream) = line["stream"].as_str() {
                        assert!(!stream.contains('~'), "a log line names a part: {line}");
                    }
                }
            }
            _ => {}
        }
    }
    let event = event.expect("a stream.event of the stream");
    assert_eq!(event["part"], "source", "{event}");
    let s = sessions_seen.expect("the session on the rendition");
    assert_eq!(s["stream"], "tv", "{s}");
    assert_eq!(s["output"], "lite", "{s}");
    assert!(snapshot.is_some());
}

#[test]
fn sessions_on_a_rendition_are_the_streams_with_the_rendition() {
    let rig = LinkRig::new("inline-sat-sessions");
    let n = node(&rig, "n", None);
    on_air(&n);
    let own = watch(n.api(), "/play/tv");
    let lite = watch(n.api(), "/play/tv-sd");
    wait_until("both sessions are listed", LONG, || sessions(&n).len() == 2);

    let list = sessions(&n);
    assert!(
        list.iter().all(|s| s["stream"] == "tv"),
        "every session is the stream's: {list:?}"
    );
    let on_sd: Vec<&Value> = list.iter().filter(|s| s["rendition"] == "sd").collect();
    assert_eq!(on_sd.len(), 1, "{list:?}");
    assert_eq!(on_sd[0]["output"], "lite");
    let on_stream: Vec<&Value> = list
        .iter()
        .filter(|s| s.get("rendition").is_none())
        .collect();
    assert_eq!(on_stream.len(), 1, "{list:?}");
    assert_eq!(on_stream[0]["output"], "play");
    assert!(!n.get("/api/v1/sessions").unwrap().body.contains('~'));

    // The status of the stream lists both, each under the stream.
    let status = n.data("/api/v1/streams/tv/status");
    let in_status = status["sessions"].as_array().unwrap();
    assert_eq!(in_status.len(), 2, "{status}");
    assert!(in_status.iter().all(|s| s["stream"] == "tv"), "{status}");
    assert_eq!(status["parts"][0]["sessions"], 1, "{}", status["parts"]);

    // The statistics record them under the stream, with the part.
    drop(own);
    drop(lite);
    wait_until("both sessions ended and were recorded", LONG, || {
        n.data("/api/v1/stats/sessions")["records"]
            .as_array()
            .is_some_and(|r| r.len() == 2)
    });
    let records = n.data("/api/v1/stats/sessions")["records"]
        .as_array()
        .unwrap()
        .clone();
    assert!(records.iter().all(|r| r["stream"] == "tv"), "{records:?}");
    assert_eq!(
        records.iter().filter(|r| r["rendition"] == "sd").count(),
        1,
        "{records:?}"
    );
    let summary = n.data("/api/v1/stats/summary?group_by=stream");
    let rows = summary["rows"].as_array().unwrap();
    assert_eq!(rows.len(), 1, "one stream: {summary}");
    assert_eq!(rows[0]["stream"], "tv");
    assert_eq!(rows[0]["sessions"], 2);
    let csv = dechunk(&n.get("/api/v1/stats/export.csv").unwrap().body);
    let header = csv.lines().next().unwrap();
    // New columns are only ever appended after `rendition` (known clients came later).
    assert!(header.contains(",end_reason,rendition,"), "{header}");
    assert!(!csv.contains('~'), "{csv}");
    assert_eq!(
        csv.lines().filter(|l| l.contains(",sd,")).count(),
        1,
        "{csv}"
    );

    // Prometheus counts them under the stream.
    let metrics = get(n.api(), "/metrics", &[]).unwrap().body;
    let ended: Vec<&str> = metrics
        .lines()
        .filter(|l| l.starts_with("gammity_sessions_ended_total"))
        .collect();
    assert!(
        ended.iter().all(|l| l.contains("stream=\"tv\"")),
        "{ended:?}"
    );
}

#[test]
fn transcoder_metrics_gain_the_stream_label_and_the_parts_keep_their_ids() {
    let rig = LinkRig::new("inline-sat-metrics");
    let n = node(&rig, "n", None);
    on_air(&n);
    wait_until("the standalone transcoder runs", LONG, || {
        n.data("/api/v1/transcoders/ladder")["state"] == "running"
    });
    let metrics = get(n.api(), "/metrics", &[]).unwrap().body;
    let has = |needle: &str| metrics.lines().any(|l| l.contains(needle));
    // The transcoder of the stream: its real id, and the stream it belongs to.
    assert!(
        has(
            "gammity_transcoder_state{transcoder=\"tv~transcode\",state=\"running\",stream=\"tv\"} 1"
        ),
        "{metrics}"
    );
    assert!(
        has(
            "gammity_transcoder_rendition_bytes_total{transcoder=\"tv~transcode\",rendition=\"sd\",stream=\"tv\"}"
        ),
        "{metrics}"
    );
    assert!(
        has("gammity_transcoder_restarts_total{transcoder=\"tv~transcode\",stream=\"tv\"}"),
        "{metrics}"
    );
    // A standalone transcoder is what it always was: no `stream` label.
    assert!(
        has("gammity_transcoder_state{transcoder=\"ladder\",state=\"running\"} 1"),
        "{metrics}"
    );
    assert!(
        has("gammity_transcoder_rendition_bytes_total{transcoder=\"ladder\",rendition=\"sd\"}"),
        "{metrics}"
    );
    assert!(
        !metrics
            .lines()
            .any(|l| l.contains("transcoder=\"ladder\"") && l.contains("stream=")),
        "{metrics}"
    );
    // Metrics of the parts keep the real ids, and they report what the parts really do.
    let state = |id: &str| {
        let needle = format!("gammity_stream_onair{{stream=\"{id}\"}} ");
        metrics
            .lines()
            .find_map(|l| l.strip_prefix(&needle))
            .map(str::to_owned)
    };
    assert_eq!(state("tv~source").as_deref(), Some("1"), "{metrics}");
    assert_eq!(state("tv~sd").as_deref(), Some("1"), "{metrics}");
    assert_eq!(state("tv").as_deref(), Some("1"), "{metrics}");
    // The number of streams is the number the operator sees.
    let streams: Vec<&str> = metrics
        .lines()
        .filter(|l| l.starts_with("gammity_streams "))
        .collect();
    assert_eq!(streams, ["gammity_streams 3"], "tv, plain and plain_sd");
}

#[test]
fn log_lines_of_a_part_are_lines_of_the_stream() {
    let rig = LinkRig::new("inline-sat-logs");
    let n = node(&rig, "n", None);
    on_air(&n);
    let lines = n.data("/api/v1/logs?limit=500");
    let lines = lines.as_array().unwrap();
    assert!(
        lines
            .iter()
            .all(|l| !l["stream"].as_str().unwrap_or_default().contains('~')),
        "a log line names an internal id as its stream"
    );
    // Lines of the parts keep the internal id, in `part`.
    let parts: Vec<&str> = lines.iter().filter_map(|l| l["part"].as_str()).collect();
    assert!(!parts.is_empty(), "no line of a part: {lines:?}");
    assert!(parts.iter().all(|p| p.starts_with("tv~")), "{parts:?}");
    // Filtering on the stream finds them, and so does the internal id.
    let of_tv = n.data("/api/v1/logs?stream=tv&limit=500");
    let of_tv = of_tv.as_array().unwrap();
    assert!(of_tv.iter().all(|l| l["stream"] == "tv"), "{of_tv:?}");
    assert!(of_tv.iter().any(|l| l.get("part").is_some()), "{of_tv:?}");
    let part = parts[0];
    let of_part = n.data(&format!("/api/v1/logs?stream={part}&limit=500"));
    let of_part = of_part.as_array().unwrap();
    assert!(!of_part.is_empty());
    assert!(of_part.iter().all(|l| l["part"] == part), "{of_part:?}");
}

#[test]
fn tools_skip_the_parts() {
    let rig = LinkRig::new("inline-sat-tools");
    let n = node(&rig, "n", None);
    on_air(&n);

    // A bulk action on a part is the part of a stream: 409, naming the stream.
    let revision = n.get("/api/v1/config").unwrap().json()["revision"]
        .as_str()
        .unwrap()
        .to_owned();
    for action in [
        json!({ "action": "disable", "ids": ["tv~sd"], "revision": revision }),
        json!({ "action": "delete", "ids": ["tv~source"], "revision": revision }),
        json!({ "action": "edit", "ids": ["plain", "tv~sd"], "revision": revision,
                "operations": [{ "op": "set", "path": "name", "value": "x" }] }),
    ] {
        let r = send(n.api(), "POST", "/api/v1/bulk/streams", Some(&action), &[]).unwrap();
        assert_eq!(r.status, 409, "{}", r.body);
        let body = r.json();
        assert_eq!(body["error"]["code"], "managed_by_stream", "{body}");
        assert!(
            body["error"]["message"].as_str().unwrap().contains("'tv'"),
            "{body}"
        );
    }
    // The stream itself is edited like any stream, and the plan names only the stream.
    let plan = send(
        n.api(),
        "POST",
        "/api/v1/bulk/streams/plan",
        Some(
            &json!({ "action": "add_tags", "ids": ["tv"], "tags": ["news"], "revision": revision }),
        ),
        &[],
    )
    .unwrap();
    assert_eq!(plan.status, 200, "{}", plan.body);
    assert!(!plan.body.contains('~'), "{}", plan.body);

    // The config the operator exports, and the optimisation report, know no part.
    for path in ["/api/v1/config", "/api/v1/system/optimize"] {
        let r = n.get_slow(path).unwrap();
        assert!(r.status < 500, "{path}: {}", r.status);
        assert!(!r.body.contains('~'), "{path} names an internal id");
    }

    // The EPG export holds one channel per stream: its parts share the guide, but they are
    // no channels. (No guide data here, so the document is empty; what matters is the
    // channel list the export was built with.)
    let exports = n.data("/api/v1/epg/exports");
    assert!(!exports.to_string().contains('~'), "{exports}");
}
