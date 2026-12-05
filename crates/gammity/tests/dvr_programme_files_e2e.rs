//! DVR programmes end to end: two streams record the same file input while the EPG manager
//! loads an XMLTV file with programmes of a few seconds. The programmes list offers each
//! recorded programme as TS and MP4, `programme-{unix}.mp4` redirects to the MP4 download, and
//! the programme writer turns every finished programme into a file of its own (TS for one
//! stream, MP4 in a directory of its own for the other) with a `record.done` event of unit
//! `programme` per file. A second pass writes nothing again.
//!
//! The writer is run directly with a clock a little ahead, so the test does not wait for the
//! grace minute. It records for about 25 seconds, so it is in the slow set of
//! `.config/nextest.toml`.

#![allow(clippy::unwrap_used, clippy::expect_used)]

mod common;

use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use std::net::SocketAddr;

use axum::body::Body;
use axum::extract::{ConnectInfo, Path, State};
use axum::http::{Method, Request, StatusCode};
use common::{Server, fixture};
use gammity_api::dvr_programme_files::Writer;
use http_body_util::BodyExt;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use tower::ServiceExt;

fn now() -> i64 {
    i64::try_from(
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_secs(),
    )
    .unwrap()
}

/// The civil date of days since 1970-01-01 (Howard Hinnant).
fn civil(days: i64) -> (i64, i64, i64) {
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    (yoe + era * 400 + i64::from(m <= 2), m, d)
}

fn hms(unix: i64) -> (i64, i64, i64) {
    let secs = unix.rem_euclid(86_400);
    (secs / 3600, secs % 3600 / 60, secs % 60)
}

fn xmltv_time(unix: i64) -> String {
    let (y, m, d) = civil(unix.div_euclid(86_400));
    let (h, mi, s) = hms(unix);
    format!("{y:04}{m:02}{d:02}{h:02}{mi:02}{s:02} +0000")
}

/// `<YYYY-MM-DD>/<HHMMSS>-`: where the file of a programme starting at `unix` goes.
fn file_prefix(unix: i64) -> (String, String) {
    let (y, m, d) = civil(unix.div_euclid(86_400));
    let (h, mi, s) = hms(unix);
    (
        format!("{y:04}-{m:02}-{d:02}"),
        format!("{h:02}{mi:02}{s:02}-"),
    )
}

fn xmltv(programmes: &[(i64, i64, &str)]) -> String {
    let mut out = String::from(
        "<tv>\n  <channel id=\"ch.nl\"><display-name>Channel</display-name></channel>\n",
    );
    for (start, stop, title) in programmes {
        out.push_str(&format!(
            "  <programme start=\"{}\" stop=\"{}\" channel=\"ch.nl\"><title lang=\"nld\">{title}</title><episode-num system=\"onscreen\">S01E02</episode-num></programme>\n",
            xmltv_time(*start),
            xmltv_time(*stop),
        ));
    }
    out.push_str("</tv>\n");
    out
}

type Events = Arc<Mutex<HashMap<String, Vec<Value>>>>;

async fn receive(
    State(events): State<Events>,
    Path(name): Path<String>,
    body: String,
) -> StatusCode {
    let parsed: Value = serde_json::from_str(&body).unwrap_or(Value::Null);
    if let Some(list) = parsed["events"].as_array() {
        events
            .lock()
            .unwrap()
            .entry(name)
            .or_default()
            .extend(list.iter().cloned());
    }
    StatusCode::OK
}

async fn receiver() -> (u16, Events) {
    let events: Events = Arc::default();
    let app = axum::Router::new()
        .route("/{name}", axum::routing::post(receive))
        .with_state(Arc::clone(&events));
    let listener = tokio::net::TcpListener::bind(("127.0.0.1", 0))
        .await
        .unwrap();
    let port = listener.local_addr().unwrap().port();
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    (port, events)
}

fn sha256_hex(data: &[u8]) -> String {
    Sha256::digest(data)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn finished_programmes_become_files_with_a_record_done_event() {
    let t = now();
    let (port, events) = receiver().await;
    let dir = std::env::temp_dir().join(format!("gammity-dvr-progfiles-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let xml = dir.join("guide.xml");
    // "Before" is not recorded, "One" and "Two" end while the test records, "Open" runs on.
    let one = (t + 10, t + 16);
    let two = (t + 16, t + 22);
    std::fs::write(
        &xml,
        xmltv(&[
            (t - 3600, t - 600, "Before"),
            (one.0, one.1, "One"),
            (two.0, two.1, "Two: Café"),
            (t + 22, t + 7200, "Open"),
        ]),
    )
    .unwrap();
    let endpoint = |id: &str, extra: Value| {
        let mut e = json!({
            "type": "record_done", "id": id,
            "url": format!("http://127.0.0.1:{port}/{id}"),
            "batch_ms": 100, "timeout_ms": 2000
        });
        e.as_object_mut()
            .unwrap()
            .extend(extra.as_object().unwrap().clone());
        e
    };
    let input = fixture("h264_aac_spts.ts");
    let text = json!({
        "version": 1,
        "settings": { "dvr": { "dir": "dvr", "min_free_gb": 1 } },
        "epg": { "sources": [{ "id": "guide", "type": "xmltv", "path": xml }] },
        "hooks": { "endpoints": [
            endpoint("prog", json!({})),
            endpoint("extents", json!({ "units": ["extent"] })),
        ] },
        "streams": [
            {
                "id": "ts1",
                "inputs": [{ "type": "file", "id": "f", "path": input }],
                "outputs": [{ "type": "http_ts", "id": "http" }],
                "epg": { "source": "guide", "channel": "ch.nl", "language": "nld" },
                "dvr": { "retention_h": 24, "segment_s": 1, "programme_files": {} }
            },
            {
                "id": "mp4",
                "inputs": [{ "type": "file", "id": "f", "path": input }],
                "outputs": [{ "type": "http_ts", "id": "http" }],
                "epg": { "source": "guide", "channel": "ch.nl", "language": "nld" },
                "dvr": { "retention_h": 24, "segment_s": 1, "epg_padding_after_s": 1,
                         "programme_files": { "format": "mp4", "dir": "progs", "retention_h": 2 } }
            }
        ]
    })
    .to_string();
    let s = Server::start_with_guide("dvr-programme-files", &text).await;
    s.api.hook_notify().start(&s.api, s.cancel.child_token());
    s.wait_until("the deliveries", async |s| {
        ["prog", "extents"]
            .iter()
            .all(|id| s.api.hook_notify().snapshot(id).is_some())
    })
    .await;

    // Both archives run past the end of "Two" (and its padding) and the guide is loaded.
    let deadline = Instant::now() + Duration::from_secs(90);
    loop {
        let mut done = true;
        for id in ["ts1", "mp4"] {
            let info = s.get(&format!("/api/v1/streams/{id}/dvr")).await.json();
            done &= info["data"]["to_ms"].as_i64().unwrap_or(0) >= (two.1 + 2) * 1000;
        }
        let guide = s.get("/api/v1/epg/sources").await.json();
        done &= guide["data"]
            .as_array()
            .is_some_and(|l| l.iter().any(|x| x["events"].as_u64().unwrap_or(0) >= 4));
        if done {
            break;
        }
        assert!(Instant::now() < deadline, "no recording or guide yet");
        tokio::time::sleep(Duration::from_millis(500)).await;
    }

    // The programmes list offers "Two" as TS and MP4.
    let r = s
        .get(&format!(
            "/api/v1/streams/mp4/dvr/programmes?from={}&to={}",
            t - 4000,
            t + 100
        ))
        .await;
    assert_eq!(r.status, 200, "{}", r.text);
    let data = r.json()["data"].clone();
    assert_eq!(data["padding_s"], 0);
    assert_eq!(data["padding_after_s"], 1);
    let row = data["programmes"]
        .as_array()
        .unwrap()
        .iter()
        .find(|p| p["title"] == "Two: Café")
        .cloned()
        .unwrap_or_else(|| panic!("no Two in {data}"));
    assert_eq!(row["recorded"], "full", "{row}");
    assert!(row.get("gaps").is_none(), "{row}");
    let mp4_url = row["mp4_url"].as_str().unwrap();
    assert_eq!(mp4_url, format!("/dvr/mp4/archive-{}-7.mp4", two.0));
    assert_eq!(row["clip_url"], format!("/dvr/mp4/archive-{}-7.ts", two.0));
    // The MP4 download of the programme on air at a moment.
    let r = s
        .get(&format!("/dvr/mp4/programme-{}.mp4?token=x", two.0 + 3))
        .await;
    assert_eq!(r.status, 302);
    assert_eq!(
        r.headers.get("location").and_then(|v| v.to_str().ok()),
        Some(format!("{mp4_url}?token=x").as_str())
    );
    let mp4 = s.call(Method::HEAD, mp4_url, "127.0.0.1", &[]).await;
    assert_eq!(mp4.status, 200);

    // One pass of the writer a minute and a half after "Two" ended.
    let cancel = s.cancel.child_token();
    let mut writer = Writer::new();
    let written = writer.pass(&s.api, two.1 + 90, &cancel).await;
    let mut paths: Vec<String> = written.iter().map(|w| w.path.clone()).collect();
    paths.sort();
    let (day_one, one_prefix) = file_prefix(one.0);
    let (day_two, two_prefix) = file_prefix(two.0);
    let expected = {
        let mut v = vec![
            format!("mp4/{day_one}/{one_prefix}one.mp4"),
            format!("mp4/{day_two}/{two_prefix}two-cafe.mp4"),
            format!("ts1/{day_one}/{one_prefix}one.ts"),
            format!("ts1/{day_two}/{two_prefix}two-cafe.ts"),
        ];
        v.sort();
        v
    };
    assert_eq!(paths, expected);
    let ts_base = s.dir.join("data").join("programmes");
    let mp4_base = s.dir.join("progs");
    for w in &written {
        let base = if w.path.starts_with("mp4/") {
            &mp4_base
        } else {
            &ts_base
        };
        assert_eq!(w.full, base.join(&w.path));
        let data = std::fs::read(&w.full).expect("the programme file");
        assert_eq!(data.len() as u64, w.bytes);
        assert_eq!(sha256_hex(&data), w.sha256);
        if w.path.ends_with(".ts") {
            assert_eq!(data[0], 0x47, "{}", w.path);
            assert_eq!(data.len() % 188, 0, "{}", w.path);
        } else {
            assert_eq!(&data[4..8], b"ftyp", "{}", w.path);
        }
        // No part file is left.
        let day = w.full.parent().unwrap();
        for e in std::fs::read_dir(day).unwrap() {
            let name = e.unwrap().file_name().to_string_lossy().into_owned();
            assert!(!name.ends_with(".part"), "{name}");
        }
    }
    // The TS file of a fully recorded programme is the clip download, byte for byte.
    let two_ts = written
        .iter()
        .find(|w| w.path.starts_with("ts1/") && w.path.contains("two-cafe"))
        .unwrap();
    let request = Request::builder()
        .method(Method::GET)
        .uri(format!("/dvr/ts1/archive-{}-6.ts", two.0))
        .extension(ConnectInfo(SocketAddr::from(([127, 0, 0, 1], 40000))))
        .body(Body::empty())
        .unwrap();
    let response = s.app.clone().oneshot(request).await.unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let clip = response.into_body().collect().await.unwrap().to_bytes();
    assert_eq!(clip.len() as u64, two_ts.bytes);
    assert_eq!(sha256_hex(&clip), two_ts.sha256);

    // A second pass finds every programme done.
    assert!(writer.pass(&s.api, two.1 + 120, &cancel).await.is_empty());
    assert!(
        Writer::new()
            .pass(&s.api, two.1 + 120, &cancel)
            .await
            .is_empty()
    );

    // One `record.done` per file for the default endpoint, none for the extents-only one.
    s.wait_until("the programme events", async |_| {
        events
            .lock()
            .unwrap()
            .get("prog")
            .is_some_and(|l| l.len() >= 4)
    })
    .await;
    tokio::time::sleep(Duration::from_millis(500)).await;
    let all = events.lock().unwrap().clone();
    let prog = &all["prog"];
    assert_eq!(prog.len(), 4, "{prog:?}");
    assert!(
        all.get("extents")
            .is_none_or(|l| l.iter().all(|e| e["unit"] == "extent")),
        "{all:?}"
    );
    let e = prog
        .iter()
        .find(|e| e["stream"] == "mp4" && e["title"] == "Two: Café")
        .unwrap_or_else(|| panic!("no event of Two on mp4: {prog:?}"));
    let file = written
        .iter()
        .find(|w| w.path.starts_with("mp4/") && w.path.contains("two-cafe"))
        .unwrap();
    assert_eq!(e["event"], "record.done");
    assert_eq!(e["unit"], "programme");
    assert_eq!(e["archive"], "mp4");
    assert_eq!(e["format"], "mp4");
    assert_eq!(e["path"], file.path);
    assert_eq!(e["bytes"], file.bytes);
    assert_eq!(e["sha256"], file.sha256);
    assert_eq!(e["recorded"], "full");
    assert_eq!(e["recorded_s"], 6);
    assert_eq!(e["epg"]["source"], "guide");
    assert_eq!(e["epg"]["channel"], "ch.nl");
    assert_eq!(e["programme"]["episode_num"], "S01E02");
    assert!(e["programme"]["start"].as_str().unwrap().ends_with('Z'));
    assert!(e["duration_ms"].as_i64().unwrap() >= 6000, "{e}");

    let _ = std::fs::remove_dir_all(&dir);
}
