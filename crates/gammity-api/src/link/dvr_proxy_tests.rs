#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use axum::body::{Body, Bytes};
use axum::http::{Method, Request, StatusCode};
use gammity_config::ConfigStore;
use gammity_core::{SessionRegistry, SourceRegistry, Supervisor, SupervisorConfig, TaskTracker};
use gammity_dvr::DvrHandle;
use gammity_output::PlayRegistry;
use tower::ServiceExt;

use super::*;
use crate::dto::LinkDvrBlock;
use crate::link::state::testing::{DvrReply, EndlessCounter, FakeConnector, descriptor, hello};

// ---- pure parts ------------------------------------------------------------------------

#[test]
fn only_plain_ranges_and_short_tags_reach_the_upstream() {
    let mut h = HeaderMap::new();
    h.insert(header::RANGE, HeaderValue::from_static("bytes=0-187"));
    h.insert(header::IF_NONE_MATCH, HeaderValue::from_static("\"t1\""));
    h.insert(header::COOKIE, HeaderValue::from_static("session=secret"));
    h.insert(header::AUTHORIZATION, HeaderValue::from_static("Bearer x"));
    h.insert(HOPS_HEADER, HeaderValue::from_static("0"));
    let ask = DvrAsk::from_viewer(&h, 1);
    assert_eq!(ask.range.as_deref(), Some("bytes=0-187"));
    assert_eq!(ask.if_none_match.as_deref(), Some("\"t1\""));
    assert_eq!(ask.hops, 1, "the client's hop header is never believed");
    for bad in [
        "bytes=0-1,5-9",
        "bytes=-",
        "items=0-5",
        "bytes=a-5",
        "bytes=0-5 ",
    ] {
        assert!(!plain_range(bad), "{bad}");
    }
    for good in ["bytes=0-", "bytes=-500", "bytes=10-20"] {
        assert!(plain_range(good), "{good}");
    }
    let mut h = HeaderMap::new();
    h.insert(
        header::IF_NONE_MATCH,
        HeaderValue::from_str(&"x".repeat(300)).unwrap(),
    );
    assert_eq!(DvrAsk::from_viewer(&h, 1).if_none_match, None);
}

#[test]
fn ranges_merge_into_sorted_disjoint_ones() {
    assert_eq!(
        merge(vec![
            (50, 60),
            (0, 10),
            (10, 20),
            (15, 30),
            (40, 40),
            (55, 70)
        ]),
        vec![(0, 30), (50, 70)]
    );
    assert!(merge(Vec::new()).is_empty());
}

#[test]
fn playlist_uris_get_the_query_and_nothing_else_changes() {
    let mut r = Rewriter::new(TextKind::Playlist, "?token=t1".to_owned());
    let mut out = Vec::new();
    for chunk in [
        &b"#EXTM3U\r\n#EXTINF:6.0,\r\n17960400"[..],
        &b"00000.ts\r\n#EXT-X-DISCONTINUITY\n#EXT-X-PROGRAM-DATE-TIME:2026-11-30T12:00:00Z\n"[..],
        &b"\n1796040012000.ts"[..],
    ] {
        out.extend_from_slice(&r.feed(chunk).unwrap());
    }
    out.extend_from_slice(&r.finish().unwrap());
    assert_eq!(
        String::from_utf8(out).unwrap(),
        "#EXTM3U\r\n#EXTINF:6.0,\r\n1796040000000.ts?token=t1\r\n#EXT-X-DISCONTINUITY\n\
         #EXT-X-PROGRAM-DATE-TIME:2026-11-30T12:00:00Z\n\n1796040012000.ts?token=t1"
    );
    let mut vtt = Rewriter::new(TextKind::Vtt, "?token=t1".to_owned());
    let text = vtt
        .feed(b"WEBVTT\n\n00:00:00.000 --> 00:00:10.000\n1796040000-preview.jpg\n\n")
        .unwrap();
    assert!(
        String::from_utf8_lossy(&text).contains("\n1796040000-preview.jpg?token=t1\n"),
        "{text:?}"
    );
    // Without a query the names pass as they are, still checked.
    let mut bare = Rewriter::new(TextKind::Playlist, String::new());
    assert_eq!(
        &bare.feed(b"1796040000000.ts\n").unwrap()[..],
        b"1796040000000.ts\n"
    );
    let mut long = Rewriter::new(TextKind::Playlist, "?t".to_owned());
    assert!(long.feed(&vec![b'#'; 9000]).is_err());
}

#[test]
fn no_foreign_address_or_uri_tag_reaches_the_viewer() {
    for line in [
        "https://elsewhere.example/1796040006000.ts",
        "//elsewhere.example/1796040006000.ts",
        "1796040006000.ts?already=1",
        "../other/1796040006000.ts",
        "/link/v1/streams/up/dvr/1796040006000.ts",
        "#EXT-X-KEY:METHOD=AES-128,URI=\"https://keys.example/k\"",
        "#EXT-X-MAP:URI=\"init.mp4\"",
        "#EXT-X-MEDIA:TYPE=AUDIO,URI=\"a.m3u8\"",
        "index.m3u8",
    ] {
        let mut r = Rewriter::new(TextKind::Playlist, "?token=t1".to_owned());
        let text = format!("#EXTM3U\n{line}\n");
        assert!(r.feed(text.as_bytes()).is_err(), "{line}");
        let mut r = Rewriter::new(TextKind::Playlist, String::new());
        assert!(
            r.feed(line.as_bytes()).is_ok() && r.finish().is_err(),
            "{line} at the end"
        );
    }
    for line in [
        "https://elsewhere.example/1796040000-preview.jpg",
        "NOTE x",
        "<b>x</b>",
    ] {
        let mut r = Rewriter::new(TextKind::Vtt, String::new());
        assert!(
            r.feed(format!("WEBVTT\n\n{line}\n").as_bytes()).is_err(),
            "{line}"
        );
    }
}

/// A feed of the given chunks.
struct Chunks(Vec<Bytes>);

#[async_trait::async_trait]
impl TsFeed for Chunks {
    async fn next_chunk(&mut self) -> Result<Option<Bytes>, FetchError> {
        Ok((!self.0.is_empty()).then(|| self.0.remove(0)))
    }
}

#[tokio::test]
async fn pieces_are_at_most_one_chunk_long() {
    let mut p = Pieces::new(
        Box::new(Chunks(vec![
            Bytes::from(vec![1u8; CHUNK * 2 + 10]),
            Bytes::from_static(b"x"),
        ])),
        None,
    );
    let mut sizes = Vec::new();
    while let Some(piece) = p.next_piece().await.unwrap() {
        sizes.push(piece.len());
    }
    assert_eq!(sizes, vec![CHUNK, CHUNK, 10, 1]);
}

// ---- through the play routes, with a fake upstream ------------------------------------

const KEY: &str = "0123456789abcdef0123456789abcdef";
/// The upstream's recorded range, Unix seconds.
const FROM: u64 = 1_796_000_000;
const TO: u64 = 1_796_040_000;

struct Rig {
    router: axum::Router,
    play: crate::PlayState,
    connector: Arc<FakeConnector>,
    sessions: SessionRegistry,
    store: ConfigStore,
    _state: LinkState,
}

impl Rig {
    fn script(&self, file: &str, reply: DvrReply) {
        self.connector
            .fake("hq")
            .script
            .lock()
            .unwrap()
            .dvr
            .insert(file.to_owned(), reply);
    }

    fn asks(&self) -> Vec<(String, String, DvrAsk)> {
        self.connector.fake("hq").dvr_asks.lock().unwrap().clone()
    }

    async fn get(&self, path: &str, headers: &[(&str, &str)]) -> axum::response::Response {
        let mut b = Request::builder().method(Method::GET).uri(path);
        for (k, v) in headers {
            b = b.header(*k, *v);
        }
        self.router
            .clone()
            .oneshot(b.body(Body::empty()).unwrap())
            .await
            .unwrap()
    }
}

async fn settle() {
    for _ in 0..30 {
        tokio::task::yield_now().await;
    }
}

async fn text(r: axum::response::Response) -> String {
    let body = axum::body::to_bytes(r.into_body(), 1 << 20).await.unwrap();
    String::from_utf8_lossy(&body).into_owned()
}

/// A server with the upstream `hq` and the stream `ch1`, which pulls `up` from it, keeps no
/// archive, relays its catch-up and needs the token `tok` to play.
async fn rig() -> Rig {
    static N: AtomicU64 = AtomicU64::new(0);
    let dir = std::env::temp_dir().join(format!(
        "gammity-dvr-proxy-{}-{}",
        std::process::id(),
        N.fetch_add(1, Ordering::Relaxed)
    ));
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("gammity.json");
    std::fs::write(
        &path,
        format!(
            r#"{{ "version": 1, "settings": {{ "data_dir": "{}", "dvr": {{ "max_exports": 1 }} }},
                "http": {{ "listeners": [{{ "bind": "127.0.0.1:8000" }}] }},
                "auth": {{ "backends": [{{ "type": "static", "id": "list", "tokens": [
                    {{ "token": "tok", "streams": ["ch1"] }} ] }}] }},
                "link": {{ "upstreams": [
                    {{ "id": "hq", "url": "https://hq.example.net", "peer": "edge", "key": "{KEY}" }},
                    {{ "id": "hq2", "url": "https://hq2.example.net", "peer": "edge", "key": "{KEY}" }} ] }},
                "streams": [ {{ "id": "ch1", "play": {{ "backend": "list" }},
                    "dvr": {{ "enabled": false, "sync": {{ "mode": "proxy" }} }},
                    "inputs": [ {{ "type": "gammity", "id": "g", "from": ["hq"], "stream": "up" }} ] }},
                    {{ "id": "enc",
                    "inputs": [ {{ "type": "gammity", "id": "g", "from": ["hq"], "stream": "up" }} ] }} ] }}"#,
            dir.join("data").display()
        ),
    )
    .unwrap();
    let store = ConfigStore::open(&path).unwrap();
    let connector = Arc::new(FakeConnector::default());
    let state = LinkState::with_connector(
        store.clone(),
        Arc::new(super::super::InstanceCell::new(store.clone())),
        Arc::clone(&connector) as Arc<dyn super::super::client::Connector>,
    );
    {
        let fake = connector.fake("hq");
        let mut script = fake.script.lock().unwrap();
        script.hello = Some(hello(1, 0));
        let mut d = descriptor("up", 1, true, &[]);
        d.dvr = Some(LinkDvrBlock {
            state: "recording".to_owned(),
            ranges: vec![(FROM, TO)],
            segment_s: 6,
            base: "/link/v1/streams/up/dvr/".to_owned(),
            ..LinkDvrBlock::default()
        });
        script.descriptors.insert("up".to_owned(), d);
    }
    connector.fake("hq2").script.lock().unwrap().hello = Some(hello(1, 0));
    state.apply(&store.config());
    settle().await;
    let proxy = Arc::new(DvrProxy::new(state.clone(), store.clone()));
    let sessions = SessionRegistry::new();
    sessions
        .access()
        .set(Arc::new(crate::auth::PolicyDecider::new(store.clone())));
    let sup = Supervisor::new(
        SourceRegistry::new(TaskTracker::new()),
        SupervisorConfig::default(),
    );
    let play = crate::PlayState::new(PlayRegistry::new(sessions.clone()), sup.view())
        .with_dvr(DvrHandle::new(), store.clone())
        .with_dvr_relay(proxy);
    Rig {
        router: crate::router_with_play(Some(play.clone())),
        play,
        connector,
        sessions,
        store,
        _state: state,
    }
}

fn playlist() -> DvrReply {
    DvrReply {
        status: 200,
        headers: vec![
            // Whatever the upstream says, the type is set here.
            ("content-type", "text/html".to_owned()),
            ("content-length", "64".to_owned()),
        ],
        chunks: vec![Bytes::from_static(
            b"#EXTM3U\n#EXTINF:6.0,\n1796000000000.ts\n#EXT-X-ENDLIST\n",
        )],
        endless: None,
    }
}

#[tokio::test(start_paused = true)]
async fn the_upstream_sees_only_the_file_name_range_and_tag() {
    let rig = rig().await;
    rig.script("index-1796000000-60.m3u8", playlist());
    let r = rig
        .get(
            "/dvr/ch1/archive-1796000000-60.m3u8?token=tok&x=1",
            &[
                ("cookie", "gammity_session=secret"),
                ("authorization", "Bearer api-token"),
                ("x-gammity-link-hops", "0"),
                ("if-none-match", "\"p1\""),
                ("x-forwarded-for", "192.0.2.7"),
            ],
        )
        .await;
    assert_eq!(r.status(), StatusCode::OK);
    assert!(
        r.headers().get(header::CONTENT_LENGTH).is_none(),
        "rewritten"
    );
    assert_eq!(
        r.headers()[header::CONTENT_TYPE],
        "application/vnd.apple.mpegurl"
    );
    assert_eq!(r.headers()[header::CACHE_CONTROL], "no-cache");
    let body = text(r).await;
    // The client's query travels along to the segments, exactly as on a local archive.
    assert!(
        body.contains("\n1796000000000.ts?token=tok&x=1\n"),
        "{body}"
    );
    assert!(!body.contains("hq.example.net") && !body.contains("/link/"));
    let asks = rig.asks();
    assert_eq!(asks.len(), 1);
    let (stream, file, ask) = &asks[0];
    // The upstream's id of the stream, the canonical file name, no query.
    assert_eq!(stream, "up");
    assert_eq!(file, "index-1796000000-60.m3u8");
    assert_eq!(
        ask,
        &DvrAsk {
            range: None,
            // A playlist is rewritten: its tag is not the upstream's.
            if_none_match: None,
            hops: 1,
        }
    );
}

#[tokio::test(start_paused = true)]
async fn the_local_policy_decides_before_any_upstream_request() {
    let rig = rig().await;
    rig.script("index-1796000000-60.m3u8", playlist());
    for path in [
        "/dvr/ch1/index-1796000000-60.m3u8",
        "/dvr/ch1/index-1796000000-60.m3u8?token=wrong",
        "/dvr/ch1/archive-1796000000-60.ts",
        "/dvr/ch1/timeshift_rel-60.ts",
    ] {
        let r = rig.get(path, &[]).await;
        assert!(
            matches!(r.status().as_u16(), 401 | 403),
            "{path}: {}",
            r.status()
        );
    }
    assert!(rig.asks().is_empty(), "nothing reached the upstream");
    // Local limits too: a range longer than max_clip_h (default 6 h).
    let r = rig
        .get("/dvr/ch1/index-1796000000-30000.m3u8?token=tok", &[])
        .await;
    assert_eq!(r.status(), StatusCode::BAD_REQUEST);
    assert!(rig.asks().is_empty());
}

#[tokio::test(start_paused = true)]
async fn ranges_pass_both_ways_and_exports_are_named_locally() {
    let rig = rig().await;
    rig.script(
        "1796000000000.ts",
        DvrReply {
            status: 206,
            headers: vec![
                ("content-type", "text/html".to_owned()),
                ("cache-control", "public, max-age=99999999".to_owned()),
                ("etag", "\"s1\"".to_owned()),
                ("content-range", "bytes 0-187/376".to_owned()),
                ("content-length", "188".to_owned()),
                ("x-upstream-secret", "never".to_owned()),
            ],
            chunks: vec![Bytes::from(vec![0x47; 188])],
            endless: None,
        },
    );
    let r = rig
        .get(
            "/dvr/ch1/1796000000000.ts?token=tok",
            &[("range", "bytes=0-187"), ("if-none-match", "\"s0\"")],
        )
        .await;
    assert_eq!(r.status(), StatusCode::PARTIAL_CONTENT);
    assert_eq!(r.headers()[header::CONTENT_TYPE], "video/mp2t");
    assert_eq!(r.headers()["x-content-type-options"], "nosniff");
    assert_eq!(
        r.headers()[header::CACHE_CONTROL],
        crate::play::dvr::proxy::segment_cache()
    );
    assert_eq!(r.headers()[header::ETAG], "\"s1\"");
    assert_eq!(r.headers()[header::CONTENT_RANGE], "bytes 0-187/376");
    assert_eq!(r.headers()[header::CONTENT_LENGTH], "188");
    assert!(r.headers().get("x-upstream-secret").is_none());
    assert_eq!(text(r).await.len(), 188);
    assert_eq!(rig.asks()[0].2.range.as_deref(), Some("bytes=0-187"));
    assert_eq!(rig.asks()[0].2.if_none_match.as_deref(), Some("\"s0\""));

    rig.script(
        "archive-1796000000-60.ts",
        DvrReply {
            status: 200,
            headers: vec![
                ("content-type", "video/mp2t".to_owned()),
                ("content-length", "376".to_owned()),
                (
                    "content-disposition",
                    "attachment; filename=\"up-1796000000-60.ts\"".to_owned(),
                ),
            ],
            chunks: vec![Bytes::from(vec![0x47; 376])],
            endless: None,
        },
    );
    let r = rig
        .get("/dvr/ch1/archive-1796000000-60.ts?token=tok", &[])
        .await;
    assert_eq!(r.status(), StatusCode::OK);
    assert_eq!(
        r.headers()[header::CONTENT_DISPOSITION],
        "attachment; filename=\"ch1-1796000000-60.ts\""
    );
    assert_eq!(r.headers()[header::CONTENT_LENGTH], "376");
    assert_eq!(text(r).await.len(), 376);
}

#[tokio::test(start_paused = true)]
async fn an_unreachable_upstream_is_a_502_that_names_nothing() {
    let rig = rig().await;
    rig.connector.fake("hq").script.lock().unwrap().dvr_error = Some(FetchError::Unreachable(
        "cannot connect: hq.example.net:443".to_owned(),
    ));
    let r = rig
        .get("/dvr/ch1/index-1796000000-60.m3u8?token=tok", &[])
        .await;
    assert_eq!(r.status(), StatusCode::BAD_GATEWAY);
    let body = text(r).await;
    assert!(body.starts_with("upstream_unavailable"), "{body}");
    assert!(!body.contains("hq"), "{body}");
    // The upstream's own 404 passes as a 404.
    rig.connector.fake("hq").script.lock().unwrap().dvr_error = None;
    let r = rig
        .get("/dvr/ch1/index-1796000060-60.m3u8?token=tok", &[])
        .await;
    assert_eq!(r.status(), StatusCode::NOT_FOUND);
}

#[tokio::test(start_paused = true)]
async fn recording_status_shows_the_upstreams_ranges_without_asking_it() {
    let rig = rig().await;
    let r = rig
        .get("/dvr/ch1/recording_status.json?token=tok", &[])
        .await;
    assert_eq!(r.status(), StatusCode::OK);
    let v: serde_json::Value = serde_json::from_str(&text(r).await).unwrap();
    assert_eq!(v["state"], "recording");
    assert_eq!(
        v["ranges"],
        serde_json::json!([{ "from": FROM, "duration": TO - FROM }])
    );
    assert!(rig.asks().is_empty());
}

#[tokio::test(start_paused = true)]
async fn the_hop_counter_stops_a_long_chain() {
    let rig = rig().await;
    rig.script("index-1796000000-60.m3u8", playlist());
    let headers = HeaderMap::new();
    let r = rig
        .play
        .serve_dvr_peer(
            "ch1",
            "index-1796000000-60.m3u8",
            "downstream",
            3,
            1000,
            &Method::GET,
            &headers,
        )
        .await;
    assert_eq!(r.status(), StatusCode::OK);
    // A peer gets the playlist as it is: no query to append.
    assert!(text(r).await.contains("\n1796000000000.ts\n"));
    assert_eq!(rig.asks()[0].2.hops, 4);
    let r = rig
        .play
        .serve_dvr_peer(
            "ch1",
            "index-1796000000-60.m3u8",
            "downstream",
            4,
            1000,
            &Method::GET,
            &headers,
        )
        .await;
    assert_eq!(r.status(), StatusCode::LOOP_DETECTED);
    assert_eq!(rig.asks().len(), 1, "the fifth hop was not asked for");
    // A peer never gets a key.
    let r = rig
        .play
        .serve_dvr_peer(
            "ch1",
            "key/1.key",
            "downstream",
            0,
            1000,
            &Method::GET,
            &headers,
        )
        .await;
    assert_eq!(r.status(), StatusCode::NOT_FOUND);
}

#[tokio::test(start_paused = true)]
async fn a_stalled_client_holds_one_piece_and_is_let_go() {
    let rig = rig().await;
    let counter = Arc::new(EndlessCounter::default());
    rig.script(
        "timeshift_rel-60.ts",
        DvrReply {
            status: 200,
            headers: vec![("content-type", "video/mp2t".to_owned())],
            chunks: Vec::new(),
            endless: Some(Arc::clone(&counter)),
        },
    );
    let r = rig.get("/dvr/ch1/timeshift_rel-60.ts?token=tok", &[]).await;
    assert_eq!(r.status(), StatusCode::OK);
    assert_eq!(
        rig.sessions.len(),
        1,
        "an HTTP-TS session as for a local archive"
    );
    // The client reads nothing: one piece is queued, the upstream is not read further.
    tokio::time::sleep(Duration::from_secs(2)).await;
    assert_eq!(counter.pulls.load(Ordering::SeqCst), 1);
    tokio::time::sleep(Duration::from_secs(2)).await;
    assert_eq!(counter.pulls.load(Ordering::SeqCst), 1);
    assert!(!counter.dropped.load(Ordering::SeqCst));
    // After the stall time the request ends as a slow consumer and lets the upstream go.
    tokio::time::sleep(crate::play::dvr::proxy::STALL + Duration::from_secs(1)).await;
    settle().await;
    assert!(counter.dropped.load(Ordering::SeqCst));
    assert_eq!(counter.pulls.load(Ordering::SeqCst), 1);
    drop(r);
    settle().await;
}

#[tokio::test(start_paused = true)]
async fn a_reading_client_gets_the_body_in_pieces() {
    let rig = rig().await;
    rig.script(
        "archive-1796000000-60.ts",
        DvrReply {
            status: 200,
            headers: vec![("content-type", "video/mp2t".to_owned())],
            chunks: vec![
                Bytes::from(vec![0x47; CHUNK * 3]),
                Bytes::from(vec![0x47; 1000]),
            ],
            endless: None,
        },
    );
    let r = rig
        .get("/dvr/ch1/archive-1796000000-60.ts?token=tok", &[])
        .await;
    assert_eq!(r.status(), StatusCode::OK);
    use http_body_util::BodyExt;
    let mut body = r.into_body();
    let mut sizes = Vec::new();
    while let Some(frame) = body.frame().await {
        let frame = frame.unwrap();
        if let Some(data) = frame.data_ref() {
            sizes.push(data.len());
        }
    }
    assert_eq!(sizes, vec![CHUNK, CHUNK, CHUNK, 1000]);
}

#[tokio::test(start_paused = true)]
async fn a_stream_that_demands_encryption_is_never_answered_from_the_upstream() {
    let rig = rig().await;
    rig.script("index-1796000000-60.m3u8", playlist());
    // Validation refuses `encryption` with `proxy`; an overlay does not pass validation.
    let dvr: gammity_config::model::StreamDvr = serde_json::from_str(
        r#"{ "enabled": false, "sync": { "mode": "proxy" }, "encryption": { "method": "aes-128" } }"#,
    )
    .unwrap();
    rig.store.set_overlay(gammity_config::Overlay {
        parts: vec![gammity_config::DerivedPart {
            stream: "enc".to_owned(),
            part: gammity_config::Part::Dvr(dvr),
            origin: gammity_config::Origin::link("test".to_owned(), vec!["hq".to_owned()], None),
        }],
        ..gammity_config::Overlay::default()
    });
    assert!(
        rig.store
            .effective()
            .stream("enc")
            .unwrap()
            .dvr
            .as_ref()
            .unwrap()
            .encryption
            .is_some()
    );
    for path in [
        "/dvr/enc/index-1796000000-60.m3u8",
        "/dvr/enc/1796000000000.ts",
        "/dvr/enc/archive-1796000000-60.ts",
    ] {
        let r = rig.get(path, &[]).await;
        assert_eq!(r.status(), StatusCode::NOT_FOUND, "{path}");
    }
    assert!(rig.asks().is_empty(), "nothing was asked of the upstream");
}

#[tokio::test(start_paused = true)]
async fn a_redirect_is_rendered_below_the_viewers_path_or_refused() {
    let rig = rig().await;
    let redirect = |location: &str| DvrReply {
        status: 302,
        headers: vec![("location", location.to_owned())],
        chunks: Vec::new(),
        endless: None,
    };
    for (location, expected) in [
        (
            "1796000002-preview.mp4",
            Some("/dvr/ch1/1796000002-preview.mp4?token=tok"),
        ),
        (
            "https://evil.example/x/1796000002-preview.mp4",
            Some("/dvr/ch1/1796000002-preview.mp4?token=tok"),
        ),
        ("https://evil.example/", None),
        ("//evil.example/x", None),
        ("1796000002-preview.mp4?steal=1", None),
        ("1796000002-preview.mp4/../../admin", None),
        ("javascript:alert(1)", None),
        ("", None),
    ] {
        rig.script("1796000001-preview.mp4", redirect(location));
        let r = rig
            .get("/dvr/ch1/1796000001-preview.mp4?token=tok", &[])
            .await;
        match expected {
            Some(path) => {
                assert_eq!(r.status(), StatusCode::FOUND, "{location}");
                assert_eq!(r.headers()[header::LOCATION], path, "{location}");
            }
            None => {
                assert_eq!(r.status(), StatusCode::BAD_GATEWAY, "{location}");
                assert!(r.headers().get(header::LOCATION).is_none(), "{location}");
            }
        }
    }
}

#[tokio::test]
async fn a_peer_has_eight_requests_at_a_time_and_another_peer_is_not_affected() {
    let rig = rig().await;
    rig.script(
        "1796000000000.ts",
        DvrReply {
            status: 200,
            headers: Vec::new(),
            chunks: Vec::new(),
            endless: Some(Arc::new(EndlessCounter::default())),
        },
    );
    let ask = |peer: &'static str| {
        let play = rig.play.clone();
        async move {
            play.serve_dvr_peer(
                "ch1",
                "1796000000000.ts",
                peer,
                0,
                1000,
                &Method::GET,
                &HeaderMap::new(),
            )
            .await
        }
    };
    // Eight segments whose bodies nobody reads hold the eight places of peer "c".
    let mut held = Vec::new();
    for _ in 0..crate::play::dvr::MAX_PER_CLIENT {
        let r = ask("c").await;
        assert_eq!(r.status(), StatusCode::OK);
        held.push(r);
    }
    let r = ask("c").await;
    assert_eq!(r.status(), StatusCode::SERVICE_UNAVAILABLE);
    let r = ask("d").await;
    assert_eq!(
        r.status(),
        StatusCode::OK,
        "another peer has places of its own"
    );
    drop(held);
}

#[tokio::test(start_paused = true)]
async fn a_head_never_starts_a_stream_or_an_export_at_the_upstream() {
    let rig = rig().await;
    rig.script("index-1796000000-60.m3u8", playlist());
    let head = |path: &'static str| {
        let router = rig.router.clone();
        async move {
            router
                .oneshot(
                    Request::builder()
                        .method(Method::HEAD)
                        .uri(path)
                        .body(Body::empty())
                        .unwrap(),
                )
                .await
                .unwrap()
        }
    };
    let r = head("/dvr/ch1/archive-1796000000-60.ts?token=tok").await;
    assert_eq!(r.status(), StatusCode::OK);
    assert_eq!(r.headers()[header::CONTENT_TYPE], "video/mp2t");
    assert_eq!(
        r.headers()[header::CONTENT_DISPOSITION],
        "attachment; filename=\"ch1-1796000000-60.ts\""
    );
    assert!(text(r).await.is_empty());
    // A time the upstream has nothing of.
    let r = head("/dvr/ch1/archive-1796100000-60.ts?token=tok").await;
    assert_eq!(r.status(), StatusCode::NOT_FOUND);
    let r = head("/dvr/ch1/timeshift_rel-60.ts?token=tok").await;
    assert_eq!(r.status(), StatusCode::NOT_FOUND);
    assert!(rig.asks().is_empty(), "no stream, no export upstream");
    assert_eq!(rig.sessions.len(), 0, "a HEAD opens no session");
    // A playlist is small: its HEAD asks the upstream and sends no body.
    let r = head("/dvr/ch1/index-1796000000-60.m3u8?token=tok").await;
    assert_eq!(r.status(), StatusCode::OK);
    assert!(text(r).await.is_empty());
    assert_eq!(rig.asks().len(), 1);
}

#[tokio::test(start_paused = true)]
async fn a_busy_upstream_is_a_503_with_retry_after() {
    let rig = rig().await;
    for status in [429, 503] {
        rig.script(
            "index-1796000000-60.m3u8",
            DvrReply {
                status,
                ..DvrReply::default()
            },
        );
        let r = rig
            .get("/dvr/ch1/index-1796000000-60.m3u8?token=tok", &[])
            .await;
        assert_eq!(r.status(), StatusCode::SERVICE_UNAVAILABLE, "{status}");
        assert_eq!(r.headers()[header::RETRY_AFTER], "5");
    }
    rig.connector.fake("hq").script.lock().unwrap().dvr_error = Some(FetchError::Busy);
    let r = rig
        .get("/dvr/ch1/index-1796000000-60.m3u8?token=tok", &[])
        .await;
    assert_eq!(r.status(), StatusCode::SERVICE_UNAVAILABLE);
}

#[tokio::test(start_paused = true)]
async fn a_hostile_playlist_ends_the_body_instead_of_reaching_the_viewer() {
    let rig = rig().await;
    rig.script(
        "index-1796000000-60.m3u8",
        DvrReply {
            status: 200,
            headers: Vec::new(),
            chunks: vec![Bytes::from_static(
                b"#EXTM3U\n#EXTINF:6.0,\nhttps://evil.example/1796000000000.ts\n",
            )],
            endless: None,
        },
    );
    let r = rig
        .get("/dvr/ch1/index-1796000000-60.m3u8?token=tok", &[])
        .await;
    assert_eq!(r.status(), StatusCode::OK);
    let body = axum::body::to_bytes(r.into_body(), 1 << 20).await;
    assert!(body.is_err(), "the body is cut, not finished");
}

#[tokio::test]
async fn groups_and_nodes_of_the_cluster_are_sources_of_a_replication() {
    // Task 15.10: `sync.from` names nodes and groups; a group stands for its other members
    // and every node holds the stream under the stream's own id.
    let (state, _) = crate::link::state::testing::test_state("");
    let proxy = DvrProxy::new(state.clone(), state.inner_store());
    let config = gammity_config::load_str(
        r#"{ "version": 1,
             "http": { "listeners": [{ "bind": "127.0.0.1:8000" },
                                      { "bind": "127.0.0.1:9000", "roles": ["cluster"] }] },
             "cluster": { "id": "n1", "secret": "cluster-secret-0123456789abcdef-0123",
                 "allow_plaintext": true,
                 "nodes": [ { "id": "n0", "url": "http://127.0.0.1:9001" },
                            { "id": "n1", "url": "http://127.0.0.1:9002" },
                            { "id": "n2", "url": "http://127.0.0.1:9003" } ],
                 "groups": [ { "id": "dvr", "nodes": ["n0", "n1", "n2"] } ] },
             "streams": [ { "id": "cam",
                 "inputs": [ { "type": "udp", "id": "i", "address": "239.255.0.1", "port": 5000 } ],
                 "dvr": { "retention_h": 1, "sync": { "mode": "repair", "from": ["dvr", "n2"] } } } ] }"#,
    )
    .unwrap()
    .config;
    let got = proxy.candidates(&config, "cam");
    assert_eq!(
        got,
        vec![
            ("n0".to_owned(), "cam".to_owned()),
            ("n2".to_owned(), "cam".to_owned())
        ],
        "this node is never its own source, and n2 is listed once"
    );
}

#[tokio::test(start_paused = true)]
async fn the_cluster_fallback_asks_the_chosen_nodes_in_order_under_the_streams_own_id() {
    // Task 15.11: the nodes come from the DVR range tables; the first that answers wins, the
    // stream is named as on this node, and the hop limit still holds.
    let rig = rig().await;
    rig.script("index-1796000000-60.m3u8", playlist());
    let proxy = DvrProxy::new(rig._state.clone(), rig.store.clone());
    let ask = DvrAsk {
        range: None,
        if_none_match: None,
        hops: 1,
    };
    // `gone` is not an upstream that is connected: the next node is asked.
    let nodes = vec!["gone".to_owned(), "hq".to_owned()];
    let relayed = proxy
        .open_via(&nodes, "cam", "index-1796000000-60.m3u8", &ask)
        .await
        .unwrap();
    assert_eq!(relayed.status, StatusCode::OK);
    assert_eq!(relayed.provider, "hq");
    let asks = rig.asks();
    assert_eq!(asks.len(), 1);
    assert_eq!(asks[0].0, "cam", "the id of the stream on this node");
    // No node left standing: a 502 for the viewer, no provider at all: nothing to ask.
    let only_gone = vec!["gone".to_owned()];
    let e = proxy
        .open_via(&only_gone, "cam", "index-1796000000-60.m3u8", &ask)
        .await
        .unwrap_err();
    assert!(matches!(e, RelayError::Unavailable(_)), "{e:?}");
    let e = proxy
        .open_via(&[], "cam", "index-1796000000-60.m3u8", &ask)
        .await
        .unwrap_err();
    assert!(matches!(e, RelayError::NoProvider(_)), "{e:?}");
    // A chain that is too long is refused before any node is asked.
    let long = DvrAsk {
        hops: MAX_HOPS + 1,
        ..ask
    };
    let e = proxy
        .open_via(&nodes, "cam", "index-1796000000-60.m3u8", &long)
        .await
        .unwrap_err();
    assert_eq!(e, RelayError::TooManyHops);
    assert_eq!(rig.asks().len(), 1);
}

#[tokio::test(start_paused = true)]
async fn a_holder_that_answers_404_hands_on_to_the_next_one() {
    // Task 15.11: a node's archive may have moved on since its table was read.
    let rig = rig().await;
    rig.connector
        .fake("hq2")
        .script
        .lock()
        .unwrap()
        .dvr
        .insert("index-1796000000-60.m3u8".to_owned(), playlist());
    let proxy = DvrProxy::new(rig._state.clone(), rig.store.clone());
    let ask = DvrAsk {
        range: None,
        if_none_match: None,
        hops: 1,
    };
    let name = "index-1796000000-60.m3u8";
    // hq has nothing (404), hq2 plays.
    let both = vec!["hq".to_owned(), "hq2".to_owned()];
    let r = proxy.open_via(&both, "cam", name, &ask).await.unwrap();
    assert_eq!((r.status, r.provider.as_str()), (StatusCode::OK, "hq2"));
    // Every holder answering 404 gives the 404.
    let r = proxy
        .open_via(&both, "cam", "index-1796000060-60.m3u8", &ask)
        .await
        .unwrap();
    assert_eq!(r.status, StatusCode::NOT_FOUND);
    // A 404 with a holder that is not reachable is not "nobody has it": a 502.
    let mixed = vec!["hq".to_owned(), "gone".to_owned()];
    assert!(matches!(
        proxy.open_via(&mixed, "cam", name, &ask).await,
        Err(RelayError::Unavailable(_))
    ));
}

// ---- fMP4 forms (AD-68, task 16.2) -------------------------------------------------------

#[test]
fn fmp4_manifests_and_playlists_get_the_query_and_nothing_else() {
    let mut mpd = Rewriter::new(TextKind::Mpd, "?token=t1&x=2".to_owned());
    let text = mpd
        .feed(
            b"<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n\
              <MPD xmlns=\"urn:mpeg:dash:schema:mpd:2011\" type=\"static\">\n\
              <Initialization sourceURL=\"video/init-1796040000000.mp4\"/>\n\
              <S t=\"1\" d=\"90000\"/>\n\
              <SegmentURL media=\"audio0/1796040000000.m4s\"/>\n</MPD>\n",
        )
        .unwrap();
    let text = String::from_utf8_lossy(&text);
    assert!(
        text.contains("sourceURL=\"video/init-1796040000000.mp4?token=t1&amp;x=2\""),
        "{text}"
    );
    assert!(text.contains("media=\"audio0/1796040000000.m4s?token=t1&amp;x=2\""));
    assert!(text.contains("<S t=\"1\" d=\"90000\"/>"));
    // What a gammity manifest holds passes, in any case of the names.
    let mut ok = Rewriter::new(TextKind::Mpd, String::new());
    ok.feed(
        b"<UTCTiming schemeIdUri=\"urn:mpeg:dash:utc:direct:2014\" value=\"2026-11-30T12:00:00.000Z\"/>\n\
          <Representation id=\"video\" codecs=\"avc1.42c00b\" bandwidth=\"6\" sar=\"1:1\">\n\
          <Label>nld</Label>\n<segmenturl MEDIA=\"video/1796040000000.m4s\"/>\n</Representation>\n",
    )
    .unwrap();
    for line in [
        "<BaseURL>https://elsewhere.example/</BaseURL>",
        "<SegmentURL media=\"https://elsewhere.example/a.m4s\"/>",
        "<SegmentURL media=\"../x/1796040000000.m4s\"/>",
        "<Location>x</Location>",
        "<dashif:laurl>x</dashif:laurl>",
        "<dashif:Laurl>https://lic.example/</dashif:Laurl>",
        "<UTCTiming schemeIdUri=\"urn:mpeg:dash:utc:http-xsdate:2014\" value=\"//evil.example/time\"/>",
        "<UTCTiming schemeIdUri=\"urn:mpeg:dash:utc:http-xsdate:2014\" value=\"HTTPS:evil.example\"/>",
        "<SEGMENTURL MEDIA=\"//evil.example/1796040000000.m4s\"/>",
        "<SegmentURL media=\"video/1796040000000.m4s\" foo=\"bar\"/>",
        "<Representation id=\"video\" codecs=\"javascript:x\">",
        "<MPD xmlns=\"http://evil.example/\">",
        "<Label>//evil.example</Label>",
        "<ContentProtection schemeIdUri=\"urn:mpeg:dash:mp4protection:2011\"/>",
        "plain text",
    ] {
        let mut r = Rewriter::new(TextKind::Mpd, String::new());
        assert!(
            r.feed(format!("<MPD>\n{line}\n").as_bytes()).is_err(),
            "{line}"
        );
    }
    // HLS-fMP4: the map and the renditions name catch-up files; the media playlist of a
    // track names the files of its own directory.
    let mut pl = Rewriter::new(TextKind::Playlist, "?token=t1".to_owned());
    let text = pl
        .feed(
            b"#EXTM3U\n#EXT-X-MEDIA:TYPE=AUDIO,GROUP-ID=\"aud\",NAME=\"a\",URI=\"audio0.hls/index-1796040000-60.fmp4.m3u8\"\n\
              video.hls/index-1796040000-60.fmp4.m3u8\n#EXT-X-MAP:URI=\"init-1796040000000.mp4\"\n\
              1796040000000.m4s\n",
        )
        .unwrap();
    let text = String::from_utf8_lossy(&text);
    assert!(text.contains("URI=\"audio0.hls/index-1796040000-60.fmp4.m3u8?token=t1\"\n"));
    assert!(text.contains("\nvideo.hls/index-1796040000-60.fmp4.m3u8?token=t1\n"));
    assert!(text.contains("#EXT-X-MAP:URI=\"init-1796040000000.mp4?token=t1\"\n"));
    assert!(text.contains("\n1796040000000.m4s?token=t1\n"));
    for line in [
        "#EXT-X-MAP:URI=\"https://elsewhere.example/init.mp4\"",
        "#EXT-X-MAP:URI=\"init-1796040000000.mp4\",URI=\"x\"",
        "#EXT-X-KEY:METHOD=SAMPLE-AES,URI=\"init-1796040000000.mp4\"",
    ] {
        let mut r = Rewriter::new(TextKind::Playlist, String::new());
        assert!(r.feed(format!("{line}\n").as_bytes()).is_err(), "{line}");
    }
}

#[tokio::test(start_paused = true)]
async fn the_fmp4_forms_are_relayed_under_their_canonical_names() {
    let rig = rig().await;
    rig.script(
        "index-1796000000-60.mpd",
        DvrReply {
            status: 200,
            headers: vec![("content-type", "text/plain".to_owned())],
            chunks: vec![Bytes::from_static(
                b"<MPD type=\"static\">\n<SegmentURL media=\"video/1796000000000.m4s\"/>\n</MPD>\n",
            )],
            endless: None,
        },
    );
    let r = rig
        .get("/dvr/ch1/archive-1796000000-60.mpd?token=tok", &[])
        .await;
    assert_eq!(r.status(), StatusCode::OK);
    assert_eq!(r.headers()[header::CONTENT_TYPE], "application/dash+xml");
    let body = text(r).await;
    assert!(
        body.contains("media=\"video/1796000000000.m4s?token=tok\""),
        "{body}"
    );
    rig.script(
        "video/1796000000000.m4s",
        DvrReply {
            status: 200,
            headers: vec![("content-length", "8".to_owned())],
            chunks: vec![Bytes::from_static(b"\0\0\0\x08mdat")],
            endless: None,
        },
    );
    let r = rig
        .get("/dvr/ch1/video/1796000000000.m4s?token=tok", &[])
        .await;
    assert_eq!(r.status(), StatusCode::OK);
    assert_eq!(r.headers()[header::CONTENT_TYPE], "video/mp4");
    assert_eq!(text(r).await.len(), 8);
    // `?container=fmp4` and `?faststart=1` reach the upstream as canonical names.
    rig.script(
        "index-1796000000-60.fmp4.m3u8",
        DvrReply {
            status: 200,
            headers: Vec::new(),
            chunks: vec![Bytes::from_static(
                b"#EXTM3U\nvideo.hls/index-1796000000-60.fmp4.m3u8\n",
            )],
            endless: None,
        },
    );
    let r = rig
        .get(
            "/dvr/ch1/index-1796000000-60.m3u8?container=fmp4&token=tok",
            &[],
        )
        .await;
    assert_eq!(r.status(), StatusCode::OK);
    rig.script(
        "archive-1796000000-60.faststart.mp4",
        DvrReply {
            status: 200,
            headers: vec![(
                "content-disposition",
                "attachment; filename=\"up-1796000000-60.mp4\"".to_owned(),
            )],
            chunks: vec![Bytes::from_static(b"\0\0\0\x08ftyp")],
            endless: None,
        },
    );
    let r = rig
        .get(
            "/dvr/ch1/archive-1796000000-60.mp4?faststart=1&token=tok",
            &[],
        )
        .await;
    assert_eq!(r.status(), StatusCode::OK);
    assert_eq!(r.headers()[header::CONTENT_TYPE], "video/mp4");
    assert_eq!(
        r.headers()[header::CONTENT_DISPOSITION],
        "attachment; filename=\"ch1-1796000000-60.mp4\""
    );
    let files: Vec<String> = rig.asks().into_iter().map(|(_, f, _)| f).collect();
    assert_eq!(
        files,
        [
            "index-1796000000-60.mpd",
            "video/1796000000000.m4s",
            "index-1796000000-60.fmp4.m3u8",
            "archive-1796000000-60.faststart.mp4",
        ]
    );
}

/// One segment with a PAT, a PMT (video 0x101, audio 0x102 and 0x103) and a packet per stream.
fn two_audio_segment() -> Vec<u8> {
    use gammity_ts::psi::pat::{Pat, PatEntry};
    use gammity_ts::psi::pmt::PmtStream;
    use gammity_ts::section::SectionPacketizer;
    let stream = |stream_type, pid| PmtStream {
        stream_type,
        pid,
        descriptors: vec![],
    };
    let pmt = gammity_ts::Pmt {
        program_number: 1,
        version: 1,
        current_next: true,
        section_number: 0,
        last_section_number: 0,
        pcr_pid: 0x101,
        program_descriptors: vec![],
        streams: vec![
            stream(0x1B, 0x101),
            stream(0x0F, 0x102),
            stream(0x0F, 0x103),
        ],
    };
    let mut ts = Vec::new();
    let pat = Pat::new(
        1,
        1,
        vec![PatEntry {
            program_number: 1,
            pid: 0x100,
        }],
    );
    SectionPacketizer::new(0)
        .unwrap()
        .packetize(&pat.to_section().unwrap(), 0, &mut ts);
    SectionPacketizer::new(0x100)
        .unwrap()
        .packetize(&pmt.to_section().unwrap(), 0, &mut ts);
    for pid in [0x101_u16, 0x102, 0x103] {
        let mut p = [0xAA_u8; 188];
        p[0] = 0x47;
        p[1] = (pid >> 8) as u8;
        p[2] = pid as u8;
        p[3] = 0x10;
        ts.extend_from_slice(&p);
    }
    ts
}

fn pids_of(ts: &[u8]) -> Vec<u16> {
    ts.chunks(188)
        .map(|p| (u16::from(p[1] & 0x1F) << 8) | u16::from(p[2]))
        .collect()
}

#[tokio::test(start_paused = true)]
async fn a_relayed_segment_obeys_a_track_selection() {
    let rig = rig().await;
    let segment = two_audio_segment();
    rig.script(
        "1796000000000.ts",
        DvrReply {
            status: 200,
            headers: vec![
                ("content-type", "video/mp2t".to_owned()),
                ("content-length", segment.len().to_string()),
            ],
            chunks: vec![Bytes::from(segment.clone())],
            endless: None,
        },
    );
    // Without a selection the upstream's bytes pass as they are.
    let r = rig.get("/dvr/ch1/1796000000000.ts?token=tok", &[]).await;
    assert_eq!(r.status(), StatusCode::OK);
    let whole = axum::body::to_bytes(r.into_body(), 1 << 20).await.unwrap();
    assert_eq!(whole.as_ref(), segment.as_slice());

    // `tracks=a2` (and the percent-encoded form of `a2,v1`): only those streams reach the viewer.
    for query in ["tracks=a2", "tracks=a2%2Cv1"] {
        let r = rig
            .get(&format!("/dvr/ch1/1796000000000.ts?token=tok&{query}"), &[])
            .await;
        assert_eq!(r.status(), StatusCode::OK, "{query}");
        assert!(
            r.headers().get(header::CONTENT_LENGTH).is_none(),
            "the length is no longer the upstream's"
        );
        let body = axum::body::to_bytes(r.into_body(), 1 << 20).await.unwrap();
        let pids = pids_of(&body);
        assert!(
            pids.contains(&0x103) && !pids.contains(&0x102),
            "{query}: {pids:?}"
        );
        assert_eq!(pids.contains(&0x101), query.contains("v1"), "{query}");
        assert!(body.len() < segment.len());
    }
    // A malformed selection is refused before anything is asked of the upstream.
    let asks = rig.asks().len();
    let r = rig
        .get("/dvr/ch1/1796000000000.ts?token=tok&tracks=a0", &[])
        .await;
    assert_eq!(r.status(), StatusCode::BAD_REQUEST);
    assert_eq!(rig.asks().len(), asks);
}
