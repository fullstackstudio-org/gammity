//! Preview pictures through the real engine and routers: `/preview/{id}.jpg` on the play
//! role, `/api/v1/streams/{id}/preview.jpg` on the API role, the `stream.preview` WebSocket
//! event, the preview state in the stream rows, and the behaviour without `ffmpeg`.

#![allow(clippy::unwrap_used, clippy::expect_used)]

mod test_auth;

use std::net::SocketAddr;
use std::path::PathBuf;
use std::time::{Duration, Instant};

use axum::body::Body;
use axum::extract::ConnectInfo;
use axum::http::{Method, Request, StatusCode, header};
use futures_util::{SinkExt, StreamExt};
use gammity::engine::Engine;
use gammity_api::dto::ServerMessage;
use gammity_api::{ApiState, ControlCommand, LogBuffer, PlayState, Roles, router_with_api};
use gammity_config::{ConfigEvent, ConfigStore};
use gammity_core::TaskTracker;
use gammity_output::preview::{detect_ffmpeg, is_jpeg, jpeg_dimensions};
use http_body_util::BodyExt;
use serde_json::{Value, json};
use tokio::net::TcpListener;
use tokio_tungstenite::tungstenite::Message as WsMessage;
use tokio_util::sync::CancellationToken;
use tower::ServiceExt;

fn fixture(name: &str) -> String {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../tests/fixtures")
        .join(name)
        .display()
        .to_string()
}

/// A stream playing `fixture_name` in a loop with an HTTP-TS output and `extra_outputs`.
fn stream(id: &str, fixture_name: &str, extra_outputs: &[Value]) -> Value {
    let mut outputs = vec![json!({ "type": "http_ts", "id": "http" })];
    outputs.extend_from_slice(extra_outputs);
    json!({
        "id": id,
        "inputs": [{ "type": "file", "id": "f", "path": fixture(fixture_name), "loop": true }],
        "outputs": outputs,
    })
}

#[allow(clippy::needless_pass_by_value)]
fn preview(extra: Value) -> Value {
    let mut v = json!({ "type": "preview", "id": "pv" });
    for (k, val) in extra.as_object().into_iter().flatten() {
        v[k] = val.clone();
    }
    v
}

struct Reply {
    status: StatusCode,
    headers: axum::http::HeaderMap,
    body: Vec<u8>,
}

impl Reply {
    fn header(&self, name: &str) -> &str {
        self.headers
            .get(name)
            .and_then(|v| v.to_str().ok())
            .unwrap_or("")
    }

    fn json(&self) -> Value {
        serde_json::from_slice(&self.body).unwrap_or(Value::Null)
    }

    fn text(&self) -> String {
        String::from_utf8_lossy(&self.body).into_owned()
    }
}

struct Harness {
    dir: PathBuf,
    api: ApiState,
    app: axum::Router,
    addr: SocketAddr,
    cancel: CancellationToken,
    _watcher: gammity_config::ConfigWatcher,
}

impl Harness {
    async fn start(tag: &str, settings: Value, streams: &[Value]) -> Self {
        let dir =
            std::env::temp_dir().join(format!("gammity-preview-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("dir");
        let path = dir.join("gammity.json");
        let mut text = json!({ "version": 1, "settings": settings, "streams": streams });
        test_auth::add_token(&mut text);
        std::fs::write(&path, serde_json::to_vec_pretty(&text).unwrap()).expect("write config");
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
        let api = api.with_previews(engine.play().previews().clone());
        api.start();
        let play = PlayState::new(engine.play().clone(), engine.view());
        let app = router_with_api(Roles::ALL, Some(play), Some(api.clone()));
        let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
        let addr = listener.local_addr().expect("addr");
        tokio::spawn(gammity_api::serve_router(
            listener,
            cancel.clone(),
            app.clone(),
        ));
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
            api,
            app,
            addr,
            cancel,
            _watcher: watcher,
        }
    }

    async fn call(&self, method: Method, uri: &str, headers: &[(&str, &str)]) -> Reply {
        let mut builder = Request::builder().method(method).uri(uri);
        for (name, value) in headers {
            builder = builder.header(*name, *value);
        }
        if test_auth::wants_token(uri, headers) {
            builder = builder.header("authorization", test_auth::BEARER);
        }
        let mut request = builder.body(Body::empty()).unwrap();
        request.extensions_mut().insert(ConnectInfo(
            "127.0.0.1:50000".parse::<SocketAddr>().unwrap(),
        ));
        let response = self.app.clone().oneshot(request).await.unwrap();
        let status = response.status();
        let headers = response.headers().clone();
        let body = response.into_body().collect().await.unwrap().to_bytes();
        Reply {
            status,
            headers,
            body: body.to_vec(),
        }
    }

    async fn get(&self, uri: &str) -> Reply {
        self.call(Method::GET, uri, &[]).await
    }

    /// Polls `uri` until it answers 200.
    async fn wait_for_picture(&self, uri: &str) -> Reply {
        let deadline = Instant::now() + Duration::from_secs(30);
        loop {
            let r = self.get(uri).await;
            if r.status == StatusCode::OK {
                return r;
            }
            assert!(
                Instant::now() < deadline,
                "no picture from {uri}: {} {}",
                r.status,
                r.text()
            );
            tokio::time::sleep(Duration::from_millis(200)).await;
        }
    }

    async fn row(&self, id: &str) -> Value {
        let r = self.get("/api/v1/streams").await;
        r.json()["data"]
            .as_array()
            .unwrap()
            .iter()
            .find(|row| row["id"] == id)
            .unwrap_or_else(|| panic!("no row {id}"))
            .clone()
    }

    /// The row of `id` once `ready` holds for it (rows follow the once-a-second stats tick).
    async fn row_where(&self, id: &str, ready: impl Fn(&Value) -> bool) -> Value {
        let deadline = Instant::now() + Duration::from_secs(15);
        loop {
            let row = self.row(id).await;
            if ready(&row) {
                return row;
            }
            assert!(Instant::now() < deadline, "row never got ready: {row}");
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    }
}

impl Drop for Harness {
    fn drop(&mut self) {
        self.cancel.cancel();
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

/// Whether the tests that need `ffmpeg` can run; `E2E_REQUIRE` makes a missing one a failure.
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

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn pictures_on_the_play_and_api_routes_with_etag_and_websocket_event() {
    if !ffmpeg_present() {
        return;
    }
    let h = Harness::start(
        "pictures",
        json!({}),
        &[stream(
            "s1",
            "h264_aac_spts.ts",
            &[preview(
                json!({ "mode": "enabled", "interval_s": 1, "width": 320 }),
            )],
        )],
    )
    .await;

    // A dashboard connection hears about new pictures.
    let mut request =
        tokio_tungstenite::tungstenite::client::IntoClientRequest::into_client_request(format!(
            "ws://{}/api/v1/ws",
            h.addr
        ))
        .unwrap();
    request
        .headers_mut()
        .insert("authorization", test_auth::BEARER.parse().unwrap());
    let (mut ws, _) = tokio_tungstenite::connect_async(request)
        .await
        .expect("connect");
    ws.send(WsMessage::text(
        json!({ "type": "subscribe", "topics": ["streams"] }).to_string(),
    ))
    .await
    .unwrap();

    let play = h.wait_for_picture("/preview/s1.jpg").await;
    assert_eq!(play.header("content-type"), "image/jpeg");
    assert_eq!(play.header("cache-control"), "private, max-age=2");
    assert_eq!(play.header("access-control-allow-origin"), "*");
    assert!(is_jpeg(&play.body));
    assert_eq!(jpeg_dimensions(&play.body).map(|d| d.0), Some(320));
    let etag = play.header("etag").to_owned();
    assert!(etag.starts_with('"') && etag.ends_with('"'), "{etag}");

    // Conditional requests: 304 without a body.
    let again = h
        .call(Method::GET, "/preview/s1.jpg", &[("if-none-match", &etag)])
        .await;
    if again.header("etag") == etag {
        assert_eq!(again.status, StatusCode::NOT_MODIFIED);
        assert!(again.body.is_empty());
    }
    let head = h.call(Method::HEAD, "/preview/s1.jpg", &[]).await;
    assert_eq!(head.status, StatusCode::OK);
    assert!(head.body.is_empty());
    assert_eq!(
        h.call(Method::POST, "/preview/s1.jpg", &[]).await.status,
        StatusCode::METHOD_NOT_ALLOWED
    );
    assert_eq!(
        h.get("/preview/nope.jpg").await.status,
        StatusCode::NOT_FOUND
    );

    // The API route serves the same picture (the cache), also conditionally.
    let api = h.get("/api/v1/streams/s1/preview.jpg").await;
    assert_eq!(api.status, StatusCode::OK);
    assert_eq!(api.header("content-type"), "image/jpeg");
    assert!(is_jpeg(&api.body));
    let etag = api.header("etag").to_owned();
    let cached = h
        .call(
            Method::GET,
            "/api/v1/streams/s1/preview.jpg",
            &[("if-none-match", &etag)],
        )
        .await;
    if cached.header("etag") == etag {
        assert_eq!(cached.status, StatusCode::NOT_MODIFIED);
    }

    // The row carries the state; the event names the new picture.
    let row = h
        .row_where("s1", |r| r["preview"]["state"] == "ready")
        .await;
    assert_eq!(row["preview"]["mode"], "enabled");
    assert!(row["preview"]["etag"].is_string());
    let mut event = None;
    let deadline = Instant::now() + Duration::from_secs(10);
    while event.is_none() && Instant::now() < deadline {
        let Ok(Some(Ok(WsMessage::Text(text)))) =
            tokio::time::timeout(Duration::from_secs(3), ws.next()).await
        else {
            continue;
        };
        if let Ok(ServerMessage::StreamPreview(e)) = serde_json::from_str(text.as_str()) {
            event = Some(e);
        }
    }
    let event = event.expect("a stream.preview event");
    assert_eq!(event.stream, "s1");
    assert!(event.etag.starts_with('"'));

    // The same stream keeps playing over HTTP-TS next to the preview.
    let status = h.get("/api/v1/streams/s1/status").await.json();
    let outputs = status["data"]["outputs"].as_array().unwrap();
    let pv = outputs.iter().find(|o| o["id"] == "pv").unwrap();
    assert_eq!(pv["state"], "running");
    assert_eq!(pv["target"], "/preview/s1.jpg");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn on_demand_makes_the_picture_on_the_first_request() {
    if !ffmpeg_present() {
        return;
    }
    let h = Harness::start(
        "ondemand",
        json!({}),
        &[stream(
            "s1",
            "mpeg2_mp2_spts.ts",
            &[preview(
                json!({ "mode": "on_demand", "cache_s": 5, "width": 240 }),
            )],
        )],
    )
    .await;
    // Nothing yet in the row: no picture was ever asked for.
    let r = h.wait_for_picture("/preview/s1.jpg").await;
    assert_eq!(jpeg_dimensions(&r.body).map(|d| d.0), Some(240));
    let row = h
        .row_where("s1", |r| r["preview"]["state"] == "ready")
        .await;
    assert_eq!(row["preview"]["mode"], "on_demand");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn without_ffmpeg_gammity_runs_and_previews_answer_503() {
    let h = Harness::start(
        "noffmpeg",
        json!({ "ffmpeg_path": "/nonexistent/ffmpeg" }),
        &[stream(
            "s1",
            "h264_aac_spts.ts",
            &[preview(json!({ "mode": "enabled" }))],
        )],
    )
    .await;
    let deadline = Instant::now() + Duration::from_secs(15);
    // The play route answers 503 preview_unavailable (plain text, code first).
    let r = loop {
        let r = h.get("/preview/s1.jpg").await;
        if r.text().starts_with("preview_unavailable") || Instant::now() > deadline {
            break r;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    };
    assert_eq!(r.status, StatusCode::SERVICE_UNAVAILABLE);
    assert!(r.text().starts_with("preview_unavailable"), "{}", r.text());
    // The API route answers with the JSON error of the envelope.
    let r = h.get("/api/v1/streams/s1/preview.jpg").await;
    assert_eq!(r.status, StatusCode::SERVICE_UNAVAILABLE);
    assert_eq!(r.json()["error"]["code"], "preview_unavailable");
    // The preview output reports `unavailable`; the stream and its other output run.
    let status = h.get("/api/v1/streams/s1/status").await.json();
    let outputs = status["data"]["outputs"].as_array().unwrap();
    let pv = outputs.iter().find(|o| o["id"] == "pv").unwrap();
    assert_eq!(pv["state"], "unavailable");
    let http = outputs.iter().find(|o| o["id"] == "http").unwrap();
    assert_eq!(http["state"], "running");
    let row = h
        .row_where("s1", |r| {
            r["preview"]["state"] == "unavailable" && r["status"] == "onair"
        })
        .await;
    assert_eq!(row["outputs_running"], 1, "only the HTTP-TS output runs");
    // `GET /system` says ffmpeg is not there.
    let system = h.get("/api/v1/system").await.json();
    assert_eq!(system["data"]["ffmpeg"], false);
    // And the stream itself is served over HTTP-TS.
    let play = h.call(Method::HEAD, "/play/s1", &[]).await;
    assert_eq!(play.status, StatusCode::OK);
    assert_eq!(play.header("content-type"), "video/mp2t");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn disabled_and_unconfigured_previews_are_404() {
    let h = Harness::start(
        "disabled",
        json!({}),
        &[
            stream(
                "off",
                "h264_aac_spts.ts",
                &[preview(json!({ "mode": "disabled" }))],
            ),
            stream("plain", "h264_aac_spts.ts", &[]),
        ],
    )
    .await;
    let deadline = Instant::now() + Duration::from_secs(15);
    let r = loop {
        let r = h.get("/preview/off.jpg").await;
        if r.text().starts_with("preview_disabled") || Instant::now() > deadline {
            break r;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    };
    assert_eq!(r.status, StatusCode::NOT_FOUND);
    assert!(r.text().starts_with("preview_disabled"), "{}", r.text());
    let r = h.get("/api/v1/streams/off/preview.jpg").await;
    assert_eq!(r.status, StatusCode::NOT_FOUND);
    assert_eq!(r.json()["error"]["code"], "preview_disabled");
    h.row_where("off", |r| r["preview"]["state"] == "disabled")
        .await;

    let r = h.get("/api/v1/streams/plain/preview.jpg").await;
    assert_eq!(r.status, StatusCode::NOT_FOUND);
    assert_eq!(r.json()["error"]["code"], "preview_not_configured");
    assert!(h.row("plain").await.get("preview").is_none());
    let r = h.get("/api/v1/streams/missing/preview.jpg").await;
    assert_eq!(r.status, StatusCode::NOT_FOUND);
    assert_eq!(r.json()["error"]["code"], "stream_not_found");
    // No preview output, no picture on the play route either.
    assert_eq!(
        h.get("/preview/plain.jpg").await.status,
        StatusCode::NOT_FOUND
    );
    assert!(h.api.previews().is_some());
}

#[test]
fn the_api_route_is_readable_by_observers() {
    use gammity_api::auth::roles::{Level, permits, required};
    use gammity_config::model::Role;
    let level = required(&Method::GET, "/streams/s1/preview.jpg");
    assert_eq!(level, Level::Read);
    assert!(permits(Role::Observer, level));
    assert!(permits(Role::Operator, level));
    assert!(!permits(Role::Stream, level));
    // The header the browser needs for conditional requests is fine for HEAD as well.
    assert_eq!(
        required(&Method::HEAD, "/streams/s1/preview.jpg"),
        Level::Read
    );
    let _ = header::ETAG;
}
