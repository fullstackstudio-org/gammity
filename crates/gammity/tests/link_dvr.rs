//! Catch-up over the gammity link (AD-72 point 7 "DVR", task 15L.8), with two real processes on
//! loopback: the origin records a stream, the edge only pulls it with a `gammity` input and so
//! gets a derived, relayed archive (`dvr.sync.mode: "proxy"`, no recording of its own). On the
//! edge a VOD playlist and its segments play (`ffprobe`), `timeshift_rel-60.ts` streams, the
//! thumbnail picture and track answer, and `recording_status.json` shows the origin's ranges.
//! Then the edge starts recording itself: a range from before its start still comes from the
//! origin, a later one from its own disk.

#![allow(clippy::unwrap_used, clippy::expect_used)]

mod support;

use std::io::{Read, Write};
use std::net::{SocketAddr, TcpStream};
use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::time::Duration;

use serde_json::{Value, json};
use support::link::{KEY_A, LinkNode, LinkRig, Ports, fixture, peer, upstream, wait_until};

/// The picture the origin's stand-in `ffmpeg` prints: a JPEG as far as the markers go.
const PICTURE: &[u8] = &[
    0xFF, 0xD8, 0xFF, 0xFE, 0x00, 0x08, b'l', b'i', b'n', b'k', 0xFF, 0xD9,
];

struct Reply {
    status: u16,
    headers: Vec<(String, String)>,
    body: Vec<u8>,
}

impl Reply {
    fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(n, _)| n == name)
            .map(|(_, v)| v.as_str())
    }

    fn text(&self) -> String {
        String::from_utf8_lossy(&self.body).into_owned()
    }
}

/// A plain HTTP/1.1 `GET`; reads at most `limit` body bytes (a stream never ends).
fn fetch_limited(addr: SocketAddr, path: &str, limit: usize) -> Reply {
    let mut stream = TcpStream::connect_timeout(&addr, Duration::from_secs(2)).unwrap();
    stream
        .set_read_timeout(Some(Duration::from_secs(20)))
        .unwrap();
    let head = format!("GET {path} HTTP/1.1\r\nHost: 127.0.0.1\r\nConnection: close\r\n\r\n");
    stream.write_all(head.as_bytes()).unwrap();
    let mut raw = Vec::new();
    let mut buf = [0u8; 16 * 1024];
    loop {
        match stream.read(&mut buf) {
            Ok(0) | Err(_) => break,
            Ok(n) => raw.extend_from_slice(&buf[..n]),
        }
        if let Some(split) = raw.windows(4).position(|w| w == b"\r\n\r\n")
            && raw.len() - split - 4 >= limit
        {
            break;
        }
    }
    let split = raw
        .windows(4)
        .position(|w| w == b"\r\n\r\n")
        .expect("a complete answer");
    let text = String::from_utf8_lossy(&raw[..split]).into_owned();
    let mut lines = text.lines();
    let status = lines
        .next()
        .and_then(|l| l.split(' ').nth(1))
        .and_then(|s| s.parse().ok())
        .unwrap_or(0);
    Reply {
        status,
        headers: lines
            .filter_map(|l| l.split_once(':'))
            .map(|(n, v)| (n.trim().to_ascii_lowercase(), v.trim().to_owned()))
            .collect(),
        body: raw[split + 4..].to_vec(),
    }
}

/// A whole answer, with a chunked body decoded.
fn fetch(addr: SocketAddr, path: &str) -> Reply {
    let mut reply = fetch_limited(addr, path, usize::MAX);
    if reply.header("transfer-encoding") == Some("chunked") {
        reply.body = dechunk(&reply.body);
    }
    reply
}

/// The data of a chunked body.
fn dechunk(mut raw: &[u8]) -> Vec<u8> {
    let mut out = Vec::new();
    while let Some(end) = raw.windows(2).position(|w| w == b"\r\n") {
        let size = std::str::from_utf8(&raw[..end])
            .ok()
            .and_then(|t| usize::from_str_radix(t.split(';').next().unwrap_or("").trim(), 16).ok())
            .unwrap_or(0);
        if size == 0 || raw.len() < end + 2 + size {
            break;
        }
        out.extend_from_slice(&raw[end + 2..end + 2 + size]);
        raw = &raw[(end + 4 + size).min(raw.len())..];
    }
    out
}

/// An executable that reads its input and prints [`PICTURE`], like `ffmpeg -f mjpeg pipe:1`.
fn stand_in_ffmpeg(dir: &Path) -> String {
    let picture = dir.join("picture.jpg");
    std::fs::write(&picture, PICTURE).unwrap();
    let script = dir.join("ffmpeg");
    std::fs::write(
        &script,
        format!("#!/bin/sh\ncat >/dev/null\ncat '{}'\n", picture.display()),
    )
    .unwrap();
    std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();
    script.display().to_string()
}

/// The `(from, to)` Unix seconds of the ranges of a `recording_status.json`.
fn ranges(status: &Value) -> Vec<(i64, i64)> {
    status["ranges"]
        .as_array()
        .map(|a| {
            a.iter()
                .map(|r| {
                    let from = r["from"].as_i64().unwrap();
                    (from, from + r["duration"].as_i64().unwrap())
                })
                .collect()
        })
        .unwrap_or_default()
}

fn segment_uris(text: &str) -> Vec<String> {
    text.lines()
        .filter(|l| !l.starts_with('#') && !l.trim().is_empty())
        .map(str::to_owned)
        .collect()
}

/// The stream types `ffprobe` finds in `file`, or `None` without `ffprobe` (a failure when
/// `E2E_REQUIRE` names `ffmpeg` or `all`).
fn probe(file: &Path) -> Option<String> {
    let run = std::process::Command::new("ffprobe")
        .args([
            "-v",
            "error",
            "-show_entries",
            "stream=codec_type",
            "-of",
            "csv=p=0",
        ])
        .arg(file)
        .output();
    let out = match run {
        Ok(out) => out,
        Err(e) => {
            let required = std::env::var("E2E_REQUIRE").unwrap_or_default();
            assert!(
                !required
                    .split(',')
                    .map(str::trim)
                    .any(|r| r == "all" || r == "ffmpeg"),
                "required tool \"ffprobe\" is not available ({e}, E2E_REQUIRE={required})"
            );
            eprintln!("SKIPPED: the ffprobe check (ffprobe is not available: {e})");
            return None;
        }
    };
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    Some(String::from_utf8_lossy(&out.stdout).into_owned())
}

#[test]
fn an_edge_without_an_archive_plays_the_catch_up_of_the_origin() {
    let rig = LinkRig::new("dvr");
    let (pa, pb) = (Ports::new(), Ports::new());
    // The edge has a guide too: programmes relative to now, so the origin's recording covers
    // "Rec" completely a little over 40 seconds from now. (The loader keeps programmes that
    // have not ended, so none of them is from the past.)
    let t_s = now_s();
    let guide = rig.root().join("guide.xml");
    std::fs::write(
        &guide,
        format!(
            "<tv><channel id=\"c1\"><display-name>C1</display-name></channel>\n{}</tv>",
            [
                (t_s + 20, t_s + 40, "Rec"),
                (t_s + 40, t_s + 7200, "Open"),
                (t_s + 7200, t_s + 10_800, "Later"),
            ]
            .iter()
            .map(|(a, b, t)| format!(
                "<programme start=\"{}\" stop=\"{}\" channel=\"c1\"><title>{t}</title></programme>\n",
                xmltv_time(*a),
                xmltv_time(*b)
            ))
            .collect::<String>()
        ),
    )
    .unwrap();
    let a = LinkNode::start_full(
        rig.root(),
        "a",
        pa,
        json!({ "peers": [peer("b", KEY_A)] }),
        json!([{
            "id": "cam",
            "inputs": [{ "type": "file", "id": "main", "path": fixture("h264_aac_spts.ts"), "loop": true }],
            "outputs": [{ "type": "link", "id": "link" }],
            "dvr": { "retention_h": 1, "segment_s": 2 }
        }]),
        &json!(["api", "play"]),
        &json!({ "settings": { "ffmpeg_path": stand_in_ffmpeg(rig.root()) } }),
        &[],
    );
    let b = LinkNode::start_full(
        rig.root(),
        "b",
        pb,
        json!({ "upstreams": [upstream("a", pa, "b", KEY_A)] }),
        json!([{ "id": "edge", "inputs": [
            { "type": "gammity", "id": "g", "from": ["a"], "stream": "cam" }
        ], "outputs": [{ "type": "http_ts", "id": "ts" }],
           "epg": { "source": "guide", "channel": "c1" } }]),
        &json!(["api", "play"]),
        &json!({
            "epg": { "sources": [{ "id": "guide", "type": "xmltv", "path": guide }] },
            "http": { "playlist": { "enabled": true } }
        }),
        &[],
    );

    // The edge learns the origin's ranges (its descriptor moves them at most every 10 s).
    let mut status = Value::Null;
    wait_until(
        "the edge shows the origin's ranges",
        Duration::from_secs(60),
        || {
            let r = fetch(b.api(), "/dvr/edge/recording_status.json");
            if r.status != 200 {
                return false;
            }
            status = serde_json::from_slice(&r.body).unwrap_or(Value::Null);
            ranges(&status)
                .first()
                .is_some_and(|(from, to)| to - from >= 8)
        },
    );
    assert_eq!(status["state"], "recording", "{status}");
    // The archive section of the edge is derived, records nothing and relays.
    let row = b.row("edge");
    assert!(row["derived"].to_string().contains("dvr"), "{row}");
    let info = b.data("/api/v1/streams/edge/dvr");
    assert_eq!(info["enabled"], false, "{info}");
    assert_eq!(info["sync"]["mode"], "proxy", "{info}");
    assert_eq!(info["sync"]["provider"], "a", "{info}");
    assert!(
        !info["remote_ranges"].as_array().unwrap().is_empty(),
        "{info}"
    );

    // A VOD playlist of the origin's range plays on the edge.
    let (from, to) = ranges(&status)[0];
    let vod = fetch(
        b.api(),
        &format!("/dvr/edge/index-{from}-{}.m3u8", to - from),
    );
    assert_eq!(vod.status, 200, "{}", vod.text());
    assert_eq!(
        vod.header("content-type"),
        Some("application/vnd.apple.mpegurl")
    );
    let text = vod.text();
    assert!(text.contains("#EXT-X-ENDLIST"), "{text}");
    assert!(
        !text.contains("/link/") && !text.contains("EXT-X-KEY"),
        "{text}"
    );
    let uris = segment_uris(&text);
    assert!(uris.len() >= 2, "{text}");
    let mut ts = Vec::new();
    for uri in &uris {
        let seg = fetch(b.api(), &format!("/dvr/edge/{uri}"));
        assert_eq!(seg.status, 200, "{uri}: {}", seg.text());
        assert_eq!(seg.header("content-type"), Some("video/mp2t"));
        ts.extend_from_slice(&seg.body);
    }
    let file = rig.root().join("vod.ts");
    std::fs::write(&file, &ts).unwrap();
    if let Some(streams) = probe(&file) {
        assert!(
            streams.contains("video") && streams.contains("audio"),
            "{streams}"
        );
    }

    // The paced timeshift stream: the first bytes arrive at once.
    let shift = fetch_limited(b.api(), "/dvr/edge/timeshift_rel-60.ts", 188 * 100);
    assert_eq!(shift.status, 200);
    assert_eq!(shift.header("content-type"), Some("video/mp2t"));
    // Chunked (a stream has no length): at least 100 packets of it arrived.
    assert!(shift.body.len() >= 188 * 100);
    assert!(shift.body.windows(2).any(|w| w == b"\nG"), "TS packets");

    // Thumbnails: the picture of a moment and the track of a range.
    let pic = fetch(b.api(), &format!("/dvr/edge/{}-preview.jpg", from + 2));
    assert_eq!(pic.status, 200, "{}", pic.text());
    assert_eq!(pic.body, PICTURE);
    assert_eq!(pic.header("content-type"), Some("image/jpeg"));
    let vtt = fetch(
        b.api(),
        &format!("/dvr/edge/thumbnails-{from}-{}.vtt", to - from),
    );
    assert_eq!(vtt.status, 200, "{}", vtt.text());
    assert!(vtt.text().starts_with("WEBVTT"), "{}", vtt.text());
    assert!(vtt.text().contains("-preview.jpg"));

    // Catch-up by programme on the edge, which has no archive of its own: the M3U lists the
    // catch-up attributes, and the programmes endpoint marks "Rec" recorded from the origin's
    // range once that covers it.
    let playlist = fetch(b.api(), "/playlist.m3u8");
    assert_eq!(playlist.status, 200, "{}", playlist.text());
    let playlist = playlist.text();
    assert!(
        playlist.contains("catchup=\"default\" catchup-days=\"1\" catchup-source=\"")
            && playlist.contains("/dvr/edge/index-${start}-${duration}.m3u8\""),
        "{playlist}"
    );
    wait_until(
        "the origin's range covers Rec and reaches into Open",
        Duration::from_secs(90),
        || {
            let r = fetch(b.api(), "/dvr/edge/recording_status.json");
            let status: Value = serde_json::from_slice(&r.body).unwrap_or(Value::Null);
            ranges(&status)
                .first()
                .is_some_and(|(f, t)| *f <= t_s + 20 && *t >= t_s + 46)
        },
    );
    let list = b.data(&format!(
        "/api/v1/streams/edge/dvr/programmes?from={}&to={}",
        t_s - 10,
        t_s + 12_000
    ));
    let rows = list["programmes"].as_array().unwrap();
    let recorded = |title: &str| {
        rows.iter()
            .find(|p| p["title"] == title)
            .unwrap_or_else(|| panic!("no {title}: {list}"))["recorded"]
            .clone()
    };
    assert_eq!(recorded("Rec"), "full", "{list}");
    assert_eq!(recorded("Open"), "partial", "{list}");
    assert_eq!(recorded("Later"), "none", "{list}");
    let rec = rows.iter().find(|p| p["title"] == "Rec").unwrap();
    let url = rec["url"].as_str().unwrap();
    assert_eq!(url, format!("/dvr/edge/index-{}-20.m3u8", t_s + 20));
    // The URL plays (relayed from the origin), and so does the redirect by time.
    let vod = fetch(b.api(), url);
    assert_eq!(vod.status, 200, "{}", vod.text());
    let redirect = fetch(
        b.api(),
        &format!("/dvr/edge/programme-{}.m3u8?x=1", t_s + 30),
    );
    assert_eq!(redirect.status, 302);
    assert_eq!(
        redirect.header("location"),
        Some(format!("{url}?x=1").as_str())
    );
    let clip = fetch(b.api(), &format!("/dvr/edge/programme-{}.ts", t_s + 30));
    assert_eq!(clip.status, 302);
    assert_eq!(
        fetch(b.api(), &format!("/dvr/edge/programme-{}.m3u8", t_s + 7300)).status,
        404
    );

    // The same through the Flussonic layout of the edge.
    let alias = fetch(b.api(), "/edge/recording_status.json");
    assert_eq!(alias.status, 200);

    // Now the edge records too. A range from before its start comes from the origin, a later
    // one from its own disk.
    let started = now_s();
    b.edit(|config| {
        config["streams"][0]["dvr"] =
            json!({ "retention_h": 1, "segment_s": 2, "sync": { "mode": "proxy" } });
    });
    let mut local_from = 0;
    wait_until(
        "the edge recorded ten seconds",
        Duration::from_secs(60),
        || {
            let overview = b.data("/api/v1/dvr");
            let Some(archive) = overview["archives"]
                .as_array()
                .and_then(|a| a.iter().find(|x| x["stream"] == "edge").cloned())
            else {
                return false;
            };
            let (Some(f), Some(t)) = (archive["from_ms"].as_i64(), archive["to_ms"].as_i64())
            else {
                return false;
            };
            local_from = f / 1000;
            t - f >= 10_000
        },
    );
    assert!(local_from >= started - 1, "{local_from} {started}");
    let early = format!("index-{from}-{}.m3u8", (local_from - from - 2).max(2));
    let late = format!("index-{}-4.m3u8", local_from + 2);
    let at_a = |file: &str| fetch(a.api(), &format!("/dvr/cam/{file}")).text();
    let at_b = |file: &str| {
        let r = fetch(b.api(), &format!("/dvr/edge/{file}"));
        assert_eq!(r.status, 200, "{file}: {}", r.text());
        r.text()
    };
    assert_eq!(
        at_b(&early),
        at_a(&early),
        "the time before the edge recorded is the origin's playlist"
    );
    let late_b = at_b(&late);
    assert_ne!(
        late_b,
        at_a(&late),
        "a later time is the edge's own archive"
    );
    let uris = segment_uris(&late_b);
    let mut only_at_b = 0;
    for uri in &uris {
        let seg = fetch(b.api(), &format!("/dvr/edge/{uri}"));
        assert_eq!(seg.status, 200, "{uri}");
        // A segment the origin has no segment with this start for can only come from the edge's
        // disk. Both archives cut on the same keyframes, so a start can match by chance; most do
        // not.
        if fetch(a.api(), &format!("/dvr/cam/{uri}")).status == 404 {
            only_at_b += 1;
        }
    }
    assert!(
        only_at_b * 2 > uris.len(),
        "{only_at_b} of {} segments are only at the edge",
        uris.len()
    );
    assert!(a.on_air("cam") && b.on_air("edge"));
}

fn now_s() -> i64 {
    i64::try_from(
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_secs(),
    )
    .unwrap()
}

/// `YYYYMMDDHHMMSS +0000` without a date library: civil-from-days (Howard Hinnant).
fn xmltv_time(unix: i64) -> String {
    let days = unix.div_euclid(86_400);
    let secs = unix.rem_euclid(86_400);
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = yoe + era * 400 + i64::from(m <= 2);
    format!(
        "{y:04}{m:02}{d:02}{:02}{:02}{:02} +0000",
        secs / 3600,
        secs % 3600 / 60,
        secs % 60
    )
}
