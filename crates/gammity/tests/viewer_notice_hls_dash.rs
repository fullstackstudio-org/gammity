//! `on_limit: "notice"` on HLS and DASH end to end: a viewer over its stream limit keeps its
//! playlist (manifest) URLs, which go on with the notice stream `slate` after a discontinuity
//! (DASH: a new period) for `notice_s`, after which its requests are refused. Checked with
//! TS and fMP4 HLS and with DASH: the old session ends as `replaced_by_newer_session`, a
//! session of the notice stream serves the same client, the media sequence stays monotonic
//! (every segment keeps its number and discontinuity sequence over reloads), the notice files
//! download with the same token, and ffmpeg (when installed) keeps reading across the switch.

#![allow(clippy::unwrap_used, clippy::expect_used)]

mod common;

use std::collections::HashMap;
use std::process::Stdio;
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use axum::http::{Method, StatusCode};
use common::{Server, fixture};
use gammity_api::auth::viewer_token::{Claims, Key, Keyring};
use gammity_config::model::{SigningAlg, SigningKey};
use gammity_config::secret::Secret;
use gammity_core::Session;

const SECRET: &str = "test-secret-of-at-least-32-characters!";
const WAIT: Duration = Duration::from_secs(20);
const REPLACED: &str = "replaced_by_newer_session";
const NOTICE_S: u64 = 8;

fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_secs()
}

fn config() -> String {
    let file = fixture("h264_aac_spts.ts");
    let input = format!(r#"[{{ "type": "file", "id": "f", "path": "{file}" }}]"#);
    let outputs = r#"[
        { "type": "hls", "id": "hls", "segment_s": 1, "window": 4 },
        { "type": "hls", "id": "hlsf", "segment_s": 1, "window": 4, "container": "fmp4",
          "path": "/hlsf/{id}" },
        { "type": "dash", "id": "dash", "segment_s": 1, "window": 4 } ]"#;
    format!(
        r#"{{ "version": 1,
          "auth": {{
            "play": {{ "backend": "noticed" }},
            "backends": [
              {{ "type": "signed", "id": "noticed",
                 "keys": [{{ "kid": "n1", "secret": "{SECRET}" }}],
                 "limits": {{ "max_streams": 1, "on_limit": "notice", "notice_stream": "slate",
                              "notice_s": {NOTICE_S} }} }}
            ] }},
          "streams": [
            {{ "id": "n", "inputs": {input}, "outputs": {outputs} }},
            {{ "id": "slate", "inputs": {input}, "outputs": {outputs} }}
          ] }}"#
    )
}

/// A token of viewer `fay` (limit 1, notice).
fn token(jti: &str) -> String {
    token_of("fay", jti)
}

/// A token of `viewer` (limit 1, notice).
fn token_of(viewer: &str, jti: &str) -> String {
    let keyring = Keyring::new(vec![
        Key::from_config(&SigningKey {
            kid: "n1".to_owned(),
            alg: SigningAlg::Hs256,
            secret: Some(Secret::new(SECRET)),
            public_key: None,
            created: None,
            retire_at: None,
        })
        .unwrap(),
    ]);
    keyring.keys()[0]
        .sign(&Claims {
            exp: now() + 600,
            sub: Some(viewer.to_owned()),
            jti: Some(jti.to_owned()),
            ..Claims::default()
        })
        .unwrap()
}

async fn wait(what: &str, mut f: impl FnMut() -> bool) {
    let deadline = tokio::time::Instant::now() + WAIT;
    while tokio::time::Instant::now() < deadline {
        if f() {
            return;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    panic!("timed out waiting for: {what}");
}

async fn on_air(s: &Server, ids: &[&str]) {
    for id in ids {
        s.wait_until("streams on air", async |s| {
            s.row(id).await["status"] == "onair"
        })
        .await;
    }
}

/// The live session of stream `stream` on `protocol` for user `fay`.
fn session_of(s: &Server, stream: &str, protocol: &str) -> Option<Arc<Session>> {
    s.sessions.list().into_iter().find(|x| {
        x.stream().as_str() == stream
            && x.protocol().as_str() == protocol
            && x.user() == Some("fay")
            && !x.is_closed()
    })
}

/// GETs `uri` until it answers 200 (an output that is starting answers 503).
async fn get_ok(s: &Server, uri: &str) -> String {
    let deadline = tokio::time::Instant::now() + WAIT;
    loop {
        let r = s.get(uri).await;
        if r.status == StatusCode::OK {
            return r.text;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "{uri}: {} {}",
            r.status,
            r.text
        );
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
}

/// One segment of a media playlist: its URI, number (by position), discontinuity sequence
/// number, whether a discontinuity precedes it and the `EXT-X-MAP` URI in effect.
#[derive(Debug, Clone)]
struct Item {
    uri: String,
    number: u64,
    disc: u64,
    discontinuity: bool,
    map: Option<String>,
}

fn attr<'a>(line: &'a str, name: &str) -> Option<&'a str> {
    let at = line.find(&format!("{name}=\""))? + name.len() + 2;
    line[at..].split('"').next()
}

fn media(text: &str) -> Vec<Item> {
    let value = |tag: &str| {
        text.lines()
            .find_map(|l| l.strip_prefix(tag))
            .and_then(|v| v.trim().parse::<u64>().ok())
            .unwrap_or_else(|| panic!("{tag} missing in\n{text}"))
    };
    let mut number = value("#EXT-X-MEDIA-SEQUENCE:");
    let mut disc = value("#EXT-X-DISCONTINUITY-SEQUENCE:");
    let mut map = None;
    let mut pending = false;
    let mut out = Vec::new();
    for line in text.lines().filter(|l| !l.is_empty()) {
        if line == "#EXT-X-DISCONTINUITY" {
            pending = true;
            disc += 1;
        } else if line.starts_with("#EXT-X-MAP:") {
            map = attr(line, "URI").map(str::to_owned);
        } else if !line.starts_with('#') {
            out.push(Item {
                uri: line.to_owned(),
                number,
                disc,
                discontinuity: std::mem::take(&mut pending),
                map: map.clone(),
            });
            number += 1;
        }
    }
    out
}

/// Every segment keeps its number and discontinuity sequence number over the reloads of a
/// playlist, and the media sequence never goes back.
#[derive(Default)]
struct Numbering {
    seen: HashMap<String, (u64, u64)>,
    first: u64,
}

impl Numbering {
    fn check(&mut self, items: &[Item]) {
        if let Some(first) = items.first() {
            assert!(first.number >= self.first, "the media sequence went back");
            self.first = first.number;
        }
        for i in items {
            let was = *self.seen.entry(i.uri.clone()).or_insert((i.number, i.disc));
            assert_eq!(was, (i.number, i.disc), "{} renumbered", i.uri);
        }
    }
}

fn url(s: &Server, path: &str) -> String {
    format!("http://{}{path}", s.addr)
}

fn have(tool: &str) -> bool {
    std::process::Command::new(tool)
        .arg("-version")
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .is_ok_and(|st| st.success())
}

/// ffmpeg reading `url` (copying everything to a null muxer), its log in `log`.
fn ffmpeg_reading(url: &str, log: &std::path::Path) -> Option<tokio::process::Child> {
    if !have("ffmpeg") {
        eprintln!("ffmpeg not checked: no ffmpeg on this machine");
        return None;
    }
    let file = std::fs::File::create(log).unwrap();
    Some(
        tokio::process::Command::new("ffmpeg")
            .args(["-nostdin", "-loglevel", "verbose", "-i", url])
            .args(["-map", "0", "-c", "copy", "-f", "null", "-"])
            .stdout(Stdio::null())
            .stderr(file)
            .kill_on_drop(true)
            .spawn()
            .unwrap(),
    )
}

async fn log_shows(log: &std::path::Path, what: &str) {
    let deadline = tokio::time::Instant::now() + WAIT;
    loop {
        let text = std::fs::read_to_string(log).unwrap_or_default();
        if text.contains(what) {
            return;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "ffmpeg did not get to `{what}`:\n{text}"
        );
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

/// Opens a newer session of `fay` on `path` with another token: the older one switches.
async fn switch(s: &Server, path: &str, old: &Arc<Session>) -> Arc<Session> {
    get_ok(s, &format!("{path}?token={}", token("newer"))).await;
    wait("the older session switches", || old.is_closed()).await;
    assert_eq!(old.close_reason(), Some(REPLACED));
    let notice = s
        .sessions
        .list()
        .into_iter()
        .find(|x| x.stream().as_str() == "slate" && x.user() == Some("fay") && !x.is_closed())
        .expect("a session of the notice stream for the switched client");
    assert_eq!(notice.viewer(), None, "the notice session does not count");
    assert_eq!(notice.protocol(), old.protocol());
    assert_eq!(notice.remote(), old.remote(), "the same client");
    notice
}

/// After `notice_s` the notice session ends and the old token is refused.
async fn notice_ends(s: &Server, notice: &Arc<Session>, uri: &str) {
    wait("the notice ends", || notice.is_closed()).await;
    assert_eq!(notice.close_reason(), Some("max_duration"));
    let r = s.get(uri).await;
    assert_eq!(r.status, StatusCode::FORBIDDEN, "{}", r.text);
}

/// The common HLS part: `master` is what the player opens, `playlist` the media playlist of
/// the old session (in `dir`); checks it across the switch until the notice ends.
async fn hls_across_the_switch(
    s: &Server,
    master: &str,
    dir: &str,
    playlist: &str,
    log_name: &str,
) {
    let t = token("older");
    let q = format!("?token={t}");
    // The session opens; ffmpeg reads the playlist as the same client (same token).
    get_ok(s, &format!("{master}{q}")).await;
    let old = session_of(s, "n", "hls").expect("the HLS session");
    let log = s.dir.join(log_name);
    let mut ffmpeg = ffmpeg_reading(&url(s, &format!("{master}{q}")), &log);
    if ffmpeg.is_some() {
        log_shows(&log, &format!("{dir}/")).await;
    }
    let mut numbering = Numbering::default();
    let before = media(&get_ok(s, &format!("{dir}/{playlist}{q}")).await);
    numbering.check(&before);
    let last_old = before.last().unwrap().clone();

    let notice = switch(s, master, &old).await;

    // The playlist goes on: the old segments up to the switch, a discontinuity, the notice.
    let items = media(&get_ok(s, &format!("{dir}/{playlist}{q}")).await);
    numbering.check(&items);
    let first = items
        .iter()
        .position(|i| i.uri.starts_with("notice/"))
        .expect("notice segments after the switch");
    assert!(items[first].discontinuity, "{items:?}");
    assert!(items[first].number > last_old.number, "{items:?}");
    assert!(
        items[..first].iter().all(|i| !i.uri.starts_with("notice/")),
        "{items:?}"
    );
    assert!(
        items.iter().all(|i| i.uri.ends_with(&q)),
        "the token goes along"
    );
    // The notice files download with the same token (and count for the notice session).
    let sent = notice.bytes_sent.get();
    for item in &items[first..] {
        if let Some(map) = &item.map {
            assert!(map.starts_with("notice/"), "{map}");
            get_ok(s, &format!("{dir}/{map}")).await;
        }
        assert!(!get_ok(s, &format!("{dir}/{}", item.uri)).await.is_empty());
    }
    assert!(notice.bytes_sent.get() > sent);
    // ffmpeg reads on, into the notice.
    if ffmpeg.is_some() {
        log_shows(&log, &format!("{dir}/notice/")).await;
    }
    // Reloads keep the numbering, while the old segments leave the window.
    let deadline = tokio::time::Instant::now() + Duration::from_secs(NOTICE_S - 2);
    while tokio::time::Instant::now() < deadline {
        let r = s.get(&format!("{dir}/{playlist}{q}")).await;
        if r.status != StatusCode::OK {
            break;
        }
        numbering.check(&media(&r.text));
        tokio::time::sleep(Duration::from_millis(500)).await;
    }
    notice_ends(s, &notice, &format!("{dir}/{playlist}{q}")).await;
    if let Some(child) = ffmpeg.as_mut() {
        let _ = child.kill().await;
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_ts_hls_session_goes_on_with_the_notice_stream() {
    let s = Server::start("notice-hls-ts", &config()).await;
    on_air(&s, &["n", "slate"]).await;
    get_ok(
        &s,
        &format!("/hls/slate/index.m3u8?token={}", token_of("sam", "warm")),
    )
    .await;
    hls_across_the_switch(
        &s,
        "/hls/n/index.m3u8",
        "/hls/n",
        "index.m3u8",
        "ffmpeg-ts.log",
    )
    .await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_fmp4_hls_session_goes_on_with_the_notice_stream() {
    let s = Server::start("notice-hls-fmp4", &config()).await;
    on_air(&s, &["n", "slate"]).await;
    get_ok(
        &s,
        &format!("/hlsf/slate/video.m3u8?token={}", token_of("sam", "warm")),
    )
    .await;
    hls_across_the_switch(
        &s,
        "/hlsf/n/index.m3u8",
        "/hlsf/n",
        "video.m3u8",
        "ffmpeg-fmp4.log",
    )
    .await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_dash_session_goes_on_with_a_period_of_the_notice_stream() {
    let s = Server::start("notice-dash", &config()).await;
    on_air(&s, &["n", "slate"]).await;
    get_ok(
        &s,
        &format!("/dash/slate/manifest.mpd?token={}", token_of("sam", "warm")),
    )
    .await;
    let t = token("older");
    let q = format!("?token={t}");
    let manifest = format!("/dash/n/manifest.mpd{q}");
    let before = get_ok(&s, &manifest).await;
    assert!(!before.contains("notice"));
    let old = session_of(&s, "n", "dash").expect("the DASH session");
    let ast = attr(&before, "availabilityStartTime").unwrap().to_owned();

    let probe = |label: &str| {
        let out = std::process::Command::new("ffprobe")
            .args([
                "-v",
                "error",
                "-show_entries",
                "stream=codec_type",
                "-of",
                "csv",
            ])
            .arg(url(&s, &manifest))
            .output()
            .unwrap();
        if !out.status.success() {
            eprintln!(
                "ffprobe {label} the switch: {}",
                String::from_utf8_lossy(&out.stderr)
            );
        }
        out.status.success()
    };
    let probed_before = have("ffprobe") && probe("before");

    let notice = switch(&s, "/dash/n/manifest.mpd", &old).await;

    let after = get_ok(&s, &manifest).await;
    assert_eq!(attr(&after, "availabilityStartTime"), Some(ast.as_str()));
    let periods: Vec<&str> = after
        .lines()
        .filter(|l| l.trim_start().starts_with("<Period "))
        .collect();
    let last = periods.last().unwrap();
    assert!(attr(last, "id").unwrap().starts_with("notice"), "{after}");
    // The notice period starts where the old one's segments end, after them.
    let old_period = periods
        .iter()
        .rev()
        .find(|p| attr(p, "id").unwrap().starts_with('p'));
    if let Some(p) = old_period {
        let secs = |p: &str| {
            attr(p, "start")
                .unwrap()
                .trim_start_matches("PT")
                .trim_end_matches('S')
                .parse::<f64>()
                .unwrap()
        };
        assert!(secs(last) > secs(p), "{after}");
    }
    // The notice files download with the same token.
    let notice_part = &after[after.find(last).unwrap()..];
    let init = attr(notice_part, "initialization")
        .unwrap()
        .replace("&amp;", "&");
    let media_t = attr(notice_part, "media").unwrap().replace("&amp;", "&");
    let start: u64 = attr(notice_part, "startNumber").unwrap().parse().unwrap();
    assert!(init.starts_with("notice/") && init.ends_with(&q), "{init}");
    let sent = notice.bytes_sent.get();
    get_ok(&s, &format!("/dash/n/{init}")).await;
    get_ok(
        &s,
        &format!(
            "/dash/n/{}",
            media_t.replace("$Number$", &start.to_string())
        ),
    )
    .await;
    assert!(notice.bytes_sent.get() > sent);
    // A notice file that does not exist is not found.
    let r = s
        .call(
            Method::GET,
            &format!("/dash/n/notice/x/1.m4s{q}"),
            "127.0.0.1",
            &[],
        )
        .await;
    assert_eq!(r.status, StatusCode::NOT_FOUND);
    // ffprobe reads the spliced manifest as it reads the plain one (when this ffmpeg has
    // a DASH demuxer that reads gammity's manifests at all).
    if probed_before {
        assert!(probe("after"), "ffprobe reads the spliced manifest");
    }
    // The player keeps polling the manifest until the notice ends.
    let deadline = tokio::time::Instant::now() + Duration::from_secs(NOTICE_S + 5);
    while !notice.is_closed() && tokio::time::Instant::now() < deadline {
        let r = s.get(&manifest).await;
        if r.status != StatusCode::OK {
            break;
        }
        tokio::time::sleep(Duration::from_millis(500)).await;
    }
    notice_ends(&s, &notice, &manifest).await;
}
