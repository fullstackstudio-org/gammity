//! ABR ladder end to end (task 13.9) with the real ffmpeg of this machine: stream `src`
//! (an ffmpeg-made test pattern) -> transcoder `t` with three renditions -> streams `hd`, `md`, `ld` with
//! `transcode` inputs, each with a low-latency HLS output and a DASH output; `hd` lists the
//! other two as `variants`.
//!
//! For `GAMMITY_ABR_E2E_SECS` seconds (default 30; the acceptance run uses 300) the media
//! playlists of the three renditions must show the same segments: equal media sequence
//! numbers, `EXTINF` durations and program date times, and the same segment of every
//! rendition must start at the same PTS. Then `ffprobe` must find the three video variants in
//! the multivariant playlist and in the manifest, and `ffmpeg -i master.m3u8 -map 0 -c copy`
//! must read all of them. Skipped when there is no ffmpeg with libx264 or no ffprobe.

#![allow(clippy::unwrap_used, clippy::expect_used)]

mod common;

use std::collections::BTreeMap;
use std::time::{Duration, Instant};

use axum::http::StatusCode;
use common::Server;

fn has_tools() -> bool {
    let x264 = std::process::Command::new("ffmpeg")
        .args(["-hide_banner", "-encoders"])
        .output()
        .is_ok_and(|o| {
            o.status.success() && String::from_utf8_lossy(&o.stdout).contains("libx264")
        });
    let probe = std::process::Command::new("ffprobe")
        .arg("-version")
        .output()
        .is_ok_and(|o| o.status.success());
    x264 && probe
}

/// A source file of `secs` seconds (H.264 + AAC test pattern) made with ffmpeg: long enough
/// that the file input does not loop during the test (a looping file restarts its timestamps,
/// which the transcoder's feeder turns into one timeline in its own task).
fn source(dir: &std::path::Path, secs: u64) -> String {
    let path = dir.join("source.ts");
    run(std::process::Command::new("ffmpeg").args([
        "-v",
        "error",
        "-y",
        "-f",
        "lavfi",
        "-i",
        &format!("testsrc2=size=640x360:rate=25:duration={secs}"),
        "-f",
        "lavfi",
        "-i",
        &format!("sine=frequency=440:sample_rate=48000:duration={secs}"),
        "-c:v",
        "libx264",
        "-preset",
        "ultrafast",
        "-g",
        "50",
        "-c:a",
        "aac",
        "-f",
        "mpegts",
        path.to_str().unwrap(),
    ]));
    path.display().to_string()
}

fn has_dash_demuxer() -> bool {
    std::process::Command::new("ffmpeg")
        .args(["-hide_banner", "-demuxers"])
        .output()
        .is_ok_and(|o| {
            String::from_utf8_lossy(&o.stdout)
                .lines()
                .any(|l| l.split_whitespace().nth(1) == Some("dash"))
        })
}

fn config(fixture: &str) -> String {
    let rendition = |id: &str, variants: &str| {
        format!(
            r#"{{ "id": "{id}",
                 "inputs": [{{ "type": "transcode", "id": "tc", "transcoder": "t", "rendition": "{id}" }}],
                 "outputs": [
                   {{ "type": "hls", "id": "hls", "segment_s": 2, "window": 6,
                      "low_latency": {{ "part_ms": 500 }} {variants} }},
                   {{ "type": "dash", "id": "dash", "segment_s": 2, "window": 6 {variants} }}
                 ] }}"#
        )
    };
    let ladder = r#", "variants": ["md", "ld"]"#;
    format!(
        r#"{{ "version": 1,
          "transcoders": [{{
            "id": "t", "source": "src", "hw": "none", "gop_s": 2,
            "renditions": [
              {{ "id": "hd", "video": {{ "codec": "h264", "height": 360, "bitrate_kbps": 900, "preset": "ultrafast" }} }},
              {{ "id": "md", "video": {{ "codec": "h264", "height": 270, "bitrate_kbps": 500, "preset": "ultrafast" }} }},
              {{ "id": "ld", "video": {{ "codec": "h264", "height": 180, "bitrate_kbps": 250, "preset": "ultrafast" }} }}
            ]
          }}],
          "streams": [
            {{ "id": "src", "inputs": [{{ "type": "file", "id": "f", "path": "{fixture}", "loop": true }}],
               "outputs": [{{ "type": "http_ts", "id": "http" }}] }},
            {hd}, {md}, {ld}
          ] }}"#,
        hd = rendition("hd", ladder),
        md = rendition("md", ""),
        ld = rendition("ld", ""),
    )
}

/// What a low-latency media playlist says about its complete segments.
#[derive(Debug)]
struct Media {
    first: u64,
    /// The program date time of the first listed segment.
    date: String,
    /// `sequence -> EXTINF`.
    durations: BTreeMap<u64, String>,
}

fn media(text: &str) -> Media {
    let first: u64 = text
        .lines()
        .find_map(|l| l.strip_prefix("#EXT-X-MEDIA-SEQUENCE:"))
        .expect("media sequence")
        .parse()
        .unwrap();
    let date = text
        .lines()
        .find_map(|l| l.strip_prefix("#EXT-X-PROGRAM-DATE-TIME:"))
        .unwrap_or_default()
        .to_owned();
    let durations = text
        .lines()
        .filter(|l| l.starts_with("#EXTINF:"))
        .enumerate()
        .map(|(i, l)| (first + i as u64, l.to_owned()))
        .collect();
    Media {
        first,
        date,
        durations,
    }
}

/// The PTS of the first video PES of a TS segment.
fn first_video_pts(ts: &[u8]) -> Option<u64> {
    for p in ts.chunks(188) {
        if p.len() < 188 || p[0] != 0x47 || p[1] & 0x40 == 0 {
            continue;
        }
        let afc = (p[3] >> 4) & 3;
        let at = if afc & 2 != 0 { 5 + p[4] as usize } else { 4 };
        if at + 14 > 188 || p[at..at + 3] != [0, 0, 1] || p[at + 3] & 0xF0 != 0xE0 {
            continue;
        }
        if p[at + 7] & 0x80 == 0 {
            continue;
        }
        let q = &p[at + 9..at + 14];
        return Some(
            (u64::from(q[0] & 0x0E) << 29)
                | (u64::from(q[1]) << 22)
                | (u64::from(q[2] & 0xFE) << 14)
                | (u64::from(q[3]) << 7)
                | u64::from(q[4] >> 1),
        );
    }
    None
}

async fn fetch(url: &str) -> Vec<u8> {
    let out = tokio::process::Command::new("curl")
        .args(["-sf", "--max-time", "10", url])
        .output()
        .await
        .unwrap();
    assert!(out.status.success(), "GET {url} failed");
    out.stdout
}

async fn text(server: &Server, path: &str) -> String {
    let r = server.get(path).await;
    assert_eq!(r.status, StatusCode::OK, "{path}: {}", r.text);
    r.text
}

/// Runs `cmd` and returns its stdout; panics with stderr when it fails.
fn run(cmd: &mut std::process::Command) -> String {
    let out = cmd.output().unwrap();
    assert!(
        out.status.success(),
        "{cmd:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).into_owned()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_three_rendition_ladder_is_aligned_and_plays() {
    if !has_tools() {
        eprintln!("skipped: no ffmpeg with libx264 or no ffprobe");
        return;
    }
    let secs: u64 = std::env::var("GAMMITY_ABR_E2E_SECS")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(30);
    let dir = std::env::temp_dir().join(format!("gammity-abr-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let fixture = source(&dir, secs + 240);
    let server = Server::start("abr-ladder", &config(&fixture)).await;
    let base = format!("http://{}", server.addr);

    // The first start runs the capability probe; then the ladder needs a few segments.
    let deadline = Instant::now() + Duration::from_secs(180);
    loop {
        let r = server.get("/hls/hd/index.m3u8").await;
        if r.status == StatusCode::OK
            && r.text.contains("v/md/media.m3u8")
            && r.text.contains("v/ld/media.m3u8")
        {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "the ladder is not complete: {} {}",
            r.status,
            r.text
        );
        tokio::time::sleep(Duration::from_millis(500)).await;
    }

    let paths = [
        "/hls/hd/media.m3u8",
        "/hls/hd/v/md/media.m3u8",
        "/hls/hd/v/ld/media.m3u8",
    ];
    let until = Instant::now() + Duration::from_secs(secs);
    let (mut compared, mut dated, mut probed) = (0_usize, 0_usize, 0_usize);
    loop {
        let mut lists = Vec::new();
        let mut texts = Vec::new();
        for p in paths {
            let t = text(&server, p).await;
            lists.push(media(&t));
            texts.push(t);
        }
        let own = &lists[0];
        for (path, other) in paths.iter().zip(&lists).skip(1) {
            for (seq, inf) in &other.durations {
                if let Some(mine) = own.durations.get(seq) {
                    assert_eq!(
                        mine, inf,
                        "{path}: segment {seq}\n{}\n{}",
                        texts[0], texts[1]
                    );
                    compared += 1;
                }
            }
            if other.first == own.first {
                assert_eq!(other.date, own.date, "{path}: program date time");
                dated += 1;
            }
        }
        // The newest segment that all three list starts at the same PTS everywhere.
        let common = own
            .durations
            .keys()
            .rev()
            .find(|s| lists.iter().all(|l| l.durations.contains_key(s)))
            .copied();
        if let Some(seq) = common {
            let mut starts = Vec::new();
            for p in paths {
                let dir = p.trim_end_matches("media.m3u8");
                starts.push(first_video_pts(
                    &fetch(&format!("{base}{dir}{seq}.ts")).await,
                ));
            }
            assert!(starts[0].is_some(), "no video in segment {seq}");
            assert!(
                starts.iter().all(|s| *s == starts[0]),
                "segment {seq}: {starts:?}"
            );
            probed += 1;
        }
        if Instant::now() >= until {
            break;
        }
        tokio::time::sleep(Duration::from_secs(3)).await;
    }
    eprintln!("compared {compared} durations, {dated} dates, {probed} segment starts");
    // Measured over a window past the start, the variants are listed from high to low.
    let master = text(&server, "/hls/hd/index.m3u8").await;
    eprintln!("{master}");
    let order: Vec<&str> = master.lines().filter(|l| !l.starts_with('#')).collect();
    assert_eq!(
        order,
        ["media.m3u8", "v/md/media.m3u8", "v/ld/media.m3u8"],
        "{master}"
    );
    assert_eq!(master.matches("CODECS=\"avc1.").count(), 3, "{master}");
    assert!(compared >= 10 && probed >= 2, "{compared} {probed}");

    // ffprobe finds the three video variants in the playlist and in the manifest (when this
    // ffmpeg build has the DASH demuxer).
    let mut urls = vec![format!("{base}/hls/hd/index.m3u8")];
    if has_dash_demuxer() {
        urls.push(format!("{base}/dash/hd/manifest.mpd"));
    } else {
        eprintln!("manifest not probed: this ffmpeg has no dash demuxer");
    }
    for url in urls {
        let out = run(std::process::Command::new("ffprobe").args([
            "-v",
            "error",
            "-show_entries",
            "stream=codec_type,height",
            "-of",
            "csv=p=0",
            &url,
        ]));
        let mut heights: Vec<&str> = out
            .lines()
            .filter(|l| l.starts_with("video"))
            .map(|l| l.trim_start_matches("video,"))
            .collect();
        heights.sort_unstable();
        heights.dedup();
        assert_eq!(heights, ["180", "270", "360"], "{url}: {out}");
    }
    // ffmpeg reads every variant of the playlist.
    let copy = dir.join("copy.ts");
    run(std::process::Command::new("ffmpeg").args([
        "-v",
        "error",
        "-y",
        "-i",
        &format!("{base}/hls/hd/index.m3u8"),
        "-map",
        "0",
        "-c",
        "copy",
        "-t",
        "6",
        copy.to_str().unwrap(),
    ]));
    let streams = run(std::process::Command::new("ffprobe").args([
        "-v",
        "error",
        "-show_entries",
        "stream=codec_type",
        "-of",
        "csv=p=0",
        copy.to_str().unwrap(),
    ]));
    assert!(
        streams.lines().filter(|l| *l == "video").count() >= 3,
        "{streams}"
    );
    let _ = std::fs::remove_dir_all(&dir);
}
