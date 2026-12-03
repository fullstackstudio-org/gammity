//! Enhanced RTMP (E-RTMP) loopback: ffmpeg encodes a short clip as FLV (H.265 or AV1 with
//! AAC) and it is published in real time to an RTMP listener input of a running gammity (H.265
//! by a publisher built on `gammity-rtmp`, AV1 by ffmpeg itself); that stream has an RTMP push
//! output that publishes to a second listener input of the same gammity, which plays over
//! HTTP-TS and over RTMP. The test checks the stream types and descriptors of the result, the
//! codec negotiation (`fourCcList`) on the way and, with ffprobe, that the video decodes: from
//! the HTTP-TS capture (H.265; ffmpeg has no AOM AV1-in-TS demuxer) and as an RTMP player of
//! the second stream (both).
//!
//! Needs ffmpeg with libx265 / libsvtav1; skipped (with a note) when they are missing.

#![allow(clippy::unwrap_used, clippy::expect_used)]

mod common;

use std::net::SocketAddr;
use std::path::Path;
use std::process::Command;
use std::time::Duration;

use bytes::Bytes;
use common::Server;
use gammity_rtmp::session::ClientConfig;
use gammity_rtmp::{ClientRole, ClientSession, RtmpUrl, SessionEvent};
use gammity_ts::{Pmt, SectionAssembler, TsPacket};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;

const SRC_KEY: &str = "loop-src-key";
const DST_KEY: &str = "loop-dst-key";

fn free_tcp_port() -> u16 {
    std::net::TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port()
}

fn config(port: u16) -> String {
    format!(
        r#"{{ "version": 1,
          "rtmp": {{ "listeners": [{{ "bind": "127.0.0.1:{port}" }}], "app": "live" }},
          "streams": [
            {{ "id": "src",
               "inputs": [{{ "type": "rtmp", "id": "enc", "mode": "listener", "key": "{SRC_KEY}" }}],
               "outputs": [{{ "type": "rtmp", "id": "push", "url": "rtmp://127.0.0.1:{port}/live",
                              "key": "dst?key={DST_KEY}", "reconnect_s": 1 }}] }},
            {{ "id": "dst",
               "inputs": [{{ "type": "rtmp", "id": "loop", "mode": "listener", "key": "{DST_KEY}" }}],
               "outputs": [{{ "type": "http_ts", "id": "http" }},
                           {{ "type": "rtmp", "id": "play", "mode": "listener" }}] }} ] }}"#
    )
}

/// Encodes a 6 s test clip with `encoder` (and AAC) as FLV; `None` when ffmpeg or the encoder
/// is not available.
fn encode(dir: &Path, encoder: &str, extra: &[&str]) -> Option<Vec<u8>> {
    let out = dir.join(format!("{encoder}.flv"));
    let mut args: Vec<&str> = vec![
        "-hide_banner",
        "-loglevel",
        "error",
        "-y",
        "-f",
        "lavfi",
        "-i",
        "testsrc2=size=320x180:rate=25",
        "-f",
        "lavfi",
        "-i",
        "sine=frequency=440:sample_rate=48000",
        "-t",
        "6",
        "-c:v",
        encoder,
    ];
    args.extend_from_slice(extra);
    args.extend_from_slice(&["-c:a", "aac", "-f", "flv"]);
    let path = out.to_str()?.to_owned();
    args.push(&path);
    let status = Command::new("ffmpeg")
        .args(&args)
        .env("SVT_LOG", "1")
        .status()
        .ok()?;
    if !status.success() {
        return None;
    }
    std::fs::read(&out).ok()
}

/// The audio (8) and video (9) tags of an FLV file: (type, timestamp, body).
fn flv_tags(data: &[u8]) -> Vec<(u8, u32, Bytes)> {
    let mut tags = Vec::new();
    let mut pos = 13;
    while pos + 11 <= data.len() {
        let kind = data[pos];
        let size = usize::from(data[pos + 1]) << 16
            | usize::from(data[pos + 2]) << 8
            | usize::from(data[pos + 3]);
        let ts = u32::from(data[pos + 4]) << 16
            | u32::from(data[pos + 5]) << 8
            | u32::from(data[pos + 6])
            | u32::from(data[pos + 7]) << 24;
        let Some(body) = data.get(pos + 11..pos + 11 + size) else {
            break;
        };
        if kind == 8 || kind == 9 {
            tags.push((kind, ts, Bytes::copy_from_slice(body)));
        }
        pos += 11 + size + 4;
    }
    tags
}

/// Publishes `tags` in real time, announcing `fourcc` as an enhanced RTMP publisher (OBS
/// style).
async fn publish(addr: SocketAddr, fourcc: String, tags: Vec<(u8, u32, Bytes)>) {
    let url = RtmpUrl::parse(&format!("rtmp://{addr}/live/src?key={SRC_KEY}")).unwrap();
    let mut config = ClientConfig::from_url(&url, ClientRole::Publish).unwrap();
    config.video_fourccs = vec![fourcc.clone()];
    let mut session = ClientSession::new(config).unwrap();
    let mut socket = TcpStream::connect(addr).await.unwrap();
    let mut buf = vec![0u8; 16 * 1024];
    tokio::time::timeout(Duration::from_secs(10), async {
        loop {
            let out = session.take_output();
            if !out.is_empty() {
                socket.write_all(&out).await.unwrap();
            }
            while let Some(event) = session.poll_event() {
                match event {
                    SessionEvent::Publishing { .. } => return,
                    SessionEvent::Rejected { status } => panic!("refused: {}", status.code),
                    _ => {}
                }
            }
            let n = socket.read(&mut buf).await.unwrap();
            assert!(n > 0, "closed during the handshake");
            session.push(&buf[..n]).unwrap();
        }
    })
    .await
    .expect("publishing in time");
    // gammity's server announces its codecs to an enhanced RTMP client.
    let server = session
        .server_video_codecs()
        .expect("the server names codecs");
    assert!(server.accepts(&fourcc), "{server:?}");
    let start = tokio::time::Instant::now();
    for (kind, ts, body) in tags {
        tokio::time::sleep_until(start + Duration::from_millis(u64::from(ts))).await;
        if kind == 9 {
            session.send_video(ts, &body).unwrap();
        } else {
            session.send_audio(ts, &body).unwrap();
        }
        socket.write_all(&session.take_output()).await.unwrap();
    }
    // Keep the connection until the receiving side had time to take everything.
    tokio::time::sleep(Duration::from_secs(1)).await;
}

/// Publishes `flv` with ffmpeg itself (`-re`, stream copy, `-rtmp_enhanced_codecs`): a real
/// enhanced RTMP publisher.
fn publish_with_ffmpeg(addr: SocketAddr, fourcc: &str, flv: &Path) -> bool {
    Command::new("ffmpeg")
        .args(["-hide_banner", "-loglevel", "error", "-re", "-i"])
        .arg(flv)
        .args(["-c", "copy", "-f", "flv", "-rtmp_enhanced_codecs", fourcc])
        .arg(format!("rtmp://{addr}/live/src?key={SRC_KEY}"))
        .status()
        .is_ok_and(|s| s.success())
}

/// Who publishes the clip into the first stream.
#[derive(Clone, Copy)]
enum Publisher {
    /// The `gammity-rtmp` client (also checks the server's codec list).
    Client,
    /// ffmpeg.
    Ffmpeg,
}

/// The body of an HTTP/1.1 response read so far, without chunked framing.
fn http_body(raw: &[u8]) -> Vec<u8> {
    let head_end = raw.windows(4).position(|w| w == b"\r\n\r\n").unwrap() + 4;
    let head = String::from_utf8_lossy(&raw[..head_end]).to_ascii_lowercase();
    let body = &raw[head_end..];
    if !head.contains("transfer-encoding: chunked") {
        return body.to_vec();
    }
    let mut out = Vec::new();
    let mut pos = 0;
    while let Some(line_end) = body[pos..].windows(2).position(|w| w == b"\r\n") {
        let size_text = String::from_utf8_lossy(&body[pos..pos + line_end]).into_owned();
        let Ok(size) = usize::from_str_radix(size_text.split(';').next().unwrap().trim(), 16)
        else {
            break;
        };
        let start = pos + line_end + 2;
        if size == 0 || start + size > body.len() {
            out.extend_from_slice(&body[start.min(body.len())..(start + size).min(body.len())]);
            break;
        }
        out.extend_from_slice(&body[start..start + size]);
        pos = start + size + 2;
        if pos >= body.len() {
            break;
        }
    }
    out
}

/// The PMT and the number of PES packets started on the first elementary PID.
fn inspect(ts: &[u8]) -> (Pmt, usize) {
    let start = ts.iter().position(|&b| b == 0x47).unwrap();
    let mut pmt_pid = None;
    let mut pmt = None;
    let mut pat_asm = SectionAssembler::new();
    let mut pmt_asm = SectionAssembler::new();
    let mut pes = std::collections::HashMap::<u16, usize>::new();
    for raw in ts[start..].as_chunks::<188>().0 {
        let Some(p) = TsPacket::from_slice(raw) else {
            continue;
        };
        if p.pid() == 0 {
            pat_asm.push(&p, |s| {
                if let Ok(pat) = gammity_ts::Pat::parse(s) {
                    pmt_pid = pat.entries.first().map(|e| e.pid);
                }
            });
        } else if Some(p.pid()) == pmt_pid {
            pmt_asm.push(&p, |s| pmt = Pmt::parse(s).ok());
        } else if p.pusi() {
            *pes.entry(p.pid()).or_default() += 1;
        }
    }
    let pmt = pmt.expect("a PMT");
    let video = pes.get(&pmt.streams[0].pid).copied().unwrap_or(0);
    (pmt, video)
}

/// ffprobe's codec name and decoded frame count for the first video stream of `path`, when
/// ffprobe is available.
fn ffprobe(path: &Path) -> Option<(String, u64)> {
    let out = Command::new("ffprobe")
        .args([
            "-v",
            "error",
            "-count_frames",
            "-select_streams",
            "v:0",
            "-show_entries",
            "stream=codec_name,nb_read_frames",
            "-of",
            "csv=p=0",
        ])
        .arg(path)
        .output()
        .ok()?;
    let text = String::from_utf8_lossy(&out.stdout).trim().to_owned();
    let mut parts = text.split(',');
    let name = parts.next()?.to_owned();
    let frames = parts.next()?.trim().parse().ok()?;
    Some((name, frames))
}

/// ffprobe as an RTMP player of `url` for about three seconds: codec name and decoded frames.
fn ffprobe_rtmp(url: &str) -> Option<(String, u64)> {
    let out = Command::new("ffprobe")
        .args([
            "-v",
            "error",
            "-rw_timeout",
            "8000000",
            "-read_intervals",
            "%+3",
            "-count_frames",
            "-select_streams",
            "v:0",
            "-show_entries",
            "stream=codec_name,nb_read_frames",
            "-of",
            "csv=p=0",
            url,
        ])
        .output()
        .ok()?;
    let text = String::from_utf8_lossy(&out.stdout).trim().to_owned();
    let mut parts = text.split(',');
    let name = parts.next()?.to_owned();
    let frames = parts.next()?.trim().parse().ok()?;
    Some((name, frames))
}

/// What one loopback run produced.
struct Looped {
    _server: Server,
    /// The TS of the second stream over HTTP-TS.
    ts: Vec<u8>,
    /// What ffprobe saw playing the second stream over RTMP (enhanced RTMP out of gammity's
    /// play output), when ffprobe is available.
    rtmp_probe: Option<(String, u64)>,
}

/// Runs the loopback for one codec.
async fn loopback(tag: &str, fourcc: &str, flv: Vec<u8>, dir: &Path, by: Publisher) -> Looped {
    let port = free_tcp_port();
    let server = Server::start(tag, &config(port)).await;
    let addr: SocketAddr = format!("127.0.0.1:{port}").parse().unwrap();
    server
        .wait_until("publish names registered", async |s| {
            s.get("/api/v1/rtmp").await.json()["data"]["names"]
                .as_array()
                .is_some_and(|n| n.len() == 2)
        })
        .await;
    let publisher = match by {
        Publisher::Client => tokio::spawn(publish(addr, fourcc.to_owned(), flv_tags(&flv))),
        Publisher::Ffmpeg => {
            let path = dir.join(format!("{tag}.flv"));
            std::fs::write(&path, &flv).unwrap();
            let fourcc = fourcc.to_owned();
            tokio::spawn(async move {
                let ok =
                    tokio::task::spawn_blocking(move || publish_with_ffmpeg(addr, &fourcc, &path))
                        .await
                        .unwrap();
                assert!(ok, "ffmpeg published");
            })
        }
    };
    let probe_url = format!("rtmp://{addr}/live/dst");
    let probe = tokio::task::spawn_blocking(move || ffprobe_rtmp(&probe_url));
    // The looped-back stream over HTTP-TS, read as raw bytes.
    let mut tcp = TcpStream::connect(server.addr).await.unwrap();
    tcp.write_all(b"GET /play/dst HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n")
        .await
        .unwrap();
    let mut raw = Vec::new();
    // About four seconds of it.
    let until = tokio::time::Instant::now() + Duration::from_secs(4);
    let mut chunk = vec![0u8; 64 * 1024];
    while let Ok(Ok(n)) = tokio::time::timeout_at(until, tcp.read(&mut chunk)).await {
        if n == 0 {
            break;
        }
        raw.extend_from_slice(&chunk[..n]);
    }
    assert!(
        raw.starts_with(b"HTTP/1.1 200"),
        "{}",
        String::from_utf8_lossy(&raw[..raw.len().min(200)])
    );
    let overview = server.get("/api/v1/rtmp").await.json();
    let codecs: Vec<String> = overview["data"]["publishers"]
        .as_array()
        .unwrap()
        .iter()
        .map(|p| p["video_codec"].as_str().unwrap_or("").to_owned())
        .collect();
    assert_eq!(codecs.len(), 2, "both publishers connected: {overview}");
    publisher.await.unwrap();
    let rtmp_probe = probe.await.unwrap();
    eprintln!("{tag}: ffprobe over RTMP: {rtmp_probe:?}");
    Looped {
        _server: server,
        ts: http_body(&raw),
        rtmp_probe,
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn hevc_and_av1_loop_through_rtmp_output_and_input() {
    let dir = std::env::temp_dir().join(format!("gammity-ertmp-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();

    // H.265 with B-frames: composition times on the way.
    match encode(
        &dir,
        "libx265",
        &["-x265-params", "keyint=25:bframes=2:log-level=error"],
    ) {
        None => eprintln!("SKIPPED H.265 loopback: ffmpeg with libx265 not available"),
        Some(flv) => {
            let looped = loopback("ertmp-hevc", "hvc1", flv, &dir, Publisher::Client).await;
            let ts = &looped.ts;
            let (pmt, frames) = inspect(ts);
            assert_eq!(pmt.streams[0].stream_type, 0x24, "{pmt:?}");
            assert_eq!(pmt.streams[1].stream_type, 0x0F, "{pmt:?}");
            assert!(frames >= 25, "{frames} video PES");
            let path = dir.join("hevc.ts");
            std::fs::write(&path, ts).unwrap();
            if let Some((name, decoded)) = ffprobe(&path) {
                assert_eq!(name, "hevc");
                assert!(decoded >= 25, "{decoded} frames decoded");
            }
            if let Some((name, decoded)) = &looped.rtmp_probe {
                assert_eq!(name, "hevc");
                assert!(*decoded >= 10, "{decoded} frames decoded over RTMP");
            }
        }
    }

    match encode(&dir, "libsvtav1", &["-preset", "10", "-g", "25"]) {
        None => eprintln!("SKIPPED AV1 loopback: ffmpeg with libsvtav1 not available"),
        Some(flv) => {
            let looped = loopback("ertmp-av1", "av01", flv, &dir, Publisher::Ffmpeg).await;
            let ts = &looped.ts;
            let (pmt, frames) = inspect(ts);
            let video = &pmt.streams[0];
            assert!(video.is_av1(), "{pmt:?}");
            assert_eq!(video.descriptors[1].tag, 0x80);
            assert_eq!(video.descriptors[1].data[0], 0x81);
            assert_eq!(pmt.streams[1].stream_type, 0x0F);
            assert!(frames >= 25, "{frames} video PES");
            let path = dir.join("av1.ts");
            std::fs::write(&path, ts).unwrap();
            match ffprobe(&path) {
                Some((name, decoded)) if name == "av1" => {
                    assert!(decoded >= 25, "{decoded} frames decoded");
                }
                // ffmpeg up to 9.0 has no AOM AV1-in-TS demuxer (it shows the stream as
                // `AV01` data); the RTMP play check below decodes the same stream.
                other => eprintln!("NOTE ffprobe does not read AOM AV1-in-TS: {other:?}"),
            }
            if let Some((name, decoded)) = &looped.rtmp_probe {
                assert_eq!(name, "av1");
                assert!(*decoded >= 10, "{decoded} frames decoded over RTMP");
            }
        }
    }
    let _ = std::fs::remove_dir_all(&dir);
}
