//! Editing one stream while everything runs (owner requirement: "only that channel restarts").
//!
//! Three streams play looping fixture files to UDP outputs on loopback through the full
//! server (store, API, engine loop). `a` and `b` read the same file, so they share one source
//! in the `SourceRegistry`; `c` reads another file. The test edits `a` through the per-entity
//! API (a change of its only input, which restarts it, then an output-only change, which only
//! reconciles its outputs), saves it again unchanged and saves the whole config unchanged. It
//! checks that:
//!
//! - `b` and `c` never restart, keep delivering without CC errors and without a gap above
//!   100 ms (or the gap they show anyway on this machine when nothing is edited);
//! - the shared source never restarts and the analyzer of `b` is not reset;
//! - a viewer on the unchanged HTTP-TS output of `a` stays connected across its restart;
//! - the API returns the plan of each save (`local` for the edits, `none` for no-op saves);
//! - the no-op saves restart nothing and keep the revision.
//!
//! It also measures the gap on `a`'s own UDP output across its restart and prints it (the
//! number backs the gap estimate in the plan descriptions).

#![allow(clippy::unwrap_used, clippy::expect_used)]

mod common;

use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use axum::http::{Method, StatusCode};
use common::{Server, fixture};
use gammity_core::{SourceKey, StreamId};
use serde_json::{Value, json};
use tokio::io::AsyncReadExt;
use tokio::net::UdpSocket;

const TS: usize = 188;
/// Largest gap the untouched streams may show (unless the quiet baseline is larger).
const MAX_GAP: Duration = Duration::from_millis(100);

/// What one UDP receiver saw.
#[derive(Debug, Default)]
struct Seen {
    packets: u64,
    last_cc: HashMap<u16, u8>,
    cc_errors: u64,
    last_at: Option<Instant>,
    /// Largest gap between two datagrams since the last [`Seen::reset_gap`].
    max_gap: Duration,
}

impl Seen {
    fn datagram(&mut self, data: &[u8], now: Instant) {
        if let Some(last) = self.last_at {
            self.max_gap = self.max_gap.max(now - last);
        }
        self.last_at = Some(now);
        for p in data.chunks(TS) {
            self.packet(p);
        }
    }

    fn packet(&mut self, p: &[u8]) {
        if p.len() != TS || p[0] != 0x47 {
            return;
        }
        self.packets += 1;
        let pid = (u16::from(p[1] & 0x1F) << 8) | u16::from(p[2]);
        if pid == 0x1FFF || (p[3] >> 4) & 0x1 == 0 {
            return;
        }
        let cc = p[3] & 0x0F;
        if let Some(last) = self.last_cc.insert(pid, cc)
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
                let now = Instant::now();
                s.lock().unwrap().datagram(&buf[..n], now);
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

    fn max_gap(&self) -> Duration {
        self.seen.lock().unwrap().max_gap
    }

    /// Starts a new gap window (the gap up to the first datagram after this call counts).
    fn reset_gap(&self) {
        let mut s = self.seen.lock().unwrap();
        s.max_gap = Duration::ZERO;
        s.last_at = Some(Instant::now());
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

fn udp(id: &str, port: u16) -> Value {
    json!({ "type": "udp", "id": id, "address": "127.0.0.1", "port": port })
}

fn file_input(name: &str) -> Value {
    json!([{ "type": "file", "id": "f", "path": fixture(name) }])
}

/// Stream `a`; `pat_ms` 200 also renames its input (`f2`), which restarts it.
fn stream_a(port: u16, pat_ms: u32, extra_output: Option<u16>) -> Value {
    let mut outputs = vec![udp("u", port), json!({ "type": "http_ts", "id": "h" })];
    if let Some(p) = extra_output {
        outputs.push(udp("u2", p));
    }
    let mut inputs = file_input("mpeg2_mp2_spts.ts");
    if pat_ms == 200 {
        inputs[0]["id"] = json!("f2");
    }
    json!({
        "id": "a",
        "inputs": inputs,
        "processing": { "psi": { "pat_interval_ms": pat_ms } },
        "outputs": outputs,
    })
}

fn starts(server: &Server, id: &str) -> u64 {
    server
        .view
        .stream(&StreamId::new(id))
        .map_or(0, |s| s.stats.starts.get())
}

fn analyzed(server: &Server, id: &str) -> u64 {
    server
        .runtime
        .get(&StreamId::new(id))
        .map_or(0, |rt| rt.output_analyzer.snapshot().packets)
}

/// Bytes received by an HTTP-TS viewer, and whether its connection ended.
#[derive(Default)]
struct Viewer {
    bytes: u64,
    closed: bool,
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn editing_one_stream_leaves_the_others_alone() {
    let (ra, ra2, rb, rc) = (
        Receiver::start().await,
        Receiver::start().await,
        Receiver::start().await,
        Receiver::start().await,
    );
    let config = json!({
        "version": 1,
        "streams": [
            stream_a(ra.port, 100, None),
            { "id": "b", "inputs": file_input("mpeg2_mp2_spts.ts"), "outputs": [udp("u", rb.port)] },
            { "id": "c", "inputs": file_input("hevc_ac3_spts.ts"), "outputs": [udp("u", rc.port)] },
        ]
    });
    let server = Server::start("edit-isolation", &config.to_string()).await;
    for r in [&ra, &rb, &rc] {
        assert!(r.wait_for(300).await, "all streams deliver");
    }
    let shared = SourceKey::public(format!("file://{}", fixture("mpeg2_mp2_spts.ts")));
    let source = server
        .sources
        .source_stats(&shared)
        .expect("the shared source is registered");
    assert!(source.subscribers.get() >= 2, "a and b share one source");
    assert_eq!(source.starts.get(), 1);

    // A viewer on the HTTP-TS output of `a`, read in the background.
    let (head, mut tcp) = server.open_stream("/play/a", 188).await;
    assert!(head.starts_with("HTTP/1.1 200"), "{head}");
    let viewer = Arc::new(Mutex::new(Viewer::default()));
    {
        let viewer = Arc::clone(&viewer);
        tokio::spawn(async move {
            let mut buf = [0u8; 16384];
            loop {
                match tcp.read(&mut buf).await {
                    Ok(0) | Err(_) => {
                        viewer.lock().unwrap().closed = true;
                        break;
                    }
                    Ok(n) => viewer.lock().unwrap().bytes += n as u64,
                }
            }
        });
    }

    // Quiet baseline: the largest gap the untouched streams show with nothing edited.
    rb.reset_gap();
    rc.reset_gap();
    tokio::time::sleep(Duration::from_secs(3)).await;
    let baseline = rb.max_gap().max(rc.max_gap());
    let allowed = MAX_GAP.max(baseline + baseline / 2);
    eprintln!("quiet baseline gap {baseline:?}, allowed during edits {allowed:?}");
    rb.reset_gap();
    rc.reset_gap();
    let (b_cc, c_cc) = (rb.cc_errors(), rc.cc_errors());
    let b_analyzed = analyzed(&server, "b");

    // 1. Its only input (and its processing) changes: only `a` restarts.
    ra.reset_gap();
    let r = server
        .call_json(
            Method::PUT,
            "/api/v1/streams/a",
            Some(&server.revision()),
            &stream_a(ra.port, 200, None),
        )
        .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text);
    let plan = &r.json()["plan"];
    eprintln!("plan of the restart: {plan:#}");
    assert_eq!(plan["severity"], "local", "{plan}");
    assert_eq!(plan["items"].as_array().map(Vec::len), Some(1), "{plan}");
    assert_eq!(plan["items"][0]["id"], "a", "{plan}");
    assert_eq!(plan["items"][0]["action"], "restart", "{plan}");
    assert_eq!(plan["items"][0]["affected_streams"], json!([]), "{plan}");
    server
        .wait_until("a restarted", async |s| starts(s, "a") >= 2)
        .await;
    let before = viewer.lock().unwrap().bytes;
    assert!(ra.wait_for(ra.packets() + 300).await, "a delivers again");
    eprintln!(
        "gap on a's own UDP output across its restart: {:?}",
        ra.max_gap()
    );
    server
        .wait_until(
            "the viewer of a receives data after the restart",
            async |_| viewer.lock().unwrap().bytes > before + 188 * 50,
        )
        .await;
    assert!(
        !viewer.lock().unwrap().closed,
        "the viewer of a's unchanged HTTP-TS output stays connected"
    );

    // 2. An output-only change of `a`: its outputs are reconciled, nothing restarts.
    let r = server
        .call_json(
            Method::PUT,
            "/api/v1/streams/a",
            Some(&server.revision()),
            &stream_a(ra.port, 200, Some(ra2.port)),
        )
        .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text);
    let plan = &r.json()["plan"];
    eprintln!("plan of the output change: {plan:#}");
    assert_eq!(plan["severity"], "local", "{plan}");
    assert_eq!(plan["items"].as_array().map(Vec::len), Some(1), "{plan}");
    assert_eq!(plan["items"][0]["action"], "reconcile_outputs", "{plan}");
    assert_eq!(plan["items"][0]["interrupts"], false, "{plan}");
    assert!(ra2.wait_for(300).await, "the new output of a delivers");
    assert_eq!(
        starts(&server, "a"),
        2,
        "an output change does not restart a"
    );

    // 3. Saving `a` unchanged and the whole config unchanged: nothing happens.
    let rev = server.revision();
    let r = server
        .call_json(
            Method::PUT,
            "/api/v1/streams/a",
            Some(&rev),
            &stream_a(ra.port, 200, Some(ra2.port)),
        )
        .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text);
    assert_eq!(r.json()["plan"]["severity"], "none", "{}", r.text);
    assert_eq!(server.revision(), rev, "a no-op save keeps the revision");
    let current = server.get("/api/v1/config").await.json()["data"]["config"].clone();
    let r = server
        .call_json(Method::PUT, "/api/v1/config", Some(&rev), &current)
        .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text);
    assert_eq!(r.json()["plan"]["severity"], "none", "{}", r.text);
    assert_eq!(server.revision(), rev);

    // Let everything run a while after the last edit, then check the untouched streams.
    let (b0, c0) = (rb.packets(), rc.packets());
    assert!(rb.wait_for(b0 + 300).await && rc.wait_for(c0 + 300).await);
    assert_eq!(starts(&server, "a"), 2, "the no-op saves did not restart a");
    assert_eq!(starts(&server, "b"), 1, "b never restarted");
    assert_eq!(starts(&server, "c"), 1, "c never restarted");
    assert_eq!(source.starts.get(), 1, "the shared source never restarted");
    assert_eq!(source.failures.get(), 0);
    assert_eq!(
        server.sources.source_stats(&shared).map(|s| s.starts.get()),
        Some(1),
        "the shared source is still the same entry"
    );
    assert!(
        analyzed(&server, "b") > b_analyzed,
        "the analyzer of b kept counting (not reset)"
    );
    assert_eq!(rb.cc_errors(), b_cc, "b without CC errors");
    assert_eq!(rc.cc_errors(), c_cc, "c without CC errors");
    let (gap_b, gap_c) = (rb.max_gap(), rc.max_gap());
    eprintln!("largest gap during the edits: b {gap_b:?}, c {gap_c:?}");
    assert!(gap_b <= allowed, "b had a gap of {gap_b:?}");
    assert!(gap_c <= allowed, "c had a gap of {gap_c:?}");
    assert!(
        !viewer.lock().unwrap().closed,
        "the viewer of a is still connected"
    );
}
