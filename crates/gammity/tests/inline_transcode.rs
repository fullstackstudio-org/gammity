//! Inline stream transcoding (AD-75, package 13.13b.2) on one node, end to end: real
//! `gammity run` processes on loopback (`support/link.rs`) with the fake transcoding backend
//! (`GAMMITY_TRANSCODE_BACKEND=fake:{}`: the worker echoes its source to every rendition, no
//! ffmpeg needed), so the engine runs the lowered config of a stream with `transcode`:
//!
//! - one rendition: the stream's own bus carries the worker's TS, the transcoder names the
//!   stream it belongs to;
//! - three renditions with an HLS output: an ABR ladder whose media playlists number their
//!   segments alike;
//! - a switch between two inputs of the stream happens in front of the worker, which is not
//!   restarted; a looping fallback file takes over when the main input dies, through the
//!   transcoder;
//! - switching transcoding on, off and on again (also 100 times) leaves no transcoder, part,
//!   socket or file descriptor behind and keeps the play URL;
//! - `transcode.record` `"output"` and `"source"` record into the archive named after the
//!   stream;
//! - an on-demand stream wakes its whole chain through the ladder.
//!
//! The last test runs the real ffmpeg of the machine (skipped without ffmpeg with libx264 and
//! ffprobe): a 720p test pattern, two renditions, the play URL carries the primary rendition,
//! the HLS master lists both, and a killed ffmpeg comes back.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::needless_pass_by_value
)]

mod support;

use std::collections::BTreeMap;
use std::io::{Read, Write};
use std::net::{SocketAddr, TcpStream, UdpSocket};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use serde_json::{Value, json};
use support::cluster::{free_port, get, send};
use support::link::{LinkNode, LinkRig, Ports, fixture, wait_until};

const FAKE: [(&str, &str); 1] = [("GAMMITY_TRANSCODE_BACKEND", "fake:{}")];
const LONG: Duration = Duration::from_secs(30);

fn file(id: &str) -> Value {
    json!({ "type": "file", "id": id, "path": fixture("h264_aac_spts.ts") })
}

fn rendition(id: &str, height: u32, kbps: u32) -> Value {
    json!({ "id": id, "video": { "codec": "h264", "height": height, "bitrate_kbps": kbps } })
}

fn ladder() -> Value {
    json!([
        rendition("hd", 720, 2000),
        rendition("sd", 360, 800),
        rendition("ld", 240, 400)
    ])
}

/// One gammity process with the fake backend, the API and the play routes on one listener.
fn node(rig: &LinkRig, name: &str, streams: Value) -> LinkNode {
    node_with(rig, name, streams, &json!({}), &FAKE)
}

fn node_with(
    rig: &LinkRig,
    name: &str,
    streams: Value,
    extra: &Value,
    env: &[(&str, &str)],
) -> LinkNode {
    LinkNode::start_full(
        rig.root(),
        name,
        Ports::new(),
        json!({}),
        streams,
        &json!(["api", "play"]),
        extra,
        env,
    )
}

fn transcoder(n: &LinkNode, id: &str) -> Value {
    n.data(&format!("/api/v1/transcoders/{id}"))
}

fn transcoder_ids(n: &LinkNode) -> Vec<String> {
    n.data("/api/v1/transcoders")
        .as_array()
        .map(|l| {
            l.iter()
                .filter_map(|t| t["id"].as_str().map(str::to_owned))
                .collect()
        })
        .unwrap_or_default()
}

fn stream_ids(n: &LinkNode) -> Vec<String> {
    n.data("/api/v1/streams?parts=true")
        .as_array()
        .map(|l| {
            l.iter()
                .filter_map(|s| s["id"].as_str().map(str::to_owned))
                .collect()
        })
        .unwrap_or_default()
}

fn running(n: &LinkNode, id: &str) -> bool {
    transcoder(n, id)["state"] == "running"
}

/// A play path as text when it answers 200.
fn text(n: &LinkNode, path: &str) -> Option<String> {
    get(n.api(), path, &[])
        .filter(|r| r.status == 200)
        .map(|r| r.body)
}

/// The first `want` bytes of the body of an endless play path (HTTP-TS).
fn ts_sample(addr: SocketAddr, path: &str, want: usize) -> Option<Vec<u8>> {
    let mut tcp = TcpStream::connect_timeout(&addr, Duration::from_secs(2)).ok()?;
    tcp.set_read_timeout(Some(Duration::from_secs(5))).ok()?;
    tcp.write_all(
        // HTTP/1.0: the body comes without chunked framing.
        format!("GET {path} HTTP/1.0\r\nHost: 127.0.0.1\r\n\r\n").as_bytes(),
    )
    .ok()?;
    let mut buf = Vec::new();
    let deadline = Instant::now() + Duration::from_secs(10);
    let mut chunk = [0u8; 16384];
    while Instant::now() < deadline {
        let n = tcp.read(&mut chunk).ok()?;
        if n == 0 {
            return None;
        }
        buf.extend_from_slice(&chunk[..n]);
        if let Some(i) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
            if buf.get(8..13) != Some(b" 200 ") {
                return None;
            }
            if buf.len() >= i + 4 + want {
                return Some(buf[i + 4..i + 4 + want].to_vec());
            }
        }
    }
    None
}

/// Whether `bytes` is aligned transport stream (a sync byte every 188 bytes).
fn is_ts(bytes: &[u8]) -> bool {
    let start = bytes.iter().position(|b| *b == 0x47).unwrap_or(0);
    let (packets, _) = bytes[start..].as_chunks::<188>();
    packets.len() > 10 && packets.iter().all(|p| p[0] == 0x47)
}

/// `(media sequence -> EXTINF)` of a media playlist.
fn segments(playlist: &str) -> BTreeMap<u64, String> {
    let mut seq: u64 = playlist
        .lines()
        .find_map(|l| l.strip_prefix("#EXT-X-MEDIA-SEQUENCE:"))
        .and_then(|v| v.trim().parse().ok())
        .unwrap_or(0);
    let mut out = BTreeMap::new();
    let mut duration: Option<String> = None;
    for line in playlist.lines() {
        if let Some(d) = line.strip_prefix("#EXTINF:") {
            duration = Some(d.split(',').next().unwrap_or("").to_owned());
        } else if !line.starts_with('#') && !line.is_empty() {
            if let Some(d) = duration.take() {
                out.insert(seq, d);
            }
            seq += 1;
        }
    }
    out
}

/// The media playlists of the master of `base` (`/hls/tv`), when all of them answer.
fn ladder_playlists(n: &LinkNode, base: &str) -> Option<Vec<String>> {
    let master = text(n, &format!("{base}/index.m3u8"))?;
    if !master.contains("#EXT-X-STREAM-INF") {
        return None;
    }
    master
        .lines()
        .filter(|l| !l.starts_with('#') && !l.is_empty())
        .map(|uri| text(n, &format!("{base}/{uri}")))
        .collect()
}

#[test]
fn one_rendition_is_the_stream_itself() {
    let rig = LinkRig::new("inline-one");
    let n = node(
        &rig,
        "n",
        json!([{
            "id": "tv", "name": "TV One",
            "inputs": [file("f")],
            "transcode": { "renditions": [rendition("hd", 720, 2000)] },
            "outputs": [{ "type": "http_ts", "id": "ts" }]
        }]),
    );
    wait_until("the worker runs", LONG, || running(&n, "tv~transcode"));
    let t = transcoder(&n, "tv~transcode");
    assert_eq!(t["stream"], "tv", "{t}");
    assert_eq!(t["source"], "tv~source", "{t}");
    wait_until("tv is on air from the worker", LONG, || {
        let row = n.row("tv");
        // The row of the stream shows the input of its source part (AD-75 facade).
        row["status"] == "onair" && row["active_input"]["id"] == "f"
    });
    assert!(n.on_air("tv~source"));
    // The play URL of the stream carries the worker's TS.
    let bytes = ts_sample(n.api(), "/play/tv", 188 * 200).expect("/play/tv");
    assert!(is_ts(&bytes));
    let t = transcoder(&n, "tv~transcode");
    assert!(t["renditions"][0]["bytes"].as_u64().unwrap() > 0, "{t}");
    // A transcoder of `transcoders[]` names no stream.
    assert!(t["stream"].is_string());
}

#[test]
fn three_renditions_make_an_aligned_ladder() {
    let rig = LinkRig::new("inline-ladder");
    let n = node(
        &rig,
        "n",
        json!([{
            "id": "tv", "inputs": [file("f")],
            "transcode": { "gop_s": 2, "renditions": ladder() },
            "outputs": [{ "type": "hls", "id": "hls", "segment_s": 2, "window": 6 }]
        }]),
    );
    wait_until("the worker runs", LONG, || running(&n, "tv~transcode"));
    let deadline = Instant::now() + LONG;
    let lists = loop {
        match ladder_playlists(&n, "/hls/tv") {
            Some(l) if l.len() == 3 && l.iter().all(|p| segments(p).len() >= 2) => break l,
            _ => {}
        }
        assert!(
            Instant::now() < deadline,
            "no ladder: master {:?}, {:?} {:?} {:?}",
            text(&n, "/hls/tv/index.m3u8"),
            get(n.api(), "/hls/tv/media.m3u8", &[]).map(|r| (r.status, r.body)),
            get(n.api(), "/hls/tv/v/tv~sd/media.m3u8", &[]).map(|r| (r.status, r.body)),
            get(n.api(), "/hls/tv/v/tv~ld/media.m3u8", &[]).map(|r| (r.status, r.body)),
        );
        std::thread::sleep(Duration::from_millis(200));
    };
    // Equal segments carry equal numbers in every rendition.
    let numbered: Vec<BTreeMap<u64, String>> = lists.iter().map(|p| segments(p)).collect();
    let common: Vec<u64> = numbered[0]
        .keys()
        .filter(|k| numbered.iter().all(|m| m.contains_key(k)))
        .copied()
        .collect();
    assert!(!common.is_empty(), "{lists:#?}");
    for k in &common {
        let first = &numbered[0][k];
        assert!(
            numbered.iter().all(|m| &m[k] == first),
            "segment {k} differs: {lists:#?}"
        );
    }
    // The member renditions are parts of the stream.
    for id in ["tv~sd", "tv~ld", "tv~source"] {
        assert!(n.on_air(id), "{id}: {}", n.row(id));
    }
}

#[test]
fn an_input_switch_happens_in_front_of_the_worker() {
    let rig = LinkRig::new("inline-switch");
    let n = node(
        &rig,
        "n",
        json!([{
            "id": "tv",
            "inputs": [file("a"), file("b")],
            "processing": { "timestamps": "passthrough" },
            "transcode": { "renditions": [rendition("hd", 720, 2000)] },
            "outputs": [{ "type": "http_ts", "id": "ts" }]
        }]),
    );
    wait_until("the worker runs", LONG, || running(&n, "tv~transcode"));
    wait_until("tv is on air", LONG, || n.on_air("tv"));
    let before = transcoder(&n, "tv~transcode");
    let jumps = before["stats"]["timeline_jumps"].as_u64().unwrap();
    let r = send(
        n.api(),
        "POST",
        "/api/v1/streams/tv/input",
        Some(&json!({ "input": "b" })),
        &[],
    )
    .unwrap();
    assert_eq!(r.status, 200, "{}", r.body);
    wait_until("the source part is on b", LONG, || {
        n.row("tv~source")["active_input"]["id"] == "b"
    });
    wait_until("the worker folded the jump", LONG, || {
        transcoder(&n, "tv~transcode")["stats"]["timeline_jumps"]
            .as_u64()
            .unwrap()
            > jumps
    });
    std::thread::sleep(Duration::from_secs(2));
    let after = transcoder(&n, "tv~transcode");
    assert_eq!(after["restarts"], 0, "{after}");
    assert_eq!(after["stats"]["starts"], 1, "{after}");
    assert_eq!(after["state"], "running");
    assert!(n.on_air("tv"), "{}", n.row("tv"));
}

/// Sends the fixture to `port` on loopback until `stop`, about 2 Mbit/s.
fn udp_sender(port: u16, stop: Arc<AtomicBool>) -> std::thread::JoinHandle<()> {
    let data = std::fs::read(fixture("h264_aac_spts.ts")).unwrap();
    std::thread::spawn(move || {
        let socket = UdpSocket::bind("127.0.0.1:0").unwrap();
        while !stop.load(Ordering::Relaxed) {
            for chunk in data.chunks(1316) {
                if stop.load(Ordering::Relaxed) {
                    return;
                }
                let _ = socket.send_to(chunk, ("127.0.0.1", port));
                std::thread::sleep(Duration::from_millis(4));
            }
        }
    })
}

#[test]
fn the_fallback_goes_through_the_transcoder() {
    let rig = LinkRig::new("inline-fallback");
    let port = free_port();
    let stop = Arc::new(AtomicBool::new(false));
    let sender = udp_sender(port, Arc::clone(&stop));
    let n = node(
        &rig,
        "n",
        json!([{
            "id": "tv",
            "backup": { "down_after_s": 1, "return_after_s": 1, "warm_standby": true },
            "inputs": [
                { "type": "udp", "id": "main", "address": "127.0.0.1", "port": port, "timeout_s": 1 },
                { "type": "file", "id": "slate", "path": fixture("h264_aac_spts.ts") }
            ],
            "transcode": { "renditions": [rendition("hd", 720, 2000)] },
            "outputs": [{ "type": "http_ts", "id": "ts" }]
        }]),
    );
    wait_until("the worker runs", LONG, || running(&n, "tv~transcode"));
    wait_until("the source part is on its main input", LONG, || {
        n.row("tv~source")["active_input"]["id"] == "main"
    });
    wait_until("tv is on air", LONG, || n.on_air("tv"));
    // The main input dies: the fallback goes out, through the same worker.
    stop.store(true, Ordering::Relaxed);
    sender.join().unwrap();
    wait_until("the source part is on the fallback", LONG, || {
        n.row("tv~source")["active_input"]["id"] == "slate"
    });
    std::thread::sleep(Duration::from_secs(2));
    assert!(n.on_air("tv"), "{}", n.row("tv"));
    assert_eq!(n.row("tv")["active_input"]["id"], "slate");
    let t = transcoder(&n, "tv~transcode");
    assert_eq!(t["restarts"], 0, "{t}");
    assert!(is_ts(&ts_sample(n.api(), "/play/tv", 188 * 100).unwrap()));
    // The main input is back: the stream returns to it, still through the same worker.
    stop.store(false, Ordering::Relaxed);
    let sender = udp_sender(port, Arc::clone(&stop));
    wait_until("the source part is back on main", LONG, || {
        n.row("tv~source")["active_input"]["id"] == "main"
    });
    assert_eq!(transcoder(&n, "tv~transcode")["restarts"], 0);
    stop.store(true, Ordering::Relaxed);
    sender.join().unwrap();
}

fn transcoded(on: bool) -> Value {
    let mut s = json!({
        "id": "tv", "inputs": [file("f")],
        "outputs": [{ "type": "http_ts", "id": "ts" }]
    });
    if on {
        s["transcode"] =
            json!({ "renditions": [rendition("hd", 720, 2000), rendition("sd", 360, 800)] });
    }
    s
}

fn set_transcode(n: &LinkNode, on: bool) {
    n.edit(|c| c["streams"] = json!([transcoded(on)]));
}

fn is_lowered(n: &LinkNode, on: bool) -> bool {
    let streams = stream_ids(n);
    let transcoders = transcoder_ids(n);
    if on {
        streams.iter().any(|s| s == "tv~source")
            && streams.iter().any(|s| s == "tv~sd")
            && transcoders.iter().any(|t| t == "tv~transcode")
    } else {
        streams == ["tv"] && transcoders.is_empty()
    }
}

/// Open file descriptors of process `pid` (Linux only).
fn open_fds(pid: u32) -> Option<usize> {
    std::fs::read_dir(format!("/proc/{pid}/fd"))
        .ok()
        .map(Iterator::count)
}

fn sockets(n: &LinkNode) -> usize {
    std::fs::read_dir(n.data_dir().join("run").join("transcode"))
        .map(|d| {
            d.filter_map(Result::ok)
                .filter(|e| e.path().extension().is_some_and(|x| x == "sock"))
                .count()
        })
        .unwrap_or(0)
}

#[test]
fn transcoding_toggles_cleanly_on_a_running_stream() {
    let rig = LinkRig::new("inline-toggle");
    let n = node(&rig, "n", json!([transcoded(false)]));
    wait_until("tv is on air", LONG, || n.on_air("tv"));
    assert!(is_ts(&ts_sample(n.api(), "/play/tv", 188 * 50).unwrap()));
    let baseline_sockets = sockets(&n);
    let pid = n.pid().unwrap_or(0);
    let baseline_fds = open_fds(pid);

    for on in [true, false, true] {
        set_transcode(&n, on);
        wait_until("the lowering follows the config", LONG, || {
            is_lowered(&n, on)
        });
        if on {
            wait_until("the worker runs", LONG, || running(&n, "tv~transcode"));
        }
        wait_until("tv is on air", LONG, || n.on_air("tv"));
        // The play URL does not change when transcoding is switched on or off.
        assert!(
            is_ts(&ts_sample(n.api(), "/play/tv", 188 * 50).unwrap()),
            "transcode {on}"
        );
    }

    // 100 more cycles leave nothing behind.
    for k in 0..100 {
        let on = k % 2 == 1;
        set_transcode(&n, on);
        wait_until("the lowering follows the config", LONG, || {
            is_lowered(&n, on)
        });
    }
    // Ends switched on (the last cycle had k = 99): off once more and compare with the start.
    set_transcode(&n, false);
    wait_until("transcoding is off", LONG, || is_lowered(&n, false));
    wait_until("tv is on air", LONG, || n.on_air("tv"));
    wait_until("no transcoder socket is left", LONG, || {
        sockets(&n) <= baseline_sockets
    });
    if let (Some(before), true) = (baseline_fds, pid > 0) {
        // The sources, sockets and workers of 101 transcoded runs are gone (a few descriptors
        // of slack for HTTP connections of the test itself).
        wait_until("no file descriptor is left", LONG, || {
            open_fds(pid).is_some_and(|now| now <= before + 4)
        });
    }
    assert!(n.log().matches("panicked").count() == 0, "{}", n.log());
}

#[test]
fn both_recording_modes_write_the_archive_of_the_stream() {
    for record in ["output", "source"] {
        let rig = LinkRig::new(&format!("inline-dvr-{record}"));
        let n = node(
            &rig,
            "n",
            json!([{
                "id": "tv", "inputs": [file("f")],
                "dvr": { "retention_h": 1 },
                "transcode": { "record": record, "renditions": [rendition("hd", 720, 2000)] },
                "outputs": [{ "type": "http_ts", "id": "ts" }]
            }]),
        );
        wait_until("the worker runs", LONG, || running(&n, "tv~transcode"));
        wait_until("the archive of tv answers", LONG, || {
            get(n.api(), "/dvr/tv/recording_status.json", &[]).is_some_and(|r| r.status == 200)
        });
        let root = n.data_dir().join("dvr");
        wait_until("the archive directory of tv exists", LONG, || {
            root.join("tv").is_dir()
        });
        let names: Vec<String> = std::fs::read_dir(&root)
            .unwrap()
            .filter_map(Result::ok)
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .collect();
        assert!(
            names.iter().all(|name| !name.contains('~')),
            "record {record}: {names:?}"
        );
    }
}

#[test]
fn an_on_demand_stream_wakes_its_chain_through_the_ladder() {
    let rig = LinkRig::new("inline-ondemand");
    let n = node(
        &rig,
        "n",
        json!([{
            "id": "tv", "inputs": [file("f")],
            "on_demand": { "idle_timeout_s": 30 },
            "transcode": { "gop_s": 2, "renditions": [rendition("hd", 720, 2000), rendition("sd", 360, 800)] },
            "outputs": [{ "type": "hls", "id": "hls", "segment_s": 2, "window": 6 }]
        }]),
    );
    std::thread::sleep(Duration::from_secs(2));
    assert!(
        !n.on_air("tv~source"),
        "idle before a viewer: {}",
        n.row("tv~source")
    );
    // A player asks for the master: the stream, its members, the worker and the source wake.
    let deadline = Instant::now() + Duration::from_secs(60);
    while !ladder_playlists(&n, "/hls/tv")
        .is_some_and(|l| l.len() == 2 && l.iter().all(|p| !segments(p).is_empty()))
    {
        let status = |id: &str| n.row(id)["status"].clone();
        assert!(
            Instant::now() < deadline,
            "the ladder does not play: master {:?}, tv {}, sd {}, source {}, worker {}",
            get(n.api(), "/hls/tv/index.m3u8", &[]).map(|r| (r.status, r.body)),
            status("tv"),
            status("tv~sd"),
            status("tv~source"),
            transcoder(&n, "tv~transcode")["state"]
        );
        std::thread::sleep(Duration::from_millis(200));
    }
    assert!(running(&n, "tv~transcode"));
    for id in ["tv", "tv~sd", "tv~source"] {
        assert!(n.on_air(id), "{id}: {}", n.row(id));
    }
}

// --- Real ffmpeg -------------------------------------------------------------------------------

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

/// A 720p test pattern with a tone, `secs` long, made with ffmpeg.
fn source_720p(dir: &std::path::Path, secs: u64) -> String {
    let path = dir.join("src720.ts");
    let status = std::process::Command::new("ffmpeg")
        .args([
            "-hide_banner",
            "-loglevel",
            "error",
            "-y",
            "-f",
            "lavfi",
            "-i",
        ])
        .arg(format!("testsrc2=size=1280x720:rate=25:duration={secs}"))
        .args(["-f", "lavfi", "-i"])
        .arg(format!(
            "sine=frequency=440:sample_rate=48000:duration={secs}"
        ))
        .args([
            "-c:v",
            "libx264",
            "-preset",
            "ultrafast",
            "-g",
            "50",
            "-b:v",
            "2000k",
            "-c:a",
            "aac",
            "-b:a",
            "96k",
            "-f",
            "mpegts",
        ])
        .arg(&path)
        .status()
        .unwrap();
    assert!(status.success());
    path.display().to_string()
}

/// `(codec_type, height)` of every stream ffprobe finds at `url`.
fn probe(url: &str) -> Vec<(String, Option<u64>)> {
    let out = std::process::Command::new("ffprobe")
        .args(["-v", "error", "-rw_timeout", "10000000", "-show_entries"])
        .args(["stream=codec_type,height", "-of", "json", url])
        .output()
        .unwrap();
    let v: Value = serde_json::from_slice(&out.stdout).unwrap_or(Value::Null);
    v["streams"]
        .as_array()
        .map(|l| {
            l.iter()
                .map(|s| {
                    (
                        s["codec_type"].as_str().unwrap_or("").to_owned(),
                        s["height"].as_u64(),
                    )
                })
                .collect()
        })
        .unwrap_or_default()
}

#[test]
fn real_ffmpeg_transcodes_a_stream_inline() {
    if !has_tools() {
        eprintln!("skipped: no ffmpeg with libx264 or no ffprobe");
        return;
    }
    let rig = LinkRig::new("inline-ffmpeg");
    let src = source_720p(rig.root(), 30);
    let n = node_with(
        &rig,
        "n",
        json!([{
            "id": "tv", "inputs": [{ "type": "file", "id": "f", "path": src }],
            "transcode": { "gop_s": 2, "renditions": [
                { "id": "hd", "video": { "codec": "h264", "height": 540, "bitrate_kbps": 1200, "preset": "ultrafast" } },
                { "id": "sd", "video": { "codec": "h264", "height": 360, "bitrate_kbps": 500, "preset": "ultrafast" } }
            ] },
            "outputs": [
                { "type": "http_ts", "id": "ts" },
                { "type": "hls", "id": "hls", "segment_s": 2, "window": 6 }
            ]
        }]),
        &json!({}),
        &[],
    );
    // The first start runs the capability probe (a test encode per encoder).
    wait_until("ffmpeg runs", Duration::from_secs(120), || {
        running(&n, "tv~transcode")
    });
    wait_until("tv is on air", Duration::from_secs(60), || n.on_air("tv"));
    // The play URL carries the primary rendition.
    let url = format!("http://{}/play/tv", n.api());
    let mut streams = Vec::new();
    wait_until("ffprobe reads /play/tv", Duration::from_secs(60), || {
        streams = probe(&url);
        streams.iter().any(|(t, _)| t == "video")
    });
    assert!(
        streams.contains(&("video".to_owned(), Some(540))),
        "{streams:?}"
    );
    assert!(streams.iter().any(|(t, _)| t == "audio"), "{streams:?}");
    // The HLS master lists both renditions.
    wait_until(
        "the master lists both renditions",
        Duration::from_secs(60),
        || {
            text(&n, "/hls/tv/index.m3u8").is_some_and(|m| {
                m.matches("#EXT-X-STREAM-INF").count() == 2
                    && m.contains("RESOLUTION=960x540")
                    && m.contains("RESOLUTION=640x360")
            })
        },
    );
    // kill -9 of ffmpeg: the manager starts a new worker and the stream comes back.
    let pid = transcoder(&n, "tv~transcode")["pid"].as_u64().unwrap();
    let killed = std::process::Command::new("kill")
        .args(["-9", &pid.to_string()])
        .status()
        .unwrap();
    assert!(killed.success());
    wait_until("a new worker runs", Duration::from_secs(60), || {
        let t = transcoder(&n, "tv~transcode");
        t["state"] == "running" && t["restarts"].as_u64().unwrap_or(0) >= 1
    });
    wait_until("tv is back on air", Duration::from_secs(60), || {
        n.on_air("tv")
    });
    wait_until(
        "ffprobe reads /play/tv again",
        Duration::from_secs(60),
        || probe(&url).contains(&("video".to_owned(), Some(540))),
    );
}
