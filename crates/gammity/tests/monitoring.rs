//! Monitoring exporters against local test servers: InfluxDB line protocol (v2 and v1),
//! webhooks with retry, the Zabbix sender protocol, and the alert exporters (Slack, the test
//! action and the exporter status). Nothing here talks to a real chat service.

#![allow(clippy::unwrap_used, clippy::expect_used)]

mod common;

use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use common::{Server, fixture};
use serde_json::Value;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;

/// One request a test server received.
#[derive(Debug, Clone)]
struct Captured {
    request_line: String,
    headers: HashMap<String, String>,
    body: Vec<u8>,
}

impl Captured {
    fn text(&self) -> String {
        String::from_utf8_lossy(&self.body).into_owned()
    }
}

/// A minimal HTTP server: records every request and answers with the status `answer` gives
/// for the n-th request (0-based).
async fn http_server(
    answer: impl Fn(usize) -> u16 + Send + Sync + 'static,
) -> (u16, Arc<Mutex<Vec<Captured>>>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let seen: Arc<Mutex<Vec<Captured>>> = Arc::default();
    let log = Arc::clone(&seen);
    tokio::spawn(async move {
        loop {
            let Ok((mut conn, _)) = listener.accept().await else {
                return;
            };
            let mut raw = Vec::new();
            let mut chunk = [0u8; 4096];
            let (head_end, length) = loop {
                let n = conn.read(&mut chunk).await.unwrap_or(0);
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
                let n = conn.read(&mut chunk).await.unwrap_or(0);
                if n == 0 {
                    break;
                }
                raw.extend_from_slice(&chunk[..n]);
            }
            let head = String::from_utf8_lossy(&raw[..head_end - 4]).into_owned();
            let mut lines = head.lines();
            let request_line = lines.next().unwrap_or_default().to_owned();
            let headers = lines
                .filter_map(|l| l.split_once(':'))
                .map(|(k, v)| (k.trim().to_lowercase(), v.trim().to_owned()))
                .collect();
            let n = {
                let mut seen = log.lock().unwrap();
                seen.push(Captured {
                    request_line,
                    headers,
                    body: raw[head_end..].to_vec(),
                });
                seen.len() - 1
            };
            let status = answer(n);
            let _ = conn
                .write_all(
                    format!(
                        "HTTP/1.1 {status} X\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
                    )
                    .as_bytes(),
                )
                .await;
        }
    });
    (port, seen)
}

async fn wait_for<T>(what: &str, mut f: impl FnMut() -> Option<T>) -> T {
    for _ in 0..300 {
        if let Some(v) = f() {
            return v;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    panic!("timed out waiting for: {what}");
}

fn streams() -> String {
    format!(
        r#"{{ "id": "a", "inputs": [{{ "type": "file", "id": "f", "path": "{}" }}],
              "outputs": [{{ "type": "http_ts", "id": "http" }}] }}"#,
        fixture("h264_aac_spts.ts")
    )
}

#[tokio::test]
async fn influxdb_receives_line_protocol_for_v2_and_v1() {
    let (v2_port, v2) = http_server(|_| 204).await;
    let (v1_port, v1) = http_server(|_| 204).await;
    let text = format!(
        r#"{{ "version": 1,
            "monitoring": {{ "exporters": [
              {{ "type": "influxdb", "id": "v2", "url": "http://127.0.0.1:{v2_port}",
                 "org": "my org", "bucket": "tv", "token": "secret-token", "interval_s": 1,
                 "tags": {{ "site": "lab one" }} }},
              {{ "type": "influxdb", "id": "v1", "api": "v1", "url": "http://127.0.0.1:{v1_port}/",
                 "database": "gammity", "username": "writer", "password": "pw", "interval_s": 1 }}
            ] }},
            "streams": [{}] }}"#,
        streams()
    );
    let s = Server::start("influx", &text).await;
    s.wait_until("a is on air", async |s| {
        s.row("a").await["status"] == "onair"
    })
    .await;

    // Wait for a push that already sees the stream on air.
    let req = wait_for("a v2 write with the stream on air", || {
        v2.lock()
            .unwrap()
            .iter()
            .find(|c| {
                c.text()
                    .contains("gammity_stream,site=lab\\ one,stream=a onair=1i")
            })
            .cloned()
    })
    .await;
    assert_eq!(
        req.request_line,
        "POST /api/v2/write?org=my%20org&bucket=tv&precision=ns HTTP/1.1"
    );
    assert_eq!(req.headers["authorization"], "Token secret-token");
    let body = req.text();
    for measurement in [
        "gammity_system,site=lab\\ one ",
        "gammity_stream_sessions,protocol=http_ts,site=lab\\ one,stream=a sessions=0i",
        "gammity_input,input=f,site=lab\\ one,stream=a up=1i,",
        "gammity_output,output=http,site=lab\\ one,stream=a state=\"running\",",
    ] {
        assert!(body.contains(measurement), "{measurement}\n{body}");
    }
    // Every line ends with a nanosecond timestamp.
    for line in body.lines() {
        let ts = line.rsplit(' ').next().unwrap();
        assert!(
            ts.len() >= 18 && ts.chars().all(|c| c.is_ascii_digit()),
            "{line}"
        );
    }

    let req = wait_for("a v1 write", || v1.lock().unwrap().first().cloned()).await;
    assert_eq!(
        req.request_line,
        "POST /write?db=gammity&precision=ns HTTP/1.1"
    );
    // Basic auth `writer:pw`.
    assert_eq!(req.headers["authorization"], "Basic d3JpdGVyOnB3");
    assert!(req.text().contains("gammity_stream,stream=a "));
}

#[tokio::test]
async fn a_webhook_gets_failover_events_and_retries_failed_deliveries() {
    // The first delivery fails, the second works.
    let (port, seen) = http_server(|n| if n == 0 { 503 } else { 200 }).await;
    let text = format!(
        r#"{{ "version": 1,
            "monitoring": {{ "exporters": [
              {{ "type": "webhook", "id": "hook", "url": "http://127.0.0.1:{port}/events",
                 "headers": {{ "X-Test": "hello" }}, "events": ["input_switch"], "retries": 3 }}
            ] }},
            "streams": [
              {{ "id": "fo",
                 "backup": {{ "down_after_s": 1, "initial_delay_s": 1, "start_delay_s": 1 }},
                 "inputs": [
                   {{ "type": "file", "id": "bad", "path": "/nonexistent/gammity-test.ts" }},
                   {{ "type": "file", "id": "good", "path": "{}" }} ],
                 "outputs": [{{ "type": "http_ts", "id": "http" }}] }} ] }}"#,
        fixture("h264_aac_spts.ts")
    );
    let _s = Server::start("webhook", &text).await;
    // The retry waits one second after the first failure.
    let (first, second) = wait_for("two deliveries of the same event", || {
        let seen = seen.lock().unwrap();
        (seen.len() >= 2).then(|| (seen[0].clone(), seen[1].clone()))
    })
    .await;
    assert_eq!(first.request_line, "POST /events HTTP/1.1");
    assert_eq!(first.headers["x-test"], "hello");
    assert_eq!(first.headers["content-type"], "application/json");
    assert_eq!(first.body, second.body, "the retry sends the same event");
    let event: Value = serde_json::from_slice(&second.body).unwrap();
    assert_eq!(event["source"], "gammity");
    assert_eq!(event["event"], "input_switch");
    assert_eq!(event["stream"], "fo");
    assert_eq!(event["from"], "bad");
    assert_eq!(event["input"], "good");
    assert!(event["time"].as_str().unwrap().ends_with('Z'));
}

#[tokio::test]
async fn zabbix_receives_the_sender_packet() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let packets: Arc<Mutex<Vec<Value>>> = Arc::default();
    let log = Arc::clone(&packets);
    tokio::spawn(async move {
        loop {
            let Ok((mut conn, _)) = listener.accept().await else {
                return;
            };
            let mut header = [0u8; 13];
            conn.read_exact(&mut header).await.unwrap();
            assert_eq!(&header[..5], b"ZBXD\x01");
            let len = u64::from_le_bytes(header[5..13].try_into().unwrap());
            let mut body = vec![0u8; usize::try_from(len).unwrap()];
            conn.read_exact(&mut body).await.unwrap();
            log.lock()
                .unwrap()
                .push(serde_json::from_slice(&body).unwrap());
            let answer = br#"{"response":"success","info":"processed: 1; failed: 0; total: 1"}"#;
            let mut out = b"ZBXD\x01".to_vec();
            out.extend_from_slice(&(answer.len() as u64).to_le_bytes());
            out.extend_from_slice(answer);
            let _ = conn.write_all(&out).await;
        }
    });
    let text = format!(
        r#"{{ "version": 1,
            "monitoring": {{ "exporters": [
              {{ "type": "zabbix", "id": "zbx", "address": "127.0.0.1:{port}",
                 "host": "gammity-lab", "interval_s": 1 }} ] }},
            "streams": [{}] }}"#,
        streams()
    );
    let s = Server::start("zabbix", &text).await;
    s.wait_until("a is on air", async |s| {
        s.row("a").await["status"] == "onair"
    })
    .await;
    let request = wait_for("a push that sees the stream on air", || {
        packets
            .lock()
            .unwrap()
            .iter()
            .find(|p| {
                p["data"].as_array().is_some_and(|d| {
                    d.iter()
                        .any(|i| i["key"] == "gammity.stream.onair[a]" && i["value"] == "1")
                })
            })
            .cloned()
    })
    .await;
    assert_eq!(request["request"], "sender data");
    let items: HashMap<String, String> = request["data"]
        .as_array()
        .unwrap()
        .iter()
        .map(|i| {
            assert_eq!(i["host"], "gammity-lab");
            (
                i["key"].as_str().unwrap().to_owned(),
                i["value"].as_str().unwrap().to_owned(),
            )
        })
        .collect();
    assert_eq!(items["gammity.streams"], "1");
    assert_eq!(items["gammity.input.up[a,f]"], "1");
    assert_eq!(items["gammity.output.state[a,http]"], "running");
    let discovery: Value = serde_json::from_str(&items["gammity.streams.discovery"]).unwrap();
    assert_eq!(discovery["data"][0]["{#STREAM}"], "a");
}

#[tokio::test]
async fn a_dead_exporter_target_does_not_disturb_the_streams() {
    // Nothing listens on port 1: every push fails, the stream still runs and plays.
    let text = format!(
        r#"{{ "version": 1,
            "monitoring": {{ "exporters": [
              {{ "type": "influxdb", "id": "dead", "url": "http://127.0.0.1:1", "org": "o",
                 "bucket": "b", "interval_s": 1, "timeout_s": 1 }},
              {{ "type": "webhook", "id": "deadhook", "url": "http://127.0.0.1:1/x",
                 "retries": 1, "queue": 2 }} ] }},
            "streams": [{}] }}"#,
        streams()
    );
    let s = Server::start("dead-exporter", &text).await;
    s.wait_until("a is on air", async |s| {
        s.row("a").await["status"] == "onair"
    })
    .await;
    tokio::time::sleep(Duration::from_millis(2500)).await;
    assert_eq!(s.row("a").await["status"], "onair");
    let (head, _conn) = s.open_stream("/play/a", 1316).await;
    assert!(head.starts_with("HTTP/1.1 200"), "{head}");
}

#[tokio::test]
async fn exporters_follow_config_changes() {
    let (port, seen) = http_server(|_| 204).await;
    let with = |interval: u32, enabled: bool| {
        format!(
            r#"{{ "version": 1,
                "monitoring": {{ "exporters": [
                  {{ "type": "influxdb", "id": "i", "url": "http://127.0.0.1:{port}", "org": "o",
                     "bucket": "b", "interval_s": {interval}, "enabled": {enabled} }} ] }},
                "streams": [{}] }}"#,
            streams()
        )
    };
    let s = Server::start("exporter-reload", &with(1, true)).await;
    wait_for("the first push", || {
        (!seen.lock().unwrap().is_empty()).then_some(())
    })
    .await;
    // Disabling stops the pushes.
    s.write_config(&with(1, false));
    s.wait_until("the config is applied", async |s| {
        !s.store.config().monitoring.exporters[0].enabled()
    })
    .await;
    tokio::time::sleep(Duration::from_millis(1500)).await;
    let count = seen.lock().unwrap().len();
    tokio::time::sleep(Duration::from_millis(2500)).await;
    assert_eq!(
        seen.lock().unwrap().len(),
        count,
        "a disabled exporter is silent"
    );
}

fn rtmp_event(kind: gammity_core::StreamEventKind, stream: &str) -> gammity_core::StreamEvent {
    gammity_core::StreamEvent {
        stream: gammity_core::StreamId::new(stream),
        kind,
        input: Some("cam".to_owned()),
        from: None,
        reason: "publisher connected".to_owned(),
        at_ms: 1_795_865_696_789,
        switch: None,
    }
}

#[tokio::test]
async fn rtmp_publish_events_are_opt_in() {
    let (listed_port, listed) = http_server(|_| 200).await;
    let (default_port, default) = http_server(|_| 200).await;
    let text = format!(
        r#"{{ "version": 1,
            "monitoring": {{ "exporters": [
              {{ "type": "webhook", "id": "listed", "url": "http://127.0.0.1:{listed_port}/",
                 "events": ["rtmp_publish_start", "rtmp_publish_end"] }},
              {{ "type": "webhook", "id": "everything", "url": "http://127.0.0.1:{default_port}/" }}
            ] }},
            "streams": [{}] }}"#,
        streams()
    );
    let s = Server::start("rtmp-events", &text).await;
    // The producer starts with the exporters; give the sinks a moment to subscribe.
    tokio::time::sleep(Duration::from_millis(300)).await;
    s.runtime.events().send(rtmp_event(
        gammity_core::StreamEventKind::RtmpPublishStart,
        "a",
    ));
    s.runtime.events().send(rtmp_event(
        gammity_core::StreamEventKind::RtmpPublishEnd,
        "a",
    ));
    let got = wait_for("both publish events", || {
        let seen = listed.lock().unwrap();
        (seen.len() >= 2).then(|| seen.clone())
    })
    .await;
    let kinds: Vec<String> = got
        .iter()
        .map(|c| serde_json::from_slice::<Value>(&c.body).unwrap()["event"].to_string())
        .collect();
    assert_eq!(kinds, ["\"rtmp_publish_start\"", "\"rtmp_publish_end\""]);
    let first: Value = serde_json::from_slice(&got[0].body).unwrap();
    assert_eq!(first["stream"], "a");
    assert_eq!(first["input"], "cam");
    assert_eq!(first["reason"], "publisher connected");
    // The exporter without an event list does not get them (it does get the other events,
    // such as the stream coming on air).
    tokio::time::sleep(Duration::from_millis(500)).await;
    for c in default.lock().unwrap().iter() {
        let event: Value = serde_json::from_slice(&c.body).unwrap();
        assert!(
            !event["event"].as_str().unwrap().starts_with("rtmp_"),
            "{event}"
        );
    }
}

#[tokio::test]
async fn dvr_events_are_opt_in() {
    let (listed_port, listed) = http_server(|_| 200).await;
    let (default_port, default) = http_server(|_| 200).await;
    let text = format!(
        r#"{{ "version": 1,
            "monitoring": {{ "exporters": [
              {{ "type": "webhook", "id": "listed", "url": "http://127.0.0.1:{listed_port}/",
                 "events": ["dvr_disk_full", "dvr_recording"] }},
              {{ "type": "webhook", "id": "everything", "url": "http://127.0.0.1:{default_port}/" }}
            ] }},
            "streams": [{}] }}"#,
        streams()
    );
    let s = Server::start("dvr-events", &text).await;
    tokio::time::sleep(Duration::from_millis(300)).await;
    let mut full = rtmp_event(gammity_core::StreamEventKind::DvrDiskFull, "a");
    full.input = None;
    full.reason = "No space left on device".to_owned();
    s.runtime.events().send(full);
    let mut back = rtmp_event(gammity_core::StreamEventKind::DvrRecording, "a");
    back.input = None;
    back.reason = "recording again after a full disk".to_owned();
    s.runtime.events().send(back);
    let got = wait_for("both DVR events", || {
        let seen = listed.lock().unwrap();
        (seen.len() >= 2).then(|| seen.clone())
    })
    .await;
    let events: Vec<Value> = got
        .iter()
        .map(|c| serde_json::from_slice(&c.body).unwrap())
        .collect();
    assert_eq!(events[0]["event"], "dvr_disk_full");
    assert_eq!(events[0]["stream"], "a");
    assert_eq!(events[0]["reason"], "No space left on device");
    assert_eq!(events[1]["event"], "dvr_recording");
    tokio::time::sleep(Duration::from_millis(500)).await;
    for c in default.lock().unwrap().iter() {
        let event: Value = serde_json::from_slice(&c.body).unwrap();
        assert!(
            !event["event"].as_str().unwrap().starts_with("dvr_"),
            "{event}"
        );
    }
}

#[tokio::test]
async fn slack_gets_failover_events_with_the_stream_name() {
    let (port, seen) = http_server(|_| 200).await;
    let text = format!(
        r#"{{ "version": 1,
            "monitoring": {{ "dashboard_url": "https://gammity.example.net",
              "exporters": [
                {{ "type": "slack", "id": "chat", "url": "http://127.0.0.1:{port}/services/T0/B0/xyz",
                   "events": ["input_switch"],
                   "template": "{{\"text\": \"{{{{stream_name}}}}: {{{{event}}}} to {{{{input}}}} <{{{{url}}}}>\"}}" }}
            ] }},
            "streams": [
              {{ "id": "fo", "name": "Failover One",
                 "backup": {{ "down_after_s": 1, "initial_delay_s": 1, "start_delay_s": 1 }},
                 "inputs": [
                   {{ "type": "file", "id": "bad", "path": "/nonexistent/gammity-test.ts" }},
                   {{ "type": "file", "id": "good", "path": "{}" }} ],
                 "outputs": [{{ "type": "http_ts", "id": "http" }}] }} ] }}"#,
        fixture("h264_aac_spts.ts")
    );
    let _s = Server::start("slack", &text).await;
    let request = wait_for("the failover message", || {
        seen.lock().unwrap().first().cloned()
    })
    .await;
    assert_eq!(request.request_line, "POST /services/T0/B0/xyz HTTP/1.1");
    let body: Value = serde_json::from_slice(&request.body).unwrap();
    assert_eq!(
        body["text"],
        "Failover One: input_switch to good <https://gammity.example.net/#/streams/fo>"
    );
}

#[tokio::test]
async fn the_test_action_and_the_status_follow_the_exporters() {
    let (port, seen) = http_server(|n| if n == 0 { 200 } else { 500 }).await;
    let text = format!(
        r#"{{ "version": 1,
            "monitoring": {{ "exporters": [
              {{ "type": "webhook", "id": "hook", "url": "http://127.0.0.1:{port}/in", "retries": 0,
                 "events": ["input_down"] }},
              {{ "type": "slack", "id": "chat", "enabled": false, "url": "http://127.0.0.1:{port}/s" }},
              {{ "type": "zabbix", "id": "zbx", "address": "127.0.0.1:1", "host": "h" }}
            ] }},
            "streams": [{}] }}"#,
        streams()
    );
    let s = Server::start("exporter-test", &text).await;
    s.wait_until("a is on air", async |s| {
        s.row("a").await["status"] == "onair"
    })
    .await;

    // A working receiver: the test message is marked and nothing else is sent.
    let reply = s
        .call(
            axum::http::Method::POST,
            "/api/v1/monitoring/exporters/hook/test",
            "127.0.0.1",
            &[],
        )
        .await;
    assert_eq!(reply.status, 200, "{}", reply.text);
    assert_eq!(reply.json()["data"]["ok"], true);
    let sent: Value = serde_json::from_slice(&seen.lock().unwrap()[0].body).unwrap();
    assert_eq!(sent["event"], "test");
    assert_eq!(sent["test"], true);

    // A failing receiver is reported in the answer, in one attempt.
    let reply = s
        .call(
            axum::http::Method::POST,
            "/api/v1/monitoring/exporters/hook/test",
            "127.0.0.1",
            &[],
        )
        .await;
    assert_eq!(reply.status, 200);
    assert_eq!(reply.json()["data"]["ok"], false);
    assert!(
        reply.json()["data"]["error"]
            .as_str()
            .unwrap()
            .contains("500"),
        "{}",
        reply.text
    );
    assert_eq!(seen.lock().unwrap().len(), 2);

    // Disabled exporters can be tested too; unknown ones and metric exporters cannot.
    for (id, status) in [("chat", 200), ("nope", 404), ("zbx", 400)] {
        let reply = s
            .call(
                axum::http::Method::POST,
                &format!("/api/v1/monitoring/exporters/{id}/test"),
                "127.0.0.1",
                &[],
            )
            .await;
        assert_eq!(reply.status, status, "{id}: {}", reply.text);
    }

    // The status lists every exporter; only the running alert exporter has counters.
    let reply = s.get("/api/v1/monitoring").await;
    let list = reply.json()["data"]["exporters"].clone();
    let by_id = |id: &str| {
        list.as_array()
            .unwrap()
            .iter()
            .find(|e| e["id"] == id)
            .unwrap()
            .clone()
    };
    assert_eq!(by_id("hook")["running"], true);
    assert_eq!(by_id("hook")["type"], "webhook");
    assert!(by_id("hook")["delivery"]["queued"].is_u64());
    assert_eq!(by_id("chat")["enabled"], false);
    assert_eq!(by_id("chat")["running"], false);
    assert_eq!(by_id("zbx")["running"], true);
    assert!(by_id("zbx").get("delivery").is_none());
    // No secrets or addresses in the status.
    assert!(!reply.text.contains("127.0.0.1"), "{}", reply.text);
}
