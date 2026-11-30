//! DVR catch-up over HLS (task 10.3) with a real server on a loopback port: a synthetic
//! archive (gaps, a flagged discontinuity) -> the play router -> raw HTTP requests.

#![allow(clippy::unwrap_used, clippy::needless_pass_by_value)]

use std::net::SocketAddr;
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use gammity_api::auth::PolicyDecider;
use gammity_api::auth::sign_play_token;
use gammity_api::{PlayState, router_with_play, serve_router};
use gammity_config::ConfigStore;
use gammity_core::{
    SessionProtocol, SessionRegistry, SourceRegistry, Supervisor, SupervisorConfig, TaskTracker,
};
use gammity_dvr::testing::{TempDir, segment};
use gammity_dvr::{DvrConfig, DvrHandle, DvrManager, PushOutcome, RetentionConfig};
use gammity_output::PlayRegistry;
use gammity_segment::KeyDeriver;
use gammity_segment::crypto::decrypt_segment;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio_util::sync::CancellationToken;

const WAIT: Duration = Duration::from_secs(15);
const SECRET: &str = "dvr-test-secret";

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
    let mut s = TcpStream::connect(addr).await.unwrap();
    let req = format!(
        "GET {path} HTTP/1.1\r\nHost: test\r\nUser-Agent: {agent}\r\nConnection: close\r\n\r\n"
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
  "streams": [
    { "id": "news", "dvr": { "retention_h": 1, "max_clip_h": 1, "max_event_h": 1 },
      "inputs": [{ "id": "i", "type": "udp", "address": "239.0.0.1", "port": 5000 }] },
    { "id": "locked", "dvr": { "retention_h": 1,
        "play": { "require": "token", "token_secret": "dvr-test-secret" } },
      "inputs": [{ "id": "i", "type": "udp", "address": "239.0.0.1", "port": 5001 }] },
    { "id": "tok",
      "play": { "require": "token", "token_secret": "dvr-test-secret" },
      "dvr": { "retention_h": 1 },
      "inputs": [{ "id": "i", "type": "udp", "address": "239.0.0.1", "port": 5002 }] },
    { "id": "open",
      "play": { "require": "token", "token_secret": "dvr-test-secret" },
      "dvr": { "retention_h": 1, "play": { "require": "none" } },
      "inputs": [{ "id": "i", "type": "udp", "address": "239.0.0.1", "port": 5003 }] },
    { "id": "enc", "dvr": { "retention_h": 1, "encryption": { "method": "aes-128", "rotate_s": 600 } },
      "inputs": [{ "id": "i", "type": "udp", "address": "239.0.0.1", "port": 5004 }] },
    { "id": "plain",
      "inputs": [{ "id": "i", "type": "udp", "address": "239.0.0.1", "port": 5005 }] }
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
        .set(Arc::new(PolicyDecider::new(store.clone())));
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
        let app = router_with_play(Some(state));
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
    let expires = u64::try_from(now_ms() / 1000 + 600).unwrap();

    // `dvr.play` requires a token: without one the client is refused as a live HLS client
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
    let token = sign_play_token(SECRET.as_bytes(), "locked", expires, None);
    let q = format!("?token={token}&expires={expires}");
    let r = get(f.addr, &format!("/dvr/locked/{file}{q}")).await;
    assert_eq!(r.status, 200, "{}", r.text());
    // The token travels along to the segment URIs.
    let uri = segment_uris(&r.text())[0].clone();
    assert!(uri.ends_with(&q), "{uri}");
    assert_eq!(get(f.addr, &format!("/dvr/locked/{uri}")).await.status, 200);
    // A token of another stream does not open it (refused like a live HLS client).
    let other = sign_play_token(SECRET.as_bytes(), "tok", expires, None);
    let r = get(
        f.addr,
        &format!("/dvr/locked/{file}?token={other}&expires={expires}"),
    )
    .await;
    assert_eq!(r.status, 401, "{}", r.text());

    // Without `dvr.play` the stream's policy applies: its token opens the archive.
    assert_eq!(get(f.addr, &format!("/dvr/tok/{file}")).await.status, 401);
    let token = sign_play_token(SECRET.as_bytes(), "tok", expires, None);
    let r = get(
        f.addr,
        &format!("/dvr/tok/{file}?token={token}&expires={expires}"),
    )
    .await;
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
