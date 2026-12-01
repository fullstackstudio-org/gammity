//! Catch-up from the node that has the range (task 15.11, AD-54), with real processes on
//! loopback and a `cluster` section:
//!
//! - n0 and n2 record `cam`; n1 is a delivery node for it: `dvr.enabled: false`, so its own
//!   archive is empty, and it has a guide for `cam`. Everything is requested from n1.
//! - `redirect` (default): a request for a range n1 lacks is a `302` to the `play_url` of a node
//!   that has it, same path and query, marked `_r=1`; the target plays it, and a request that
//!   already carries the mark is never redirected again (a `404`).
//! - `off`: a `404`.
//! - `proxy`: n1 authorises the viewer itself and plays the range through the cluster link: the
//!   playlist, its segments, an export, the programme redirect of the guide and the catch-up
//!   attributes of the M3U playlist. A range no node holds is a `404`.
//! - With a holder killed the catch-up goes on from the other one, and with both gone it is a
//!   `404`.
//!
//! The setting is changed in the config file and applied with a reload, which shows that it
//! is read per request.

#![allow(clippy::unwrap_used, clippy::expect_used)]

mod support;

use std::io::{Read, Write};
use std::net::{SocketAddr, TcpStream};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use serde_json::{Value, json};
use support::cluster::{Options, TestCluster, get};
use support::link::fixture;

/// Seconds per extent on every node (instead of 600).
const EXTENT_S: &str = "10";

fn now_s() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_secs()
        .try_into()
        .unwrap()
}

struct Reply {
    status: u16,
    headers: Vec<(String, String)>,
    body: Vec<u8>,
}

impl Reply {
    fn text(&self) -> String {
        String::from_utf8_lossy(&self.body).into_owned()
    }

    fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(n, _)| n == name)
            .map(|(_, v)| v.as_str())
    }
}

/// A plain HTTP/1.1 `GET` of a play path (no credentials, no redirects followed), the body
/// de-chunked.
fn fetch(addr: SocketAddr, path: &str) -> Reply {
    let mut stream = TcpStream::connect_timeout(&addr, Duration::from_secs(2)).unwrap();
    stream
        .set_read_timeout(Some(Duration::from_secs(20)))
        .unwrap();
    let head = format!("GET {path} HTTP/1.1\r\nHost: 127.0.0.1\r\nConnection: close\r\n\r\n");
    stream.write_all(head.as_bytes()).unwrap();
    let mut raw = Vec::new();
    let _ = stream.read_to_end(&mut raw);
    let split = raw
        .windows(4)
        .position(|w| w == b"\r\n\r\n")
        .expect("a complete answer");
    let head = String::from_utf8_lossy(&raw[..split]).into_owned();
    let mut lines = head.lines();
    let status = lines
        .next()
        .and_then(|l| l.split(' ').nth(1))
        .and_then(|s| s.parse().ok())
        .unwrap_or(0);
    let headers: Vec<(String, String)> = lines
        .filter_map(|l| l.split_once(':'))
        .map(|(n, v)| (n.trim().to_ascii_lowercase(), v.trim().to_owned()))
        .collect();
    let mut body = raw[split + 4..].to_vec();
    if head
        .to_ascii_lowercase()
        .contains("transfer-encoding: chunked")
    {
        body = dechunk(&body);
    }
    Reply {
        status,
        headers,
        body,
    }
}

fn dechunk(mut raw: &[u8]) -> Vec<u8> {
    let mut out = Vec::new();
    while let Some(end) = raw.windows(2).position(|w| w == b"\r\n") {
        let size = std::str::from_utf8(&raw[..end])
            .ok()
            .and_then(|t| usize::from_str_radix(t.split(';').next().unwrap_or("").trim(), 16).ok())
            .unwrap_or(0);
        if size == 0 || raw.len() < end + 2 + size {
            break;
        }
        out.extend_from_slice(&raw[end + 2..end + 2 + size]);
        raw = &raw[(end + 4 + size).min(raw.len())..];
    }
    out
}

fn data(c: &TestCluster, i: usize, path: &str) -> Value {
    get(c.nodes[i].api(), path, &[])
        .map(|r| r.json()["data"].clone())
        .unwrap_or(Value::Null)
}

/// The ranges of node `node` for `cam` in `GET /cluster/dvr` of node `i`, in milliseconds.
fn ranges_of(c: &TestCluster, i: usize, node: &str) -> Vec<(i64, i64)> {
    data(c, i, "/api/v1/cluster/dvr")["streams"]
        .as_array()
        .and_then(|s| s.iter().find(|s| s["stream"] == "cam"))
        .and_then(|s| s["nodes"].as_array())
        .and_then(|n| n.iter().find(|n| n["node"] == node))
        .and_then(|n| n["ranges"].as_array())
        .map(|r| {
            r.iter()
                .filter_map(|r| Some((r["from_ms"].as_i64()?, r["to_ms"].as_i64()?)))
                .collect()
        })
        .unwrap_or_default()
}

/// Like `wait_until`, with the cluster dvr view and the log tail of every node in the panic.
fn wait_or_dump(c: &TestCluster, what: &str, timeout: Duration, f: impl Fn(&TestCluster) -> bool) {
    let started = Instant::now();
    while started.elapsed() < timeout {
        if f(c) {
            return;
        }
        std::thread::sleep(Duration::from_millis(300));
    }
    let mut dump = String::new();
    for (i, node) in c.nodes.iter().enumerate() {
        let log = node.log();
        let tail: Vec<&str> = log.lines().rev().take(30).collect();
        let tail: Vec<&str> = tail.into_iter().rev().collect();
        dump.push_str(&format!(
            "\n--- n{i} ---\ncluster dvr: {}\nlog:\n{}\n",
            data(c, i, "/api/v1/cluster/dvr"),
            tail.join("\n")
        ));
    }
    panic!("timed out after {timeout:?} waiting for {what}{dump}");
}

fn looping() -> Value {
    json!({ "type": "file", "id": "main", "path": fixture("h264_aac_spts.ts"), "loop": true })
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

fn segment_uris(text: &str) -> Vec<String> {
    text.lines()
        .filter(|l| !l.starts_with('#') && !l.trim().is_empty())
        .map(str::to_owned)
        .collect()
}

/// Sets `cluster.dvr_fallback` of node `i` and reloads it, then waits until `probe` (a request
/// on that node) answers `expect`.
fn set_fallback(c: &TestCluster, i: usize, mode: &str, probe: &str, expect: u16) {
    c.edit_cluster(i, &json!({ "dvr_fallback": mode }), &[]);
    c.reload(i);
    let started = Instant::now();
    loop {
        let r = fetch(c.nodes[i].api(), probe);
        if r.status == expect {
            return;
        }
        assert!(
            started.elapsed() < Duration::from_secs(30),
            "dvr_fallback {mode}: wanted {expect} for {probe}, got {} {}",
            r.status,
            r.text()
        );
        std::thread::sleep(Duration::from_millis(300));
    }
}

#[test]
fn a_node_without_the_range_sends_catch_up_to_the_node_that_has_it_or_plays_it_through() {
    let t_s = now_s();
    let guide =
        std::env::temp_dir().join(format!("gammity-catchup-guide-{}.xml", std::process::id()));
    // "Rec" is recorded completely by n0 and n2 a little over a minute from now.
    std::fs::write(
        &guide,
        format!(
            "<tv><channel id=\"c1\"><display-name>C1</display-name></channel>\n{}</tv>",
            [
                (t_s + 25, t_s + 45, "Rec"),
                (t_s + 45, t_s + 7200, "Open"),
            ]
            .iter()
            .map(|(a, b, t)| format!(
                "<programme start=\"{}\" stop=\"{}\" channel=\"c1\"><title>{t}</title></programme>\n",
                xmltv_time(*a),
                xmltv_time(*b)
            ))
            .collect::<String>()
        ),
    )
    .unwrap();

    let recorder = json!({ "streams": [{ "id": "cam", "inputs": [looping()],
        "outputs": [{ "type": "http_ts", "id": "ts" }],
        "dvr": { "retention_h": 1, "segment_s": 1 } }] });
    let delivery = json!({
        "streams": [{ "id": "cam", "inputs": [looping()],
            "outputs": [{ "type": "http_ts", "id": "ts" }],
            "dvr": { "enabled": false },
            "epg": { "source": "guide", "channel": "c1" } }],
        "epg": { "sources": [{ "id": "guide", "type": "xmltv", "path": guide }] }
    });
    let env = |name: &str, value: &str| -> Vec<(usize, String, String)> {
        (0..3)
            .map(|i| (i, name.to_owned(), value.to_owned()))
            .collect()
    };
    let mut options = Options {
        extra: vec![(0, recorder.clone()), (1, delivery), (2, recorder)],
        play: vec![0, 1, 2],
        play_urls: true,
        http_extra: vec![(1, json!({ "playlist": { "enabled": true } }))],
        env: env("GAMMITY_DVR_EXTENT_S", EXTENT_S),
        ..Options::default()
    };
    options.env.extend(env("GAMMITY_TEST", "1"));
    let mut c = TestCluster::start("dvr-catchup", 3, &options);
    let addrs: Vec<SocketAddr> = (0..3).map(|i| c.nodes[i].api()).collect();
    let api = |i: usize| addrs[i];
    let play_urls: Vec<String> = (0..3).map(|i| format!("http://{}", api(i))).collect();

    // n1 learns what n0 and n2 hold (their tables move only every half minute at the open end).
    // The window asked for lies in what both have.
    wait_or_dump(
        &c,
        "n1 sees 20 s recorded on both n0 and n2",
        Duration::from_secs(150),
        |c| {
            let both = |a: &[(i64, i64)], b: &[(i64, i64)]| match (a.first(), b.first()) {
                (Some(x), Some(y)) => x.1.min(y.1) - x.0.max(y.0) >= 20_000,
                _ => false,
            };
            both(&ranges_of(c, 1, "n0"), &ranges_of(c, 1, "n2"))
        },
    );
    let (r0, r2) = (ranges_of(&c, 1, "n0")[0], ranges_of(&c, 1, "n2")[0]);
    let from_s = (r0.0.max(r2.0) / 1000) + 3;
    let range = format!("/dvr/cam/index-{from_s}-10.m3u8");
    let query = format!("{range}?token=ab");
    // n1 holds nothing of its own.
    let own = data(&c, 1, "/api/v1/streams/cam/dvr");
    assert_eq!(own["enabled"], false, "{own}");

    // ---- redirect (the default) ----
    let r = fetch(api(1), &query);
    assert_eq!(r.status, 302, "{}", r.text());
    let location = r.header("location").expect("a location").to_owned();
    let target = play_urls
        .iter()
        .enumerate()
        .filter(|(i, _)| *i != 1)
        .find(|(_, u)| location.starts_with(u.as_str()))
        .unwrap_or_else(|| panic!("{location} is no play_url of n0 or n2: {play_urls:?}"))
        .0;
    assert_eq!(
        location,
        format!("{}{range}?token=ab&_r=1", play_urls[target]),
        "same path and query, marked"
    );
    assert_eq!(r.header("cache-control"), Some("no-store"));
    // The target plays it, marked or not.
    let played = fetch(api(target), &format!("{query}&_r=1"));
    assert_eq!(played.status, 200, "{}", played.text());
    assert!(played.text().contains("#EXTINF"), "{}", played.text());
    // A request that already carries the mark is never redirected again.
    let marked = fetch(api(1), &format!("{query}&_r=1"));
    assert_eq!(marked.status, 404, "{}", marked.text());
    assert!(marked.header("location").is_none());
    // The Flussonic layout of the same file redirects to the canonical path.
    let alias = fetch(api(1), &format!("/cam/index-{from_s}-10.m3u8"));
    assert_eq!(alias.status, 302);
    assert!(
        alias
            .header("location")
            .is_some_and(|l| l.ends_with(&format!("/dvr/cam/index-{from_s}-10.m3u8?_r=1"))),
        "{:?}",
        alias.header("location")
    );
    // A range nobody has stays a 404, not a redirect.
    let old = fetch(api(1), &format!("/dvr/cam/index-{}-10.m3u8", t_s - 7200));
    assert_eq!(old.status, 404, "{}", old.text());

    // ---- off ----
    set_fallback(&c, 1, "off", &range, 404);

    // ---- proxy ----
    set_fallback(&c, 1, "proxy", &range, 200);
    let vod = fetch(api(1), &query);
    assert_eq!(vod.status, 200, "{}", vod.text());
    assert_eq!(
        vod.header("content-type"),
        Some("application/vnd.apple.mpegurl")
    );
    let text = vod.text();
    assert!(text.contains("#EXT-X-ENDLIST"), "{text}");
    assert!(
        !text.contains("/link/") && !text.contains("EXT-X-KEY") && !text.contains("http://"),
        "{text}"
    );
    let uris = segment_uris(&text);
    assert!(uris.len() >= 5, "{text}");
    assert!(
        uris.iter().all(|u| u.contains("?token=ab")),
        "the viewer's query rides along: {text}"
    );
    for uri in uris.iter().take(3) {
        let seg = fetch(api(1), &format!("/dvr/cam/{uri}"));
        assert_eq!(seg.status, 200, "{uri}: {}", seg.text());
        assert_eq!(seg.header("content-type"), Some("video/mp2t"));
        assert_eq!(seg.header("x-content-type-options"), Some("nosniff"));
        assert!(seg.body.len() > 188 && seg.body[0] == 0x47, "{uri}");
    }
    // A clip export streams through too.
    let clip = fetch(api(1), &format!("/dvr/cam/archive-{from_s}-8.ts"));
    assert_eq!(clip.status, 200, "{}", clip.text());
    assert!(clip.body.len() > 188 * 20 && clip.body[0] == 0x47);
    assert!(
        clip.header("content-disposition")
            .is_some_and(|d| d.contains("cam-")),
        "{:?}",
        clip.header("content-disposition")
    );
    // A range no node holds is a 404 here.
    let old = fetch(api(1), &format!("/dvr/cam/index-{}-10.m3u8", t_s - 7200));
    assert_eq!(old.status, 404, "{}", old.text());

    // The M3U playlist offers catch-up for the stream, and the guide finds the programme in
    // the archives of the other nodes.
    let playlist = fetch(api(1), "/playlist.m3u8");
    assert_eq!(playlist.status, 200, "{}", playlist.text());
    let playlist = playlist.text();
    assert!(
        playlist.contains("catchup=\"default\" catchup-days=\"1\" catchup-source=\"")
            && playlist.contains("/dvr/cam/index-${start}-${duration}.m3u8\""),
        "{playlist}"
    );
    wait_or_dump(
        &c,
        "the other nodes' ranges cover the programme Rec",
        Duration::from_secs(120),
        |c| {
            ["n0", "n2"].iter().any(|n| {
                ranges_of(c, 1, n)
                    .first()
                    .is_some_and(|(a, b)| *a <= (t_s + 25) * 1000 && *b >= (t_s + 45) * 1000)
            })
        },
    );
    let list = data(
        &c,
        1,
        &format!(
            "/api/v1/streams/cam/dvr/programmes?from={}&to={}",
            t_s - 10,
            t_s + 12_000
        ),
    );
    let rows = list["programmes"].as_array().unwrap();
    let rec = rows
        .iter()
        .find(|p| p["title"] == "Rec")
        .unwrap_or_else(|| panic!("no Rec: {list}"));
    assert_eq!(rec["recorded"], "full", "{list}");
    let url = rec["url"].as_str().unwrap().to_owned();
    assert_eq!(url, format!("/dvr/cam/index-{}-20.m3u8", t_s + 25));
    let redirect = fetch(api(1), &format!("/dvr/cam/programme-{}.m3u8?x=1", t_s + 35));
    assert_eq!(redirect.status, 302, "{}", redirect.text());
    assert_eq!(
        redirect.header("location"),
        Some(format!("{url}?x=1").as_str())
    );
    // The programme plays on n1, with no archive of its own.
    let programme = fetch(api(1), &url);
    assert_eq!(programme.status, 200, "{}", programme.text());
    assert!(
        segment_uris(&programme.text()).len() >= 15,
        "{}",
        programme.text()
    );

    // ---- failover ----
    // n0 dies. Straight away, before n1 noticed, the request is answered by the other node
    // (the relay goes on to the next holder), and so it is after n1 sees it down.
    c.stop(0);
    let after = fetch(api(1), &query);
    assert_eq!(after.status, 200, "{}", after.text());
    c.wait_until("n0 down on n1", Duration::from_secs(20), |c| {
        c.state(1, 0).as_deref() == Some("down")
    });
    let after = fetch(api(1), &query);
    assert_eq!(after.status, 200, "{}", after.text());
    let seg = fetch(
        api(1),
        &format!("/dvr/cam/{}", segment_uris(&after.text())[0]),
    );
    assert_eq!(seg.status, 200);
    assert!(seg.body[0] == 0x47);
    // With the other holder gone too nobody has the range: a 404.
    c.stop(2);
    c.wait_until("n2 down on n1", Duration::from_secs(20), |c| {
        c.state(1, 2).as_deref() == Some("down")
    });
    let none = fetch(api(1), &query);
    assert_eq!(none.status, 404, "{}", none.text());
    let _ = std::fs::remove_file(&guide);
}

/// The policy of the node the viewer asked decides before anything else: without the token
/// there is neither a redirect nor a request to another node.
#[test]
fn the_local_policy_decides_before_a_redirect_or_a_relay() {
    let recorder = json!({ "streams": [{ "id": "cam", "inputs": [looping()],
        "outputs": [{ "type": "http_ts", "id": "ts" }],
        "dvr": { "retention_h": 1, "segment_s": 1 } }] });
    let delivery = json!({
        "auth": { "backends": [{ "type": "static", "id": "list",
            "tokens": [{ "token": "tok", "streams": ["cam"] }] }] },
        "streams": [{ "id": "cam", "inputs": [looping()],
            "outputs": [{ "type": "http_ts", "id": "ts" }],
            "dvr": { "enabled": false, "play": { "backend": "list" } } }]
    });
    let env = |name: &str, value: &str| -> Vec<(usize, String, String)> {
        (0..3)
            .map(|i| (i, name.to_owned(), value.to_owned()))
            .collect()
    };
    let mut options = Options {
        extra: vec![(0, recorder.clone()), (1, delivery), (2, recorder)],
        play: vec![0, 1, 2],
        play_urls: true,
        env: env("GAMMITY_DVR_EXTENT_S", EXTENT_S),
        ..Options::default()
    };
    options.env.extend(env("GAMMITY_TEST", "1"));
    let mut c = TestCluster::start("dvr-catchup-policy", 3, &options);
    let n1 = c.nodes[1].api();
    wait_or_dump(
        &c,
        "n1 sees 15 s recorded on n0",
        Duration::from_secs(150),
        |c| {
            ranges_of(c, 1, "n0")
                .first()
                .is_some_and(|r| r.1 - r.0 >= 15_000)
        },
    );
    let from_s = ranges_of(&c, 1, "n0")[0].0 / 1000 + 3;
    let range = format!("/dvr/cam/index-{from_s}-8.m3u8");

    // redirect (the default): the token decides.
    let no_token = fetch(n1, &range);
    assert_eq!(no_token.status, 401, "{}", no_token.text());
    assert!(no_token.header("location").is_none());
    let with = fetch(n1, &format!("{range}?token=tok"));
    assert_eq!(with.status, 302, "{}", with.text());
    assert!(with.header("location").is_some());

    // proxy: the same, and with both holders gone a refused viewer still gets the 401 of this
    // node (a request to a holder would have been a 502), so nothing was asked of them.
    set_fallback(&c, 1, "proxy", &format!("{range}?token=tok"), 200);
    let no_token = fetch(n1, &range);
    assert_eq!(no_token.status, 401, "{}", no_token.text());
    let wrong = fetch(n1, &format!("{range}?token=nope"));
    assert!(matches!(wrong.status, 401 | 403), "{}", wrong.text());
    c.stop(0);
    c.stop(2);
    for i in [0, 2] {
        c.wait_until("a holder down on n1", Duration::from_secs(20), |c| {
            c.state(1, i).as_deref() == Some("down")
        });
    }
    let refused = fetch(n1, &range);
    assert_eq!(refused.status, 401, "{}", refused.text());
}
