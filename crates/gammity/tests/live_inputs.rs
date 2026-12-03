//! Changing a stream's fallback, a backup input or its processing while it runs (owner
//! question: "When I set a fallback, why does the stream restart?").
//!
//! One stream plays a looping fixture file to a UDP output on loopback through the full server
//! (store, API, engine loop). The test sets a fallback, changes it, adds and removes a backup
//! input and changes the processing through the per-entity API, and checks for each save that
//! the plan says nothing restarts, that the stream task never restarts (same task, same
//! source subscription) and that the output shows no continuity errors. Changing the input on
//! air itself still restarts the stream, and the plan says so.

#![allow(clippy::unwrap_used, clippy::expect_used)]

mod common;

use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use axum::http::{Method, StatusCode};
use common::{Server, fixture};
use gammity_core::StreamId;
use serde_json::{Value, json};
use tokio::net::UdpSocket;

const TS: usize = 188;

/// What the UDP receiver saw.
#[derive(Debug, Default)]
struct Seen {
    packets: u64,
    last_cc: std::collections::HashMap<u16, u8>,
    cc_errors: u64,
}

impl Seen {
    fn packet(&mut self, p: &[u8]) {
        if p.len() != TS || p[0] != 0x47 {
            return;
        }
        self.packets += 1;
        let pid = (u16::from(p[1] & 0x1F) << 8) | u16::from(p[2]);
        // Null packets and packets without payload do not count the continuity counter.
        if pid == 0x1FFF || (p[3] >> 4) & 0x1 == 0 {
            return;
        }
        // A discontinuity indicator allows a jump.
        let flagged = (p[3] >> 5) & 0x1 == 1 && p[4] > 0 && p[5] & 0x80 != 0;
        let cc = p[3] & 0x0F;
        if let Some(last) = self.last_cc.insert(pid, cc)
            && !flagged
            && cc != (last + 1) & 0x0F
            && cc != last
        {
            self.cc_errors += 1;
        }
    }
}

struct Receiver {
    port: u16,
    seen: Arc<Mutex<Seen>>,
}

impl Receiver {
    async fn start() -> Self {
        let socket = UdpSocket::bind("127.0.0.1:0").await.expect("bind");
        let port = socket.local_addr().expect("addr").port();
        let seen = Arc::new(Mutex::new(Seen::default()));
        let s = Arc::clone(&seen);
        tokio::spawn(async move {
            let mut buf = vec![0u8; 65536];
            while let Ok(n) = socket.recv(&mut buf).await {
                let mut seen = s.lock().unwrap();
                for p in buf[..n].chunks(TS) {
                    seen.packet(p);
                }
            }
        });
        Self { port, seen }
    }

    fn packets(&self) -> u64 {
        self.seen.lock().unwrap().packets
    }

    fn cc_errors(&self) -> u64 {
        self.seen.lock().unwrap().cc_errors
    }

    async fn wait_for(&self, packets: u64) -> bool {
        let deadline = Instant::now() + Duration::from_secs(30);
        while Instant::now() < deadline {
            if self.packets() >= packets {
                return true;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        false
    }
}

fn starts(server: &Server) -> u64 {
    server
        .view
        .stream(&StreamId::new("npo1"))
        .map_or(0, |s| s.stats.starts.get())
}

fn inputs(server: &Server) -> Vec<String> {
    server
        .runtime
        .get(&StreamId::new("npo1"))
        .map(|rt| {
            rt.backup
                .status()
                .inputs
                .iter()
                .map(|i| i.id.clone())
                .collect()
        })
        .unwrap_or_default()
}

fn on_air(server: &Server) -> Option<String> {
    server
        .runtime
        .get(&StreamId::new("npo1"))
        .and_then(|rt| rt.backup.status().on_air.clone())
}

/// Stream `npo1` with input `f` (path `main`), extra inputs, a fallback and a PAT interval.
fn npo1(port: u16, main: &str, more: &[Value], fallback: Option<&str>, pat_ms: u32) -> Value {
    let mut inputs = vec![json!({ "type": "file", "id": "f", "path": fixture(main) })];
    inputs.extend(more.iter().cloned());
    let mut s = json!({
        "id": "npo1",
        "inputs": inputs,
        "processing": { "psi": { "pat_interval_ms": pat_ms } },
        "outputs": [{ "type": "udp", "id": "u", "address": "127.0.0.1", "port": port }],
    });
    if let Some(path) = fallback {
        s["backup"] = json!({ "fallback": { "file": { "path": fixture(path) } } });
    }
    s
}

/// Saves `body` as stream `npo1` and returns the plan item of the stream.
async fn save(server: &Server, body: &Value) -> Value {
    let r = server
        .call_json(
            Method::PUT,
            "/api/v1/streams/npo1",
            Some(&server.revision()),
            body,
        )
        .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text);
    let plan = r.json()["plan"].clone();
    let items = plan["items"].as_array().cloned().unwrap_or_default();
    assert_eq!(items.len(), 1, "{plan:#}");
    items[0].clone()
}

/// The stream keeps delivering, still from its first run and without continuity errors.
async fn still_running(server: &Server, rx: &Receiver, what: &str) {
    assert!(
        rx.wait_for(rx.packets() + 500).await,
        "{what}: npo1 delivers"
    );
    assert_eq!(starts(server), 1, "{what}: the stream did not restart");
    assert_eq!(rx.cc_errors(), 0, "{what}: no continuity errors");
    assert_eq!(
        on_air(server).as_deref(),
        Some("f"),
        "{what}: f stays on air"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn setting_a_fallback_does_not_restart_the_stream() {
    let rx = Receiver::start().await;
    let main = "mpeg2_mp2_spts.ts";
    let config = json!({ "version": 1, "streams": [npo1(rx.port, main, &[], None, 100)] });
    let server = Server::start("live-inputs", &config.to_string()).await;
    assert!(rx.wait_for(300).await, "npo1 delivers");
    server
        .wait_until("f is on air", async |s| on_air(s).as_deref() == Some("f"))
        .await;
    assert_eq!(starts(&server), 1);

    // 1. A fallback is set.
    let item = save(
        &server,
        &npo1(rx.port, main, &[], Some("hevc_ac3_spts.ts"), 100),
    )
    .await;
    assert_eq!(item["action"], "reconcile_inputs", "{item:#}");
    assert_eq!(item["interrupts"], false, "{item:#}");
    server
        .wait_until("the fallback is an input", async |s| {
            inputs(s) == ["f", "fallback"]
        })
        .await;
    still_running(&server, &rx, "fallback set").await;

    // 2. The fallback changes.
    let item = save(
        &server,
        &npo1(rx.port, main, &[], Some("h264_aac_spts.ts"), 100),
    )
    .await;
    assert_eq!(item["action"], "reconcile_inputs", "{item:#}");
    assert_eq!(item["interrupts"], false, "{item:#}");
    still_running(&server, &rx, "fallback changed").await;

    // 3. A backup input is added in front of the fallback, then removed with the fallback.
    // Not looping: a looping file input last would be a fallback of its own.
    let backup =
        json!({ "type": "file", "id": "b", "path": fixture("hevc_ac3_spts.ts"), "loop": false });
    let item = save(
        &server,
        &npo1(rx.port, main, &[backup], Some("h264_aac_spts.ts"), 100),
    )
    .await;
    assert_eq!(item["action"], "reconcile_inputs", "{item:#}");
    server
        .wait_until("the backup is an input", async |s| {
            inputs(s) == ["f", "b", "fallback"]
        })
        .await;
    still_running(&server, &rx, "backup added").await;
    let item = save(&server, &npo1(rx.port, main, &[], None, 100)).await;
    assert_eq!(item["action"], "reconcile_inputs", "{item:#}");
    server
        .wait_until("back to one input", async |s| inputs(s) == ["f"])
        .await;
    still_running(&server, &rx, "backup and fallback removed").await;

    // 4. A processing change swaps the pipeline of the running stream.
    let item = save(&server, &npo1(rx.port, main, &[], None, 200)).await;
    assert_eq!(item["action"], "reconcile_processing", "{item:#}");
    assert_eq!(item["interrupts"], false, "{item:#}");
    still_running(&server, &rx, "processing changed").await;

    // 5. The input on air itself changes: that restarts the stream, and the plan says so.
    let item = save(&server, &npo1(rx.port, "h264_aac_spts.ts", &[], None, 200)).await;
    assert_eq!(item["action"], "restart", "{item:#}");
    assert_eq!(item["interrupts"], true, "{item:#}");
    server
        .wait_until("npo1 restarted", async |s| starts(s) >= 2)
        .await;
    assert!(rx.wait_for(rx.packets() + 300).await, "npo1 delivers again");
}
