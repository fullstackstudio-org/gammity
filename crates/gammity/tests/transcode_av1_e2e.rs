//! AV1 end to end with the real ffmpeg of this machine: stream `src` (an H.264 test pattern) ->
//! transcoder `t` with two software AV1 renditions (8 bit, and 10 bit) -> streams `av` and
//! `av10` with `transcode` inputs, each with an HLS fMP4 output, an HLS TS output and a DASH
//! output.
//!
//! Checks: the rendition's transport stream is AOM AV1 (the `AV01` registration and the AV1
//! video descriptor in the PMT, `stream_id` 0xBD, start codes); the TS segments start with a
//! key frame; the fMP4 init segment has `av01` + `av1C`; the multivariant playlist and the
//! manifest carry `av01.0.xxM.08` / `.10`; ffprobe reads AV1 with the size, profile and pixel
//! format of the configuration from the HLS fMP4 playlist (and the DASH manifest when the
//! build has the dash demuxer). Skipped when ffmpeg has neither libsvtav1 nor libaom-av1, or
//! when there is no ffprobe.

#![allow(clippy::unwrap_used, clippy::expect_used)]

mod common;

use std::time::{Duration, Instant};

use axum::http::StatusCode;
use common::Server;
use gammity_ts::packet::TS_PACKET_SIZE;
use gammity_ts::{KeyframeScanner, Pmt, SectionAssembler, TsPacket, VideoCodec};

fn tool_output(program: &str, args: &[&str]) -> Option<String> {
    let out = std::process::Command::new(program)
        .args(args)
        .output()
        .ok()?;
    out.status
        .success()
        .then(|| String::from_utf8_lossy(&out.stdout).into_owned())
}

/// The AV1 encoder gammity will use, or `None` to skip.
fn av1_encoder() -> Option<&'static str> {
    tool_output("ffprobe", &["-version"])?;
    let encoders = tool_output("ffmpeg", &["-hide_banner", "-encoders"])?;
    let has = |name: &str| {
        encoders
            .lines()
            .any(|l| l.split_whitespace().nth(1) == Some(name))
    };
    if !has("libx264") {
        return None;
    }
    ["libsvtav1", "libaom-av1"].into_iter().find(|e| has(e))
}

fn has_dash_demuxer() -> bool {
    tool_output("ffmpeg", &["-hide_banner", "-demuxers"]).is_some_and(|o| {
        o.lines()
            .any(|l| l.split_whitespace().nth(1) == Some("dash"))
    })
}

/// An H.264 + AAC source of `secs` seconds.
fn source(dir: &std::path::Path, secs: u64) -> String {
    let path = dir.join("source.ts");
    let status = std::process::Command::new("ffmpeg")
        .args([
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
        ])
        .status()
        .unwrap();
    assert!(status.success());
    path.display().to_string()
}

fn config(fixture: &str) -> String {
    let stream = |id: &str| {
        format!(
            r#"{{ "id": "{id}",
                 "inputs": [{{ "type": "transcode", "id": "tc", "transcoder": "t", "rendition": "{id}" }}],
                 "outputs": [
                   {{ "type": "hls", "id": "hls", "segment_s": 2, "window": 6, "container": "fmp4" }},
                   {{ "type": "hls", "id": "hlsts", "segment_s": 2, "window": 6, "path": "/hlsts/{id}" }},
                   {{ "type": "dash", "id": "dash", "segment_s": 2, "window": 6 }},
                   {{ "type": "http_ts", "id": "http" }}
                 ] }}"#
        )
    };
    format!(
        r#"{{ "version": 1,
          "transcoders": [{{
            "id": "t", "source": "src", "hw": "none", "gop_s": 2,
            "renditions": [
              {{ "id": "av", "video": {{ "codec": "av1", "width": 320, "height": 180, "bitrate_kbps": 300, "preset": "12" }} }},
              {{ "id": "av10", "video": {{ "codec": "av1", "width": 320, "height": 180, "rc": "crf", "crf": 40, "pix_fmt": "yuv420p10le", "preset": "12" }} }}
            ]
          }}],
          "streams": [
            {{ "id": "src", "inputs": [{{ "type": "file", "id": "f", "path": "{fixture}", "loop": true }}],
               "outputs": [{{ "type": "http_ts", "id": "http" }}] }},
            {av}, {av10}
          ] }}"#,
        av = stream("av"),
        av10 = stream("av10"),
    )
}

async fn text(server: &Server, path: &str) -> String {
    let r = server.get(path).await;
    assert_eq!(r.status, StatusCode::OK, "{path}: {}", r.text);
    r.text
}

async fn bytes(base: &str, path: &str) -> Vec<u8> {
    let out = tokio::process::Command::new("curl")
        .args(["-sf", "--max-time", "10", &format!("{base}{path}")])
        .output()
        .await
        .unwrap();
    assert!(out.status.success(), "GET {path} failed");
    out.stdout
}

/// The PMT entry of the video and the PES headers' stream ids of its PID in `ts`.
fn pmt_and_stream_ids(ts: &[u8]) -> (Option<gammity_ts::PmtStream>, Vec<u8>) {
    let mut pmt_pids = Vec::new();
    let mut pat = SectionAssembler::new();
    let mut pmt = SectionAssembler::new();
    let mut video = None;
    let mut ids = Vec::new();
    for raw in ts.as_chunks::<TS_PACKET_SIZE>().0 {
        let p = TsPacket::new(raw);
        if !p.has_sync() {
            continue;
        }
        if p.pid() == 0 {
            pat.push(&p, |s| {
                if let Ok(pat) = gammity_ts::Pat::parse(s) {
                    pmt_pids = pat.programs().map(|e| e.pid).collect();
                }
            });
        } else if pmt_pids.contains(&p.pid()) {
            pmt.push(&p, |s| {
                if let Ok(pmt) = Pmt::parse(s) {
                    video = pmt.streams.first().cloned();
                }
            });
        } else if video
            .as_ref()
            .is_some_and(|v: &gammity_ts::PmtStream| v.pid == p.pid())
            && p.pusi()
            && let Some(payload) = p.payload()
            && payload.len() > 3
        {
            ids.push(payload[3]);
        }
    }
    (video, ids)
}

/// `key=value` lines of `ffprobe -show_streams` for the first video stream of `url`.
fn probe(url: &str) -> Vec<(String, String)> {
    let out = tool_output(
        "ffprobe",
        &[
            "-v",
            "error",
            "-select_streams",
            "v:0",
            "-show_entries",
            "stream=codec_name,profile,width,height,pix_fmt",
            "-of",
            "default=noprint_wrappers=1",
            url,
        ],
    )
    .unwrap_or_default();
    out.lines()
        .filter_map(|l| l.split_once('='))
        .map(|(k, v)| (k.to_owned(), v.to_owned()))
        .collect()
}

fn field<'a>(probe: &'a [(String, String)], key: &str) -> &'a str {
    probe
        .iter()
        .find(|(k, _)| k == key)
        .map_or("", |(_, v)| v.as_str())
}

#[tokio::test(flavor = "multi_thread")]
async fn av1_renditions_reach_ts_hls_and_dash() {
    let Some(encoder) = av1_encoder() else {
        eprintln!("skipped: needs ffmpeg with libx264 and libsvtav1 or libaom-av1, and ffprobe");
        return;
    };
    eprintln!("AV1 encoder: {encoder}");
    let dir = std::env::temp_dir().join(format!("gammity-av1-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let fixture = source(&dir, 120);
    let server = Server::start("transcode-av1", &config(&fixture)).await;
    let base = format!("http://{}", server.addr);

    // Wait for the fMP4 playlists of both renditions.
    let deadline = Instant::now() + Duration::from_secs(90);
    for id in ["av", "av10"] {
        loop {
            let r = server.get(&format!("/hls/{id}/index.m3u8")).await;
            if r.status == StatusCode::OK && r.text.contains("CODECS=") {
                break;
            }
            assert!(
                Instant::now() < deadline,
                "no fMP4 playlist for {id}: {} {}\n{}",
                r.status,
                r.text,
                server.get("/api/v1/transcoders/t").await.text
            );
            tokio::time::sleep(Duration::from_millis(500)).await;
        }
    }

    for (id, depth, pix_fmt) in [("av", "08", "yuv420p"), ("av10", "10", "yuv420p10le")] {
        // The multivariant playlist and the manifest name AV1 with its bit depth.
        let master = text(&server, &format!("/hls/{id}/index.m3u8")).await;
        let codec = master
            .split("CODECS=\"")
            .nth(1)
            .and_then(|r| r.split(['"', ',']).next())
            .unwrap()
            .to_owned();
        assert!(
            codec.starts_with("av01.0.") && codec.ends_with(&format!("M.{depth}")),
            "{id}: {codec}\n{master}"
        );
        let mpd = text(&server, &format!("/dash/{id}/manifest.mpd")).await;
        assert!(mpd.contains(&format!("codecs=\"{codec}\"")), "{id}: {mpd}");

        // The init segment of the video track: av01 with av1C.
        let track = master
            .lines()
            .find(|l| !l.starts_with('#') && l.ends_with(".m3u8"))
            .unwrap()
            .split('?')
            .next()
            .unwrap()
            .trim_end_matches(".m3u8")
            .to_owned();
        let media = text(&server, &format!("/hls/{id}/{track}.m3u8")).await;
        let map = media
            .split("#EXT-X-MAP:URI=\"")
            .nth(1)
            .and_then(|r| r.split(['"', '?']).next())
            .unwrap_or_else(|| panic!("{id}: no EXT-X-MAP\n{media}"))
            .to_owned();
        let init = bytes(&base, &format!("/hls/{id}/{map}")).await;
        let has = |b: &[u8]| init.windows(4).any(|w| w == b);
        assert!(
            has(b"av01") && has(b"av1C"),
            "{id}: no av01/av1C in the init segment"
        );

        // The rendition's transport stream is AOM AV1.
        // A few seconds of the play endpoint (curl undoes any chunked encoding).
        let out = tokio::process::Command::new("curl")
            .args(["-s", "--max-time", "4", &format!("{base}/play/{id}")])
            .output()
            .await
            .unwrap();
        let body = out.stdout;
        let sync = (0..TS_PACKET_SIZE)
            .find(|&o| body.get(o) == Some(&0x47) && body.get(o + TS_PACKET_SIZE) == Some(&0x47))
            .unwrap_or_else(|| {
                panic!(
                    "{id}: no transport stream from /play ({} bytes)",
                    body.len()
                )
            });
        let (video, ids) = pmt_and_stream_ids(&body[sync..]);
        let video = video.expect("a PMT");
        assert!(video.is_av1(), "{id}: {video:?}");
        assert!(
            video
                .descriptors
                .iter()
                .any(|d| d.tag == gammity_ts::av1::VIDEO_DESCRIPTOR_TAG),
            "{id}: no AV1 video descriptor"
        );
        assert!(
            !ids.is_empty() && ids.iter().all(|&s| s == 0xBD),
            "{id}: {ids:?}"
        );

        // The TS segments of the HLS output start with a key frame.
        let media = text(&server, &format!("/hlsts/{id}/index.m3u8")).await;
        let segment = media
            .lines()
            .rfind(|l| l.ends_with(".ts") || l.contains(".ts?"))
            .unwrap()
            .split('?')
            .next()
            .unwrap()
            .to_owned();
        let seg = bytes(&base, &format!("/hlsts/{id}/{segment}")).await;
        let mut scanner = KeyframeScanner::new(VideoCodec::Av1);
        let first = seg
            .as_chunks::<TS_PACKET_SIZE>()
            .0
            .iter()
            .map(TsPacket::new)
            .filter(|p| p.pid() == video.pid)
            .find_map(|p| scanner.push(&p))
            .expect("a picture in the segment");
        assert!(first.keyframe && first.parameter_sets, "{id}: {first:?}");

        // ffprobe reads it from the fMP4 playlist (and the DASH manifest).
        let p = probe(&format!("{base}/hls/{id}/index.m3u8"));
        assert_eq!(field(&p, "codec_name"), "av1", "{id}: {p:?}");
        assert_eq!(field(&p, "width"), "320", "{id}: {p:?}");
        assert_eq!(field(&p, "height"), "180", "{id}: {p:?}");
        assert_eq!(field(&p, "profile"), "Main", "{id}: {p:?}");
        assert_eq!(field(&p, "pix_fmt"), pix_fmt, "{id}: {p:?}");
        if has_dash_demuxer() {
            let p = probe(&format!("{base}/dash/{id}/manifest.mpd"));
            assert_eq!(field(&p, "codec_name"), "av1", "{id} (DASH): {p:?}");
        }
    }
    let _ = std::fs::remove_dir_all(&dir);
}
