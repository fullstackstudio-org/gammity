//! DRM (AD-67) of the DASH and HLS-fMP4 outputs with a real server on a loopback port: mock
//! source -> passthrough stream -> encrypting outputs -> HTTP client. The manifest and the
//! playlists signal the protection, the init and media segments carry it, and the ClearKey
//! test endpoint hands out the key to a loopback client only while it is on.

#![allow(clippy::unwrap_used)]

use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;

use gammity_api::{PlayState, router_with_play, serve_router};
use gammity_config::model::{DashOutput, HlsOutput, StaticDrmProvider};
use gammity_core::access::{AccessDecider, AccessRequest, Decision};
use gammity_core::mock::{MockSourceFactory, wait_until};
use gammity_core::{
    ApplyPlan, OutputId, OutputSpec, SessionRegistry, SourceRegistry, Supervisor, SupervisorConfig,
    TaskTracker,
};
use gammity_output::drm::ProviderKeys;
use gammity_output::testing::{read_fixture, spawn_feeder, stream_spec};
use gammity_output::{DashFactory, HlsFactory, PlayRegistry};
use gammity_segment::mp4check::{check_fragment_protection, check_init_protection};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio_util::sync::CancellationToken;

/// An access policy that admits only the token `t0k`.
#[derive(Debug)]
struct TokenOnly;

#[async_trait::async_trait]
impl AccessDecider for TokenOnly {
    async fn decide(&self, request: &AccessRequest) -> Decision {
        if request.token.as_deref() == Some("t0k") {
            Decision::allow(None)
        } else {
            Decision::forbidden("token needed")
        }
    }
}

const WAIT: Duration = Duration::from_secs(20);
const KID: &str = "0123456789abcdef0123456789abcdef";
const KEY: &str = "00112233445566778899aabbccddeeff";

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

/// `path` with the token `t0k` in its query, unless it names a token already.
fn with_token(path: &str) -> String {
    if path.contains("token=") {
        path.to_owned()
    } else if path.contains('?') {
        format!("{path}&token=t0k")
    } else {
        format!("{path}?token=t0k")
    }
}

async fn send(addr: SocketAddr, method: &str, path: &str, body: &str) -> Reply {
    raw(addr, method, &with_token(path), body).await
}

/// A request exactly as given (no token added).
async fn raw(addr: SocketAddr, method: &str, path: &str, body: &str) -> Reply {
    let mut s = TcpStream::connect(addr).await.unwrap();
    let req = format!(
        "{method} {path} HTTP/1.1\r\nHost: test\r\nContent-Type: application/json\r\n\
         Content-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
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

async fn get(addr: SocketAddr, path: &str) -> Reply {
    send(addr, "GET", path, "").await
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn encrypted_dash_and_hls_signal_and_serve_clearkey() {
    let sessions = SessionRegistry::new();
    // Every request needs the token `t0k` (as a play token policy would).
    sessions.access().set(Arc::new(TokenOnly));
    let play = PlayRegistry::new(sessions.clone());
    let provider: StaticDrmProvider = serde_json::from_value(serde_json::json!({
        "id": "test", "keys": [{ "key_id": KID, "key": KEY }]
    }))
    .unwrap();
    // The ClearKey endpoint on, loopback only.
    play.drm().set(
        vec![("test".into(), ProviderKeys::from_static(&provider))],
        Some(Vec::new()),
    );
    let dash: DashOutput = serde_json::from_value(serde_json::json!({
        "id": "dash", "segment_s": 1, "window": 4, "drm": { "provider": "test" }
    }))
    .unwrap();
    let hls: HlsOutput = serde_json::from_value(serde_json::json!({
        "id": "hls", "segment_s": 1, "window": 4, "container": "fmp4",
        "drm": { "provider": "test", "scheme": "cbcs" }
    }))
    .unwrap();
    let specs = vec![
        OutputSpec {
            id: OutputId::new("dash"),
            fingerprint: 1,
            gate: gammity_core::gate::SendGate::open(),
            factory: Arc::new(DashFactory::new("s1", &dash, play.clone()).unwrap()),
            gate: gammity_core::gate::SendGate::open(),
        },
        OutputSpec {
            id: OutputId::new("hls"),
            fingerprint: 2,
            gate: gammity_core::gate::SendGate::open(),
            factory: Arc::new(HlsFactory::new("s1", &hls, play.clone()).unwrap()),
            gate: gammity_core::gate::SendGate::open(),
        },
    ];
    let source = MockSourceFactory::new("mock://drm");
    let mut sup = Supervisor::new(
        SourceRegistry::new(TaskTracker::new()),
        SupervisorConfig::default(),
    );
    let state = PlayState::new(play.clone(), sup.view());
    sup.apply(ApplyPlan::Add(stream_spec("s1", &source, specs)))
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
    assert!(wait_until(WAIT, || play.dash().endpoint("/dash/s1").is_some()).await);
    assert!(wait_until(WAIT, || play.hls().endpoint("/hls/s1").is_some()).await);
    let feeder = spawn_feeder(source.clone(), read_fixture("h264_aac_spts.ts"), 192);
    let dash_ep = play.dash().endpoint("/dash/s1").unwrap();
    let hls_ep = play.hls().endpoint("/hls/s1").unwrap();
    assert!(wait_until(WAIT, || dash_ep.store().len() >= 4).await);
    assert!(wait_until(WAIT, || hls_ep.cmaf_store().unwrap().len() >= 4).await);

    // DASH: ContentProtection with the key id, the ClearKey licence URL carries the token.
    let r = get(addr, "/dash/s1/manifest.mpd?token=t0k").await;
    assert_eq!(r.status, 200, "{}", r.text());
    let mpd = r.text();
    assert!(
        mpd.contains("cenc:default_KID=\"01234567-89ab-cdef-0123-456789abcdef\""),
        "{mpd}"
    );
    assert!(
        mpd.contains("<dashif:laurl>clearkey?token=t0k</dashif:laurl>"),
        "{mpd}"
    );
    let latest = dash_ep.store().latest().unwrap();
    for track in &latest.period.tracks {
        let r = get(addr, &format!("/dash/s1/{}/init.mp4", track.key)).await;
        let p = check_init_protection(&r.body).unwrap().unwrap();
        assert_eq!(p.scheme, "cenc");
        let r = get(
            addr,
            &format!("/dash/s1/{}/{}.m4s", track.key, latest.sequence),
        )
        .await;
        assert_eq!(r.status, 200);
        check_fragment_protection(&r.body, 8).unwrap();
    }

    // The licence: CORS preflight, then the key as a JSON Web Key.
    let r = send(addr, "OPTIONS", "/dash/s1/clearkey", "").await;
    assert_eq!(r.status, 204);
    assert_eq!(
        r.header("access-control-allow-methods"),
        Some("POST, OPTIONS")
    );
    let request = r#"{"kids":["ASNFZ4mrze8BI0VniavN7w"],"type":"temporary"}"#;
    let r = send(addr, "POST", "/dash/s1/clearkey?token=t0k", request).await;
    assert_eq!(r.status, 200, "{}", r.text());
    assert_eq!(r.header("content-type"), Some("application/json"));
    assert_eq!(r.header("cache-control"), Some("no-store"));
    let v: serde_json::Value = serde_json::from_slice(&r.body).unwrap();
    assert_eq!(v["keys"][0]["k"], "ABEiM0RVZneImaq7zN3u_w");
    assert_eq!(v["keys"][0]["kid"], "ASNFZ4mrze8BI0VniavN7w");
    let r = send(addr, "POST", "/dash/s1/clearkey", "{}").await;
    assert_eq!(r.status, 400);
    // The token is checked on the licence too: without it, refused before any key.
    let r = raw(addr, "POST", "/dash/s1/clearkey", request).await;
    assert_eq!(r.status, 403, "{}", r.text());
    assert!(!r.text().contains("\"k\""));

    // HLS: SAMPLE-AES key tags with the identity key URI, and the key itself.
    let r = get(addr, "/hls/s1/video.m3u8").await;
    let text = r.text();
    assert!(
        text.contains(&format!(
            "#EXT-X-KEY:METHOD=SAMPLE-AES,URI=\"drm/{KID}.key?token=t0k\",KEYID=0x{KID},\
             KEYFORMAT=\"identity\",KEYFORMATVERSIONS=\"1\""
        )),
        "{text}"
    );
    let master = get(addr, "/hls/s1/index.m3u8").await.text();
    assert!(
        master.contains("#EXT-X-SESSION-KEY:METHOD=SAMPLE-AES,"),
        "{master}"
    );
    let r = get(addr, &format!("/hls/s1/drm/{KID}.key")).await;
    assert_eq!(r.status, 200);
    assert_eq!(
        raw(addr, "GET", &format!("/hls/s1/drm/{KID}.key"), "")
            .await
            .status,
        403,
        "the identity key needs the token too"
    );
    assert_eq!(
        raw(
            addr,
            "GET",
            &format!("/hls/s1/drm/{KID}.key?token=nope"),
            ""
        )
        .await
        .status,
        403
    );
    assert_eq!(r.header("cache-control"), Some("no-store"));
    assert_eq!(
        r.body,
        [
            0x00, 0x11, 0x22, 0x33, 0x44, 0x55, 0x66, 0x77, 0x88, 0x99, 0xaa, 0xbb, 0xcc, 0xdd,
            0xee, 0xff
        ]
    );
    assert_eq!(
        get(addr, "/hls/s1/drm/ffffffffffffffffffffffffffffffff.key")
            .await
            .status,
        404
    );
    let hls_latest = hls_ep.cmaf_store().unwrap().latest().unwrap();
    let video = &hls_latest.period.tracks[0];
    let p = check_init_protection(
        &get(addr, &format!("/hls/s1/{}/init.mp4", video.key))
            .await
            .body,
    )
    .unwrap()
    .unwrap();
    assert_eq!((p.scheme.as_str(), p.pattern), ("cbcs", (1, 9)));

    // The endpoint off: refused, the media still served.
    play.drm().set(
        vec![("test".into(), ProviderKeys::from_static(&provider))],
        None,
    );
    assert_eq!(
        get(addr, &format!("/hls/s1/drm/{KID}.key")).await.status,
        403
    );
    assert_eq!(
        send(addr, "POST", "/dash/s1/clearkey", request)
            .await
            .status,
        403
    );
    assert_eq!(get(addr, "/dash/s1/manifest.mpd").await.status, 200);

    feeder.abort();
    cancel.cancel();
}
