//! XMLTV exports end to end inside one process: config file -> config store -> EPG manager
//! -> play router (`/epg/{id}.xml`, `.xml.gz`), the API routes and the file on disk.
//!
//! Checks that file and URL give the same document, the conditional-request headers, the
//! access gate (a signed token for the stream name `epg`), the API route for logged-in users
//! and that editing an `id_map` in the config file changes the export without restarting
//! the source.

#![allow(clippy::unwrap_used, clippy::expect_used)]

mod test_auth;

use std::io::Read;
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use axum::body::Body;
use axum::extract::ConnectInfo;
use axum::http::{HeaderMap, Method, Request, StatusCode, header};
use gammity::engine::Engine;
use gammity::epg;
use gammity_api::{ApiState, LogBuffer, PlayState, PolicyDecider, Roles, router_with_api};
use gammity_config::{ConfigEvent, ConfigStore};
use http_body_util::BodyExt;
use serde_json::Value;
use tokio_util::sync::CancellationToken;
use tokio_util::task::TaskTracker;
use tower::ServiceExt;

fn temp_dir(tag: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("gammity-epg-export-{tag}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("dir");
    dir
}

fn now() -> i64 {
    i64::try_from(
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_secs(),
    )
    .unwrap()
}

/// `YYYYMMDDHHMMSS +0000` through the exporter's own formatter.
fn xmltv_time(unix: i64) -> String {
    gammity_epg::xmltv_write::format_time(unix)
}

fn guide() -> String {
    let n = now();
    format!(
        r#"<tv>
  <channel id="npo1.nl"><display-name lang="nl">NPO 1</display-name></channel>
  <channel id="other.nl"><display-name>Other &amp; Co</display-name></channel>
  <programme start="{}" stop="{}" channel="npo1.nl"><title lang="nl">Journaal</title></programme>
  <programme start="{}" stop="{}" channel="other.nl"><title>Elsewhere</title></programme>
</tv>"#,
        xmltv_time(n - 1800),
        xmltv_time(n + 1800),
        xmltv_time(n - 1800),
        xmltv_time(n + 1800),
    )
}

const TOKEN: &str = "export-test-token";

fn config_text(dir: &Path, id_map: &str) -> String {
    test_auth::with_token(&format!(
        r#"{{
  "version": 1,
  "auth": {{ "backends": [{{ "type": "static", "id": "list", "tokens": [{{ "token": "{TOKEN}" }}] }}],
             "play": {{ "backend": "list" }} }},
  "epg": {{
    "sources": [{{ "id": "guide", "path": "{xml}" }}],
    "exports": [
      {{ "id": "pub", "http": true, "write_interval_s": 1, "file": "{file}", "id_map": {id_map} }},
      {{ "id": "private", "write_interval_s": 1 }}
    ]
  }}
}}
"#,
        xml = dir.join("guide.xml").display(),
        file = dir.join("out").join("pub.xml").display(),
    ))
}

struct Harness {
    dir: PathBuf,
    config_path: PathBuf,
    store: ConfigStore,
    app: axum::Router,
    cancel: CancellationToken,
    _watcher: gammity_config::ConfigWatcher,
}

impl Harness {
    async fn start(tag: &str) -> Self {
        let dir = temp_dir(tag);
        std::fs::write(dir.join("guide.xml"), guide()).unwrap();
        let config_path = dir.join("gammity.json");
        std::fs::write(&config_path, config_text(&dir, "{}")).unwrap();
        let store = ConfigStore::open(&config_path).expect("open config");
        let tracker = TaskTracker::new();
        let cancel = CancellationToken::new();
        let engine = Engine::new(store.boot_settings(), tracker.clone());
        engine
            .play()
            .sessions()
            .access()
            .set(Arc::new(PolicyDecider::new(store.clone())));
        let (api, _commands) = ApiState::new(
            engine.runtime().clone(),
            store.clone(),
            LogBuffer::new(100),
            cancel.child_token(),
        );
        let manager = epg::start(&tracker, &cancel, engine.sources(), engine.runtime());
        let play = PlayState::new(engine.play().clone(), engine.view())
            .with_auth(api.auth().clone())
            .with_exports(manager.exports().clone());
        let api = api.with_epg(manager.clone());
        api.start();
        let mut events = store.subscribe();
        epg::apply(&manager, &store.config());
        let loop_store = store.clone();
        let loop_cancel = cancel.clone();
        tokio::spawn(async move {
            loop {
                tokio::select! {
                    () = loop_cancel.cancelled() => break,
                    event = events.recv() => {
                        if matches!(event, Ok(ConfigEvent::Changed { .. }) | Err(_)) {
                            epg::apply(&manager, &loop_store.config());
                        }
                    }
                }
            }
        });
        let app = router_with_api(Roles::ALL, Some(play), Some(api));
        let watcher = store.watch().expect("watch");
        Self {
            dir,
            config_path,
            store,
            app,
            cancel,
            _watcher: watcher,
        }
    }

    async fn request(
        &self,
        method: Method,
        uri: &str,
        headers: &[(&str, &str)],
    ) -> (StatusCode, HeaderMap, Vec<u8>) {
        let mut builder = Request::builder().method(method).uri(uri);
        for (k, v) in headers {
            builder = builder.header(*k, *v);
        }
        if test_auth::wants_token(uri, headers) {
            builder = builder.header("authorization", test_auth::BEARER);
        }
        let mut request = builder.body(Body::empty()).unwrap();
        let peer: SocketAddr = "127.0.0.1:50000".parse().unwrap();
        request.extensions_mut().insert(ConnectInfo(peer));
        let response = self.app.clone().oneshot(request).await.unwrap();
        let status = response.status();
        let headers = response.headers().clone();
        let body = response.into_body().collect().await.unwrap().to_bytes();
        (status, headers, body.to_vec())
    }

    async fn get(&self, uri: &str) -> (StatusCode, HeaderMap, Vec<u8>) {
        self.request(Method::GET, uri, &[]).await
    }

    fn token(&self) -> String {
        format!("token={TOKEN}")
    }

    async fn wait_until(&self, what: &str, mut f: impl AsyncFnMut(&Self) -> bool) {
        let deadline = Instant::now() + Duration::from_secs(15);
        while Instant::now() < deadline {
            if f(self).await {
                return;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        panic!("timed out waiting for: {what}");
    }

    async fn json(&self, uri: &str) -> Value {
        let (status, _, body) = self.get(uri).await;
        assert_eq!(status, StatusCode::OK, "{uri}");
        serde_json::from_slice(&body).unwrap()
    }
}

impl Drop for Harness {
    fn drop(&mut self) {
        self.cancel.cancel();
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

fn gunzip(bytes: &[u8]) -> Vec<u8> {
    let mut out = Vec::new();
    flate2::read::GzDecoder::new(bytes)
        .read_to_end(&mut out)
        .unwrap();
    out
}

#[tokio::test(flavor = "multi_thread")]
async fn export_is_served_with_validators_behind_the_play_gate_and_equals_the_file() {
    let h = Harness::start("serve").await;
    h.wait_until("the export file", async |h| {
        h.dir.join("out/pub.xml").exists()
    })
    .await;
    h.wait_until("a finished export", async |h| {
        let body = h.json("/api/v1/epg/exports").await;
        body["data"][0]["state"] == "ok" && body["data"][0]["channels"] == 2
    })
    .await;

    // The gate (auth.play names a static backend) refuses a plain request, and lets a
    // whitelisted token through.
    let (status, _, _) = h.get("/epg/pub.xml").await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    let (status, _, _) = h.get("/epg/pub.xml.gz?token=bad").await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    let url = format!("/epg/pub.xml?{}", h.token());
    let (status, headers, body) = h.get(&url).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        headers[header::CONTENT_TYPE],
        "application/xml; charset=utf-8"
    );
    assert_eq!(headers[header::CONTENT_LENGTH], body.len().to_string());
    // File and URL give the same content.
    assert_eq!(body, std::fs::read(h.dir.join("out/pub.xml")).unwrap());
    let xml = String::from_utf8(body.clone()).unwrap();
    assert!(xml.contains("<channel id=\"npo1.nl\">") && xml.contains("Journaal"));

    // The gzip form is the same document.
    let gz_url = format!("/epg/pub.xml.gz?{}", h.token());
    let (status, gz_headers, gz) = h.get(&gz_url).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(gz_headers[header::CONTENT_TYPE], "application/gzip");
    assert_eq!(gunzip(&gz), body);

    // ETag / Last-Modified and 304.
    let etag = headers[header::ETAG].to_str().unwrap().to_owned();
    assert_ne!(etag, gz_headers[header::ETAG].to_str().unwrap());
    let modified = headers[header::LAST_MODIFIED].to_str().unwrap().to_owned();
    assert!(modified.ends_with("GMT"));
    let (status, headers304, body304) = h
        .request(Method::GET, &url, &[("if-none-match", &etag)])
        .await;
    assert_eq!(status, StatusCode::NOT_MODIFIED);
    assert!(body304.is_empty());
    assert_eq!(headers304[header::ETAG].to_str().unwrap(), etag);
    let (status, _, _) = h
        .request(Method::GET, &url, &[("if-modified-since", &modified)])
        .await;
    assert_eq!(status, StatusCode::NOT_MODIFIED);
    let (status, _, _) = h
        .request(Method::GET, &url, &[("if-none-match", "\"other\"")])
        .await;
    assert_eq!(status, StatusCode::OK);
    // HEAD: headers only.
    let (status, head_headers, head_body) = h.request(Method::HEAD, &url, &[]).await;
    assert_eq!(status, StatusCode::OK);
    assert!(head_body.is_empty());
    assert_eq!(head_headers[header::CONTENT_LENGTH], body.len().to_string());
    let (status, _, _) = h.request(Method::POST, &url, &[]).await;
    assert_eq!(status, StatusCode::METHOD_NOT_ALLOWED);

    // An export without `http` and an unknown one are not public; `/epg` itself is the UI.
    let (status, _, _) = h.get(&format!("/epg/private.xml?{}", h.token())).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    let (status, _, _) = h.get("/epg/nope.xml").await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    let (status, headers, _) = h.get("/epg").await;
    assert_eq!(status, StatusCode::OK);
    assert!(
        headers[header::CONTENT_TYPE]
            .to_str()
            .unwrap()
            .starts_with("text/html")
    );

    // The API serves every export to a logged-in client (here: the localhost
    // administrator), public or not, without the play gate.
    let (status, headers, api_body) = h.get("/api/v1/epg/exports/pub.xml").await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(headers[header::ETAG].to_str().unwrap(), etag);
    assert_eq!(api_body, body);
    let (status, _, private) = h.get("/api/v1/epg/exports/private.xml").await;
    assert_eq!(status, StatusCode::OK);
    assert!(String::from_utf8(private).unwrap().contains("npo1.nl"));
    let (status, _, _) = h.get("/api/v1/epg/exports/nope.xml").await;
    assert_eq!(status, StatusCode::NOT_FOUND);

    // The status lists both with their URLs.
    let list = h.json("/api/v1/epg/exports").await;
    let pub_export = &list["data"][0];
    assert_eq!(pub_export["id"], "pub");
    assert_eq!(pub_export["url_xml"], "/epg/pub.xml");
    assert_eq!(pub_export["url_gz"], "/epg/pub.xml.gz");
    assert_eq!(pub_export["channels"], 2);
    assert_eq!(pub_export["programmes"], 2);
    assert_eq!(pub_export["bytes"], body.len());
    assert_eq!(pub_export["etag"], etag.trim_matches('"'));
    assert!(pub_export["last_write"].is_string());
    assert_eq!(list["data"][1]["id"], "private");
    assert!(list["data"][1].get("url_xml").is_none());
}

#[tokio::test(flavor = "multi_thread")]
async fn editing_the_export_id_map_in_the_config_changes_url_and_file_without_a_source_reload() {
    let h = Harness::start("hot").await;
    h.wait_until("the first export", async |h| {
        let body = h.json("/api/v1/epg/exports").await;
        body["data"][0]["state"] == "ok" && body["data"][0]["writes"] == 1
    })
    .await;
    let loads = h.json("/api/v1/epg/sources").await["data"][0]["loads"].clone();
    let before = std::fs::read_to_string(h.dir.join("out/pub.xml")).unwrap();
    assert!(before.contains("<channel id=\"npo1.nl\">"));

    std::fs::write(
        &h.config_path,
        config_text(&h.dir, r#"{ "npo1.nl": "een.nl" }"#),
    )
    .unwrap();
    let outcome = h.store.reload();
    assert!(
        matches!(outcome, gammity_config::ReloadOutcome::Changed { .. }),
        "{outcome:?}"
    );
    h.wait_until("the renamed channel in the file", async |h| {
        std::fs::read_to_string(h.dir.join("out/pub.xml"))
            .is_ok_and(|x| x.contains("<channel id=\"een.nl\">"))
    })
    .await;
    let after = std::fs::read_to_string(h.dir.join("out/pub.xml")).unwrap();
    // Renamed in the channel and in the programme.
    assert!(after.contains("channel=\"een.nl\"") && !after.contains("npo1.nl"));
    // The URL serves the same document, from the same source load.
    let url = format!("/epg/pub.xml?{}", h.token());
    h.wait_until("the URL to follow", async |h| {
        let (_, _, body) = h.get(&url).await;
        body == after.as_bytes()
    })
    .await;
    assert_eq!(
        h.json("/api/v1/epg/sources").await["data"][0]["loads"],
        loads
    );
}
