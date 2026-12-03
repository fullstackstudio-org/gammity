//! Per-session viewing statistics end to end: real HTTP-TS, HLS and SRT clients against a
//! running engine, then the records on disk and the `/stats/*` API with the three dashboard
//! roles. Also the corrupted-file, retention and shutdown behaviour of the record files as
//! the running server sees them.

#![allow(clippy::unwrap_used, clippy::expect_used)]

mod common;

use std::time::{Duration, SystemTime};

use argon2::password_hash::PasswordHasher;
use argon2::{Algorithm, Argon2, Params, Version};
use axum::http::{Method, StatusCode};
use common::{Reply, Server, fixture};
use gammity_api::session_stats::record::{day_name, day_of, unix_ms};
use serde_json::{Value, json};

const DAY_MS: i64 = 86_400_000;

/// A cheap argon2id hash (tests only): the API needs one user before it serves non-loopback
/// clients; the checks use API tokens.
fn hash(password: &str) -> String {
    let params = Params::new(8, 1, 1, None).unwrap();
    Argon2::new(Algorithm::Argon2id, Version::V0x13, params)
        .hash_password(password.as_bytes())
        .unwrap()
        .to_string()
}

fn free_udp_port() -> u16 {
    std::net::UdpSocket::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port()
}

struct Tokens {
    admin: String,
    operator: String,
    observer: String,
}

/// A config with one stream (`news`: a name, HTTP-TS, HLS and an SRT listener) and
/// one API token per dashboard role.
fn config(srt_port: u16, settings: &str) -> (String, Tokens) {
    let (admin, admin_hash) = gammity_api::auth::new_api_token().unwrap();
    let (operator, operator_hash) = gammity_api::auth::new_api_token().unwrap();
    let (observer, observer_hash) = gammity_api::auth::new_api_token().unwrap();
    let text = format!(
        r#"{{
  "version": 1,
  "settings": {{ {settings} }},
  "users": [{{ "name": "boss", "role": "admin", "password_hash": "{user_hash}" }}],
  "api_tokens": [
    {{ "name": "root", "role": "admin", "token_hash": "{admin_hash}" }},
    {{ "name": "ops", "role": "operator", "token_hash": "{operator_hash}" }},
    {{ "name": "look", "role": "observer", "token_hash": "{observer_hash}" }}
  ],
  "streams": [
    {{ "id": "news", "name": "News 24",
       "inputs": [{{ "type": "file", "id": "f", "path": "{file}" }}],
       "outputs": [
         {{ "type": "http_ts", "id": "http" }},
         {{ "type": "hls", "id": "hls", "segment_s": 1, "window": 4 }},
         {{ "type": "srt", "id": "srt", "mode": "listener", "host": "127.0.0.1", "port": {srt_port} }}
       ] }}
  ]
}}"#,
        file = fixture("h264_aac_spts.ts"),
        user_hash = hash("correct horse battery staple"),
    );
    (
        text,
        Tokens {
            admin,
            operator,
            observer,
        },
    )
}

async fn as_token(s: &Server, token: &str, uri: &str) -> Reply {
    let auth = format!("Bearer {token}");
    s.call(Method::GET, uri, "192.0.2.10", &[("authorization", &auth)])
        .await
}

fn today() -> i64 {
    day_of(unix_ms(SystemTime::now()))
}

/// The range used by the checks: yesterday up to and including tomorrow, so a test that
/// runs over midnight UTC still finds its records.
fn range() -> String {
    format!(
        "from={}&to={}",
        day_name(today() - 1),
        day_name(today() + 1)
    )
}

async fn records(s: &Server, token: &str, extra: &str) -> Vec<Value> {
    s.api.session_stats().flush().await;
    let r = as_token(
        s,
        token,
        &format!("/api/v1/stats/sessions?{}{extra}", range()),
    )
    .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text);
    r.json()["data"]["records"].as_array().unwrap().clone()
}

async fn on_air(s: &Server, token: &str) {
    s.wait_until("the stream is on air", async |s| {
        let rows = as_token(s, token, "/api/v1/streams").await.json();
        rows["data"].as_array().is_some_and(|rows| {
            rows.iter()
                .any(|r| r["id"] == "news" && r["status"] == "onair")
        })
    })
    .await;
}

fn by_protocol<'a>(records: &'a [Value], protocol: &str) -> &'a Value {
    records
        .iter()
        .find(|r| r["protocol"] == protocol)
        .unwrap_or_else(|| panic!("no {protocol} record in {records:?}"))
}

/// Reads the HLS playlist and the first segment of `news` as `peer`.
async fn hls_viewer(s: &Server, peer: &str) {
    let headers = [("user-agent", "TestPlayer/1.0")];
    let playlist = s
        .call(Method::GET, "/hls/news/index.m3u8", peer, &headers)
        .await;
    assert_eq!(playlist.status, StatusCode::OK, "{}", playlist.text);
    let segment = playlist
        .text
        .lines()
        .find(|l| !l.starts_with('#') && !l.is_empty())
        .expect("a segment in the playlist")
        .to_owned();
    let segment = s
        .call(Method::GET, &format!("/hls/news/{segment}"), peer, &headers)
        .await;
    assert_eq!(segment.status, StatusCode::OK);
    assert!(!segment.text.is_empty());
}

async fn srt_viewer(port: u16, streamid: &str) -> usize {
    let opts = gammity_srt::SrtOptions {
        latency: Duration::from_millis(200),
        connect_timeout: Duration::from_secs(2),
        local_ip: Some("127.0.0.1".parse().unwrap()),
        streamid: Some(streamid.to_owned()),
        ..gammity_srt::SrtOptions::default()
    };
    let remote = format!("127.0.0.1:{port}");
    let mut conn = tokio::time::timeout(Duration::from_secs(15), async {
        loop {
            match gammity_srt::connect(&remote, &opts).await {
                Ok(c) => return c,
                Err(_) => tokio::time::sleep(Duration::from_millis(100)).await,
            }
        }
    })
    .await
    .expect("the SRT output accepted a caller");
    let mut got = 0;
    while got < 50_000 {
        let msg = tokio::time::timeout(Duration::from_secs(15), conn.recv())
            .await
            .expect("data from the SRT output")
            .expect("the SRT output stayed up");
        got += msg.len();
    }
    drop(conn);
    got
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn http_ts_hls_and_srt_sessions_are_recorded_and_summarised() {
    let srt_port = free_udp_port();
    let (text, tokens) = config(srt_port, "");
    let s = Server::start("sessstats", &text).await;
    on_air(&s, &tokens.admin).await;

    // HTTP-TS: read a little, then go away.
    let (_, conn) = s.open_stream("/play/news", 20_000).await;
    tokio::time::sleep(Duration::from_millis(1200)).await;
    drop(conn);
    // SRT: a caller with a stream id.
    let srt_bytes = srt_viewer(srt_port, "viewer-1").await;
    // HLS: one request series; the session ends by itself after three idle segments.
    hls_viewer(&s, "192.0.2.77").await;

    s.wait_until("the three sessions ended", async |s| {
        records(s, &tokens.operator, "").await.len() >= 3
    })
    .await;
    let all = records(&s, &tokens.operator, "").await;
    assert_eq!(all.len(), 3, "{all:?}");

    let http = by_protocol(&all, "http_ts");
    assert_eq!(http["stream"], "news");
    assert_eq!(http["stream_name"], "News 24");
    assert_eq!(http["output"], "http");
    assert_eq!(http["ip"], "127.0.0.1");
    assert_eq!(http["end_reason"], "client_closed");
    assert!(http["bytes"].as_u64().unwrap() >= 20_000, "{http}");
    assert!(http["duration_s"].as_u64().unwrap() >= 1, "{http}");
    assert!(http["started_at"].as_str().unwrap() < http["ended_at"].as_str().unwrap());
    assert!(http["id"].as_str().unwrap().contains('-'));

    let srt = by_protocol(&all, "srt");
    assert_eq!(srt["output"], "srt");
    assert_eq!(srt["end_reason"], "client_closed");
    assert!(srt["bytes"].as_u64().unwrap() > 0);
    assert!(srt["bytes"].as_u64().unwrap() <= srt_bytes as u64 + 100_000);

    // HLS is one session for the playlist and the segment, ended by the idle timeout.
    let hls = by_protocol(&all, "hls");
    assert_eq!(hls["end_reason"], "timeout");
    assert_eq!(hls["ip"], "192.0.2.77");
    assert_eq!(hls["user_agent"], "TestPlayer/1.0");
    assert!(hls["bytes"].as_u64().unwrap() > 0);
    // The session ends one segment after the last request, not when the sweep noticed (3 s+).
    assert!(hls["duration_s"].as_u64().unwrap() <= 2, "{hls}");

    // The summary: totals and a protocol split; no address and no player in it.
    let summary = as_token(
        &s,
        &tokens.operator,
        &format!("/api/v1/stats/summary?{}&group_by=protocol", range()),
    )
    .await;
    assert_eq!(summary.status, StatusCode::OK, "{}", summary.text);
    let data = &summary.json()["data"];
    assert_eq!(data["totals"]["sessions"], 3);
    assert!(data["totals"]["bytes"].as_u64().unwrap() > 20_000);
    assert!(data["totals"]["peak_concurrent"].as_u64().unwrap() >= 1);
    assert_eq!(data["group_by"], json!(["protocol"]));
    let rows = data["rows"].as_array().unwrap();
    assert_eq!(rows.len(), 3);
    assert!(rows.iter().all(|r| r["sessions"] == 1));

    // Filters narrow the records and the summary.
    let only_hls = records(&s, &tokens.operator, "&protocol=hls").await;
    assert_eq!(only_hls.len(), 1);
    assert_eq!(
        records(&s, &tokens.operator, "&stream=other").await.len(),
        0
    );
    // The removed `package` grouping is refused, not ignored.
    for group in ["package"] {
        let r = as_token(
            &s,
            &tokens.operator,
            &format!("/api/v1/stats/summary?{}&group_by={group}", range()),
        )
        .await;
        assert_eq!(r.status, StatusCode::BAD_REQUEST, "{group}: {}", r.text);
    }
    // Paging: one record per page, newest first, the cursor leads to the next one.
    let page = as_token(
        &s,
        &tokens.operator,
        &format!("/api/v1/stats/sessions?{}&limit=1", range()),
    )
    .await
    .json();
    assert_eq!(page["data"]["records"].as_array().unwrap().len(), 1);
    let cursor = page["data"]["next_cursor"].as_str().unwrap().to_owned();
    let second = as_token(
        &s,
        &tokens.operator,
        &format!("/api/v1/stats/sessions?{}&limit=1&cursor={cursor}", range()),
    )
    .await
    .json();
    assert_ne!(
        page["data"]["records"][0]["id"],
        second["data"]["records"][0]["id"]
    );
    assert_eq!(
        as_token(
            &s,
            &tokens.operator,
            "/api/v1/stats/sessions?from=yesterday"
        )
        .await
        .status,
        StatusCode::BAD_REQUEST
    );

    // Roles. Admins and operators read the records and the CSV; observers only the numbers,
    // which carry no address and no player.
    for token in [&tokens.admin, &tokens.operator] {
        let r = as_token(&s, token, &format!("/api/v1/stats/sessions?{}", range())).await;
        assert_eq!(r.status, StatusCode::OK);
        assert!(r.text.contains("\"ip\""));
        assert!(r.text.contains("\"user_agent\""));
        let csv = as_token(&s, token, &format!("/api/v1/stats/export.csv?{}", range())).await;
        assert_eq!(csv.status, StatusCode::OK);
    }
    for uri in [
        format!("/api/v1/stats/sessions?{}", range()),
        format!("/api/v1/stats/export.csv?{}", range()),
    ] {
        let r = as_token(&s, &tokens.observer, &uri).await;
        assert_eq!(r.status, StatusCode::FORBIDDEN, "{uri}");
        assert!(!r.text.contains("127.0.0.1") && !r.text.contains("TestPlayer"));
    }
    let seen = as_token(
        &s,
        &tokens.observer,
        &format!(
            "/api/v1/stats/summary?{}&group_by=day,stream,user,protocol",
            range()
        ),
    )
    .await;
    assert_eq!(seen.status, StatusCode::OK, "{}", seen.text);
    for needle in [
        "\"ip\"",
        "user_agent",
        "TestPlayer",
        "127.0.0.1",
        "192.0.2.77",
    ] {
        assert!(!seen.text.contains(needle), "{needle} in {}", seen.text);
    }
    assert_eq!(seen.json()["data"]["totals"]["sessions"], 3);
    // Without a token (from a client that is not on loopback) nothing is served at all.
    assert_eq!(
        s.call(Method::GET, "/api/v1/stats/summary", "192.0.2.10", &[])
            .await
            .status,
        StatusCode::UNAUTHORIZED
    );

    // The CSV: a header and a line per session, CRLF, an attachment name from the range.
    let csv = as_token(
        &s,
        &tokens.operator,
        &format!("/api/v1/stats/export.csv?{}", range()),
    )
    .await;
    assert!(
        csv.headers["content-type"]
            .to_str()
            .unwrap()
            .starts_with("text/csv")
    );
    assert!(
        csv.headers["content-disposition"]
            .to_str()
            .unwrap()
            .starts_with("attachment; filename=\"gammity-sessions-")
    );
    let lines: Vec<&str> = csv.text.split("\r\n").filter(|l| !l.is_empty()).collect();
    assert_eq!(lines.len(), 4, "{}", csv.text);
    assert!(lines[0].starts_with("id,stream,stream_name,output,protocol,user,ip,"));
    assert!(csv.text.contains("News 24"));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn csv_guards_formulas_and_old_days_are_read_from_disk() {
    let (text, tokens) = config(free_udp_port(), "");
    let s = Server::start("sessstats-csv", &text).await;

    // Two records of an earlier run, one with a hostile player name, in a compressed day
    // and a half written line at the end of a plain one.
    let sessions = s.dir.join("data").join("sessions");
    std::fs::create_dir_all(&sessions).unwrap();
    let old = today() - 3;
    let ended = (old * DAY_MS) + 40_000_000;
    let line = |user_agent: &str, user: &str| {
        let r = json!({
            "id": format!("{}-1", ended - 60_000), "stream": "news", "output": "http",
            "protocol": "http_ts", "user": user, "ip": "198.51.100.4", "user_agent": user_agent,
            "started_at": gammity_api::session_stats::record::rfc3339_ms(ended - 60_000),
            "ended_at": gammity_api::session_stats::record::rfc3339_ms(ended),
            "duration_s": 60, "bytes": 5000, "end_reason": "client_closed"
        });
        format!("{r}\n")
    };
    let mut content = line(
        "=HYPERLINK(\"http://evil.example/\",\"x\")",
        "mallory,\"quoted\"",
    );
    content.push_str(&line("VLC/3.0", "ann"));
    content.push_str("{\"id\":\"half"); // a crash in the middle of a line
    std::fs::write(sessions.join(format!("{}.jsonl", day_name(old))), content).unwrap();

    let csv = as_token(
        &s,
        &tokens.admin,
        &format!(
            "/api/v1/stats/export.csv?from={}&to={}",
            day_name(old - 1),
            day_name(old + 1)
        ),
    )
    .await;
    assert_eq!(csv.status, StatusCode::OK);
    let lines: Vec<&str> = csv.text.split("\r\n").filter(|l| !l.is_empty()).collect();
    // The half line is skipped, the two records are there.
    assert_eq!(lines.len(), 3, "{}", csv.text);
    assert!(
        csv.text
            .contains("\"'=HYPERLINK(\"\"http://evil.example/\"\",\"\"x\"\")\"")
    );
    assert!(csv.text.contains("\"mallory,\"\"quoted\"\"\""));
    assert!(csv.text.contains(",VLC/3.0,"));

    // The summary reads the same file; a user filter narrows it.
    let summary = as_token(
        &s,
        &tokens.observer,
        &format!(
            "/api/v1/stats/summary?from={}&to={}&user=ann&group_by=user",
            day_name(old - 1),
            day_name(old + 1)
        ),
    )
    .await
    .json();
    assert_eq!(summary["data"]["totals"]["sessions"], 1);
    assert_eq!(summary["data"]["rows"][0]["user"], "ann");
    assert_eq!(summary["data"]["totals"]["watch_seconds"], 60);

    // The summary names the zone its days are counted in; `tz` picks another one and a
    // wrong name is refused.
    let named = |tz: &str| {
        format!(
            "/api/v1/stats/summary?from={}&to={}&group_by=day&tz={tz}",
            day_name(old - 1),
            day_name(old + 1)
        )
    };
    let zoned = as_token(&s, &tokens.observer, &named("Europe/Amsterdam")).await;
    assert_eq!(zoned.status, StatusCode::OK, "{}", zoned.text);
    assert_eq!(zoned.json()["data"]["time_zone"], "Europe/Amsterdam");
    let utc = as_token(&s, &tokens.observer, &named("UTC")).await.json();
    assert_eq!(utc["data"]["time_zone"], "UTC");
    let nowhere = as_token(&s, &tokens.observer, &named("Nowhere/Land")).await;
    assert_eq!(nowhere.status, StatusCode::BAD_REQUEST);
    let default = as_token(
        &s,
        &tokens.observer,
        &format!("/api/v1/stats/summary?{}", range()),
    )
    .await
    .json();
    assert!(!default["data"]["time_zone"].as_str().unwrap().is_empty());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_ip_is_cut_to_its_network_when_record_ip_is_off() {
    let (text, tokens) = config(free_udp_port(), r#""sessions": { "record_ip": false }"#);
    let s = Server::start("sessstats-ip", &text).await;
    on_air(&s, &tokens.admin).await;
    let (_, conn) = s.open_stream("/play/news", 5_000).await;
    drop(conn);
    s.wait_until("the session ended", async |s| {
        !records(s, &tokens.operator, "").await.is_empty()
    })
    .await;
    let all = records(&s, &tokens.operator, "").await;
    assert_eq!(all[0]["ip"], "127.0.0.0");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn sessions_without_a_country_group_under_the_empty_name_and_geoip_reports_its_state() {
    let (text, tokens) = config(free_udp_port(), r#""geoip": { "enabled": false }"#);
    let s = Server::start("sessstats-country", &text).await;
    on_air(&s, &tokens.admin).await;
    let (_, conn) = s.open_stream("/play/news", 5_000).await;
    drop(conn);
    s.wait_until("the session ended", async |s| {
        !records(s, &tokens.operator, "").await.is_empty()
    })
    .await;
    // No database, no country: the field stays out of the record.
    let all = records(&s, &tokens.operator, "").await;
    assert!(all[0].get("country").is_none(), "{}", all[0]);
    let by_country = as_token(
        &s,
        &tokens.observer,
        &format!("/api/v1/stats/summary?{}&group_by=country", range()),
    )
    .await;
    assert_eq!(by_country.status, StatusCode::OK, "{}", by_country.text);
    let rows = by_country.json()["data"]["rows"].clone();
    assert_eq!(rows[0]["country"], "");
    assert_eq!(rows[0]["sessions"], 1);
    // Every dashboard role reads the state of the database.
    let status = as_token(&s, &tokens.observer, "/api/v1/geoip").await;
    assert_eq!(status.status, StatusCode::OK, "{}", status.text);
    assert_eq!(status.json()["data"]["state"], "disabled");
    assert_eq!(status.json()["data"]["downloading"], false);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn nothing_is_recorded_when_sessions_are_off() {
    let (text, tokens) = config(free_udp_port(), r#""sessions": { "enabled": false }"#);
    let s = Server::start("sessstats-off", &text).await;
    on_air(&s, &tokens.admin).await;
    let (_, conn) = s.open_stream("/play/news", 5_000).await;
    drop(conn);
    s.wait_until("the session closed", async |s| {
        s.runtime.session_registry().is_empty()
    })
    .await;
    assert!(records(&s, &tokens.operator, "").await.is_empty());
    assert_eq!(s.api.session_stats().written(), 0);
    assert!(!s.dir.join("data").join("sessions").exists());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn admin_close_and_shutdown_are_the_end_reason_and_nothing_is_written_twice() {
    let (text, tokens) = config(free_udp_port(), "");
    let s = Server::start("sessstats-end", &text).await;
    on_air(&s, &tokens.admin).await;

    // Closed by an administrator.
    let (_, conn) = s.open_stream("/play/news", 5_000).await;
    let id = s.runtime.session_registry().snapshots()[0].id.get();
    let auth = format!("Bearer {}", tokens.operator);
    let closed = s
        .call(
            Method::DELETE,
            &format!("/api/v1/sessions/{id}"),
            "192.0.2.10",
            &[("authorization", &auth)],
        )
        .await;
    assert_eq!(closed.status, StatusCode::OK, "{}", closed.text);
    drop(conn);
    s.wait_until("the session ended", async |s| {
        s.runtime.session_registry().is_empty()
    })
    .await;
    let all = records(&s, &tokens.operator, "").await;
    assert_eq!(all.len(), 1);
    assert_eq!(all[0]["end_reason"], "closed_by_admin");

    // Still open at shutdown: written as ended by the shutdown, and only once, also when the
    // task of the client notices later.
    let (_, conn) = s.open_stream("/play/news", 5_000).await;
    assert_eq!(s.runtime.session_registry().len(), 1);
    assert_eq!(
        s.runtime
            .session_registry()
            .finish_all(gammity_core::session::REASON_SHUTDOWN),
        1
    );
    drop(conn);
    s.wait_until("the session guard dropped", async |s| {
        s.runtime.session_registry().is_empty()
    })
    .await;
    let all = records(&s, &tokens.operator, "").await;
    assert_eq!(all.len(), 2, "{all:?}");
    assert_eq!(
        all.iter().filter(|r| r["end_reason"] == "shutdown").count(),
        1
    );

    // Prometheus counters follow the records.
    let metrics = as_token(&s, &tokens.operator, "/metrics").await;
    assert!(
        metrics
            .text
            .contains("gammity_sessions_ended_total{stream=\"news\",protocol=\"http_ts\"} 2"),
        "{}",
        metrics.text
    );
    assert!(
        metrics
            .text
            .contains("gammity_watch_seconds_total{stream=\"news\"}")
    );
}
