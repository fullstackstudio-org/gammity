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

    // A delta update of a playlist that is not longer than the skip boundary (three 1 s
    // segments, boundary six target durations) is the full playlist.
    let r = get(addr, "/hls/s1/index.m3u8?token=t&_HLS_skip=YES").await;
    assert_eq!(r.status, 200, "{}", r.text());
    let text = r.text();
    assert!(text.contains(",CAN-SKIP-UNTIL="), "{text}");
    assert!(!text.contains("#EXT-X-SKIP"), "{text}");
    assert!(!text.contains("_HLS_"), "{text}");

    // Bad directives: 400, never cached.
    for q in [
        "_HLS_part=1",
        "_HLS_msn=abc",
        &format!("_HLS_msn={}", seq + 10),
        "_HLS_skip=NO",
        &format!("_HLS_msn={seq}&_HLS_skip=yes"),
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

fn value<'a>(text: &'a str, tag: &str) -> &'a str {
    text.lines().find_map(|l| l.strip_prefix(tag)).unwrap()
}

/// The `#EXTINF` durations of a playlist, milliseconds.
fn durations(text: &str) -> Vec<u64> {
    text.lines()
        .filter_map(|l| l.strip_prefix("#EXTINF:"))
        .map(|d| {
            let (s, ms) = d.trim_end_matches(',').split_once('.').unwrap();
            s.parse::<u64>().unwrap() * 1000 + ms.parse::<u64>().unwrap()
        })
        .collect()
}

/// Playlist delta updates (`_HLS_skip`, RFC 8216bis) combined with a blocking reload, the
/// play token and a track selection: the skipped segments are older than `CAN-SKIP-UNTIL`,
/// the numbering is that of the full playlist and the query (without the `_HLS_`
/// directives) stays on every URI.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn delta_updates_with_blocking_reloads_over_http() {
    let sessions = SessionRegistry::new();
    let play = PlayRegistry::new(sessions.clone());
    let cfg: HlsOutput = serde_json::from_value(serde_json::json!({
        "id": "hls", "segment_s": 1, "window": 10, "low_latency": { "part_ms": 250 }
    }))
    .unwrap();
    let spec = OutputSpec {
        id: OutputId::new("hls"),
        fingerprint: 1,
        factory: Arc::new(HlsFactory::new("s1", &cfg, play.clone()).unwrap()),
        gate: gammity_core::gate::SendGate::open(),
    };
    let source = MockSourceFactory::new("mock://ll-skip");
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
    // About 1 s segments: nine of them are longer than the boundary of six target durations.
    assert!(wait_until(Duration::from_secs(30), || endpoint.store().len() >= 9).await);

    let query = "token=t&tracks=v1a1";
    let r = get(addr, &format!("/hls/s1/index.m3u8?{query}")).await;
    assert_eq!(r.status, 200, "{}", r.text());
    let full = r.text();
    let target: u64 = value(&full, "#EXT-X-TARGETDURATION:").parse().unwrap();
    let boundary = 6 * target * 1000;
    let control = value(&full, "#EXT-X-SERVER-CONTROL:");
    assert!(
        control.starts_with(&format!(
            "CAN-BLOCK-RELOAD=YES,CAN-SKIP-UNTIL={}.000,PART-HOLD-BACK=",
            6 * target
        )),
        "{full}"
    );
    // No ad markers: date ranges are not advertised.
    assert!(!control.contains("CAN-SKIP-DATERANGES"), "{full}");
    assert!(!full.contains("#EXT-X-SKIP"), "{full}");

    // A blocking reload for the hinted part that asks for a delta update.
    let (seq, part) = hint(&full);
    let r = get(
        addr,
        &format!("/hls/s1/index.m3u8?{query}&_HLS_msn={seq}&_HLS_part={part}&_HLS_skip=YES"),
    )
    .await;
    assert_eq!(r.status, 200, "{}", r.text());
    assert_eq!(r.header("cache-control"), Some("no-cache"));
    let delta = r.text();
    assert!(delta.starts_with("#EXTM3U\n#EXT-X-VERSION:9\n"), "{delta}");
    assert!(
        delta.contains(&format!("URI=\"{seq}.{part}.ts?{query}\""))
            || delta.contains(&format!("\n{seq}.ts?{query}\n")),
        "the delta update has the part: {delta}"
    );
    assert!(!delta.contains("_HLS_"), "{delta}");
    let skipped: u64 = value(&delta, "#EXT-X-SKIP:SKIPPED-SEGMENTS=")
        .parse()
        .unwrap();
    assert!(skipped > 0, "{delta}");
    // The numbering is that of the full playlist: the first listed segment comes right after
    // the skipped ones, and every URI keeps the query.
    let msn: u64 = value(&delta, "#EXT-X-MEDIA-SEQUENCE:").parse().unwrap();
    let first_uri = delta
        .lines()
        .find(|l| !l.starts_with('#') && !l.is_empty())
        .unwrap();
    assert_eq!(
        first_uri,
        format!("{}.ts?{query}", msn + skipped),
        "{delta}"
    );
    assert!(
        delta
            .lines()
            .filter(|l| !l.starts_with('#') && !l.is_empty())
            .all(|l| l.ends_with(&format!(".ts?{query}"))),
        "{delta}"
    );
    // What is left after the skip covers the boundary (the skipped segments are older).
    let kept: u64 = durations(&delta).iter().sum();
    assert!(kept >= boundary, "{kept} ms < {boundary} ms: {delta}");
    // The full playlist of the same moment has the skipped segments in front.
    let r = get(
        addr,
        &format!("/hls/s1/index.m3u8?{query}&_HLS_msn={seq}&_HLS_part={part}"),
    )
    .await;
    let full = r.text();
    let full_msn: u64 = value(&full, "#EXT-X-MEDIA-SEQUENCE:").parse().unwrap();
    if full_msn == msn {
        assert_eq!(
            durations(&full).len() as u64,
            skipped + durations(&delta).len() as u64,
            "full: {full}\ndelta: {delta}"
        );
    }

    feeder.abort();
    sup.shutdown().await;
    cancel.cancel();
    let _ = server.await;
}
