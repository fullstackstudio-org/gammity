//! HLS input against a tiny local HTTP server (plain TCP, hand-written responses) that serves
//! generated playlists and segments cut from the h264+aac fixture.

#![allow(
    clippy::unwrap_used,
    clippy::needless_pass_by_value,
    clippy::too_many_lines
)]

mod common;

use std::collections::HashMap;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use common::{collect, fixture, registry, subscribe};
use gammity_config::Secret;
use gammity_config::model::HlsInput;
use gammity_core::{RecvError, SourceStatus, SourceSubscription};
use gammity_input::{HlsFactory, HlsStats};
use gammity_ts::packet::{TS_PACKET_SIZE, TsPacket};
use gammity_ts::pcr::PCR_HZ;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};

// ------------------------------------------------------------------ test server

struct Request {
    path: String,
    head: String,
}

struct Response {
    status: u16,
    headers: Vec<(String, String)>,
    body: Vec<u8>,
    /// Wait this long before answering (a slow link).
    delay: Duration,
}

impl Response {
    fn ok(body: impl Into<Vec<u8>>) -> Self {
        Self {
            status: 200,
            headers: Vec::new(),
            body: body.into(),
            delay: Duration::ZERO,
        }
    }

    fn status(status: u16) -> Self {
        Self {
            status,
            headers: Vec::new(),
            body: Vec::new(),
            delay: Duration::ZERO,
        }
    }

    fn redirect(to: &str) -> Self {
        Self {
            status: 302,
            headers: vec![("Location".into(), to.into())],
            body: Vec::new(),
            delay: Duration::ZERO,
        }
    }
}

struct TestServer {
    port: u16,
    log: Arc<Mutex<Vec<Request>>>,
}

impl TestServer {
    fn url(&self, path: &str) -> String {
        format!("http://127.0.0.1:{}{path}", self.port)
    }

    fn paths(&self) -> Vec<String> {
        self.log
            .lock()
            .unwrap()
            .iter()
            .map(|r| r.path.clone())
            .collect()
    }

    fn count(&self, prefix: &str) -> usize {
        self.paths()
            .iter()
            .filter(|p| p.starts_with(prefix))
            .count()
    }
}

async fn read_head(stream: &mut TcpStream) -> String {
    let mut head = Vec::new();
    let mut byte = [0u8; 1];
    while !head.ends_with(b"\r\n\r\n") {
        if stream.read(&mut byte).await.unwrap_or(0) == 0 {
            break;
        }
        head.push(byte[0]);
    }
    String::from_utf8_lossy(&head).into_owned()
}

async fn start_server(
    handler: impl Fn(&Request) -> Response + Send + Sync + 'static,
) -> TestServer {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let log = Arc::new(Mutex::new(Vec::new()));
    let handler = Arc::new(handler);
    let shared = Arc::clone(&log);
    tokio::spawn(async move {
        loop {
            let Ok((mut stream, _)) = listener.accept().await else {
                return;
            };
            let (log, handler) = (Arc::clone(&shared), Arc::clone(&handler));
            tokio::spawn(async move {
                let head = read_head(&mut stream).await;
                let path = head
                    .split_whitespace()
                    .nth(1)
                    .unwrap_or_default()
                    .to_owned();
                let request = Request { path, head };
                let response = handler(&request);
                log.lock().unwrap().push(request);
                tokio::time::sleep(response.delay).await;
                let mut out = format!(
                    "HTTP/1.1 {} X\r\nContent-Length: {}\r\nConnection: close\r\n",
                    response.status,
                    response.body.len()
                );
                for (k, v) in &response.headers {
                    out.push_str(&format!("{k}: {v}\r\n"));
                }
                out.push_str("\r\n");
                let _ = stream.write_all(out.as_bytes()).await;
                let _ = stream.write_all(&response.body).await;
                let _ = stream.shutdown().await;
            });
        }
    });
    TestServer { port, log }
}

// ------------------------------------------------------------------ media helpers

/// The fixture cut into pieces that each start with a PCR packet of the PCR PID.
fn pieces() -> Vec<Vec<u8>> {
    let data = fixture();
    let packets = data.as_chunks::<TS_PACKET_SIZE>().0;
    let mut pid = None;
    let mut cuts = Vec::new();
    let mut n = 0;
    for (i, raw) in packets.iter().enumerate() {
        let p = TsPacket::new(raw);
        if p.pcr().is_some() && pid.is_none_or(|x| x == p.pid()) {
            pid = Some(p.pid());
            if n % 3 == 0 {
                cuts.push(i);
            }
            n += 1;
        }
    }
    cuts.push(packets.len());
    let out: Vec<Vec<u8>> = cuts
        .windows(2)
        .map(|w| packets[w[0]..w[1]].concat())
        .collect();
    assert!(
        out.len() >= 6,
        "fixture must give at least 6 pieces, got {}",
        out.len()
    );
    out
}

fn playlist(target: u64, sequence: u64, entries: &[&str], end: bool) -> String {
    let mut text = format!(
        "#EXTM3U\n#EXT-X-VERSION:3\n#EXT-X-TARGETDURATION:{target}\n#EXT-X-MEDIA-SEQUENCE:{sequence}\n"
    );
    for e in entries {
        text.push_str(e);
        text.push('\n');
    }
    if end {
        text.push_str("#EXT-X-ENDLIST\n");
    }
    text
}

fn extinf(secs: f64, uri: &str) -> String {
    format!("#EXTINF:{secs:.3},\n{uri}")
}

fn hls_input(url: String, extra: serde_json::Value) -> HlsInput {
    let mut v = serde_json::json!({ "id": "h", "url": url });
    for (k, val) in extra.as_object().into_iter().flatten() {
        v[k] = val.clone();
    }
    serde_json::from_value(v).unwrap()
}

/// Chunks with their arrival times until `want` bytes arrived or `timeout` passed.
async fn collect_timed(
    sub: &mut SourceSubscription,
    want: usize,
    timeout: Duration,
) -> Vec<(Instant, Vec<u8>)> {
    let deadline = tokio::time::Instant::now() + timeout;
    let mut out = Vec::new();
    let mut have = 0;
    while have < want {
        match tokio::time::timeout_at(deadline, sub.rx().recv()).await {
            Ok(Ok(chunk)) => {
                have += chunk.data().len();
                out.push((Instant::now(), chunk.data().to_vec()));
            }
            Ok(Err(RecvError::Lagged(n))) => panic!("test receiver lagged by {n}"),
            Ok(Err(RecvError::Closed)) => panic!("source bus closed"),
            Err(_) => break,
        }
    }
    out
}

async fn wait_status(
    sub: &SourceSubscription,
    ok: impl Fn(&SourceStatus) -> bool,
    secs: u64,
) -> SourceStatus {
    let mut status = sub.status();
    tokio::time::timeout(Duration::from_secs(secs), async {
        loop {
            let current = status.borrow_and_update().clone();
            if ok(&current) {
                return current;
            }
            status.changed().await.unwrap();
        }
    })
    .await
    .expect("status was not reached")
}

/// Continuity counter errors of a TS (a jump is an error; a repeated counter is not).
fn cc_errors(data: &[u8]) -> usize {
    let mut last: HashMap<u16, u8> = HashMap::new();
    let mut errors = 0;
    for raw in data.as_chunks::<TS_PACKET_SIZE>().0 {
        let p = TsPacket::new(raw);
        if p.pid() == 0x1FFF || !p.has_payload() {
            continue;
        }
        if let Some(prev) = last.insert(p.pid(), p.cc())
            && p.cc() != (prev + 1) & 0x0F
            && p.cc() != prev
        {
            errors += 1;
        }
    }
    errors
}

/// Duration of a piece from its PCRs, at least a little (for `EXTINF`).
fn span(piece: &[u8]) -> f64 {
    let mut first = None;
    let mut last = None;
    for raw in piece.as_chunks::<TS_PACKET_SIZE>().0 {
        if let Some(pcr) = TsPacket::new(raw).pcr() {
            first.get_or_insert(pcr);
            last = Some(pcr);
        }
    }
    match (first, last) {
        (Some(f), Some(l)) => (l.ticks_since(f) as f64 / PCR_HZ as f64).max(0.05),
        _ => 0.2,
    }
}

fn concat(parts: &[&Vec<u8>]) -> Vec<u8> {
    parts.iter().flat_map(|p| p.iter().copied()).collect()
}

fn stats_of(factory: &HlsFactory) -> Arc<HlsStats> {
    factory.stats()
}

// ------------------------------------------------------------------ tests

#[tokio::test(flavor = "multi_thread")]
async fn plays_a_vod_playlist_paced_and_stops_with_a_status() {
    let pieces = Arc::new(pieces());
    let durations: Vec<f64> = pieces.iter().map(|p| span(p)).collect();
    let n = 3;
    let total: f64 = durations[..n].iter().sum();
    let server = {
        let (pieces, durations) = (Arc::clone(&pieces), durations.clone());
        start_server(move |r| {
            if r.path == "/vod.m3u8" {
                let entries: Vec<String> = (0..n)
                    .map(|i| extinf(durations[i], &format!("s{i}.ts")))
                    .collect();
                let entries: Vec<&str> = entries.iter().map(String::as_str).collect();
                Response::ok(playlist(1, 0, &entries, true))
            } else if let Some(i) = r
                .path
                .strip_prefix("/s")
                .and_then(|s| s.strip_suffix(".ts"))
            {
                Response::ok(pieces[i.parse::<usize>().unwrap()].clone())
            } else {
                Response::status(404)
            }
        })
        .await
    };
    let factory =
        HlsFactory::new(&hls_input(server.url("/vod.m3u8"), serde_json::json!({}))).unwrap();
    let stats = stats_of(&factory);
    let reg = registry();
    let mut sub = subscribe(&reg, factory);

    let expected = concat(&pieces[..n].iter().collect::<Vec<_>>());
    let chunks = collect_timed(&mut sub, expected.len(), Duration::from_secs(15)).await;
    let got: Vec<u8> = chunks.iter().flat_map(|(_, c)| c.iter().copied()).collect();
    assert_eq!(got, expected, "VOD segments in order, byte for byte");

    // Paced over the segment durations, not in bursts.
    let elapsed = chunks
        .last()
        .unwrap()
        .0
        .duration_since(chunks[0].0)
        .as_secs_f64();
    assert!(
        elapsed >= total * 0.7,
        "delivered in {elapsed:.2}s, playlist says {total:.2}s"
    );
    let max_gap = chunks
        .windows(2)
        .map(|w| w[1].0.duration_since(w[0].0))
        .max()
        .unwrap();
    assert!(
        max_gap < Duration::from_millis(300),
        "largest gap {max_gap:?}"
    );

    wait_status(&sub, |s| *s == SourceStatus::Stopped, 5).await;
    assert_eq!(stats.segments_fetched.get(), n as u64);
    assert_eq!(stats.segments_failed.get(), 0);
    assert_eq!(stats.segments_missed.get(), 0);
    assert_eq!(stats.discontinuities.get(), 0);
    assert_eq!(
        stats.playlist_reloads.get(),
        1,
        "an ENDLIST playlist is not reloaded"
    );
    assert_eq!(server.count("/vod.m3u8"), 1);
    assert!(stats.bytes.get() >= expected.len() as u64);
    assert!(stats.download_bps.get() > 0);
}

#[tokio::test(flavor = "multi_thread")]
async fn master_playlist_variant_selection() {
    let pieces = Arc::new(pieces());
    let server = {
        let pieces = Arc::clone(&pieces);
        start_server(move |r| match r.path.as_str() {
            "/master.m3u8" => Response::ok(
                "#EXTM3U\n\
#EXT-X-STREAM-INF:BANDWIDTH=500000,RESOLUTION=320x180\nv_low/index.m3u8\n\
#EXT-X-STREAM-INF:BANDWIDTH=1500000,RESOLUTION=1280x720,CODECS=\"avc1.4d401f,mp4a.40.2\"\nv_mid/index.m3u8\n\
#EXT-X-STREAM-INF:BANDWIDTH=4000000,RESOLUTION=1920x1080\nv_high/index.m3u8\n",
            ),
            p if p.ends_with("/index.m3u8") => Response::ok(playlist(
                1,
                0,
                &[&extinf(0.2, "seg.ts")],
                true,
            )),
            "/v_low/seg.ts" => Response::ok(pieces[0].clone()),
            "/v_mid/seg.ts" => Response::ok(pieces[1].clone()),
            "/v_high/seg.ts" => Response::ok(pieces[2].clone()),
            _ => Response::status(404),
        })
        .await
    };
    let cases = [
        (serde_json::json!("highest"), 2, 4_000_000),
        (serde_json::json!("lowest"), 0, 500_000),
        (
            serde_json::json!({ "max_bandwidth": 2_000_000 }),
            1,
            1_500_000,
        ),
        (serde_json::json!({ "index": 1 }), 1, 1_500_000),
        (serde_json::json!({ "index": 0 }), 0, 500_000),
    ];
    for (variant, piece, bandwidth) in cases {
        let factory = HlsFactory::new(&hls_input(
            server.url("/master.m3u8"),
            serde_json::json!({ "variant": variant }),
        ))
        .unwrap();
        let stats = stats_of(&factory);
        let reg = registry();
        let mut sub = subscribe(&reg, factory);
        let (got, _, _) = collect(&mut sub, pieces[piece].len(), Duration::from_secs(10)).await;
        assert_eq!(got, pieces[piece], "variant {variant}");
        assert_eq!(
            stats.variant_bandwidth.get(),
            bandwidth,
            "variant {variant}"
        );
    }
    // Every case asked only for its own variant: 2 highest/lowest... 5 cases, 5 media playlists.
    assert_eq!(server.count("/master.m3u8"), 5);
    assert_eq!(server.count("/v_high/index.m3u8"), 1);
    assert_eq!(server.count("/v_low/index.m3u8"), 2);
    assert_eq!(server.count("/v_mid/index.m3u8"), 2);

    // An index past the end is a failure with a reason, not a panic.
    let factory = HlsFactory::new(&hls_input(
        server.url("/master.m3u8"),
        serde_json::json!({ "variant": { "index": 9 } }),
    ))
    .unwrap();
    let reg = registry();
    let sub = subscribe(&reg, factory);
    let status = wait_status(&sub, |s| matches!(s, SourceStatus::Failed { .. }), 5).await;
    let SourceStatus::Failed { reason } = status else {
        unreachable!()
    };
    assert!(reason.contains("does not exist"), "{reason}");
}

#[tokio::test(flavor = "multi_thread")]
async fn follows_the_live_edge_in_order() {
    let pieces = Arc::new(pieces());
    let k = pieces.len() as u64;
    // Sequence numbers start at a multiple of the number of pieces so the pieces played
    // are consecutive pieces of the fixture (the original counters stay continuous).
    let base = 100 * k;
    let reloads = Arc::new(AtomicUsize::new(0));
    let first_window = Arc::new(Mutex::new(None::<(u64, u64)>));
    let server = {
        let (pieces, reloads, first_window) = (
            Arc::clone(&pieces),
            Arc::clone(&reloads),
            Arc::clone(&first_window),
        );
        start_server(move |r| {
            if r.path == "/live.m3u8" {
                // Every reload brings one more segment.
                let n = reloads.fetch_add(1, Ordering::SeqCst) as u64;
                let latest = base + 2 + n;
                let first = latest - 3;
                first_window
                    .lock()
                    .unwrap()
                    .get_or_insert((first, latest + 1));
                let entries: Vec<String> = (first..=latest)
                    .map(|s| extinf(0.5, &format!("seg{s}.ts")))
                    .collect();
                let entries: Vec<&str> = entries.iter().map(String::as_str).collect();
                Response::ok(playlist(1, first, &entries, false))
            } else if let Some(s) = r
                .path
                .strip_prefix("/seg")
                .and_then(|s| s.strip_suffix(".ts"))
            {
                Response::ok(pieces[(s.parse::<u64>().unwrap() % k) as usize].clone())
            } else {
                Response::status(404)
            }
        })
        .await
    };
    let factory = HlsFactory::new(&hls_input(
        server.url("/live.m3u8"),
        serde_json::json!({ "live_edge_segments": 2 }),
    ))
    .unwrap();
    let stats = stats_of(&factory);
    let reg = registry();
    let mut sub = subscribe(&reg, factory);

    // Pieces base+1 .. base+4 (the live edge starts 2 from the end of 100k..100k+2).
    let wanted: Vec<u64> = (base + 1..=base + 4).collect();
    let expected = concat(
        &wanted
            .iter()
            .map(|s| &pieces[(s % k) as usize])
            .collect::<Vec<_>>(),
    );
    let (got, _, _) = collect(&mut sub, expected.len(), Duration::from_secs(20)).await;
    assert_eq!(got, expected);
    assert_eq!(cc_errors(&got), 0);

    let (first, end) = first_window.lock().unwrap().unwrap();
    assert_eq!((first, end), (base - 1, base + 3));
    let segs: Vec<u64> = server
        .paths()
        .iter()
        .filter_map(|p| p.strip_prefix("/seg")?.strip_suffix(".ts")?.parse().ok())
        .collect();
    assert_eq!(
        segs[0],
        base + 1,
        "starts 2 segments from the end: {segs:?}"
    );
    assert!(
        segs.windows(2).all(|w| w[1] == w[0] + 1),
        "segments are fetched in order, once each: {segs:?}"
    );
    assert!(stats.playlist_reloads.get() >= 3);
    assert_eq!(stats.segments_missed.get(), 0);
    assert_eq!(stats.discontinuities.get(), 0);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_sequence_gap_is_counted_and_signalled() {
    let pieces = Arc::new(pieces());
    let k = pieces.len() as u64;
    let base = 10 * k;
    let reloads = Arc::new(AtomicUsize::new(0));
    let server = {
        let (pieces, reloads) = (Arc::clone(&pieces), Arc::clone(&reloads));
        start_server(move |r| {
            if r.path == "/gap.m3u8" {
                if reloads.fetch_add(1, Ordering::SeqCst) == 0 {
                    // base..base+3, live edge 2: plays base+2 and base+3.
                    let e: Vec<String> = (base..base + 4)
                        .map(|s| extinf(0.4, &format!("seg{s}.ts")))
                        .collect();
                    let e: Vec<&str> = e.iter().map(String::as_str).collect();
                    Response::ok(playlist(1, base, &e, false))
                } else {
                    // The window jumped 6 segments past what was fetched (base+4..base+9
                    // are gone); 4 new segments remain.
                    let first = base + 10;
                    let e: Vec<String> = (first..first + 4)
                        .map(|s| extinf(0.4, &format!("seg{s}.ts")))
                        .collect();
                    let e: Vec<&str> = e.iter().map(String::as_str).collect();
                    Response::ok(playlist(1, first, &e, true))
                }
            } else if let Some(s) = r
                .path
                .strip_prefix("/seg")
                .and_then(|s| s.strip_suffix(".ts"))
            {
                Response::ok(pieces[(s.parse::<u64>().unwrap() % k) as usize].clone())
            } else {
                Response::status(404)
            }
        })
        .await
    };
    let factory = HlsFactory::new(&hls_input(
        server.url("/gap.m3u8"),
        serde_json::json!({ "live_edge_segments": 2 }),
    ))
    .unwrap();
    let stats = stats_of(&factory);
    let reg = registry();
    let mut sub = subscribe(&reg, factory);

    let played: Vec<u64> = vec![
        base + 2,
        base + 3,
        base + 10,
        base + 11,
        base + 12,
        base + 13,
    ];
    let parts: Vec<&Vec<u8>> = played.iter().map(|s| &pieces[(s % k) as usize]).collect();
    let expected_len: usize = parts.iter().map(|p| p.len()).sum();
    let (got, _, _) = collect(&mut sub, expected_len, Duration::from_secs(20)).await;
    assert_eq!(got.len(), expected_len);

    // The first PCR packet after the gap carries the discontinuity indicator; before it
    // none does.
    let boundary = parts[0].len() + parts[1].len();
    let flagged = |range: std::ops::Range<usize>| {
        got[range]
            .as_chunks::<TS_PACKET_SIZE>()
            .0
            .iter()
            .filter(|raw| {
                let p = TsPacket::new(raw);
                p.pcr().is_some() && p.discontinuity()
            })
            .count()
    };
    assert_eq!(flagged(0..boundary), 0, "no discontinuity before the gap");
    assert!(flagged(boundary..got.len()) >= 1, "gap flagged on the PCR");
    assert!(
        TsPacket::new(got[boundary..boundary + TS_PACKET_SIZE].try_into().unwrap()).discontinuity()
    );
    // The counters continue over the gap.
    assert_eq!(cc_errors(&got), 0);

    assert_eq!(stats.segments_missed.get(), 6);
    assert_eq!(stats.discontinuities.get(), 1);
    assert_eq!(stats.segments_failed.get(), 0);
}

#[tokio::test(flavor = "multi_thread")]
async fn playlist_discontinuity_tag_is_passed_on() {
    let pieces = Arc::new(pieces());
    let server = {
        let pieces = Arc::clone(&pieces);
        start_server(move |r| match r.path.as_str() {
            "/d.m3u8" => Response::ok(playlist(
                1,
                0,
                &[
                    &extinf(0.2, "s0.ts"),
                    &extinf(0.2, "s1.ts"),
                    "#EXT-X-DISCONTINUITY",
                    &extinf(0.2, "s3.ts"),
                ],
                true,
            )),
            p => match p.strip_prefix("/s").and_then(|s| s.strip_suffix(".ts")) {
                Some(i) => Response::ok(pieces[i.parse::<usize>().unwrap()].clone()),
                None => Response::status(404),
            },
        })
        .await
    };
    let factory =
        HlsFactory::new(&hls_input(server.url("/d.m3u8"), serde_json::json!({}))).unwrap();
    let stats = stats_of(&factory);
    let reg = registry();
    let mut sub = subscribe(&reg, factory);
    let parts = [&pieces[0], &pieces[1], &pieces[3]];
    let len: usize = parts.iter().map(|p| p.len()).sum();
    let (got, _, _) = collect(&mut sub, len, Duration::from_secs(10)).await;
    assert_eq!(got.len(), len);
    let boundary = parts[0].len() + parts[1].len();
    assert!(
        TsPacket::new(got[boundary..boundary + TS_PACKET_SIZE].try_into().unwrap()).discontinuity()
    );
    assert!(!TsPacket::new(got[..TS_PACKET_SIZE].try_into().unwrap()).discontinuity());
    assert_eq!(
        cc_errors(&got),
        0,
        "counters continue at the signalled discontinuity"
    );
    assert_eq!(stats.discontinuities.get(), 1);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_missing_segment_is_skipped_and_the_next_one_flagged() {
    let pieces = Arc::new(pieces());
    let server = {
        let pieces = Arc::clone(&pieces);
        start_server(move |r| match r.path.as_str() {
            "/m.m3u8" => Response::ok(playlist(
                1,
                0,
                &[
                    &extinf(0.2, "s0.ts"),
                    &extinf(0.2, "s1.ts"),
                    &extinf(0.2, "s2.ts"),
                    &extinf(0.2, "s3.ts"),
                ],
                true,
            )),
            "/s1.ts" => Response::status(404),
            p => match p.strip_prefix("/s").and_then(|s| s.strip_suffix(".ts")) {
                Some(i) => Response::ok(pieces[i.parse::<usize>().unwrap()].clone()),
                None => Response::status(404),
            },
        })
        .await
    };
    let factory =
        HlsFactory::new(&hls_input(server.url("/m.m3u8"), serde_json::json!({}))).unwrap();
    let stats = stats_of(&factory);
    let reg = registry();
    let mut sub = subscribe(&reg, factory);
    let parts = [&pieces[0], &pieces[2], &pieces[3]];
    let len: usize = parts.iter().map(|p| p.len()).sum();
    let (got, _, _) = collect(&mut sub, len, Duration::from_secs(10)).await;
    assert_eq!(got.len(), len);
    let boundary = parts[0].len();
    assert!(
        TsPacket::new(got[boundary..boundary + TS_PACKET_SIZE].try_into().unwrap()).discontinuity()
    );
    assert_eq!(cc_errors(&got), 0);
    assert_eq!(stats.segments_failed.get(), 1);
    assert_eq!(stats.segments_fetched.get(), 3);
    assert_eq!(stats.discontinuities.get(), 1);
}

#[tokio::test(flavor = "multi_thread")]
async fn encrypted_and_fmp4_playlists_are_unsupported() {
    for (tag, what) in [
        ("#EXT-X-KEY:METHOD=AES-128,URI=\"key.bin\"", "AES-128"),
        ("#EXT-X-MAP:URI=\"init.mp4\"", "fMP4"),
    ] {
        let server = start_server(move |r| match r.path.as_str() {
            "/e.m3u8" => Response::ok(playlist(
                4,
                0,
                &[tag, &extinf(4.0, "s0.ts"), &extinf(4.0, "s1.ts")],
                false,
            )),
            _ => Response::ok(vec![0u8; 100]),
        })
        .await;
        let factory =
            HlsFactory::new(&hls_input(server.url("/e.m3u8"), serde_json::json!({}))).unwrap();
        let reg = registry();
        let sub = subscribe(&reg, factory);
        let status = wait_status(&sub, |s| matches!(s, SourceStatus::Failed { .. }), 5).await;
        let SourceStatus::Failed { reason } = status else {
            unreachable!()
        };
        assert!(reason.starts_with("unsupported:"), "{reason}");
        assert!(reason.contains(what), "{reason}");
        assert_eq!(server.count("/s"), 0, "no segment is requested ({what})");
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn redirects_headers_and_relative_uris() {
    let pieces = Arc::new(pieces());
    let server = {
        let pieces = Arc::clone(&pieces);
        start_server(move |r| match r.path.as_str() {
            "/start" => Response::redirect("/live/index.m3u8"),
            "/live/index.m3u8" => Response::ok(playlist(
                1,
                0,
                &[&extinf(0.2, "seg0.ts"), &extinf(0.2, "../shared/seg1.ts")],
                true,
            )),
            "/live/seg0.ts" => Response::ok(pieces[0].clone()),
            "/shared/seg1.ts" => Response::ok(pieces[1].clone()),
            _ => Response::status(404),
        })
        .await
    };
    let mut input = hls_input(
        server.url("/start"),
        serde_json::json!({ "user_agent": "hls-test/3" }),
    );
    input
        .headers
        .insert("X-Test".into(), Secret::new("secret-value"));
    let factory = HlsFactory::new(&input).unwrap();
    let reg = registry();
    let mut sub = subscribe(&reg, factory);
    let len = pieces[0].len() + pieces[1].len();
    let (got, _, _) = collect(&mut sub, len, Duration::from_secs(10)).await;
    assert_eq!(got, concat(&[&pieces[0], &pieces[1]]));
    let log = server.log.lock().unwrap();
    assert!(log.len() >= 4, "start, playlist and two segments");
    for r in log.iter() {
        let lower = r.head.to_ascii_lowercase();
        assert!(lower.contains("user-agent: hls-test/3"), "{}", r.head);
        assert!(lower.contains("x-test: secret-value"), "{}", r.head);
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_redirect_loop_and_an_oversized_playlist_fail_cleanly() {
    let server = start_server(|r| match r.path.as_str() {
        "/loop" => Response::redirect("/loop"),
        "/big.m3u8" => {
            let mut text = String::from("#EXTM3U\n#EXT-X-TARGETDURATION:1\n");
            while text.len() < 2 * 1024 * 1024 {
                text.push_str("#EXTINF:1.0,\nsegment-with-a-long-enough-name.ts\n");
            }
            Response::ok(text)
        }
        _ => Response::status(404),
    })
    .await;
    for path in ["/loop", "/big.m3u8", "/missing.m3u8"] {
        let factory = HlsFactory::new(&hls_input(server.url(path), serde_json::json!({}))).unwrap();
        let stats = stats_of(&factory);
        let reg = registry();
        let sub = subscribe(&reg, factory);
        wait_status(&sub, |s| matches!(s, SourceStatus::Failed { .. }), 10).await;
        assert!(stats.playlist_errors.get() >= 1, "{path}");
        assert_eq!(stats.segments_fetched.get(), 0, "{path}");
    }
    assert!(
        server.count("/loop") <= 8,
        "redirects are limited: {}",
        server.count("/loop")
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn reconnects_with_backoff_after_playlist_failures() {
    let pieces = Arc::new(pieces());
    let calls = Arc::new(AtomicUsize::new(0));
    let server = {
        let (pieces, calls) = (Arc::clone(&pieces), Arc::clone(&calls));
        start_server(move |r| match r.path.as_str() {
            "/p.m3u8" => {
                if calls.fetch_add(1, Ordering::SeqCst) < 2 {
                    Response::status(500)
                } else {
                    Response::ok(playlist(1, 0, &[&extinf(0.2, "s0.ts")], true))
                }
            }
            "/s0.ts" => Response::ok(pieces[0].clone()),
            _ => Response::status(404),
        })
        .await
    };
    let factory =
        HlsFactory::new(&hls_input(server.url("/p.m3u8"), serde_json::json!({}))).unwrap();
    let stats = stats_of(&factory);
    let reg = registry();
    let mut sub = subscribe(&reg, factory);
    let (got, _, _) = collect(&mut sub, pieces[0].len(), Duration::from_secs(15)).await;
    assert_eq!(got, pieces[0]);
    assert_eq!(stats.playlist_errors.get(), 2);
    assert_eq!(stats.reconnects.get(), 2);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_hung_segment_times_out_and_is_skipped() {
    let pieces = Arc::new(pieces());
    // A segment that never answers: the server accepts and stays silent.
    let silent = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let silent_port = silent.local_addr().unwrap().port();
    tokio::spawn(async move {
        let mut held = Vec::new();
        while let Ok((s, _)) = silent.accept().await {
            held.push(s);
        }
    });
    let server = {
        let pieces = Arc::clone(&pieces);
        start_server(move |r| match r.path.as_str() {
            "/t.m3u8" => Response::ok(playlist(
                1,
                0,
                &[
                    &extinf(0.2, "s0.ts"),
                    &extinf(0.2, &format!("http://127.0.0.1:{silent_port}/hang.ts")),
                    &extinf(0.2, "s2.ts"),
                ],
                true,
            )),
            p => match p.strip_prefix("/s").and_then(|s| s.strip_suffix(".ts")) {
                Some(i) => Response::ok(pieces[i.parse::<usize>().unwrap()].clone()),
                None => Response::status(404),
            },
        })
        .await
    };
    let factory = HlsFactory::new(&hls_input(
        server.url("/t.m3u8"),
        serde_json::json!({ "segment_timeout_s": 1 }),
    ))
    .unwrap();
    let stats = stats_of(&factory);
    let reg = registry();
    let mut sub = subscribe(&reg, factory);
    let len = pieces[0].len() + pieces[2].len();
    let (got, _, _) = collect(&mut sub, len, Duration::from_secs(15)).await;
    assert_eq!(got.len(), len);
    assert_eq!(stats.segments_failed.get(), 1);
    assert_eq!(stats.segments_fetched.get(), 2);
}

#[tokio::test(flavor = "multi_thread")]
async fn an_expired_token_reloads_the_master_playlist_and_continues() {
    use gammity_core::SourceFactory;
    let pieces = Arc::new(pieces());
    let masters = Arc::new(AtomicUsize::new(0));
    let server = {
        let (pieces, masters) = (Arc::clone(&pieces), Arc::clone(&masters));
        start_server(move |r| {
            let path = r.path.split('?').next().unwrap_or_default();
            // Every master load hands out a new token; only the newest one is valid.
            let token = masters.load(Ordering::SeqCst);
            let valid = r.path.ends_with(&format!("tok={token}"));
            match path {
                "/master.m3u8" => {
                    let next = masters.fetch_add(1, Ordering::SeqCst) + 1;
                    Response::ok(format!(
                        "#EXTM3U\n#EXT-X-STREAM-INF:BANDWIDTH=100000\nmedia.m3u8?tok={next}\n"
                    ))
                }
                "/media.m3u8" if valid => Response::ok(playlist(
                    1,
                    0,
                    &[
                        &extinf(0.2, &format!("s0.ts?tok={token}")),
                        &extinf(0.2, &format!("s1.ts?tok={token}")),
                        &extinf(0.2, &format!("s2.ts?tok={token}")),
                    ],
                    true,
                )),
                // The token of the first master load expires right after s0.
                "/s1.ts" if token == 1 => Response::status(403),
                p if valid => match p.strip_prefix("/s").and_then(|s| s.strip_suffix(".ts")) {
                    Some(i) => Response::ok(pieces[i.parse::<usize>().unwrap()].clone()),
                    None => Response::status(404),
                },
                _ => Response::status(403),
            }
        })
        .await
    };
    let factory = HlsFactory::new(&hls_input(
        server.url("/master.m3u8"),
        serde_json::json!({}),
    ))
    .unwrap();
    let stats = stats_of(&factory);
    let report = factory.fetch_report().unwrap();
    let reg = registry();
    let mut sub = subscribe(&reg, factory);
    let parts = [&pieces[0], &pieces[1], &pieces[2]];
    let len: usize = parts.iter().map(|p| p.len()).sum();
    let (got, _, _) = collect(&mut sub, len, Duration::from_secs(10)).await;
    assert_eq!(got.len(), len);
    assert_eq!(got, concat(&parts));
    assert_eq!(stats.segments_failed.get(), 0);
    assert!(masters.load(Ordering::SeqCst) >= 2);
    assert!(report.refetches.get() >= 1);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_slow_but_working_link_plays_every_segment() {
    // A 6 s segment that takes 5 s to arrive: slow, but in time. Every attempt may take the
    // whole segment_timeout_s (10 s); the retry budget does not cut it short.
    let pieces = Arc::new(pieces());
    let server = {
        let pieces = Arc::clone(&pieces);
        start_server(move |r| match r.path.as_str() {
            "/slow.m3u8" => Response::ok(playlist(
                6,
                0,
                &[&extinf(6.0, "s0.ts"), &extinf(6.0, "s1.ts")],
                true,
            )),
            p => match p.strip_prefix("/s").and_then(|s| s.strip_suffix(".ts")) {
                Some(i) => {
                    let mut r = Response::ok(pieces[i.parse::<usize>().unwrap()].clone());
                    r.delay = Duration::from_secs(5);
                    r
                }
                None => Response::status(404),
            },
        })
        .await
    };
    let factory =
        HlsFactory::new(&hls_input(server.url("/slow.m3u8"), serde_json::json!({}))).unwrap();
    let stats = stats_of(&factory);
    let reg = registry();
    let mut sub = subscribe(&reg, factory);
    let len = pieces[0].len();
    // Five seconds to arrive, then paced over its six.
    let (got, _, _) = collect(&mut sub, len, Duration::from_secs(14)).await;
    assert_eq!(got.len(), len);
    assert_eq!(stats.segments_failed.get(), 0);
    assert_eq!(
        server.count("/s0.ts"),
        1,
        "no retry of a download in progress"
    );
}

/// A bound HLS input (`resolve`) sending what the hook answered.
fn bound_hls(
    answer_url: String,
    mirrors: Vec<String>,
    configured: String,
) -> Arc<dyn gammity_core::SourceFactory> {
    let resolver = common::Scripted::new(move |_| {
        gammity_core::ResolveOutcome::Resolved(Arc::new(gammity_core::ResolvedTarget {
            url: answer_url.clone(),
            mirrors: mirrors.clone(),
            headers: vec![("X-Answer".into(), "answer-value".into())],
            credentials: gammity_core::ResolvedCredentials::default(),
            valid_until: None,
            origin: gammity_core::TargetOrigin::Fresh,
            use_configured_credentials: true,
            credential_hosts: vec!["127.0.0.1".into()],
            guard: gammity_core::AddressGuard::any(),
        }))
    });
    let input: gammity_config::model::Input = serde_json::from_value(serde_json::json!({
        "type": "hls", "id": "h", "url": configured,
        "headers": { "X-Test": "secret-value" },
        "resolve": { "hook": "provider" }
    }))
    .unwrap();
    common::bound(&input, resolver)
}

/// The headers of a bound input: a playlist fetched with credentials passes them on to the
/// hosts it refers to (segments on a CDN host), like an input without `resolve` does; a
/// mirror on another host that the hook named itself never gets the configured headers.
#[tokio::test(flavor = "multi_thread")]
async fn playlist_hosts_inherit_the_headers_but_a_foreign_hook_mirror_does_not() {
    let pieces = Arc::new(pieces());
    let segments = {
        let pieces = Arc::clone(&pieces);
        start_server(move |r| match r.path.as_str() {
            "/seg0.ts" => Response::ok(pieces[0].clone()),
            "/seg1.ts" => Response::ok(pieces[1].clone()),
            "/index.m3u8" => Response::ok(playlist(
                1,
                0,
                &[&extinf(0.2, "seg0.ts"), &extinf(0.2, "seg1.ts")],
                true,
            )),
            _ => Response::status(404),
        })
        .await
    };
    // Host B (`localhost`) holds the segments the playlist on host A (`127.0.0.1`) names.
    let b = |path: &str| format!("http://localhost:{}{path}", segments.port);
    let origin = {
        let entries = [extinf(0.2, &b("/seg0.ts")), extinf(0.2, &b("/seg1.ts"))];
        start_server(move |r| match r.path.as_str() {
            "/index.m3u8" => Response::ok(playlist(
                1,
                0,
                &[entries[0].as_str(), entries[1].as_str()],
                true,
            )),
            _ => Response::status(404),
        })
        .await
    };
    let len = pieces[0].len() + pieces[1].len();
    let heads = |server: &TestServer| -> Vec<String> {
        server
            .log
            .lock()
            .unwrap()
            .iter()
            .map(|r| r.head.to_ascii_lowercase())
            .collect()
    };

    // Without `resolve`: the configured headers go everywhere (unchanged).
    let mut input = hls_input(origin.url("/index.m3u8"), serde_json::json!({}));
    input
        .headers
        .insert("X-Test".into(), Secret::new("secret-value"));
    let reg = registry();
    let mut sub = subscribe(&reg, HlsFactory::new(&input).unwrap());
    let (got, _, _) = collect(&mut sub, len, Duration::from_secs(10)).await;
    assert_eq!(got.len(), len);
    drop(sub);
    let seen = heads(&segments);
    assert!(!seen.is_empty());
    assert!(
        seen.iter().all(|h| h.contains("x-test: secret-value")),
        "{seen:?}"
    );
    segments.log.lock().unwrap().clear();
    origin.log.lock().unwrap().clear();

    // Bound: the hook names host A; its playlist sends the input to host B, which inherits
    // the configured and the answer's headers.
    let factory = bound_hls(
        origin.url("/index.m3u8"),
        Vec::new(),
        origin.url("/configured.m3u8"),
    );
    let reg = registry();
    let mut sub = common::subscribe_arc(&reg, &factory);
    let (got, _, _) = collect(&mut sub, len, Duration::from_secs(10)).await;
    assert_eq!(got.len(), len);
    drop(sub);
    for (what, seen) in [("A", heads(&origin)), ("B", heads(&segments))] {
        assert!(!seen.is_empty(), "{what} was not asked");
        for h in &seen {
            assert!(h.contains("x-test: secret-value"), "{what}: {h}");
            assert!(h.contains("x-answer: answer-value"), "{what}: {h}");
        }
    }
    segments.log.lock().unwrap().clear();
    origin.log.lock().unwrap().clear();

    // Bound: the hook names host A (refusing) and a mirror on host C (`localhost`): C and
    // the segments its playlist names get the answer's headers, never the configured ones.
    let factory = bound_hls(
        origin.url("/missing.m3u8"),
        vec![b("/index.m3u8")],
        origin.url("/configured.m3u8"),
    );
    let reg = registry();
    let mut sub = common::subscribe_arc(&reg, &factory);
    let (got, _, _) = collect(&mut sub, len, Duration::from_secs(10)).await;
    assert_eq!(got.len(), len);
    drop(sub);
    let seen = heads(&segments);
    assert!(seen.iter().any(|h| h.contains("/seg0.ts")), "{seen:?}");
    for h in &seen {
        assert!(
            !h.contains("x-test"),
            "configured header sent to a hook mirror: {h}"
        );
        assert!(h.contains("x-answer: answer-value"), "{h}");
    }
    assert!(
        heads(&origin)
            .iter()
            .all(|h| h.contains("x-test: secret-value")),
        "the configured host keeps its headers"
    );
}

/// A provisioned input (`guard`) whose playlist host is listed never fetches a segment at a
/// loopback address the playlist names, unless that address is listed too.
#[tokio::test(flavor = "multi_thread")]
async fn a_guarded_input_never_fetches_a_loopback_segment() {
    let pieces = Arc::new(pieces());
    let port = Arc::new(std::sync::atomic::AtomicU16::new(0));
    let server = {
        let (pieces, port) = (Arc::clone(&pieces), Arc::clone(&port));
        start_server(move |r| match r.path.as_str() {
            "/live.m3u8" => {
                let segment = format!("http://127.0.0.1:{}/seg.ts", port.load(Ordering::SeqCst));
                Response::ok(playlist(1, 0, &[&extinf(0.5, &segment)], true))
            }
            "/seg.ts" => Response::ok(pieces[0].clone()),
            _ => Response::status(404),
        })
        .await
    };
    port.store(server.port, Ordering::SeqCst);
    let url = format!("http://localhost:{}/live.m3u8", server.port);
    let guarded = |hosts: &[&str]| {
        HlsFactory::new(&hls_input(
            url.clone(),
            serde_json::json!({ "guard": { "allowed_hosts": hosts } }),
        ))
        .unwrap()
    };

    let reg = registry();
    let sub = subscribe(&reg, guarded(&["localhost"]));
    let deadline = Instant::now() + Duration::from_secs(10);
    while server.count("/live.m3u8") < 1 && Instant::now() < deadline {
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    // Time for the segment request that must not come.
    tokio::time::sleep(Duration::from_secs(1)).await;
    assert!(server.count("/live.m3u8") >= 1, "{:?}", server.paths());
    assert_eq!(server.count("/seg.ts"), 0, "{:?}", server.paths());
    drop(sub);

    // Listed, the same segment is fetched.
    let reg = registry();
    let mut sub = subscribe(&reg, guarded(&["localhost", "127.0.0.1"]));
    let (got, _, _) = collect(&mut sub, 188, Duration::from_secs(10)).await;
    assert!(!got.is_empty(), "no media from the listed segment host");
    assert!(server.count("/seg.ts") >= 1);
}
