//! EPG end to end: config file -> config store -> EPG manager -> API.
//!
//! A local XMLTV file is loaded as a source; the test reads the source status, the channel
//! list and now/next over the REST API, then edits the config file (an `id_map`) and checks
//! that the store follows without a restart.

#![allow(clippy::unwrap_used, clippy::expect_used)]

mod test_auth;

use std::net::SocketAddr;
use std::path::PathBuf;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use axum::body::Body;
use axum::extract::ConnectInfo;
use axum::http::{Method, Request, StatusCode};
use gammity::epg;
use gammity_api::{ApiState, LogBuffer, Roles, router_with_api};
use gammity_config::{ConfigEvent, ConfigStore};
use gammity_core::{RuntimeRegistry, SessionRegistry, TaskTracker};
use http_body_util::BodyExt;
use serde_json::Value;
use tokio_util::sync::CancellationToken;
use tower::ServiceExt;

fn temp_dir(tag: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("gammity-epg-api-{tag}-{}", std::process::id()));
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

/// `YYYYMMDDHHMMSS +0000` without a date library: civil-from-days (Howard Hinnant).
fn xmltv_time(unix: i64) -> String {
    let days = unix.div_euclid(86_400);
    let secs = unix.rem_euclid(86_400);
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = yoe + era * 400 + i64::from(m <= 2);
    format!(
        "{y:04}{m:02}{d:02}{:02}{:02}{:02} +0000",
        secs / 3600,
        secs % 3600 / 60,
        secs % 60
    )
}

fn guide() -> String {
    let n = now();
    format!(
        r#"<tv>
  <channel id="npo1.nl"><display-name lang="nl">NPO 1</display-name></channel>
  <channel id="other.nl"><display-name>Other &amp; Co</display-name></channel>
  <programme start="{}" stop="{}" channel="npo1.nl"><title lang="nl">Journaal</title><desc lang="nl">Het nieuws</desc></programme>
  <programme start="{}" stop="{}" channel="npo1.nl"><title lang="nl">Film</title></programme>
  <programme start="{}" stop="{}" channel="other.nl"><title>Not used</title></programme>
</tv>"#,
        xmltv_time(n - 1800),
        xmltv_time(n + 1800),
        xmltv_time(n + 1800),
        xmltv_time(n + 7200),
        xmltv_time(n - 1800),
        xmltv_time(n + 1800),
    )
}

fn config_text(xml_path: &std::path::Path, id_map: &str) -> String {
    test_auth::with_token(&format!(
        r#"{{
  "version": 1,
  "epg": {{
    "sources": [{{ "id": "guide", "path": "{}", "id_map": {id_map} }}]
  }},
  "streams": [{{
    "id": "one",
    "inputs": [{{ "id": "i", "type": "udp", "address": "239.255.0.1" }}],
    "epg": {{ "source": "guide", "channel": "{}" }}
  }}]
}}
"#,
        xml_path.display(),
        if id_map.contains("npo1.nl") {
            "een"
        } else {
            "npo1.nl"
        }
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
    async fn start(tag: &str, id_map: &str) -> Self {
        let dir = temp_dir(tag);
        let xml = dir.join("guide.xml");
        std::fs::write(&xml, guide()).unwrap();
        let config_path = dir.join("gammity.json");
        std::fs::write(&config_path, config_text(&xml, id_map)).unwrap();
        let store = ConfigStore::open(&config_path).expect("open config");
        let tracker = TaskTracker::new();
        let cancel = CancellationToken::new();
        let sources = gammity_core::SourceRegistry::new(tracker.clone());
        let runtime = RuntimeRegistry::new(
            gammity_core::Supervisor::new(
                sources.clone(),
                gammity_core::SupervisorConfig::default(),
            )
            .view(),
            SessionRegistry::new(),
        );
        let (api, _commands) = ApiState::new(
            runtime.clone(),
            store.clone(),
            LogBuffer::new(100),
            cancel.child_token(),
        );
        let manager = epg::start(&tracker, &cancel, &sources, &runtime);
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
        let app = router_with_api(Roles::ALL, None, Some(api));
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

    async fn call(&self, method: Method, uri: &str) -> (StatusCode, Value) {
        let mut request = Request::builder()
            .method(method)
            .uri(uri)
            .header("authorization", test_auth::BEARER)
            .body(Body::empty())
            .unwrap();
        let peer: SocketAddr = "127.0.0.1:50000".parse().unwrap();
        request.extensions_mut().insert(ConnectInfo(peer));
        let response = self.app.clone().oneshot(request).await.unwrap();
        let status = response.status();
        let bytes = response.into_body().collect().await.unwrap().to_bytes();
        (
            status,
            serde_json::from_slice(&bytes).unwrap_or(Value::Null),
        )
    }

    async fn get(&self, uri: &str) -> (StatusCode, Value) {
        self.call(Method::GET, uri).await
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
}

impl Drop for Harness {
    fn drop(&mut self) {
        self.cancel.cancel();
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn sources_channels_and_now_next_over_the_api() {
    let h = Harness::start("read", "{}").await;
    h.wait_until("the source to load", async |h| {
        let (_, body) = h.get("/api/v1/epg/sources").await;
        body["data"][0]["loads"] == 1
    })
    .await;

    let (status, body) = h.get("/api/v1/epg/sources").await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["ok"], true);
    let source = &body["data"][0];
    assert_eq!(source["id"], "guide");
    assert_eq!(source["kind"], "xmltv");
    assert_eq!(source["state"], "ok");
    assert_eq!(source["channels"], 2);
    // Only the channel the stream uses keeps programmes.
    assert_eq!(source["events"], 2);
    assert!(source["last_success"].is_string());
    assert!(source.get("last_error").is_none());

    let (status, body) = h.get("/api/v1/epg/channels?source=guide").await;
    assert_eq!(status, StatusCode::OK);
    let channels = body["data"].as_array().unwrap();
    let ids: Vec<_> = channels.iter().map(|c| c["id"].as_str().unwrap()).collect();
    assert_eq!(ids, vec!["npo1.nl", "other.nl"]);
    assert_eq!(channels[0]["names"][0]["text"], "NPO 1");
    assert_eq!(channels[0]["names"][0]["lang"], "nl");
    assert_eq!(channels[0]["events"], 2);
    assert_eq!(channels[1]["events"], 0);
    assert_eq!(channels[1]["names"][0]["text"], "Other & Co");

    // Search and the unfiltered list.
    let (_, body) = h.get("/api/v1/epg/channels?q=npo").await;
    assert_eq!(body["data"].as_array().unwrap().len(), 1);
    let (_, body) = h.get("/api/v1/epg/channels").await;
    assert_eq!(body["data"].as_array().unwrap().len(), 2);
    let (status, body) = h.get("/api/v1/epg/channels?source=nope").await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert_eq!(body["error"]["code"], "epg_source_not_found");

    let (status, body) = h.get("/api/v1/epg/channels/npo1.nl/now").await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["data"]["source"], "guide");
    assert_eq!(body["data"]["now"]["titles"][0]["text"], "Journaal");
    assert_eq!(body["data"]["now"]["descs"][0]["text"], "Het nieuws");
    assert_eq!(body["data"]["next"]["titles"][0]["text"], "Film");
    assert!(
        body["data"]["now"]["start"]
            .as_str()
            .unwrap()
            .ends_with('Z')
    );
    let (status, _) = h.get("/api/v1/epg/channels/npo1.nl/now?source=guide").await;
    assert_eq!(status, StatusCode::OK);
    let (status, body) = h.get("/api/v1/epg/channels/missing/now").await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert_eq!(body["error"]["code"], "epg_channel_not_found");

    // A manual refresh is accepted for a source, rejected for an unknown one.
    let (status, body) = h
        .call(Method::POST, "/api/v1/epg/sources/guide/refresh")
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let (status, _) = h
        .call(Method::POST, "/api/v1/epg/sources/nope/refresh")
        .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
}

#[tokio::test(flavor = "multi_thread")]
async fn editing_an_id_map_in_the_config_renames_channels_without_a_restart() {
    let h = Harness::start("idmap", "{}").await;
    h.wait_until("the source to load", async |h| {
        h.get("/api/v1/epg/sources").await.1["data"][0]["loads"] == 1
    })
    .await;

    // Rename npo1.nl to `een`; the stream (which uses `een` after the edit) now has data.
    let xml = h.dir.join("guide.xml");
    std::fs::write(&h.config_path, config_text(&xml, r#"{ "npo1.nl": "een" }"#)).unwrap();
    let outcome = h.store.reload();
    assert!(
        matches!(outcome, gammity_config::ReloadOutcome::Changed { .. }),
        "{outcome:?}"
    );
    h.wait_until("the renamed channel", async |h| {
        let (_, body) = h.get("/api/v1/epg/channels?source=guide").await;
        let ids: Vec<_> = body["data"]
            .as_array()
            .map(|a| {
                a.iter()
                    .map(|c| c["id"].as_str().unwrap().to_owned())
                    .collect()
            })
            .unwrap_or_default();
        ids == vec!["een".to_owned(), "other.nl".to_owned()]
    })
    .await;
    let (status, body) = h.get("/api/v1/epg/channels/een/now").await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["data"]["now"]["titles"][0]["text"], "Journaal");
    let (status, _) = h.get("/api/v1/epg/channels/npo1.nl/now").await;
    assert_eq!(status, StatusCode::NOT_FOUND);
}
