//! Picture and audio quality monitoring through the real engine, with a test stream made by
//! ffmpeg at test time (40 s, played in a loop):
//!
//! | Seconds | Picture | Audio |
//! |---|---|---|
//! | 0-8 | moving test pattern | 440 Hz tone (about -21 LUFS) |
//! | 8-13 | black | tone |
//! | 18-24 | frozen | tone |
//! | 26-33 | moving | silent |
//! | 34-40 | moving | tone 18 dB louder (about -3 LUFS) |
//!
//! Stream `q` is checked with `video: full` and `audio: loudness`, stream `k` with
//! `video: keyframes`, stream `plain` not at all (the baseline for gaps). The test checks the
//! events and their order, the incident durations, the API state and the metrics, and that
//! the UDP output of `q` has no CC errors and no gap beyond the baseline while its monitor
//! runs, is killed and restarts, and is reconfigured by a hot reload.
//!
//! Needs `ffmpeg` with libx264 (skipped without it unless `E2E_REQUIRE` names `ffmpeg` or
//! `all`).

#![allow(clippy::unwrap_used, clippy::expect_used)]

mod test_auth;

use std::collections::HashMap;
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use axum::body::Body;
use axum::extract::ConnectInfo;
use axum::http::{Method, Request};
use gammity::engine::Engine;
use gammity_api::{ApiState, ControlCommand, LogBuffer, PlayState, Roles, router_with_api};
use gammity_config::{ConfigEvent, ConfigStore};
use gammity_core::{StreamEventKind, TaskTracker};
use gammity_output::preview::detect_ffmpeg;
use http_body_util::BodyExt;
use serde_json::{Value, json};
use tokio::net::UdpSocket;
use tokio_util::sync::CancellationToken;
use tower::ServiceExt;

const TS: usize = 188;

/// Whether the test can run; `E2E_REQUIRE` makes a missing ffmpeg a failure.
fn ffmpeg_present() -> bool {
    if detect_ffmpeg(None).is_some() {
        return true;
    }
    let required = std::env::var("E2E_REQUIRE").unwrap_or_default();
    assert!(
        !required
            .split(',')
            .map(str::trim)
            .any(|r| r == "all" || r == "ffmpeg"),
        "required tool \"ffmpeg\" is not available (E2E_REQUIRE={required})"
    );
    eprintln!("SKIPPED: ffmpeg is not available on this machine");
    false
}

/// Makes the 40 s test stream described in the module documentation.
fn make_fixture(path: &Path) {
    let status = std::process::Command::new(detect_ffmpeg(None).unwrap())
        .args(["-hide_banner", "-loglevel", "error", "-y"])
        .args(["-f", "lavfi", "-i", "testsrc2=s=320x180:r=25:d=40"])
        .args(["-f", "lavfi", "-i", "sine=f=440:r=48000:d=40"])
        .args([
            "-filter_complex",
            "[0:v]drawbox=enable='between(t,8,13)':c=black:t=fill,split[m][r];\
             [m][r]freezeframes=first=450:last=600:replace=450[v];\
             [1:a]volume=enable='between(t,26,33)':volume=0,volume=enable='gte(t,34)':volume=8[a]",
        ])
        .args(["-map", "[v]", "-map", "[a]"])
        .args([
            "-c:v", "libx264", "-preset", "veryfast", "-g", "25", "-pix_fmt", "yuv420p",
        ])
        .args([
            "-c:a",
            "mp2",
            "-b:a",
            "128k",
            "-metadata:s:a:0",
            "language=deu",
        ])
        .args(["-f", "mpegts", "-mpegts_start_pid", "0x100"])
        .arg(path)
        .status()
        .expect("run ffmpeg");
    assert!(status.success(), "ffmpeg could not make the test stream");
}

#[derive(Debug, Default)]
struct Seen {
    packets: u64,
    last_cc: HashMap<u16, u8>,
    cc_errors: u64,
    last_at: Option<Instant>,
    max_gap: Duration,
}

impl Seen {
    fn datagram(&mut self, data: &[u8], now: Instant) {
        if let Some(last) = self.last_at {
            self.max_gap = self.max_gap.max(now - last);
        }
        self.last_at = Some(now);
        for p in data.chunks(TS) {
            if p.len() != TS || p[0] != 0x47 {
                continue;
            }
            self.packets += 1;
            let pid = (u16::from(p[1] & 0x1F) << 8) | u16::from(p[2]);
            if pid == 0x1FFF || (p[3] >> 4) & 0x1 == 0 {
                continue;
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

    fn numbers(&self) -> (u64, u64, Duration) {
        let s = self.seen.lock().unwrap();
        (s.packets, s.cc_errors, s.max_gap)
    }
}

fn stream(id: &str, file: &Path, port: u16, quality: Option<Value>) -> Value {
    let mut s = json!({
        "id": id,
        "inputs": [{ "type": "file", "id": "f", "path": file.display().to_string(), "loop": true }],
        "outputs": [{ "type": "udp", "id": "u", "address": "127.0.0.1", "port": port }],
    });
    if let Some(q) = quality {
        s["quality"] = q;
    }
    s
}

struct Harness {
    dir: PathBuf,
    path: PathBuf,
    app: axum::Router,
    api: ApiState,
    cancel: CancellationToken,
    _watcher: gammity_config::ConfigWatcher,
}

impl Harness {
    async fn start(dir: PathBuf, config: &Value) -> Self {
        let path = dir.join("gammity.json");
        let mut config = config.clone();
        test_auth::add_token(&mut config);
        std::fs::write(&path, serde_json::to_vec_pretty(&config).unwrap()).expect("write config");
        let store = ConfigStore::open(&path).expect("open config");
        let mut engine = Engine::new(store.boot_settings(), TaskTracker::new());
        let mut events = store.subscribe();
        engine.apply(store.config()).await;
        let cancel = CancellationToken::new();
        let (api, mut commands) = ApiState::new(
            engine.runtime().clone(),
            store.clone(),
            LogBuffer::new(100),
            cancel.child_token(),
        );
        let api = api.with_quality(engine.quality().clone());
        api.start();
        let play = PlayState::new(engine.play().clone(), engine.view());
        let app = router_with_api(Roles::ALL, Some(play), Some(api.clone()));
        let loop_store = store.clone();
        let loop_cancel = cancel.clone();
        tokio::spawn(async move {
            loop {
                tokio::select! {
                    () = loop_cancel.cancelled() => break,
                    event = events.recv() => {
                        if matches!(event, Ok(ConfigEvent::Changed { .. }) | Err(_)) {
                            engine.apply(loop_store.config()).await;
                        }
                    }
                    Some(ControlCommand::RestartStream { id, reply }) = commands.recv() => {
                        let _ = reply.send(engine.restart_stream(&id).await);
                    }
                }
            }
            engine.shutdown().await;
        });
        let watcher = store.watch().expect("watch");
        Self {
            dir,
            path,
            app,
            api,
            cancel,
            _watcher: watcher,
        }
    }

    async fn get(&self, uri: &str) -> (u16, String) {
        let mut request = Request::builder()
            .method(Method::GET)
            .uri(uri)
            .header("authorization", test_auth::BEARER)
            .body(Body::empty())
            .unwrap();
        request.extensions_mut().insert(ConnectInfo(
            "127.0.0.1:50000".parse::<SocketAddr>().unwrap(),
        ));
        let response = self.app.clone().oneshot(request).await.unwrap();
        let status = response.status().as_u16();
        let body = response.into_body().collect().await.unwrap().to_bytes();
        (status, String::from_utf8_lossy(&body).into_owned())
    }

    async fn json(&self, uri: &str) -> Value {
        let (status, body) = self.get(uri).await;
        assert_eq!(status, 200, "{uri}: {body}");
        serde_json::from_str::<Value>(&body).unwrap()["data"].clone()
    }
}

impl Drop for Harness {
    fn drop(&mut self) {
        self.cancel.cancel();
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

/// One received quality event.
#[derive(Debug, Clone)]
struct Got {
    stream: String,
    kind: StreamEventKind,
    reason: String,
    at: Duration,
}

/// The direct child processes of this test process that run ffmpeg with `marker` in their
/// arguments (Linux only; empty elsewhere).
fn ffmpeg_children(marker: &str) -> Vec<u32> {
    let me = std::process::id();
    let Ok(entries) = std::fs::read_dir("/proc") else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for e in entries.flatten() {
        let Ok(pid) = e.file_name().to_string_lossy().parse::<u32>() else {
            continue;
        };
        let stat = std::fs::read_to_string(format!("/proc/{pid}/stat")).unwrap_or_default();
        // Field 4 (after the parenthesised name) is the parent.
        let ppid = stat
            .rsplit_once(") ")
            .and_then(|(_, rest)| rest.split_whitespace().nth(1))
            .and_then(|p| p.parse::<u32>().ok());
        if ppid != Some(me) {
            continue;
        }
        let cmd = std::fs::read(format!("/proc/{pid}/cmdline")).unwrap_or_default();
        if String::from_utf8_lossy(&cmd).contains(marker) {
            out.push(pid);
        }
    }
    out
}

fn incident<'a>(incidents: &'a [Value], kind: &str) -> &'a Value {
    incidents
        .iter()
        .rev()
        .find(|i| i["kind"] == kind)
        .unwrap_or_else(|| panic!("no {kind} incident in {incidents:#?}"))
}

fn lasted(i: &Value) -> f64 {
    let start = i["started_ms"].as_u64().unwrap();
    let end = i["ended_ms"]
        .as_u64()
        .unwrap_or_else(|| panic!("incident not ended: {i}"));
    #[allow(clippy::cast_precision_loss)]
    let s = (end - start) as f64 / 1000.0;
    s
}

#[allow(clippy::too_many_lines)]
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn black_frozen_silent_and_loud_sections_are_found_without_touching_the_stream() {
    if !ffmpeg_present() {
        return;
    }
    let dir = std::env::temp_dir().join(format!("gammity-quality-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let file = dir.join("quality.ts");
    make_fixture(&file);

    let rx_q = Receiver::start().await;
    let rx_k = Receiver::start().await;
    let rx_plain = Receiver::start().await;
    let full = json!({
        "enabled": true, "video": "full", "audio": "loudness",
        "black": { "min_duration_s": 1 }, "freeze": { "min_duration_s": 2 },
        "silence": { "min_duration_s": 2 },
        "loudness": { "target_lufs": -23, "tolerance_lu": 6, "min_duration_s": 2 }
    });
    let keyframes = json!({
        "enabled": true, "video": "keyframes", "audio": "off", "keyframe_interval_s": 1,
        "black": { "min_duration_s": 2 }, "freeze": { "min_duration_s": 3 }
    });
    let mut config = json!({
        "version": 1,
        "streams": [
            stream("q", &file, rx_q.port, Some(full.clone())),
            stream("k", &file, rx_k.port, Some(keyframes)),
            stream("plain", &file, rx_plain.port, None),
        ],
    });
    let h = Harness::start(dir.clone(), &config).await;
    let start = Instant::now();
    let got: Arc<Mutex<Vec<Got>>> = Arc::default();
    {
        let mut events = h.api.runtime().events().subscribe();
        let got = Arc::clone(&got);
        tokio::spawn(async move {
            while let Ok(e) = events.recv().await {
                if e.kind.is_quality() {
                    eprintln!(
                        "{:6.1} s {} {} {}",
                        start.elapsed().as_secs_f64(),
                        e.stream,
                        e.kind.as_str(),
                        e.reason
                    );
                    got.lock().unwrap().push(Got {
                        stream: e.stream.to_string(),
                        kind: e.kind,
                        reason: e.reason,
                        at: start.elapsed(),
                    });
                }
            }
        });
    }

    // ---- first pass of the 40 s stream ------------------------------------------------
    tokio::time::sleep(Duration::from_secs(43)).await;
    let first: Vec<Got> = got.lock().unwrap().clone();
    let of = |s: &str| -> Vec<StreamEventKind> {
        first
            .iter()
            .filter(|g| g.stream == s)
            .map(|g| g.kind)
            .collect()
    };
    use StreamEventKind as K;
    let q = of("q");
    let video: Vec<_> = q
        .iter()
        .copied()
        .filter(|k| {
            matches!(
                k,
                K::BlackStart | K::BlackEnd | K::FreezeStart | K::FreezeEnd
            )
        })
        .collect();
    assert_eq!(
        video,
        vec![K::BlackStart, K::BlackEnd, K::FreezeStart, K::FreezeEnd],
        "{first:#?}"
    );
    let audio: Vec<_> = q
        .iter()
        .copied()
        .filter(|k| matches!(k, K::SilenceStart | K::SilenceEnd | K::LoudnessOutOfRange))
        .collect();
    assert_eq!(
        audio,
        vec![K::SilenceStart, K::SilenceEnd, K::LoudnessOutOfRange],
        "{first:#?}"
    );
    let loud = first
        .iter()
        .find(|g| g.stream == "q" && g.kind == K::LoudnessOutOfRange)
        .unwrap();
    assert!(loud.reason.contains("too loud"), "{loud:?}");
    // Order in time: black, freeze, silence, loud.
    let at = |k: K| {
        first
            .iter()
            .find(|g| g.stream == "q" && g.kind == k)
            .unwrap()
            .at
            .as_secs_f64()
    };
    let gap = at(K::FreezeStart) - at(K::BlackStart);
    // Black confirmed 1 s after 8 s, freeze reported 2 s after 18 s: 11 s apart.
    assert!((9.5..=12.5).contains(&gap), "black to freeze {gap:.1} s");
    let gap = at(K::SilenceStart) - at(K::BlackStart);
    // Silence reported 2 s after 26 s: 19 s after the black.
    assert!((17.5..=20.5).contains(&gap), "black to silence {gap:.1} s");

    let k = of("k");
    let kvideo: Vec<_> = k
        .iter()
        .copied()
        .filter(|k| {
            matches!(
                k,
                K::BlackStart | K::BlackEnd | K::FreezeStart | K::FreezeEnd
            )
        })
        .collect();
    assert_eq!(
        kvideo,
        vec![K::BlackStart, K::BlackEnd, K::FreezeStart, K::FreezeEnd],
        "keyframes mode: {first:#?}"
    );
    assert!(of("plain").is_empty());

    // The API keeps the incidents with their durations.
    let report = h.json("/api/v1/streams/q/quality").await;
    let incidents = report["incidents"].as_array().unwrap().clone();
    let black = lasted(incident(&incidents, "black"));
    assert!((4.0..=6.0).contains(&black), "black lasted {black:.1} s");
    let freeze = lasted(incident(&incidents, "freeze"));
    assert!((5.0..=7.5).contains(&freeze), "freeze lasted {freeze:.1} s");
    let silence = lasted(incident(&incidents, "silence"));
    assert!(
        (6.0..=8.5).contains(&silence),
        "silence lasted {silence:.1} s"
    );
    assert_eq!(incident(&incidents, "silence")["pid"], 257);
    assert_eq!(incident(&incidents, "loudness")["loudness"], "loud");
    assert_eq!(report["quality"]["video"], "full");
    assert_eq!(report["quality"]["tracks"][0]["pid"], 257);
    assert_eq!(report["quality"]["tracks"][0]["language"], "deu");
    let history = report["loudness_history"][0]["points"].as_array().unwrap();
    assert!(history.len() >= 30, "{} loudness points", history.len());
    let kreport = h.json("/api/v1/streams/k/quality").await;
    let kinc = kreport["incidents"].as_array().unwrap().clone();
    let kblack = lasted(incident(&kinc, "black"));
    assert!(
        (3.0..=7.0).contains(&kblack),
        "keyframes: black lasted {kblack:.1} s"
    );
    let (status, _) = h.get("/api/v1/streams/plain/quality").await;
    assert_eq!(status, 404);

    // The rows and the status carry the state; the metrics the numbers.
    let rows = h.json("/api/v1/streams").await;
    let row = rows
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["id"] == "q")
        .unwrap();
    assert!(row["quality"]["state"].is_string(), "{row}");
    let status = h.json("/api/v1/streams/q/status").await;
    assert!(
        status["quality"]["incidents_total"]["black"]
            .as_u64()
            .unwrap()
            >= 1
    );
    let (_, metrics) = h.get("/metrics").await;
    for needle in [
        r#"gammity_quality_state{stream="q",kind="black"}"#,
        r#"gammity_quality_state{stream="k",kind="frozen"}"#,
        r#"gammity_loudness_lufs{stream="q",pid="257",type="short"}"#,
        r#"gammity_loudness_lufs{stream="q",pid="257",type="integrated"}"#,
        r#"gammity_quality_incidents_total{stream="q",kind="black"} 1"#,
        r#"gammity_quality_incidents_total{stream="q",kind="silence"} 1"#,
    ] {
        assert!(
            metrics.contains(needle),
            "metrics lack {needle}:\n{metrics}"
        );
    }
    assert!(!metrics.contains(r#"gammity_quality_state{stream="plain""#));

    // ---- kill the monitor's ffmpeg: it restarts, the stream does not notice ---------------
    let children = ffmpeg_children("silencedetect@s257");
    if cfg!(target_os = "linux") {
        assert_eq!(
            children.len(),
            1,
            "one long-running ffmpeg for q: {children:?}"
        );
        for pid in &children {
            let _ = std::process::Command::new("kill")
                .args(["-9", &pid.to_string()])
                .status();
        }
        let deadline = Instant::now() + Duration::from_secs(15);
        loop {
            let s = h.json("/api/v1/streams/q/status").await;
            if s["quality"]["restarts"].as_u64().unwrap_or(0) >= 1
                && ffmpeg_children("silencedetect@s257").len() == 1
            {
                break;
            }
            assert!(
                Instant::now() < deadline,
                "ffmpeg not restarted: {}",
                s["quality"]
            );
            tokio::time::sleep(Duration::from_millis(200)).await;
        }
    }

    // ---- hot reload of the quality settings: only the monitor restarts -------------------
    let before = h.json("/api/v1/streams/q/status").await;
    let mut changed = full.clone();
    changed["silence"]["threshold_db"] = json!(-50);
    config["streams"][0]["quality"] = changed;
    test_auth::add_token(&mut config);
    std::fs::write(&h.path, serde_json::to_vec_pretty(&config).unwrap()).unwrap();
    let deadline = Instant::now() + Duration::from_secs(15);
    let old = ffmpeg_children("silencedetect@s257");
    loop {
        let now = ffmpeg_children("n=-50dB");
        if !cfg!(target_os = "linux") || (now.len() == 1 && now != old) {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "the monitor did not pick up the new settings"
        );
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
    tokio::time::sleep(Duration::from_secs(5)).await;
    let after = h.json("/api/v1/streams/q/status").await;
    assert_eq!(
        before["counters"]["starts"], after["counters"]["starts"],
        "the stream must not restart"
    );
    assert_eq!(after["counters"]["restarts"], 0);

    // ---- the outputs never noticed ---------------------------------------------------------
    let (packets, cc, gap) = rx_q.numbers();
    let (kp, kcc, kgap) = rx_k.numbers();
    let (pp, pcc, pgap) = rx_plain.numbers();
    eprintln!(
        "q: {packets} packets, {cc} CC errors, gap {gap:?}; k: {kp}, {kcc}, {kgap:?}; \
         plain: {pp}, {pcc}, {pgap:?}; {:.1} s",
        start.elapsed().as_secs_f64()
    );
    assert!(packets > 10_000 && kp > 10_000 && pp > 10_000);
    assert_eq!(cc, pcc, "CC errors on q beyond the unmonitored baseline");
    assert_eq!(kcc, pcc, "CC errors on k beyond the unmonitored baseline");
    let allowed = (pgap + Duration::from_millis(100)).max(Duration::from_millis(300));
    assert!(gap <= allowed, "gap on q {gap:?} (baseline {pgap:?})");
    assert!(kgap <= allowed, "gap on k {kgap:?} (baseline {pgap:?})");
}
