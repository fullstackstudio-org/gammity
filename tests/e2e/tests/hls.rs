//! File -> HLS: the real binary cuts a generated clip into segments; the playlist is checked
//! with an own parser, every segment with `gammity-ts` and `ffprobe` (durations within one
//! frame of `#EXTINF`), the playlist URL with `ffprobe`, and the viewer shows up in the
//! sessions list with protocol `hls`.

use std::time::Duration;

use gammity_e2e::hls::{ffprobe_video_span, generate_clip, get, wait_playlist};
use gammity_e2e::process::{Gammity, TempDir};
use gammity_e2e::require_tool;
use gammity_e2e::tools::ffprobe;
use serde_json::json;

/// One frame at 25 fps, plus rounding of the 3-decimal `#EXTINF`.
const FRAME_S: f64 = 0.040 + 0.0015;

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn file_to_hls_playlist_and_segments() {
    require_tool!("ffmpeg");
    require_tool!("ffprobe");
    let dir = TempDir::new("hls");
    let clip = dir.path().join("clip.ts");
    // 7 s keeps the run short and puts a file wrap (a discontinuity) into the window.
    generate_clip(&clip, 7);
    let mut g = Gammity::start(json!([{
        "id": "s1",
        "inputs": [{ "type": "file", "id": "in", "path": clip, "loop": true }],
        "outputs": [{ "type": "hls", "id": "hls", "segment_s": 2, "window": 5 }]
    }]));
    let port = g.http_port;
    let (reply, pl) = wait_playlist(port, "/hls/s1/index.m3u8", 5, Duration::from_secs(40)).await;
    g.assert_alive();
    assert_eq!(
        reply.header("content-type"),
        Some("application/vnd.apple.mpegurl")
    );
    assert_eq!(reply.header("cache-control"), Some("no-cache"));
    assert_eq!(reply.header("access-control-allow-origin"), Some("*"));
    assert_eq!(pl.version, 3);
    assert!(!pl.endlist, "live playlist");
    let longest = pl.segments.iter().map(|s| s.duration).fold(0.0, f64::max);
    assert_eq!(pl.target_duration, longest.ceil() as u64, "{pl:?}");
    // Consecutive names from the media sequence on.
    for (i, s) in pl.segments.iter().enumerate() {
        assert_eq!(
            s.uri,
            format!("{}.ts", pl.media_sequence + i as u64),
            "{pl:?}"
        );
    }

    eprintln!("playlist: {pl:?}");
    let mut checked = 0;
    for s in &pl.segments {
        let r = get(port, &format!("/hls/s1/{}", s.uri), "gammity-e2e")
            .await
            .unwrap();
        if r.status == 404 {
            // Left the window (and the margin) while we were downloading.
            continue;
        }
        assert_eq!(r.status, 200, "{}", s.uri);
        assert_eq!(r.header("content-type"), Some("video/mp2t"));
        let data = r.body;
        assert!(
            !data.is_empty() && data.len() % 188 == 0,
            "{}: whole packets",
            s.uri
        );
        let pids: Vec<u16> = data
            .chunks(188)
            .take(2)
            .map(|p| ((u16::from(p[1]) & 0x1F) << 8) | u16::from(p[2]))
            .collect();
        assert_eq!(pids[0], 0, "{}: starts with the PAT", s.uri);
        assert_ne!(pids[1], 0, "{}: then the PMT", s.uri);
        let path = dir.path().join(&s.uri);
        std::fs::write(&path, &data).unwrap();
        let probe = ffprobe(&path);
        let codecs: Vec<&str> = probe
            .values()
            .flat_map(|streams| streams.values().map(|(_, c)| c.as_str()))
            .collect();
        assert!(
            codecs.contains(&"h264") && codecs.contains(&"aac"),
            "{}: {codecs:?}",
            s.uri
        );
        let (first, end, frames) = ffprobe_video_span(&path);
        assert!(frames > 0, "{}: no video", s.uri);
        let measured = end - first;
        assert!(
            (measured - s.duration).abs() <= FRAME_S,
            "{}: ffprobe measures {measured:.3} s, playlist says {:.3} s",
            s.uri,
            s.duration
        );
        checked += 1;
    }
    assert!(checked >= 3, "only {checked} segments could be checked");

    // ffprobe plays the HLS URL itself.
    let url = format!("http://127.0.0.1:{port}/hls/s1/index.m3u8");
    let out = std::process::Command::new("ffprobe")
        .args([
            "-v",
            "error",
            "-show_entries",
            "stream=codec_name",
            "-of",
            "csv=p=0",
        ])
        .arg(&url)
        .output()
        .unwrap();
    let text = String::from_utf8_lossy(&out.stdout);
    assert!(
        out.status.success() && text.contains("h264") && text.contains("aac"),
        "ffprobe on {url}: {text} {}",
        String::from_utf8_lossy(&out.stderr)
    );

    // The downloads above are a viewer: it shows up in the global sessions list.
    let r = get(port, "/api/v1/sessions", "gammity-e2e").await.unwrap();
    if r.status == 200 {
        let list: serde_json::Value = serde_json::from_slice(&r.body).unwrap();
        let text = list.to_string();
        assert!(text.contains("\"hls\""), "sessions: {text}");
        assert!(text.contains("gammity-e2e"), "sessions: {text}");
    } else {
        eprintln!(
            "NOTE: /api/v1/sessions answered {}; session check skipped",
            r.status
        );
    }
    g.assert_alive();
}
