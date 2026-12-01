//! The embeddable player page and per-request track selection (task 16.10) with a real server on
//! a loopback port: mock source -> passthrough stream -> HLS and HTTP-TS outputs -> raw HTTP
//! client. The page is checked with whatever `ui/dist/embed/index.html` is there (the built
//! player, or the placeholder a plain `cargo build` writes): both are templates with the same two
//! placeholders.

#![allow(clippy::unwrap_used, clippy::needless_pass_by_value)]

use std::collections::BTreeSet;
use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;

use gammity_api::{PlayState, router_with_play, serve_router};
use gammity_config::model::{HlsOutput, HttpTsOutput};
use gammity_core::access::{AccessDecider, AccessProtocol, AccessRequest, Decision};
use gammity_core::mock::{MockSourceFactory, wait_until};
use gammity_core::{
    ApplyPlan, OutputId, OutputSpec, SessionRegistry, SourceRegistry, StreamId, Supervisor,
    SupervisorConfig, TaskTracker,
};
use gammity_output::testing::{read_fixture, spawn_feeder, stream_spec};
use gammity_output::{HlsFactory, HttpTsFactory, PlayRegistry};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio_util::sync::CancellationToken;

const WAIT: Duration = Duration::from_secs(15);
const PMT_PID: u16 = 0x1000;

/// Allows only `?token=good`, for HLS (the protocol the page and its media ask with).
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
        "{method} {path} HTTP/1.1\r\nHost: test\r\nUser-Agent: embed-test/1.0\r\nConnection: close\r\n\r\n"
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

/// The PIDs of the packets that carry a payload (a PCR-only packet of a removed stream has none).
fn payload_pids(ts: &[u8]) -> BTreeSet<u16> {
    ts.as_chunks::<188>()
        .0
        .iter()
        .filter(|p| p[3] & 0x10 != 0)
        .map(|p| (u16::from(p[1] & 0x1F) << 8) | u16::from(p[2]))
        .collect()
}

/// The PIDs in a run of TS packets.
fn pids(ts: &[u8]) -> BTreeSet<u16> {
    assert_eq!(ts.len() % 188, 0, "whole packets");
    ts.as_chunks::<188>()
        .0
        .iter()
        .map(|p| {
            assert_eq!(p[0], 0x47);
            (u16::from(p[1] & 0x1F) << 8) | u16::from(p[2])
        })
        .collect()
}

struct Env {
    sessions: SessionRegistry,
    play: PlayRegistry,
    state: PlayState,
    addr: SocketAddr,
    cancel: CancellationToken,
    feeder: tokio::task::JoinHandle<()>,
    _sup: Supervisor,
}

impl Env {
    async fn start() -> Self {
        Self::start_with(
            serde_json::json!({ "segment_s": 1, "window": 3 }),
            serde_json::json!({}),
        )
        .await
    }

    /// `hls` and `web` are extra settings of the HLS and HTTP-TS outputs (a `filter`, say).
    async fn start_with(hls_extra: serde_json::Value, filter: serde_json::Value) -> Self {
        let sessions = SessionRegistry::new();
        let play = PlayRegistry::new(sessions.clone());
        let mut hls_json = serde_json::json!({ "id": "hls" });
        for (k, v) in hls_extra.as_object().into_iter().flatten() {
            hls_json[k] = v.clone();
        }
        let mut ts_json = serde_json::json!({ "id": "web" });
        if let Some(f) = filter.as_object().filter(|f| !f.is_empty()) {
            hls_json["filter"] = serde_json::Value::Object(f.clone());
            ts_json["filter"] = serde_json::Value::Object(f.clone());
        }
        let hls: HlsOutput = serde_json::from_value(hls_json).unwrap();
        let ts: HttpTsOutput = serde_json::from_value(ts_json).unwrap();
        // The HLS output reads the stream through its own filter, as `factory_for` arranges.
        let hls_factory = gammity_core::filtered_output(
            Arc::new(HlsFactory::new("s1", &hls, play.clone()).unwrap()),
            gammity_output::filter::component_filter(&hls.filter),
        );
        let outputs = vec![
            OutputSpec {
                id: OutputId::new("hls"),
                fingerprint: 1,
                factory: hls_factory,
                gate: gammity_core::gate::SendGate::open(),
            },
            OutputSpec {
                id: OutputId::new("web"),
                fingerprint: 1,
                factory: Arc::new(HttpTsFactory::new("s1", &ts, play.clone()).unwrap()),
                gate: gammity_core::gate::SendGate::open(),
            },
        ];
        let source = MockSourceFactory::new("mock://embed");
        let mut sup = Supervisor::new(
            SourceRegistry::new(TaskTracker::new()),
            SupervisorConfig::default(),
        );
        let state = PlayState::new(play.clone(), sup.view());
        sup.apply(ApplyPlan::Add(stream_spec("s1", &source, outputs)))
            .await;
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
        assert!(wait_until(WAIT, || play.hls().endpoint("/hls/s1").is_some()).await);
        let feeder = spawn_feeder(source, read_fixture("h264_aac_spts.ts"), 500);
        let endpoint = play.hls().endpoint("/hls/s1").unwrap();
        assert!(wait_until(WAIT, || endpoint.store().len() >= 3).await);
        let view = sup.view();
        assert!(
            wait_until(WAIT, || view
                .stream(&StreamId::new("s1"))
                .is_some_and(|i| !i.psi.packets().is_empty()))
            .await
        );
        Self {
            sessions,
            play,
            state,
            addr,
            cancel,
            feeder,
            _sup: sup,
        }
    }

    async fn stop(self) {
        self.feeder.abort();
        self.cancel.cancel();
    }

    /// The last segment URI of the playlist at `query`.
    async fn last_segment(&self, query: &str) -> String {
        let r = request(self.addr, "GET", &format!("/hls/s1/index.m3u8{query}")).await;
        assert_eq!(r.status, 200, "{}", r.text());
        let text = r.text();
        let uri = text
            .lines()
            .rfind(|l| !l.starts_with('#') && !l.is_empty())
            .unwrap()
            .to_owned();
        format!("/hls/s1/{uri}")
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_player_page_is_framed_only_where_allowed_and_follows_the_play_access_rules() {
    let env = Env::start().await;
    let addr = env.addr;

    // Both addresses give the page of the stream, never cached, with the playback facts filled in.
    let a = request(addr, "GET", "/embed/s1").await;
    assert_eq!(a.status, 200, "{}", a.text());
    assert_eq!(a.header("content-type"), Some("text/html; charset=utf-8"));
    assert_eq!(a.header("cache-control"), Some("no-store"));
    assert_eq!(a.header("referrer-policy"), Some("no-referrer"));
    assert_eq!(a.header("x-content-type-options"), Some("nosniff"));
    let html = a.text();
    assert!(html.contains("<title>s1</title>"), "{html}");
    assert!(
        html.contains("&quot;hls&quot;:&quot;/hls/s1/index.m3u8&quot;"),
        "{html}"
    );
    assert!(!html.contains("__TITLE__") && !html.contains("__CONFIG__"));
    let b = request(addr, "GET", "/s1/embed.html").await;
    assert_eq!(b.status, 200);
    assert_eq!(b.body, a.body);
    let head = request(addr, "HEAD", "/embed/s1").await;
    assert_eq!(head.status, 200);
    assert!(head.body.is_empty());
    assert_eq!(request(addr, "POST", "/embed/s1").await.status, 405);

    // The CSP keeps the page to its own origin; without origins only the same origin frames it.
    let csp = a.header("content-security-policy").unwrap();
    assert!(
        csp.starts_with("default-src 'none'; script-src 'self'; style-src 'self';"),
        "{csp}"
    );
    assert!(csp.contains("media-src 'self' blob:"), "{csp}");
    assert!(csp.contains("connect-src 'self'"), "{csp}");
    assert!(csp.ends_with("frame-ancestors 'self'"), "{csp}");
    assert!(!csp.contains("http"), "no third party in the policy: {csp}");
    assert_eq!(a.header("x-frame-options"), Some("SAMEORIGIN"));

    // `http.embed_origins` opens it to those pages, at runtime.
    env.state
        .set_embed_origins(vec!["https://www.example.net".to_owned()]);
    let framed = request(addr, "GET", "/embed/s1").await;
    let csp = framed.header("content-security-policy").unwrap();
    assert!(
        csp.ends_with("frame-ancestors 'self' https://www.example.net"),
        "{csp}"
    );
    assert_eq!(framed.header("x-frame-options"), None);
    env.state.set_embed_origins(Vec::new());

    // Unknown streams, bad ids, bad selections and the bundle's own names.
    assert_eq!(request(addr, "GET", "/embed/nope").await.status, 404);
    assert_eq!(request(addr, "GET", "/nope/embed.html").await.status, 404);
    assert_eq!(
        request(addr, "GET", "/embed/s1?tracks=zz").await.status,
        400
    );
    assert_eq!(
        request(addr, "GET", "/embed-assets/index.html")
            .await
            .status,
        404
    );
    assert_eq!(
        request(addr, "GET", "/embed-assets/..%2f..%2findex.html")
            .await
            .status,
        404
    );
    assert_eq!(
        request(addr, "GET", "/embed-assets/nope.js").await.status,
        404
    );

    // The access gate decides for the page as it does for the media: same rules, same answers.
    env.sessions.access().set(Arc::new(TokenOnly));
    let r = request(addr, "GET", "/embed/s1").await;
    assert_eq!(r.status, 401);
    assert!(r.text().contains("token required"));
    assert_eq!(r.header("cache-control"), Some("no-store"));
    assert_eq!(
        request(addr, "GET", "/embed/s1?token=bad").await.status,
        401
    );
    let r = request(addr, "GET", "/embed/s1?token=good").await;
    assert_eq!(r.status, 200);
    assert_eq!(
        request(addr, "GET", "/s1/embed.html?token=good")
            .await
            .status,
        200
    );
    // Opening the page takes no connection slot: the viewer's session starts with its media.
    assert!(env.sessions.snapshots().is_empty());
    env.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_player_bundle_is_served_with_hashed_names_when_it_is_built() {
    let env = Env::start().await;
    let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../ui/dist/embed");
    let built: Vec<String> = std::fs::read_dir(&dir)
        .map(|d| {
            d.filter_map(|e| e.ok()?.file_name().into_string().ok())
                .filter(|n| n.starts_with("embed-") && n.ends_with(".js"))
                .collect()
        })
        .unwrap_or_default();
    for name in built {
        let r = request(env.addr, "GET", &format!("/embed-assets/{name}")).await;
        assert_eq!(r.status, 200, "{name}");
        assert_eq!(
            r.header("content-type"),
            Some("text/javascript; charset=utf-8")
        );
        assert_eq!(
            r.header("cache-control"),
            Some("public, max-age=31536000, immutable")
        );
        assert!(r.header("etag").is_some());
        assert!(!r.body.is_empty());
        let etag = r.header("etag").unwrap().to_owned();
        let mut s = TcpStream::connect(env.addr).await.unwrap();
        s.write_all(
            format!(
                "GET /embed-assets/{name} HTTP/1.1\r\nHost: t\r\nIf-None-Match: {etag}\r\nConnection: close\r\n\r\n"
            )
            .as_bytes(),
        )
        .await
        .unwrap();
        let mut raw = String::new();
        s.read_to_string(&mut raw).await.unwrap();
        assert!(raw.starts_with("HTTP/1.1 304"), "{raw}");
    }
    env.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn hls_segments_carry_only_the_chosen_tracks() {
    let env = Env::start().await;
    let addr = env.addr;

    // The playlist keeps the selection on every segment URI.
    let r = request(addr, "GET", "/hls/s1/index.m3u8?token=t0k&tracks=v1").await;
    assert_eq!(r.status, 200, "{}", r.text());
    let text = r.text();
    let uris: Vec<&str> = text.lines().filter(|l| !l.starts_with('#')).collect();
    assert!(!uris.is_empty());
    assert!(
        uris.iter().all(|u| u.ends_with(".ts?token=t0k&tracks=v1")),
        "{text}"
    );

    let whole = request(addr, "GET", &env.last_segment("").await).await;
    assert_eq!(whole.status, 200);
    let all = pids(&whole.body);
    assert_eq!(all.len(), 5, "PAT, SDT, PMT, video, audio: {all:?}");
    let es: Vec<u16> = all
        .iter()
        .copied()
        .filter(|p| ![0, 0x11, PMT_PID].contains(p))
        .collect();
    assert_eq!(es.len(), 2);

    let mut seen = Vec::new();
    for query in ["tracks=v1", "tracks=a1"] {
        let seg = format!("{}?{query}", env.last_segment("").await);
        let r = request(addr, "GET", &seg).await;
        assert_eq!(r.status, 200, "{query}");
        assert_eq!(r.header("content-type"), Some("video/mp2t"));
        assert_eq!(
            r.header("content-length"),
            Some(r.body.len().to_string().as_str()),
            "the length is the filtered one"
        );
        assert!(r.body.len() < whole.body.len(), "{query}");
        // PAT and PMT (rewritten, without the SDT and the rest) and the one stream with data.
        let kept = payload_pids(&r.body);
        assert_eq!(kept.len(), 3, "{query}: {kept:?}");
        assert!(kept.contains(&0) && kept.contains(&PMT_PID));
        let stream: Vec<u16> = kept
            .iter()
            .copied()
            .filter(|p| *p != 0 && *p != PMT_PID)
            .collect();
        assert!(es.contains(&stream[0]), "{query}");
        seen.push(stream[0]);
        // HEAD reports the same length.
        let head = request(addr, "HEAD", &seg).await;
        assert_eq!(head.status, 200);
        assert_eq!(head.header("content-length"), r.header("content-length"));
    }
    assert_ne!(seen[0], seen[1], "video and audio are different streams");

    // A language nobody has: the programme tables remain and no stream.
    let seg = format!("{}?alang=xxx", env.last_segment("").await);
    let r = request(addr, "GET", &seg).await;
    assert_eq!(r.status, 200);
    assert_eq!(payload_pids(&r.body), BTreeSet::from([0, PMT_PID]));

    // A malformed selection is a 400 for playlist and segment alike.
    let seg = env.last_segment("").await;
    for path in [
        "/hls/s1/index.m3u8?tracks=a0".to_owned(),
        format!("{seg}?tracks=x1"),
        format!("{seg}?alang=nl"),
    ] {
        let r = request(addr, "GET", &path).await;
        assert_eq!(r.status, 400, "{path}");
        assert!(r.text().contains("invalid track selection"));
    }
    env.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn http_ts_delivers_only_the_chosen_tracks() {
    let env = Env::start().await;
    // A plain connection for the reference, then the same stream with one track.
    let paths = env.play.paths();
    assert!(paths.iter().any(|p| p == "/play/s1"), "{paths:?}");
    for (query, kept) in [("tracks=v1", 1usize), ("tracks=a1", 1), ("tracks=v1a1", 2)] {
        let mut s = TcpStream::connect(env.addr).await.unwrap();
        s.write_all(
            format!("GET /play/s1?{query} HTTP/1.1\r\nHost: t\r\nConnection: close\r\n\r\n")
                .as_bytes(),
        )
        .await
        .unwrap();
        // Read until a few hundred packets arrived (chunked: sizes are in hex lines, but the
        // payload is whole packets, so scan the decoded bytes by chunk).
        let mut raw = Vec::new();
        let mut tmp = [0u8; 65536];
        let deadline = tokio::time::Instant::now() + WAIT;
        let body = loop {
            let n = tokio::time::timeout_at(deadline, s.read(&mut tmp))
                .await
                .expect("the stream flows")
                .unwrap();
            assert!(n > 0, "ended early");
            raw.extend_from_slice(&tmp[..n]);
            let body = dechunk(&raw);
            if body.len() >= 400 * 188 {
                break body;
            }
        };
        assert!(String::from_utf8_lossy(&raw[..40]).starts_with("HTTP/1.1 200"));
        let got = payload_pids(&body[..body.len() / 188 * 188]);
        let es = got.iter().filter(|p| **p != 0 && **p != PMT_PID).count();
        assert_eq!(es, kept, "{query}: {got:?}");
        assert!(got.contains(&0) && got.contains(&PMT_PID));
        // Nothing of the other tables: no SDT.
        assert!(
            !pids(&body[..body.len() / 188 * 188]).contains(&0x11),
            "{query}"
        );
    }
    // Refused before any data flows.
    let bad = request(env.addr, "GET", "/play/s1?tracks=q9").await;
    assert_eq!(bad.status, 400);
    env.stop().await;
}

/// The payload of the complete chunks in `raw` (HTTP/1.1 chunked body after the headers).
fn dechunk(raw: &[u8]) -> Vec<u8> {
    let Some(start) = raw.windows(4).position(|w| w == b"\r\n\r\n") else {
        return Vec::new();
    };
    let mut at = start + 4;
    let mut out = Vec::new();
    while let Some(eol) = raw[at..].windows(2).position(|w| w == b"\r\n") {
        let Ok(size) =
            usize::from_str_radix(std::str::from_utf8(&raw[at..at + eol]).unwrap().trim(), 16)
        else {
            break;
        };
        let data = at + eol + 2;
        if size == 0 || raw.len() < data + size + 2 {
            break;
        }
        out.extend_from_slice(&raw[data..data + size]);
        at = data + size + 2;
    }
    out
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn selections_count_over_what_the_output_sends_and_low_latency_parts_follow() {
    // The output drops the video: its programme is the audio alone, in HLS and in HTTP-TS.
    let env = Env::start_with(
        serde_json::json!({ "segment_s": 2, "window": 4, "low_latency": { "part_ms": 500 } }),
        serde_json::json!({ "drop": ["video"] }),
    )
    .await;
    let addr = env.addr;
    // `v1` finds nothing in that programme, `a1` is the audio.
    let seg = env.last_segment("").await;
    let r = request(addr, "GET", &format!("{seg}?tracks=v1")).await;
    assert_eq!(r.status, 200);
    assert_eq!(payload_pids(&r.body), BTreeSet::from([0, PMT_PID]));
    let r = request(addr, "GET", &format!("{seg}?tracks=a1")).await;
    let audio = payload_pids(&r.body);
    assert_eq!(audio.len(), 3, "{audio:?}");

    // A part after the first of a segment may have no PAT or PMT; it is read against the
    // programme in the header of its own (filtered) segment.
    let mut got = None;
    for _ in 0..40 {
        let playlist = request(addr, "GET", "/hls/s1/index.m3u8?tracks=a1")
            .await
            .text();
        got = playlist
            .lines()
            .filter_map(|l| l.split("URI=\"").nth(1))
            .filter_map(|l| l.split('"').next())
            .find(|u| u.contains(".1.ts"))
            .map(str::to_owned);
        if got.is_some() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(250)).await;
    }
    let part = got.expect("a part with index 1 in the playlist");
    let r = request(addr, "GET", &format!("/hls/s1/{part}")).await;
    assert_eq!(r.status, 200);
    assert!(!r.body.is_empty(), "the part was filtered to nothing");
    // Whatever of the PSI a part repeats, its streams with data are the audio of the programme
    // this output sends (the video is gone from it, its PCR stays as packets without payload).
    let with_data = payload_pids(&r.body);
    assert!(
        with_data.iter().all(|p| audio.contains(p)),
        "{with_data:?} vs {audio:?}"
    );
    assert!(with_data.iter().any(|p| *p != 0 && *p != PMT_PID));
    env.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn percent_encoded_selections_read_like_plain_ones() {
    let env = Env::start().await;
    let seg = env.last_segment("").await;
    let plain = request(env.addr, "GET", &format!("{seg}?tracks=v1,a1")).await;
    let encoded = request(env.addr, "GET", &format!("{seg}?tracks=v1%2Ca1")).await;
    assert_eq!(plain.status, 200);
    assert_eq!(encoded.status, 200);
    assert_eq!(plain.body, encoded.body);
    assert_eq!(payload_pids(&encoded.body).len(), 4);
    let list = request(env.addr, "GET", "/hls/s1/index.m3u8?tracks=a1%2Cv1").await;
    assert_eq!(list.status, 200, "{}", list.text());
    env.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn low_latency_parts_of_a_ladder_variant_are_filtered_against_its_own_segment() {
    // A ladder: `s1` lists `s1v` as a variant, both cut on one grid, both with low latency.
    let sessions = SessionRegistry::new();
    let play = PlayRegistry::new(sessions.clone());
    let output = |stream: &str, extra: serde_json::Value| {
        let mut v = serde_json::json!({
            "id": "hls", "segment_s": 1, "window": 6, "low_latency": { "part_ms": 500 }
        });
        for (k, val) in extra.as_object().into_iter().flatten() {
            v[k] = val.clone();
        }
        let cfg: HlsOutput = serde_json::from_value(v).unwrap();
        let factory = HlsFactory::new(stream, &cfg, play.clone())
            .unwrap()
            .with_ladder(Some(play.segment_sync("t1", 1, false)));
        OutputSpec {
            id: OutputId::new("hls"),
            fingerprint: 1,
            factory: Arc::new(factory),
            gate: gammity_core::gate::SendGate::open(),
        }
    };
    let main_source = MockSourceFactory::new("mock://ladder-main");
    let variant_source = MockSourceFactory::new("mock://ladder-variant");
    let mut sup = Supervisor::new(
        SourceRegistry::new(TaskTracker::new()),
        SupervisorConfig::default(),
    );
    let state = PlayState::new(play.clone(), sup.view());
    sup.apply(ApplyPlan::Add(stream_spec(
        "s1",
        &main_source,
        vec![output("s1", serde_json::json!({ "variants": ["s1v"] }))],
    )))
    .await;
    sup.apply(ApplyPlan::Add(stream_spec(
        "s1v",
        &variant_source,
        vec![output("s1v", serde_json::json!({}))],
    )))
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
    let fixture = read_fixture("h264_aac_spts.ts");
    let feeders = [
        spawn_feeder(main_source, fixture.clone(), 500),
        spawn_feeder(variant_source, fixture, 500),
    ];
    assert!(wait_until(WAIT, || play.hls().endpoint("/hls/s1v").is_some()).await);

    // A part with index 1 of the variant, named in the variant's own playlist, asked for
    // through the ladder (`/hls/s1/v/s1v/...`) with a selection.
    let mut part = None;
    for _ in 0..80 {
        let playlist = request(addr, "GET", "/hls/s1v/index.m3u8").await.text();
        part = playlist
            .lines()
            .filter_map(|l| l.split("URI=\"").nth(1))
            .filter_map(|l| l.split('"').next())
            .find(|u| u.contains(".1.ts"))
            .map(str::to_owned);
        if part.is_some() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(250)).await;
    }
    let last = request(addr, "GET", "/hls/s1v/index.m3u8").await;
    let part = part.unwrap_or_else(|| panic!("no part 1: {} {}", last.status, last.text()));
    let whole = request(addr, "GET", &format!("/hls/s1/v/s1v/{part}")).await;
    assert_eq!(whole.status, 200, "{}", whole.text());
    let filtered = request(addr, "GET", &format!("/hls/s1/v/s1v/{part}?tracks=a1")).await;
    assert_eq!(filtered.status, 200);
    assert!(
        !filtered.body.is_empty(),
        "a part of a variant was filtered to nothing"
    );
    assert!(filtered.body.len() < whole.body.len());
    let with_data = payload_pids(&filtered.body);
    // Only the audio stream carries data (the video PID is gone or PCR-only).
    let whole_data = payload_pids(&whole.body);
    assert!(
        with_data.len() < whole_data.len(),
        "{with_data:?} {whole_data:?}"
    );
    assert!(with_data.iter().all(|p| whole_data.contains(p)));

    for f in feeders {
        f.abort();
    }
    cancel.cancel();
    sup.shutdown().await;
}
