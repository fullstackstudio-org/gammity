//! The DVR recorder end to end (task 10.2): a stream with `dvr` records its outgoing TS into an
//! archive, the API shows state, ranges, bytes and the DVR metrics, a hot reload changes
//! retention and enables/disables the recorder without touching the other outputs, a rename
//! moves the archive and `DELETE /streams/{id}/dvr` is audited and for administrators only.

#![allow(clippy::unwrap_used, clippy::expect_used)]

mod common;

use std::net::SocketAddr;
use std::time::Duration;

use argon2::password_hash::PasswordHasher;
use argon2::{Algorithm, Argon2, Params, Version};
use axum::body::Body;
use axum::extract::ConnectInfo;
use axum::http::{Method, Request, StatusCode, header};
use common::{Reply, Server, fixture};
use http_body_util::BodyExt;
use serde_json::{Value, json};
use tower::ServiceExt;

fn hash(password: &str) -> String {
    let params = Params::new(8, 1, 1, None).unwrap();
    Argon2::new(Algorithm::Argon2id, Version::V0x13, params)
        .hash_password(password.as_bytes())
        .unwrap()
        .to_string()
}

struct Tokens {
    admin: String,
    operator: String,
}

#[allow(clippy::needless_pass_by_value)]
fn stream(id: &str, dvr: Value) -> Value {
    json!({
        "id": id,
        "inputs": [{ "type": "file", "id": "f", "path": fixture("h264_aac_spts.ts") }],
        "outputs": [{ "type": "http_ts", "id": "http" }],
        "dvr": dvr,
    })
}

fn config(streams: &[Value]) -> (String, Tokens) {
    let (admin, admin_hash) = gammity_api::auth::new_api_token().unwrap();
    let (operator, operator_hash) = gammity_api::auth::new_api_token().unwrap();
    let config = json!({
        "version": 1,
        "settings": { "dvr": { "dir": "dvr", "min_free_gb": 1 } },
        "users": [{ "name": "ann", "role": "admin", "password_hash": hash("correct horse") }],
        "api_tokens": [
            { "name": "root", "role": "admin", "token_hash": admin_hash },
            { "name": "ops", "role": "operator", "token_hash": operator_hash },
        ],
        "streams": streams,
    });
    (
        serde_json::to_string_pretty(&config).unwrap(),
        Tokens { admin, operator },
    )
}

async fn call(
    s: &Server,
    token: &str,
    method: Method,
    uri: &str,
    body: Option<Value>,
    revision: Option<String>,
) -> Reply {
    let mut builder = Request::builder()
        .method(method)
        .uri(uri)
        .header(header::AUTHORIZATION, format!("Bearer {token}"));
    if let Some(rev) = revision {
        builder = builder.header(header::IF_MATCH, rev);
    }
    let body = match body {
        Some(v) => {
            builder = builder.header(header::CONTENT_TYPE, "application/json");
            Body::from(v.to_string())
        }
        None => Body::empty(),
    };
    let mut request = builder.body(body).unwrap();
    let peer: SocketAddr = "192.0.2.10:50000".parse().unwrap();
    request.extensions_mut().insert(ConnectInfo(peer));
    let response = s.app.clone().oneshot(request).await.unwrap();
    let status = response.status();
    let headers = response.headers().clone();
    let bytes = response.into_body().collect().await.unwrap().to_bytes();
    Reply {
        status,
        headers,
        text: String::from_utf8_lossy(&bytes).into_owned(),
    }
}

/// The row of a stream in `GET /streams`.
async fn row(s: &Server, t: &Tokens, id: &str) -> Value {
    let r = call(s, &t.operator, Method::GET, "/api/v1/streams", None, None).await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text);
    r.json()["data"]
        .as_array()
        .and_then(|rows| rows.iter().find(|r| r["id"] == id).cloned())
        .unwrap_or(Value::Null)
}

async fn dvr(s: &Server, t: &Tokens, id: &str) -> Value {
    let r = call(
        s,
        &t.operator,
        Method::GET,
        &format!("/api/v1/streams/{id}/dvr"),
        None,
        None,
    )
    .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text);
    r.json()["data"].clone()
}

async fn wait_dvr(s: &Server, t: &Tokens, id: &str, what: &str, f: impl Fn(&Value) -> bool) {
    let deadline = std::time::Instant::now() + Duration::from_secs(40);
    loop {
        let info = dvr(s, t, id).await;
        if f(&info) {
            return;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "timed out waiting for {what}: {info}"
        );
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_stream_records_and_the_api_shows_it() {
    let (text, t) = config(&[stream("ch1", json!({ "retention_h": 24, "segment_s": 1 }))]);
    let s = Server::start("dvr-record", &text).await;
    wait_dvr(&s, &t, "ch1", "a few seconds of archive", |i| {
        i["state"] == "recording" && i["seconds"].as_f64().unwrap_or(0.0) >= 3.0
    })
    .await;
    let info = dvr(&s, &t, "ch1").await;
    assert_eq!(info["configured"], true);
    assert_eq!(info["enabled"], true);
    assert_eq!(info["retention_h"], 24);
    assert_eq!(info["segment_s"], 1);
    assert_eq!(info["dropped_segments"], 0);
    assert!(info["bytes"].as_u64().unwrap() > 0);
    let ranges = info["ranges"].as_array().unwrap();
    assert_eq!(ranges.len(), 1, "{info}");
    assert!(ranges[0]["to_ms"].as_i64().unwrap() > ranges[0]["from_ms"].as_i64().unwrap());
    assert_eq!(info["from_ms"], ranges[0]["from_ms"]);

    // The archive on disk lives where the settings say.
    let day = std::fs::read_dir(s.dir.join("dvr").join("ch1"))
        .unwrap()
        .filter_map(Result::ok)
        .any(|e| e.file_type().is_ok_and(|t| t.is_dir()));
    assert!(day, "a day directory exists");

    // GET /dvr lists it with the disk.
    let r = call(&s, &t.operator, Method::GET, "/api/v1/dvr", None, None).await;
    assert_eq!(r.status, StatusCode::OK);
    let overview = &r.json()["data"];
    assert_eq!(overview["running"], true);
    assert_eq!(overview["on_full"], "delete_oldest");
    assert_eq!(overview["min_free_bytes"], 1u64 << 30);
    let archive = overview["archives"]
        .as_array()
        .unwrap()
        .iter()
        .find(|a| a["stream"] == "ch1")
        .unwrap();
    assert_eq!(archive["configured"], true);
    assert_eq!(archive["state"], "recording");
    assert!(overview["total_bytes"].as_u64().unwrap() >= archive["bytes"].as_u64().unwrap());

    // The row, the status and the metrics carry it.
    let row = row(&s, &t, "ch1").await;
    assert_eq!(row["dvr"]["state"], "recording");
    assert!(row["dvr"]["from_ms"].as_i64().unwrap() > 0);
    // The recorder is not one of the configured outputs.
    assert_eq!(row["outputs_total"], 1);
    let r = call(
        &s,
        &t.operator,
        Method::GET,
        "/api/v1/streams/ch1/status",
        None,
        None,
    )
    .await;
    let status = &r.json()["data"];
    assert_eq!(status["dvr"]["state"], "recording");
    assert!(status["dvr"]["bytes"].as_u64().unwrap() > 0);
    assert_eq!(status["dvr"]["dropped_segments"], 0);
    assert_eq!(status["outputs"].as_array().unwrap().len(), 1);
    let metrics = gammity_api::metrics::render(&s.api).await;
    for needle in [
        "gammity_dvr_bytes{stream=\"ch1\"}",
        "gammity_dvr_seconds{stream=\"ch1\"}",
        "gammity_dvr_dropped_segments_total{stream=\"ch1\"} 0",
        "gammity_dvr_state{stream=\"ch1\",state=\"recording\"} 1",
        "gammity_dvr_state{stream=\"ch1\",state=\"disk_full\"} 0",
    ] {
        assert!(metrics.contains(needle), "missing {needle}\n{metrics}");
    }

    // Unknown streams have no archive.
    let r = call(
        &s,
        &t.operator,
        Method::GET,
        "/api/v1/streams/nope/dvr",
        None,
        None,
    )
    .await;
    assert_eq!(r.status, StatusCode::NOT_FOUND);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn hot_reload_changes_the_recorder_alone() {
    let (text, t) = config(&[stream("ch1", json!({ "retention_h": 24, "segment_s": 1 }))]);
    let s = Server::start("dvr-reload", &text).await;
    wait_dvr(&s, &t, "ch1", "recording", |i| {
        i["state"] == "recording" && i["seconds"].as_f64().unwrap_or(0.0) >= 2.0
    })
    .await;
    // An HTTP-TS client is connected; it must not notice any of the changes.
    let (_, mut client) = s.open_stream("/play/ch1.ts", 188).await;
    let restarts_before = row(&s, &t, "ch1").await["restarts"].clone();
    let edit = |dvr: Value| {
        let mut c: Value = serde_json::from_str(&text).unwrap();
        c["streams"][0]["dvr"] = dvr;
        s.write_config(&serde_json::to_string_pretty(&c).unwrap());
    };

    // Retention changes: the recorder restarts alone and keeps recording.
    edit(json!({ "retention_h": 48, "segment_s": 1 }));
    wait_dvr(&s, &t, "ch1", "the new retention", |i| {
        i["retention_h"] == 48
    })
    .await;
    wait_dvr(&s, &t, "ch1", "recording again", |i| {
        i["state"] == "recording"
    })
    .await;

    // Disabled: no recorder, the data stays.
    let bytes = dvr(&s, &t, "ch1").await["bytes"].as_u64().unwrap();
    edit(json!({ "enabled": false, "retention_h": 48, "segment_s": 1 }));
    wait_dvr(&s, &t, "ch1", "disabled", |i| i["state"] == "disabled").await;
    let info = dvr(&s, &t, "ch1").await;
    assert_eq!(info["enabled"], false);
    assert!(info["bytes"].as_u64().unwrap() >= bytes);
    // The table rows refresh once a second.
    let deadline = std::time::Instant::now() + Duration::from_secs(10);
    while row(&s, &t, "ch1").await["dvr"]["state"] != "disabled" {
        assert!(
            std::time::Instant::now() < deadline,
            "the row never showed disabled"
        );
        tokio::time::sleep(Duration::from_millis(200)).await;
    }

    // Enabled again: a new extent, same archive.
    edit(json!({ "retention_h": 48, "segment_s": 1 }));
    wait_dvr(&s, &t, "ch1", "recording again", |i| {
        i["state"] == "recording"
    })
    .await;

    // The stream and its other output carried on throughout.
    assert_eq!(row(&s, &t, "ch1").await["restarts"], restarts_before);
    assert_eq!(row(&s, &t, "ch1").await["status"], "onair");
    let mut buf = [0u8; 1880];
    tokio::io::AsyncReadExt::read_exact(&mut client, &mut buf)
        .await
        .unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn deleting_is_for_administrators_and_audited() {
    let (text, t) = config(&[stream("ch1", json!({ "retention_h": 24, "segment_s": 1 }))]);
    let s = Server::start("dvr-delete", &text).await;
    wait_dvr(&s, &t, "ch1", "recording", |i| {
        i["state"] == "recording" && i["seconds"].as_f64().unwrap_or(0.0) >= 2.0
    })
    .await;
    let uri = "/api/v1/streams/ch1/dvr?before=4102444800";
    let r = call(
        &s,
        &t.operator,
        Method::DELETE,
        uri,
        None,
        Some(s.revision()),
    )
    .await;
    assert_eq!(r.status, StatusCode::FORBIDDEN, "{}", r.text);
    let r = call(
        &s,
        &t.admin,
        Method::DELETE,
        "/api/v1/streams/ch1/dvr",
        None,
        Some(s.revision()),
    )
    .await;
    assert_eq!(r.status, StatusCode::BAD_REQUEST, "before is required");
    let r = call(&s, &t.admin, Method::DELETE, uri, None, Some(s.revision())).await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text);
    // The extent being written stays, so nothing closed was there to delete.
    assert!(r.json()["data"]["extents"].is_u64());
    let r = call(
        &s,
        &t.admin,
        Method::DELETE,
        "/api/v1/streams/nope/dvr?before=4102444800",
        None,
        Some(s.revision()),
    )
    .await;
    assert_eq!(r.status, StatusCode::NOT_FOUND);

    s.api.audit().flush().await;
    let r = call(
        &s,
        &t.admin,
        Method::GET,
        "/api/v1/audit?limit=100",
        None,
        None,
    )
    .await;
    let records = r.json()["data"]["records"].as_array().unwrap().clone();
    let record = records
        .iter()
        .find(|r| r["action"] == "dvr.delete" && r["result"] == "ok")
        .unwrap_or_else(|| panic!("no dvr.delete record: {records:?}"));
    assert_eq!(record["target"], "ch1");
    assert_eq!(record["actor_name"], "root");
    assert!(record["detail"]["before_ms"].is_i64(), "{record}");
    assert!(record["detail"]["extents"].is_u64(), "{record}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn renaming_a_stream_moves_its_archive() {
    let (text, t) = config(&[stream("old", json!({ "retention_h": 24, "segment_s": 1 }))]);
    let s = Server::start("dvr-rename", &text).await;
    wait_dvr(&s, &t, "old", "recording", |i| {
        i["state"] == "recording" && i["seconds"].as_f64().unwrap_or(0.0) >= 3.0
    })
    .await;
    let before = dvr(&s, &t, "old").await["from_ms"].as_i64().unwrap();
    let r = call(
        &s,
        &t.admin,
        Method::POST,
        "/api/v1/streams/old/rename",
        Some(json!({ "id": "new" })),
        Some(s.revision()),
    )
    .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text);
    wait_dvr(&s, &t, "new", "recording under the new id", |i| {
        i["state"] == "recording"
    })
    .await;
    // The data came along: the archive starts where the old one started.
    let after = dvr(&s, &t, "new").await["from_ms"].as_i64().unwrap();
    assert_eq!(after, before);
    assert!(!s.dir.join("dvr").join("old").exists());
    assert!(s.dir.join("dvr").join("new").is_dir());
    let r = call(
        &s,
        &t.operator,
        Method::GET,
        "/api/v1/streams/old/dvr",
        None,
        None,
    )
    .await;
    assert_eq!(r.status, StatusCode::NOT_FOUND);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn archives_of_removed_streams_stay_and_are_listed() {
    let (text, t) = config(&[
        stream("keep", json!({ "retention_h": 24, "segment_s": 1 })),
        stream("gone", json!({ "retention_h": 24, "segment_s": 1 })),
    ]);
    let s = Server::start("dvr-removed", &text).await;
    wait_dvr(&s, &t, "gone", "recording", |i| {
        i["state"] == "recording" && i["seconds"].as_f64().unwrap_or(0.0) >= 2.0
    })
    .await;
    let r = call(
        &s,
        &t.admin,
        Method::DELETE,
        "/api/v1/streams/gone",
        None,
        Some(s.revision()),
    )
    .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text);
    // The stream is gone, the archive is not: it shows in GET /dvr as unconfigured and
    // can still be read and trimmed.
    let deadline = std::time::Instant::now() + Duration::from_secs(20);
    loop {
        let r = call(&s, &t.operator, Method::GET, "/api/v1/dvr", None, None).await;
        let archives = r.json()["data"]["archives"].as_array().unwrap().clone();
        if let Some(a) = archives.iter().find(|a| a["stream"] == "gone")
            && a["configured"] == false
            && a["state"] == "disabled"
        {
            assert!(a["bytes"].as_u64().unwrap() > 0);
            break;
        }
        assert!(std::time::Instant::now() < deadline, "{archives:?}");
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
    let info = dvr(&s, &t, "gone").await;
    assert_eq!(info["configured"], false);
    assert_eq!(info["state"], "disabled");
    assert!(!info["ranges"].as_array().unwrap().is_empty());
}
