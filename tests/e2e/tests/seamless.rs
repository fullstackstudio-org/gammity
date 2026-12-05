//! Seamless input switching end to end: a stream with three inputs at the same bitrate (two
//! looping files and an HTTP-TS source that dies abruptly) goes through 20 switches (manual,
//! a return to the higher priority input, a failover when the HTTP source stops serving and
//! the return when it is back), with the default continuous timestamps. The UDP output and
//! the HLS output are recorded throughout and must decode without a single error (ffmpeg
//! `-v error`), have a video timeline without a jump of more than one frame (ffprobe), no
//! continuity error (own analyzer and TSDuck), and every switch must be keyframe-aligned with
//! a measured gap below one frame (or the detection time for the dead input). The HLS
//! playlist needs no `#EXT-X-DISCONTINUITY`.
//!
//! Needs ffmpeg/ffprobe (fixtures, decoding) and TSDuck (skipped without them unless
//! `E2E_REQUIRE` names them or `all`). Takes about two minutes.

use std::path::Path;
use std::process::Command;
use std::time::{Duration, Instant};

use gammity_e2e::analyze::analyze;
use gammity_e2e::capture::{UdpCapture, http_get};
use gammity_e2e::config::udp_output;
use gammity_e2e::hls::{get, parse_playlist};
use gammity_e2e::process::{Gammity, TempDir};
use gammity_e2e::require_tool;
use gammity_e2e::sender::{HttpTsServer, LoopingStream};
use gammity_e2e::tools::tsp_continuity;
use gammity_ts::packet::{TS_PACKET_SIZE, TsPacket};
use gammity_ts::{KeyframeScanner, VideoCodec};
use serde_json::{Value, json};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;

const DOWN_AFTER_S: u64 = 2;
const RETURN_AFTER_S: u64 = 3;
/// One frame at 25 fps, 90 kHz.
const FRAME: i64 = 3600;
const MANUAL_SWITCHES: usize = 17;

/// Generates `seconds` of 25 fps H.264 (keyframe every second, closed GOP, B-frames) and AAC
/// at a constant mux rate; `source` and `tone` make the inputs look and sound different.
fn make_input(path: &Path, source: &str, tone: u32, seconds: u32) {
    let status = Command::new("ffmpeg")
        .args(["-hide_banner", "-loglevel", "error", "-y"])
        .args(["-f", "lavfi", "-i"])
        .arg(format!("{source}=duration={seconds}:size=320x180:rate=25"))
        .args(["-f", "lavfi", "-i"])
        .arg(format!(
            "sine=frequency={tone}:sample_rate=48000:duration={seconds}"
        ))
        .args([
            "-c:v",
            "libx264",
            "-preset",
            "veryfast",
            "-g",
            "25",
            "-keyint_min",
            "25",
            "-sc_threshold",
            "0",
            "-bf",
            "2",
            "-b:v",
            "400k",
            "-maxrate",
            "400k",
            "-bufsize",
            "400k",
            "-pix_fmt",
            "yuv420p",
            "-c:a",
            "aac",
            "-b:a",
            "64k",
            "-muxrate",
            "700k",
            // One audio frame per PES, like broadcast encoders.
            "-pes_payload_size",
            "0",
            "-f",
            "mpegts",
        ])
        .arg(path)
        .status()
        .expect("run ffmpeg");
    assert!(
        status.success(),
        "ffmpeg could not generate {}",
        path.display()
    );
}

async fn post(port: u16, path: &str, body: &Value) -> u16 {
    let body = body.to_string();
    let mut s = TcpStream::connect(("127.0.0.1", port)).await.unwrap();
    s.write_all(
        format!(
            "POST {path} HTTP/1.1\r\nHost: 127.0.0.1\r\n{}Content-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
            gammity_e2e::auth::header_for(path),
            body.len()
        )
        .as_bytes(),
    )
    .await
    .unwrap();
    let mut raw = Vec::new();
    s.read_to_end(&mut raw).await.unwrap();
    let text = String::from_utf8_lossy(&raw);
    text.split_whitespace().nth(1).unwrap().parse().unwrap()
}

/// `GET /api/v1/streams/s1/status`, the `data` part (`Null` on any error).
async fn status(g: &Gammity) -> Value {
    match http_get(
        g.http_port,
        "/api/v1/streams/s1/status",
        1 << 30,
        Duration::from_secs(2),
    )
    .await
    {
        Ok(r) if r.status == 200 => serde_json::from_slice::<Value>(&r.body)
            .map(|v| v["data"].clone())
            .unwrap_or(Value::Null),
        _ => Value::Null,
    }
}

/// Waits until `input` is on air; the HLS recorder runs meanwhile.
async fn wait_on_air(g: &mut Gammity, hls: &mut HlsRecorder, input: &str, timeout: Duration) {
    let start = Instant::now();
    loop {
        g.assert_alive();
        hls.poll(g.http_port).await;
        if status(g).await["backup"]["on_air"] == input {
            return;
        }
        assert!(
            start.elapsed() < timeout,
            "{input} not on air after {timeout:?}\n{}",
            g.log()
        );
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

/// Sleeps while the HLS recorder keeps up.
async fn idle(g: &mut Gammity, hls: &mut HlsRecorder, d: Duration) {
    let end = Instant::now() + d;
    while Instant::now() < end {
        g.assert_alive();
        hls.poll(g.http_port).await;
        tokio::time::sleep(Duration::from_millis(250)).await;
    }
}

/// Downloads every new segment of the live playlist in order.
#[derive(Default)]
struct HlsRecorder {
    data: Vec<u8>,
    next_seq: Option<u64>,
    segments: usize,
    discontinuities: usize,
    missed: u64,
    max_extinf: f64,
    target: u64,
}

impl HlsRecorder {
    async fn poll(&mut self, port: u16) {
        let Ok(r) = get(port, "/hls/s1/index.m3u8", "gammity-e2e").await else {
            return;
        };
        if r.status != 200 {
            return;
        }
        let pl = parse_playlist(&String::from_utf8_lossy(&r.body));
        self.target = self.target.max(pl.target_duration);
        for (k, seg) in pl.segments.iter().enumerate() {
            let seq = pl.media_sequence + k as u64;
            if self.next_seq.is_some_and(|n| seq < n) {
                continue;
            }
            if let Some(n) = self.next_seq
                && seq > n
            {
                self.missed += seq - n;
            }
            let path = format!("/hls/s1/{}", seg.uri);
            let Ok(s) = get(port, &path, "gammity-e2e").await else {
                return;
            };
            if s.status != 200 {
                return;
            }
            self.discontinuities += usize::from(seg.discontinuity);
            self.max_extinf = self.max_extinf.max(seg.duration);
            self.data.extend_from_slice(&s.body);
            self.segments += 1;
            self.next_seq = Some(seq + 1);
        }
    }
}

/// The capture from its first video keyframe on, with a PAT and PMT in front, so a decoder
/// that starts there sees no error caused by joining mid-GOP.
fn from_first_keyframe(data: &[u8], video: u16, pmt_pid: u16) -> Vec<u8> {
    let packets = data.as_chunks::<TS_PACKET_SIZE>().0;
    let mut scanner = KeyframeScanner::new(VideoCodec::H264);
    let mut start = None;
    let mut pes_start = 0;
    for (i, raw) in packets.iter().enumerate() {
        let p = TsPacket::new(raw);
        if p.pid() != video {
            continue;
        }
        if p.pusi() {
            pes_start = i;
        }
        if scanner.push(&p).is_some_and(|f| f.keyframe) {
            start = Some(pes_start);
            break;
        }
    }
    let start = start.expect("a keyframe in the capture");
    let pat = packets
        .iter()
        .find(|r| TsPacket::new(r).pid() == 0 && TsPacket::new(r).pusi());
    let pmt = packets
        .iter()
        .find(|r| TsPacket::new(r).pid() == pmt_pid && TsPacket::new(r).pusi());
    let mut out = Vec::new();
    out.extend_from_slice(pat.expect("PAT"));
    out.extend_from_slice(pmt.expect("PMT"));
    for raw in &packets[start..] {
        out.extend_from_slice(raw);
    }
    out
}

/// ffmpeg's error output when decoding every stream of `path` (empty = clean).
fn decode_errors(path: &Path) -> String {
    let out = Command::new("ffmpeg")
        .args(["-hide_banner", "-nostdin", "-v", "error", "-i"])
        .arg(path)
        .args(["-map", "0:v:0", "-map", "0:a:0", "-f", "null", "-"])
        .output()
        .expect("run ffmpeg");
    String::from_utf8_lossy(&out.stderr).into_owned()
}

/// Decoded video frames of `path`.
fn decoded_frames(path: &Path) -> u64 {
    let out = Command::new("ffprobe")
        .args(["-v", "error", "-select_streams", "v:0", "-count_frames"])
        .args(["-show_entries", "stream=nb_read_frames", "-of", "csv=p=0"])
        .arg(path)
        .output()
        .expect("run ffprobe");
    String::from_utf8_lossy(&out.stdout)
        .split(|c: char| !c.is_ascii_digit())
        .find(|w| !w.is_empty())
        .and_then(|w| w.parse().ok())
        .unwrap_or(0)
}

/// DTS steps (90 kHz) of stream `sel` (`v:0`, `a:0`) of `path`, in decode order.
fn dts_steps(path: &Path, sel: &str) -> Vec<i64> {
    let out = Command::new("ffprobe")
        .args([
            "-v",
            "error",
            "-select_streams",
            sel,
            "-show_entries",
            "packet=dts",
        ])
        .args(["-of", "csv=p=0"])
        .arg(path)
        .output()
        .expect("run ffprobe");
    let dts: Vec<i64> = String::from_utf8_lossy(&out.stdout)
        .lines()
        .filter_map(|l| l.trim().trim_end_matches(',').parse().ok())
        .collect();
    dts.windows(2).map(|w| w[1] - w[0]).collect()
}

/// The `input switch` log lines: (reason, gap_ms, keyframe_aligned).
fn switches_in_log(log: &str) -> Vec<(String, u64, bool)> {
    log.lines()
        .filter(|l| l.contains("input switch") && l.contains("gap_ms="))
        .map(|l| {
            let field = |k: &str| {
                l.split_whitespace()
                    .find_map(|w| w.strip_prefix(k))
                    .map(|v| v.trim_matches('"').to_owned())
                    .unwrap_or_default()
            };
            let reason = l
                .split("reason=")
                .nth(1)
                .map(|r| {
                    r.split(" gap_ms")
                        .next()
                        .unwrap_or("")
                        .trim_matches('"')
                        .to_owned()
                })
                .unwrap_or_default();
            (
                reason,
                field("gap_ms=").parse().unwrap_or(u64::MAX),
                field("keyframe_aligned=") == "true",
            )
        })
        .collect()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn twenty_switches_are_seamless() {
    require_tool!("ffmpeg");
    require_tool!("ffprobe");
    require_tool!("tsp");
    let dir = TempDir::new("seamless");
    let (fa, fb, fc) = (
        dir.path().join("a.ts"),
        dir.path().join("b.ts"),
        dir.path().join("c.ts"),
    );
    make_input(&fa, "testsrc2", 440, 200);
    make_input(&fb, "smptehdbars", 660, 200);
    make_input(&fc, "rgbtestsrc", 880, 200);
    let c_data = std::fs::read(&fc).expect("c");
    let server = HttpTsServer::start(LoopingStream::new(&c_data)).await;
    let c_addr = server.addr;
    let mut server = Some(server);

    let rx = UdpCapture::start().await;
    let mut g = Gammity::start(json!([{
        "id": "s1",
        "inputs": [
            { "type": "http", "id": "c", "url": format!("http://{c_addr}/live.ts"), "priority": 1 },
            { "type": "file", "id": "a", "path": fa, "loop": true, "priority": 2 },
            { "type": "file", "id": "b", "path": fb, "loop": true, "priority": 3 }
        ],
        "backup": {
            "down_after_s": DOWN_AFTER_S, "return_after_s": RETURN_AFTER_S,
            "start_delay_s": 1, "initial_delay_s": 2
        },
        "outputs": [
            udp_output(rx.port),
            { "type": "hls", "id": "hls", "segment_s": 2, "window": 6 }
        ]
    }]));
    let mut hls = HlsRecorder::default();
    wait_on_air(&mut g, &mut hls, "c", Duration::from_secs(30)).await;
    idle(&mut g, &mut hls, Duration::from_secs(4)).await;

    // Manual switches between all three inputs.
    let order = ["a", "b", "c"];
    for k in 0..MANUAL_SWITCHES {
        let to = order[k % 3];
        assert_eq!(
            post(
                g.http_port,
                "/api/v1/streams/s1/input",
                &json!({ "input": to })
            )
            .await,
            200
        );
        wait_on_air(&mut g, &mut hls, to, Duration::from_secs(10)).await;
        idle(&mut g, &mut hls, Duration::from_millis(2500)).await;
    }
    // Back to automatic: the stream returns to c (priority 1) after return_after_s.
    assert_eq!(
        post(
            g.http_port,
            "/api/v1/streams/s1/input",
            &json!({ "input": null })
        )
        .await,
        200
    );
    wait_on_air(&mut g, &mut hls, "c", Duration::from_secs(15)).await;
    idle(&mut g, &mut hls, Duration::from_secs(3)).await;
    // The HTTP source stops serving: failover to a.
    drop(server.take());
    wait_on_air(&mut g, &mut hls, "a", Duration::from_secs(15)).await;
    idle(&mut g, &mut hls, Duration::from_secs(3)).await;
    // c comes back: the stream returns to it.
    server = Some(HttpTsServer::start_on(c_addr, LoopingStream::new(&c_data)).await);
    wait_on_air(&mut g, &mut hls, "c", Duration::from_secs(25)).await;
    idle(&mut g, &mut hls, Duration::from_secs(5)).await;
    let log = g.log();
    let cap = rx.collect(1, &mut g).await;
    drop(server);

    // Every switch is logged with its gap; all of them at a keyframe.
    let switches = switches_in_log(&log);
    eprintln!("switches (reason, gap_ms, keyframe_aligned):");
    for s in &switches {
        eprintln!("  {s:?}");
    }
    assert!(
        switches.len() >= MANUAL_SWITCHES + 3,
        "{} switches logged\n{log}",
        switches.len()
    );
    for (reason, gap, aligned) in &switches {
        assert!(aligned, "switch not at a keyframe: {reason}");
        if reason.starts_with("failover") {
            // The source died: the gap is the time until that was detected.
            assert!(*gap <= DOWN_AFTER_S * 1000 + 700, "failover gap {gap} ms");
        } else {
            // The old input stayed on air until the new one's keyframe.
            assert!(*gap <= 40, "{reason}: gap {gap} ms is more than a frame");
        }
    }

    // UDP: no continuity error, nothing to decode wrongly, a continuous timeline.
    let a = analyze(&cap.data);
    assert!(
        a.cc_errors.is_empty(),
        "CC errors {:?} at {:?}",
        a.cc_errors,
        a.cc_error_at
    );
    assert!(
        a.discontinuity_at.is_empty(),
        "continuous timestamps flag nothing: {:?}",
        a.discontinuity_at
    );
    let tsp = tsp_continuity(&cap.path());
    assert!(tsp.is_empty(), "TSDuck continuity: {tsp:?}");
    let video = *a.es_pids().iter().next().expect("video PID");
    let pmt = *a.pmt_pids().iter().next().expect("PMT PID");
    let udp = dir.path().join("udp.ts");
    std::fs::write(&udp, from_first_keyframe(&cap.data, video, pmt)).expect("write");
    let errors = decode_errors(&udp);
    assert!(
        errors.is_empty(),
        "decode errors in the UDP output:\n{errors}"
    );
    let frames = decoded_frames(&udp);
    let steps = dts_steps(&udp, "v:0");
    let bad: Vec<_> = steps.iter().filter(|&&d| d <= 0 || d > FRAME).collect();
    eprintln!(
        "UDP: {} bytes, {frames} frames decoded, {} video DTS steps, max {:?}",
        cap.data.len(),
        steps.len(),
        steps.iter().max()
    );
    assert!(bad.is_empty(), "video DTS steps beyond one frame: {bad:?}");
    assert!(
        frames + 5 >= steps.len() as u64,
        "every frame decodes: {frames} of {}",
        steps.len() + 1
    );
    let audio = dts_steps(&udp, "a:0");
    let (amin, amax) = (audio.iter().min(), audio.iter().max());
    eprintln!("UDP audio DTS steps: min {amin:?}, max {amax:?}");
    // No audio overlaps anywhere. Seamless switches leave no audio gap; only the input that
    // died abruptly may: its audio is muxed up to about a second behind its video, and that
    // last part never arrived.
    assert!(
        audio.iter().all(|&d| d > 0),
        "audio goes backwards: min {amin:?}"
    );
    let gaps: Vec<_> = audio.iter().filter(|&&d| d > FRAME).collect();
    eprintln!("UDP audio gaps beyond one video frame: {gaps:?}");
    assert!(
        gaps.len() <= 1 && gaps.iter().all(|&&d| d <= 135_000),
        "audio gaps: {gaps:?}"
    );

    // HLS: no discontinuity needed, every segment downloaded, decodes cleanly.
    eprintln!(
        "HLS: {} segments, {} bytes, longest EXTINF {:.3} s (target {} s), missed {}",
        hls.segments,
        hls.data.len(),
        hls.max_extinf,
        hls.target,
        hls.missed
    );
    assert_eq!(
        hls.discontinuities, 0,
        "continuous timestamps need no EXT-X-DISCONTINUITY"
    );
    assert_eq!(hls.missed, 0, "the recorder missed segments");
    assert!(hls.segments >= 30);
    assert!(hls.max_extinf <= hls.target as f64 + 0.5);
    let hls_path = dir.path().join("hls.ts");
    std::fs::write(&hls_path, &hls.data).expect("write");
    let errors = decode_errors(&hls_path);
    assert!(
        errors.is_empty(),
        "decode errors in the HLS output:\n{errors}"
    );
    let steps = dts_steps(&hls_path, "v:0");
    let bad: Vec<_> = steps.iter().filter(|&&d| d <= 0 || d > FRAME).collect();
    assert!(
        bad.is_empty(),
        "HLS video DTS steps beyond one frame: {bad:?}"
    );
}

// --- Content-continuous switches between inputs that lag (cluster-align task 12) ------------

/// How far behind input `a` input `b` receives the channel.
const BACKUP_LAG: Duration = Duration::from_secs(5);
/// PID of the video the ffmpeg muxer writes.
const SOURCE_VIDEO_PID: u16 = 0x100;

/// FNV-1a over the elementary stream of one PES (its header left out, so a rewritten PTS does
/// not change it).
fn es_digest(pes: &[u8]) -> Option<u64> {
    if pes.len() < 9 || pes[..3] != [0, 0, 1] {
        return None;
    }
    let es = pes.get(9 + usize::from(pes[8])..)?;
    Some(es.iter().fold(0xcbf2_9ce4_8422_2325u64, |h, &x| {
        (h ^ u64::from(x)).wrapping_mul(0x0100_0000_01b3)
    }))
}

/// The digests of the pictures (video PES) pushed, in order (the last, possibly incomplete
/// one left out).
#[derive(Default)]
struct Pictures {
    pes: Vec<u8>,
    digests: Vec<u64>,
}

impl Pictures {
    fn push(&mut self, packet: &[u8; TS_PACKET_SIZE]) {
        let p = TsPacket::new(packet);
        if p.pid() != SOURCE_VIDEO_PID {
            return;
        }
        if p.pusi() {
            if let Some(d) = es_digest(&self.pes) {
                self.digests.push(d);
            }
            self.pes.clear();
        }
        if let Some(payload) = p.payload() {
            self.pes.extend_from_slice(payload);
        }
    }
}

/// The ffmpeg encoder that is the one source of the channel: live 25 fps H.264 with B-frames
/// and a keyframe every second, AAC, at a constant mux rate.
fn start_live_encoder(port: u16) -> gammity_e2e::process::ChildGuard {
    let child = Command::new("ffmpeg")
        .args(["-hide_banner", "-loglevel", "error", "-re"])
        .args(["-f", "lavfi", "-i", "testsrc2=size=320x180:rate=25"])
        .args(["-f", "lavfi", "-i", "sine=frequency=440:sample_rate=48000"])
        .args(["-c:v", "libx264", "-preset", "veryfast", "-g", "25"])
        .args(["-keyint_min", "25", "-sc_threshold", "0", "-bf", "2"])
        .args(["-b:v", "400k", "-maxrate", "400k", "-bufsize", "400k"])
        .args(["-pix_fmt", "yuv420p", "-c:a", "aac", "-b:a", "64k"])
        .args(["-muxrate", "700k", "-pes_payload_size", "0", "-f", "mpegts"])
        .arg(format!("udp://127.0.0.1:{port}?pkt_size=1316"))
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .spawn()
        .expect("spawn ffmpeg");
    gammity_e2e::process::ChildGuard(child)
}

/// Receives the encoder's datagrams, records the pictures of the source and sends every
/// datagram on to input `a` at once and to input `b` [`BACKUP_LAG`] later (two paths of
/// different length to one source).
struct LagRelay {
    stop: std::sync::Arc<std::sync::atomic::AtomicBool>,
    handles: Vec<std::thread::JoinHandle<()>>,
    source: std::sync::Arc<std::sync::Mutex<Pictures>>,
}

impl LagRelay {
    fn start(listen: u16, a: u16, b: u16) -> Self {
        use std::sync::atomic::{AtomicBool, Ordering};
        use std::sync::{Arc, Mutex, mpsc};
        let socket = std::net::UdpSocket::bind(("127.0.0.1", listen)).expect("bind relay");
        socket
            .set_read_timeout(Some(Duration::from_millis(100)))
            .expect("timeout");
        let stop = Arc::new(AtomicBool::new(false));
        let source = Arc::new(Mutex::new(Pictures::default()));
        let (tx, rx) = mpsc::channel::<(Instant, Vec<u8>)>();
        let mut handles = Vec::new();
        let flag = Arc::clone(&stop);
        handles.push(std::thread::spawn(move || {
            let out = std::net::UdpSocket::bind("127.0.0.1:0").expect("bind");
            while !flag.load(Ordering::Relaxed) {
                let Ok((at, data)) = rx.recv_timeout(Duration::from_millis(100)) else {
                    continue;
                };
                std::thread::sleep((at + BACKUP_LAG).saturating_duration_since(Instant::now()));
                let _ = out.send_to(&data, ("127.0.0.1", b));
            }
        }));
        let (flag, pictures) = (Arc::clone(&stop), Arc::clone(&source));
        handles.push(std::thread::spawn(move || {
            let out = std::net::UdpSocket::bind("127.0.0.1:0").expect("bind");
            let mut buf = vec![0u8; 4096];
            while !flag.load(Ordering::Relaxed) {
                let Ok(n) = socket.recv(&mut buf) else {
                    continue;
                };
                let at = Instant::now();
                let _ = out.send_to(&buf[..n], ("127.0.0.1", a));
                let _ = tx.send((at, buf[..n].to_vec()));
                let mut pictures = pictures.lock().expect("pictures");
                for packet in buf[..n].as_chunks::<TS_PACKET_SIZE>().0 {
                    pictures.push(packet);
                }
            }
        }));
        Self {
            stop,
            handles,
            source,
        }
    }

    /// The pictures of the source so far.
    fn source(&self) -> Vec<u64> {
        self.source.lock().expect("pictures").digests.clone()
    }
}

impl Drop for LagRelay {
    fn drop(&mut self) {
        self.stop.store(true, std::sync::atomic::Ordering::Relaxed);
        for h in self.handles.drain(..) {
            let _ = h.join();
        }
    }
}

/// `GET /api/v1/streams/s1/align`, its `align` block (`Null` on any error).
async fn align_block(g: &Gammity) -> Value {
    match http_get(
        g.http_port,
        "/api/v1/streams/s1/align",
        1 << 20,
        Duration::from_secs(2),
    )
    .await
    {
        Ok(r) if r.status == 200 => serde_json::from_slice::<Value>(&r.body)
            .map(|v| v["data"]["align"].clone())
            .unwrap_or(Value::Null),
        _ => Value::Null,
    }
}

/// An aligned stream (alone: no cluster) with `cover_backups` and two inputs of one live
/// source, `b` 5 s behind `a`, switched by hand a→b→a→b→a. The first switch to `b` waits
/// for it (its lag is not known yet); from then on the buffer holds the 5 s more. Every
/// switch joins the content at a keyframe: the pictures of the UDP output are exactly the
/// pictures of the source, in order, none repeated and none missing.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn switches_between_inputs_lagging_0_and_5_s_neither_repeat_nor_skip() {
    require_tool!("ffmpeg");
    let (encoder_port, a_port, b_port) = (
        gammity_e2e::process::udp_port(),
        gammity_e2e::process::udp_port(),
        gammity_e2e::process::udp_port(),
    );
    let relay = LagRelay::start(encoder_port, a_port, b_port);
    let _encoder = start_live_encoder(encoder_port);
    let rx = UdpCapture::start().await;
    let mut g = Gammity::start(json!([{
        "id": "s1",
        "inputs": [
            { "type": "udp", "id": "a", "address": "127.0.0.1", "port": a_port, "priority": 1 },
            { "type": "udp", "id": "b", "address": "127.0.0.1", "port": b_port, "priority": 2 }
        ],
        "align": { "min_s": 2, "max_s": 15, "cover_backups": true },
        "outputs": [udp_output(rx.port)]
    }]));
    let mut hls = HlsRecorder::default();
    wait_on_air(&mut g, &mut hls, "a", Duration::from_secs(30)).await;
    // Wait until b delivers too (it starts 5 s later).
    tokio::time::sleep(BACKUP_LAG + Duration::from_secs(4)).await;
    for to in ["b", "a", "b", "a"] {
        assert_eq!(
            post(
                g.http_port,
                "/api/v1/streams/s1/input",
                &json!({ "input": to })
            )
            .await,
            200
        );
        wait_on_air(&mut g, &mut hls, to, Duration::from_secs(20)).await;
        tokio::time::sleep(Duration::from_secs(12)).await;
        g.assert_alive();
        if to == "a" {
            let align = align_block(&g).await;
            let cover = align["cover_ms"].as_u64().unwrap_or(0);
            eprintln!("on a: cover {cover} ms, floor {} ms", align["floor_ms"]);
            assert!(
                cover.abs_diff(5000) <= 500,
                "on a the buffer covers the 5 s of b: {align}"
            );
        }
    }
    let log = g.log();
    let cap = rx.collect(1, &mut g).await;
    let source = relay.source();
    drop(relay);

    let joins = log
        .lines()
        .filter(|l| {
            l.contains("input switch")
                && (l.contains("join=keyframe") || l.contains("join=\"keyframe\""))
        })
        .count();
    assert_eq!(
        joins, 4,
        "every switch joins the content at a keyframe\n{log}"
    );

    let mut out = Pictures::default();
    for packet in cap.data.as_chunks::<TS_PACKET_SIZE>().0 {
        out.push(packet);
    }
    let index: std::collections::HashMap<u64, usize> =
        source.iter().enumerate().map(|(k, &d)| (d, k)).collect();
    let at: Vec<usize> = out
        .digests
        .iter()
        .map(|d| {
            *index
                .get(d)
                .expect("every output picture is a source picture")
        })
        .collect();
    eprintln!(
        "{} source pictures, {} output pictures (source {}..{})",
        source.len(),
        at.len(),
        at.first().copied().unwrap_or(0),
        at.last().copied().unwrap_or(0)
    );
    assert!(at.len() > 25 * 40, "{} pictures out", at.len());
    let breaks: Vec<(usize, usize)> = at
        .windows(2)
        .filter(|w| w[1] != w[0] + 1)
        .map(|w| (w[0], w[1]))
        .collect();
    assert!(
        breaks.is_empty(),
        "pictures repeated or missing (source index before, after): {breaks:?}"
    );
    let a = analyze(&cap.data);
    assert!(a.cc_errors.is_empty(), "CC errors {:?}", a.cc_errors);
}
