//! Fallback picture and video through the transcoder (task 13.12), with the real ffmpeg of this
//! machine.
//!
//! Stream `src` has a UDP main input (an ffmpeg process in the test sends a broadcast-like
//! program: H.264 on PID 0x1E1, AAC `eng` on 0x1E2, MP2 `dut` on 0x1E3, service 7) and a
//! fallback with the lowest priority: an `image` slate (1280x720, one MP2 track) or a looping
//! `file` (720x576 4:3 H.264, one AAC track, ffmpeg's default PIDs; a 5 s clip, so it loops
//! while on air). Every PID, the track count,
//! the program number and the picture size differ from the main.
//!
//! With transcoding, transcoder `t` reads `src` and makes two renditions (`hd`, `ld`), each a
//! stream with an HLS output; `hd` lists `ld` as a variant (an ABR ladder). The test stops the
//! main (kills the sender), waits for the fallback, starts the main again and checks, per
//! phase (main, fallback, main again), per rendition and per segment with `ffprobe`:
//!
//! - the same streams: codec, picture size, PIDs (no PMT change on failover);
//! - every audio track has packets (silence is generated for an audio track the fallback lacks);
//! - the HLS ladder stays aligned (equal `EXTINF` per media sequence number and the same first
//!   video PTS of a segment in both renditions, the checks of task 13.9);
//! - the worker is not restarted;
//! - `src` returns to the main within `return_after_s` (plus the time the main needs to be
//!   healthy again).
//!
//! Without transcoding, `src` itself has the HLS output: the fallback must play with audio and
//! the stream must return to the main in time.
//!
//! Skipped when there is no ffmpeg with libx264 or no ffprobe. Slow (about a minute per test):
//! in the slow set of `.config/nextest.toml`.

#![allow(clippy::unwrap_used, clippy::expect_used)]

mod common;

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use axum::http::StatusCode;
use common::Server;
use serde_json::Value;

/// Seconds the main must be healthy before `src` returns to it.
const RETURN_AFTER_S: u64 = 3;

/// Length of the fallback video: shorter than the time the test stays on the fallback, so the
/// file loops on air. A loop of the input on air once held back its video (and the PCR) until
/// the timestamps passed the old ones again, which only showed when the loop of the 20 s clip
/// it used before happened to fall into the fallback phase (on a loaded machine).
const FALLBACK_S: u32 = 5;

fn has_tools() -> bool {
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
    x264 && probe
}

/// Runs ffmpeg with `args`; panics with stderr when it fails.
fn ffmpeg(args: &[&str]) {
    let out = Command::new("ffmpeg")
        .args(["-hide_banner", "-v", "error", "-y"])
        .args(args)
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "ffmpeg {args:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
}

/// The main program: 30 s, looped by the sender.
fn main_source(dir: &Path) -> PathBuf {
    let path = dir.join("main.ts");
    ffmpeg(&[
        "-f",
        "lavfi",
        "-i",
        "testsrc2=size=640x360:rate=25:duration=30",
        "-f",
        "lavfi",
        "-i",
        "sine=frequency=440:sample_rate=48000:duration=30",
        "-f",
        "lavfi",
        "-i",
        "sine=frequency=880:sample_rate=48000:duration=30",
        "-map",
        "0:v",
        "-map",
        "1:a",
        "-map",
        "2:a",
        "-c:v",
        "libx264",
        "-preset",
        "ultrafast",
        "-g",
        "50",
        "-c:a:0",
        "aac",
        "-c:a:1",
        "mp2",
        "-ac",
        "2",
        "-metadata:s:a:0",
        "language=eng",
        "-metadata:s:a:1",
        "language=dut",
        "-streamid",
        "0:0x1E1",
        "-streamid",
        "1:0x1E2",
        "-streamid",
        "2:0x1E3",
        "-mpegts_service_id",
        "7",
        "-mpegts_pmt_start_pid",
        "0x40",
        "-f",
        "mpegts",
        path.to_str().unwrap(),
    ]);
    path
}

/// The fallback video: a different picture, size (4:3 SD), PIDs and a single AAC track. Only
/// [`FALLBACK_S`] long, so it loops while it is on air (also while it waits as warm standby).
fn fallback_video(dir: &Path) -> PathBuf {
    let path = dir.join("fallback.ts");
    ffmpeg(&[
        "-f",
        "lavfi",
        "-i",
        &format!("smptebars=size=720x576:rate=25:duration={FALLBACK_S}"),
        "-f",
        "lavfi",
        "-i",
        &format!("sine=frequency=1000:sample_rate=48000:duration={FALLBACK_S}"),
        "-c:v",
        "libx264",
        "-preset",
        "ultrafast",
        "-g",
        "25",
        "-c:a",
        "aac",
        "-f",
        "mpegts",
        path.to_str().unwrap(),
    ]);
    path
}

/// The slate picture.
fn slate(dir: &Path) -> PathBuf {
    let path = dir.join("slate.png");
    ffmpeg(&[
        "-f",
        "lavfi",
        "-i",
        "color=c=navy:s=320x180",
        "-frames:v",
        "1",
        path.to_str().unwrap(),
    ]);
    path
}

/// A free UDP port on loopback.
fn free_udp_port() -> u16 {
    std::net::UdpSocket::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port()
}

/// The sender of the main: ffmpeg plays the file in real time to UDP.
struct Sender {
    child: Child,
}

impl Sender {
    fn start(file: &Path, port: u16) -> Self {
        let child = Command::new("ffmpeg")
            .args([
                "-hide_banner",
                "-v",
                "error",
                "-re",
                "-stream_loop",
                "-1",
                "-i",
            ])
            .arg(file)
            .args(["-map", "0", "-c", "copy", "-f", "mpegts"])
            .args(["-mpegts_service_id", "7", "-mpegts_pmt_start_pid", "0x40"])
            .arg(format!("udp://127.0.0.1:{port}?pkt_size=1316"))
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        Self { child }
    }
}

impl Drop for Sender {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Fallback {
    Image,
    File,
}

struct Setup {
    dir: PathBuf,
    main: PathBuf,
    port: u16,
}

fn setup(tag: &str) -> Setup {
    let dir = std::env::temp_dir().join(format!("gammity-fb-{tag}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let main = main_source(&dir);
    Setup {
        port: free_udp_port(),
        main,
        dir,
    }
}

fn fallback_input(s: &Setup, fallback: Fallback) -> String {
    match fallback {
        Fallback::Image => format!(
            r#"{{ "type": "image", "id": "fallback", "path": "{}", "width": 1280, "height": 720,
                 "fps": 25, "audio": true, "audio_codec": "mp2" }}"#,
            slate(&s.dir).display()
        ),
        Fallback::File => format!(
            r#"{{ "type": "file", "id": "fallback", "path": "{}", "loop": true }}"#,
            fallback_video(&s.dir).display()
        ),
    }
}

fn src_stream(s: &Setup, fallback: Fallback, outputs: &str) -> String {
    format!(
        r#"{{ "id": "src",
             "backup": {{ "return_after_s": {RETURN_AFTER_S}, "down_after_s": 1, "warm_standby": true }},
             "inputs": [
               {{ "type": "udp", "id": "main", "address": "127.0.0.1", "port": {port} }},
               {fallback}
             ],
             "outputs": [{outputs}] }}"#,
        port = s.port,
        fallback = fallback_input(s, fallback),
    )
}

fn transcoded_config(s: &Setup, fallback: Fallback) -> String {
    let rendition = |id: &str, variants: &str| {
        format!(
            r#"{{ "id": "{id}",
                 "inputs": [{{ "type": "transcode", "id": "tc", "transcoder": "t", "rendition": "{id}" }}],
                 "outputs": [{{ "type": "hls", "id": "hls", "segment_s": 2, "window": 8 {variants} }}] }}"#
        )
    };
    format!(
        r#"{{ "version": 1,
          "transcoders": [{{
            "id": "t", "source": "src", "hw": "none", "gop_s": 2,
            "renditions": [
              {{ "id": "hd", "video": {{ "codec": "h264", "height": 360, "bitrate_kbps": 700, "preset": "ultrafast" }} }},
              {{ "id": "ld", "video": {{ "codec": "h264", "height": 180, "bitrate_kbps": 250, "preset": "ultrafast" }} }}
            ]
          }}],
          "streams": [ {src}, {hd}, {ld} ] }}"#,
        src = src_stream(s, fallback, r#"{ "type": "http_ts", "id": "http" }"#),
        hd = rendition("hd", r#", "variants": ["ld"]"#),
        ld = rendition("ld", ""),
    )
}

fn plain_config(s: &Setup, fallback: Fallback) -> String {
    format!(
        r#"{{ "version": 1, "streams": [ {src} ] }}"#,
        src = src_stream(
            s,
            fallback,
            r#"{ "type": "hls", "id": "hls", "segment_s": 2, "window": 8 }"#
        ),
    )
}

// ---------------------------------------------------------------------------------------------
// Playlists and segments
// ---------------------------------------------------------------------------------------------

/// What a media playlist lists: `sequence -> (EXTINF line, URI)`.
fn media(text: &str) -> BTreeMap<u64, (String, String)> {
    let first: u64 = text
        .lines()
        .find_map(|l| l.strip_prefix("#EXT-X-MEDIA-SEQUENCE:"))
        .expect("media sequence")
        .parse()
        .unwrap();
    let mut out = BTreeMap::new();
    let mut inf = None;
    let mut seq = first;
    for line in text.lines() {
        if line.starts_with("#EXTINF:") {
            inf = Some(line.to_owned());
        } else if !line.starts_with('#')
            && !line.trim().is_empty()
            && let Some(i) = inf.take()
        {
            out.insert(seq, (i, line.trim().to_owned()));
            seq += 1;
        }
    }
    out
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

/// One segment as `ffprobe` sees it.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Shape {
    /// `(type, codec, width x height, PID)` per stream, in PID order.
    streams: Vec<(String, String, String, String)>,
    /// Packets per audio stream.
    audio_packets: Vec<u64>,
}

fn probe(path: &Path) -> Shape {
    let out = Command::new("ffprobe")
        .args([
            "-v",
            "error",
            "-count_packets",
            "-show_entries",
            "stream=codec_type,codec_name,width,height,id,nb_read_packets",
            "-of",
            "json",
        ])
        .arg(path)
        .output()
        .unwrap();
    assert!(out.status.success(), "ffprobe {}", path.display());
    let v: Value = serde_json::from_slice(&out.stdout).unwrap();
    let mut streams = Vec::new();
    let mut audio = Vec::new();
    let mut list: Vec<Value> = v["streams"].as_array().cloned().unwrap_or_default();
    list.sort_by_key(|s| s["id"].as_str().unwrap_or("").to_owned());
    for s in &list {
        let kind = s["codec_type"].as_str().unwrap_or("").to_owned();
        let size = match (s["width"].as_u64(), s["height"].as_u64()) {
            (Some(w), Some(h)) => format!("{w}x{h}"),
            _ => String::new(),
        };
        if kind == "audio" {
            audio.push(
                s["nb_read_packets"]
                    .as_str()
                    .and_then(|n| n.parse().ok())
                    .unwrap_or(0),
            );
        }
        streams.push((
            kind,
            s["codec_name"].as_str().unwrap_or("").to_owned(),
            size,
            s["id"].as_str().unwrap_or("").to_owned(),
        ));
    }
    Shape {
        streams,
        audio_packets: audio,
    }
}

/// The renditions (or the plain stream) and their media playlists.
fn playlists(transcoded: bool) -> Vec<(&'static str, &'static str)> {
    if transcoded {
        vec![
            ("hd", "/hls/hd/media.m3u8"),
            ("ld", "/hls/hd/v/ld/media.m3u8"),
        ]
    } else {
        vec![("src", "/hls/src/index.m3u8")]
    }
}

/// The newest `count` segments that every playlist lists, after `after` (a sequence number).
/// Checks the 13.9 alignment on the way: equal `EXTINF` per sequence and equal first video PTS.
/// Returns `name -> [(sequence, Shape)]`.
async fn sample(
    server: &Server,
    transcoded: bool,
    after: u64,
    count: usize,
    dir: &Path,
    phase: &str,
) -> (u64, BTreeMap<&'static str, Vec<(u64, Shape)>>) {
    let base = format!("http://{}", server.addr);
    let lists = playlists(transcoded);
    let deadline = Instant::now() + Duration::from_secs(60);
    loop {
        let mut parsed = Vec::new();
        for (_, path) in &lists {
            let r = server.get(path).await;
            assert_eq!(r.status, StatusCode::OK, "{path}: {}", r.text);
            parsed.push(media(&r.text));
        }
        // Alignment of the ladder: same EXTINF per common sequence number.
        for (i, other) in parsed.iter().enumerate().skip(1) {
            for (seq, (inf, _)) in other {
                if let Some((mine, _)) = parsed[0].get(seq) {
                    assert_eq!(
                        mine, inf,
                        "{phase}: {} segment {seq} has another duration",
                        lists[i].0
                    );
                }
            }
        }
        let common: Vec<u64> = parsed[0]
            .keys()
            .copied()
            .filter(|s| *s > after && parsed.iter().all(|p| p.contains_key(s)))
            .collect();
        if common.len() >= count {
            let take = &common[common.len() - count..];
            let mut out: BTreeMap<&'static str, Vec<(u64, Shape)>> = BTreeMap::new();
            for seq in take {
                let mut starts = Vec::new();
                for ((name, path), list) in lists.iter().zip(&parsed) {
                    let uri = &list[seq].1;
                    let dir_of = &path[..=path.rfind('/').unwrap()];
                    let url = if uri.starts_with("http") {
                        uri.clone()
                    } else {
                        format!("{base}{dir_of}{uri}")
                    };
                    let data = fetch(&url).await;
                    starts.push(first_video_pts(&data));
                    let file = dir.join(format!("{phase}-{name}-{seq}.ts"));
                    std::fs::write(&file, &data).unwrap();
                    out.entry(name).or_default().push((*seq, probe(&file)));
                }
                if transcoded {
                    assert!(starts[0].is_some(), "{phase}: no video in segment {seq}");
                    assert!(
                        starts.iter().all(|s| *s == starts[0]),
                        "{phase}: segment {seq} starts at different PTS: {starts:?}"
                    );
                }
            }
            return (*take.last().unwrap(), out);
        }
        assert!(
            Instant::now() < deadline,
            "{phase}: not enough new segments after {after}: {:?}",
            parsed.iter().map(|p| p.keys().last()).collect::<Vec<_>>()
        );
        tokio::time::sleep(Duration::from_millis(500)).await;
    }
}

async fn active_input(server: &Server, stream: &str) -> String {
    server.row(stream).await["active_input"]["id"]
        .as_str()
        .unwrap_or("")
        .to_owned()
}

async fn wait_active(server: &Server, stream: &str, want: &str, within: Duration) -> Duration {
    let start = Instant::now();
    loop {
        if active_input(server, stream).await == want {
            return start.elapsed();
        }
        assert!(
            start.elapsed() < within,
            "{stream} is not on {want}: {}",
            server.row(stream).await
        );
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

async fn transcoder(server: &Server) -> Value {
    server.get("/api/v1/transcoders/t").await.json()["data"].clone()
}

/// Every audio stream of every sampled segment has packets.
fn assert_audio(phase: &str, samples: &BTreeMap<&'static str, Vec<(u64, Shape)>>) {
    for (name, segs) in samples {
        for (seq, shape) in segs {
            assert!(
                !shape.audio_packets.is_empty() && shape.audio_packets.iter().all(|n| *n > 0),
                "{phase}: {name} segment {seq} lacks audio: {shape:?}"
            );
        }
    }
}

async fn run(fallback: Fallback, transcoded: bool) {
    if !has_tools() {
        eprintln!("skipped: no ffmpeg with libx264 or no ffprobe");
        return;
    }
    let tag = format!(
        "{}-{}",
        if fallback == Fallback::Image {
            "img"
        } else {
            "file"
        },
        if transcoded { "tc" } else { "plain" }
    );
    let s = setup(&tag);
    let mut sender = Some(Sender::start(&s.main, s.port));
    let text = if transcoded {
        transcoded_config(&s, fallback)
    } else {
        plain_config(&s, fallback)
    };
    let server = Server::start(&format!("fb-{tag}"), &text).await;

    // On the main, delivering (the first start runs the capability probe).
    wait_active(&server, "src", "main", Duration::from_secs(60)).await;
    if transcoded {
        let deadline = Instant::now() + Duration::from_secs(180);
        loop {
            let r = server.get("/hls/hd/index.m3u8").await;
            if r.status == StatusCode::OK && r.text.contains("v/ld/media.m3u8") {
                break;
            }
            assert!(
                Instant::now() < deadline,
                "the ladder is not complete: {} {} {}",
                r.status,
                r.text,
                transcoder(&server).await
            );
            tokio::time::sleep(Duration::from_millis(500)).await;
        }
    } else {
        let deadline = Instant::now() + Duration::from_secs(60);
        while server.get("/hls/src/index.m3u8").await.status != StatusCode::OK {
            assert!(Instant::now() < deadline, "no playlist");
            tokio::time::sleep(Duration::from_millis(500)).await;
        }
    }
    let (last, on_main) = sample(&server, transcoded, 0, 2, &s.dir, "main").await;
    assert_audio("main", &on_main);
    let restarts = if transcoded {
        transcoder(&server).await["restarts"].as_u64().unwrap_or(0)
    } else {
        0
    };

    // Stop the main: the fallback takes over.
    drop(sender.take());
    let took = wait_active(&server, "src", "fallback", Duration::from_secs(15)).await;
    let fallback_since = Instant::now();
    eprintln!("{tag}: on the fallback after {took:?}");
    // Segments made entirely during the fallback: skip the switch segment and one more.
    let (switch_seq, _) = sample(&server, transcoded, last, 1, &s.dir, "switch").await;
    let (last, on_fallback) =
        sample(&server, transcoded, switch_seq + 1, 2, &s.dir, "fallback").await;
    assert_eq!(active_input(&server, "src").await, "fallback");
    assert_audio("fallback", &on_fallback);
    if transcoded {
        for (name, segs) in &on_fallback {
            let want = &on_main[name][0].1.streams;
            for (seq, shape) in segs {
                assert_eq!(
                    &shape.streams, want,
                    "fallback: {name} segment {seq} differs from the main"
                );
            }
        }
    }

    // The main comes back.
    let _sender = Sender::start(&s.main, s.port);
    let took = wait_active(
        &server,
        "src",
        "main",
        Duration::from_secs(RETURN_AFTER_S + 15),
    )
    .await;
    eprintln!("{tag}: back on the main after {took:?}");
    assert!(
        took <= Duration::from_secs(RETURN_AFTER_S + 6),
        "returned to the main after {took:?}"
    );
    let (switch_seq, _) = sample(&server, transcoded, last, 1, &s.dir, "return").await;
    let (_, back) = sample(&server, transcoded, switch_seq + 1, 2, &s.dir, "back").await;
    assert_audio("back", &back);
    if transcoded {
        for (name, segs) in &back {
            let want = &on_main[name][0].1.streams;
            for (seq, shape) in segs {
                assert_eq!(
                    &shape.streams, want,
                    "back: {name} segment {seq} differs from the main"
                );
            }
        }
        let t = transcoder(&server).await;
        // One fold per loop of the fallback while it was on air (and one spare): a jump is
        // folded once, never again and again. (Counted up to now, a bound on the time the
        // fallback was on air.)
        let on_fallback = fallback_since.elapsed().as_secs();
        let loops = on_fallback / u64::from(FALLBACK_S) + 1;
        let jumps = t["stats"]["timeline_jumps"]
            .as_u64()
            .expect("timeline_jumps");
        assert!(
            jumps <= loops + 1,
            "{jumps} timeline jumps for at most {loops} loops of the fallback: {t}"
        );
        assert_eq!(
            t["restarts"].as_u64().unwrap_or(0),
            restarts,
            "the worker restarted during the failover: {t}"
        );
        assert_eq!(t["state"], "running", "{t}");
    }
    eprintln!("{tag}: main {on_main:?}\nfallback {on_fallback:?}\nback {back:?}");
    drop(server);
    let _ = std::fs::remove_dir_all(&s.dir);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_image_fallback_goes_through_the_transcoder() {
    run(Fallback::Image, true).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_file_fallback_goes_through_the_transcoder() {
    run(Fallback::File, true).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_image_fallback_plays_without_transcoding() {
    run(Fallback::Image, false).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_file_fallback_plays_without_transcoding() {
    run(Fallback::File, false).await;
}
