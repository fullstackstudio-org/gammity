//! `input.select` end to end (hooks round 3, task R3-3): a stream with `backup.select` follows
//! the advice of a local hook, and the failover keeps its own rules: a dead preferred input
//! fails over at once, a silent hook lets the advice lapse, an operator's manual selection
//! wins. Two UDP inputs on loopback fed by test threads; the hook is a local HTTP server.

#![allow(clippy::unwrap_used, clippy::expect_used)]

mod common;

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use axum::Json;
use axum::extract::State;
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use common::{Server, fixture};
use gammity_api::hooks::select::SelectOutcome;
use gammity_core::StreamId;
use serde_json::{Value, json};

/// One `refresh_s` / `ttl_s` second of these tests.
const UNIT: Duration = Duration::from_millis(100);

// ------------------------------------------------------------------ the hook

#[derive(Clone)]
enum Mode {
    /// Answer with this JSON.
    Answer(Value),
    /// Fail with `500`.
    Fail,
}

#[derive(Clone)]
struct Hook {
    mode: Arc<Mutex<Mode>>,
    seen: Arc<Mutex<Vec<(HeaderMap, Value)>>>,
}

impl Hook {
    fn set(&self, mode: Mode) {
        *self.mode.lock().unwrap() = mode;
    }

    fn requests(&self) -> Vec<Value> {
        self.seen
            .lock()
            .unwrap()
            .iter()
            .map(|(_, body)| body.clone())
            .collect()
    }

    /// Starts the hook on a free loopback port; returns it and its port.
    async fn start(first: Mode) -> (Self, u16) {
        let hook = Self {
            mode: Arc::new(Mutex::new(first)),
            seen: Arc::new(Mutex::new(Vec::new())),
        };
        let app = axum::Router::new()
            .route("/select", axum::routing::post(answer))
            .with_state(hook.clone());
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        (hook, port)
    }
}

async fn answer(State(h): State<Hook>, headers: HeaderMap, body: String) -> Response {
    let parsed: Value = serde_json::from_str(&body).unwrap_or(Value::Null);
    h.seen.lock().unwrap().push((headers, parsed));
    let mode = h.mode.lock().unwrap().clone();
    match mode {
        Mode::Answer(v) => Json(v).into_response(),
        Mode::Fail => StatusCode::INTERNAL_SERVER_ERROR.into_response(),
    }
}

// ------------------------------------------------------------------ the inputs

/// Feeds a UDP port with the fixture at roughly its rate until stopped.
struct Feed {
    stop: Arc<AtomicBool>,
    thread: Option<std::thread::JoinHandle<()>>,
}

impl Feed {
    fn start(port: u16) -> Self {
        let data = std::fs::read(fixture("h264_aac_spts.ts")).unwrap();
        let stop = Arc::new(AtomicBool::new(false));
        let flag = Arc::clone(&stop);
        let thread = std::thread::spawn(move || {
            let sock = std::net::UdpSocket::bind("127.0.0.1:0").unwrap();
            let mut i = 0usize;
            while !flag.load(Ordering::Relaxed) {
                let end = (i + 1316).min(data.len());
                let _ = sock.send_to(&data[i..end], ("127.0.0.1", port));
                i = if end >= data.len() { 0 } else { end };
                std::thread::sleep(Duration::from_micros(1500));
            }
        });
        Self {
            stop,
            thread: Some(thread),
        }
    }

    fn stop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(t) = self.thread.take() {
            t.join().unwrap();
        }
    }
}

impl Drop for Feed {
    fn drop(&mut self) {
        self.stop();
    }
}

fn free_port() -> u16 {
    std::net::UdpSocket::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port()
}

// ------------------------------------------------------------------ the setup

struct Setup {
    server: Server,
    hook: Hook,
    main_feed: Feed,
    backup_feed: Feed,
    ports: Ports,
}

#[derive(Clone, Copy)]
struct Ports {
    hook: u16,
    main: u16,
    backup: u16,
}

fn config(hook_port: u16, main: u16, backup: u16, select: bool) -> String {
    let mut backup_policy = json!({
        "down_after_s": 1,
        "return_after_s": 1,
        "initial_delay_s": 1,
        "warm_standby": true,
    });
    if select {
        backup_policy["select"] =
            json!({ "hook": "noc", "refresh_s": 10, "params": { "site": "a" } });
    }
    json!({
        "version": 1,
        "hooks": { "endpoints": [{
            "type": "input_select", "id": "noc",
            "url": format!("http://127.0.0.1:{hook_port}/select"),
            "timeout_ms": 1000
        }] },
        "streams": [
            {
                "id": "s",
                "inputs": [
                    { "type": "udp", "id": "main", "address": "127.0.0.1", "port": main },
                    { "type": "udp", "id": "backup", "address": "127.0.0.1", "port": backup }
                ],
                "backup": backup_policy,
                "outputs": [{ "type": "http_ts", "id": "http" }]
            },
            {
                // A stream without the binding: no task.
                "id": "plain",
                "inputs": [{ "type": "file", "id": "f", "path": fixture("h264_aac_spts.ts") }]
            }
        ]
    })
    .to_string()
}

/// Both inputs deliver; the hook answers `first`; the stream is on air on `main`.
async fn setup(tag: &str, first: Mode) -> Setup {
    let (hook, hook_port) = Hook::start(first).await;
    let (main_port, backup_port) = (free_port(), free_port());
    let main_feed = Feed::start(main_port);
    let backup_feed = Feed::start(backup_port);
    let server = Server::start(tag, &config(hook_port, main_port, backup_port, true)).await;
    gammity_api::hooks::select::start_scaled(&server.api, server.cancel.child_token(), UNIT);
    Setup {
        server,
        hook,
        main_feed,
        backup_feed,
        ports: Ports {
            hook: hook_port,
            main: main_port,
            backup: backup_port,
        },
    }
}

fn status(s: &Server) -> Arc<gammity_core::BackupStatus> {
    s.runtime
        .get(&StreamId::new("s"))
        .expect("stream s")
        .backup
        .status()
}

fn on_air(s: &Server) -> Option<String> {
    status(s).on_air.clone()
}

async fn wait(what: &str, within: Duration, mut f: impl FnMut() -> bool) {
    let deadline = Instant::now() + within;
    while Instant::now() < deadline {
        if f() {
            return;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    panic!("timed out waiting for: {what}");
}

fn prefer(input: &str, ttl_s: u32) -> Mode {
    Mode::Answer(json!({ "prefer": input, "ttl_s": ttl_s }))
}

// ------------------------------------------------------------------ the tests

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn prefer_moves_the_stream_to_the_backup_and_back() {
    let t = setup("select-prefer", prefer("backup", 30)).await;
    let s = &t.server;
    wait(
        "the stream moves to the preferred input",
        Duration::from_secs(30),
        || on_air(s).as_deref() == Some("backup"),
    )
    .await;

    // What the hook was asked: the first question is the one at start.
    let first = t.hook.requests().remove(0);
    assert_eq!(first["stream"], "s");
    assert_eq!(first["reason"], "start");
    assert_eq!(first["params"]["site"], "a");
    assert_eq!(first["inputs"].as_array().unwrap().len(), 2);
    assert_eq!(first["inputs"][0]["id"], "main");
    assert_eq!(first["inputs"][0]["priority"], 1);
    assert!(
        first["inputs"][0]["conditions"]
            .as_array()
            .unwrap()
            .is_empty()
    );
    assert_eq!(
        t.hook.seen.lock().unwrap()[0].0["x-gammity-hook"],
        "input.select"
    );

    // The controller shows the advice and names it in the switch.
    let st = status(s);
    let pref = st.preference.as_ref().expect("the advice is in force");
    assert_eq!(pref.source, "hook noc");
    assert_eq!(pref.prefer.as_deref(), Some("backup"));
    let switch = st.last_switch.as_ref().expect("a switch");
    assert!(switch.reason.contains("hook noc"), "{}", switch.reason);
    let state = s.api.hooks().select_states().get("s").expect("state");
    assert_eq!(state.outcome, Some(SelectOutcome::Advice));
    assert_eq!(state.prefer.as_deref(), Some("backup"));

    // No opinion any more: the automatic rules bring the stream back to the better input.
    t.hook.set(Mode::Answer(json!({})));
    wait(
        "the stream returns to main",
        Duration::from_secs(30),
        || on_air(s).as_deref() == Some("main"),
    )
    .await;
    assert!(status(s).preference.is_none());
    assert_eq!(
        s.api.hooks().select_states().get("s").unwrap().outcome,
        Some(SelectOutcome::NoOpinion)
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn killing_the_preferred_input_fails_over_without_the_hook() {
    let mut t = setup("select-kill", prefer("backup", 30)).await;
    wait(
        "the stream moves to the preferred input",
        Duration::from_secs(30),
        || on_air(&t.server).as_deref() == Some("backup"),
    )
    .await;

    // The hook keeps saying "prefer backup" while the backup input dies.
    let before = t.hook.requests().len();
    t.backup_feed.stop();
    let killed = Instant::now();
    wait(
        "the stream leaves the dead input",
        Duration::from_secs(15),
        || on_air(&t.server).as_deref() == Some("main"),
    )
    .await;
    assert!(
        killed.elapsed() < Duration::from_secs(10),
        "failover took {:?}",
        killed.elapsed()
    );
    // Events (a health change, a switch) made the task ask again, with the new facts.
    wait(
        "a question about the new situation",
        Duration::from_secs(10),
        || {
            t.hook
                .requests()
                .iter()
                .skip(before)
                .any(|r| r["reason"] != "interval" && r["inputs"][1]["state"] == "unhealthy")
        },
    )
    .await;
    let asked = t
        .hook
        .requests()
        .into_iter()
        .skip(before)
        .find(|r| r["inputs"][1]["state"] == "unhealthy");
    assert_eq!(asked.unwrap()["inputs"][1]["conditions"][0], "no_data");

    // The input comes back and is still preferred: the stream goes back to it.
    t.backup_feed = Feed::start(t.ports.backup);
    wait(
        "the stream returns to the preferred input",
        Duration::from_secs(30),
        || on_air(&t.server).as_deref() == Some("backup"),
    )
    .await;
    t.main_feed.stop();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_dead_hook_lets_the_advice_lapse_to_automatic() {
    let t = setup("select-dead", prefer("backup", 30)).await;
    let s = &t.server;
    wait(
        "the stream moves to the preferred input",
        Duration::from_secs(30),
        || on_air(s).as_deref() == Some("backup"),
    )
    .await;

    t.hook.set(Mode::Fail);
    wait("the advice lapses", Duration::from_secs(15), || {
        status(s).preference.is_none()
    })
    .await;
    wait(
        "the stream is back on the better input",
        Duration::from_secs(30),
        || on_air(s).as_deref() == Some("main"),
    )
    .await;
    let state = s.api.hooks().select_states().get("s").unwrap();
    assert_eq!(state.outcome, Some(SelectOutcome::Failed));
    assert!(state.error.is_some());
    assert!(state.failed >= 1);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_manual_selection_wins_over_the_advice() {
    let t = setup("select-manual", prefer("backup", 30)).await;
    let s = &t.server;
    wait(
        "the stream moves to the preferred input",
        Duration::from_secs(30),
        || on_air(s).as_deref() == Some("backup"),
    )
    .await;

    let id = StreamId::new("s");
    s.runtime.select_input(&id, Some("main")).unwrap();
    wait(
        "the manual selection is on air",
        Duration::from_secs(15),
        || on_air(s).as_deref() == Some("main"),
    )
    .await;
    // The advice is renewed meanwhile, and still does not move the stream.
    let asked = t.hook.requests().len();
    wait("another question", Duration::from_secs(15), || {
        t.hook.requests().len() > asked
    })
    .await;
    tokio::time::sleep(Duration::from_secs(3)).await;
    assert_eq!(on_air(s).as_deref(), Some("main"));
    assert_eq!(status(s).manual.as_deref(), Some("main"));
    assert!(status(s).preference.is_some(), "the advice stays in force");
    let latest = t.hook.requests().pop().unwrap();
    assert_eq!(latest["manual"], "main");

    // Back to automatic: the advice applies again.
    s.runtime.select_input(&id, None).unwrap();
    wait(
        "the stream follows the advice again",
        Duration::from_secs(30),
        || on_air(s).as_deref() == Some("backup"),
    )
    .await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_unknown_input_in_an_answer_is_a_failure() {
    let t = setup("select-unknown", Mode::Answer(json!({ "prefer": "nope" }))).await;
    let s = &t.server;
    wait("the failure is recorded", Duration::from_secs(15), || {
        s.api
            .hooks()
            .select_states()
            .get("s")
            .is_some_and(|st| st.outcome == Some(SelectOutcome::Failed))
    })
    .await;
    let state = s.api.hooks().select_states().get("s").unwrap();
    assert!(state.error.unwrap().contains("unknown input"));
    assert!(status(s).preference.is_none());
    assert_eq!(on_air(s).as_deref(), Some("main"));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn only_a_bound_stream_has_a_task_and_removing_the_binding_withdraws_the_advice() {
    let t = setup("select-binding", prefer("backup", 30)).await;
    let s = &t.server;
    wait(
        "the stream moves to the preferred input",
        Duration::from_secs(30),
        || on_air(s).as_deref() == Some("backup"),
    )
    .await;
    let states = s.api.hooks().select_states().snapshot();
    assert_eq!(states.len(), 1, "{states:?}");
    assert_eq!(states[0].stream, "s");
    assert_eq!(states[0].hook, "noc");

    // The operator drops the binding: the task ends and the advice is taken back.
    let p = t.ports;
    s.write_config(&config(p.hook, p.main, p.backup, false));
    wait("the task is gone", Duration::from_secs(15), || {
        s.api.hooks().select_states().snapshot().is_empty()
    })
    .await;
    wait("the advice is withdrawn", Duration::from_secs(15), || {
        s.runtime
            .get(&StreamId::new("s"))
            .is_some_and(|rt| rt.backup.preference().is_none())
    })
    .await;
    wait(
        "the stream is back on the better input",
        Duration::from_secs(30),
        || on_air(s).as_deref() == Some("main"),
    )
    .await;
}
