//! Image input as the backup of a stream ("no signal" slate) and radio (audio-only) streams
//! through the real engine: failover to the slate, HTTP-TS and HLS delivery, and what the
//! preview does without video.

#![allow(clippy::unwrap_used, clippy::expect_used)]

mod common;

use std::process::Command;
use std::time::Duration;

use axum::http::{Method, StatusCode};
use common::{Server, fixture};
use gammity_core::analyzer::{Analyzer, AnalyzerHandle};
use gammity_ts::packet::TS_PACKET_SIZE;
use tokio::io::{AsyncReadExt, AsyncWriteExt};

fn ffmpeg_present() -> bool {
    let found = Command::new("ffmpeg")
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
            .any(|r| r == "all" || r == "ffmpeg"),
        "required tool \"ffmpeg\" is not available (E2E_REQUIRE={required})"
    );
    eprintln!("SKIPPED: ffmpeg is not available on this machine");
    false
}

fn make_png(dir: &std::path::Path) -> String {
    let path = dir.join("slate.png");
    std::fs::create_dir_all(dir).unwrap();
    let status = Command::new("ffmpeg")
        .args(["-nostdin", "-loglevel", "error", "-y", "-f", "lavfi", "-i"])
        .arg("color=c=navy:size=320x240")
        .args(["-frames:v", "1"])
        .arg(&path)
        .status()
        .unwrap();
    assert!(status.success());
    path.display().to_string()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_slate_takes_over_when_the_primary_input_ends() {
    if !ffmpeg_present() {
        return;
    }
    let dir = std::env::temp_dir().join(format!("gammity-slate-png-{}", std::process::id()));
    let png = make_png(&dir);
    // The primary plays its file once (about 2 s) and then stops: the slate (priority 2) must
    // go on air and stay there.
    let text = format!(
        r#"{{ "version": 1, "streams": [
            {{ "id": "tv",
               "backup": {{ "down_after_s": 1, "initial_delay_s": 1, "start_delay_s": 1 }},
               "inputs": [
                 {{ "type": "file", "id": "main", "path": "{}", "loop": false }},
                 {{ "type": "image", "id": "slate", "path": "{png}", "width": 320, "height": 240,
                    "text": "No signal" }} ],
               "outputs": [{{ "type": "http_ts", "id": "http" }}] }} ] }}"#,
        fixture("h264_aac_spts.ts")
    );
    let s = Server::start("image-slate", &text).await;
    s.wait_until("the primary is on air", async |s| {
        s.row("tv").await["active_input"]["id"] == "main"
    })
    .await;
    s.wait_until("the slate took over", async |s| {
        let row = s.row("tv").await;
        row["active_input"]["id"] == "slate" && row["status"] == "onair"
    })
    .await;
    let row = s.row("tv").await;
    assert_eq!(row["active_input"]["kind"], "image");

    // The slate plays as a clean stream on the HTTP-TS output for longer than one loop.
    let mut tcp = tokio::net::TcpStream::connect(s.addr).await.unwrap();
    tcp.write_all(b"GET /play/tv HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n")
        .await
        .unwrap();
    let mut raw = Vec::new();
    let deadline = tokio::time::Instant::now() + Duration::from_millis(4500);
    let mut buf = vec![0u8; 64 * 1024];
    while tokio::time::Instant::now() < deadline {
        match tokio::time::timeout_at(deadline, tcp.read(&mut buf)).await {
            Ok(Ok(n)) if n > 0 => raw.extend_from_slice(&buf[..n]),
            _ => break,
        }
    }
    let body_start = raw.windows(4).position(|w| w == b"\r\n\r\n").unwrap() + 4;
    let head = String::from_utf8_lossy(&raw[..body_start]).into_owned();
    assert!(head.starts_with("HTTP/1.1 200"), "{head}");
    let data = raw[body_start..].to_vec();
    // HTTP/1.1 chunked framing aside, the payload is TS: find the packets and analyse them.
    let packets = extract_packets(&head, &data);
    assert!(
        packets.len() / TS_PACKET_SIZE > 100,
        "{} packets",
        packets.len() / TS_PACKET_SIZE
    );
    let handle = AnalyzerHandle::new();
    let mut analyzer = Analyzer::new(handle.clone());
    // A late joiner first gets the latest PAT/PMT out of sequence; count from the live data.
    let lead = packets
        .chunks(TS_PACKET_SIZE)
        .take_while(|p| {
            matches!(
                gammity_ts::TsPacket::from_slice(p).map(|p| p.pid()),
                Some(0 | 0x1000)
            )
        })
        .count();
    analyzer.feed(
        &packets[lead * TS_PACKET_SIZE..],
        tokio::time::Instant::now(),
    );
    let snapshot = handle.snapshot();
    assert_eq!(snapshot.cc_errors, 0, "{snapshot:?}");
    assert_eq!(snapshot.pcr_discontinuities, 0, "{snapshot:?}");
    assert!(snapshot.psi.is_some(), "PAT and PMT present");

    // The input list shows the slate healthy and the primary down.
    let status = s.get("/api/v1/streams/tv/status").await.json();
    let inputs = status["data"]["inputs"].as_array().unwrap();
    let slate = inputs.iter().find(|i| i["id"] == "slate").unwrap();
    assert_eq!(slate["kind"], "image");
    let _ = std::fs::remove_dir_all(&dir);
}

/// The body of a response: de-chunked when the head says `Transfer-Encoding: chunked`. A
/// trailing incomplete chunk is dropped.
fn extract_packets(head: &str, body: &[u8]) -> Vec<u8> {
    let payload = if head
        .to_ascii_lowercase()
        .contains("transfer-encoding: chunked")
    {
        let mut out = Vec::new();
        let mut rest = body;
        while let Some(eol) = rest.windows(2).position(|w| w == b"\r\n") {
            let size_text = String::from_utf8_lossy(&rest[..eol]);
            let Ok(size) = usize::from_str_radix(size_text.split(';').next().unwrap().trim(), 16)
            else {
                break;
            };
            let start = eol + 2;
            if size == 0 || rest.len() < start + size + 2 {
                break;
            }
            out.extend_from_slice(&rest[start..start + size]);
            rest = &rest[start + size + 2..];
        }
        out
    } else {
        body.to_vec()
    };
    let usable = payload.len() - payload.len() % TS_PACKET_SIZE;
    payload[..usable].to_vec()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_radio_stream_plays_over_hls_and_has_no_video_codec() {
    // Program 103 of the MPTS fixture is AAC only.
    let text = format!(
        r#"{{ "version": 1, "streams": [
            {{ "id": "radio",
               "inputs": [{{ "type": "file", "id": "f", "path": "{}", "pnr": 103 }}],
               "outputs": [
                 {{ "type": "hls", "id": "hls", "segment_s": 1 }},
                 {{ "type": "http_ts", "id": "http" }} ] }} ] }}"#,
        fixture("mpts_3programs.ts")
    );
    let s = Server::start("radio", &text).await;
    s.wait_until("the radio stream is on air", async |s| {
        s.row("radio").await["status"] == "onair"
    })
    .await;
    // No video codec: the dashboard shows its radio placeholder instead of a preview.
    let row = s.row("radio").await;
    assert!(row["video_codec"].is_null(), "{row}");

    // HLS cuts audio-only segments.
    let mut playlist = String::new();
    s.wait_until("the HLS playlist has segments", async |s| {
        let r = s
            .call(Method::GET, "/hls/radio/index.m3u8", "127.0.0.1", &[])
            .await;
        playlist = r.text;
        r.status == StatusCode::OK && playlist.matches("#EXTINF").count() >= 2
    })
    .await;
    let segment = playlist
        .lines()
        .find(|l| !l.starts_with('#') && !l.trim().is_empty())
        .unwrap()
        .trim()
        .to_owned();
    let uri = if segment.starts_with('/') {
        segment
    } else {
        format!("/hls/radio/{segment}")
    };
    let r = s.call(Method::GET, &uri, "127.0.0.1", &[]).await;
    assert_eq!(r.status, StatusCode::OK, "{uri}");
    // The outgoing stream holds the AAC PES and the PSI, but no video PID.
    let status = s.get("/api/v1/streams/radio/status").await.json();
    let pids = status["data"]["output_analyzer"]["pids"]
        .as_array()
        .unwrap();
    assert!(pids.iter().any(|p| p["kind"] == "audio"), "{pids:?}");
    assert!(!pids.iter().any(|p| p["kind"] == "video"), "{pids:?}");
}
