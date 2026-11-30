//! Low-latency HLS (AD-28) against the real binary: ffmpeg sends a live `testsrc` with a
//! 2 s GOP over UDP into an `hls` output with `segment_s: 4` and `part_ms: 500`. A small
//! client does what an LL-HLS player does for 60 s: a blocking playlist reload for the
//! hinted part (`_HLS_msn`/`_HLS_part`) and, next to it, the blocking request for the hinted
//! part itself. Every response must arrive before the server's block timeout, every
//! playlist must contain what was asked for, the parts must be contiguous over all
//! playlists, and every hinted part must arrive in full. The latency of the newest listed
//! part behind the wall clock (from `EXT-X-PROGRAM-DATE-TIME`) is measured and printed.
//! At the end ffmpeg plays the playlist as an ordinary (non-LL) client.

use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use gammity_e2e::hls::get;
use gammity_e2e::process::{ChildGuard, Gammity, TempDir, udp_port};
use gammity_e2e::require_tool;
use serde_json::json;

/// The block timeout of the server: three segment durations.
const BLOCK_TIMEOUT: Duration = Duration::from_secs(12);
/// How long the client plays.
const RUN: Duration = Duration::from_secs(60);

/// What the client takes from one low-latency playlist.
#[derive(Debug, Default)]
struct LlPlaylist {
    /// Parts as (sequence, index, duration), in playlist order.
    parts: Vec<(u64, u32, f64)>,
    /// Segments as (sequence, duration).
    segments: Vec<(u64, f64)>,
    /// The preload hint.
    hint: Option<(u64, u32)>,
    /// Program date-time of the first segment, in Unix milliseconds.
    first_pdt_ms: Option<f64>,
    /// `PART-HOLD-BACK` in seconds.
    hold_back: f64,
    media_sequence: u64,
}

fn part_name(uri: &str) -> Option<(u64, u32)> {
    let stem = uri.split('?').next()?.strip_suffix(".ts")?;
    let (s, p) = stem.split_once('.')?;
    Some((s.parse().ok()?, p.parse().ok()?))
}

fn attr<'a>(line: &'a str, name: &str) -> Option<&'a str> {
    let rest = line.split(&format!("{name}=")).nth(1)?;
    Some(match rest.strip_prefix('"') {
        Some(q) => q.split('"').next()?,
        None => rest.split(',').next()?,
    })
}

/// `2025-11-28T03:20:00.000Z` to Unix milliseconds.
fn parse_pdt(text: &str) -> Option<f64> {
    let (date, time) = text.trim_end_matches('Z').split_once('T')?;
    let mut d = date.split('-').map(|v| v.parse::<i64>());
    let (y, m, day) = (d.next()?.ok()?, d.next()?.ok()?, d.next()?.ok()?);
    let mut t = time.split(':');
    let (h, min, sec) = (
        t.next()?.parse::<f64>().ok()?,
        t.next()?.parse::<f64>().ok()?,
        t.next()?.parse::<f64>().ok()?,
    );
    // Days from the civil date (proleptic Gregorian), Howard Hinnant's algorithm.
    let y = if m <= 2 { y - 1 } else { y };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let mp = (m + 9) % 12;
    let doy = (153 * mp + 2) / 5 + day - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    let days = era * 146_097 + doe - 719_468;
    Some(((days as f64 * 86_400.0) + h * 3600.0 + min * 60.0 + sec) * 1000.0)
}

fn parse(text: &str) -> LlPlaylist {
    let mut p = LlPlaylist::default();
    let mut pending: Option<f64> = None;
    for line in text.lines() {
        if line.starts_with("#EXT-X-SERVER-CONTROL:") {
            p.hold_back = attr(line, "PART-HOLD-BACK").unwrap().parse().unwrap();
        } else if let Some(v) = line.strip_prefix("#EXT-X-MEDIA-SEQUENCE:") {
            p.media_sequence = v.parse().unwrap();
        } else if let Some(v) = line.strip_prefix("#EXT-X-PROGRAM-DATE-TIME:") {
            if p.first_pdt_ms.is_none() && p.segments.is_empty() {
                p.first_pdt_ms = parse_pdt(v);
            }
        } else if line.starts_with("#EXT-X-PART:") {
            let (s, i) = part_name(attr(line, "URI").unwrap()).unwrap();
            let d: f64 = attr(line, "DURATION").unwrap().parse().unwrap();
            p.parts.push((s, i, d));
        } else if line.starts_with("#EXT-X-PRELOAD-HINT:") {
            p.hint = part_name(attr(line, "URI").unwrap());
        } else if let Some(v) = line.strip_prefix("#EXTINF:") {
            pending = Some(v.trim_end_matches(',').parse().unwrap());
        } else if !line.starts_with('#') && !line.is_empty() {
            let seq: u64 = line
                .split('?')
                .next()
                .unwrap()
                .trim_end_matches(".ts")
                .parse()
                .unwrap();
            p.segments.push((seq, pending.take().unwrap()));
        }
    }
    p
}

/// The end of the newest listed media (last segment plus the parts of the open segment), in
/// Unix milliseconds.
fn edge_ms(p: &LlPlaylist) -> Option<f64> {
    let start = p.first_pdt_ms?;
    let last_segment = p.segments.last().map_or(0, |s| s.0);
    let listed: f64 = p.segments.iter().map(|s| s.1).sum::<f64>()
        + p.parts
            .iter()
            .filter(|(s, _, _)| *s > last_segment)
            .map(|(_, _, d)| d)
            .sum::<f64>();
    Some(start + listed * 1000.0)
}

fn now_ms() -> f64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_secs_f64()
        * 1000.0
}

fn ffmpeg_live(port: u16) -> ChildGuard {
    let child = std::process::Command::new("ffmpeg")
        .args([
            "-hide_banner",
            "-loglevel",
            "error",
            "-re",
            "-f",
            "lavfi",
            "-i",
        ])
        .arg("testsrc=size=640x360:rate=25")
        .args(["-f", "lavfi", "-i", "sine=frequency=440"])
        .args([
            "-c:v",
            "libx264",
            "-preset",
            "ultrafast",
            "-tune",
            "zerolatency",
            "-g",
            "50",
            "-keyint_min",
            "50",
            "-sc_threshold",
            "0",
            "-b:v",
            "800k",
            "-pix_fmt",
            "yuv420p",
            "-c:a",
            "aac",
            "-b:a",
            "64k",
            "-f",
            "mpegts",
        ])
        .arg(format!("udp://127.0.0.1:{port}?pkt_size=1316"))
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()
        .expect("spawn ffmpeg");
    ChildGuard(child)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn ll_hls_blocking_reloads_for_a_minute() {
    require_tool!("ffmpeg");
    let dir = TempDir::new("ll-hls");
    let input = udp_port();
    let mut g = Gammity::start(json!([{
        "id": "ll",
        "inputs": [{ "type": "udp", "id": "in", "address": "127.0.0.1", "port": input }],
        "outputs": [{
            "type": "hls", "id": "hls", "segment_s": 4, "window": 5,
            "low_latency": { "part_ms": 500 }
        }]
    }]));
    let _ffmpeg = ffmpeg_live(input);
    let port = g.http_port;
    let path = "/hls/ll/index.m3u8";

    // Wait for the playlist (two segments of 4 s).
    let deadline = Instant::now() + Duration::from_secs(40);
    let first = loop {
        if let Ok(r) = get(port, path, "ll-e2e").await
            && r.status == 200
        {
            break parse(&String::from_utf8_lossy(&r.body));
        }
        assert!(Instant::now() < deadline, "no LL playlist: {}", g.log());
        tokio::time::sleep(Duration::from_millis(250)).await;
    };
    g.assert_alive();
    let mut next = first.hint.expect("preload hint");
    let mut newest = first.parts.last().map(|p| (p.0, p.1));

    let started = Instant::now();
    let mut reloads = 0u32;
    let mut parts_fetched = 0u32;
    let mut slowest = Duration::ZERO;
    let mut latencies: Vec<f64> = Vec::new();
    let mut waits: Vec<f64> = Vec::new();
    let mut hold_back = 0.0f64;
    while started.elapsed() < RUN {
        let (seq, part) = next;
        let hinted = tokio::spawn(async move {
            let t = Instant::now();
            let r = get(port, &format!("/hls/ll/{seq}.{part}.ts"), "ll-e2e").await;
            (r, t.elapsed())
        });
        let t = Instant::now();
        let r = get(
            port,
            &format!("{path}?_HLS_msn={seq}&_HLS_part={part}"),
            "ll-e2e",
        )
        .await
        .expect("playlist response");
        let took = t.elapsed();
        let received = now_ms();
        assert_eq!(
            r.status,
            200,
            "blocking reload {seq}.{part}: {}",
            String::from_utf8_lossy(&r.body)
        );
        assert!(took < BLOCK_TIMEOUT, "{seq}.{part} took {took:?}");
        slowest = slowest.max(took);
        waits.push(took.as_secs_f64() * 1000.0);
        reloads += 1;
        let text = String::from_utf8_lossy(&r.body).into_owned();
        let p = parse(&text);
        // What was asked for is there: the part, or the next segment's first part when the
        // segment closed with fewer parts.
        assert!(
            p.parts.iter().any(|x| (x.0, x.1) == (seq, part))
                || p.parts.iter().any(|x| (x.0, x.1) == (seq + 1, 0)),
            "{seq}.{part} not in\n{text}"
        );
        // Parts are contiguous within the playlist ...
        for w in p.parts.windows(2) {
            let ((s0, i0, _), (s1, i1, _)) = (w[0], w[1]);
            assert!(
                (s1 == s0 && i1 == i0 + 1) || (s1 == s0 + 1 && i1 == 0),
                "gap between {s0}.{i0} and {s1}.{i1}:\n{text}"
            );
        }
        // ... and over playlists: the newest part seen before is still listed.
        if let Some(prev) = newest {
            assert!(
                p.parts.iter().any(|x| (x.0, x.1) == prev),
                "{}.{} vanished:\n{text}",
                prev.0,
                prev.1
            );
        }
        newest = p.parts.last().map(|x| (x.0, x.1));
        hold_back = hold_back.max(p.hold_back);
        if let Some(edge) = edge_ms(&p) {
            latencies.push(received - edge);
        }
        let (part_reply, part_took) = hinted.await.unwrap();
        let part_reply = part_reply.expect("part response");
        if part_reply.status == 200 {
            assert!(
                !part_reply.body.is_empty() && part_reply.body.len() % 188 == 0,
                "{seq}.{part}: whole packets"
            );
            assert!(part_took < BLOCK_TIMEOUT);
            parts_fetched += 1;
        } else {
            // The hint pointed past the last part of a segment that then closed.
            assert_eq!(part_reply.status, 404, "{seq}.{part}");
            assert!(
                p.segments.iter().any(|s| s.0 == seq),
                "{seq}.{part} 404 before its segment closed"
            );
        }
        next = p.hint.expect("preload hint");
    }
    g.assert_alive();
    latencies.sort_by(f64::total_cmp);
    let avg = latencies.iter().sum::<f64>() / latencies.len().max(1) as f64;
    let p95 = latencies
        .get(latencies.len() * 95 / 100)
        .copied()
        .unwrap_or(0.0);
    waits.sort_by(f64::total_cmp);
    let wait_avg = waits.iter().sum::<f64>() / waits.len().max(1) as f64;
    let wait_p95 = waits.get(waits.len() * 95 / 100).copied().unwrap_or(0.0);
    // A player at PART-HOLD-BACK plays that far behind the newest part, which is at most one
    // blocking wait old when it learns of it.
    eprintln!(
        "LL-HLS: {reloads} blocking reloads, {parts_fetched} hinted parts in {RUN:?}; reload wait avg \
         {wait_avg:.0} ms, p95 {wait_p95:.0} ms, slowest {slowest:?}; PART-HOLD-BACK {hold_back:.3} s, so a \
         player at the hold-back is about {:.2} s behind live; PDT of the newest part vs. wall clock: avg \
         {avg:.0} ms, p95 {p95:.0} ms, max {:.0} ms",
        hold_back + wait_p95 / 1000.0,
        latencies.last().copied().unwrap_or(0.0)
    );
    // About two parts per second; a reload never takes more than about a part.
    assert!(reloads >= 90, "only {reloads} reloads");
    assert!(parts_fetched >= 90, "only {parts_fetched} parts");
    assert!(slowest < Duration::from_secs(2), "slowest {slowest:?}");
    assert!(avg.abs() < 1500.0, "program date-time off by {avg} ms");
    assert!(hold_back + wait_p95 / 1000.0 < 3.0, "latency over 3 s");

    // An ordinary HLS client (ffmpeg ignores the parts) plays the same playlist.
    let out = dir.path().join("ffmpeg.ts");
    let status = std::process::Command::new("ffmpeg")
        .args(["-hide_banner", "-loglevel", "error", "-y", "-i"])
        .arg(format!("http://127.0.0.1:{port}{path}"))
        .args(["-t", "6", "-c", "copy"])
        .arg(&out)
        .status()
        .unwrap();
    assert!(status.success(), "ffmpeg plays the LL playlist");
    assert!(std::fs::metadata(&out).unwrap().len() > 100_000);
    g.assert_alive();
}
