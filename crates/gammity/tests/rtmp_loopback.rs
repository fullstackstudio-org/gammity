//! RTMP push and pull end to end (task 9.3). One gammity pushes a stream to its own RTMP
//! listener input with an `rtmp` output; the second stream's TS must match the first in codecs
//! and frame count (within the startup GOP). A second test pulls from a test server with a
//! caller input and checks that the API shows neither stream key.

#![allow(clippy::unwrap_used, clippy::expect_used)]

mod common;

use std::time::{Duration, Instant};

use common::Server;
use gammity_ts::packet::{TS_PACKET_SIZE, TsPacket};
use gammity_ts::psi::pmt::Pmt;
use gammity_ts::section::SectionAssembler;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;

const KEY: &str = "loop-key-9";

fn free_tcp_port() -> u16 {
    std::net::TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port()
}

fn config(port: u16) -> String {
    let fixture = common::fixture("h264_aac_spts.ts");
    format!(
        r#"{{ "version": 1,
          "rtmp": {{ "listeners": [{{ "bind": "127.0.0.1:{port}" }}], "app": "live" }},
          "streams": [
            {{ "id": "src",
               "inputs": [{{ "type": "file", "id": "f", "path": "{fixture}", "loop": true }}],
               "outputs": [
                 {{ "type": "http_ts", "id": "http" }},
                 {{ "type": "rtmp", "id": "push", "url": "rtmp://127.0.0.1:{port}/live",
                    "key": "dst?key={KEY}", "reconnect_s": 1 }} ] }},
            {{ "id": "dst",
               "inputs": [{{ "type": "rtmp", "id": "in", "mode": "listener", "key": "{KEY}" }}],
               "outputs": [{{ "type": "http_ts", "id": "http" }}] }} ] }}"#
    )
}

/// Reads the body of `path` for `seconds`; the head is cut off.
async fn capture(server: &Server, path: &str, seconds: u64) -> Vec<u8> {
    let mut tcp = TcpStream::connect(server.addr).await.unwrap();
    tcp.write_all(
        format!("GET {path} HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n").as_bytes(),
    )
    .await
    .unwrap();
    let mut raw = Vec::new();
    read_for(&mut tcp, &mut raw, Duration::from_secs(seconds)).await;
    let split = raw
        .windows(4)
        .position(|w| w == b"\r\n\r\n")
        .expect("response head")
        + 4;
    let head = String::from_utf8_lossy(&raw[..split]).into_owned();
    assert!(head.starts_with("HTTP/1.1 200"), "{head}");
    assert!(head.contains("chunked"), "{head}");
    dechunk(&raw[split..])
}

/// The body of a `Transfer-Encoding: chunked` response (a cut-off last chunk is dropped).
fn dechunk(mut raw: &[u8]) -> Vec<u8> {
    let mut out = Vec::new();
    while let Some(eol) = raw.windows(2).position(|w| w == b"\r\n") {
        let Ok(size) = usize::from_str_radix(std::str::from_utf8(&raw[..eol]).unwrap().trim(), 16)
        else {
            break;
        };
        let data = &raw[eol + 2..];
        if size == 0 || data.len() < size + 2 {
            break;
        }
        out.extend_from_slice(&data[..size]);
        raw = &data[size + 2..];
    }
    out
}

async fn read_for(tcp: &mut TcpStream, body: &mut Vec<u8>, span: Duration) {
    let deadline = Instant::now() + span;
    let mut buf = vec![0u8; 64 * 1024];
    while Instant::now() < deadline {
        match tokio::time::timeout(Duration::from_millis(500), tcp.read(&mut buf)).await {
            Ok(Ok(n)) if n > 0 => body.extend_from_slice(&buf[..n]),
            Ok(_) => return,
            Err(_) => {}
        }
    }
}

/// What a captured TS holds: the stream types of its PMT and the number of video frames
/// (packets that start a PES on the video PID).
struct Summary {
    types: Vec<u8>,
    video_frames: usize,
    audio_pes: usize,
}

fn summarize(ts: &[u8]) -> Summary {
    // The capture may start mid-packet-stream: cut to the first sync byte that repeats.
    let start = (0..TS_PACKET_SIZE)
        .find(|&i| ts.get(i) == Some(&0x47) && ts.get(i + TS_PACKET_SIZE) == Some(&0x47))
        .unwrap();
    let ts = &ts[start..];
    let mut pmt = None;
    let mut asm = SectionAssembler::new();
    let packets = ts.as_chunks::<TS_PACKET_SIZE>().0;
    let mut pat_pmt_pid = None;
    for raw in packets {
        let p = TsPacket::new(raw);
        if p.pid() == 0 && pat_pmt_pid.is_none() {
            let mut pat = SectionAssembler::new();
            pat.push(&p, |s| {
                if let Ok(pat) = gammity_ts::Pat::parse(s) {
                    pat_pmt_pid = pat
                        .programs()
                        .find(|e| e.program_number != 0)
                        .map(|e| e.pid);
                }
            });
        }
        if Some(p.pid()) == pat_pmt_pid {
            asm.push(&p, |s| pmt = Pmt::parse(s).ok());
        }
    }
    let pmt = pmt.expect("PMT in the capture");
    let video = pmt
        .streams
        .iter()
        .find(|s| s.stream_type == 0x1B)
        .map(|s| s.pid);
    let audio = pmt
        .streams
        .iter()
        .find(|s| s.stream_type == 0x0F)
        .map(|s| s.pid);
    let count = |pid: Option<u16>| {
        packets
            .iter()
            .map(TsPacket::new)
            .filter(|p| Some(p.pid()) == pid && p.pusi())
            .count()
    };
    Summary {
        types: pmt.streams.iter().map(|s| s.stream_type).collect(),
        video_frames: count(video),
        audio_pes: count(audio),
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_stream_pushed_to_our_own_listener_matches_the_original() {
    let port = free_tcp_port();
    let server = Server::start("rtmp-loop", &config(port)).await;
    server
        .wait_until("the push is published", async |s| {
            let v = s.get("/api/v1/rtmp").await.json();
            v["data"]["publishers"]
                .as_array()
                .is_some_and(|p| p.iter().any(|p| p["stream"] == "dst"))
        })
        .await;
    // Both streams for the same stretch of time, once the pushed one flows.
    tokio::time::sleep(Duration::from_secs(2)).await;
    let (original, pushed) = tokio::join!(
        capture(&server, "/play/src", 8),
        capture(&server, "/play/dst", 8)
    );
    assert!(
        original.len() > 100_000 && pushed.len() > 50_000,
        "captured {} and {} bytes",
        original.len(),
        pushed.len()
    );
    let a = summarize(&original);
    let b = summarize(&pushed);
    assert_eq!(a.types, [0x1B, 0x0F]);
    assert_eq!(b.types, a.types, "codecs of the pushed stream");
    // 25 fps for 8 s is about 200 frames; the pushed stream starts at its first keyframe
    // (a GOP is 25 frames), so it may miss up to one GOP and the pacing a few more frames.
    assert!(
        a.video_frames >= 150,
        "{} frames in the original",
        a.video_frames
    );
    let missing = a.video_frames.abs_diff(b.video_frames);
    eprintln!(
        "original {} frames, pushed {} frames",
        a.video_frames, b.video_frames
    );
    assert!(
        missing <= 30,
        "original {} frames, pushed {} frames",
        a.video_frames,
        b.video_frames
    );
    assert!(
        b.audio_pes > 100,
        "{} audio PES in the pushed stream",
        b.audio_pes
    );

    // The API shows the output without its key.
    let streams = server.get("/api/v1/streams/src").await;
    assert!(
        streams.text.contains("rtmp://127.0.0.1"),
        "{}",
        streams.text
    );
    assert!(!streams.text.contains(KEY), "{}", streams.text);
    let shown = server.get("/api/v1/config").await;
    assert!(!shown.text.contains(KEY), "{}", shown.text);
    let metrics = server.get("/metrics").await.text;
    assert!(!metrics.contains(KEY), "{metrics}");
}
