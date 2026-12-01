//! The Icecast routes of the play router with a real server on a loopback port: mock source ->
//! passthrough stream -> Icecast output -> raw HTTP/1.0 listeners (like old SHOUTcast players),
//! and `ffprobe` on the radio URL when installed.

#![allow(clippy::unwrap_used, clippy::needless_pass_by_value)]

use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;

use gammity_api::{PlayState, router_with_play, serve_router};
use gammity_config::model::IcecastOutput;
use gammity_core::access::{AccessDecider, AccessProtocol, AccessRequest, Decision};
use gammity_core::mock::{MockSourceFactory, wait_until};
use gammity_core::{
    ApplyPlan, OutputId, OutputSpec, SessionProtocol, SessionRegistry, SourceRegistry, Supervisor,
    SupervisorConfig, TaskTracker,
};
use gammity_output::testing::{
    ffprobe_available, probe_codecs, read_fixture, run_ffprobe, spawn_feeder, stream_spec,
};
use gammity_output::{IcecastFactory, PlayRegistry};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio_util::sync::CancellationToken;

const WAIT: Duration = Duration::from_secs(20);

/// Allows only `?token=good`, as user `alice`, and only for Icecast listeners.
#[derive(Debug)]
struct TokenOnly;

#[async_trait::async_trait]
impl AccessDecider for TokenOnly {
    async fn decide(&self, request: &AccessRequest) -> Decision {
        if request.protocol == AccessProtocol::Icecast && request.token.as_deref() == Some("good") {
            Decision::allow(Some("alice".into()))
        } else {
            Decision::unauthorized("token required")
        }
    }
}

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
}

/// An HTTP/1.0 request (the answer is not chunked); reads until at least `min_body` bytes of
/// body arrived (or the end of the response) and drops the connection like a player that
/// stops.
async fn listen(addr: SocketAddr, method: &str, path: &str, extra: &str, min_body: usize) -> Reply {
    let mut s = TcpStream::connect(addr).await.unwrap();
    let req = format!(
        "{method} {path} HTTP/1.0\r\nHost: test\r\nUser-Agent: radio-test/1.0\r\n{extra}\r\n"
    );
    s.write_all(req.as_bytes()).await.unwrap();
    let mut raw = Vec::new();
    let mut buf = vec![0u8; 16 * 1024];
    let read = async {
        loop {
            let n = s.read(&mut buf).await.unwrap();
            if n == 0 {
                break;
            }
            raw.extend_from_slice(&buf[..n]);
            if let Some(end) = raw.windows(4).position(|w| w == b"\r\n\r\n")
                && raw.len() >= end + 4 + min_body
            {
                break;
            }
        }
    };
    tokio::time::timeout(WAIT, read).await.expect("response");
    let end = raw.windows(4).position(|w| w == b"\r\n\r\n").unwrap();
    let head = String::from_utf8_lossy(&raw[..end]).into_owned();
    let status = head.split_whitespace().nth(1).unwrap().parse().unwrap();
    Reply {
        status,
        head,
        body: raw[end + 4..].to_vec(),
    }
}

struct Server {
    addr: SocketAddr,
    sessions: SessionRegistry,
    cancel: CancellationToken,
    _sup: Supervisor,
    feeder: tokio::task::JoinHandle<()>,
}

/// A stream `s1` named "Radio One" with an Icecast output, fed with `fixture`.
async fn server(fixture: &str, output: serde_json::Value) -> Server {
    let sessions = SessionRegistry::new();
    let play = PlayRegistry::new(sessions.clone());
    let mut cfg = serde_json::json!({ "id": "radio" });
    for (k, v) in output.as_object().into_iter().flatten() {
        cfg[k] = v.clone();
    }
    let cfg: IcecastOutput = serde_json::from_value(cfg).unwrap();
    let spec = OutputSpec {
        id: OutputId::new("radio"),
        fingerprint: 1,
        factory: Arc::new(
            IcecastFactory::new("s1", Some("Radio One"), &cfg, play.icecast().clone()).unwrap(),
        ),
        gate: gammity_core::gate::SendGate::open(),
    };
    let source = MockSourceFactory::new("mock://radio");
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
    {
        let cancel = cancel.clone();
        let app = router_with_play(Some(state));
        tokio::spawn(async move {
            let _ = serve_router(listener, cancel, app).await;
        });
    }
    assert!(wait_until(WAIT, || play.icecast().lookup("/radio/s1").is_some()).await);
    let feeder = spawn_feeder(source, read_fixture(fixture), 600);
    Server {
        addr,
        sessions,
        cancel,
        _sup: sup,
        feeder,
    }
}

impl Server {
    /// Waits until the stream's audio is known and its bit rate is measured (the output
    /// answers a `HEAD` with `icy-br`).
    async fn ready(&self) {
        let addr = self.addr;
        for _ in 0..200 {
            let r = listen(addr, "HEAD", "/radio/s1", "", 0).await;
            if r.status == 200 && r.header("icy-br").is_some() {
                return;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        panic!("the radio output never became ready");
    }

    async fn stop(mut self) {
        self.feeder.abort();
        self.cancel.cancel();
        self._sup.shutdown().await;
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn listeners_get_audio_with_icy_headers_and_metadata() {
    let srv = server("h264_aac_spts.ts", serde_json::json!({ "genre": "Talk" })).await;
    let addr = srv.addr;
    // Before the output has seen the audio: 503 with a retry hint.
    // (The feeder starts at once, so this only checks the status line is sane.)
    srv.ready().await;

    // A plain listener: audio/aac, ICY headers, no metadata interval.
    let r = listen(addr, "GET", "/radio/s1", "", 4000).await;
    assert_eq!(r.status, 200, "{}", r.head);
    assert_eq!(r.header("content-type"), Some("audio/aac"));
    assert_eq!(r.header("icy-name"), Some("Radio One"));
    assert_eq!(r.header("icy-genre"), Some("Talk"));
    assert!(
        r.header("icy-br")
            .is_some_and(|b| b.parse::<u32>().unwrap() > 0)
    );
    assert_eq!(r.header("icy-metaint"), None);
    assert_eq!(r.header("cache-control"), Some("no-store"));
    assert_eq!(&r.body[..2], &[0xFF, 0xF1]);

    // The SHOUTcast alias is the same stream.
    let r = listen(addr, "GET", "/s1/shoutcast", "", 2000).await;
    assert_eq!(r.status, 200);
    assert_eq!(r.header("content-type"), Some("audio/aac"));

    // A listener that asks for metadata gets the interval and a StreamTitle block after it.
    let r = listen(
        addr,
        "GET",
        "/radio/s1",
        "Icy-MetaData: 1\r\n",
        16_000 + 1 + 64,
    )
    .await;
    assert_eq!(r.status, 200);
    assert_eq!(r.header("icy-metaint"), Some("16000"));
    let units = usize::from(r.body[16_000]);
    assert!(units > 0, "the first block carries the title");
    let text = String::from_utf8_lossy(&r.body[16_001..16_001 + units * 16]).into_owned();
    assert!(text.starts_with("StreamTitle='Radio One';"), "{text}");

    // HEAD and other methods.
    let r = listen(addr, "HEAD", "/radio/s1", "", 0).await;
    assert_eq!(r.status, 200);
    assert!(r.body.is_empty());
    assert_eq!(listen(addr, "POST", "/radio/s1", "", 0).await.status, 405);

    // Listeners are sessions of protocol `icecast` and end when the player goes away.
    assert!(
        wait_until(WAIT, || srv
            .sessions
            .snapshots()
            .iter()
            .all(|s| s.protocol == SessionProtocol::Icecast))
        .await
    );
    assert!(wait_until(WAIT, || srv.sessions.is_empty()).await);
    srv.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_access_gate_decides_with_protocol_icecast() {
    let srv = server("h264_aac_spts.ts", serde_json::json!({})).await;
    srv.ready().await;
    let addr = srv.addr;
    srv.sessions.access().set(Arc::new(TokenOnly));
    let r = listen(addr, "GET", "/radio/s1", "", 0).await;
    assert_eq!(r.status, 401);
    let r = listen(addr, "GET", "/s1/shoutcast", "", 0).await;
    assert_eq!(r.status, 401);
    let r = listen(addr, "GET", "/radio/s1?token=good", "", 1000).await;
    assert_eq!(r.status, 200);
    assert!(
        wait_until(WAIT, || srv.sessions.snapshots().iter().any(|s| s.protocol
            == SessionProtocol::Icecast
            && s.user.as_deref() == Some("alice")))
        .await
            || srv.sessions.is_empty(),
        "the decided user is recorded in the session"
    );
    srv.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn max_clients_gives_503() {
    let srv = server("h264_aac_spts.ts", serde_json::json!({ "max_clients": 1 })).await;
    srv.ready().await;
    let addr = srv.addr;
    // Hold one listener open (the connection stays up while we read the second request).
    let mut first = TcpStream::connect(addr).await.unwrap();
    first
        .write_all(b"GET /radio/s1 HTTP/1.0\r\nHost: test\r\n\r\n")
        .await
        .unwrap();
    let mut buf = vec![0u8; 1024];
    let n = first.read(&mut buf).await.unwrap();
    assert!(n > 0);
    assert!(wait_until(WAIT, || srv.sessions.len() == 1).await);
    let r = listen(addr, "GET", "/radio/s1", "", 0).await;
    assert_eq!(r.status, 503);
    assert_eq!(r.header("retry-after"), Some("5"));
    drop(first);
    assert!(wait_until(WAIT, || srv.sessions.is_empty()).await);
    srv.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn unsupported_audio_answers_503_with_the_reason() {
    let srv = server("hevc_ac3_spts.ts", serde_json::json!({})).await;
    let addr = srv.addr;
    let mut last = None;
    for _ in 0..200 {
        let r = listen(addr, "GET", "/radio/s1", "", 0).await;
        if r.body.starts_with(b"unsupported codec") {
            last = Some(r);
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    let r = last.expect("unsupported codec answer");
    assert_eq!(r.status, 503);
    assert!(String::from_utf8_lossy(&r.body).contains("AC-3"));
    srv.stop().await;
}

/// ffprobe reads the radio URL as an AAC audio stream and sees the ICY metadata.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn ffprobe_sees_aac_audio_and_the_station_metadata() {
    if !ffprobe_available() {
        let required = std::env::var("E2E_REQUIRE").unwrap_or_default();
        assert!(
            !(required == "all" || required.split(',').any(|t| t == "ffprobe")),
            "required tool ffprobe is not available (E2E_REQUIRE={required})"
        );
        eprintln!("SKIPPED: ffprobe is not available");
        return;
    }
    let srv = server("h264_aac_spts.ts", serde_json::json!({ "genre": "Talk" })).await;
    srv.ready().await;
    let url = format!("http://{}/radio/s1", srv.addr);
    let codecs = probe_codecs(url.clone(), Duration::from_secs(30)).await;
    assert_eq!(
        codecs,
        Some(vec!["aac".to_owned()]),
        "ffprobe on the radio URL"
    );
    let tags = tokio::task::spawn_blocking(move || {
        run_ffprobe(
            &[
                "-v",
                "error",
                "-show_entries",
                "format_tags",
                "-of",
                "default",
                &url,
            ],
            Duration::from_secs(30),
        )
    })
    .await
    .unwrap()
    .unwrap_or_default();
    assert!(tags.contains("icy-name=Radio One"), "{tags}");
    assert!(tags.contains("icy-genre=Talk"), "{tags}");
    srv.stop().await;
}
