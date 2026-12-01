//! The HLS routes of the play router with a real server on a loopback port: mock source ->
//! passthrough stream -> HLS output -> HTTP client (raw TCP, and `ffprobe` when installed).

#![allow(clippy::unwrap_used, clippy::needless_pass_by_value)]

use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;

use gammity_api::{PlayState, router_with_play, serve_router};
use gammity_config::model::HlsOutput;
use gammity_core::access::{AccessDecider, AccessProtocol, AccessRequest, Decision};
use gammity_core::mock::{MockSourceFactory, wait_until};
use gammity_core::{
    ApplyPlan, OutputId, OutputSpec, SessionProtocol, SessionRegistry, SourceRegistry, Supervisor,
    SupervisorConfig, TaskTracker,
};
use gammity_output::testing::{
    ffprobe_available, probe_codecs, read_fixture, spawn_feeder, stream_spec,
};
use gammity_output::{HlsFactory, PlayRegistry};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio_util::sync::CancellationToken;

/// Allows only `?token=good`, as user `alice`, and only for HLS.
#[derive(Debug)]
struct TokenOnly;

#[async_trait::async_trait]
impl AccessDecider for TokenOnly {
    async fn decide(&self, request: &AccessRequest) -> Decision {
        if request.protocol == AccessProtocol::Hls && request.token.as_deref() == Some("good") {
            Decision::allow(Some("alice".into()))
        } else {
            Decision::unauthorized("token required")
        }
    }
}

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

async fn request(addr: SocketAddr, method: &str, path: &str) -> Reply {
    let mut s = TcpStream::connect(addr).await.unwrap();
    let req = format!(
        "{method} {path} HTTP/1.1\r\nHost: test\r\nUser-Agent: hls-test/2.0\r\nConnection: close\r\n\r\n"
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

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn hls_playlist_and_segments_over_http() {
    let sessions = SessionRegistry::new();
    let play = PlayRegistry::new(sessions.clone());
    let cfg: HlsOutput =
        serde_json::from_value(serde_json::json!({ "id": "hls", "segment_s": 1, "window": 3 }))
            .unwrap();
    let spec = OutputSpec {
        id: OutputId::new("hls"),
        fingerprint: 1,
        factory: Arc::new(HlsFactory::new("s1", &cfg, play.clone()).unwrap()),
        gate: gammity_core::gate::SendGate::open(),
    };
    let source = MockSourceFactory::new("mock://hls");
    let mut sup = Supervisor::new(
        SourceRegistry::new(TaskTracker::new()),
        SupervisorConfig::default(),
    );
    let state = PlayState::new(play.clone(), sup.view());
    sup.apply(ApplyPlan::Add(stream_spec("s1", &source, vec![spec])))
        .await;
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let cancel = CancellationToken::new();
    let server = {
        let cancel = cancel.clone();
        let app = router_with_play(Some(state.clone()));
        tokio::spawn(async move {
            let _ = serve_router(listener, cancel, app).await;
        })
    };
    assert!(wait_until(WAIT, || play.hls().endpoint("/hls/s1").is_some()).await);

    // Before any data: not ready yet, with Retry-After and CORS.
    let r = request(addr, "GET", "/hls/s1/index.m3u8").await;
    assert_eq!(r.status, 503);
    assert_eq!(r.header("retry-after"), Some("1"));
    assert_eq!(r.header("access-control-allow-origin"), Some("*"));
    // Unknown streams and names under /hls/ are 404s, not the dashboard.
    assert_eq!(
        request(addr, "GET", "/hls/nope/index.m3u8").await.status,
        404
    );
    assert_eq!(request(addr, "GET", "/hls/s1/what.txt").await.status, 404);

    // The fixture is 2 s with a keyframe every second, played at about 500 kbit/s.
    let feeder = spawn_feeder(source.clone(), read_fixture("h264_aac_spts.ts"), 500);
    let endpoint = play.hls().endpoint("/hls/s1").unwrap();
    assert!(wait_until(WAIT, || endpoint.store().len() >= 3).await);

    let r = request(addr, "GET", "/hls/s1/index.m3u8?token=t0k").await;
    assert_eq!(r.status, 200, "{}", r.text());
    assert_eq!(
        r.header("content-type"),
        Some("application/vnd.apple.mpegurl")
    );
    assert_eq!(r.header("cache-control"), Some("no-cache"));
    let text = r.text();
    assert!(text.starts_with("#EXTM3U\n#EXT-X-VERSION:3\n"), "{text}");
    let uris: Vec<&str> = text.lines().filter(|l| !l.starts_with('#')).collect();
    assert!(uris.len() >= 2, "{text}");
    assert!(uris.iter().all(|u| u.ends_with(".ts?token=t0k")), "{text}");

    let seg = format!("/hls/s1/{}", uris[uris.len() - 1]);
    let r = request(addr, "GET", &seg).await;
    assert_eq!(r.status, 200);
    assert_eq!(r.header("content-type"), Some("video/mp2t"));
    assert_eq!(r.header("cache-control"), Some("max-age=86400, immutable"));
    assert_eq!(
        r.header("content-length"),
        Some(r.body.len().to_string().as_str())
    );
    let seg_len = r.body.len();
    assert_eq!(seg_len % 188, 0);
    assert_eq!(r.body[0], 0x47);
    assert_eq!(
        ((u16::from(r.body[1]) & 0x1F) << 8) | u16::from(r.body[2]),
        0,
        "PAT first"
    );
    let head = request(addr, "HEAD", &seg).await;
    assert_eq!(head.status, 200);
    assert!(head.body.is_empty());
    let r = request(addr, "GET", "/hls/s1/1.ts").await;
    assert_eq!(r.status, 404, "an expired segment");
    assert_eq!(r.header("cache-control"), Some("no-store"));
    let r = request(addr, "OPTIONS", "/hls/s1/index.m3u8").await;
    assert_eq!(r.status, 204);
    assert!(r.header("access-control-allow-methods").is_some());
    assert_eq!(
        request(addr, "POST", "/hls/s1/index.m3u8").await.status,
        405
    );

    // One session for the token client, with protocol, user agent and the segment's bytes.
    let snaps = sessions.snapshots();
    let s = snaps
        .iter()
        .find(|s| s.protocol == SessionProtocol::Hls && s.bytes_sent > 0)
        .expect("hls session with bytes");
    assert_eq!(s.user_agent.as_deref(), Some("hls-test/2.0"));
    assert_eq!(s.bytes_sent as usize, seg_len, "HEAD counts no bytes");

    // CORS can be changed at runtime.
    state.set_cors_origin(Some("https://player.example"));
    let r = request(addr, "GET", "/hls/s1/index.m3u8").await;
    assert_eq!(
        r.header("access-control-allow-origin"),
        Some("https://player.example")
    );

    // The access gate decides on every request with protocol `hls`; the playlist's token
    // travels along to the segments and the decided user lands in the session.
    sessions.access().set(Arc::new(TokenOnly));
    let r = request(addr, "GET", "/hls/s1/index.m3u8").await;
    assert_eq!(r.status, 401);
    assert_eq!(
        r.header("access-control-allow-origin"),
        Some("https://player.example")
    );
    let r = request(addr, "GET", "/hls/s1/index.m3u8?token=good").await;
    assert_eq!(r.status, 200);
    let text = r.text();
    let uri = text.lines().rfind(|l| !l.starts_with('#')).unwrap();
    assert!(uri.ends_with("?token=good"));
    assert_eq!(
        request(addr, "GET", &format!("/hls/s1/{uri}")).await.status,
        200
    );
    let bare = uri.split('?').next().unwrap();
    assert_eq!(
        request(addr, "GET", &format!("/hls/s1/{bare}"))
            .await
            .status,
        401
    );
    assert!(
        sessions
            .snapshots()
            .iter()
            .any(|s| s.protocol == SessionProtocol::Hls && s.user.as_deref() == Some("alice"))
    );
    sessions
        .access()
        .set(Arc::new(gammity_core::access::AllowAll));

    if ffprobe_available() {
        let url = format!("http://{addr}/hls/s1/index.m3u8");
        let codecs = probe_codecs(url, Duration::from_secs(20)).await;
        assert_eq!(
            codecs,
            Some(vec!["aac".to_owned(), "h264".to_owned()]),
            "ffprobe on the HLS playlist"
        );
    } else {
        eprintln!("SKIPPED: ffprobe is not available");
    }

    feeder.abort();
    cancel.cancel();
    let _ = server.await;
    sup.shutdown().await;
}

/// An encrypted HLS output (AES-128, one key) behind the token gate: the playlist names the
/// key, the key endpoint answers only admitted clients and only for periods in use, and a
/// served segment decrypts with the served key into transport stream.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn encrypted_hls_serves_keys_after_admission() {
    use gammity_segment::KeyDeriver;
    use gammity_segment::crypto::{decrypt_segment, sequence_iv};

    let sessions = SessionRegistry::new();
    sessions.access().set(Arc::new(TokenOnly));
    let play = PlayRegistry::new(sessions.clone());
    let deriver = Arc::new(KeyDeriver::from_secret([9; 32]));
    play.hls_keys().set_deriver(Arc::clone(&deriver));
    let cfg: HlsOutput = serde_json::from_value(serde_json::json!({
        "id": "hls", "segment_s": 1, "window": 3,
        "encryption": { "method": "aes-128", "rotate_s": 0 }
    }))
    .unwrap();
    let spec = OutputSpec {
        id: OutputId::new("hls"),
        fingerprint: 1,
        factory: Arc::new(HlsFactory::new("s1", &cfg, play.clone()).unwrap()),
        gate: gammity_core::gate::SendGate::open(),
    };
    let source = MockSourceFactory::new("mock://hls-aes");
    let mut sup = Supervisor::new(
        SourceRegistry::new(TaskTracker::new()),
        SupervisorConfig::default(),
    );
    let state = PlayState::new(play.clone(), sup.view());
    sup.apply(ApplyPlan::Add(stream_spec("s1", &source, vec![spec])))
        .await;
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let cancel = CancellationToken::new();
    let server = {
        let cancel = cancel.clone();
        let app = router_with_play(Some(state.clone()));
        tokio::spawn(async move {
            let _ = serve_router(listener, cancel, app).await;
        })
    };
    assert!(wait_until(WAIT, || play.hls().endpoint("/hls/s1").is_some()).await);
    let feeder = spawn_feeder(source.clone(), read_fixture("h264_aac_spts.ts"), 500);
    let endpoint = play.hls().endpoint("/hls/s1").unwrap();
    assert!(wait_until(WAIT, || endpoint.store().len() >= 3).await);
    let hls_sessions = || {
        sessions
            .snapshots()
            .into_iter()
            .filter(|s| s.protocol == SessionProtocol::Hls)
            .collect::<Vec<_>>()
    };

    // A key request never opens a session of its own.
    let r = request(addr, "GET", "/hls/s1/key/0.key?token=good").await;
    assert_eq!(r.status, 200);
    assert!(hls_sessions().is_empty(), "no session from a key request");

    let r = request(addr, "GET", "/hls/s1/index.m3u8?token=good").await;
    assert_eq!(r.status, 200, "{}", r.text());
    let text = r.text();
    assert!(
        text.contains("#EXT-X-KEY:METHOD=AES-128,URI=\"key/0.key?token=good\"\n"),
        "{text}"
    );
    assert_eq!(text.matches("#EXT-X-KEY").count(), 1, "one key: {text}");
    assert!(!text.contains("IV="), "{text}");

    // Without admission the key is refused exactly like a segment.
    let uri = text.lines().rfind(|l| !l.starts_with('#')).unwrap();
    let bare = uri.split('?').next().unwrap();
    let segment_refused = request(addr, "GET", &format!("/hls/s1/{bare}")).await;
    let key_refused = request(addr, "GET", "/hls/s1/key/0.key").await;
    assert_eq!(segment_refused.status, 401);
    assert_eq!(key_refused.status, segment_refused.status);
    assert!(key_refused.text().contains("token required"));
    // A period no kept segment uses is a 404; so is a malformed name.
    let r = request(addr, "GET", "/hls/s1/key/7.key?token=good").await;
    assert_eq!(r.status, 404);
    assert_eq!(r.header("cache-control"), Some("no-store"));
    assert_eq!(
        request(addr, "GET", "/hls/s1/key/x.key?token=good")
            .await
            .status,
        404
    );

    // The key: 16 bytes, never cached, the derived key of period 0.
    let before = hls_sessions()[0].bytes_sent;
    let r = request(addr, "GET", "/hls/s1/key/0.key?token=good").await;
    assert_eq!(r.status, 200);
    assert_eq!(r.header("cache-control"), Some("no-store"));
    assert_eq!(r.header("content-type"), Some("application/octet-stream"));
    assert_eq!(r.header("content-length"), Some("16"));
    let key: [u8; 16] = r.body.as_slice().try_into().unwrap();
    assert_eq!(&key, deriver.key("s1", "hls", 0).as_bytes());
    let after = hls_sessions();
    assert_eq!(
        after.len(),
        1,
        "the key counts towards the playlist's session"
    );
    assert_eq!(after[0].bytes_sent, before + 16);

    // A served segment decrypts (IV = its sequence number) into the transport stream.
    let sequence: u64 = bare.trim_end_matches(".ts").parse().unwrap();
    let r = request(addr, "GET", &format!("/hls/s1/{uri}")).await;
    assert_eq!(r.status, 200);
    assert_eq!(r.body.len() % 16, 0, "ciphertext");
    let clear = decrypt_segment(&key, &sequence_iv(sequence), &r.body).expect("decrypts");
    assert_eq!(clear.len() % 188, 0);
    assert!(clear.chunks(188).all(|p| p[0] == 0x47), "TS sync bytes");
    assert_eq!(
        ((u16::from(clear[1]) & 0x1F) << 8) | u16::from(clear[2]),
        0,
        "PAT first"
    );
    // The wrong IV breaks the padding check or the first packet.
    let wrong = decrypt_segment(&key, &sequence_iv(sequence + 1), &r.body);
    assert!(wrong.is_none_or(|w| w[..188] != clear[..188]));

    sessions
        .access()
        .set(Arc::new(gammity_core::access::AllowAll));
    if ffprobe_available() {
        let url = format!("http://{addr}/hls/s1/index.m3u8");
        let codecs = probe_codecs(url, Duration::from_secs(20)).await;
        assert_eq!(
            codecs,
            Some(vec!["aac".to_owned(), "h264".to_owned()]),
            "ffprobe decrypts the encrypted HLS playlist"
        );
    } else {
        eprintln!("SKIPPED: ffprobe is not available");
    }

    feeder.abort();
    cancel.cancel();
    let _ = server.await;
    sup.shutdown().await;
}
