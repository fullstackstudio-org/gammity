//! Subtitles end to end: `tests/fixtures/subtitles_spts.ts` (teletext page 888, CEA-608
//! CC1 in the H.264 SEI, a DVB subtitle PID) looped into the real binary.
//!
//! - HLS with TS segments: the multivariant playlist has a SUBTITLES group with both
//!   tracks, every WebVTT segment carries an `X-TIMESTAMP-MAP`, and the cues (put together
//!   over segment boundaries) match the fixture's schedule within one frame. `ffprobe`
//!   finds the subtitle stream in the playlist.
//! - The DVB subtitle PID survives in the HLS TS segments and in the HTTP-TS output, with
//!   the subtitling descriptor in the PMT.
//! - DASH: the manifest has text adaptation sets with `wvtt`.

use std::collections::BTreeSet;
use std::time::{Duration, Instant};

use gammity_e2e::capture::play;
use gammity_e2e::hls::{get, parse_playlist, wait_playlist};
use gammity_e2e::process::{Gammity, TempDir, fixture_path};
use gammity_e2e::require_tool;
use gammity_e2e::tools::ffprobe;
use serde_json::json;

/// PTS of the first presented picture of the fixture.
const BASE: u64 = 133_200;
/// One frame at 25 fps.
const FRAME: i64 = 3600;
const PTS_MASK: u64 = (1 << 33) - 1;

/// Expected cues: (track name, start, end from [`BASE`] in 90 kHz ticks, text). See
/// `crates/gammity-segment/tests/subtitle_fixture.rs`.
const EXPECTED: &[(&str, u64, u64, &str)] = &[
    (
        "sub0",
        90_000,
        270_000,
        "Goedenavond, dit is een test.\nÉén ijsje in het café.",
    ),
    ("sub0", 450_000, 675_000, "Tweede ondertitel"),
    ("sub1", 270_000, 540_000, "Closed captions\nfrom gammity"),
    ("sub1", 720_000, 853_200, "Second caption"),
];

fn ticks(t: &str) -> u64 {
    let (hms, ms) = t.split_once('.').unwrap();
    let parts: Vec<u64> = hms.split(':').map(|p| p.parse().unwrap()).collect();
    let ms: u64 = ms.parse().unwrap();
    ((parts[0] * 3600 + parts[1] * 60 + parts[2]) * 1000 + ms) * 90
}

/// The cues of one WebVTT segment on the stream's PTS clock: (start, end, text).
fn parse_vtt(text: &str) -> Vec<(u64, u64, String)> {
    let mut lines = text.lines();
    assert_eq!(lines.next(), Some("WEBVTT"), "{text}");
    let map = lines.next().unwrap();
    let mpegts: u64 = map
        .strip_prefix("X-TIMESTAMP-MAP=MPEGTS:")
        .and_then(|r| r.strip_suffix(",LOCAL:00:00:00.000"))
        .unwrap_or_else(|| panic!("no X-TIMESTAMP-MAP: {text}"))
        .parse()
        .unwrap();
    let mut out = Vec::new();
    let rest: Vec<&str> = lines.collect();
    for block in rest.split(|l| l.is_empty()).filter(|b| !b.is_empty()) {
        let (a, b) = block[0].split_once(" --> ").unwrap();
        let b = b.split(' ').next().unwrap();
        let body = block[1..]
            .iter()
            .map(|l| strip_tags(l))
            .collect::<Vec<_>>()
            .join("\n");
        out.push((
            (mpegts + ticks(a)) & PTS_MASK,
            (mpegts + ticks(b)) & PTS_MASK,
            body,
        ));
    }
    out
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

/// Pieces of cues that touch (same text) put together.
fn merge(mut pieces: Vec<(u64, u64, String)>) -> Vec<(u64, u64, String)> {
    pieces.sort();
    pieces.dedup();
    let mut out: Vec<(u64, u64, String)> = Vec::new();
    for p in pieces {
        match out.last_mut() {
            Some(last) if last.2 == p.2 && p.0 <= last.1 + 200 && p.0 + 200 >= last.0 => {
                last.1 = last.1.max(p.1);
            }
            _ => out.push(p),
        }
    }
    out
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn teletext_and_captions_to_hls_webvtt_and_dvb_subtitles_pass_through() {
    require_tool!("ffprobe");
    let dir = TempDir::new("subs");
    let fx = fixture_path("subtitles_spts.ts");
    let mut g = Gammity::start(json!([{
        "id": "s1",
        "inputs": [{ "type": "file", "id": "in", "path": fx, "loop": true }],
        "outputs": [
            { "type": "hls", "id": "hls", "segment_s": 2, "window": 8 },
            { "type": "hls", "id": "hlsf", "path": "/hlsf/s1", "container": "fmp4", "segment_s": 2, "window": 8 },
            { "type": "dash", "id": "dash", "segment_s": 2, "window": 8 },
            { "type": "http_ts", "id": "ts" }
        ]
    }]));
    let port = g.http_port;
    wait_playlist(port, "/hls/s1/media.m3u8", 3, Duration::from_secs(40)).await;

    // The multivariant playlist.
    let master = get(port, "/hls/s1/index.m3u8", "gammity-e2e")
        .await
        .unwrap();
    assert_eq!(master.status, 200);
    let master = String::from_utf8_lossy(&master.body).into_owned();
    assert!(
        master.contains(
            "#EXT-X-MEDIA:TYPE=SUBTITLES,GROUP-ID=\"subs\",LANGUAGE=\"nl\",NAME=\"Nederlands\",\
             DEFAULT=NO,AUTOSELECT=YES,URI=\"sub0.m3u8\""
        ),
        "{master}"
    );
    assert!(
        master.contains("TYPE=SUBTITLES,GROUP-ID=\"subs\",NAME=\"CC1\""),
        "{master}"
    );
    assert!(
        master.contains(",SUBTITLES=\"subs\"\nmedia.m3u8"),
        "{master}"
    );

    // Collect WebVTT segments for a while (the fixture loops every 10 s).
    let mut pieces: Vec<Vec<(u64, u64, String)>> = vec![Vec::new(), Vec::new()];
    let mut fetched: BTreeSet<(usize, String)> = BTreeSet::new();
    let deadline = Instant::now() + Duration::from_secs(45);
    while Instant::now() < deadline && fetched.len() < 24 {
        for (t, name) in ["sub0", "sub1"].iter().enumerate() {
            let r = get(port, &format!("/hls/s1/{name}.m3u8"), "gammity-e2e")
                .await
                .unwrap();
            if r.status != 200 {
                continue;
            }
            let pl = parse_playlist(&String::from_utf8_lossy(&r.body));
            for s in pl.segments {
                if !fetched.insert((t, s.uri.clone())) {
                    continue;
                }
                let r = get(port, &format!("/hls/s1/{}", s.uri), "gammity-e2e")
                    .await
                    .unwrap();
                if r.status == 404 {
                    continue;
                }
                assert_eq!(r.status, 200, "{}", s.uri);
                assert_eq!(r.header("content-type"), Some("text/vtt; charset=utf-8"));
                pieces[t].extend(parse_vtt(&String::from_utf8_lossy(&r.body)));
            }
        }
        tokio::time::sleep(Duration::from_secs(1)).await;
    }
    g.assert_alive();
    for (t, name) in ["sub0", "sub1"].iter().enumerate() {
        let cues = merge(std::mem::take(&mut pieces[t]));
        eprintln!("{name}: {cues:?}");
        for &(_, start, end, text) in EXPECTED.iter().filter(|e| e.0 == *name) {
            let (s, e) = ((BASE + start) as i64, (BASE + end) as i64);
            assert!(
                cues.iter().any(|c| c.2 == text
                    && (c.0 as i64 - s).abs() <= FRAME
                    && (c.1 as i64 - e).abs() <= FRAME),
                "{name}: no cue {text:?} at {start}..{end} (+{BASE}) within a frame: {cues:?}"
            );
        }
    }

    // ffprobe finds the subtitle rendition.
    let url = format!("http://127.0.0.1:{port}/hls/s1/index.m3u8");
    let out = std::process::Command::new("ffprobe")
        .args([
            "-v",
            "error",
            "-show_entries",
            "stream=codec_type,codec_name",
            "-of",
            "csv=p=0",
        ])
        .arg(&url)
        .output()
        .unwrap();
    let text = String::from_utf8_lossy(&out.stdout);
    assert!(
        out.status.success() && text.contains("webvtt,subtitle") && text.contains("h264,video"),
        "ffprobe on {url}: {text} {}",
        String::from_utf8_lossy(&out.stderr)
    );

    // DVB subtitles stay in the HLS TS segments and in HTTP-TS.
    let (_, pl) = wait_playlist(port, "/hls/s1/media.m3u8", 3, Duration::from_secs(10)).await;
    let seg = pl.segments.last().unwrap();
    let r = get(port, &format!("/hls/s1/{}", seg.uri), "gammity-e2e")
        .await
        .unwrap();
    let path = dir.path().join("segment.ts");
    std::fs::write(&path, &r.body).unwrap();
    let probe = ffprobe(&path);
    let streams: Vec<(String, String)> = probe.values().flat_map(|s| s.values().cloned()).collect();
    assert!(
        streams.contains(&("subtitle".into(), "dvb_subtitle".into()))
            && streams.contains(&("subtitle".into(), "dvb_teletext".into())),
        "HLS segment: {streams:?}"
    );
    let capture = play(&mut g, "s1", 600_000).await;
    let probe = ffprobe(&capture.path());
    let streams: Vec<(String, String)> = probe.values().flat_map(|s| s.values().cloned()).collect();
    assert!(
        streams.contains(&("subtitle".into(), "dvb_subtitle".into())),
        "HTTP-TS: {streams:?}"
    );
    let a = gammity_e2e::analyze::analyze(&capture.data);
    assert!(a.count(0x103) > 0, "DVB subtitle PID 0x103 passes through");

    // HLS-fMP4: the renditions are in the multivariant playlist, and a WebVTT segment's
    // MPEGTS is its segment's start on the CMAF timeline (the video fragment's decode time,
    // give or take the B-frame delay).
    let master = get(port, "/hlsf/s1/index.m3u8", "gammity-e2e")
        .await
        .unwrap();
    let master = String::from_utf8_lossy(&master.body).into_owned();
    assert!(
        master.contains("TYPE=SUBTITLES,GROUP-ID=\"subs\""),
        "{master}"
    );
    assert!(
        master.contains(",SUBTITLES=\"subs\"\nvideo.m3u8"),
        "{master}"
    );
    let (_, subs) = wait_playlist(port, "/hlsf/s1/sub0.m3u8", 2, Duration::from_secs(20)).await;
    let vtt_uri = &subs.segments.last().unwrap().uri;
    let sequence = vtt_uri
        .trim_start_matches("sub0/")
        .trim_end_matches(".vtt")
        .to_owned();
    let vtt = get(port, &format!("/hlsf/s1/{vtt_uri}"), "gammity-e2e")
        .await
        .unwrap();
    let vtt = String::from_utf8_lossy(&vtt.body).into_owned();
    let mpegts: i64 = vtt
        .lines()
        .nth(1)
        .and_then(|l| l.strip_prefix("X-TIMESTAMP-MAP=MPEGTS:"))
        .and_then(|l| l.split(',').next())
        .unwrap()
        .parse()
        .unwrap();
    let video = get(port, "/hlsf/s1/video.m3u8", "gammity-e2e")
        .await
        .unwrap();
    let video = String::from_utf8_lossy(&video.body).into_owned();
    let frag_uri = video
        .lines()
        .find(|l| l.ends_with(&format!("/{sequence}.m4s")))
        .unwrap_or_else(|| panic!("no video fragment {sequence}: {video}"));
    let frag = get(port, &format!("/hlsf/s1/{frag_uri}"), "gammity-e2e")
        .await
        .unwrap();
    let at = frag.body.windows(4).position(|w| w == b"tfdt").unwrap();
    let tfdt = i64::try_from(u64::from_be_bytes(
        frag.body[at + 8..at + 16].try_into().unwrap(),
    ))
    .unwrap();
    assert!(
        (mpegts - tfdt).abs() <= 3 * FRAME,
        "WebVTT MPEGTS {mpegts} vs video tfdt {tfdt}"
    );

    // DASH: text adaptation sets.
    let deadline = Instant::now() + Duration::from_secs(20);
    let mpd = loop {
        let r = get(port, "/dash/s1/manifest.mpd", "gammity-e2e")
            .await
            .unwrap();
        let text = String::from_utf8_lossy(&r.body).into_owned();
        if r.status == 200 && text.contains("contentType=\"text\"") {
            break text;
        }
        assert!(Instant::now() < deadline, "no text adaptation set: {text}");
        tokio::time::sleep(Duration::from_millis(500)).await;
    };
    assert!(mpd.contains("codecs=\"wvtt\""), "{mpd}");
    assert!(mpd.contains("lang=\"nl\""), "{mpd}");
    g.assert_alive();
}
