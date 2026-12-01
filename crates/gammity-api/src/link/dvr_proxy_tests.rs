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
    let mut r = Rewriter::new("?token=t1".to_owned());
    let mut out = Vec::new();
    for chunk in [
        &b"#EXTM3U\r\n#EXTINF:6.0,\r\n17960400"[..],
        &b"00000.ts\r\n#EXT-X-DISCONTINUITY\nhttps://elsewhere.example/1796040006000.ts\n"[..],
        &b"1796040006000.ts?already=1\n1796040012000.ts"[..],
    ] {
        out.extend_from_slice(&r.feed(chunk).unwrap());
    }
    out.extend_from_slice(&r.finish());
    assert_eq!(
        String::from_utf8(out).unwrap(),
        "#EXTM3U\r\n#EXTINF:6.0,\r\n1796040000000.ts?token=t1\r\n#EXT-X-DISCONTINUITY\n\
         https://elsewhere.example/1796040006000.ts\n1796040006000.ts?already=1\n\
         1796040012000.ts?token=t1"
    );
    let mut vtt = Rewriter::new("?token=t1".to_owned());
    let text = vtt
        .feed(b"WEBVTT\n\n00:00:00.000 --> 00:00:10.000\n1796040000-preview.jpg\n\n")
        .unwrap();
    assert!(
        String::from_utf8_lossy(&text).contains("\n1796040000-preview.jpg?token=t1\n"),
        "{text:?}"
    );
    let mut long = Rewriter::new("?t".to_owned());
    assert!(long.feed(&vec![b'a'; 9000]).is_err());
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
                    {{ "id": "hq", "url": "https://hq.example.net", "peer": "edge", "key": "{KEY}" }} ] }},
                "streams": [ {{ "id": "ch1", "play": {{ "backend": "list" }},
                    "dvr": {{ "enabled": false, "sync": {{ "mode": "proxy" }} }},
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
        .with_dvr(DvrHandle::new(), store)
        .with_dvr_relay(proxy);
    Rig {
        router: crate::router_with_play(Some(play.clone())),
        play,
        connector,
        sessions,
        _state: state,
    }
}

fn playlist() -> DvrReply {
    DvrReply {
        status: 200,
        headers: vec![
            ("content-type", "application/vnd.apple.mpegurl".to_owned()),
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
            if_none_match: Some("\"p1\"".to_owned()),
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
                ("content-type", "video/mp2t".to_owned()),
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
            &[("range", "bytes=0-187")],
        )
        .await;
    assert_eq!(r.status(), StatusCode::PARTIAL_CONTENT);
    assert_eq!(r.headers()[header::CONTENT_RANGE], "bytes 0-187/376");
    assert_eq!(r.headers()[header::CONTENT_LENGTH], "188");
    assert!(r.headers().get("x-upstream-secret").is_none());
    assert_eq!(text(r).await.len(), 188);
    assert_eq!(rig.asks()[0].2.range.as_deref(), Some("bytes=0-187"));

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
            &Method::GET,
            &headers,
        )
        .await;
    assert_eq!(r.status(), StatusCode::LOOP_DETECTED);
    assert_eq!(rig.asks().len(), 1, "the fifth hop was not asked for");
    // A peer never gets a key.
    let r = rig
        .play
        .serve_dvr_peer("ch1", "key/1.key", "downstream", 0, &Method::GET, &headers)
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
