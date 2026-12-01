//! Low-latency HLS over HTTP (AD-28): blocking playlist reloads and the hinted part through
//! the play router, with a real server on a loopback port: mock source -> passthrough
//! stream -> HLS output with `low_latency` -> HTTP client (raw TCP).

#![allow(clippy::unwrap_used, clippy::needless_pass_by_value)]

use std::net::SocketAddr;
use std::sync::Arc;
use std::time::{Duration, Instant};

use gammity_api::{PlayState, router_with_play, serve_router};
use gammity_config::model::HlsOutput;
use gammity_core::mock::{MockSourceFactory, wait_until};
use gammity_core::{
    ApplyPlan, OutputId, OutputSpec, SessionRegistry, SourceRegistry, Supervisor, SupervisorConfig,
    TaskTracker,
};
use gammity_output::testing::{read_fixture, spawn_feeder, stream_spec};
use gammity_output::{HlsFactory, PlayRegistry};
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
    let mut s = TcpStream::connect(addr).await.unwrap();
    let req = format!(
        "GET {path} HTTP/1.1\r\nHost: test\r\nUser-Agent: ll-test/1.0\r\nConnection: close\r\n\r\n"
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

/// The URI of the preload hint of a low-latency playlist, without its query.
fn hint(text: &str) -> (u64, u32) {
    let line = text
        .lines()
        .find(|l| l.starts_with("#EXT-X-PRELOAD-HINT:"))
        .unwrap();
    let uri = line
        .split("URI=\"")
        .nth(1)
        .unwrap()
        .split(['"', '?'])
        .next()
        .unwrap();
    let (seq, part) = uri.trim_end_matches(".ts").split_once('.').unwrap();
    (seq.parse().unwrap(), part.parse().unwrap())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn blocking_reloads_and_hinted_parts_over_http() {
    let sessions = SessionRegistry::new();
    let play = PlayRegistry::new(sessions.clone());
    let cfg: HlsOutput = serde_json::from_value(serde_json::json!({
        "id": "hls", "segment_s": 1, "window": 3, "low_latency": { "part_ms": 200 }
    }))
    .unwrap();
    let spec = OutputSpec {
        id: OutputId::new("hls"),
        fingerprint: 1,
        factory: Arc::new(HlsFactory::new("s1", &cfg, play.clone()).unwrap()),
        gate: gammity_core::gate::SendGate::open(),
    };
    let source = MockSourceFactory::new("mock://ll");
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
    // The fixture is 2 s with a keyframe every second, played at about 500 kbit/s.
    let feeder = spawn_feeder(source.clone(), read_fixture("h264_aac_spts.ts"), 500);
    let endpoint = play.hls().endpoint("/hls/s1").unwrap();
    assert!(wait_until(WAIT, || endpoint.store().len() >= 3).await);

    let r = get(addr, "/hls/s1/index.m3u8?token=t").await;
    assert_eq!(r.status, 200, "{}", r.text());
    assert_eq!(r.header("cache-control"), Some("no-cache"));
    let text = r.text();
    assert!(text.contains("CAN-BLOCK-RELOAD=YES"), "{text}");

    // Ask for the hinted part with a blocking reload: it arrives after about one part.
    let (seq, part) = hint(&text);
    let started = Instant::now();
    let r = get(
        addr,
        &format!("/hls/s1/index.m3u8?token=t&_HLS_msn={seq}&_HLS_part={part}"),
    )
    .await;
    let waited = started.elapsed();
    assert_eq!(r.status, 200, "{}", r.text());
    assert_eq!(r.header("cache-control"), Some("no-cache"));
    let text = r.text();
    assert!(
        text.contains(&format!("URI=\"{seq}.{part}.ts?token=t\""))
            || text.contains(&format!("\n{seq}.ts?token=t\n")),
        "the playlist has the part: {text}"
    );
    assert!(!text.contains("_HLS_"), "{text}");
    assert!(waited < Duration::from_secs(3), "{waited:?}");

    // The hinted part itself waits and then arrives in full, cached like a segment.
    let (seq, part) = hint(&text);
    let r = get(addr, &format!("/hls/s1/{seq}.{part}.ts?token=t")).await;
    assert_eq!(r.status, 200);
    assert_eq!(r.header("content-type"), Some("video/mp2t"));
    assert_eq!(r.header("cache-control"), Some("max-age=86400, immutable"));
    assert!(!r.body.is_empty() && r.body.len() % 188 == 0);
    assert_eq!(
        r.header("content-length"),
        Some(r.body.len().to_string().as_str())
    );

    // Bad directives: 400, never cached.
    for q in [
        "_HLS_part=1",
        "_HLS_msn=abc",
        &format!("_HLS_msn={}", seq + 10),
    ] {
        let r = get(addr, &format!("/hls/s1/index.m3u8?{q}")).await;
        assert_eq!(r.status, 400, "{q}: {}", r.text());
        assert_eq!(r.header("cache-control"), Some("no-store"));
        assert_eq!(r.header("access-control-allow-origin"), Some("*"));
    }

    // Stopping the stream ends a waiting request with a 404.
    feeder.abort();
    let latest = endpoint.store().latest().unwrap().sequence;
    let waiting = tokio::spawn(async move {
        get(addr, &format!("/hls/s1/index.m3u8?_HLS_msn={}", latest + 2)).await
    });
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert!(!waiting.is_finished());
    sup.shutdown().await;
    let r = waiting.await.unwrap();
    assert_eq!(r.status, 404, "{}", r.text());

    cancel.cancel();
    let _ = server.await;
}
