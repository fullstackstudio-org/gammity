//! Credentials in input URLs never reach the log ring (and so neither `GET /api/v1/logs` nor
//! the WebSocket `log` messages, which serve the same [`LogLine`]s). Neither do the secrets
//! of the hooks: their headers, signing secrets and script environment, and what an
//! `input.resolve` answer hands an input (RTSP password, RTMP key, SRT passphrase, HTTP
//! token and header).

#![allow(clippy::unwrap_used, clippy::expect_used)]

mod common;

use std::sync::Arc;
use std::time::{Duration, Instant};

use gammity_api::dto::LogLine;
use gammity_api::{LogBuffer, LogFilter};
use gammity_config::Secret;
use gammity_config::model::HttpInput;
use gammity_core::mock::MockSourceFactory;
use gammity_core::{Demand, SourceFactory, SourceRegistry, TaskTracker};
use gammity_input::HttpFactory;
use tracing_subscriber::layer::SubscriberExt;

const USER: &str = "streamuser";
const PASSWORD: &str = "pa55w0rd-x";
const TOKEN: &str = "t0ken-y";

fn all_lines(logs: &LogBuffer) -> Vec<Arc<LogLine>> {
    logs.tail(&LogFilter::default(), 1000)
}

fn assert_clean(logs: &LogBuffer) {
    for line in all_lines(logs) {
        let json = serde_json::to_string(&*line).unwrap();
        for secret in [USER, PASSWORD, TOKEN, "Bearer"] {
            assert!(!json.contains(secret), "{secret} leaked: {json}");
        }
    }
}

async fn wait_for(logs: &LogBuffer, needle: &str) -> Arc<LogLine> {
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        if let Some(line) = all_lines(logs)
            .into_iter()
            .find(|l| l.message.contains(needle))
        {
            return line;
        }
        assert!(Instant::now() < deadline, "no log line with {needle}");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

/// Current-thread runtime: every task runs on this thread, so the thread-local subscriber
/// sees all events.
#[tokio::test]
async fn input_url_credentials_never_reach_the_log_ring() {
    let logs = LogBuffer::new(1000);
    let subscriber = tracing_subscriber::registry().with(logs.layer());
    let _guard = tracing::subscriber::set_default(subscriber);

    // A port nothing listens on: the HTTP input fails and logs a warning with its key.
    let port = {
        let socket = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        socket.local_addr().unwrap().port()
    };
    let mut input: HttpInput = serde_json::from_value(serde_json::json!({
        "id": "h",
        "url": format!("http://{USER}:{PASSWORD}@127.0.0.1:{port}/live.ts?token={TOKEN}"),
        "reconnect_delay_s": 0,
    }))
    .unwrap();
    input.headers.insert(
        "Authorization".into(),
        Secret::new(format!("Bearer {PASSWORD}")),
    );
    let http: Arc<dyn SourceFactory> = Arc::new(HttpFactory::new(&input).unwrap());
    let key = http.key();
    for shown in [key.to_string(), format!("{key:?}")] {
        assert!(
            !shown.contains(PASSWORD) && !shown.contains(TOKEN),
            "{shown}"
        );
        assert!(!shown.contains(USER), "{shown}");
    }

    // A source that fails on every start: the registry logs its restart with the key.
    let failing = MockSourceFactory::new(&format!(
        "http://{USER}:{PASSWORD}@example.test/x.ts?token={TOKEN}"
    ));
    failing.set_fail_on_start(true);

    let registry = SourceRegistry::new(TaskTracker::new());
    // Only sources that are on air log their trouble above debug level.
    let mut http_sub = registry.subscribe(&http, Demand::all()).unwrap();
    http_sub.set_on_air(true);
    let mut failing_sub = registry
        .subscribe(&failing.as_factory(), Demand::all())
        .unwrap();
    failing_sub.set_on_air(true);

    let lost = wait_for(&logs, "HTTP input lost").await;
    assert!(
        lost.message.contains(&format!("127.0.0.1:{port}/live.ts")),
        "{}",
        lost.message
    );
    let restart = wait_for(&logs, "source stopped, restarting").await;
    assert!(
        restart.message.contains("example.test/x.ts"),
        "{}",
        restart.message
    );
    assert_clean(&logs);
}

// ------------------------------------------------------------------ hooks

const HOOK_SECRET: &str = "hooksig-8d2f6a1c9e7b4d3f";
const HOOK_KEY: &str = "hookkey-2c7e9a4f1b";
const DEAD_HOOK_KEY: &str = "deadkey-6f1a3c8e2d";
const EXEC_ENV: &str = "execenv-9b4d2e7a1c";
const RTSP_PASSWORD: &str = "rtsppw-4e8c1a7f3b";
const RTMP_KEY: &str = "rtmpkey-7a2d9f4c1e";
const SRT_PASSPHRASE: &str = "srtpass-5e1d9c7a3f";
const HTTP_TOKEN: &str = "httptok-3c9f2a6e1d";
const HTTP_HEADER: &str = "httphdr-1f6c3e9a2b";

/// The log ring of every thread of the process (the drivers and the hooks run on several).
fn global_logs() -> &'static LogBuffer {
    static LOGS: std::sync::OnceLock<LogBuffer> = std::sync::OnceLock::new();
    LOGS.get_or_init(|| {
        let logs = LogBuffer::new(20_000);
        let subscriber = tracing_subscriber::registry()
            .with(logs.layer())
            .with(tracing_subscriber::filter::LevelFilter::DEBUG);
        let _ = tracing::subscriber::set_global_default(subscriber);
        logs
    })
}

/// Answers `input.resolve` per input type with an address on a port nothing listens on, and
/// the credentials of that type; counts the requests per type.
async fn resolve_hook(
    axum::extract::State(state): axum::extract::State<(u16, Arc<std::sync::Mutex<Vec<String>>>)>,
    headers: axum::http::HeaderMap,
    body: axum::body::Bytes,
) -> axum::Json<serde_json::Value> {
    let (dead, seen) = state;
    let request: serde_json::Value = serde_json::from_slice(&body).unwrap_or_default();
    let kind = request["type"].as_str().unwrap_or("?").to_owned();
    let key = headers
        .get("x-api-key")
        .and_then(|v| v.to_str().ok())
        .unwrap_or_default();
    let signed = headers.contains_key("x-gammity-signature");
    seen.lock()
        .unwrap()
        .push(format!("{kind} key={} signed={signed}", key == HOOK_KEY));
    axum::Json(match kind.as_str() {
        "rtsp" => serde_json::json!({
            "url": format!("rtsp://127.0.0.1:{dead}/cam"),
            "username": "camuser", "password": RTSP_PASSWORD }),
        "rtmp" => serde_json::json!({
            "url": format!("rtmp://127.0.0.1:{dead}/live"), "name": "feed", "key": RTMP_KEY }),
        "srt" => serde_json::json!({
            "url": format!("srt://127.0.0.1:{dead}"), "passphrase": SRT_PASSPHRASE }),
        _ => serde_json::json!({
            "url": format!("http://127.0.0.1:{dead}/live.ts?token={HTTP_TOKEN}"),
            "headers": { "Authorization": format!("Bearer {HTTP_HEADER}") } }),
    })
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn hook_secrets_and_resolved_credentials_never_reach_the_log_ring() {
    let logs = global_logs();
    // A TCP and a UDP port nothing listens on (the same number is fine for both).
    let dead = {
        let socket = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        socket.local_addr().unwrap().port()
    };
    let dead_hook = {
        let socket = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        socket.local_addr().unwrap().port()
    };
    let seen = Arc::new(std::sync::Mutex::new(Vec::new()));
    let app = axum::Router::new()
        .route("/resolve", axum::routing::post(resolve_hook))
        .with_state((dead, Arc::clone(&seen)));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let hook_url = format!("http://{}/resolve", listener.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(listener, app).await });

    let bound = |id: &str, input: serde_json::Value| {
        let mut input = input;
        input["id"] = serde_json::json!("in");
        input["resolve"] = serde_json::json!({ "hook": if id == "dead" { "dead" } else { "provider" },
                                               "params": { "channel": id } });
        serde_json::json!({ "id": id, "inputs": [input],
                            "outputs": [ { "type": "http_ts", "id": "play" } ] })
    };
    let config = serde_json::json!({
        "version": 1,
        "hooks": { "endpoints": [
            { "type": "input_resolve", "id": "provider", "url": hook_url,
              "allowed_hosts": ["127.0.0.1"], "secret": HOOK_SECRET,
              "headers": { "X-Api-Key": HOOK_KEY } },
            { "type": "input_resolve", "id": "dead",
              "url": format!("http://127.0.0.1:{dead_hook}/resolve"),
              "headers": { "X-Api-Key": DEAD_HOOK_KEY } },
            // Scripts are off: never run, but its environment is in the config.
            { "type": "epg_fetch", "id": "guide",
              "exec": { "file": "guide.sh", "env": { "GUIDE_KEY": EXEC_ENV } } }
        ] },
        "streams": [
            bound("cam", serde_json::json!({ "type": "rtsp", "url": "rtsp://192.0.2.1:9/x" })),
            bound("pull", serde_json::json!({ "type": "rtmp", "mode": "caller",
                                              "url": "rtmp://192.0.2.1:9/a/b" })),
            bound("srt", serde_json::json!({ "type": "srt", "mode": "caller",
                                             "host": "192.0.2.1", "port": 9,
                                             "connect_timeout_s": 1 })),
            bound("web", serde_json::json!({ "type": "http", "url": "http://192.0.2.1:9/x.ts",
                                             "reconnect_delay_s": 0 })),
            bound("dead", serde_json::json!({ "type": "http", "url": "http://192.0.2.1:9/y.ts",
                                              "reconnect_delay_s": 0 }))
        ]
    });
    let s = common::Server::start("secret-logs-hooks", &config.to_string()).await;

    // Every bound input asks the hook again after its failed attempt.
    let deadline = Instant::now() + Duration::from_secs(30);
    loop {
        let seen = seen.lock().unwrap().clone();
        let count = |kind: &str| seen.iter().filter(|s| s.starts_with(kind)).count();
        if ["rtsp", "rtmp", "srt", "http"]
            .iter()
            .all(|k| count(k) >= 2)
        {
            // The hook got its key and a signature.
            assert!(
                seen.iter().all(|s| s.ends_with("key=true signed=true")),
                "{seen:?}"
            );
            break;
        }
        assert!(Instant::now() < deadline, "too few hook calls: {seen:?}");
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    // The failing hook was logged.
    let deadline = Instant::now() + Duration::from_secs(10);
    while !logs
        .tail(&LogFilter::default(), 20_000)
        .iter()
        .any(|l| l.message.contains("hook `dead` failed") || l.message.contains("`dead`"))
    {
        assert!(Instant::now() < deadline, "no log line about the dead hook");
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    tokio::time::sleep(Duration::from_secs(1)).await;
    for line in logs.tail(&LogFilter::default(), 20_000) {
        let json = serde_json::to_string(&*line).unwrap();
        for secret in [
            HOOK_SECRET,
            HOOK_KEY,
            DEAD_HOOK_KEY,
            EXEC_ENV,
            RTSP_PASSWORD,
            RTMP_KEY,
            SRT_PASSPHRASE,
            HTTP_TOKEN,
            HTTP_HEADER,
        ] {
            assert!(!json.contains(secret), "{secret} leaked: {json}");
        }
    }
    drop(s);
}
