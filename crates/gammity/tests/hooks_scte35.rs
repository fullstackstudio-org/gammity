//! `scte35.decide` end to end (hooks plan round 3, task R3-4): a looping file with SCTE-35
//! cues (`scte35_spts.ts`: `splice_insert` event 100 out with a 4 s break, then in; each cue
//! about 1.5 s before its splice point) feeds a stream whose breaks a local hook decides.
//! The stream's on-air input is sampled every 20 ms and compared with the splice point the
//! hook was told (`starts_in_ms`). Loopback only.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::needless_pass_by_value
)]

mod common;

use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use axum::extract::State;
use common::{Server, fixture};
use gammity_core::StreamId;
use serde_json::{Value, json};

/// The break of event 100 lasts this long, in ms (its duration and its return cue agree).
const BREAK: i64 = 4000;
/// A switch lands on the next keyframe of the input switched to; the fixtures have one at
/// least every 2 s. Plus the scheduling slack of a loaded test machine.
const GOP: i64 = 2600;
/// How early a switch may come (the stream clock is read from the latest picture).
const EARLY: i64 = 400;

/// Unix milliseconds now: switches and events carry Unix times.
fn now_ms() -> i64 {
    i64::try_from(
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_millis(),
    )
    .unwrap()
}

#[derive(Clone)]
struct Hook {
    answer: Arc<Mutex<Value>>,
    delay: Duration,
    /// Unix ms of each call, with its body.
    calls: Arc<Mutex<Vec<(i64, Value)>>>,
}

async fn decide(State(h): State<Hook>, body: String) -> axum::Json<Value> {
    let parsed: Value = serde_json::from_str(&body).unwrap_or(Value::Null);
    h.calls.lock().unwrap().push((now_ms(), parsed));
    tokio::time::sleep(h.delay).await;
    axum::Json(h.answer.lock().unwrap().clone())
}

async fn hook(answer: Value, delay: Duration) -> (Hook, u16) {
    let h = Hook {
        answer: Arc::new(Mutex::new(answer)),
        delay,
        calls: Arc::default(),
    };
    let app = axum::Router::new()
        .route("/decide", axum::routing::post(decide))
        .with_state(h.clone());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    (h, port)
}

fn free_udp_port() -> u16 {
    std::net::UdpSocket::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port()
}

/// A stream `ch` with the cue file as `main`, a looping clip as `slate` (or `slate_input`)
/// and another as `ads`.
fn config(port: u16, slate_input: Option<Value>, backup: Value) -> String {
    let slate = slate_input.unwrap_or_else(|| {
        json!({ "type": "file", "id": "slate", "path": fixture("h264_aac_spts.ts"), "loop": true })
    });
    json!({
        "version": 1,
        "hooks": { "endpoints": [{
            "type": "scte35_decide", "id": "ads",
            "url": format!("http://127.0.0.1:{port}/decide"),
            "timeout_ms": 1000
        }] },
        "streams": [{
            "id": "ch",
            "inputs": [
                { "type": "file", "id": "main", "path": fixture("scte35_spts.ts"), "loop": true },
                slate,
                { "type": "file", "id": "ads", "path": fixture("h264_opus_spts.ts"), "loop": true }
            ],
            "backup": backup,
            "processing": { "scte35": { "decide": {
                "hook": "ads", "slate": "slate", "params": { "region": "test" }, "max_break_s": 30
            } } },
            "outputs": [{ "type": "http_ts", "id": "http" }]
        }]
    })
    .to_string()
}

/// The input switches of `ch` as the stream task recorded them: Unix ms of the cut, new input.
#[derive(Clone, Default)]
struct Timeline(Arc<Mutex<Vec<(i64, String)>>>);

impl Timeline {
    fn sample(s: &Server) -> Self {
        let t = Self::default();
        let (runtime, out, cancel) = (s.runtime.clone(), t.clone(), s.cancel.clone());
        tokio::spawn(async move {
            while !cancel.is_cancelled() {
                let last = runtime
                    .get(&StreamId::new("ch"))
                    .and_then(|rt| rt.backup.status().last_switch.clone());
                if let Some(sw) = last {
                    // The time of the cut (the wait for the new input's keyframe lies before it).
                    let at = i64::try_from(sw.at_ms).unwrap();
                    let mut v = out.0.lock().unwrap();
                    if v.last().is_none_or(|(t, i)| *t != at || *i != sw.to) {
                        v.push((at, sw.to));
                    }
                }
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        });
        t
    }

    /// The first cut to `input` at or after `after`.
    fn first(&self, input: &str, after: i64) -> Option<i64> {
        self.0
            .lock()
            .unwrap()
            .iter()
            .find(|(t, i)| *t >= after && i == input)
            .map(|(t, _)| *t)
    }

    /// The input on air at `after` and every input switched to since.
    fn inputs_since(&self, after: i64) -> Vec<String> {
        let v = self.0.lock().unwrap();
        let before = v
            .iter()
            .rev()
            .find(|(t, _)| *t < after)
            .map(|(_, i)| i.clone());
        before
            .into_iter()
            .chain(
                v.iter()
                    .filter(|(t, _)| *t >= after)
                    .map(|(_, i)| i.clone()),
            )
            .collect()
    }

    fn dump(&self, origin: i64) -> String {
        self.0
            .lock()
            .unwrap()
            .iter()
            .map(|(t, i)| format!("{:+} ms {i}", t - origin))
            .collect::<Vec<_>>()
            .join(", ")
    }
}

/// The ad break events of the hub.
#[derive(Clone, Default)]
struct Events(Arc<Mutex<Vec<gammity_api::dto::StreamEventInfo>>>);

impl Events {
    fn collect(s: &Server) -> Self {
        let e = Self::default();
        let (mut rx, out) = (s.api.scte35().subscribe(), e.clone());
        tokio::spawn(async move {
            while let Ok(ev) = rx.recv().await {
                if ev.kind.starts_with("ad_break") {
                    out.0.lock().unwrap().push((*ev).clone());
                }
            }
        });
        e
    }

    fn kinds(&self) -> Vec<(String, String)> {
        self.0
            .lock()
            .unwrap()
            .iter()
            .map(|e| (e.kind.clone(), e.reason.clone()))
            .collect()
    }

    fn first(&self, kind: &str) -> Option<i64> {
        self.0
            .lock()
            .unwrap()
            .iter()
            .find(|e| e.kind == kind)
            .map(|e| i64::try_from(e.at_ms).unwrap())
    }
}

async fn start(tag: &str, text: &str) -> (Server, Timeline, Events) {
    let s = Server::start(tag, text).await;
    let events = Events::collect(&s);
    gammity_api::hooks::start_background(&s.api, s.cancel.child_token());
    let timeline = Timeline::sample(&s);
    s.wait_until("main on air", async |s| {
        s.runtime
            .get(&StreamId::new("ch"))
            .is_some_and(|rt| rt.backup.status().on_air.as_deref() == Some("main"))
    })
    .await;
    (s, timeline, events)
}

/// Waits for the first call of the hook and returns it with the splice point it announced
/// (Unix ms).
async fn first_call(h: &Hook) -> (Value, i64) {
    let deadline = Instant::now() + Duration::from_secs(40);
    loop {
        if let Some((at, body)) = h.calls.lock().unwrap().first().cloned() {
            let ms = body["starts_in_ms"].as_i64().expect("starts_in_ms");
            return (body, at + ms);
        }
        assert!(Instant::now() < deadline, "the hook was never asked");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

async fn sleep_until(t: i64) {
    let ms = u64::try_from(t - now_ms()).unwrap_or(0);
    tokio::time::sleep(Duration::from_millis(ms)).await;
}

fn within(what: &str, got: Option<i64>, lo: i64, hi: i64, tl: &Timeline, origin: i64) {
    let got = got.unwrap_or_else(|| panic!("{what}: never; switches {}", tl.dump(origin)));
    assert!(
        got >= lo && got <= hi,
        "{what} at {:+} ms, wanted {:+}..{:+} ms; switches {}",
        got - origin,
        lo - origin,
        hi - origin,
        tl.dump(origin)
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn slate_covers_the_break_and_returns_at_the_in_cue() {
    let (h, port) = hook(json!({ "action": "slate" }), Duration::ZERO).await;
    let (s, tl, events) = start("scte35-slate", &config(port, None, json!({}))).await;
    let (body, splice) = first_call(&h).await;

    // The request: stream, params, the cue as `GET /streams/{id}/scte35` shows it, inputs.
    assert_eq!(body["hook"], "scte35.decide");
    assert_eq!(body["stream"], "ch");
    assert_eq!(body["params"]["region"], "test");
    assert_eq!(body["cue"]["command"], "splice_insert");
    assert_eq!(body["cue"]["event_id"], 100);
    assert_eq!(body["cue"]["kind"], "out");
    assert_eq!(body["cue"]["duration_ms"], 4000);
    assert_eq!(body["inputs"], json!(["main", "slate", "ads"]));
    let ahead = body["starts_in_ms"].as_u64().unwrap();
    assert!((300..=1600).contains(&ahead), "starts_in_ms {ahead}");

    sleep_until(splice + BREAK + GOP + 500).await;
    within(
        "slate on air",
        tl.first("slate", splice - EARLY),
        splice - EARLY,
        splice + GOP,
        &tl,
        splice,
    );
    let back = splice + BREAK;
    within(
        "main back on air",
        tl.first("main", splice + 500),
        back - EARLY,
        back + GOP,
        &tl,
        splice,
    );
    // One decision for the break, though the cue was sent twice.
    assert_eq!(h.calls.lock().unwrap().len(), 1);
    let kinds = events.kinds();
    assert_eq!(kinds[0].0, "ad_break_start", "{kinds:?}");
    assert!(
        kinds[0].1.starts_with("slate to slate (hook ads)"),
        "{kinds:?}"
    );
    assert_eq!(kinds[1].0, "ad_break_end", "{kinds:?}");
    // The cue passed through to the output unchanged.
    let cues = s.get("/api/v1/streams/ch/scte35").await.json();
    assert!(
        cues["data"]["cues"]
            .as_array()
            .unwrap()
            .iter()
            .any(|c| c["event_id"] == 100 && c["kind"] == "out" && c["source"] == "input"),
        "{cues}"
    );
    // The switch reasons name the break.
    let last = s.runtime.get(&StreamId::new("ch")).unwrap().backup.status();
    let last = last.last_switch.clone().unwrap();
    assert_eq!(last.to, "main");
    assert!(
        last.reason.contains("ad break (hook ads)"),
        "{}",
        last.reason
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn replace_returns_after_its_duration() {
    let (h, port) = hook(
        json!({ "action": "replace", "input": "ads", "duration_s": 2 }),
        Duration::ZERO,
    )
    .await;
    let (_s, tl, events) = start("scte35-replace", &config(port, None, json!({}))).await;
    let (_, splice) = first_call(&h).await;
    sleep_until(splice + BREAK + GOP).await;
    within(
        "ads on air",
        tl.first("ads", splice - EARLY),
        splice - EARLY,
        splice + GOP,
        &tl,
        splice,
    );
    let back = splice + 2000;
    within(
        "main back on air",
        tl.first("main", splice + 500),
        back - EARLY,
        back + GOP,
        &tl,
        splice,
    );
    // Back well before the cue's own end (4 s).
    assert!(tl.first("main", splice + 500).unwrap() < splice + BREAK);
    assert!(
        !tl.inputs_since(splice - EARLY)
            .contains(&"slate".to_owned())
    );
    assert!(
        events.first("ad_break_end").is_some(),
        "{:?}",
        events.kinds()
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_slow_hook_lets_the_break_pass() {
    // The answer would be `slate`, but it comes 3 s late.
    let (h, port) = hook(json!({ "action": "slate" }), Duration::from_secs(3)).await;
    let (_s, tl, events) = start("scte35-slow", &config(port, None, json!({}))).await;
    let (_, splice) = first_call(&h).await;
    sleep_until(splice + BREAK + 1000).await;
    let asked_at = h.calls.lock().unwrap()[0].0;
    let since = tl.inputs_since(asked_at);
    assert!(
        since.iter().all(|i| i == "main"),
        "switches {}",
        tl.dump(splice)
    );
    let kinds = events.kinds();
    assert!(
        kinds
            .iter()
            .any(|(k, r)| k == "ad_break_start" && r.starts_with("pass (hook ads)")),
        "{kinds:?}"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_unhealthy_slate_ends_the_break() {
    // The slate listens on a port nobody sends to.
    let slate =
        json!({ "type": "udp", "id": "slate", "address": "127.0.0.1", "port": free_udp_port() });
    let (h, port) = hook(json!({ "action": "slate" }), Duration::ZERO).await;
    let (_s, tl, events) = start(
        "scte35-dead",
        &config(port, Some(slate), json!({ "initial_delay_s": 1 })),
    )
    .await;
    let (_, splice) = first_call(&h).await;
    sleep_until(splice + BREAK + 1000).await;
    assert!(
        !tl.inputs_since(splice - EARLY)
            .contains(&"slate".to_owned()),
        "timeline {}",
        tl.dump(splice)
    );
    let ended = events.first("ad_break_end");
    within(
        "the break ended early",
        ended,
        splice - EARLY,
        splice + BREAK - 500,
        &tl,
        splice,
    );
    let kinds = events.kinds();
    assert!(
        kinds
            .iter()
            .any(|(k, r)| k == "ad_break_end" && r.contains("ended early")),
        "{kinds:?}"
    );
}
