//! Subtitles phase 2 end to end, with the real binary:
//!
//! - OCR: `tests/fixtures/dvbsub_spts.ts` (DVB bitmap subtitles with accents, a yellow line
//!   and a line at the top; schedule in `crates/gammity-segment/tests/dvbsub_fixture.rs`)
//!   to HLS (WebVTT) and DASH (TTML in `stpp`). The cues must hold the text (a small
//!   character error rate is allowed: OCR) with their timing within a frame. Needs the OCR
//!   models (`GAMMITY_OCR_MODELS`, a directory as written by `gammity models fetch`).
//! - Insertion: `tests/fixtures/subtitles_spts.ts` (teletext page 888, CC1) to a UDP output
//!   that adds the teletext as DVB subtitles and CC1 as teletext page 777. `ffprobe` sees
//!   `dvb_subtitle` and `dvb_teletext` on the new PIDs, ffmpeg decodes the DVB subtitles,
//!   and TSDuck and ffmpeg (libzvbi) read the captions from page 777.

use std::collections::BTreeSet;
use std::path::PathBuf;
use std::process::Command;
use std::time::{Duration, Instant};

use gammity_e2e::capture::UdpCapture;
use gammity_e2e::hls::{get, parse_playlist, wait_playlist};
use gammity_e2e::process::{Gammity, StartOptions, TempDir, fixture_path};
use gammity_e2e::require_tool;
use gammity_e2e::tools::ffprobe;
use serde_json::json;

/// PTS of the first presented picture of the fixtures.
const BASE: u64 = 133_200;
/// One frame at 25 fps.
const FRAME: i64 = 3600;
const PTS_MASK: u64 = (1 << 33) - 1;

/// The DVB subtitle cues of `dvbsub_spts.ts`: (start, end from [`BASE`], text).
const CUES: &[(u64, u64, &str)] = &[
    (
        90_000,
        270_000,
        "Goedenavond, één café.\nWij zijn geëerd en naïef.",
    ),
    (315_000, 495_000, "Ça va très bien, merci."),
    (540_000, 720_000, "Tot ziens! Schöne Grüße."),
];

fn ticks(t: &str) -> u64 {
    let (hms, ms) = t.split_once('.').unwrap();
    let parts: Vec<u64> = hms.split(':').map(|p| p.parse().unwrap()).collect();
    let ms: u64 = ms.parse().unwrap();
    ((parts[0] * 3600 + parts[1] * 60 + parts[2]) * 1000 + ms) * 90
}

fn strip_tags(line: &str) -> String {
    let mut out = String::new();
    let mut tag = false;
    for c in line.chars() {
        match c {
            '<' => tag = true,
            '>' => tag = false,
            c if !tag => out.push(c),
            _ => {}
        }
    }
    out.replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&amp;", "&")
}

/// The cues of one WebVTT segment on the stream's PTS clock: (start, end, text, class).
fn parse_vtt(text: &str) -> Vec<(u64, u64, String, String)> {
    let mut lines = text.lines();
    assert_eq!(lines.next(), Some("WEBVTT"), "{text}");
    let mpegts: u64 = lines
        .next()
        .and_then(|l| l.strip_prefix("X-TIMESTAMP-MAP=MPEGTS:"))
        .and_then(|r| r.strip_suffix(",LOCAL:00:00:00.000"))
        .unwrap_or_else(|| panic!("no X-TIMESTAMP-MAP: {text}"))
        .parse()
        .unwrap();
    let rest: Vec<&str> = lines.collect();
    let mut out = Vec::new();
    for block in rest.split(|l| l.is_empty()).filter(|b| !b.is_empty()) {
        let (a, b) = block[0].split_once(" --> ").unwrap();
        let settings = b
            .split_once(' ')
            .map(|x| x.1.to_owned())
            .unwrap_or_default();
        let b = b.split(' ').next().unwrap();
        let raw = block[1..].join("\n");
        let body = block[1..]
            .iter()
            .map(|l| strip_tags(l))
            .collect::<Vec<_>>()
            .join("\n");
        out.push((
            (mpegts + ticks(a)) & PTS_MASK,
            (mpegts + ticks(b)) & PTS_MASK,
            body,
            format!("{settings} {raw}"),
        ));
    }
    out
}

/// Levenshtein distance in characters.
fn distance(a: &str, b: &str) -> usize {
    let b: Vec<char> = b.chars().collect();
    let mut prev: Vec<usize> = (0..=b.len()).collect();
    for (i, ca) in a.chars().enumerate() {
        let mut cur = vec![i + 1];
        for (j, cb) in b.iter().enumerate() {
            cur.push(
                (prev[j + 1] + 1)
                    .min(cur[j] + 1)
                    .min(prev[j] + usize::from(ca != *cb)),
            );
        }
        prev = cur;
    }
    prev[b.len()]
}

/// Close enough for OCR: at most one character in twenty wrong.
fn fuzzy_eq(got: &str, want: &str) -> bool {
    distance(got, want) * 20 <= want.chars().count()
}

fn models() -> Option<PathBuf> {
    std::env::var_os("GAMMITY_OCR_MODELS").map(PathBuf::from)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn dvb_subtitles_to_webvtt_and_ttml_with_ocr() {
    require_tool!("ocr-models");
    let models = models().unwrap();
    // The data directory holds `models/`.
    let data_dir = TempDir::new("ocrdata");
    std::fs::create_dir_all(data_dir.path().join("models")).unwrap();
    for m in gammity_ocr::models::ALL {
        std::fs::copy(
            models.join(m.file),
            data_dir.path().join("models").join(m.file),
        )
        .unwrap();
    }
    let fx = fixture_path("dvbsub_spts.ts");
    let subtitles = json!({
        "tracks": [{ "source": "dvb" }],
        "formats": ["webvtt", "ttml", "srt"]
    });
    let mut g = Gammity::start_with(
        json!([{
            "id": "s1",
            "inputs": [{ "type": "file", "id": "in", "path": fx, "loop": true }],
            "outputs": [
                { "type": "hls", "id": "hls", "segment_s": 2, "window": 8, "subtitles": subtitles },
                { "type": "dash", "id": "dash", "segment_s": 2, "window": 8, "subtitles": subtitles }
            ]
        }]),
        StartOptions {
            settings: Some(
                json!({ "data_dir": data_dir.path(), "subtitles": { "ocr_threads": 1 } }),
            ),
            ..StartOptions::default()
        },
    );
    let port = g.http_port;
    wait_playlist(port, "/hls/s1/media.m3u8", 3, Duration::from_secs(40)).await;

    // WebVTT: collect the cues of 25 s of stream (two and a half loops of the fixture).
    let mut fetched = BTreeSet::new();
    let mut pieces = Vec::new();
    let deadline = Instant::now() + Duration::from_secs(25);
    while Instant::now() < deadline {
        let r = get(port, "/hls/s1/sub0.m3u8", "gammity-e2e").await.unwrap();
        if r.status == 200 {
            let pl = parse_playlist(&String::from_utf8_lossy(&r.body));
            for s in pl.segments {
                if !fetched.insert(s.uri.clone()) {
                    continue;
                }
                let r = get(port, &format!("/hls/s1/{}", s.uri), "gammity-e2e")
                    .await
                    .unwrap();
                if r.status == 200 {
                    pieces.extend(parse_vtt(&String::from_utf8_lossy(&r.body)));
                }
            }
        }
        tokio::time::sleep(Duration::from_secs(1)).await;
    }
    g.assert_alive();
    eprintln!("cues: {pieces:?}");
    // Put pieces of one cue together over segment boundaries.
    pieces.sort_by_key(|p| p.0);
    let mut cues: Vec<(u64, u64, String, String)> = Vec::new();
    for p in pieces {
        match cues.last_mut() {
            Some(last) if last.2 == p.2 && p.0 <= last.1 + 200 => last.1 = last.1.max(p.1),
            _ => cues.push(p),
        }
    }
    for &(start, end, text) in CUES {
        let (s, e) = ((BASE + start) as i64, (BASE + end) as i64);
        assert!(
            cues.iter().any(|c| fuzzy_eq(&c.2, text)
                && (c.0 as i64 - s).abs() <= FRAME
                && (c.1 as i64 - e).abs() <= FRAME),
            "no cue {text:?} at {start}..{end} (+{BASE}) within a frame: {cues:?}"
        );
    }
    // Colour and position survive: the second line yellow, the French line at the top.
    assert!(cues.iter().any(|c| c.3.contains("<c.yellow>")), "{cues:?}");
    assert!(
        cues.iter()
            .any(|c| c.2.starts_with("Ça va") && c.3.starts_with("line:0")),
        "{cues:?}"
    );

    // SRT download.
    let r = get(port, "/hls/s1/sub0.srt?minutes=1", "gammity-e2e")
        .await
        .unwrap();
    assert_eq!(r.status, 200);
    let srt = String::from_utf8_lossy(&r.body).into_owned();
    assert!(srt.contains(" --> ") && srt.contains("merci"), "{srt}");

    // DASH: TTML in stpp holds the text.
    let deadline = Instant::now() + Duration::from_secs(20);
    let mpd = loop {
        let r = get(port, "/dash/s1/manifest.mpd", "gammity-e2e")
            .await
            .unwrap();
        let text = String::from_utf8_lossy(&r.body).into_owned();
        if r.status == 200 && text.contains("stpp.ttml.im1t") {
            break text;
        }
        assert!(Instant::now() < deadline, "no stpp adaptation set: {text}");
        tokio::time::sleep(Duration::from_millis(500)).await;
    };
    let at = mpd.find("stpp.ttml.im1t").unwrap();
    let set = &mpd[at..];
    let rep = mpd[..at]
        .rsplit("Representation id=\"")
        .next()
        .and_then(|r| r.split('"').next())
        .unwrap()
        .to_owned();
    let start: u64 = set
        .split("startNumber=\"")
        .nth(1)
        .and_then(|r| r.split('"').next())
        .and_then(|n| n.parse().ok())
        .unwrap();
    let mut ttml = String::new();
    for n in start..start + 40 {
        let r = get(port, &format!("/dash/s1/{rep}/{n}.m4s"), "gammity-e2e")
            .await
            .unwrap();
        if r.status != 200 {
            continue;
        }
        ttml.push_str(&String::from_utf8_lossy(&r.body));
    }
    assert!(
        ttml.contains("http://www.w3.org/ns/ttml"),
        "no TTML in {rep}"
    );
    for &(_, _, text) in CUES {
        let first_line = text.lines().next().unwrap();
        let word = first_line.split(' ').next().unwrap();
        assert!(ttml.contains(word), "TTML has no {word:?}");
    }
    g.assert_alive();
}

/// Runs a command and returns (success, stdout, stderr).
fn run(cmd: &mut Command) -> (bool, String, String) {
    let out = cmd.output().expect("run tool");
    (
        out.status.success(),
        String::from_utf8_lossy(&out.stdout).into_owned(),
        String::from_utf8_lossy(&out.stderr).into_owned(),
    )
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn teletext_and_captions_inserted_into_udp() {
    require_tool!("ffprobe");
    require_tool!("ffmpeg");
    require_tool!("tsp");
    let udp = UdpCapture::start().await;
    let fx = fixture_path("subtitles_spts.ts");
    let mut g = Gammity::start(json!([{
        "id": "s1",
        "inputs": [{ "type": "file", "id": "in", "path": fx, "loop": true }],
        "outputs": [{
            "type": "udp", "id": "udp", "address": "127.0.0.1", "port": udp.port,
            "subtitles": { "insert": [
                { "as": "dvb", "from": { "source": "teletext", "page": 888 }, "pid": 1280 },
                { "as": "teletext", "page": 777, "from": { "source": "cea608", "channel": 1 },
                  "language": "eng", "pid": 1281 }
            ] }
        }]
    }]));
    // About 25 s of stream (the fixture is about 290 kbit/s): it loops two and a half times.
    let capture = udp.collect(900_000, &mut g).await;
    let path = capture.path();
    let probe = ffprobe(&path);
    let streams: Vec<(u16, String)> = probe
        .values()
        .flat_map(|s| s.iter().map(|(pid, (_, codec))| (*pid, codec.clone())))
        .collect();
    assert!(
        streams.contains(&(1280, "dvb_subtitle".into())),
        "{streams:?}"
    );
    assert!(
        streams.contains(&(1281, "dvb_teletext".into())),
        "{streams:?}"
    );
    // The original subtitle PIDs pass through as before.
    assert!(
        streams.contains(&(0x102, "dvb_teletext".into())),
        "{streams:?}"
    );

    // ffmpeg decodes the inserted DVB subtitles (decoding them to re-encode as DVD
    // subtitles needs a working decoder; the result must hold subtitle packets).
    let dir = TempDir::new("insert");
    let mkv = dir.path().join("dvb.mkv");
    let (ok, _, err) = run(Command::new("ffmpeg")
        .args(["-v", "error", "-y", "-i"])
        .arg(&path)
        .args(["-map", "0:i:0x500", "-c:s", "dvdsub", "-f", "matroska"])
        .arg(&mkv));
    assert!(ok, "ffmpeg could not decode the DVB subtitles: {err}");
    let (ok, out, err) = run(Command::new("ffprobe")
        .args([
            "-v",
            "error",
            "-count_packets",
            "-show_entries",
            "stream=nb_read_packets",
            "-of",
            "csv=p=0",
        ])
        .arg(&mkv));
    let packets: u32 = out.trim().parse().unwrap_or(0);
    assert!(
        ok && packets >= 4,
        "decoded DVB subtitle events: {out} {err}"
    );

    // TSDuck reads the captions from teletext page 777.
    let srt = dir.path().join("ttx.srt");
    let (ok, _, err) = run(Command::new("tsp")
        .args(["-I", "file"])
        .arg(&path)
        .args(["-P", "teletext", "--pid", "1281", "--page", "777", "-o"])
        .arg(&srt)
        .args(["-O", "drop"]));
    assert!(ok, "tsp: {err}");
    let text = std::fs::read_to_string(&srt).unwrap_or_default();
    assert!(
        text.contains("Closed captions")
            && text.contains("from gammity")
            && text.contains("Second caption"),
        "TSDuck teletext page 777: {text}"
    );
    // ffmpeg's teletext decoder (libzvbi), when this ffmpeg has it.
    let (has_zvbi, list, _) = run(Command::new("ffmpeg").args(["-hide_banner", "-decoders"]));
    if has_zvbi && list.contains("libzvbi_teletextdec") {
        let (ok, out, err) = run(Command::new("ffmpeg")
            .args([
                "-v",
                "error",
                "-txt_format",
                "text",
                "-txt_page",
                "777",
                "-i",
            ])
            .arg(&path)
            .args(["-map", "0:i:0x501", "-f", "srt", "-"]));
        assert!(ok, "ffmpeg libzvbi: {err}");
        assert!(
            out.contains("Closed captions") && out.contains("Second caption"),
            "{out}"
        );
    } else {
        eprintln!("ffmpeg without libzvbi: teletext checked with TSDuck only");
    }
    g.assert_alive();
}
