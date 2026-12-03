//! Copying one track type through a transcoder, with the real ffmpeg of this machine:
//!
//! - `ta`: the video is copied, the audio goes from MP2 to AAC (with an `extra_args` entry). The
//!   video packets of the rendition must be bit-exact those of the source.
//! - `tv`: the video is encoded (H.264, `extra_args: -bf 0` on a preset that would use
//!   B-frames), the audio is copied. The audio packets must be bit-exact those of the source,
//!   and the output must have no B-frames.
//!
//! The source file is shorter than a capture and loops, so every capture crosses the loop point
//! (a timestamp jump the transcoder folds): the copy must stay bit-exact across it.
//!
//! Needs ffmpeg with libx264 and ffprobe; skipped otherwise unless `E2E_REQUIRE` is `all` or
//! names `ffmpeg`.

#![allow(clippy::unwrap_used, clippy::expect_used)]

mod common;

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, Instant};

use common::Server;
use serde_json::Value;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;

fn tools_or_skip() -> bool {
    let x264 = Command::new("ffmpeg")
        .args(["-hide_banner", "-encoders"])
        .output()
        .is_ok_and(|o| {
            o.status.success() && String::from_utf8_lossy(&o.stdout).contains("libx264")
        });
    let probe = Command::new("ffprobe")
        .arg("-version")
        .output()
        .is_ok_and(|o| o.status.success());
    if x264 && probe {
        return true;
    }
    let required = std::env::var("E2E_REQUIRE").unwrap_or_default();
    assert!(
        !(required == "all" || required.split(',').any(|t| t == "ffmpeg")),
        "required tool ffmpeg (with libx264) and ffprobe is not available (E2E_REQUIRE={required})"
    );
    eprintln!("SKIPPED: ffmpeg with libx264 and ffprobe are not available");
    false
}

fn run(cmd: &mut Command) -> String {
    let out = cmd.output().expect("run a tool");
    assert!(
        out.status.success(),
        "{cmd:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).into_owned()
}

/// How long the source file plays before it loops: shorter than a capture.
const SOURCE_SECS: u32 = 6;

/// A source with MP2 audio (so the AAC transcode is visible) and B-frames in its video.
fn make_source(dir: &Path) -> String {
    let path = dir.join("source.ts");
    run(Command::new("ffmpeg").args([
        "-v",
        "error",
        "-y",
        "-f",
        "lavfi",
        "-i",
        &format!("testsrc2=size=320x180:rate=25:duration={SOURCE_SECS}"),
        "-f",
        "lavfi",
        "-i",
        &format!("sine=frequency=440:sample_rate=44100:duration={SOURCE_SECS}"),
        "-c:v",
        "libx264",
        "-preset",
        "medium",
        "-g",
        "50",
        "-c:a",
        "mp2",
        "-b:a",
        "128k",
        "-f",
        "mpegts",
        path.to_str().unwrap(),
    ]));
    path.display().to_string()
}

/// The packet hash of `ffmpeg -c copy -f framemd5` for one stream: one entry per packet.
///
/// A line is `stream, dts, pts, duration, size, hash`, optionally followed by side data
/// (`S=1, size, hash`, e.g. the PES stream id on the first packet of a PES). The packet hash is
/// the sixth column, not the last: the side data follows the PES packing, which the remux
/// legitimately changes.
fn packet_hashes(file: &Path, map: &str) -> Vec<String> {
    run(Command::new("ffmpeg").args([
        "-v",
        "error",
        "-i",
        file.to_str().unwrap(),
        "-map",
        map,
        "-c",
        "copy",
        "-f",
        "framemd5",
        "-",
    ]))
    .lines()
    .filter(|l| !l.starts_with('#') && !l.trim().is_empty())
    .map(|l| {
        l.split(',')
            .nth(5)
            .expect("a framemd5 hash column")
            .trim()
            .to_owned()
    })
    .collect()
}

fn probe(file: &Path, select: &str, entries: &str) -> Value {
    serde_json::from_str(&run(Command::new("ffprobe").args([
        "-v",
        "error",
        "-select_streams",
        select,
        "-show_entries",
        entries,
        "-of",
        "json",
        file.to_str().unwrap(),
    ])))
    .unwrap()
}

/// Reads `secs` seconds of `/play/<id>.ts` into a file, starting at the first packet boundary.
///
/// The request is HTTP/1.0 so the body is the plain TS: an HTTP/1.1 body is chunked, and the
/// chunk lines between the packets would make the demuxer resync and mangle PES packets.
async fn capture(server: &Server, id: &str, secs: u64, to: &Path) {
    let mut conn = TcpStream::connect(server.addr).await.unwrap();
    conn.write_all(format!("GET /play/{id}.ts HTTP/1.0\r\nHost: localhost\r\n\r\n").as_bytes())
        .await
        .unwrap();
    let mut raw = Vec::new();
    let deadline = Instant::now() + Duration::from_secs(secs);
    let mut chunk = vec![0u8; 64 * 1024];
    while Instant::now() < deadline {
        match tokio::time::timeout(Duration::from_secs(5), conn.read(&mut chunk)).await {
            Ok(Ok(n)) if n > 0 => raw.extend_from_slice(&chunk[..n]),
            _ => break,
        }
    }
    let head_end = raw
        .windows(4)
        .position(|w| w == b"\r\n\r\n")
        .expect("a response head")
        + 4;
    let head = String::from_utf8_lossy(&raw[..head_end]).to_ascii_lowercase();
    assert!(head.contains(" 200 "), "{head}");
    assert!(!head.contains("transfer-encoding"), "a framed body: {head}");
    let body = &raw[head_end..];
    let start = (0..body.len())
        .find(|&i| (0..4).all(|k| body.get(i + 188 * k) == Some(&0x47)))
        .expect("TS packets in the body");
    std::fs::write(to, &body[start..]).unwrap();
}

fn config(fixture: &str) -> String {
    format!(
        r#"{{ "version": 1,
          "transcoders": [
            {{ "id": "ta", "source": "src", "hw": "none",
               "renditions": [{{ "id": "a", "video": "copy",
                 "audio": {{ "codec": "aac", "bitrate_kbps": 64, "sample_rate": 48000,
                            "extra_args": ["-aac_coder", "fast"] }} }}] }},
            {{ "id": "tv", "source": "src", "hw": "none",
               "renditions": [{{ "id": "v",
                 "video": {{ "codec": "h264", "height": 90, "bitrate_kbps": 150, "preset": "medium",
                            "extra_args": ["-bf", "0"] }},
                 "audio": {{ "codec": "copy" }} }}] }}
          ],
          "streams": [
            {{ "id": "src", "inputs": [{{ "type": "file", "id": "f", "path": "{fixture}", "loop": true }}],
               "outputs": [{{ "type": "http_ts", "id": "http" }}] }},
            {{ "id": "outa", "inputs": [{{ "type": "transcode", "id": "tc", "transcoder": "ta", "rendition": "a" }}],
               "outputs": [{{ "type": "http_ts", "id": "http" }}] }},
            {{ "id": "outv", "inputs": [{{ "type": "transcode", "id": "tc", "transcoder": "tv", "rendition": "v" }}],
               "outputs": [{{ "type": "http_ts", "id": "http" }}] }}
          ] }}"#
    )
}

async fn wait_on_air(server: &Server, id: &str) {
    let deadline = Instant::now() + Duration::from_secs(120);
    loop {
        let row = server.row(id).await;
        if row["bitrate_bps"].as_u64().unwrap_or(0) > 0 {
            return;
        }
        assert!(Instant::now() < deadline, "{id} is not on air: {row}");
        tokio::time::sleep(Duration::from_millis(250)).await;
    }
}

fn temp_dir() -> PathBuf {
    let dir = std::env::temp_dir().join(format!("gammity-copy-e2e-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

/// The packets of `captured`, minus the first and last two (the capture starts and ends
/// anywhere), all appear in `source`.
fn assert_bit_exact(source: &[String], captured: &[String], what: &str) {
    assert!(
        captured.len() > 40,
        "{what}: only {} packets",
        captured.len()
    );
    let known: HashSet<&String> = source.iter().collect();
    let inner = &captured[2..captured.len() - 2];
    let wrong = inner.iter().filter(|h| !known.contains(h)).count();
    assert_eq!(
        wrong,
        0,
        "{what}: {wrong} of {} packets differ",
        inner.len()
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn one_track_type_is_copied_while_the_other_is_transcoded() {
    if !tools_or_skip() {
        return;
    }
    let dir = temp_dir();
    let source = make_source(&dir);
    let server = Server::start("tc-copy", &config(&source)).await;
    wait_on_air(&server, "outa").await;
    wait_on_air(&server, "outv").await;

    // The command the status shows has the copy and the operator's arguments, scoped.
    let ta = server.get("/api/v1/transcoders/ta").await.json()["data"].clone();
    let cmd: Vec<String> = ta["command"]
        .as_array()
        .unwrap()
        .iter()
        .map(|a| a.as_str().unwrap().to_owned())
        .collect();
    assert!(cmd.windows(2).any(|w| w == ["-c:v", "copy"]), "{cmd:?}");
    assert!(
        cmd.windows(2)
            .any(|w| w[0].starts_with("-aac_coder:a") && w[1] == "fast"),
        "{cmd:?}"
    );

    let cap_a = dir.join("a.ts");
    let cap_v = dir.join("v.ts");
    capture(&server, "outa", 8, &cap_a).await;
    capture(&server, "outv", 8, &cap_v).await;

    let src = Path::new(&source);
    // Video copy: bit-exact packets, and the audio is AAC at 48 kHz now.
    assert_bit_exact(
        &packet_hashes(src, "0:v:0"),
        &packet_hashes(&cap_a, "0:v:0"),
        "the copied video",
    );
    let audio = probe(&cap_a, "a:0", "stream=codec_name,sample_rate");
    assert_eq!(audio["streams"][0]["codec_name"], "aac", "{audio}");
    assert_eq!(audio["streams"][0]["sample_rate"], "48000", "{audio}");
    let video = probe(&cap_a, "v:0", "stream=codec_name,height");
    assert_eq!(video["streams"][0]["height"], 180, "{video}");

    // Audio copy: bit-exact packets (still MP2), and the video was encoded smaller without
    // B-frames although the preset and the source use them.
    assert_bit_exact(
        &packet_hashes(src, "0:a:0"),
        &packet_hashes(&cap_v, "0:a:0"),
        "the copied audio",
    );
    let audio = probe(&cap_v, "a:0", "stream=codec_name,sample_rate");
    assert_eq!(audio["streams"][0]["codec_name"], "mp2", "{audio}");
    let video = probe(&cap_v, "v:0", "stream=codec_name,height,has_b_frames");
    assert_eq!(video["streams"][0]["height"], 90, "{video}");
    assert_eq!(video["streams"][0]["has_b_frames"], 0, "{video}");
    let source_video = probe(src, "v:0", "stream=has_b_frames");
    assert!(
        source_video["streams"][0]["has_b_frames"].as_u64().unwrap() > 0,
        "the source should use B-frames: {source_video}"
    );

    drop(server);
    let _ = std::fs::remove_dir_all(&dir);
}
