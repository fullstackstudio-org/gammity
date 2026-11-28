//! The manager against real files and a local HTTP server: loading, refreshing, failing
//! without losing data, id maps and hot reload of one source.

#![allow(clippy::unwrap_used, clippy::expect_used)]

mod support;

use std::io::Write;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use gammity_epg::{EpgManager, EpgStore, SourceState};
use serde_json::json;
use support::{TempDir, config, now, small_guide, wait_for};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;
use tokio_util::sync::CancellationToken;
use tokio_util::task::TaskTracker;

fn manager() -> (EpgManager, EpgStore, CancellationToken) {
    let store = EpgStore::new();
    let cancel = CancellationToken::new();
    let manager = EpgManager::new(store.clone(), TaskTracker::new(), cancel.clone());
    (manager, store, cancel)
}

fn write(path: &std::path::Path, text: &str) {
    std::fs::write(path, text).unwrap();
}

#[tokio::test]
async fn loads_a_file_and_serves_now_and_next() {
    let dir = TempDir::new("load");
    write(&dir.file("g.xml"), &small_guide());
    let (manager, store, cancel) = manager();
    let cfg = config(
        json!([{ "id": "g", "path": dir.file("g.xml").to_str().unwrap() }]),
        Some(("g", "a")),
    );
    manager.apply(&cfg);
    let status = wait_for(&store, "g", "the first load", |s| s.loads == 1).await;
    assert_eq!(status.state, SourceState::Ok);
    assert_eq!(status.channels, 2);
    // Only channel `a` is used by a stream, so only its programmes are kept.
    assert_eq!(status.events, 2);
    assert!(status.last_success.is_some() && status.last_error.is_none());

    let all = store.channels(Some("g")).unwrap();
    let ids: Vec<_> = all.iter().map(|e| &*e.snapshot.channel.id).collect();
    assert_eq!(ids, vec!["a", "b"]);
    assert_eq!(
        all[1].snapshot.channel.icon.as_deref(),
        Some("http://img.example/b.png")
    );
    assert!(all[1].snapshot.programmes.is_empty());

    let nn = store.now_next("g", "a", now()).unwrap();
    assert_eq!(nn.now.unwrap().primary_title(), Some("News"));
    assert_eq!(nn.next.unwrap().primary_title(), Some("Film"));
    cancel.cancel();
}

#[tokio::test]
async fn broken_xml_keeps_the_old_data_and_the_next_good_file_recovers() {
    let dir = TempDir::new("broken");
    let path = dir.file("g.xml");
    write(&path, &small_guide());
    let (manager, store, cancel) = manager();
    let cfg = config(
        json!([{ "id": "g", "path": path.to_str().unwrap() }]),
        Some(("g", "a")),
    );
    manager.apply(&cfg);
    wait_for(&store, "g", "the first load", |s| s.loads == 1).await;

    // Truncated in the middle of a programme.
    let good = small_guide();
    write(&path, &good[..good.len() - 120]);
    assert!(manager.refresh("g"));
    let status = wait_for(&store, "g", "the failure", |s| {
        s.state == SourceState::Error
    })
    .await;
    assert!(status.last_error.is_some());
    assert_eq!((status.channels, status.events), (2, 2), "old data stays");
    assert_eq!(status.loads, 1);
    assert!(store.now_next("g", "a", now()).unwrap().now.is_some());

    // A mismatched tag is an error too.
    write(&path, "<tv><channel id=\"a\"></tv>");
    assert!(manager.refresh("g"));
    wait_for(&store, "g", "the second failure", |s| {
        s.last_error_at.is_some() && s.state == SourceState::Error
    })
    .await;
    assert_eq!(store.source("g").unwrap().channels, 2);

    write(&path, &small_guide());
    assert!(manager.refresh("g"));
    let status = wait_for(&store, "g", "recovery", |s| s.state == SourceState::Ok).await;
    assert_eq!(status.last_error, None);
    assert_eq!(status.loads, 2);
    cancel.cancel();
}

#[tokio::test]
async fn id_maps_rename_channels_in_the_store() {
    let dir = TempDir::new("idmap");
    write(&dir.file("g.xml"), &small_guide());
    let (manager, store, cancel) = manager();
    let json = json!({
        "version": 1,
        "epg": {
            "sources": [{
                "id": "g", "path": dir.file("g.xml").to_str().unwrap(),
                "id_map": { "a": "mid" }
            }],
            "id_map": { "mid": "npo1.nl", "b": "ignored-by-source-order" }
        },
        "streams": [{
            "id": "s1",
            "inputs": [{ "id": "i", "type": "udp", "address": "239.255.0.1" }],
            "epg": { "source": "g", "channel": "npo1.nl" }
        }]
    });
    let cfg = gammity_config::parse_value(&json).unwrap();
    manager.apply(&cfg);
    wait_for(&store, "g", "the load", |s| s.loads == 1).await;
    let ids: Vec<_> = store
        .channels(Some("g"))
        .unwrap()
        .iter()
        .map(|e| e.snapshot.channel.id.to_string())
        .collect();
    // Source map first (a -> mid), then the global one (mid -> npo1.nl); b only by the global.
    assert_eq!(ids, vec!["ignored-by-source-order", "npo1.nl"]);
    let nn = store.now_next("g", "npo1.nl", now()).unwrap();
    assert_eq!(nn.now.unwrap().primary_title(), Some("News"));
    assert_eq!(
        &*store.channel("g", "npo1.nl").unwrap().programmes[0].channel,
        "npo1.nl"
    );
    assert!(store.channel("g", "a").is_none());
    cancel.cancel();
}

#[tokio::test]
async fn gzip_files_and_time_zones() {
    let dir = TempDir::new("gz");
    // Naive times in Europe/Amsterdam; the programme runs "around now" in that zone.
    let zone = jiff::tz::TimeZone::get("Europe/Amsterdam").unwrap();
    let n = jiff::Timestamp::from_second(now()).unwrap();
    let local = |secs: i64| {
        zone.to_datetime(
            n.checked_add(jiff::SignedDuration::from_secs(secs))
                .unwrap(),
        )
        .strftime("%Y%m%d%H%M%S")
        .to_string()
    };
    let xml = format!(
        r#"<tv><programme start="{}" stop="{}" channel="a"><title>Local</title></programme></tv>"#,
        local(-600),
        local(600)
    );
    let mut enc = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::fast());
    enc.write_all(xml.as_bytes()).unwrap();
    std::fs::write(dir.file("g.xml.gz"), enc.finish().unwrap()).unwrap();

    let (manager, store, cancel) = manager();
    let cfg = config(
        json!([{
            "id": "g", "path": dir.file("g.xml.gz").to_str().unwrap(),
            "timezone": "Europe/Amsterdam"
        }]),
        Some(("g", "a")),
    );
    manager.apply(&cfg);
    wait_for(&store, "g", "the load", |s| s.loads == 1).await;
    let nn = store.now_next("g", "a", now()).unwrap();
    assert_eq!(nn.now.unwrap().primary_title(), Some("Local"));

    // An unknown zone is a status error, not a panic.
    let cfg = config(
        json!([{
            "id": "bad", "path": dir.file("g.xml.gz").to_str().unwrap(),
            "timezone": "Mars/Olympus"
        }]),
        None,
    );
    manager.apply(&cfg);
    let status = wait_for(&store, "bad", "the zone error", |s| {
        s.state == SourceState::Error
    })
    .await;
    assert!(status.last_error.unwrap().contains("Mars/Olympus"));
    // The source `g` is gone from the config, so it is gone from the store.
    assert!(store.source("g").is_none());
    cancel.cancel();
}

#[tokio::test]
async fn hot_reload_touches_only_the_changed_source() {
    let dir = TempDir::new("reload");
    write(&dir.file("one.xml"), &small_guide());
    write(&dir.file("two.xml"), &small_guide());
    let sources = |id_map: serde_json::Value| {
        json!([
            { "id": "one", "path": dir.file("one.xml").to_str().unwrap(), "id_map": id_map },
            { "id": "two", "path": dir.file("two.xml").to_str().unwrap() }
        ])
    };
    let (manager, store, cancel) = manager();
    manager.apply(&config(sources(json!({})), Some(("one", "a"))));
    wait_for(&store, "one", "load one", |s| s.loads == 1).await;
    wait_for(&store, "two", "load two", |s| s.loads == 1).await;
    let mut rx = store.watch("one", "a");
    assert!(rx.borrow_and_update().is_some());

    // Applying the same config again changes nothing.
    manager.apply(&config(sources(json!({})), Some(("one", "a"))));
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert_eq!(store.source("one").unwrap().loads, 1);

    // An id_map on `one` reloads `one` only; the watcher of `a` sees the channel go away.
    manager.apply(&config(
        sources(json!({ "a": "renamed" })),
        Some(("one", "a")),
    ));
    wait_for(&store, "one", "reload of one", |s| s.loads == 2).await;
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert_eq!(
        store.source("two").unwrap().loads,
        1,
        "source two was not reloaded"
    );
    assert!(store.channel("one", "renamed").is_some());
    assert!(store.channel("one", "a").is_none());
    assert!(rx.has_changed().unwrap());
    assert!(rx.borrow_and_update().is_none());

    // A stream that starts using another channel reloads the source it uses (the data kept
    // for the new channel is only there after a parse with the new demand).
    assert_eq!(store.channel("two", "b").unwrap().programmes.len(), 0);
    manager.apply(&config(
        sources(json!({ "a": "renamed" })),
        Some(("two", "b")),
    ));
    wait_for(&store, "two", "reload of two for the new demand", |s| {
        s.loads == 2
    })
    .await;
    assert_eq!(store.channel("two", "b").unwrap().programmes.len(), 1);
    cancel.cancel();
}

/// A tiny HTTP/1.1 server: `handler(request_head) -> (status line, extra headers, body)`.
async fn serve(
    handler: impl Fn(&str) -> (String, Vec<(String, String)>, Vec<u8>) + Send + Sync + 'static,
) -> (String, Arc<Mutex<Vec<String>>>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let seen = Arc::new(Mutex::new(Vec::new()));
    let log = Arc::clone(&seen);
    let handler = Arc::new(handler);
    tokio::spawn(async move {
        loop {
            let Ok((mut socket, _)) = listener.accept().await else {
                return;
            };
            let (handler, log) = (Arc::clone(&handler), Arc::clone(&log));
            tokio::spawn(async move {
                let mut head = Vec::new();
                let mut buf = [0u8; 1024];
                while !head.windows(4).any(|w| w == b"\r\n\r\n") {
                    let n = socket.read(&mut buf).await.unwrap_or(0);
                    if n == 0 {
                        return;
                    }
                    head.extend_from_slice(&buf[..n]);
                }
                let head = String::from_utf8_lossy(&head).into_owned();
                log.lock().unwrap().push(head.clone());
                let (status, headers, body) = handler(&head);
                let mut out = format!(
                    "HTTP/1.1 {status}\r\nContent-Length: {}\r\nConnection: close\r\n",
                    body.len()
                );
                for (k, v) in headers {
                    out.push_str(&format!("{k}: {v}\r\n"));
                }
                out.push_str("\r\n");
                let _ = socket.write_all(out.as_bytes()).await;
                let _ = socket.write_all(&body).await;
                let _ = socket.shutdown().await;
            });
        }
    });
    (format!("http://{addr}"), seen)
}

#[tokio::test]
async fn http_sources_use_etags_and_report_errors() {
    let hits = Arc::new(AtomicU32::new(0));
    let counter = Arc::clone(&hits);
    let body = small_guide().into_bytes();
    let (base, seen) = serve(move |head| {
        counter.fetch_add(1, Ordering::Relaxed);
        let path = head.split_whitespace().nth(1).unwrap_or("/").to_owned();
        if path.starts_with("/missing") {
            return ("404 Not Found".to_owned(), vec![], b"no".to_vec());
        }
        if head.to_ascii_lowercase().contains("if-none-match: \"v1\"") {
            return ("304 Not Modified".to_owned(), vec![], vec![]);
        }
        (
            "200 OK".to_owned(),
            vec![("ETag".to_owned(), "\"v1\"".to_owned())],
            body.clone(),
        )
    })
    .await;
    let (manager, store, cancel) = manager();
    let cfg = config(
        json!([
            { "id": "web", "url": format!("{base}/guide.xml?token=secret") },
            { "id": "gone", "url": format!("{base}/missing.xml") }
        ]),
        Some(("web", "a")),
    );
    manager.apply(&cfg);
    let status = wait_for(&store, "web", "the download", |s| s.loads == 1).await;
    assert_eq!((status.channels, status.events), (2, 2));
    // The status never shows the query string (it may carry a token).
    assert!(
        !status.info.location.contains("secret"),
        "{}",
        status.info.location
    );
    let gone = wait_for(&store, "gone", "the 404", |s| s.state == SourceState::Error).await;
    assert!(gone.last_error.unwrap().contains("404"));

    // A manual refresh sends the ETag back and gets a 304: still ok, data unchanged.
    let before = store.source("web").unwrap().last_success.unwrap();
    tokio::time::sleep(Duration::from_millis(1100)).await;
    assert!(manager.refresh("web"));
    let status = wait_for(&store, "web", "the conditional refresh", |s| {
        s.last_success.is_some_and(|t| t > before)
    })
    .await;
    assert_eq!(status.loads, 1, "a 304 must not re-parse");
    assert_eq!(status.events, 2);
    let requests = seen.lock().unwrap().clone();
    assert!(
        requests
            .iter()
            .any(|r| r.to_ascii_lowercase().contains("if-none-match: \"v1\"")),
        "the second request is conditional: {requests:?}"
    );
    cancel.cancel();
}

#[tokio::test]
async fn eit_sources_are_registered_but_not_supported_yet() {
    let (manager, store, cancel) = manager();
    let cfg = gammity_config::parse_value(&json!({
        "version": 1,
        "epg": { "sources": [{ "id": "sig", "type": "eit", "stream": "s1" }] },
        "streams": [{
            "id": "s1",
            "inputs": [{ "id": "i", "type": "udp", "address": "239.255.0.1" }]
        }]
    }))
    .unwrap();
    manager.apply(&cfg);
    let status = store.source("sig").unwrap();
    assert_eq!(status.state, SourceState::Error);
    assert!(status.last_error.unwrap().contains("not supported yet"));
    assert!(!manager.refresh("sig"));
    cancel.cancel();
}
