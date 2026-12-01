//! EPG tie-in of the DVR archive (task 10.5, AD-21) with a real server on a loopback port: a
//! synthetic archive with a gap and a guide in the EPG store ->
//! `GET /api/v1/streams/{id}/dvr/programmes` and the `programme-{unix}` redirects of the play
//! routes.

#![allow(clippy::unwrap_used, clippy::needless_pass_by_value)]

use std::net::SocketAddr;
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use gammity_api::auth::PolicyDecider;
use gammity_api::{ApiState, LogBuffer, PlayState, Roles, router_with_api, serve_router};
use gammity_config::ConfigStore;
use gammity_config::model::EpgSourceType;
use gammity_core::{
    RuntimeRegistry, SessionRegistry, SourceRegistry, Supervisor, SupervisorConfig, TaskTracker,
};
use gammity_dvr::testing::{TempDir, segment};
use gammity_dvr::{DvrConfig, DvrHandle, DvrManager, PushOutcome, RetentionConfig};
use gammity_epg::{
    Channel, ChannelSnapshot, EpgManager, EpgStore, LangText, Programme, SourceData, SourceInfo,
};
use gammity_output::PlayRegistry;
use serde_json::Value;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio_util::sync::CancellationToken;

const WAIT: Duration = Duration::from_secs(15);

/// Every stream follows the same guide channel; the archives differ.
const CONFIG: &str = r#"{
  "version": 1,
  "epg": { "sources": [{ "id": "guide", "type": "xmltv", "path": "/x.xml" }] },
  "auth": { "backends": [{ "type": "static", "id": "list", "tokens": [
      { "token": "tok-locked", "streams": ["locked"] } ] }] },
  "streams": [
    { "id": "news", "dvr": { "retention_h": 1 },
      "epg": { "source": "guide", "channel": "ch1", "language": "nld" },
      "inputs": [{ "id": "i", "type": "udp", "address": "239.0.0.1", "port": 5000 }] },
    { "id": "padded", "dvr": { "retention_h": 1, "epg_padding_s": 30 },
      "epg": { "source": "guide", "channel": "ch1" },
      "inputs": [{ "id": "i", "type": "udp", "address": "239.0.0.1", "port": 5001 }] },
    { "id": "short", "dvr": { "retention_h": 1, "max_clip_h": 1, "epg_padding_s": 60 },
      "epg": { "source": "guide", "channel": "ch1" },
      "inputs": [{ "id": "i", "type": "udp", "address": "239.0.0.1", "port": 5002 }] },
    { "id": "locked", "dvr": { "retention_h": 1, "play": { "backend": "list" } },
      "epg": { "source": "guide", "channel": "ch1" },
      "inputs": [{ "id": "i", "type": "udp", "address": "239.0.0.1", "port": 5003 }] },
    { "id": "ghost", "dvr": { "retention_h": 1 },
      "epg": { "source": "guide", "channel": "not-delivered" },
      "inputs": [{ "id": "i", "type": "udp", "address": "239.0.0.1", "port": 5004 }] },
    { "id": "noepg", "dvr": { "retention_h": 1 },
      "inputs": [{ "id": "i", "type": "udp", "address": "239.0.0.1", "port": 5005 }] },
    { "id": "nodvr",
      "epg": { "source": "guide", "channel": "ch1" },
      "inputs": [{ "id": "i", "type": "udp", "address": "239.0.0.1", "port": 5006 }] }
  ]
}"#;

struct Reply {
    status: u16,
    head: String,
    body: Vec<u8>,
}

impl Reply {
    fn header(&self, name: &str) -> Option<&str> {
        self.head.lines().find_map(|l| {
            let (k, v) = l.split_once(':')?;
            k.trim().eq_ignore_ascii_case(name).then(|| v.trim())
        })
    }

    fn text(&self) -> String {
        String::from_utf8_lossy(&self.body).into_owned()
    }

    fn json(&self) -> Value {
        serde_json::from_slice(&self.body).unwrap_or(Value::Null)
    }
}

/// The admin API token of this test (there is no anonymous access to the API).
const TOKEN: &str = "gmt_programmes_test_token_0123456789abcdef";

async fn request(addr: SocketAddr, method: &str, path: &str) -> Reply {
    let mut s = TcpStream::connect(addr).await.unwrap();
    let auth = if path.starts_with("/api/") {
        format!("Authorization: Bearer {TOKEN}\r\n")
    } else {
        String::new()
    };
    let req = format!(
        "{method} {path} HTTP/1.1\r\nHost: localhost\r\nUser-Agent: programmes-test/1.0\r\n{auth}Connection: close\r\n\r\n"
    );
    s.write_all(req.as_bytes()).await.unwrap();
    let mut raw = Vec::new();
    tokio::time::timeout(WAIT, s.read_to_end(&mut raw))
        .await
        .expect("response")
        .unwrap();
    let end = raw.windows(4).position(|w| w == b"\r\n\r\n").unwrap();
    let head = String::from_utf8_lossy(&raw[..end]).into_owned();
    let status = head.split_whitespace().nth(1).unwrap().parse().unwrap();
    Reply {
        status,
        head,
        body: raw[end + 4..].to_vec(),
    }
}

async fn get(addr: SocketAddr, path: &str) -> Reply {
    request(addr, "GET", path).await
}

fn now_s() -> i64 {
    i64::try_from(
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_secs(),
    )
    .unwrap()
}

fn programme(start: i64, stop: i64, title: &str) -> Programme {
    Programme {
        channel: Arc::from("ch1"),
        start,
        stop,
        titles: Box::new([LangText {
            lang: Some(Arc::from("nld")),
            text: title.into(),
        }]),
        sub_titles: Box::default(),
        descs: Box::new([LangText {
            lang: None,
            text: format!("about {title}").into(),
        }]),
        categories: Box::default(),
        rating: None,
        episode_nums: Box::default(),
    }
}

struct Fixture {
    _tmp: TempDir,
    addr: SocketAddr,
    manager: Arc<DvrManager>,
    /// First recorded second.
    t0: i64,
    cancel: CancellationToken,
}

impl Drop for Fixture {
    fn drop(&mut self) {
        self.cancel.cancel();
        self.manager.shutdown();
    }
}

/// 100 segments of 6 s from `t0` (600 s), a 60 s hole, then 40 segments (240 s).
fn record(manager: &DvrManager, name: &str, t0: i64) {
    let h = manager
        .open_archive(name, RetentionConfig::default())
        .unwrap();
    let mut t = t0 * 1000;
    for i in 0..140u64 {
        if i == 100 {
            t += 60_000;
        }
        assert_eq!(
            h.push(segment(1880, i, 6000), t),
            PushOutcome::Queued,
            "segment {i}"
        );
        t += 6000;
        // The write queue is bounded: let it drain now and then.
        if i % 16 == 15 {
            h.flush().unwrap();
        }
    }
    h.flush().unwrap();
}

/// The guide, relative to the first recorded second `t0`:
///
/// | programme | window | recorded |
/// | --- | --- | --- |
/// | Before | t0-600 .. t0-300 | none |
/// | Edge | t0-300 .. t0+300 | partial (starts before the recording) |
/// | Mid | t0+300 .. t0+600 | full |
/// | Gap | t0+600 .. t0+900 | partial (the 60 s hole) |
/// | Tail | t0+900 .. t0+1200 | none (the recording ended) |
fn guide(t0: i64) -> Vec<Programme> {
    vec![
        programme(t0 - 600, t0 - 300, "Before"),
        programme(t0 - 300, t0 + 300, "Edge"),
        programme(t0 + 300, t0 + 600, "Mid"),
        programme(t0 + 600, t0 + 900, "Gap"),
        programme(t0 + 900, t0 + 1200, "Tail"),
    ]
}

async fn fixture(tag: &str) -> Fixture {
    let tmp = TempDir::new(tag);
    let config_path = tmp.path().join("gammity.json");
    let mut config: Value = serde_json::from_str(CONFIG).unwrap();
    config["api_tokens"] = serde_json::json!([{
        "name": "test-admin",
        "role": "admin",
        "token_hash": gammity_api::auth::crypto::sha256_hex(TOKEN.as_bytes()),
    }]);
    std::fs::write(&config_path, config.to_string()).unwrap();
    let store = ConfigStore::open(&config_path).unwrap();

    let mut cfg = DvrConfig::new(tmp.path().join("dvr"));
    cfg.background = false;
    let manager = Arc::new(DvrManager::new(cfg).unwrap());
    // The recording ends 960 s ago at the latest: the whole archive is in the past.
    let t0 = now_s() - 3600;
    for name in [
        "news", "padded", "short", "locked", "ghost", "noepg", "nodvr",
    ] {
        record(&manager, name, t0);
    }
    let handle = DvrHandle::new();
    handle.set(Some(Arc::clone(&manager)));

    let epg_store = EpgStore::new();
    epg_store.register(SourceInfo {
        id: "guide".to_owned(),
        kind: EpgSourceType::Xmltv,
        location: "/x.xml".to_owned(),
        refresh_s: 600,
    });
    epg_store.publish(
        "guide",
        SourceData::from_snapshots(vec![ChannelSnapshot {
            channel: Channel::bare(Arc::from("ch1")),
            programmes: Arc::from(guide(t0)),
        }]),
        vec![],
        now_s(),
    );

    let sessions = SessionRegistry::new();
    sessions
        .access()
        .set(Arc::new(PolicyDecider::new(store.clone())));
    let play = PlayRegistry::new(sessions.clone());
    let sup = Supervisor::new(
        SourceRegistry::new(TaskTracker::new()),
        SupervisorConfig::default(),
    );
    let view = sup.view();
    let cancel = CancellationToken::new();
    let runtime = RuntimeRegistry::new(view.clone(), sessions);
    let (api, _commands) = ApiState::new(
        runtime,
        store.clone(),
        LogBuffer::new(100),
        cancel.child_token(),
    );
    let api = api.with_dvr(handle.clone()).with_epg(EpgManager::new(
        epg_store.clone(),
        TaskTracker::new(),
        cancel.child_token(),
    ));
    let state = PlayState::new(play, view)
        .with_dvr(handle, store)
        .with_epg_store(epg_store);

    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    {
        let cancel = cancel.clone();
        let app = router_with_api(Roles::ALL, Some(state), Some(api));
        tokio::spawn(async move {
            let _ = serve_router(listener, cancel, app).await;
        });
    }
    Fixture {
        _tmp: tmp,
        addr,
        manager,
        t0,
        cancel,
    }
}

async fn programmes(f: &Fixture, id: &str, query: &str) -> Reply {
    get(
        f.addr,
        &format!("/api/v1/streams/{id}/dvr/programmes{query}"),
    )
    .await
}

fn window(f: &Fixture) -> String {
    format!("?from={}&to={}", f.t0 - 900, f.t0 + 1500)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_programmes_list_says_what_is_recorded() {
    let f = fixture("prog-list").await;
    let t0 = f.t0;
    let r = programmes(&f, "news", &window(&f)).await;
    assert_eq!(r.status, 200, "{}", r.text());
    let data = r.json()["data"].clone();
    assert_eq!(data["stream"], "news");
    assert_eq!(data["padding_s"], 0);
    let rows = data["programmes"].as_array().unwrap();
    let got: Vec<(&str, &str, i64)> = rows
        .iter()
        .map(|p| {
            (
                p["title"].as_str().unwrap(),
                p["recorded"].as_str().unwrap(),
                p["recorded_s"].as_i64().unwrap(),
            )
        })
        .collect();
    assert_eq!(
        got,
        [
            ("Before", "none", 0),
            ("Edge", "partial", 300),
            ("Mid", "full", 300),
            ("Gap", "partial", 240),
            ("Tail", "none", 0),
        ],
        "{data}"
    );
    // Times, texts, and URLs only where something is recorded.
    assert_eq!(rows[2]["start"], t0 + 300);
    assert_eq!(rows[2]["stop"], t0 + 600);
    assert_eq!(rows[2]["description"], "about Mid");
    assert_eq!(
        rows[2]["url"],
        format!("/dvr/news/index-{}-300.m3u8", t0 + 300)
    );
    assert_eq!(
        rows[2]["clip_url"],
        format!("/dvr/news/archive-{}-300.ts", t0 + 300)
    );
    assert!(rows[0].get("url").is_none() && rows[4].get("url").is_none());
    assert!(rows[0].get("clip_url").is_none());

    // The returned URL plays: the playlist of Mid, and one of its segments.
    let url = rows[2]["url"].as_str().unwrap();
    let playlist = get(f.addr, url).await;
    assert_eq!(playlist.status, 200, "{}", playlist.text());
    let text = playlist.text();
    assert!(text.contains("#EXT-X-PLAYLIST-TYPE:VOD\n"), "{text}");
    let first = text
        .lines()
        .find(|l| !l.starts_with('#') && !l.is_empty())
        .unwrap();
    assert!(
        first.starts_with(&format!("{}", (t0 + 300) * 1000)),
        "{first}"
    );
    assert_eq!(get(f.addr, &format!("/dvr/news/{first}")).await.status, 200);
    // The download URL answers too (HEAD: headers only).
    let clip = request(f.addr, "HEAD", rows[2]["clip_url"].as_str().unwrap()).await;
    assert_eq!(clip.status, 200);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn padding_widens_the_urls_and_the_default_window_is_the_last_day() {
    let f = fixture("prog-padding").await;
    let t0 = f.t0;
    let r = programmes(&f, "padded", &window(&f)).await;
    let data = r.json()["data"].clone();
    assert_eq!(data["padding_s"], 30);
    let rows = data["programmes"].as_array().unwrap();
    // Padding does not change what counts as recorded.
    assert_eq!(rows[2]["recorded"], "full");
    assert_eq!(
        rows[2]["url"],
        format!("/dvr/padded/index-{}-360.m3u8", t0 + 300 - 30)
    );
    assert_eq!(
        rows[2]["clip_url"],
        format!("/dvr/padded/archive-{}-360.ts", t0 + 300 - 30)
    );
    // The padded range plays.
    assert_eq!(
        get(f.addr, rows[2]["url"].as_str().unwrap()).await.status,
        200
    );

    // No window given: the last 24 hours until now, which holds the whole guide.
    let r = programmes(&f, "padded", "").await;
    assert_eq!(r.status, 200);
    assert_eq!(r.json()["data"]["programmes"].as_array().unwrap().len(), 5);
    // A window that only touches a programme does not list it.
    let r = programmes(&f, "news", &format!("?from={}&to={}", t0 + 300, t0 + 600)).await;
    let rows = r.json()["data"]["programmes"].as_array().unwrap().clone();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0]["title"], "Mid");

    // A padded range over `max_clip_h` is cut at it, so the URL still plays.
    let r = programmes(&f, "short", &window(&f)).await;
    let rows = r.json()["data"]["programmes"].as_array().unwrap().clone();
    assert_eq!(
        rows[1]["url"],
        format!("/dvr/short/index-{}-720.m3u8", t0 - 300 - 60)
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_programmes_list_refuses_what_has_no_guide_or_archive() {
    let f = fixture("prog-errors").await;
    let w = window(&f);
    let r = programmes(&f, "noepg", &w).await;
    assert_eq!(r.status, 404);
    assert_eq!(r.json()["error"]["code"], "epg_not_found", "{}", r.text());
    let r = programmes(&f, "nodvr", &w).await;
    assert_eq!(r.status, 404);
    assert_eq!(r.json()["error"]["code"], "dvr_not_found");
    assert_eq!(programmes(&f, "nope", &w).await.status, 404);
    // A channel the source has not delivered is an empty guide, not an error.
    let r = programmes(&f, "ghost", &w).await;
    assert_eq!(r.status, 200);
    assert_eq!(r.json()["data"]["programmes"], Value::Array(Vec::new()));
    // Bad windows.
    for q in [
        "?from=soon",
        "?to=1",
        "?from=1796040000&to=1796040000",
        "?from=1796040000&to=1795000000",
        "?from=1700000000&to=1796040000",
    ] {
        assert_eq!(programmes(&f, "news", q).await.status, 400, "{q}");
    }
    // RFC 3339 is accepted.
    let r = programmes(
        &f,
        "news",
        "?from=2026-11-30T12:00:00Z&to=2026-11-30T13:00:00Z",
    )
    .await;
    assert_eq!(r.status, 200, "{}", r.text());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn programme_paths_redirect_to_the_range_and_keep_the_query() {
    let f = fixture("prog-redirect").await;
    let t0 = f.t0;
    // Mid is on air at t0 + 400: 302 to its VOD playlist.
    let r = get(f.addr, &format!("/dvr/news/programme-{}.m3u8", t0 + 400)).await;
    assert_eq!(r.status, 302, "{}", r.head);
    let location = format!("/dvr/news/index-{}-300.m3u8", t0 + 300);
    assert_eq!(r.header("location"), Some(location.as_str()));
    assert_eq!(r.header("cache-control"), Some("no-store"));
    // Following it gives the playlist.
    assert_eq!(get(f.addr, &location).await.status, 200);

    // The query string is kept as it is.
    let r = get(
        f.addr,
        &format!("/dvr/news/programme-{}.m3u8?token=abc&x=1", t0 + 400),
    )
    .await;
    assert_eq!(r.status, 302);
    assert_eq!(
        r.header("location"),
        Some(format!("{location}?token=abc&x=1").as_str())
    );

    // The `.ts` form points to the clip download.
    let r = get(f.addr, &format!("/dvr/news/programme-{}.ts", t0 + 400)).await;
    assert_eq!(r.status, 302);
    assert_eq!(
        r.header("location"),
        Some(format!("/dvr/news/archive-{}-300.ts", t0 + 300).as_str())
    );

    // The start of a programme belongs to it, its end to the next one.
    let r = get(f.addr, &format!("/dvr/news/programme-{}.m3u8", t0 + 300)).await;
    assert_eq!(r.header("location"), Some(location.as_str()));
    let r = get(f.addr, &format!("/dvr/news/programme-{}.m3u8", t0 + 600)).await;
    assert_eq!(
        r.header("location"),
        Some(format!("/dvr/news/index-{}-300.m3u8", t0 + 600).as_str()),
        "that is Gap, which is partly recorded"
    );

    // The padding of the stream applies.
    let r = get(f.addr, &format!("/dvr/padded/programme-{}.m3u8", t0 + 400)).await;
    assert_eq!(
        r.header("location"),
        Some(format!("/dvr/padded/index-{}-360.m3u8", t0 + 270).as_str())
    );

    // The Flussonic alias redirects within the alias.
    let r = get(f.addr, &format!("/news/programme-{}.m3u8", t0 + 400)).await;
    assert_eq!(r.status, 302);
    assert_eq!(
        r.header("location"),
        Some(format!("/news/index-{}-300.m3u8", t0 + 300).as_str())
    );
    // A partly recorded programme redirects too (the playlist has what exists).
    let r = get(f.addr, &format!("/dvr/news/programme-{}.m3u8", t0 - 100)).await;
    assert_eq!(r.status, 302);
    assert_eq!(
        r.header("location"),
        Some(format!("/dvr/news/index-{}-600.m3u8", t0 - 300).as_str())
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn programme_paths_are_404_without_guide_programme_or_recording() {
    let f = fixture("prog-404").await;
    let t0 = f.t0;
    for (path, why) in [
        // Nothing of Before is recorded.
        (
            format!("/dvr/news/programme-{}.m3u8", t0 - 450),
            "no recording",
        ),
        (
            format!("/dvr/news/programme-{}.ts", t0 - 450),
            "no recording",
        ),
        // Nothing of Tail is recorded.
        (
            format!("/dvr/news/programme-{}.m3u8", t0 + 1000),
            "recording ended",
        ),
        // The guide has nothing on air then.
        (
            format!("/dvr/news/programme-{}.m3u8", t0 + 5000),
            "no programme",
        ),
        // The stream has no guide, the guide has no such channel.
        (format!("/dvr/noepg/programme-{}.m3u8", t0 + 400), "no epg"),
        (
            format!("/dvr/ghost/programme-{}.m3u8", t0 + 400),
            "no channel",
        ),
        // No archive at all.
        (format!("/dvr/nodvr/programme-{}.m3u8", t0 + 400), "no dvr"),
    ] {
        let r = get(f.addr, &path).await;
        assert_eq!(r.status, 404, "{path}: {why}\n{}", r.head);
        assert!(r.header("location").is_none(), "{path}");
    }
    // Malformed names are not programme paths at all.
    assert_eq!(
        get(f.addr, "/dvr/news/programme-12x.m3u8").await.status,
        404
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_redirect_follows_the_access_policy_of_the_archive() {
    let f = fixture("prog-access").await;
    let t0 = f.t0;
    let path = format!("/dvr/locked/programme-{}.m3u8", t0 + 400);
    // Without the token the policy refuses, as it does for the playlist itself.
    let r = get(f.addr, &path).await;
    assert!(matches!(r.status, 401 | 403), "{}: {}", r.status, r.head);
    // With it the redirect carries the token to the target, which accepts it.
    let r = get(f.addr, &format!("{path}?token=tok-locked")).await;
    assert_eq!(r.status, 302, "{}", r.head);
    let location = r.header("location").unwrap().to_owned();
    assert_eq!(
        location,
        format!("/dvr/locked/index-{}-300.m3u8?token=tok-locked", t0 + 300)
    );
    assert_eq!(get(f.addr, &location).await.status, 200);
    // The wrong stream's token is no good.
    let r = get(f.addr, &format!("{path}?token=other")).await;
    assert!(matches!(r.status, 401 | 403), "{}", r.status);
}
