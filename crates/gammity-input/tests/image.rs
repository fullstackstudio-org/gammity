//! Image input: `ffmpeg` renders a loop once, gammity plays it with a continuous clock.
//!
//! Needs `ffmpeg` (and `ffprobe` for the probe test); without them the tests are skipped,
//! unless `E2E_REQUIRE` names the tool (or `all`).

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::needless_pass_by_value
)]

mod common;

use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, Instant};

use common::{collect, registry, subscribe, wait_running};
use gammity_config::model::ImageInput;
use gammity_core::analyzer::{Analyzer, AnalyzerHandle};
use gammity_input::{ImageFactory, find_ffmpeg};
use gammity_ts::packet::{TS_PACKET_SIZE, TsPacket};
use gammity_ts::pcr::PCR_HZ;
use gammity_ts::pes::PesHeader;

fn tool_present(name: &str) -> bool {
    let found = Command::new(name)
        .arg("-version")
        .output()
        .is_ok_and(|o| o.status.success());
    if found {
        return true;
    }
    let required = std::env::var("E2E_REQUIRE").unwrap_or_default();
    assert!(
        !required
            .split(',')
            .map(str::trim)
            .any(|r| r == "all" || r == name),
        "required tool {name:?} is not available (E2E_REQUIRE={required})"
    );
    eprintln!("SKIPPED: {name} is not available on this machine");
    false
}

fn temp_dir(tag: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("gammity-image-{tag}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

/// A small test card made by ffmpeg itself.
fn make_png(dir: &Path) -> PathBuf {
    let path = dir.join("slate.png");
    let status = Command::new("ffmpeg")
        .args(["-nostdin", "-loglevel", "error", "-y", "-f", "lavfi", "-i"])
        .arg("testsrc=size=320x240:rate=1")
        .args(["-frames:v", "1"])
        .arg(&path)
        .status()
        .unwrap();
    assert!(status.success());
    path
}

fn image_input(path: &Path, extra: serde_json::Value) -> ImageInput {
    let mut v = serde_json::json!({
        "id": "slate", "path": path.display().to_string(), "width": 320, "height": 240,
    });
    for (k, val) in extra.as_object().into_iter().flatten() {
        v[k] = val.clone();
    }
    serde_json::from_value(v).unwrap()
}

/// Checks that the PTS of every PES PID and the PCR only move forward, in steps that look like
/// frames (no jump back at the wraps).
fn assert_continuous_timeline(data: &[u8]) {
    let mut last_pts: Vec<(u16, u64)> = Vec::new();
    let mut last_pcr: Option<u64> = None;
    for raw in data.as_chunks::<TS_PACKET_SIZE>().0 {
        let p = TsPacket::new(raw);
        assert!(!p.discontinuity(), "no discontinuity flag anywhere");
        if let Some(pcr) = p.pcr() {
            let now = pcr.to_27mhz();
            if let Some(prev) = last_pcr {
                assert!(now > prev, "PCR went back: {prev} -> {now}");
                assert!(now - prev < PCR_HZ / 10, "PCR gap of {} ticks", now - prev);
            }
            last_pcr = Some(now);
        }
        if !p.pusi() {
            continue;
        }
        let Some(h) = p.payload().and_then(|pl| PesHeader::parse(pl).ok()) else {
            continue;
        };
        let Some(pts) = h.pts else { continue };
        match last_pts.iter_mut().find(|(pid, _)| *pid == p.pid()) {
            Some((_, prev)) => {
                assert!(
                    pts > *prev,
                    "PTS of {:#x} went back: {prev} -> {pts}",
                    p.pid()
                );
                assert!(pts - *prev <= 90_000 / 5, "PTS gap on {:#x}", p.pid());
                *prev = pts;
            }
            None => last_pts.push((p.pid(), pts)),
        }
    }
    assert!(last_pcr.is_some(), "the stream has a PCR");
    assert!(
        last_pts.len() >= 2,
        "video and audio are present: {last_pts:?}"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn loop_plays_in_real_time_with_a_continuous_clock_and_counters() {
    if !tool_present("ffmpeg") {
        return;
    }
    let dir = temp_dir("loop");
    let png = make_png(&dir);
    let factory = ImageFactory::new(
        &image_input(&png, serde_json::json!({ "text": "No signal" })),
        None,
    )
    .unwrap();
    let stats = factory.stats();
    let registry = registry();
    let mut sub = subscribe(&registry, factory);
    // The render takes a moment; the clock starts when the source runs.
    tokio::time::timeout(Duration::from_secs(30), wait_running(&sub))
        .await
        .ok();
    let started = Instant::now();
    // 7.5 s: two wraps of the 3 s loop.
    let mut data = Vec::new();
    while started.elapsed() < Duration::from_millis(7500) {
        let (chunk, _, _) = collect(&mut sub, 1, Duration::from_secs(5)).await;
        assert!(!chunk.is_empty(), "the image source stalled");
        data.extend_from_slice(&chunk);
    }
    assert_eq!(stats.renders.get(), 1, "rendered once");
    assert!(stats.loops.get() >= 2, "looped: {}", stats.loops.get());

    assert_continuous_timeline(&data);
    let handle = AnalyzerHandle::new();
    let mut analyzer = Analyzer::new(handle.clone());
    analyzer.feed(&data, tokio::time::Instant::now());
    let snapshot = handle.snapshot();
    assert_eq!(snapshot.cc_errors, 0, "{snapshot:?}");
    assert_eq!(snapshot.pcr_discontinuities, 0);
    assert_eq!(
        snapshot.pcr_repetition_errors, 0,
        "PCR interval stays within 40 ms"
    );
    assert_eq!(snapshot.pes_start_errors, 0);

    // Real time: the PCR span of what arrived matches the wall clock.
    let pcrs: Vec<u64> = data
        .as_chunks::<TS_PACKET_SIZE>()
        .0
        .iter()
        .filter_map(|raw| TsPacket::new(raw).pcr().map(|p| p.to_27mhz()))
        .collect();
    let span = Duration::from_secs_f64((pcrs.last().unwrap() - pcrs[0]) as f64 / PCR_HZ as f64);
    let wall = started.elapsed();
    assert!(
        span.abs_diff(wall) < Duration::from_millis(700),
        "PCR span {span:?} vs wall clock {wall:?}"
    );
    // Low bitrate: well under 1 Mbit/s for a 320x240 slate with silent audio.
    let bps = data.len() as f64 * 8.0 / wall.as_secs_f64();
    assert!(bps < 1_000_000.0, "{bps} bit/s");
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test(flavor = "multi_thread")]
async fn ffprobe_recognises_video_and_silent_audio() {
    if !tool_present("ffmpeg") || !tool_present("ffprobe") {
        return;
    }
    let dir = temp_dir("probe");
    let png = make_png(&dir);
    for codec in ["mp2", "aac"] {
        let factory = ImageFactory::new(
            &image_input(&png, serde_json::json!({ "audio_codec": codec })),
            None,
        )
        .unwrap();
        let registry = registry();
        let mut sub = subscribe(&registry, factory);
        tokio::time::timeout(Duration::from_secs(30), wait_running(&sub))
            .await
            .ok();
        let mut data = Vec::new();
        let started = Instant::now();
        while started.elapsed() < Duration::from_millis(4000) {
            let (chunk, _, _) = collect(&mut sub, 1, Duration::from_secs(5)).await;
            data.extend_from_slice(&chunk);
        }
        let ts = dir.join(format!("out-{codec}.ts"));
        std::fs::write(&ts, &data).unwrap();
        let out = Command::new("ffprobe")
            .args([
                "-v",
                "error",
                "-show_entries",
                "stream=codec_name,width,height",
            ])
            .args(["-of", "json"])
            .arg(&ts)
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
        let probe: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
        let streams = probe["streams"].as_array().unwrap();
        let names: Vec<&str> = streams
            .iter()
            .filter_map(|s| s["codec_name"].as_str())
            .collect();
        assert!(names.contains(&"h264"), "{probe}");
        assert!(names.contains(&codec), "{probe}");
        let video = streams.iter().find(|s| s["codec_name"] == "h264").unwrap();
        assert_eq!(video["width"], 320);
        assert_eq!(video["height"], 240);
        // The whole capture decodes without errors across the wrap.
        let decode = Command::new("ffmpeg")
            .args(["-nostdin", "-v", "error", "-i"])
            .arg(&ts)
            .args(["-f", "null", "-"])
            .output()
            .unwrap();
        assert!(decode.status.success());
        let errors = String::from_utf8_lossy(&decode.stderr);
        assert!(
            !errors.contains("non monotonically") && !errors.contains("Non-monotonous"),
            "{errors}"
        );
    }
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn a_picture_that_is_not_png_or_jpeg_fails_the_source() {
    let dir = temp_dir("bad");
    let bad = dir.join("bad.png");
    std::fs::write(&bad, b"GIF89a not really").unwrap();
    let factory = ImageFactory::new(&image_input(&bad, serde_json::json!({})), None).unwrap();
    let registry = registry();
    let sub = subscribe(&registry, factory);
    let mut status = sub.status();
    let reason = tokio::time::timeout(Duration::from_secs(10), async {
        loop {
            if let gammity_core::SourceStatus::Failed { reason } = &*status.borrow_and_update() {
                return reason.clone();
            }
            status.changed().await.unwrap();
        }
    })
    .await
    .unwrap();
    // Without ffmpeg the source says so first; with it, the picture check speaks.
    if find_ffmpeg(None).is_some() {
        assert!(reason.contains("not a PNG or JPEG"), "{reason}");
    } else {
        assert!(reason.starts_with("unavailable:"), "{reason}");
    }
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn without_ffmpeg_the_source_is_unavailable() {
    let dir = temp_dir("noffmpeg");
    let png = dir.join("p.png");
    std::fs::write(&png, b"\x89PNG\r\n\x1a\n").unwrap();
    let factory = ImageFactory::new(
        &image_input(&png, serde_json::json!({})),
        Some("/nonexistent/ffmpeg"),
    )
    .unwrap();
    let registry = registry();
    let sub = subscribe(&registry, factory);
    let mut status = sub.status();
    let reason = tokio::time::timeout(Duration::from_secs(10), async {
        loop {
            if let gammity_core::SourceStatus::Failed { reason } = &*status.borrow_and_update() {
                return reason.clone();
            }
            status.changed().await.unwrap();
        }
    })
    .await
    .unwrap();
    assert!(reason.starts_with("unavailable: ffmpeg"), "{reason}");
    let _ = std::fs::remove_dir_all(&dir);
}
