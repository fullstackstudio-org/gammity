//! DVR catch-up over HLS (task 10.3) and over HTTP-TS (task 10.4) with a real server on a
//! loopback port: a synthetic archive (gaps, a flagged discontinuity) -> the play router ->
//! raw HTTP requests.

#![allow(clippy::unwrap_used, clippy::needless_pass_by_value)]

use std::net::SocketAddr;
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use async_trait::async_trait;
use gammity_api::auth::PolicyDecider;
use gammity_api::{PlayState, router_with_play, serve_router};
use gammity_config::ConfigStore;
use gammity_core::access::{AccessDecider, AccessRequest, Decision};
use gammity_core::{
    SessionProtocol, SessionRegistry, SourceRegistry, Supervisor, SupervisorConfig, TaskTracker,
};
use gammity_dvr::testing::{TempDir, pattern, segment};
use gammity_dvr::{DvrConfig, DvrHandle, DvrManager, PushOutcome, RetentionConfig};
use gammity_output::PlayRegistry;
use gammity_segment::KeyDeriver;
use gammity_segment::crypto::decrypt_segment;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio_util::sync::CancellationToken;

const WAIT: Duration = Duration::from_secs(15);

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
}

async fn get(addr: SocketAddr, path: &str) -> Reply {
    get_as(addr, path, "dvr-test/1.0").await
}

async fn get_as(addr: SocketAddr, path: &str, agent: &str) -> Reply {
    request(addr, "GET", path, agent).await
}

async fn request(addr: SocketAddr, method: &str, path: &str, agent: &str) -> Reply {
    let mut s = TcpStream::connect(addr).await.unwrap();
    let req = format!(
        "{method} {path} HTTP/1.1\r\nHost: test\r\nUser-Agent: {agent}\r\nConnection: close\r\n\r\n"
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

fn now_ms() -> i64 {
    i64::try_from(
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_millis(),
    )
    .unwrap()
}

const CONFIG: &str = r#"{
  "version": 1,
  "settings": { "dvr": { "max_exports": 2 } },
  "auth": { "backends": [{ "type": "static", "id": "list", "tokens": [
      { "token": "tok-locked", "streams": ["locked"] },
      { "token": "tok-tok", "streams": ["tok"] },
      { "token": "tok-plainlocked", "streams": ["plainlocked"] } ] }] },
  "streams": [
    { "id": "news", "dvr": { "retention_h": 1, "max_clip_h": 1, "max_event_h": 1 },
      "inputs": [{ "id": "i", "type": "udp", "address": "239.0.0.1", "port": 5000 }] },
    { "id": "locked", "dvr": { "retention_h": 1,
        "play": { "backend": "list" } },
      "inputs": [{ "id": "i", "type": "udp", "address": "239.0.0.1", "port": 5001 }] },
    { "id": "tok",
      "play": { "backend": "list" },
      "dvr": { "retention_h": 1 },
      "inputs": [{ "id": "i", "type": "udp", "address": "239.0.0.1", "port": 5002 }] },
    { "id": "open",
      "play": { "backend": "list" },
      "dvr": { "retention_h": 1, "play": { "require": "none" } },
      "inputs": [{ "id": "i", "type": "udp", "address": "239.0.0.1", "port": 5003 }] },
    { "id": "enc", "dvr": { "retention_h": 1, "encryption": { "method": "aes-128", "rotate_s": 600 } },
      "inputs": [{ "id": "i", "type": "udp", "address": "239.0.0.1", "port": 5004 }] },
    { "id": "big", "dvr": { "retention_h": 1 },
      "inputs": [{ "id": "i", "type": "udp", "address": "239.0.0.1", "port": 5006 }] },
    { "id": "plain",
      "inputs": [{ "id": "i", "type": "udp", "address": "239.0.0.1", "port": 5005 }] },
    { "id": "plainlocked",
      "play": { "backend": "list" },
      "inputs": [{ "id": "i", "type": "udp", "address": "239.0.0.1", "port": 5007 }] }
  ]
}"#;

struct Fixture {
    _tmp: TempDir,
    addr: SocketAddr,
    manager: Arc<DvrManager>,
    sessions: SessionRegistry,
    deriver: Arc<KeyDeriver>,
    /// Start of the first recorded segment, Unix ms.
    t0: i64,
    /// Start of the segment after the hole.
    after_hole: i64,
    cancel: CancellationToken,
    play: PlayState,
}

impl Drop for Fixture {
    fn drop(&mut self) {
        self.cancel.cancel();
        self.manager.shutdown();
    }
}

/// 20 segments of 6 s, a 60 s hole, 15 segments, one flagged discontinuity and 10 more:
/// the newest segment ends about 10 s ago.
fn record(manager: &DvrManager, name: &str, t0: i64) -> i64 {
    let h = manager
        .open_archive(name, RetentionConfig::default())
        .unwrap();
    let mut t = t0;
    for i in 0..46u64 {
        if i == 20 {
            t += 60_000;
        }
        let mut s = segment(1880 + (i as usize % 3) * 188, i, 6000);
        s.discontinuity = i == 35;
        assert_eq!(h.push(s, t), PushOutcome::Queued);
        t += 6000;
    }
    h.flush().unwrap();
    t0 + 20 * 6000 + 60_000
}

async fn fixture(tag: &str) -> Fixture {
    fixture_with(tag, None).await
}

async fn fixture_with(tag: &str, decider: Option<Arc<dyn AccessDecider>>) -> Fixture {
    let tmp = TempDir::new(tag);
    let config_path = tmp.path().join("gammity.json");
    std::fs::write(&config_path, CONFIG).unwrap();
    let store = ConfigStore::open(&config_path).unwrap();

    let mut cfg = DvrConfig::new(tmp.path().join("dvr"));
    cfg.background = false;
    let manager = Arc::new(DvrManager::new(cfg).unwrap());
    // 46 segments plus the hole end about 10 s before now.
    let t0 = (now_ms() - (46 * 6000 + 60_000 + 10_000)) / 1000 * 1000;
    let mut after_hole = 0;
    for name in ["news", "locked", "tok", "open", "enc"] {
        after_hole = record(&manager, name, t0);
    }
    let handle = DvrHandle::new();
    handle.set(Some(Arc::clone(&manager)));

    let sessions = SessionRegistry::new();
    sessions
        .access()
        .set(decider.unwrap_or_else(|| Arc::new(PolicyDecider::new(store.clone()))));
    let play = PlayRegistry::new(sessions.clone());
    let deriver = Arc::new(KeyDeriver::from_secret([7; 32]));
    play.hls_keys().set_deriver(Arc::clone(&deriver));
    let sup = Supervisor::new(
        SourceRegistry::new(TaskTracker::new()),
        SupervisorConfig::default(),
    );
    let state = PlayState::new(play, sup.view()).with_dvr(handle, store);
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let cancel = CancellationToken::new();
    {
        let cancel = cancel.clone();
        let app = router_with_play(Some(state.clone()));
        tokio::spawn(async move {
            let _ = serve_router(listener, cancel, app).await;
        });
    }
    Fixture {
        _tmp: tmp,
        addr,
        manager,
        sessions,
        deriver,
        t0,
        after_hole,
        cancel,
        play: state,
    }
}

fn lines_with<'a>(text: &'a str, prefix: &str) -> Vec<&'a str> {
    text.lines().filter(|l| l.starts_with(prefix)).collect()
}

fn segment_uris(text: &str) -> Vec<String> {
    text.lines()
        .filter(|l| !l.starts_with('#') && !l.is_empty())
        .map(str::to_owned)
        .collect()
}

fn tag_value<'a>(text: &'a str, tag: &str) -> Option<&'a str> {
    text.lines().find_map(|l| l.strip_prefix(tag))
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn vod_playlist_segments_and_the_flussonic_alias() {
    let f = fixture("dvr-vod").await;
    let from_s = f.t0 / 1000 + 3; // inside the first segment: snaps outward
    let path = format!("/dvr/news/index-{from_s}-300.m3u8");
    let r = get(f.addr, &path).await;
    assert_eq!(r.status, 200, "{}", r.text());
    assert_eq!(
        r.header("content-type"),
        Some("application/vnd.apple.mpegurl")
    );
    assert_eq!(r.header("access-control-allow-origin"), Some("*"));
    let text = r.text();
    assert!(text.contains("#EXT-X-PLAYLIST-TYPE:VOD\n"), "{text}");
    assert!(text.ends_with("#EXT-X-ENDLIST\n"), "{text}");
    let reader = f.manager.reader("news").unwrap();
    let first = reader.segments(f.t0, f.t0 + 1).unwrap()[0];
    assert_eq!(
        tag_value(&text, "#EXT-X-MEDIA-SEQUENCE:"),
        Some(first.sequence.to_string().as_str())
    );
    let uris = segment_uris(&text);
    assert_eq!(
        uris[0],
        format!("{}.ts", f.t0),
        "snapped to the segment start"
    );
    // 300 s from t0 + 3 s: 20 segments, the hole, and the segments up to t0 + 303 s.
    assert!(uris.contains(&format!("{}.ts", f.after_hole)));
    // Two discontinuities (the hole and the flagged segment), so three program date times.
    assert_eq!(text.matches("#EXT-X-DISCONTINUITY\n").count(), 2, "{text}");
    assert_eq!(lines_with(&text, "#EXT-X-PROGRAM-DATE-TIME:").len(), 3);

    // A segment: the archived bytes, with their length and immutable caching.
    let meta = reader.segment_at(f.after_hole).unwrap().unwrap();
    let want = reader.read(&meta).unwrap().unwrap();
    let r = get(f.addr, &format!("/dvr/news/{}", uris[1])).await;
    assert_eq!(r.status, 200);
    assert_eq!(r.header("content-type"), Some("video/mp2t"));
    assert_eq!(r.header("cache-control"), Some("max-age=86400, immutable"));
    let r = get(f.addr, &format!("/dvr/news/{}.ts", f.after_hole)).await;
    assert_eq!(r.status, 200);
    assert_eq!(
        r.header("content-length"),
        Some(want.len().to_string().as_str())
    );
    assert_eq!(r.body, want.to_vec());

    // The Flussonic alias answers the same bytes.
    let alias = get(f.addr, &format!("/news/index-{from_s}-300.m3u8")).await;
    assert_eq!(alias.status, 200);
    assert_eq!(alias.body, get(f.addr, &path).await.body);
    let alias = get(f.addr, &format!("/news/{}.ts", f.after_hole)).await;
    assert_eq!(alias.body, want.to_vec());
    // A stream without an archive is not claimed by the alias; under /dvr/ it is a 404.
    let r = get(f.addr, &format!("/plain/index-{from_s}-300.m3u8")).await;
    assert_ne!(
        r.header("content-type"),
        Some("application/vnd.apple.mpegurl")
    );
    assert_eq!(
        get(f.addr, &format!("/dvr/plain/index-{from_s}-300.m3u8"))
            .await
            .status,
        404
    );

    // Empty ranges are 404; malformed names 404 under /dvr/; ranges over the policy 400.
    let before = f.t0 / 1000 - 7200;
    assert_eq!(
        get(f.addr, &format!("/dvr/news/index-{before}-60.m3u8"))
            .await
            .status,
        404
    );
    assert_eq!(get(f.addr, "/dvr/news/index-12x-60.m3u8").await.status, 404);
    assert_eq!(get(f.addr, "/dvr/news/../x.m3u8").await.status, 404);
    assert_eq!(
        get(f.addr, &format!("/dvr/news/{}.ts", f.t0 + 1))
            .await
            .status,
        404
    );
    assert_eq!(
        get(f.addr, &format!("/dvr/news/index-{from_s}-3601.m3u8"))
            .await
            .status,
        400
    );
    assert_eq!(
        get(f.addr, &format!("/dvr/news/index-{before}-now.m3u8"))
            .await
            .status,
        400
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_track_selection_travels_through_the_playlist_to_the_archived_segments() {
    let f = fixture("dvr-tracks").await;
    let from_s = f.t0 / 1000 + 3;
    let r = get(
        f.addr,
        &format!("/dvr/news/index-{from_s}-60.m3u8?token=t&tracks=a1"),
    )
    .await;
    assert_eq!(r.status, 200, "{}", r.text());
    let text = r.text();
    let uris = segment_uris(&text);
    assert!(!uris.is_empty());
    assert!(
        uris.iter().all(|u| u.ends_with(".ts?token=t&tracks=a1")),
        "{text}"
    );

    // The recorded test segments carry no PAT or PMT, so the filter cannot tell what the streams
    // are and delivers none; the answer is still honest about its own length.
    let r = get(f.addr, &format!("/dvr/news/{}", uris[0])).await;
    assert_eq!(r.status, 200);
    assert_eq!(r.header("content-type"), Some("video/mp2t"));
    assert_eq!(r.header("content-length"), Some("0"));
    assert!(r.body.is_empty());
    // Without a selection the archived bytes come back as before.
    let r = get(f.addr, &format!("/dvr/news/{}.ts", f.t0)).await;
    assert_eq!(r.status, 200);
    assert!(!r.body.is_empty());
    // A malformed selection is refused for playlist and segment alike.
    for path in [
        format!("/dvr/news/index-{from_s}-60.m3u8?tracks=a0"),
        format!("/dvr/news/{}.ts?alang=nl", f.t0),
        // Forms that cannot be filtered refuse a selection too.
        format!("/dvr/news/archive-{from_s}-30.ts?tracks=a1"),
        format!("/dvr/news/timeshift_abs-{from_s}.ts?tracks=a1"),
    ] {
        let r = get(f.addr, &path).await;
        assert_eq!(r.status, 400, "{path}");
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn event_and_sliding_playlists() {
    let f = fixture("dvr-live").await;
    // EVENT from inside the second run to the live edge.
    let from_s = f.after_hole / 1000;
    let r = get(f.addr, &format!("/dvr/news/timeshift_abs-{from_s}.m3u8")).await;
    assert_eq!(r.status, 200, "{}", r.text());
    let text = r.text();
    assert!(text.contains("#EXT-X-PLAYLIST-TYPE:EVENT\n"));
    assert!(!text.contains("ENDLIST"));
    assert_eq!(segment_uris(&text).len(), 26, "{text}");
    // The flagged discontinuity inside the range.
    assert_eq!(text.matches("#EXT-X-DISCONTINUITY\n").count(), 1);
    assert_eq!(
        get(f.addr, &format!("/dvr/news/index-{from_s}-now.m3u8"))
            .await
            .body,
        r.body
    );

    // Sliding: 5 segments ending `delay` before now. A smaller delay is a later window, and
    // the media sequence and discontinuity sequence only grow.
    let mut last = (0u64, 0u64);
    for delay in [300, 150, 60, 30] {
        let r = get(f.addr, &format!("/dvr/news/timeshift_rel-{delay}.m3u8")).await;
        assert_eq!(r.status, 200, "{}", r.text());
        let text = r.text();
        assert!(!text.contains("PLAYLIST-TYPE"));
        let uris = segment_uris(&text);
        assert!(!uris.is_empty() && uris.len() <= 5, "{text}");
        let newest: i64 = uris
            .last()
            .unwrap()
            .trim_end_matches(".ts")
            .parse()
            .unwrap();
        assert!(newest <= now_ms() - delay * 1000, "{delay}: {text}");
        assert!(newest > now_ms() - delay * 1000 - 20_000, "{delay}: {text}");
        let seq: u64 = tag_value(&text, "#EXT-X-MEDIA-SEQUENCE:")
            .unwrap()
            .parse()
            .unwrap();
        let disc: u64 = tag_value(&text, "#EXT-X-DISCONTINUITY-SEQUENCE:")
            .unwrap()
            .parse()
            .unwrap();
        assert!(seq >= last.0 && disc >= last.1, "{delay}: {text}");
        last = (seq, disc);
        assert!(text.contains("#EXT-X-PROGRAM-DATE-TIME:"));
    }
    // The newest window is after the hole and the flagged discontinuity.
    assert_eq!(last.1, 2);
    // Further back than the archive: nothing.
    assert_eq!(
        get(f.addr, "/dvr/news/timeshift_rel-99999.m3u8")
            .await
            .status,
        404
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn access_follows_the_dvr_policy_and_refusals_match_live_hls() {
    let f = fixture("dvr-access").await;
    let from_s = f.t0 / 1000;
    let file = format!("index-{from_s}-60.m3u8");

    // `dvr.play` names a backend with tokens: without one the client is refused as a live HLS client
    // would be (401 with the reason), before anything about the archive is revealed.
    let r = get(f.addr, &format!("/dvr/locked/{file}")).await;
    assert_eq!(r.status, 401, "{}", r.text());
    let missing = get(
        f.addr,
        &format!("/dvr/locked/index-{}-60.m3u8", from_s - 9999),
    )
    .await;
    assert_eq!((missing.status, missing.body), (401, r.body.clone()));
    let too_long = get(f.addr, &format!("/dvr/locked/index-{from_s}-99999.m3u8")).await;
    assert_eq!(too_long.status, 401);
    let token = "tok-locked";
    let q = format!("?token={token}");
    let r = get(f.addr, &format!("/dvr/locked/{file}{q}")).await;
    assert_eq!(r.status, 200, "{}", r.text());
    // The token travels along to the segment URIs.
    let uri = segment_uris(&r.text())[0].clone();
    assert!(uri.ends_with(&q), "{uri}");
    assert_eq!(get(f.addr, &format!("/dvr/locked/{uri}")).await.status, 200);
    // A token of another stream does not open it (refused like a live HLS client).
    let other = "tok-tok";
    let r = get(f.addr, &format!("/dvr/locked/{file}?token={other}")).await;
    assert_eq!(r.status, 403, "{}", r.text());

    // Without `dvr.play` the stream's policy applies: its token opens the archive.
    assert_eq!(get(f.addr, &format!("/dvr/tok/{file}")).await.status, 401);
    let token = "tok-tok";
    let r = get(f.addr, &format!("/dvr/tok/{file}?token={token}")).await;
    assert_eq!(r.status, 200, "{}", r.text());

    // `dvr.play` overrides a stricter stream policy.
    assert_eq!(get(f.addr, &format!("/dvr/open/{file}")).await.status, 200);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn requests_are_counted_in_one_hls_session_with_output_dvr() {
    let f = fixture("dvr-sessions").await;
    let from_s = f.t0 / 1000;
    let r = get(f.addr, &format!("/dvr/news/index-{from_s}-30.m3u8")).await;
    assert_eq!(r.status, 200);
    let mut bytes = r.body.len();
    for uri in segment_uris(&r.text()) {
        let s = get(f.addr, &format!("/dvr/news/{uri}")).await;
        assert_eq!(s.status, 200);
        bytes += s.body.len();
    }
    let list: Vec<_> = f
        .sessions
        .snapshots()
        .into_iter()
        .filter(|s| s.stream.as_str() == "news")
        .collect();
    assert_eq!(list.len(), 1, "one session for playlist and segments");
    assert_eq!(list[0].output.as_str(), "dvr");
    assert_eq!(list[0].protocol, SessionProtocol::Hls);
    let session = f.sessions.get(list[0].id).unwrap();
    assert_eq!(session.bytes_sent.get(), bytes as u64);
    // Another client (User-Agent) is another session.
    let r = get_as(
        f.addr,
        &format!("/dvr/news/index-{from_s}-30.m3u8"),
        "other/1",
    )
    .await;
    assert_eq!(r.status, 200);
    assert_eq!(
        f.sessions
            .snapshots()
            .iter()
            .filter(|s| s.stream.as_str() == "news")
            .count(),
        2
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn encrypted_archive_round_trip() {
    let f = fixture("dvr-enc").await;
    let from_s = f.t0 / 1000;
    let r = get(f.addr, &format!("/dvr/enc/index-{from_s}-30.m3u8?token=t")).await;
    assert_eq!(r.status, 200, "{}", r.text());
    let text = r.text();
    let keys = lines_with(&text, "#EXT-X-KEY:");
    let uris = segment_uris(&text);
    assert_eq!(keys.len(), uris.len(), "one key line (own IV) per segment");
    let first = keys[0];
    let period = u64::try_from(f.t0 / 1000).unwrap() / 600;
    assert!(
        first.starts_with(&format!(
            "#EXT-X-KEY:METHOD=AES-128,URI=\"key/{period}.key?token=t\",IV=0x"
        )),
        "{first}"
    );
    let iv_hex = first.rsplit("IV=0x").next().unwrap();
    let mut iv = [0u8; 16];
    for (i, b) in iv.iter_mut().enumerate() {
        *b = u8::from_str_radix(&iv_hex[2 * i..2 * i + 2], 16).unwrap();
    }
    assert_eq!(iv, f.deriver.dvr_iv("enc", u64::try_from(f.t0).unwrap()));

    // The key, then the segment decrypts to the archived bytes.
    let k = get(f.addr, &format!("/dvr/enc/key/{period}.key?token=t")).await;
    assert_eq!(k.status, 200);
    assert_eq!(k.header("cache-control"), Some("no-store"));
    assert_eq!(k.body.len(), 16);
    let key: [u8; 16] = k.body.as_slice().try_into().unwrap();
    assert_eq!(&key, f.deriver.key("enc", "dvr", period).as_bytes());
    let s = get(f.addr, &format!("/dvr/enc/{}", uris[0])).await;
    assert_eq!(s.status, 200);
    assert_eq!(
        s.header("content-length"),
        Some(s.body.len().to_string().as_str())
    );
    let reader = f.manager.reader("enc").unwrap();
    let meta = reader.segment_at(f.t0).unwrap().unwrap();
    let clear = reader.read(&meta).unwrap().unwrap();
    assert_eq!(decrypt_segment(&key, &iv, &s.body).unwrap(), clear.to_vec());

    // Keys exist only for periods inside the recorded range.
    assert_eq!(
        get(f.addr, &format!("/dvr/enc/key/{}.key", period - 10))
            .await
            .status,
        404
    );
    assert_eq!(
        get(f.addr, &format!("/dvr/enc/key/{}.key", period + 100))
            .await
            .status,
        404
    );
    // A stream without encryption has no keys.
    assert_eq!(
        get(f.addr, &format!("/dvr/news/key/{period}.key"))
            .await
            .status,
        404
    );
}

// --- HTTP-TS: clip exports, timeshift streams and the status file (task 10.4) --------------

/// The bytes of the synthetic segment `i` of `record`.
fn segment_bytes(i: u64) -> Vec<u8> {
    pattern(1880 + (i as usize % 3) * 188, i)
}

/// Opens a streaming request and reads until the response head is complete. Returns the
/// socket, the head and the body bytes that came with it.
async fn open_stream(addr: SocketAddr, path: &str) -> (TcpStream, String, Vec<u8>) {
    let mut s = TcpStream::connect(addr).await.unwrap();
    let req = format!("GET {path} HTTP/1.1\r\nHost: test\r\nUser-Agent: stream/1.0\r\n\r\n");
    s.write_all(req.as_bytes()).await.unwrap();
    let mut raw = Vec::new();
    let mut buf = [0u8; 4096];
    loop {
        let n = tokio::time::timeout(WAIT, s.read(&mut buf))
            .await
            .expect("response head")
            .unwrap();
        assert!(n > 0, "closed before the head");
        raw.extend_from_slice(&buf[..n]);
        if let Some(end) = raw.windows(4).position(|w| w == b"\r\n\r\n") {
            let head = String::from_utf8_lossy(&raw[..end]).into_owned();
            return (s, head, raw[end + 4..].to_vec());
        }
    }
}

/// Reads from a chunked stream until `want` payload bytes are in (chunk framing removed).
async fn read_chunked(s: &mut TcpStream, mut raw: Vec<u8>, want: usize) -> Vec<u8> {
    let mut out = Vec::new();
    let mut buf = [0u8; 8192];
    loop {
        // Parse as many complete chunks as `raw` holds.
        while let Some(eol) = raw.windows(2).position(|w| w == b"\r\n") {
            let size =
                usize::from_str_radix(std::str::from_utf8(&raw[..eol]).unwrap(), 16).unwrap();
            if raw.len() < eol + 2 + size + 2 {
                break;
            }
            out.extend_from_slice(&raw[eol + 2..eol + 2 + size]);
            raw.drain(..eol + 2 + size + 2);
        }
        if out.len() >= want {
            return out;
        }
        let n = tokio::time::timeout(WAIT, s.read(&mut buf))
            .await
            .expect("stream data")
            .unwrap();
        assert!(n > 0, "stream closed after {} bytes", out.len());
        raw.extend_from_slice(&buf[..n]);
    }
}

/// The payload of a complete chunked body.
fn dechunk(mut raw: &[u8]) -> Vec<u8> {
    let mut out = Vec::new();
    loop {
        let eol = raw.windows(2).position(|w| w == b"\r\n").unwrap();
        let size = usize::from_str_radix(std::str::from_utf8(&raw[..eol]).unwrap(), 16).unwrap();
        if size == 0 {
            return out;
        }
        out.extend_from_slice(&raw[eol + 2..eol + 2 + size]);
        raw = &raw[eol + 2 + size + 2..];
    }
}

async fn wait_until(what: &str, mut f: impl FnMut() -> bool) {
    let t = std::time::Instant::now();
    while !f() {
        assert!(t.elapsed() < Duration::from_secs(12), "timed out: {what}");
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_clip_export_is_an_exact_download_with_head_and_the_alias() {
    let f = fixture("dvr-export").await;
    let from_s = f.t0 / 1000;
    let path = format!("/dvr/news/archive-{from_s}-60.ts");

    // HEAD: the headers of the download, no body, no session.
    let h = request(f.addr, "HEAD", &path, "head/1").await;
    assert_eq!(h.status, 200, "{}", h.head);
    assert!(h.body.is_empty());
    assert!(f.sessions.snapshots().is_empty(), "a HEAD opens no session");

    // Ten segments are exactly [t0, t0 + 60 s).
    let want: Vec<u8> = (0..10).flat_map(segment_bytes).collect();
    let r = get(f.addr, &path).await;
    assert_eq!(r.status, 200, "{}", r.text());
    assert_eq!(r.header("content-type"), Some("video/mp2t"));
    assert_eq!(r.header("cache-control"), Some("no-store"));
    assert_eq!(
        r.header("content-disposition"),
        Some(format!("attachment; filename=\"news-{from_s}-60.ts\"").as_str())
    );
    assert_eq!(
        r.header("content-length"),
        Some(want.len().to_string().as_str())
    );
    assert_eq!(r.body, want, "exactly the archived bytes");
    assert_eq!(h.header("content-length"), r.header("content-length"));
    assert_eq!(
        h.header("content-disposition"),
        r.header("content-disposition")
    );

    // The Flussonic alias is the same download.
    let alias = get(f.addr, &format!("/news/archive-{from_s}-60.ts")).await;
    assert_eq!(alias.body, want);
    assert_eq!(
        get(f.addr, &format!("/dvr/plain/archive-{from_s}-60.ts"))
            .await
            .status,
        404
    );

    // A range that starts inside a segment snaps outward; the export is still complete.
    let r = get(f.addr, &format!("/dvr/news/archive-{}-30.ts", from_s + 3)).await;
    let want: Vec<u8> = (0..6).flat_map(segment_bytes).collect();
    assert_eq!(r.body, want);
    assert_eq!(
        r.header("content-length"),
        Some(want.len().to_string().as_str())
    );

    // Across the hole the length is unknown (a marker may be inserted), the data are there.
    let r = get(f.addr, &format!("/dvr/news/archive-{}-70.ts", from_s + 114)).await;
    assert_eq!(r.status, 200);
    assert_eq!(r.header("content-length"), None, "{}", r.head);
    assert_eq!(r.header("transfer-encoding"), Some("chunked"));
    let body = dechunk(&r.body);
    let (first, last) = (segment_bytes(19), segment_bytes(20));
    assert!(body.starts_with(&first) && body.ends_with(&last));
    assert!(body.len() <= first.len() + last.len() + 188);
    // A range that reaches past the live edge has no length either.
    let r = get(
        f.addr,
        &format!("/dvr/news/archive-{}-300.ts", f.after_hole / 1000 + 100),
    )
    .await;
    assert_eq!(r.status, 200);
    assert_eq!(r.header("content-length"), None);

    // Limits, empty ranges and methods.
    assert_eq!(
        get(f.addr, &format!("/dvr/news/archive-{from_s}-3601.ts"))
            .await
            .status,
        400
    );
    assert_eq!(
        get(
            f.addr,
            &format!("/dvr/news/archive-{}-60.ts", from_s - 7200)
        )
        .await
        .status,
        404
    );
    assert_eq!(request(f.addr, "POST", &path, "post/1").await.status, 405);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_timeshift_stream_sends_the_first_segment_at_once_and_then_waits() {
    let f = fixture("dvr-timeshift").await;
    // Starts in the last segment before the hole (6 s long): at once, then paced.
    let from_s = f.t0 / 1000 + 114;
    let (mut s, head, rest) =
        open_stream(f.addr, &format!("/dvr/news/timeshift_abs-{from_s}.ts")).await;
    let status: u16 = head.split_whitespace().nth(1).unwrap().parse().unwrap();
    assert_eq!(status, 200, "{head}");
    let lower = head.to_ascii_lowercase();
    assert!(lower.contains("content-type: video/mp2t"), "{head}");
    assert!(lower.contains("transfer-encoding: chunked"), "{head}");
    assert!(!lower.contains("content-length"), "{head}");
    let seg = segment_bytes(19);
    let t = std::time::Instant::now();
    let got = read_chunked(&mut s, rest, seg.len()).await;
    assert_eq!(got, seg);
    assert!(
        t.elapsed() < Duration::from_secs(3),
        "the first segment comes at once"
    );

    // One HTTP-TS session with output dvr, counting what was sent.
    let list: Vec<_> = f
        .sessions
        .snapshots()
        .into_iter()
        .filter(|x| x.stream.as_str() == "news")
        .collect();
    assert_eq!(list.len(), 1);
    assert_eq!(list[0].output.as_str(), "dvr");
    assert_eq!(list[0].protocol, SessionProtocol::HttpTs);
    let session = f.sessions.get(list[0].id).unwrap();
    wait_until("bytes counted", || {
        session.bytes_sent.get() >= seg.len() as u64
    })
    .await;

    // Nothing more for a while: the next segment is due after the 6 s of the first.
    let mut buf = [0u8; 4096];
    let more = tokio::time::timeout(Duration::from_secs(3), s.read(&mut buf)).await;
    assert!(more.is_err(), "the next segment is not due yet");

    // The client leaves: the session ends.
    drop(s);
    wait_until("the session ends", || f.sessions.snapshots().is_empty()).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_relative_timeshift_starts_at_the_live_edge_and_head_probes() {
    let f = fixture("dvr-timeshift-rel").await;
    // The newest segment ended about 10 s ago: a delay of 5 s is past the end of the archive.
    let head = request(f.addr, "HEAD", "/dvr/news/timeshift_rel-5.ts", "head/1").await;
    assert_eq!(head.status, 200, "{}", head.head);
    assert_eq!(head.header("content-type"), Some("video/mp2t"));
    assert!(head.body.is_empty());
    assert!(f.sessions.snapshots().is_empty());

    let (mut s, head, rest) = open_stream(f.addr, "/dvr/news/timeshift_rel-5.ts").await;
    assert!(head.starts_with("HTTP/1.1 200"), "{head}");
    // The newest recorded segment (index 45).
    let newest = segment_bytes(45);
    let got = read_chunked(&mut s, rest, newest.len()).await;
    assert_eq!(got, newest);
    drop(s);

    // Before the oldest data, within `max_event_h`: the stream starts at the oldest segment.
    let (s, head, rest) = open_stream(
        f.addr,
        &format!("/dvr/news/timeshift_abs-{}.ts", f.t0 / 1000 - 1000),
    )
    .await;
    assert!(head.starts_with("HTTP/1.1 200"), "{head}");
    let mut s = s;
    let got = read_chunked(&mut s, rest, segment_bytes(0).len()).await;
    assert_eq!(got, segment_bytes(0));
    drop(s);
    // Older than `max_event_h`: refused.
    let before = f.t0 / 1000 - 7200;
    assert_eq!(
        get(f.addr, &format!("/dvr/news/timeshift_abs-{before}.ts"))
            .await
            .status,
        400,
        "older than max_event_h"
    );
    // The Flussonic alias.
    let (s, head, _) = open_stream(f.addr, "/news/timeshift_rel-5.ts").await;
    assert!(head.starts_with("HTTP/1.1 200"), "{head}");
    drop(s);
    wait_until("sessions end", || f.sessions.snapshots().is_empty()).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn ts_forms_use_the_dvr_policy_with_protocol_http_ts() {
    let f = fixture("dvr-ts-access").await;
    let from_s = f.t0 / 1000;
    for file in [
        format!("archive-{from_s}-60.ts"),
        format!("timeshift_abs-{from_s}.ts"),
        "timeshift_rel-60.ts".to_owned(),
        "recording_status.json".to_owned(),
    ] {
        // Refused before anything about the archive is shown, also on HEAD.
        let r = get(f.addr, &format!("/dvr/locked/{file}")).await;
        assert_eq!(r.status, 401, "{file}: {}", r.text());
        let r = request(f.addr, "HEAD", &format!("/dvr/locked/{file}"), "h/1").await;
        assert_eq!(r.status, 401, "{file}");
        assert_eq!(get(f.addr, &format!("/dvr/tok/{file}")).await.status, 401);
        // `dvr.play` overrides the stricter stream policy.
        let r = request(f.addr, "HEAD", &format!("/dvr/open/{file}"), "h/1").await;
        assert_eq!(r.status, 200, "{file}");
    }
    let token = "tok-locked";
    let q = format!("?token={token}");
    let r = get(f.addr, &format!("/dvr/locked/archive-{from_s}-60.ts{q}")).await;
    assert_eq!(r.status, 200, "{}", r.text());
    assert_eq!(
        r.body.len(),
        (0..10).map(|i| segment_bytes(i).len()).sum::<usize>()
    );
    // A token of another stream does not open it.
    let other = "tok-tok";
    let r = get(
        f.addr,
        &format!("/dvr/locked/archive-{from_s}-60.ts?token={other}"),
    )
    .await;
    assert_eq!(r.status, 403);
    // Without `dvr.play` the stream's policy applies.
    let r = get(
        f.addr,
        &format!("/dvr/tok/archive-{from_s}-60.ts?token={other}"),
    )
    .await;
    assert_eq!(r.status, 200, "{}", r.text());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn recording_status_lists_the_merged_ranges_and_the_state() {
    let f = fixture("dvr-status").await;
    let r = get(f.addr, "/dvr/news/recording_status.json").await;
    assert_eq!(r.status, 200, "{}", r.text());
    assert_eq!(r.header("content-type"), Some("application/json"));
    assert_eq!(r.header("cache-control"), Some("no-store"));
    let v: serde_json::Value = serde_json::from_slice(&r.body).unwrap();
    assert_eq!(v["stream"], "news");
    assert_eq!(v["state"], "recording");
    let ranges = v["ranges"].as_array().unwrap();
    // The hole splits the archive in two ranges (the flagged discontinuity does not).
    assert_eq!(ranges.len(), 2, "{v}");
    assert_eq!(ranges[0]["from"], f.t0 / 1000);
    assert_eq!(ranges[0]["duration"], 120);
    assert_eq!(ranges[1]["from"], f.after_hole / 1000);
    assert_eq!(ranges[1]["duration"], 26 * 6);
    // HEAD, and a stream without an archive under /dvr/.
    let h = request(f.addr, "HEAD", "/dvr/news/recording_status.json", "h/1").await;
    assert_eq!(h.status, 200);
    assert_eq!(
        h.header("content-length"),
        Some(r.body.len().to_string().as_str())
    );
    assert!(h.body.is_empty());
    assert_eq!(
        get(f.addr, "/dvr/plain/recording_status.json").await.status,
        404
    );
    // The Flussonic alias answers Flussonic's shape: the span of the archive, holes inside it
    // are not told.
    let alias = get(f.addr, "/news/recording_status.json").await;
    assert_eq!(alias.status, 200, "{}", alias.text());
    assert_eq!(alias.header("content-type"), Some("application/json"));
    assert_eq!(alias.header("cache-control"), Some("no-store"));
    let last_end = ranges[1]["from"].as_i64().unwrap() + ranges[1]["duration"].as_i64().unwrap();
    let a: serde_json::Value = serde_json::from_slice(&alias.body).unwrap();
    assert_eq!(
        a,
        serde_json::json!({ "news": { "from": f.t0 / 1000, "to": last_end } })
    );
    let h = request(f.addr, "HEAD", "/news/recording_status.json", "h/1").await;
    assert_eq!(h.status, 200);
    assert_eq!(
        h.header("content-length"),
        Some(alias.body.len().to_string().as_str())
    );
    assert!(h.body.is_empty());
    // A stream without an archive answers an empty object, not a 404.
    let plain = get(f.addr, "/plain/recording_status.json").await;
    assert_eq!(plain.status, 200, "{}", plain.text());
    assert_eq!(plain.header("content-type"), Some("application/json"));
    assert_eq!(plain.text(), r#"{"plain":{}}"#);
    let h = request(f.addr, "HEAD", "/plain/recording_status.json", "h/1").await;
    assert_eq!(h.status, 200);
    assert_eq!(h.header("content-length"), Some("12"));
    assert!(h.body.is_empty());
    // An unknown stream is nobody's: not answered with JSON of this shape.
    let none = get(f.addr, "/nosuchstream/recording_status.json").await;
    assert!(!none.text().contains("nosuchstream"), "{}", none.text());
    // An archive that has no data yet: no ranges.
    let r = get(f.addr, "/dvr/big/recording_status.json").await;
    assert_eq!(r.status, 200);
    let v: serde_json::Value = serde_json::from_slice(&r.body).unwrap();
    assert_eq!(v["ranges"].as_array().unwrap().len(), 0);
    assert_eq!(v["state"], "none");
    // In Flussonic's shape that is an empty object.
    let r = get(f.addr, "/big/recording_status.json").await;
    assert_eq!(r.status, 200);
    assert_eq!(r.text(), r#"{"big":{}}"#);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_flussonic_status_is_admitted_like_the_archive() {
    let f = fixture("dvr-status-access").await;
    // With an archive: `dvr.play` (here the stream's own policy) decides, as for HLS.
    let r = get(f.addr, "/locked/recording_status.json").await;
    assert_eq!(r.status, 401, "{}", r.text());
    let r = request(f.addr, "HEAD", "/locked/recording_status.json", "h/1").await;
    assert_eq!(r.status, 401);
    let r = get(f.addr, "/locked/recording_status.json?token=tok-locked").await;
    assert_eq!(r.status, 200, "{}", r.text());
    let v: serde_json::Value = serde_json::from_slice(&r.body).unwrap();
    assert!(v["locked"]["from"].is_i64(), "{v}");
    // A token of another stream is refused like for HLS.
    let r = get(f.addr, "/locked/recording_status.json?token=tok-tok").await;
    assert_eq!(r.status, 403, "{}", r.text());
    // `dvr.play` with `require: none` opens the archive of a locked stream.
    assert_eq!(get(f.addr, "/open/recording_status.json").await.status, 200);
    // Without an archive the stream's policy applies all the same.
    let r = get(f.addr, "/plainlocked/recording_status.json").await;
    assert_eq!(r.status, 401, "{}", r.text());
    let r = get(
        f.addr,
        "/plainlocked/recording_status.json?token=tok-plainlocked",
    )
    .await;
    assert_eq!(r.status, 200, "{}", r.text());
    assert_eq!(r.text(), r#"{"plainlocked":{}}"#);
    let r = get(
        f.addr,
        "/plainlocked/recording_status.json?token=tok-locked",
    )
    .await;
    assert_eq!(r.status, 403, "{}", r.text());
    // The same refusal as a refused HLS client of the stream.
    let hls = get(f.addr, "/dvr/locked/index-1796040000-60.m3u8").await;
    assert_eq!(hls.status, 401);
    // Other methods.
    let r = request(f.addr, "POST", "/plain/recording_status.json", "p/1").await;
    assert_eq!(r.status, 405, "{}", r.text());
    assert_eq!(r.header("allow"), Some("GET, HEAD, OPTIONS"));
    let r = request(f.addr, "OPTIONS", "/plain/recording_status.json", "o/1").await;
    assert_eq!(r.status, 204);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn exports_are_limited_and_a_client_that_does_not_read_is_dropped() {
    let f = fixture("dvr-export-limit").await;
    // Three 12 MB segments, far more than the socket buffers hold.
    let h = f
        .manager
        .open_archive("big", RetentionConfig::default())
        .unwrap();
    let start = (now_ms() - 60_000) / 1000 * 1000;
    for i in 0..3u64 {
        let t = start + i as i64 * 6000;
        assert_eq!(
            h.push(segment(12 * 1024 * 1024, 100 + i, 6000), t),
            PushOutcome::Queued
        );
    }
    h.flush().unwrap();
    let path = format!("/dvr/big/archive-{}-18.ts", start / 1000);

    // Two exports whose clients read nothing take both places (`max_exports` is 2).
    let (c1, head, _) = open_stream(f.addr, &path).await;
    assert!(head.starts_with("HTTP/1.1 200"), "{head}");
    let (c2, _, _) = open_stream(f.addr, &path).await;
    wait_until("two sessions", || f.sessions.snapshots().len() == 2).await;
    let from_s = f.t0 / 1000;
    let r = get(f.addr, &format!("/dvr/news/archive-{from_s}-60.ts")).await;
    assert_eq!(r.status, 429, "{}", r.text());
    assert_eq!(r.header("retry-after"), Some("5"));
    // A timeshift stream is not an export: the limit does not apply to it.
    let (c3, head, _) = open_stream(f.addr, "/dvr/news/timeshift_rel-5.ts").await;
    assert!(head.starts_with("HTTP/1.1 200"), "{head}");
    drop(c3);

    // After the stall limit (5 s) the stuck clients are closed as slow consumers and their
    // places are free again.
    let t = std::time::Instant::now();
    wait_until("the stuck exports end", || {
        f.sessions
            .snapshots()
            .iter()
            .all(|s| s.stream.as_str() != "big")
    })
    .await;
    assert!(t.elapsed() >= Duration::from_secs(2), "{:?}", t.elapsed());
    let r = get(f.addr, &format!("/dvr/news/archive-{from_s}-60.ts")).await;
    assert_eq!(r.status, 200, "{}", r.text());
    drop((c1, c2));
}

/// Admits everybody with a session limit and re-checks; `revoke` turns the next re-check into
/// a refusal.
#[derive(Debug)]
struct Supervised {
    max: Option<Duration>,
    recheck: Option<Duration>,
    revoke: Arc<std::sync::atomic::AtomicBool>,
}

#[async_trait]
impl AccessDecider for Supervised {
    async fn decide(&self, request: &AccessRequest) -> Decision {
        if request.recheck && self.revoke.load(std::sync::atomic::Ordering::SeqCst) {
            return Decision::forbidden("revoked");
        }
        let mut d = Decision::allow(None);
        d.max_duration = self.max;
        d.recheck = self.recheck;
        d
    }
}

/// True when the peer has closed the connection (or reset it) within `within`.
async fn closed_within(s: &mut TcpStream, within: Duration) -> bool {
    let mut buf = [0u8; 65536];
    let t = std::time::Instant::now();
    while t.elapsed() < within {
        match tokio::time::timeout(within - t.elapsed(), s.read(&mut buf)).await {
            Ok(Ok(0) | Err(_)) => return true,
            Ok(Ok(_)) => {}
            Err(_) => return false,
        }
    }
    false
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn timeshift_sessions_end_at_max_duration() {
    let decider = Supervised {
        max: Some(Duration::from_millis(800)),
        recheck: None,
        revoke: Arc::default(),
    };
    let f = fixture_with("dvr-ts-max", Some(Arc::new(decider))).await;
    let (mut s, head, _) = open_stream(f.addr, "/dvr/news/timeshift_rel-5.ts").await;
    assert!(head.starts_with("HTTP/1.1 200"), "{head}");
    assert_eq!(f.sessions.snapshots().len(), 1);
    assert!(closed_within(&mut s, Duration::from_secs(5)).await);
    wait_until("the session ends", || f.sessions.snapshots().is_empty()).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn timeshift_sessions_are_rechecked_and_closed_when_revoked() {
    let revoke = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let decider = Supervised {
        max: None,
        recheck: Some(Duration::from_millis(200)),
        revoke: Arc::clone(&revoke),
    };
    let f = fixture_with("dvr-ts-recheck", Some(Arc::new(decider))).await;
    let (mut s, head, _) = open_stream(f.addr, "/dvr/news/timeshift_rel-5.ts").await;
    assert!(head.starts_with("HTTP/1.1 200"), "{head}");
    // Still admitted at the re-checks.
    assert!(!closed_within(&mut s, Duration::from_millis(900)).await);
    assert_eq!(f.sessions.snapshots().len(), 1);
    revoke.store(true, std::sync::atomic::Ordering::SeqCst);
    assert!(closed_within(&mut s, Duration::from_secs(5)).await);
    wait_until("the session ends", || f.sessions.snapshots().is_empty()).await;
}

// ---- peer mode (task 15L.8) -------------------------------------------------------------

async fn peer_get(f: &Fixture, stream: &str, file: &str, peer: &str) -> (u16, String, Vec<u8>) {
    use http_body_util::BodyExt;
    let r = f
        .play
        .serve_dvr_peer(
            stream,
            file,
            peer,
            0,
            1000,
            &axum::http::Method::GET,
            &axum::http::HeaderMap::new(),
        )
        .await;
    let status = r.status().as_u16();
    let ct = r
        .headers()
        .get("content-type")
        .and_then(|v| v.to_str().ok())
        .unwrap_or("")
        .to_owned();
    let body = r.into_body().collect().await.unwrap().to_bytes().to_vec();
    (status, ct, body)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn peer_mode_records_no_session_and_never_encrypts() {
    let f = fixture("dvr-peer").await;
    let from_s = f.t0 / 1000;
    // An encrypted archive: the peer gets clear segments and no key tags.
    let (status, ct, body) = peer_get(&f, "enc", &format!("index-{from_s}-60.m3u8"), "edge").await;
    assert_eq!(status, 200);
    assert_eq!(ct, "application/vnd.apple.mpegurl");
    let text = String::from_utf8(body).unwrap();
    assert!(!text.contains("EXT-X-KEY"), "{text}");
    let uris = segment_uris(&text);
    assert!(!uris.is_empty());
    assert!(uris.iter().all(|u| !u.contains('?')), "{uris:?}");
    let (status, _, body) = peer_get(&f, "enc", &uris[0], "edge").await;
    assert_eq!(status, 200);
    let segment = body;
    // No key route for a peer, not even on an encrypted archive.
    let (status, _, _) = peer_get(&f, "enc", "key/0.key", "edge").await;
    assert_eq!(status, 404);
    // The play policy of the archive does not apply to a peer (its grant does).
    let (status, _, _) = peer_get(&f, "locked", &format!("index-{from_s}-60.m3u8"), "edge").await;
    assert_eq!(status, 200);
    let (status, _, _) = peer_get(&f, "news", "recording_status.json", "edge").await;
    assert_eq!(status, 200);
    let (status, _, body) = peer_get(&f, "news", &format!("archive-{from_s}-60.ts"), "edge").await;
    assert_eq!(status, 200);
    assert!(!body.is_empty());
    // Nothing of it is a viewer session.
    assert_eq!(f.sessions.snapshots().len(), 0);
    // The limits of the archive stay: max_clip_h of "news" is 1 hour.
    let (status, _, _) = peer_get(&f, "news", &format!("index-{from_s}-7200.m3u8"), "edge").await;
    assert_eq!(status, 400);
    // The Flussonic alias does not exist here: only file names.
    let (status, _, _) = peer_get(&f, "news", "../news/recording_status.json", "edge").await;
    assert_eq!(status, 404);
    // The segment has the bytes of the clear archive of the same recording.
    let clear = get(f.addr, &format!("/dvr/news/{}", uris[0])).await;
    assert_eq!(clear.status, 200);
    assert_eq!(segment, clear.body, "the segment is clear");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn peer_exports_are_counted_per_peer() {
    let f = fixture("dvr-peer-exports").await;
    let from_s = f.t0 / 1000;
    let file = format!("archive-{from_s}-60.ts");
    let open = |peer: &'static str| {
        let play = f.play.clone();
        let file = file.clone();
        async move {
            play.serve_dvr_peer(
                "news",
                &file,
                peer,
                0,
                1000,
                &axum::http::Method::GET,
                &axum::http::HeaderMap::new(),
            )
            .await
        }
    };
    // Two exports of peer "a" that nobody reads take both of its places (max_exports 2).
    let a1 = open("a").await;
    let a2 = open("a").await;
    assert_eq!((a1.status().as_u16(), a2.status().as_u16()), (200, 200));
    let a3 = open("a").await;
    assert_eq!(a3.status().as_u16(), 429);
    // Another peer and the viewers have places of their own.
    let b1 = open("b").await;
    assert_eq!(b1.status().as_u16(), 200);
    let r = get(f.addr, &format!("/dvr/news/{file}")).await;
    assert_eq!(r.status, 200, "{}", r.text());
    drop((a1, a2, b1));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_revoked_peer_loses_its_timeshift_stream_and_streams_are_bounded() {
    use http_body_util::BodyExt;
    let f = fixture("dvr-peer-revoke").await;
    let open = |peer: &'static str, max_streams: u32| {
        let play = f.play.clone();
        async move {
            play.serve_dvr_peer(
                "news",
                "timeshift_rel-60.ts",
                peer,
                0,
                max_streams,
                &axum::http::Method::GET,
                &axum::http::HeaderMap::new(),
            )
            .await
        }
    };
    let edge = open("edge", 1).await;
    assert_eq!(edge.status().as_u16(), 200);
    // `max_streams` of the peer bounds its timeshift streams (not the request permits).
    assert_eq!(open("edge", 1).await.status().as_u16(), 503);
    let other = open("other", 1).await;
    assert_eq!(other.status().as_u16(), 200);
    // The grant of "edge" is revoked: its stream ends with `grant_revoked`, the other stays.
    let ended = f.play.close_dvr_peer_streams(|peer, _| peer == "edge");
    assert_eq!(ended, 1);
    let mut body = edge.into_body();
    let err = loop {
        match tokio::time::timeout(WAIT, body.frame())
            .await
            .expect("the body ends")
        {
            Some(Ok(_)) => {}
            Some(Err(e)) => break e.to_string(),
            None => panic!("the stream ended without an error"),
        }
    };
    assert!(err.contains("grant_revoked"), "{err}");
    assert_eq!(f.play.close_dvr_peer_streams(|peer, _| peer == "edge"), 0);
    // A place of "edge" is free again; the other peer's stream still runs.
    assert_eq!(open("edge", 1).await.status().as_u16(), 200);
    drop(other);
}
