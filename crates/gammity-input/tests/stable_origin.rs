//! Stable mode against a fault-injecting fake origin: a live HLS (and HTTP-TS) server with
//! one-second segments of a synthetic stream that answers 404 and 500, serves slow segments,
//! drops connections and freezes its playlist. The output of the stable source must stay
//! continuity-clean and gap-free.
//!
//! These tests run in real time (10 to 25 s each) and are in the slow set of nextest.

#![allow(
    clippy::unwrap_used,
    clippy::needless_pass_by_value,
    clippy::too_many_lines
)]

mod common;

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use common::{registry, subscribe};
use gammity_config::model::{HlsInput, HttpInput};
use gammity_core::stable::synth::{self, SynthTs};
use gammity_core::stable::{StableFactory, StableReport, StableSettings};
use gammity_core::{RecvError, SourceFactory, SourceSubscription};
use gammity_input::{HlsFactory, HttpFactory};
use gammity_ts::TsPacket;
use gammity_ts::packet::TS_PACKET_SIZE;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::time::Instant;

/// Frames per segment (one second at 25 fps; a keyframe at every segment start).
const FPS: u64 = 25;
/// Segments listed in a live playlist.
const WINDOW: u64 = 6;

/// What the origin does with one request.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Fault {
    Ok,
    Status(u16),
    /// Answer after this long.
    Slow(Duration),
    /// Send the headers and half the body, then close.
    Drop,
}

type FaultFn = dyn Fn(&str, u64, u32) -> Fault + Send + Sync;

/// A live HLS origin. Segment `n` is published `n + 1` seconds after the start.
struct Origin {
    port: u16,
    attempts: Arc<Mutex<std::collections::HashMap<String, u32>>>,
    /// Every request target (path and query), in order.
    targets: Arc<Mutex<Vec<String>>>,
}

/// How an origin is set up besides its faults.
#[derive(Debug, Clone, Default)]
struct Opts {
    /// Seconds (since the start) during which the playlist does not change.
    stuck: Option<(f64, f64)>,
    /// A path that answers with a redirect to the given target.
    redirect: Option<(String, String)>,
    /// Only paths under this prefix exist.
    prefix: Option<String>,
    /// Every request must carry `?tok=<token>` (else 403); playlists hand the query on to their
    /// segments.
    token: Option<String>,
}

impl Origin {
    fn url(&self, path: &str) -> String {
        format!("http://127.0.0.1:{}{path}", self.port)
    }
}

fn segments(count: u64) -> Arc<Vec<Vec<u8>>> {
    let mut ts = SynthTs::new(FPS, 6);
    Arc::new((0..count).map(|_| ts.frames(FPS)).collect())
}

/// `stuck`: seconds (since the start) during which the playlist does not change.
async fn start_origin(
    segs: Arc<Vec<Vec<u8>>>,
    stuck: Option<(f64, f64)>,
    fault: Arc<FaultFn>,
) -> Origin {
    start_origin_with(
        segs,
        Opts {
            stuck,
            ..Opts::default()
        },
        fault,
    )
    .await
}

async fn start_origin_with(segs: Arc<Vec<Vec<u8>>>, opts: Opts, fault: Arc<FaultFn>) -> Origin {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let start = Instant::now();
    let attempts = Arc::new(Mutex::new(std::collections::HashMap::new()));
    let targets = Arc::new(Mutex::new(Vec::new()));
    let shared = (Arc::clone(&attempts), Arc::clone(&targets));
    let opts = Arc::new(opts);
    tokio::spawn(async move {
        loop {
            let Ok((stream, _)) = listener.accept().await else {
                return;
            };
            let (segs, fault, opts) = (Arc::clone(&segs), Arc::clone(&fault), Arc::clone(&opts));
            let (attempts, targets) = (Arc::clone(&shared.0), Arc::clone(&shared.1));
            tokio::spawn(async move {
                serve(stream, start, segs, &opts, fault, attempts, targets).await;
            });
        }
    });
    Origin {
        port,
        attempts,
        targets,
    }
}

async fn reply(stream: &mut TcpStream, status: u16, extra: &str) {
    let head =
        format!("HTTP/1.1 {status} X\r\nContent-Length: 0\r\n{extra}Connection: close\r\n\r\n");
    let _ = stream.write_all(head.as_bytes()).await;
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

fn playlist(segs: usize, elapsed: f64, query: Option<&str>) -> String {
    let published = (elapsed.floor() as u64).min(segs as u64);
    let first = published.saturating_sub(WINDOW);
    let mut text = format!(
        "#EXTM3U\n#EXT-X-VERSION:3\n#EXT-X-TARGETDURATION:1\n#EXT-X-MEDIA-SEQUENCE:{first}\n"
    );
    for n in first..published {
        let q = query.map(|q| format!("?{q}")).unwrap_or_default();
        text.push_str(&format!("#EXTINF:1.000,\nseg-{n}.ts{q}\n"));
    }
    text
}

async fn serve(
    mut stream: TcpStream,
    start: Instant,
    segs: Arc<Vec<Vec<u8>>>,
    opts: &Opts,
    fault: Arc<FaultFn>,
    attempts: Arc<Mutex<std::collections::HashMap<String, u32>>>,
    targets: Arc<Mutex<Vec<String>>>,
) {
    let head = read_head(&mut stream).await;
    let target = head
        .split_whitespace()
        .nth(1)
        .unwrap_or_default()
        .to_owned();
    targets.lock().unwrap().push(target.clone());
    let (path, query) = match target.split_once('?') {
        Some((p, q)) => (p.to_owned(), Some(q.to_owned())),
        None => (target.clone(), None),
    };
    let stuck = opts.stuck;
    if let Some((from, to)) = &opts.redirect
        && *from == path
    {
        reply(&mut stream, 302, &format!("Location: {to}\r\n")).await;
        return;
    }
    if opts
        .prefix
        .as_ref()
        .is_some_and(|p| !path.starts_with(p.as_str()))
    {
        reply(&mut stream, 404, "").await;
        return;
    }
    if let Some(token) = &opts.token
        && query.as_deref() != Some(format!("tok={token}").as_str())
    {
        reply(&mut stream, 403, "").await;
        return;
    }
    let attempt = {
        let mut a = attempts.lock().unwrap();
        let n = a.entry(path.clone()).or_insert(0);
        *n += 1;
        *n
    };
    let mut elapsed = start.elapsed().as_secs_f64();
    let (body, index) = if path.ends_with(".m3u8") {
        if let Some((from, to)) = stuck
            && elapsed >= from
            && elapsed < to
        {
            elapsed = from;
        }
        (
            Some(playlist(segs.len(), elapsed, query.as_deref()).into_bytes()),
            u64::MAX,
        )
    } else if let Some(n) = path
        .rsplit('/')
        .next()
        .and_then(|f| f.strip_prefix("seg-"))
        .and_then(|f| f.strip_suffix(".ts"))
        .and_then(|n| n.parse::<u64>().ok())
    {
        (segs.get(n as usize).cloned(), n)
    } else {
        (None, u64::MAX)
    };
    let fault = if index == u64::MAX && !path.ends_with(".m3u8") {
        Fault::Status(404)
    } else {
        fault(&path, index, attempt)
    };
    let Some(body) = body else {
        let _ = stream
            .write_all(b"HTTP/1.1 404 X\r\nContent-Length: 0\r\nConnection: close\r\n\r\n")
            .await;
        return;
    };
    let (status, body) = match fault {
        Fault::Ok | Fault::Drop => (200, body),
        Fault::Slow(d) => {
            tokio::time::sleep(d).await;
            (200, body)
        }
        Fault::Status(s) => (s, Vec::new()),
    };
    let head = format!(
        "HTTP/1.1 {status} X\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
        body.len()
    );
    let _ = stream.write_all(head.as_bytes()).await;
    if fault == Fault::Drop {
        let _ = stream.write_all(&body[..body.len() / 2]).await;
        return;
    }
    let _ = stream.write_all(&body).await;
    let _ = stream.shutdown().await;
}

fn hls(url: String, extra: serde_json::Value) -> HlsInput {
    let mut v = serde_json::json!({
        "id": "h", "url": url, "live_edge_segments": 2, "segment_timeout_s": 2,
        // A short delay for the test (the config allows 10..60 s).
        "stable": { "delay_s": 4 }
    });
    for (k, val) in extra.as_object().into_iter().flatten() {
        v[k] = val.clone();
    }
    serde_json::from_value(v).unwrap()
}

fn settings(delay_s: u64) -> StableSettings {
    StableSettings::new(
        Duration::from_secs(delay_s),
        Duration::from_secs(delay_s * 3),
        Duration::from_secs(3),
        20_000_000,
    )
}

/// Collects the output for `dur`.
async fn collect_for(sub: &mut SourceSubscription, dur: Duration) -> Vec<u8> {
    let deadline = Instant::now() + dur;
    let mut out = Vec::new();
    loop {
        match tokio::time::timeout_at(deadline, sub.rx().recv()).await {
            Ok(Ok(chunk)) => out.extend_from_slice(chunk.data()),
            Ok(Err(RecvError::Lagged(n))) => panic!("test receiver lagged by {n}"),
            Ok(Err(RecvError::Closed)) => panic!("source bus closed"),
            Err(_) => return out,
        }
    }
}

/// The frame numbers (mod 200) of the video PES starts, in output order.
fn frames(out: &[u8]) -> Vec<u8> {
    out.as_chunks::<TS_PACKET_SIZE>()
        .0
        .iter()
        .filter(|p| TsPacket::new(p).pusi())
        .filter_map(|p| synth::frame_tag(p))
        .collect()
}

fn assert_gap_free(out: &[u8]) {
    let f = frames(out);
    assert!(f.len() > 100, "only {} frames came out", f.len());
    for (i, w) in f.windows(2).enumerate() {
        assert_eq!(
            w[1],
            (w[0] + 1) % 200,
            "gap after frame {i}: {:?}",
            &f[i.saturating_sub(5)..(i + 5).min(f.len())]
        );
    }
    assert_eq!(synth::cc_errors(out), 0, "continuity errors in the output");
    let pcrs = synth::pcrs(out);
    assert!(pcrs.windows(2).all(|w| w[1] > w[0]), "PCR went backwards");
}

fn report_of(factory: &StableFactory) -> Arc<StableReport> {
    factory.report()
}

#[tokio::test(flavor = "multi_thread")]
async fn stable_hls_rides_through_errors_slow_segments_drops_and_a_stuck_playlist() {
    let segs = segments(60);
    let fault: Arc<FaultFn> = Arc::new(|path, n, attempt| {
        if path.ends_with(".m3u8") {
            return Fault::Ok;
        }
        match (n % 7, attempt) {
            (1, 1) => Fault::Status(404),
            (3, 1) => Fault::Status(500),
            (3, 2) => Fault::Status(503),
            (5, 1) => Fault::Drop,
            (6, 1) if n % 2 == 0 => Fault::Slow(Duration::from_millis(1500)),
            _ => Fault::Ok,
        }
    });
    let origin = start_origin(Arc::clone(&segs), Some((8.0, 11.5)), fault).await;
    let hls = HlsFactory::new(&hls(origin.url("/live/index.m3u8"), serde_json::json!({}))).unwrap();
    let fetch = hls.fetch_report().unwrap();
    let factory = StableFactory::new(Arc::new(hls), Vec::new(), settings(4));
    let report = report_of(&factory);
    let reg = registry();
    let mut sub = subscribe(&reg, factory);
    let out = collect_for(&mut sub, Duration::from_secs(22)).await;
    assert_gap_free(&out);
    assert!(fetch.retries.get() >= 4, "retries {}", fetch.retries.get());
    assert!(
        fetch.stuck_playlists.get() >= 1,
        "the stuck playlist was not noticed"
    );
    assert_eq!(fetch.segment_failures.get(), 0);
    assert_eq!(report.underruns.get(), 0, "the buffer ran dry");
    let attempts = origin.attempts.lock().unwrap().len();
    assert!(attempts > 10);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_mirror_takes_over_per_segment() {
    let segs = segments(40);
    // The main host fails every other segment for good; the mirror works.
    let bad: Arc<FaultFn> = Arc::new(|path, n, _| {
        if !path.ends_with(".m3u8") && n % 2 == 1 {
            Fault::Status(500)
        } else {
            Fault::Ok
        }
    });
    let main = start_origin(Arc::clone(&segs), None, bad).await;
    let mirror = start_origin(Arc::clone(&segs), None, Arc::new(|_, _, _| Fault::Ok)).await;
    let input = hls(
        main.url("/a/live/index.m3u8"),
        serde_json::json!({ "mirrors": [mirror.url("/b/live/index.m3u8")] }),
    );
    let hls = HlsFactory::new(&input).unwrap();
    let fetch = hls.fetch_report().unwrap();
    let factory = StableFactory::new(Arc::new(hls), Vec::new(), settings(4));
    let reg = registry();
    let mut sub = subscribe(&reg, factory);
    let out = collect_for(&mut sub, Duration::from_secs(14)).await;
    assert_gap_free(&out);
    let mirrors = fetch.mirrors();
    assert_eq!(mirrors.len(), 2);
    assert!(mirrors[0].failures > 0);
    assert!(mirrors[1].successes > 0, "{mirrors:?}");
    assert_eq!(fetch.segment_failures.get(), 0);
    // The mirror's paths were used (the directory of the mirror URL).
    assert!(
        mirror
            .attempts
            .lock()
            .unwrap()
            .keys()
            .any(|p| p.starts_with("/b/live/seg-"))
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn two_origins_with_complementary_losses_merge_into_a_clean_output() {
    let segs = segments(40);
    let a_fault: Arc<FaultFn> = Arc::new(|path, n, _| {
        if !path.ends_with(".m3u8") && n % 3 == 1 {
            Fault::Status(404)
        } else {
            Fault::Ok
        }
    });
    let b_fault: Arc<FaultFn> = Arc::new(|path, n, _| {
        if !path.ends_with(".m3u8") && n % 3 == 2 {
            Fault::Drop
        } else {
            Fault::Ok
        }
    });
    let a = start_origin(Arc::clone(&segs), None, a_fault).await;
    let b = start_origin(Arc::clone(&segs), None, b_fault).await;
    // Segments that fail for good: short retries, so the merge has to do the work.
    let extra = serde_json::json!({ "segment_timeout_s": 1, "stable": { "delay_s": 1 } });
    let fa = HlsFactory::new(&hls(a.url("/live.m3u8"), extra.clone())).unwrap();
    let fb = HlsFactory::new(&hls(b.url("/live.m3u8"), extra)).unwrap();
    let factory = StableFactory::new(Arc::new(fa), vec![Arc::new(fb)], settings(5));
    let report = report_of(&factory);
    let reg = registry();
    let mut sub = subscribe(&reg, factory);
    let out = collect_for(&mut sub, Duration::from_secs(20)).await;
    assert_gap_free(&out);
    assert_eq!(report.gaps.get(), 0);
    assert!(report.members[0].won.get() > 0);
    assert!(report.members[1].won.get() > 0);
}

/// A live HTTP-TS origin: streams the synthetic TS in real time and drops the connection
/// every `drop_every`.
async fn start_ts_origin(drop_every: Duration) -> (u16, Arc<AtomicU64>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let connections = Arc::new(AtomicU64::new(0));
    let count = Arc::clone(&connections);
    let ts = Arc::new(tokio::sync::Mutex::new(SynthTs::new(FPS, 6)));
    let start = Instant::now();
    tokio::spawn(async move {
        loop {
            let Ok((mut stream, _)) = listener.accept().await else {
                return;
            };
            count.fetch_add(1, Ordering::SeqCst);
            let ts = Arc::clone(&ts);
            tokio::spawn(async move {
                let _ = read_head(&mut stream).await;
                let _ = stream
                    .write_all(b"HTTP/1.1 200 OK\r\nContent-Type: video/mp2t\r\n\r\n")
                    .await;
                let connected = Instant::now();
                loop {
                    // Live: the frame of now (frames during a reconnect are lost).
                    let frame = {
                        let mut ts = ts.lock().await;
                        let due = (start.elapsed().as_millis() / 40) as u64;
                        if ts.next_frame() < due {
                            ts.seek(due);
                        }
                        ts.frames(1)
                    };
                    if stream.write_all(&frame).await.is_err() {
                        return;
                    }
                    if connected.elapsed() >= drop_every {
                        return;
                    }
                    tokio::time::sleep(Duration::from_millis(40)).await;
                }
            });
        }
    });
    (port, connections)
}

#[tokio::test(flavor = "multi_thread")]
async fn stable_http_ts_reconnects_fast_and_stays_continuous() {
    let (port, connections) = start_ts_origin(Duration::from_secs(3)).await;
    let input: HttpInput = serde_json::from_value(serde_json::json!({
        "id": "t", "url": format!("http://127.0.0.1:{port}/live.ts"),
        "stable": { "delay_s": 3 }
    }))
    .unwrap();
    let http = HttpFactory::new(&input).unwrap();
    let fetch = http.fetch_report().unwrap();
    let factory = StableFactory::new(Arc::new(http), Vec::new(), settings(3));
    let report = report_of(&factory);
    let reg = registry();
    let mut sub = subscribe(&reg, factory);
    let out = collect_for(&mut sub, Duration::from_secs(14)).await;
    assert!(connections.load(Ordering::SeqCst) >= 3);
    assert!(fetch.reconnects.get() >= 2);
    assert_eq!(
        synth::cc_errors(&out),
        0,
        "continuity errors across reconnects"
    );
    let pcrs = synth::pcrs(&out);
    assert!(pcrs.len() > 100);
    for w in pcrs.windows(2) {
        let step = w[1].wrapping_sub(w[0]);
        assert!(step > 0 && step < 27_000_000 / 2, "PCR step {step}");
    }
    assert_eq!(report.underruns.get(), 0);
}

/// HLS segments made by ffmpeg (H.264 with a keyframe per second, AAC), one second each; `None`
/// when ffmpeg (with libx264) is not available.
fn ffmpeg_segments(seconds: u32) -> Option<Arc<Vec<Vec<u8>>>> {
    let ffmpeg = gammity_input::find_ffmpeg(None)?;
    let dir = std::env::temp_dir().join(format!("gammity-stable-hls-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).ok()?;
    let status = std::process::Command::new(ffmpeg)
        .args(["-hide_banner", "-loglevel", "error", "-f", "lavfi", "-i"])
        .arg("testsrc=size=320x180:rate=25")
        .args(["-f", "lavfi", "-i", "sine=frequency=1000:sample_rate=48000"])
        .args(["-t", &seconds.to_string()])
        .args([
            "-c:v",
            "libx264",
            "-preset",
            "ultrafast",
            "-g",
            "25",
            "-keyint_min",
            "25",
        ])
        .args(["-sc_threshold", "0", "-c:a", "aac", "-b:a", "64k"])
        .args(["-f", "hls", "-hls_time", "1", "-hls_list_size", "0"])
        .arg("-hls_segment_filename")
        .arg(dir.join("seg-%d.ts"))
        .arg(dir.join("index.m3u8"))
        .status()
        .ok()?;
    if !status.success() {
        return None;
    }
    let mut segs = Vec::new();
    while let Ok(data) = std::fs::read(dir.join(format!("seg-{}.ts", segs.len()))) {
        segs.push(data);
    }
    let _ = std::fs::remove_dir_all(&dir);
    (segs.len() >= seconds as usize - 1).then(|| Arc::new(segs))
}

/// PTS of the video PES starts (PID 0x100, ffmpeg's first stream) in `data`.
fn video_pts(data: &[u8]) -> Vec<u64> {
    data.as_chunks::<TS_PACKET_SIZE>()
        .0
        .iter()
        .filter_map(|p| {
            let v = TsPacket::new(p);
            if v.pid() != 0x100 || !v.pusi() {
                return None;
            }
            gammity_ts::PesHeader::parse(v.payload()?).ok()?.pts
        })
        .collect()
}

#[tokio::test(flavor = "multi_thread")]
async fn ffmpeg_hls_from_two_lossy_origins_merges_into_a_clean_stream() {
    let Some(segs) = ffmpeg_segments(30) else {
        eprintln!("skipped: no ffmpeg with libx264");
        return;
    };
    let a = start_origin(
        Arc::clone(&segs),
        None,
        Arc::new(|path: &str, n, _| {
            if !path.ends_with(".m3u8") && n % 4 == 1 {
                Fault::Status(404)
            } else {
                Fault::Ok
            }
        }),
    )
    .await;
    let b = start_origin(
        Arc::clone(&segs),
        None,
        Arc::new(|path: &str, n, _| {
            if !path.ends_with(".m3u8") && n % 4 == 3 {
                Fault::Status(500)
            } else {
                Fault::Ok
            }
        }),
    )
    .await;
    let extra = serde_json::json!({ "segment_timeout_s": 1, "stable": { "delay_s": 1 } });
    let fa = HlsFactory::new(&hls(a.url("/live.m3u8"), extra.clone())).unwrap();
    let fb = HlsFactory::new(&hls(b.url("/live.m3u8"), extra)).unwrap();
    let factory = StableFactory::new(Arc::new(fa), vec![Arc::new(fb)], settings(5));
    let report = report_of(&factory);
    let reg = registry();
    let mut sub = subscribe(&reg, factory);
    let out = collect_for(&mut sub, Duration::from_secs(20)).await;
    assert_eq!(synth::cc_errors(&out), 0, "continuity errors in the output");
    let pts = video_pts(&out);
    assert!(pts.len() > 200, "only {} pictures came out", pts.len());
    // Decode order with B-frames is not monotonic in PTS; the spread of a window of pictures
    // is: no second of pictures may be missing.
    let mut sorted = pts;
    sorted.sort_unstable();
    for w in sorted.windows(2) {
        assert!(
            w[1] - w[0] <= 3600,
            "pictures missing: PTS {} -> {}",
            w[0],
            w[1]
        );
    }
    assert_eq!(report.gaps.get(), 0);
    assert!(report.members[0].won.get() > 0 && report.members[1].won.get() > 0);
}

#[tokio::test(flavor = "multi_thread")]
async fn mirrors_work_after_a_redirect_and_keep_their_own_tokens() {
    let segs = segments(40);
    // The main host redirects its playlist elsewhere and fails every other segment.
    let main = start_origin_with(
        Arc::clone(&segs),
        Opts {
            redirect: Some((
                "/a/live/index.m3u8".into(),
                "/moved/x/index.m3u8?tok=a".into(),
            )),
            ..Opts::default()
        },
        Arc::new(|path: &str, n, _| {
            if !path.ends_with(".m3u8") && n % 2 == 1 {
                Fault::Status(500)
            } else {
                Fault::Ok
            }
        }),
    )
    .await;
    // The mirror only knows its own paths and its own token.
    let mirror = start_origin_with(
        Arc::clone(&segs),
        Opts {
            prefix: Some("/b/".into()),
            token: Some("b".into()),
            ..Opts::default()
        },
        Arc::new(|_: &str, _, _| Fault::Ok),
    )
    .await;
    let input = hls(
        main.url("/a/live/index.m3u8?tok=a"),
        serde_json::json!({ "mirrors": [mirror.url("/b/live/index.m3u8?tok=b")] }),
    );
    let hls = HlsFactory::new(&input).unwrap();
    let fetch = hls.fetch_report().unwrap();
    let factory = StableFactory::new(Arc::new(hls), Vec::new(), settings(4));
    let reg = registry();
    let mut sub = subscribe(&reg, factory);
    let out = collect_for(&mut sub, Duration::from_secs(14)).await;
    assert_gap_free(&out);
    assert_eq!(fetch.segment_failures.get(), 0);
    let seen = mirror.targets.lock().unwrap().clone();
    assert!(
        seen.iter()
            .any(|t| t.starts_with("/b/live/seg-") && t.ends_with("?tok=b")),
        "{seen:?}"
    );
    assert!(
        !seen.iter().any(|t| t.contains("tok=a")),
        "a token of the main host reached the mirror"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn a_mirror_that_refuses_is_skipped_without_ending_the_session() {
    let segs = segments(40);
    let main = start_origin(
        Arc::clone(&segs),
        None,
        Arc::new(|path: &str, n, _| {
            if !path.ends_with(".m3u8") && n % 2 == 1 {
                Fault::Status(500)
            } else {
                Fault::Ok
            }
        }),
    )
    .await;
    // The first mirror refuses everything (a wrong token); the second works.
    let refusing = start_origin(
        Arc::clone(&segs),
        None,
        Arc::new(|_: &str, _, _| Fault::Status(403)),
    )
    .await;
    let good = start_origin(Arc::clone(&segs), None, Arc::new(|_: &str, _, _| Fault::Ok)).await;
    let input = hls(
        main.url("/live.m3u8"),
        serde_json::json!({ "mirrors": [refusing.url("/live.m3u8"), good.url("/live.m3u8")] }),
    );
    let hls = HlsFactory::new(&input).unwrap();
    let fetch = hls.fetch_report().unwrap();
    let factory = StableFactory::new(Arc::new(hls), Vec::new(), settings(4));
    let reg = registry();
    let mut sub = subscribe(&reg, factory);
    let out = collect_for(&mut sub, Duration::from_secs(14)).await;
    assert_gap_free(&out);
    assert_eq!(
        fetch.refetches.get(),
        0,
        "a refusal by a mirror reloaded the playlist"
    );
    assert_eq!(fetch.segment_failures.get(), 0);
    assert!(fetch.mirrors()[1].failures > 0);
    assert!(fetch.mirrors()[2].successes > 0);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_segment_lost_for_good_leaves_a_clean_single_source_output() {
    let segs = segments(40);
    let origin = start_origin(
        Arc::clone(&segs),
        None,
        Arc::new(|path: &str, n, _| {
            if !path.ends_with(".m3u8") && n == 6 {
                Fault::Status(404)
            } else {
                Fault::Ok
            }
        }),
    )
    .await;
    let hls = HlsFactory::new(&hls(origin.url("/live.m3u8"), serde_json::json!({}))).unwrap();
    let fetch = hls.fetch_report().unwrap();
    let factory = StableFactory::new(Arc::new(hls), Vec::new(), settings(4));
    let report = report_of(&factory);
    let reg = registry();
    let mut sub = subscribe(&reg, factory);
    let out = collect_for(&mut sub, Duration::from_secs(16)).await;
    assert_eq!(fetch.segment_failures.get(), 1);
    assert_eq!(
        synth::cc_errors(&out),
        0,
        "continuity errors around the lost segment"
    );
    let pcrs = synth::pcrs(&out);
    assert!(pcrs.len() > 100);
    for w in pcrs.windows(2) {
        let step = w[1].wrapping_sub(w[0]);
        assert!(step > 0 && step < 27_000_000 / 2, "PCR step {step}");
    }
    // Exactly one second of frames is missing, nothing else.
    let f = frames(&out);
    let skips = f.windows(2).filter(|w| w[1] != (w[0] + 1) % 200).count();
    assert_eq!(skips, 1, "{f:?}");
    assert_eq!(report.underruns.get(), 0);
}
