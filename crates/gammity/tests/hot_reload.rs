//! Hot reload end to end: config file -> ConfigStore -> Engine -> running streams.
//!
//! Three streams play the fixture files (looping, paced on PCR) to UDP outputs on loopback;
//! the test edits the config file and checks that only what changed is touched.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use gammity::engine::Engine;
use gammity_config::{ConfigStore, ReloadOutcome, StreamChange};
use gammity_core::{StreamId, TaskTracker};
use gammity_output::ClientRequest;
use tokio::net::UdpSocket;

const TS: usize = 188;

/// What one UDP receiver saw.
#[derive(Debug, Default)]
struct Seen {
    packets: u64,
    last_cc: HashMap<u16, u8>,
    cc_errors: Vec<(Instant, u16)>,
}

impl Seen {
    fn packet(&mut self, p: &[u8], now: Instant) {
        if p.len() != TS || p[0] != 0x47 {
            return;
        }
        self.packets += 1;
        let pid = (u16::from(p[1] & 0x1F) << 8) | u16::from(p[2]);
        if pid == 0x1FFF {
            return;
        }
        let afc = (p[3] >> 4) & 0x3;
        if afc & 0x1 == 0 {
            return; // no payload: the counter does not advance
        }
        let cc = p[3] & 0x0F;
        if let Some(last) = self.last_cc.insert(pid, cc)
            && cc != (last + 1) & 0x0F
            && cc != last
        {
            self.cc_errors.push((now, pid));
        }
    }

    /// Every CC error: a looping file wraps seamlessly (the source rewrites the counters), so
    /// no error is excused.
    fn cc_errors(&self) -> Vec<(Instant, u16)> {
        self.cc_errors.clone()
    }
}

#[test]
fn the_cc_checker_flags_every_jump() {
    let packet = |pid: u16, cc: u8, disc: bool| {
        let mut p = [0xFFu8; TS];
        p[0] = 0x47;
        p[1] = (pid >> 8) as u8;
        p[2] = pid as u8;
        p[3] = if disc { 0x30 } else { 0x10 } | cc;
        if disc {
            p[4] = 1;
            p[5] = 0x80;
        }
        p
    };
    let t = Instant::now();
    let mut seen = Seen::default();
    for (cc, disc) in [(0, false), (1, false), (1, false), (5, false), (6, false)] {
        seen.packet(&packet(0x100, cc, disc), t);
    }
    assert_eq!(
        seen.cc_errors().len(),
        1,
        "a jump is an error, a duplicate not"
    );
    let mut flagged = Seen::default();
    for (cc, disc) in [(0, false), (1, false), (9, true)] {
        flagged.packet(&packet(0x100, cc, disc), t);
    }
    assert_eq!(
        flagged.cc_errors().len(),
        1,
        "a flagged jump is not excused"
    );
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
                let mut seen = s.lock().unwrap();
                for p in buf[..n].chunks(TS) {
                    seen.packet(p, now);
                }
            }
        });
        Self { port, seen }
    }

    fn packets(&self) -> u64 {
        self.seen.lock().unwrap().packets
    }

    fn unexplained(&self) -> Vec<(Instant, u16)> {
        self.seen.lock().unwrap().cc_errors()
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

/// Polls `f` until it holds; the deadline only matters when the test is about to fail, so it
/// is generous (a heavily loaded machine must not turn a slow scheduler into a failure).
async fn wait_until(within: Duration, mut f: impl FnMut() -> bool) -> bool {
    let deadline = Instant::now() + within;
    while Instant::now() < deadline {
        if f() {
            return true;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    f()
}

fn fixture(name: &str) -> String {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../tests/fixtures")
        .join(name)
        .display()
        .to_string()
}

struct Ports {
    a: u16,
    b: u16,
    b2: u16,
    c: u16,
}

#[derive(Clone, Copy)]
struct Variant {
    a_pat_ms: u32,
    b_second_output: bool,
    c_http: bool,
    with_c: bool,
}

fn config(p: &Ports, v: Variant) -> String {
    let udp = |id: &str, port: u16| {
        format!(r#"{{ "type": "udp", "id": "{id}", "address": "127.0.0.1", "port": {port} }}"#)
    };
    let file = |name: &str| {
        format!(
            r#"[{{ "type": "file", "id": "f", "path": "{}" }}]"#,
            fixture(name)
        )
    };
    let mut b_outputs = vec![udp("u", p.b)];
    if v.b_second_output {
        b_outputs.push(udp("u2", p.b2));
    }
    let mut c_outputs = vec![udp("u", p.c)];
    if v.c_http {
        c_outputs.push(r#"{ "type": "http_ts", "id": "h" }"#.to_owned());
    }
    let mut streams = vec![
        format!(
            r#"{{ "id": "a", "inputs": {}, "processing": {{ "psi": {{ "pat_interval_ms": {} }} }}, "outputs": [{}] }}"#,
            file("h264_aac_spts.ts"),
            v.a_pat_ms,
            udp("u", p.a)
        ),
        format!(
            r#"{{ "id": "b", "inputs": {}, "outputs": [{}] }}"#,
            file("mpeg2_mp2_spts.ts"),
            b_outputs.join(", ")
        ),
    ];
    if v.with_c {
        streams.push(format!(
            r#"{{ "id": "c", "inputs": {}, "outputs": [{}] }}"#,
            file("hevc_ac3_spts.ts"),
            c_outputs.join(", ")
        ));
    }
    format!(
        "{{\n  \"version\": 1,\n  \"streams\": [\n    {}\n  ]\n}}\n",
        streams.join(",\n    ")
    )
}

fn starts(engine: &Engine, id: &str) -> u64 {
    engine
        .view()
        .stream(&StreamId::new(id))
        .map_or(0, |s| s.stats.starts.get())
}

async fn reload_and_apply(
    store: &ConfigStore,
    engine: &mut Engine,
    text: &str,
) -> gammity_config::ConfigDiff {
    std::fs::write(store.path(), text).expect("write config");
    let store2 = store.clone();
    let outcome = tokio::task::spawn_blocking(move || store2.reload())
        .await
        .expect("reload");
    assert!(
        matches!(outcome, ReloadOutcome::Changed { .. }),
        "{outcome:?}"
    );
    engine.apply(store.config()).await
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn hot_reload_touches_only_what_changed() {
    let dir = std::env::temp_dir().join(format!("gammity-hot-reload-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("dir");
    let path = dir.join("gammity.json");

    let (ra, rb, rb2, rc) = (
        Receiver::start().await,
        Receiver::start().await,
        Receiver::start().await,
        Receiver::start().await,
    );
    let ports = Ports {
        a: ra.port,
        b: rb.port,
        b2: rb2.port,
        c: rc.port,
    };
    let base = Variant {
        a_pat_ms: 100,
        b_second_output: false,
        c_http: false,
        with_c: true,
    };
    std::fs::write(&path, config(&ports, base)).expect("write");
    let store = ConfigStore::open(&path).expect("open");
    let tracker = TaskTracker::new();
    let mut engine = Engine::new(store.boot_settings(), tracker.clone());
    let diff = engine.apply(store.config()).await;
    assert_eq!(diff.changed_streams().count(), 3);
    for r in [&ra, &rb, &rc] {
        assert!(r.wait_for(200).await, "all streams deliver");
    }
    // Input analyzers are attached and see the raw TS.
    let rt = engine
        .runtime()
        .get(&StreamId::new("a"))
        .expect("runtime a");
    assert!(rt.inputs[0].analyzer.is_some());
    assert_eq!(
        engine
            .runtime()
            .active_input(&StreamId::new("a"))
            .map(|i| i.id),
        Some("f".to_owned())
    );

    // 1. Change the processing of one stream: its pipeline is swapped while it runs, nothing
    // restarts and its output stays continuous.
    let v1 = Variant {
        a_pat_ms: 200,
        ..base
    };
    let a_before = ra.packets();
    let diff = reload_and_apply(&store, &mut engine, &config(&ports, v1)).await;
    assert_eq!(diff.stream("a"), Some(StreamChange::ReconcileProcessing));
    assert_eq!(diff.stream("b"), Some(StreamChange::Unchanged));
    assert_eq!(diff.stream("c"), Some(StreamChange::Unchanged));
    let (b0, c0) = (rb.packets(), rc.packets());
    assert!(rb.wait_for(b0 + 100).await && rc.wait_for(c0 + 100).await);
    assert!(ra.wait_for(a_before + 300).await, "a keeps delivering");
    assert_eq!(
        (
            starts(&engine, "a"),
            starts(&engine, "b"),
            starts(&engine, "c")
        ),
        (1, 1, 1)
    );
    assert_eq!(ra.unexplained(), Vec::new(), "a without CC errors");
    assert_eq!(rb.unexplained(), Vec::new(), "b without CC errors");
    assert_eq!(rc.unexplained(), Vec::new(), "c without CC errors");

    // 2. Add outputs: the streams keep running.
    let v2 = Variant {
        b_second_output: true,
        c_http: true,
        ..v1
    };
    let diff = reload_and_apply(&store, &mut engine, &config(&ports, v2)).await;
    assert_eq!(diff.stream("b"), Some(StreamChange::ReconcileOutputs));
    assert_eq!(diff.stream("c"), Some(StreamChange::ReconcileOutputs));
    assert!(rb2.wait_for(200).await, "the new output delivers");
    assert_eq!((starts(&engine, "b"), starts(&engine, "c")), (1, 1));

    // A play client on the new HTTP-TS output of c.
    let endpoint = {
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            if let Some(e) = engine.play().lookup("/play/c") {
                break e;
            }
            assert!(Instant::now() < deadline, "http_ts output registered");
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    };
    let info = engine.view().stream(&StreamId::new("c")).expect("c");
    let mut client = endpoint
        .open_client(
            engine.sessions(),
            &info.bus,
            &info.psi,
            ClientRequest::default(),
        )
        .expect("client");
    let first = std::future::poll_fn(|cx| client.poll_next_chunk(cx)).await;
    assert!(first.is_some(), "the client receives data");
    assert_eq!(engine.runtime().sessions(&StreamId::new("c")).len(), 1);

    // 3. A syntax error changes nothing and reports line and position.
    let mut broken = config(&ports, v2);
    broken = broken.replacen("\"version\": 1,", "\"version\": 1,,", 1);
    std::fs::write(store.path(), &broken).expect("write");
    let rev = store.revision();
    let store2 = store.clone();
    let outcome = tokio::task::spawn_blocking(move || store2.reload())
        .await
        .expect("reload");
    let ReloadOutcome::Invalid(problems) = outcome else {
        panic!("expected invalid, got {outcome:?}");
    };
    assert_eq!(problems[0].line, Some(2), "{problems:?}");
    assert!(problems[0].message.contains("line 2"));
    assert_eq!(store.revision(), rev);
    assert!(!store.status().is_valid());
    // The engine is not touched (the reconciler only applies on Changed): diff is empty.
    let diff = engine.apply(store.config()).await;
    assert!(diff.is_empty());
    let b1 = rb.packets();
    assert!(rb.wait_for(b1 + 1).await, "streams keep running");

    // 4. Removing a stream stops its sessions and its outputs.
    let v3 = Variant {
        with_c: false,
        ..v2
    };
    let diff = reload_and_apply(&store, &mut engine, &config(&ports, v3)).await;
    assert!(store.status().is_valid());
    assert_eq!(diff.stream("c"), Some(StreamChange::Remove));
    assert!(engine.view().stream(&StreamId::new("c")).is_none());
    assert!(engine.runtime().get(&StreamId::new("c")).is_none());
    // The pump task of a session leaves the registry asynchronously after its cancel.
    assert!(
        wait_until(Duration::from_secs(20), || engine.sessions().is_empty()).await,
        "sessions of c are gone"
    );
    let end = tokio::time::timeout(Duration::from_secs(2), async {
        while std::future::poll_fn(|cx| client.poll_next_chunk(cx))
            .await
            .is_some()
        {}
    })
    .await;
    assert!(end.is_ok(), "the client stream ended");
    // Datagrams already queued in the socket may still be counted when the receiver task is
    // starved: wait until the counter stands still for a full window, then it must stay put.
    let settle_deadline = Instant::now() + Duration::from_secs(30);
    loop {
        let before = rc.packets();
        tokio::time::sleep(Duration::from_millis(300)).await;
        if rc.packets() == before {
            break;
        }
        assert!(Instant::now() < settle_deadline, "c keeps delivering");
    }
    let c1 = rc.packets();
    tokio::time::sleep(Duration::from_millis(500)).await;
    assert_eq!(rc.packets(), c1, "c no longer delivers");

    assert_eq!(starts(&engine, "b"), 1, "b never restarted");
    assert_eq!(rb.unexplained(), Vec::new(), "b without CC errors");
    assert_eq!(rb2.unexplained(), Vec::new(), "b/u2 without CC errors");

    engine.shutdown().await;
    tracker.close();
    tokio::time::timeout(Duration::from_secs(5), tracker.wait())
        .await
        .expect("all tasks stopped");
    let _ = std::fs::remove_dir_all(&dir);
}

/// A config with a hook endpoint: stream `a` plays a file, stream `h` has an input bound to
/// the hook (an address nothing serves).
fn hook_config(port: u16, hook_url: &str, timeout_ms: u32) -> String {
    serde_json::json!({
        "version": 1,
        "hooks": { "endpoints": [
            { "type": "input_resolve", "id": "provider", "url": hook_url,
              "timeout_ms": timeout_ms, "headers": { "X-Api-Key": "k-1" } }
        ] },
        "streams": [
            { "id": "a",
              "inputs": [ { "type": "file", "id": "f", "path": fixture("h264_aac_spts.ts") } ],
              "outputs": [ { "type": "udp", "id": "u", "address": "127.0.0.1", "port": port } ] },
            { "id": "h",
              "inputs": [ { "type": "http", "id": "in", "url": "http://127.0.0.1:9/x.ts",
                            "resolve": { "hook": "provider" } } ],
              "outputs": [ { "type": "http_ts", "id": "play" } ] }
        ]
    })
    .to_string()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn changing_a_hook_endpoint_restarts_no_stream() {
    let dir = std::env::temp_dir().join(format!("gammity-hot-reload-hook-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("dir");
    let path = dir.join("gammity.json");
    let ra = Receiver::start().await;
    std::fs::write(
        &path,
        hook_config(ra.port, "http://127.0.0.1:9/resolve", 3000),
    )
    .expect("write");
    let store = ConfigStore::open(&path).expect("open");
    let tracker = TaskTracker::new();
    let mut engine = Engine::new(store.boot_settings(), tracker.clone());
    engine.apply(store.config()).await;
    assert!(ra.wait_for(200).await, "a delivers");
    assert_eq!((starts(&engine, "a"), starts(&engine, "h")), (1, 1));

    // Another address, timeout and header for the endpoint: applied live, no stream restarts.
    let a_before = ra.packets();
    let diff = reload_and_apply(
        &store,
        &mut engine,
        &hook_config(ra.port, "http://127.0.0.2:9/resolve", 5000),
    )
    .await;
    assert_eq!(diff.stream("a"), Some(StreamChange::Unchanged));
    assert_eq!(diff.stream("h"), Some(StreamChange::Unchanged));
    assert!(ra.wait_for(a_before + 300).await, "a keeps delivering");
    assert_eq!((starts(&engine, "a"), starts(&engine, "h")), (1, 1));
    assert_eq!(ra.unexplained(), Vec::new(), "a without CC errors");

    engine.shutdown().await;
    tracker.close();
    tokio::time::timeout(Duration::from_secs(5), tracker.wait())
        .await
        .expect("all tasks stopped");
    let _ = std::fs::remove_dir_all(&dir);
}
