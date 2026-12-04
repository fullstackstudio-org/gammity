//! Inline stream transcoding (AD-75) on real media: the real `gammity` binary, the real ffmpeg
//! of this machine, a stream with a `transcode` section, and ffprobe on what a viewer gets.
//!
//! The software cells (every machine with ffmpeg and ffprobe, the Linux VM runs them all):
//!
//! - `progressive_mpeg2_with_ac3_...`, `interlaced_mpeg2_with_mp2_...`, `interlaced_h264_with_ac3_...`,
//!   `progressive_h264_with_mp2_...`: a source (scan type, video codec, audio codec) through a
//!   two-rendition ladder. `/play/<id>` carries the primary rendition (H.264 and AAC, progressive
//!   after deinterlacing), the HLS master lists both, the media playlists number their segments
//!   alike and the segments of the two renditions start at the same PTS; the stream list shows
//!   one stream and no internal part.
//! - `teletext_dvb_subtitles_and_scte35_...`: the ancillary tracks of a source arrive in the
//!   rendition with their PIDs and bytes.
//! - `video_copy_with_audio_transcode_...`: `video: "copy"` keeps the source's video, the audio is
//!   encoded.
//! - `input_failover_and_slate_...`: a slate takes over while a ladder runs and the main comes
//!   back: no PID, codec or picture-size change in either rendition, the ladder stays aligned
//!   and the worker is not restarted (what task 13.12 asserts for separate streams).
//! - `dvr_records_the_output_or_the_source_...`: `transcode.record` `output` and `source`, the
//!   archive is named after the stream and plays back as the right picture.
//! - `toggling_transcode_keeps_the_play_urls_...`: transcoding on, off and on again, with
//!   `/play/<id>` and `/hls/<id>` answering each time.
//!
//! The hardware cells run only with `GAMMITY_E2E_HW=nvenc` on a machine with an NVIDIA GPU
//! (`scripts/inline-transcode-e2e.sh --hw nvenc`): the matrix above with `hw: "nvenc"`, plus
//! `nvenc_ladder_...` (three renditions, frames stay on the device, speed about 1.0 for
//! `GAMMITY_E2E_SOAK_S` seconds, per-rendition status) and the session limit hit on purpose
//! with `on_full` `cpu` and `fail`.
//!
//! Environment: `GAMMITY_E2E_HW` (`software`, the default, or `nvenc`), `GAMMITY_E2E_SOAK_S`
//! (seconds of the NVENC speed run, default 60), `GAMMITY_E2E_GPU_SESSIONS` (the session limit
//! the limit cells set, default 3), `E2E_REQUIRE` (`all` or `ffmpeg`: a missing tool fails
//! instead of skipping). Slow: in the slow set of `.config/nextest.toml`.
//! No real stream addresses: sources are files and loopback UDP.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::too_many_lines,
    clippy::needless_pass_by_value
)]

mod support;

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use serde_json::{Value, json};
use support::cluster::{free_port, get};
use support::link::{LinkNode, LinkRig, Ports, wait_until};

const LONG: Duration = Duration::from_secs(120);

// ---------------------------------------------------------------------------------------------
// Environment
// ---------------------------------------------------------------------------------------------

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Hw {
    Software,
    Nvenc,
}

fn hw() -> Hw {
    match std::env::var("GAMMITY_E2E_HW").as_deref() {
        Ok("nvenc") => Hw::Nvenc,
        _ => Hw::Software,
    }
}

/// The `hw` value of the transcode section.
fn hw_value() -> &'static str {
    match hw() {
        Hw::Software => "none",
        Hw::Nvenc => "nvenc",
    }
}

fn env_u64(name: &str, default: u64) -> u64 {
    std::env::var(name)
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(default)
}

/// Whether the tools exist; a missing one skips the test, or fails it with `E2E_REQUIRE`.
fn has_tools() -> bool {
    let encoders = Command::new("ffmpeg")
        .args(["-hide_banner", "-encoders"])
        .output()
        .map(|o| String::from_utf8_lossy(&o.stdout).into_owned())
        .unwrap_or_default();
    let probe = Command::new("ffprobe")
        .arg("-version")
        .output()
        .is_ok_and(|o| o.status.success());
    let ok = probe
        && ["libx264", "mpeg2video", "aac", "ac3", "mp2"]
            .iter()
            .all(|e| encoders.contains(e));
    if !ok {
        let required = std::env::var("E2E_REQUIRE").unwrap_or_default();
        assert!(
            !(required == "all" || required.split(',').any(|r| r == "ffmpeg")),
            "required tools (ffmpeg with libx264, mpeg2video, aac, ac3 and mp2, and ffprobe) are \
             not available (E2E_REQUIRE={required})"
        );
        eprintln!("skipped: no ffmpeg with libx264, mpeg2video, aac, ac3 and mp2, or no ffprobe");
    }
    ok
}

/// Whether this run is the NVENC one; otherwise the test says so and returns.
fn nvenc_only() -> bool {
    if hw() == Hw::Nvenc {
        return true;
    }
    eprintln!("skipped: needs GAMMITY_E2E_HW=nvenc on a machine with an NVIDIA GPU");
    false
}

// ---------------------------------------------------------------------------------------------
// Sources
// ---------------------------------------------------------------------------------------------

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

#[derive(Clone, Copy, Debug)]
struct Source {
    name: &'static str,
    /// `mpeg2video` or `libx264`.
    codec: &'static str,
    interlaced: bool,
    /// `ac3` or `mp2`.
    audio: &'static str,
    /// Picture size: 1280x720 progressive, 720x576 interlaced.
    width: u32,
    height: u32,
}

impl Source {
    /// A looping test file of `secs` seconds with this scan type and these codecs. The
    /// interlaced ones are 50i top field first, anamorphic (SAR 64:45).
    fn make(&self, dir: &Path, secs: u32) -> PathBuf {
        let path = dir.join(format!("{}.ts", self.name));
        let size = format!("{}x{}", self.width, self.height);
        let video_in = if self.interlaced {
            format!("testsrc2=size={size}:rate=50,interlace=scan=tff,setsar=64/45,format=yuv420p")
        } else {
            format!("testsrc2=size={size}:rate=25,format=yuv420p")
        };
        let audio_in = "sine=frequency=440:sample_rate=48000";
        let mut args: Vec<String> = [
            "-f", "lavfi", "-i", &video_in, "-f", "lavfi", "-i", audio_in, "-t",
        ]
        .map(String::from)
        .to_vec();
        args.push(secs.to_string());
        let video: Vec<&str> = match (self.codec, self.interlaced) {
            ("mpeg2video", false) => vec!["-c:v", "mpeg2video", "-b:v", "5000k", "-g", "12"],
            ("mpeg2video", true) => vec![
                "-c:v",
                "mpeg2video",
                "-b:v",
                "5000k",
                "-g",
                "12",
                "-flags",
                "+ildct+ilme",
                // Field order comes from `interlace=scan=tff` in the source filter; ffmpeg 9 removed `-top`.
            ],
            (_, false) => vec![
                "-c:v",
                "libx264",
                "-preset",
                "ultrafast",
                "-g",
                "50",
                "-b:v",
                "4000k",
            ],
            (_, true) => vec![
                "-c:v",
                "libx264",
                "-preset",
                "ultrafast",
                "-g",
                "50",
                "-b:v",
                "4000k",
                "-flags",
                "+ildct+ilme",
                "-x264-params",
                "tff=1:pic-struct=1",
            ],
        };
        args.extend(video.iter().map(|s| (*s).to_owned()));
        args.extend(
            ["-c:a", self.audio, "-b:a", "192k", "-f", "mpegts"]
                .iter()
                .map(|s| (*s).to_owned()),
        );
        args.push(path.display().to_string());
        let refs: Vec<&str> = args.iter().map(String::as_str).collect();
        ffmpeg(&refs);
        path
    }
}

const PROGRESSIVE_MPEG2_AC3: Source = Source {
    name: "p_mpeg2_ac3",
    codec: "mpeg2video",
    interlaced: false,
    audio: "ac3",
    width: 1280,
    height: 720,
};
const INTERLACED_MPEG2_MP2: Source = Source {
    name: "i_mpeg2_mp2",
    codec: "mpeg2video",
    interlaced: true,
    audio: "mp2",
    width: 720,
    height: 576,
};
const INTERLACED_H264_AC3: Source = Source {
    name: "i_h264_ac3",
    codec: "libx264",
    interlaced: true,
    audio: "ac3",
    width: 720,
    height: 576,
};
const PROGRESSIVE_H264_MP2: Source = Source {
    name: "p_h264_mp2",
    codec: "libx264",
    interlaced: false,
    audio: "mp2",
    width: 1280,
    height: 720,
};

fn file_input(path: &Path) -> Value {
    json!({ "type": "file", "id": "f", "path": path.display().to_string(), "loop": true })
}

// ---------------------------------------------------------------------------------------------
// Config
// ---------------------------------------------------------------------------------------------

fn rendition(id: &str, height: u32, kbps: u32) -> Value {
    let mut video = json!({ "codec": "h264", "height": height, "bitrate_kbps": kbps });
    if hw() == Hw::Software {
        video["preset"] = json!("ultrafast");
    }
    json!({ "id": id, "video": video })
}

/// The two renditions of the matrix cells: the primary at 360 lines, the other at 180.
fn two_renditions() -> Value {
    json!([rendition("hd", 360, 900), rendition("sd", 180, 300)])
}

fn transcode(renditions: Value) -> Value {
    json!({ "hw": hw_value(), "gop_s": 2, "deinterlace": "auto", "renditions": renditions })
}

fn outputs() -> Value {
    json!([
        { "type": "http_ts", "id": "ts" },
        { "type": "hls", "id": "hls", "segment_s": 2, "window": 6 }
    ])
}

/// One gammity process with the API and the play routes on one listener.
fn node(rig: &LinkRig, name: &str, streams: Value, extra: &Value) -> LinkNode {
    LinkNode::start_full(
        rig.root(),
        name,
        Ports::new(),
        json!({}),
        streams,
        &json!(["api", "play"]),
        extra,
        &[],
    )
}

fn transcoder(n: &LinkNode, id: &str) -> Value {
    n.data(&format!("/api/v1/transcoders/{id}"))
}

fn running(n: &LinkNode, id: &str) -> bool {
    transcoder(n, id)["state"] == "running"
}

/// Polls like [`wait_until`], but panics with the state of the worker and the tail of the log:
/// what a failed run needs to be understood.
fn wait_for(n: &LinkNode, what: &str, worker: &str, mut f: impl FnMut() -> bool) {
    let started = Instant::now();
    while started.elapsed() < LONG {
        if f() {
            return;
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    let log = n.log();
    let tail: Vec<&str> = log.lines().rev().take(15).collect();
    panic!(
        "timed out waiting for {what}\nworker: {}\nlog (newest first):\n{}",
        transcoder(n, worker),
        tail.join("\n")
    );
}

/// Whether the primary rendition of stream `id` is on its fallback: the last switch the log
/// reports for it went `to=fallback`. The API shows the source's input for an inline stream,
/// so the log is where the switch is visible.
fn on_fallback(n: &LinkNode, id: &str) -> bool {
    let needle = format!("input on air stream={id} ");
    n.log()
        .lines()
        .rev()
        .find(|l| l.contains(&needle))
        .is_some_and(|l| l.contains(" to=fallback "))
}

/// Waits for the worker of stream `id` and for the stream to be on air with the transcoder's
/// output. The first start probes every encoder (a test encode each), which takes a while.
/// A stream whose worker was slow to start went on air with its fallback (a picture with
/// video and audio only) and returns to the transcoder by itself; until it has, a viewer gets
/// the fallback, and what the cells assert about the rendition would be read from it.
fn wait_on_air(n: &LinkNode, id: &str) {
    let worker = format!("{id}~transcode");
    wait_for(n, "the worker runs", &worker, || running(n, &worker));
    wait_for(
        n,
        &format!("{id} is on air with the transcoder"),
        &worker,
        || n.on_air(id) && !on_fallback(n, id),
    );
}

// ---------------------------------------------------------------------------------------------
// What a viewer gets
// ---------------------------------------------------------------------------------------------

/// One elementary stream as ffprobe sees it.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Track {
    pid: u32,
    kind: String,
    codec: String,
    width: u64,
    height: u64,
    field_order: String,
    packets: u64,
}

impl Track {
    /// `(PID, kind, codec, size)`: what must not change on a failover.
    fn shape(&self) -> (u32, String, String, String) {
        (
            self.pid,
            self.kind.clone(),
            self.codec.clone(),
            format!("{}x{}", self.width, self.height),
        )
    }
}

fn probe(path: &Path) -> Vec<Track> {
    let out = Command::new("ffprobe")
        .args([
            "-v",
            "error",
            "-count_packets",
            "-show_entries",
            "stream=codec_type,codec_name,width,height,id,field_order,nb_read_packets",
            "-of",
            "json",
        ])
        .arg(path)
        .output()
        .unwrap();
    assert!(out.status.success(), "ffprobe {}", path.display());
    let v: Value = serde_json::from_slice(&out.stdout).unwrap_or(Value::Null);
    let mut tracks: Vec<Track> = v["streams"]
        .as_array()
        .map(|l| {
            l.iter()
                .map(|s| Track {
                    pid: s["id"]
                        .as_str()
                        .and_then(|i| u32::from_str_radix(i.trim_start_matches("0x"), 16).ok())
                        .unwrap_or(0),
                    kind: s["codec_type"].as_str().unwrap_or("").to_owned(),
                    codec: s["codec_name"].as_str().unwrap_or("").to_owned(),
                    width: s["width"].as_u64().unwrap_or(0),
                    height: s["height"].as_u64().unwrap_or(0),
                    field_order: s["field_order"].as_str().unwrap_or("").to_owned(),
                    packets: s["nb_read_packets"]
                        .as_str()
                        .and_then(|n| n.parse().ok())
                        .unwrap_or(0),
                })
                .collect()
        })
        .unwrap_or_default();
    tracks.sort_by_key(|t| t.pid);
    tracks
}

/// Reads `secs` seconds of a play path with curl into `file` (a timeout is how this ends).
fn capture(n: &LinkNode, path: &str, secs: u64, file: &Path) {
    let _ = Command::new("curl")
        .args(["-s", "--max-time", &secs.to_string(), "-o"])
        .arg(file)
        .arg(format!("http://{}{path}", n.api()))
        .status();
}

/// What `/play/<id>` carries, read for 6 s once the stream plays.
fn play(n: &LinkNode, id: &str, dir: &Path) -> Vec<Track> {
    let file = dir.join(format!("play-{id}.ts"));
    let mut tracks = Vec::new();
    wait_until(&format!("/play/{id} carries video"), LONG, || {
        capture(n, &format!("/play/{id}"), 6, &file);
        tracks = if std::fs::metadata(&file).is_ok_and(|m| m.len() > 50_000) {
            probe(&file)
        } else {
            Vec::new()
        };
        tracks.iter().any(|t| t.kind == "video")
    });
    tracks
}

fn video(tracks: &[Track]) -> &Track {
    tracks.iter().find(|t| t.kind == "video").expect("no video")
}

fn audio(tracks: &[Track]) -> Vec<&Track> {
    tracks.iter().filter(|t| t.kind == "audio").collect()
}

fn fetch(n: &LinkNode, path: &str) -> Option<Vec<u8>> {
    let out = Command::new("curl")
        .args(["-sf", "--max-time", "10"])
        .arg(format!("http://{}{path}", n.api()))
        .output()
        .ok()?;
    out.status.success().then_some(out.stdout)
}

fn fetch_text(n: &LinkNode, path: &str) -> Option<String> {
    fetch(n, path).and_then(|b| String::from_utf8(b).ok())
}

/// What a media playlist lists: `sequence -> (EXTINF line, URI)`.
fn media(text: &str) -> BTreeMap<u64, (String, String)> {
    let first: u64 = text
        .lines()
        .find_map(|l| l.strip_prefix("#EXT-X-MEDIA-SEQUENCE:"))
        .and_then(|v| v.parse().ok())
        .unwrap_or(0);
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

/// The media playlists of the ladder of `id`, primary first, as paths: read from the master.
fn ladder_paths(n: &LinkNode, id: &str) -> Option<Vec<String>> {
    let master = fetch_text(n, &format!("/hls/{id}/index.m3u8"))?;
    let uris: Vec<String> = master
        .lines()
        .filter(|l| !l.starts_with('#') && !l.trim().is_empty())
        .map(|l| {
            if l.starts_with('/') {
                l.trim().to_owned()
            } else {
                format!("/hls/{id}/{}", l.trim())
            }
        })
        .collect();
    (master.matches("#EXT-X-STREAM-INF").count() == uris.len() && !uris.is_empty()).then_some(uris)
}

/// Segments of a ladder: `rendition position -> [(sequence, tracks)]`.
type Samples = BTreeMap<usize, Vec<(u64, Vec<Track>)>>;
/// The `(PID, kind, codec, size)` of every track per rendition position.
type Shapes = BTreeMap<usize, Vec<(u32, String, String, String)>>;

/// A sample of the ladder: the newest `count` segments after sequence `after` that every media
/// playlist lists, as files in `dir`. Checks the alignment of task 13.9 on the way: the same
/// `EXTINF` per sequence number and the same first video PTS in every rendition. Returns the
/// last sequence and `rendition position -> [(sequence, tracks)]`.
fn sample(
    n: &LinkNode,
    id: &str,
    renditions: usize,
    after: u64,
    count: usize,
    dir: &Path,
    phase: &str,
) -> (u64, Samples) {
    let deadline = Instant::now() + Duration::from_secs(90);
    loop {
        let paths = ladder_paths(n, id).filter(|p| p.len() == renditions);
        let lists: Option<Vec<BTreeMap<u64, (String, String)>>> = paths.as_ref().and_then(|p| {
            p.iter()
                .map(|path| fetch_text(n, path).map(|t| media(&t)))
                .collect()
        });
        if let (Some(paths), Some(lists)) = (paths, lists) {
            for (i, other) in lists.iter().enumerate().skip(1) {
                for (seq, (inf, _)) in other {
                    if let Some((mine, _)) = lists[0].get(seq) {
                        assert_eq!(
                            mine, inf,
                            "{phase}: rendition {i} segment {seq} has another duration"
                        );
                    }
                }
            }
            let common: Vec<u64> = lists[0]
                .keys()
                .copied()
                .filter(|s| *s > after && lists.iter().all(|l| l.contains_key(s)))
                .collect();
            if common.len() >= count {
                let take = &common[common.len() - count..];
                let mut out: Samples = BTreeMap::new();
                let mut complete = true;
                for seq in take {
                    let mut starts = Vec::new();
                    for (i, (path, list)) in paths.iter().zip(&lists).enumerate() {
                        let dir_of = &path[..=path.rfind('/').unwrap()];
                        let uri = &list[seq].1;
                        let url = if uri.starts_with('/') {
                            uri.clone()
                        } else {
                            format!("{dir_of}{uri}")
                        };
                        let Some(data) = fetch(n, &url) else {
                            // Rotated out of the window while we looked: sample again.
                            complete = false;
                            break;
                        };
                        starts.push(first_video_pts(&data));
                        let file = dir.join(format!("{phase}-{i}-{seq}.ts"));
                        std::fs::write(&file, &data).unwrap();
                        out.entry(i).or_default().push((*seq, probe(&file)));
                    }
                    if !complete {
                        break;
                    }
                    assert!(starts[0].is_some(), "{phase}: no video in segment {seq}");
                    assert!(
                        starts.iter().all(|s| *s == starts[0]),
                        "{phase}: segment {seq} starts at different PTS: {starts:?}"
                    );
                }
                if complete {
                    return (*take.last().unwrap(), out);
                }
            }
        }
        assert!(
            Instant::now() < deadline,
            "{phase}: not enough new segments after {after} (ladder {:?})",
            ladder_paths(n, id)
        );
        std::thread::sleep(Duration::from_millis(500));
    }
}

/// Whether a rendition of `GET /streams/{id}/transcode` delivers: `onair` (its stream is
/// carrying it) or `running`.
fn delivers(rendition: &Value) -> bool {
    matches!(rendition["state"].as_str(), Some("onair" | "running"))
}

/// Every stream id of `GET /streams` (without the parts).
fn listed_streams(n: &LinkNode) -> Vec<String> {
    n.data("/api/v1/streams")
        .as_array()
        .map(|l| {
            l.iter()
                .filter_map(|s| s["id"].as_str().map(str::to_owned))
                .collect()
        })
        .unwrap_or_default()
}

// ---------------------------------------------------------------------------------------------
// The matrix: scan type, codecs and audio through a ladder
// ---------------------------------------------------------------------------------------------

fn matrix_cell(source: Source) {
    if !has_tools() {
        return;
    }
    let rig = LinkRig::new(&format!("inline-e2e-{}", source.name));
    let file = source.make(rig.root(), 30);
    let n = node(
        &rig,
        "n",
        json!([{
            "id": "tv", "inputs": [file_input(&file)],
            "transcode": transcode(two_renditions()),
            "outputs": outputs()
        }]),
        &json!({}),
    );
    wait_on_air(&n, "tv");

    // The play URL carries the primary rendition: H.264 and AAC, 360 lines, progressive.
    let tracks = play(&n, "tv", rig.root());
    let v = video(&tracks);
    assert_eq!(v.codec, "h264", "{source:?}: {tracks:?}");
    assert_eq!(v.height, 360, "{source:?}: {tracks:?}");
    assert!(
        matches!(v.field_order.as_str(), "progressive" | "unknown" | ""),
        "{source:?}: field order {:?} (an interlaced source must come out progressive)",
        v.field_order
    );
    let a = audio(&tracks);
    assert!(
        !a.is_empty() && a.iter().all(|t| t.codec == "aac" && t.packets > 0),
        "{source:?}: audio {tracks:?}"
    );

    // The ladder: both renditions listed, the numbering and the keyframes aligned (checked in
    // `sample`), the second rendition at 180 lines.
    wait_until("the master lists both renditions", LONG, || {
        ladder_paths(&n, "tv").is_some_and(|p| p.len() == 2)
    });
    let (_, seg) = sample(&n, "tv", 2, 0, 3, rig.root(), "ladder");
    for (i, height) in [(0usize, 360u64), (1, 180)] {
        for (seq, tracks) in &seg[&i] {
            assert_eq!(
                video(tracks).height,
                height,
                "segment {seq} of rendition {i}"
            );
            assert_eq!(video(tracks).codec, "h264");
            assert!(
                audio(tracks)
                    .iter()
                    .all(|t| t.codec == "aac" && t.packets > 0),
                "segment {seq} of rendition {i}: {tracks:?}"
            );
        }
    }

    // One stream, no part, a status per rendition.
    assert_eq!(listed_streams(&n), ["tv"]);
    let status = n.data("/api/v1/streams/tv/transcode");
    assert_eq!(
        status["renditions"].as_array().map(Vec::len),
        Some(2),
        "{status}"
    );
    for r in status["renditions"].as_array().unwrap() {
        assert!(delivers(r), "{status}");
    }
}

#[test]
fn progressive_mpeg2_with_ac3_through_a_ladder() {
    matrix_cell(PROGRESSIVE_MPEG2_AC3);
}

#[test]
fn interlaced_mpeg2_with_mp2_through_a_ladder() {
    matrix_cell(INTERLACED_MPEG2_MP2);
}

#[test]
fn interlaced_h264_with_ac3_through_a_ladder() {
    matrix_cell(INTERLACED_H264_AC3);
}

#[test]
fn progressive_h264_with_mp2_through_a_ladder() {
    matrix_cell(PROGRESSIVE_H264_MP2);
}

// ---------------------------------------------------------------------------------------------
// Teletext, DVB subtitles and SCTE-35 through the transcoder
// ---------------------------------------------------------------------------------------------

/// A fixture of `tests/fixtures`: teletext (PID 0x102) and DVB subtitles (0x103) in
/// `dvbsub_spts.ts`, SCTE-35 cues (0x1F4) in `scte35_spts.ts`.
fn fixture_path(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../tests/fixtures")
        .join(name)
}

#[test]
fn teletext_dvb_subtitles_and_scte35_arrive_in_the_rendition() {
    if !has_tools() {
        return;
    }
    let rig = LinkRig::new("inline-e2e-ancillary");
    let input = |name: &str| {
        json!({ "type": "file", "id": "f", "loop": true,
                "path": fixture_path(name).display().to_string() })
    };
    // The picture keeps its size: a rendition that sets one counts as resized, and the DVB
    // bitmaps of a resized picture are left out.
    let unscaled = json!({ "codec": "h264", "bitrate_kbps": 400,
                           "preset": if hw() == Hw::Software { "veryfast" } else { "p4" } });
    let aac = json!({ "codec": "aac", "bitrate_kbps": 64 });
    let n = node(
        &rig,
        "n",
        json!([
            { "id": "subs", "inputs": [input("dvbsub_spts.ts")],
              "transcode": { "hw": hw_value(), "subtitles": "copy", "data": "drop",
                  "renditions": [{ "id": "out", "video": unscaled, "audio": aac }] },
              "outputs": [{ "type": "http_ts", "id": "ts" }] },
            { "id": "cues", "inputs": [input("scte35_spts.ts")],
              "transcode": { "hw": hw_value(), "data": "copy",
                  "renditions": [{ "id": "out", "video": unscaled, "audio": aac }] },
              "outputs": [{ "type": "http_ts", "id": "ts" }] }
        ]),
        &json!({}),
    );
    wait_on_air(&n, "subs");
    wait_on_air(&n, "cues");

    let tracks = play(&n, "subs", rig.root());
    for (pid, codec) in [(0x102, "dvb_teletext"), (0x103, "dvb_subtitle")] {
        let t = tracks
            .iter()
            .find(|t| t.pid == pid)
            .unwrap_or_else(|| panic!("subs: no stream on PID {pid:#x}: {tracks:?}"));
        assert_eq!(t.codec, codec, "subs: PID {pid:#x}");
        assert!(
            t.packets > 0,
            "subs: no packets on PID {pid:#x}: {tracks:?}"
        );
    }
    assert_eq!(video(&tracks).codec, "h264");

    // SCTE-35: the PMT says so (stream type 0x86 reads as scte_35) and packets arrive.
    let tracks = play(&n, "cues", rig.root());
    let cue = tracks
        .iter()
        .find(|t| t.pid == 0x1F4)
        .unwrap_or_else(|| panic!("cues: no stream on PID 0x1F4: {tracks:?}"));
    assert_eq!(cue.codec, "scte_35", "cues: {tracks:?}");
    assert_eq!(video(&tracks).codec, "h264");
    assert_eq!(listed_streams(&n), ["subs", "cues"]);
}

// ---------------------------------------------------------------------------------------------
// video: "copy" with an audio transcode
// ---------------------------------------------------------------------------------------------

#[test]
fn video_copy_with_audio_transcode() {
    if !has_tools() {
        return;
    }
    let rig = LinkRig::new("inline-e2e-copy");
    let file = PROGRESSIVE_MPEG2_AC3.make(rig.root(), 30);
    let n = node(
        &rig,
        "n",
        json!([{
            "id": "tv", "inputs": [file_input(&file)],
            "transcode": { "hw": hw_value(), "renditions": [
                { "id": "orig", "video": "copy", "audio": { "codec": "aac", "bitrate_kbps": 128 } }
            ] },
            "outputs": [{ "type": "http_ts", "id": "ts" }]
        }]),
        &json!({}),
    );
    wait_on_air(&n, "tv");
    let tracks = play(&n, "tv", rig.root());
    let v = video(&tracks);
    assert_eq!(
        v.codec, "mpeg2video",
        "the video is the source's: {tracks:?}"
    );
    assert_eq!((v.width, v.height), (1280, 720), "{tracks:?}");
    let a = audio(&tracks);
    assert!(
        !a.is_empty() && a.iter().all(|t| t.codec == "aac" && t.packets > 0),
        "the audio is encoded: {tracks:?}"
    );
}

// ---------------------------------------------------------------------------------------------
// Input failover and a slate during a running ladder
// ---------------------------------------------------------------------------------------------

/// The sender of the main program: ffmpeg plays a file to loopback UDP in real time.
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

/// The main program of the failover cell: H.264 on 0x1E1, AAC `eng` on 0x1E2, MP2 `dut` on
/// 0x1E3, as a broadcast would send it.
fn main_program(dir: &Path) -> PathBuf {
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

fn slate(dir: &Path) -> PathBuf {
    let path = dir.join("slate.png");
    ffmpeg(&[
        "-f",
        "lavfi",
        "-i",
        "smptebars=size=640x360",
        "-frames:v",
        "1",
        path.to_str().unwrap(),
    ]);
    path
}

fn active_input(n: &LinkNode, stream: &str) -> String {
    n.row(stream)["active_input"]["id"]
        .as_str()
        .unwrap_or("")
        .to_owned()
}

fn wait_active(n: &LinkNode, stream: &str, want: &str, within: Duration) -> Duration {
    wait_until(&format!("{stream} is on {want}"), within, || {
        active_input(n, stream) == want
    })
}

fn assert_audio(phase: &str, samples: &Samples) {
    for (i, segs) in samples {
        for (seq, tracks) in segs {
            let a = audio(tracks);
            assert!(
                !a.is_empty() && a.iter().all(|t| t.packets > 0),
                "{phase}: rendition {i} segment {seq} lacks audio: {tracks:?}"
            );
        }
    }
}

fn assert_shape(phase: &str, samples: &Samples, want: &Shapes) {
    for (i, segs) in samples {
        for (seq, tracks) in segs {
            let shape: Vec<_> = tracks.iter().map(Track::shape).collect();
            assert_eq!(
                &shape, &want[i],
                "{phase}: rendition {i} segment {seq} differs from the main (PIDs, codecs or size \
                 changed)"
            );
        }
    }
}

#[test]
fn input_failover_and_slate_keep_the_ladder_whole() {
    if !has_tools() {
        return;
    }
    let rig = LinkRig::new("inline-e2e-failover");
    let main = main_program(rig.root());
    let slate = slate(rig.root());
    let port = free_port();
    let mut sender = Some(Sender::start(&main, port));
    let n = node(
        &rig,
        "n",
        json!([{
            "id": "tv",
            "backup": { "return_after_s": 3, "down_after_s": 1, "warm_standby": true },
            "inputs": [
                { "type": "udp", "id": "main", "address": "127.0.0.1", "port": port },
                { "type": "image", "id": "slate", "path": slate.display().to_string(),
                  "width": 640, "height": 360, "fps": 25, "audio": true, "audio_codec": "mp2" }
            ],
            "transcode": transcode(two_renditions()),
            "outputs": [{ "type": "hls", "id": "hls", "segment_s": 2, "window": 8 }]
        }]),
        &json!({}),
    );
    wait_active(&n, "tv", "main", LONG);
    wait_until("the ladder is complete", Duration::from_secs(180), || {
        ladder_paths(&n, "tv").is_some_and(|p| p.len() == 2)
    });
    let (last, on_main) = sample(&n, "tv", 2, 0, 2, rig.root(), "main");
    assert_audio("main", &on_main);
    let want: BTreeMap<usize, Vec<_>> = on_main
        .iter()
        .map(|(i, segs)| (*i, segs[0].1.iter().map(Track::shape).collect()))
        .collect();
    let restarts = transcoder(&n, "tv~transcode")["restarts"]
        .as_u64()
        .unwrap_or(0);

    // The main stops: the slate takes over in front of the transcoder.
    drop(sender.take());
    let took = wait_active(&n, "tv", "slate", Duration::from_secs(20));
    eprintln!("on the slate after {took:?}");
    let (switch_seq, _) = sample(&n, "tv", 2, last, 1, rig.root(), "switch");
    let (last, on_slate) = sample(&n, "tv", 2, switch_seq + 1, 2, rig.root(), "slate");
    assert_eq!(active_input(&n, "tv"), "slate");
    assert_audio("slate", &on_slate);
    assert_shape("slate", &on_slate, &want);

    // The main comes back and the stream returns to it.
    let _sender = Sender::start(&main, port);
    let took = wait_active(&n, "tv", "main", Duration::from_secs(25));
    eprintln!("back on the main after {took:?}");
    assert!(
        took <= Duration::from_secs(10),
        "returned to the main after {took:?}"
    );
    let (switch_seq, _) = sample(&n, "tv", 2, last, 1, rig.root(), "return");
    let (_, back) = sample(&n, "tv", 2, switch_seq + 1, 2, rig.root(), "back");
    assert_audio("back", &back);
    assert_shape("back", &back, &want);

    let t = transcoder(&n, "tv~transcode");
    assert_eq!(
        t["restarts"].as_u64().unwrap_or(0),
        restarts,
        "the worker restarted during the failover: {t}"
    );
    assert_eq!(t["state"], "running", "{t}");
}

// ---------------------------------------------------------------------------------------------
// DVR: record the output or the source
// ---------------------------------------------------------------------------------------------

/// The recorded range `(from, duration)` of an archive, once it holds at least `min_s` seconds.
fn recorded(n: &LinkNode, id: &str, min_s: u64) -> Option<(u64, u64)> {
    let r = get(n.api(), &format!("/dvr/{id}/recording_status.json"), &[])?;
    let v = r.json();
    let range = v["ranges"].as_array()?.last()?.clone();
    let (from, duration) = (range["from"].as_u64()?, range["duration"].as_u64()?);
    (duration >= min_s).then_some((from, duration))
}

#[test]
fn dvr_records_the_output_or_the_source() {
    if !has_tools() {
        return;
    }
    for (record, want_codec, want_height) in
        [("output", "h264", 360), ("source", "mpeg2video", 720)]
    {
        let rig = LinkRig::new(&format!("inline-e2e-dvr-{record}"));
        let file = PROGRESSIVE_MPEG2_AC3.make(rig.root(), 30);
        let n = node(
            &rig,
            "n",
            json!([{
                "id": "tv", "inputs": [file_input(&file)],
                "dvr": { "retention_h": 1, "segment_s": 2 },
                "transcode": { "hw": hw_value(), "record": record,
                               "renditions": [rendition("hd", 360, 900)] },
                "outputs": [{ "type": "http_ts", "id": "ts" }]
            }]),
            &json!({}),
        );
        wait_on_air(&n, "tv");
        let mut range = (0, 0);
        wait_until("the archive holds 12 s", LONG, || {
            recorded(&n, "tv", 12).is_some_and(|r| {
                range = r;
                true
            })
        });
        // The archive is named after the stream, never after a part.
        let names: Vec<String> = std::fs::read_dir(n.data_dir().join("dvr"))
            .unwrap()
            .filter_map(Result::ok)
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .collect();
        assert_eq!(names, ["tv"], "record {record}: {names:?}");
        // The clip plays back as the picture that was recorded.
        let clip = rig.root().join(format!("clip-{record}.ts"));
        let (from, _) = range;
        let status = Command::new("curl")
            .args(["-sf", "--max-time", "30", "-o"])
            .arg(&clip)
            .arg(format!("http://{}/dvr/tv/archive-{from}-10.ts", n.api()))
            .status()
            .unwrap();
        assert!(status.success(), "record {record}: the clip export failed");
        let size = std::fs::metadata(&clip).map_or(0, |m| m.len());
        assert!(
            size > 0,
            "record {record}: the clip of {from}+10 s is empty; recording status: {}",
            get(n.api(), "/dvr/tv/recording_status.json", &[]).map_or_else(String::new, |r| r.body)
        );
        let tracks = probe(&clip);
        let v = video(&tracks);
        assert_eq!(v.codec, want_codec, "record {record}: {tracks:?}");
        assert_eq!(v.height, want_height, "record {record}: {tracks:?}");
        // The HLS catch-up of the same range answers.
        let playlist = fetch_text(&n, &format!("/dvr/tv/index-{from}-10.m3u8"))
            .unwrap_or_else(|| panic!("record {record}: no catch-up playlist"));
        assert!(playlist.contains("#EXTINF"), "record {record}: {playlist}");
    }
}

// ---------------------------------------------------------------------------------------------
// Toggling transcoding
// ---------------------------------------------------------------------------------------------

#[test]
fn toggling_transcode_keeps_the_play_urls() {
    if !has_tools() {
        return;
    }
    let rig = LinkRig::new("inline-e2e-toggle");
    let file = PROGRESSIVE_H264_MP2.make(rig.root(), 30);
    let stream = |enabled: bool| {
        json!({
            "id": "tv", "inputs": [file_input(&file)],
            "transcode": { "enabled": enabled, "hw": hw_value(), "gop_s": 2,
                           "renditions": two_renditions() },
            "outputs": outputs()
        })
    };
    let n = node(&rig, "n", json!([stream(false)]), &json!({}));
    let heights = |n: &LinkNode| {
        let tracks = play(n, "tv", rig.root());
        let hls = fetch_text(n, "/hls/tv/index.m3u8").unwrap_or_default();
        (video(&tracks).clone(), hls)
    };

    // Switched off: the stream is untranscoded, the same URLs answer.
    wait_until("tv is on air", LONG, || n.on_air("tv"));
    let (v, hls) = heights(&n);
    assert_eq!((v.codec.as_str(), v.height), ("h264", 720), "{v:?}");
    assert!(hls.contains("#EXTM3U"), "{hls}");
    assert_eq!(listed_streams(&n), ["tv"]);

    // On: the same URLs carry the transcoded stream; the master is a ladder.
    n.edit(|c| c["streams"] = json!([stream(true)]));
    wait_on_air(&n, "tv");
    wait_until("the master lists both renditions", LONG, || {
        ladder_paths(&n, "tv").is_some_and(|p| p.len() == 2)
    });
    let (v, _) = heights(&n);
    assert_eq!((v.codec.as_str(), v.height), ("h264", 360), "{v:?}");
    assert_eq!(listed_streams(&n), ["tv"]);

    // Off again: untranscoded, and no worker is left behind.
    n.edit(|c| c["streams"] = json!([stream(false)]));
    wait_until("the worker is gone", LONG, || {
        n.data("/api/v1/transcoders")
            .as_array()
            .is_some_and(Vec::is_empty)
    });
    let (v, hls) = heights(&n);
    assert_eq!((v.codec.as_str(), v.height), ("h264", 720), "{v:?}");
    assert!(hls.contains("#EXTM3U"), "{hls}");
    assert_eq!(listed_streams(&n), ["tv"]);
}

// ---------------------------------------------------------------------------------------------
// NVENC (GAMMITY_E2E_HW=nvenc, a machine with an NVIDIA GPU)
// ---------------------------------------------------------------------------------------------

/// A 1080i50 H.264 source: the deinterlacer, the scaler and three encoders have work to do.
fn source_1080i(dir: &Path) -> PathBuf {
    let path = dir.join("src1080i.ts");
    ffmpeg(&[
        "-f",
        "lavfi",
        "-i",
        "testsrc2=size=1920x1080:rate=50,interlace=scan=tff,setsar=1,format=yuv420p",
        "-f",
        "lavfi",
        "-i",
        "sine=frequency=440:sample_rate=48000",
        "-t",
        "60",
        "-c:v",
        "libx264",
        "-preset",
        "veryfast",
        "-g",
        "50",
        "-b:v",
        "8000k",
        "-flags",
        "+ildct+ilme",
        "-x264-params",
        "tff=1:pic-struct=1",
        "-c:a",
        "aac",
        "-b:a",
        "128k",
        "-f",
        "mpegts",
        path.to_str().unwrap(),
    ]);
    path
}

fn gpu_ladder(file: &Path, on_full: &str) -> Value {
    json!([{
        "id": "tv", "inputs": [file_input(file)],
        "transcode": { "hw": "nvenc", "device": "0", "gop_s": 2, "deinterlace": "auto",
                       "on_full": on_full, "renditions": [
            { "id": "hd", "video": { "codec": "h264", "height": 1080, "bitrate_kbps": 6000 } },
            { "id": "md", "video": { "codec": "h264", "height": 720, "bitrate_kbps": 3000 } },
            { "id": "sd", "video": { "codec": "h264", "height": 360, "bitrate_kbps": 1000 } }
        ] },
        "outputs": outputs()
    }])
}

#[test]
fn nvenc_ladder_runs_at_real_time_with_frames_on_the_device() {
    if !has_tools() || !nvenc_only() {
        return;
    }
    let soak = Duration::from_secs(env_u64("GAMMITY_E2E_SOAK_S", 60));
    let rig = LinkRig::new("inline-e2e-nvenc");
    let file = source_1080i(rig.root());
    let n = node(&rig, "n", gpu_ladder(&file, "cpu"), &json!({}));
    wait_on_air(&n, "tv");

    // The pipeline: NVENC on the device, nothing copied through system memory.
    let t = transcoder(&n, "tv~transcode");
    assert_eq!(t["hw"], "nvenc", "{t}");
    assert_eq!(t["sw_hops"], json!([]), "frames left the device: {t}");
    for r in t["renditions"].as_array().unwrap() {
        assert!(
            r["encoder"].as_str().is_some_and(|e| e.contains("nvenc")),
            "rendition {} is not encoded on NVENC: {t}",
            r["id"]
        );
    }

    // Per-rendition status through the stream's own endpoint.
    let status = n.data("/api/v1/streams/tv/transcode");
    let renditions = status["renditions"].as_array().unwrap();
    assert_eq!(renditions.len(), 3, "{status}");
    for r in renditions {
        assert!(delivers(r), "{status}");
        assert_eq!(r["hw"], "nvenc", "{status}");
        assert!(
            r["encoder"].as_str().is_some_and(|e| e.contains("nvenc")),
            "{status}"
        );
    }

    // What the viewers get: three sizes, progressive, aligned.
    wait_until("the master lists three renditions", LONG, || {
        ladder_paths(&n, "tv").is_some_and(|p| p.len() == 3)
    });
    let (_, seg) = sample(&n, "tv", 3, 0, 3, rig.root(), "nvenc");
    for (i, height) in [(0usize, 1080u64), (1, 720), (2, 360)] {
        for (seq, tracks) in &seg[&i] {
            let v = video(tracks);
            assert_eq!(
                (v.codec.as_str(), v.height),
                ("h264", height),
                "segment {seq} of {i}"
            );
            assert!(
                matches!(v.field_order.as_str(), "progressive" | "unknown" | ""),
                "segment {seq} of {i}: {tracks:?}"
            );
        }
    }

    // Speed about 1.0 for the whole soak, no restart, never a stall.
    let restarts = t["restarts"].as_u64().unwrap_or(0);
    let started = Instant::now();
    let mut speeds = Vec::new();
    let mut next = Instant::now() + Duration::from_secs(20);
    while started.elapsed() < soak {
        std::thread::sleep(Duration::from_secs(1));
        if Instant::now() < next {
            continue;
        }
        next = Instant::now() + Duration::from_secs(10);
        let t = transcoder(&n, "tv~transcode");
        assert_eq!(t["state"], "running", "after {:?}: {t}", started.elapsed());
        assert_eq!(
            t["restarts"].as_u64().unwrap_or(0),
            restarts,
            "restarted: {t}"
        );
        let speed = t["progress"]["speed"].as_f64().unwrap_or(0.0);
        speeds.push(speed);
        eprintln!(
            "{:?}: speed {speed:.3} fps {:?} on air {}",
            started.elapsed(),
            t["progress"]["fps"],
            n.on_air("tv")
        );
        assert!(
            (0.95..=1.15).contains(&speed),
            "speed {speed} after {:?}: {t}",
            started.elapsed()
        );
        assert!(
            n.on_air("tv"),
            "tv is off air after {:?}",
            started.elapsed()
        );
    }
    eprintln!("speeds over {soak:?}: {speeds:?}");
}

fn gpu_sessions() -> u64 {
    env_u64("GAMMITY_E2E_GPU_SESSIONS", 3)
}

fn limited_gpu() -> Value {
    json!({ "settings": { "transcoding": { "gpus": [
        { "device": "0", "max_sessions": gpu_sessions() }
    ] } } })
}

#[test]
fn a_full_gpu_moves_renditions_to_the_cpu_with_on_full_cpu() {
    if !has_tools() || !nvenc_only() {
        return;
    }
    let rig = LinkRig::new("inline-e2e-nvenc-cpu");
    let file = source_1080i(rig.root());
    let n = node(&rig, "n", gpu_ladder(&file, "cpu"), &limited_gpu());
    wait_on_air(&n, "tv");
    let t = transcoder(&n, "tv~transcode");
    let encoders: Vec<String> = t["renditions"]
        .as_array()
        .unwrap()
        .iter()
        .map(|r| r["encoder"].as_str().unwrap_or("").to_owned())
        .collect();
    assert!(
        encoders.iter().any(|e| e.contains("nvenc")),
        "no rendition on the GPU with {} sessions: {t}",
        gpu_sessions()
    );
    assert!(
        encoders.iter().any(|e| !e.contains("nvenc")),
        "every rendition on the GPU, the limit was not hit: {t}"
    );
    let notes = t["notes"].to_string() + &t["renditions"].to_string();
    assert!(
        notes.contains("no room"),
        "the status does not say why: {t}"
    );
    // The stream still plays: three renditions, the ones on the CPU included.
    wait_until("the master lists three renditions", LONG, || {
        ladder_paths(&n, "tv").is_some_and(|p| p.len() == 3)
    });
    // Sessions are accounted: the limit is not exceeded.
    let caps = n.data("/api/v1/transcoding/capabilities");
    let gpu = caps["gpus"]
        .as_array()
        .and_then(|g| g.first())
        .cloned()
        .unwrap_or(Value::Null);
    let used = gpu["sessions"]["decode_sessions"].as_u64().unwrap_or(0)
        + gpu["sessions"]["encode_sessions"].as_u64().unwrap_or(0);
    assert!(
        used <= gpu_sessions(),
        "{used} sessions on a limit of {}: {gpu}",
        gpu_sessions()
    );
}

#[test]
fn a_full_gpu_keeps_the_transcoder_queued_with_on_full_fail() {
    if !has_tools() || !nvenc_only() {
        return;
    }
    let rig = LinkRig::new("inline-e2e-nvenc-fail");
    let file = source_1080i(rig.root());
    let n = node(&rig, "n", gpu_ladder(&file, "fail"), &limited_gpu());
    wait_until("the transcoder is queued", LONG, || {
        transcoder(&n, "tv~transcode")["state"] == "queued"
    });
    let t = transcoder(&n, "tv~transcode");
    let reason = t["reason"].as_str().unwrap_or("");
    assert!(
        reason.contains("on_full: fail") && reason.contains("sessions"),
        "the reason does not name the full GPU: {t}"
    );
    // The stream is off air and says so; the stream list still has one stream.
    assert!(!n.on_air("tv"), "tv is on air without a worker");
    assert_eq!(listed_streams(&n), ["tv"]);
    let status = n.data("/api/v1/streams/tv/transcode");
    assert_eq!(status["transcoder"]["state"], "queued", "{status}");

    // Room is made (the limit is raised and the process restarted: settings are read at
    // start): the transcoder starts by itself.
    let mut n = n;
    n.edit(|c| {
        c["settings"]["transcoding"]["gpus"] = json!([{ "device": "0", "max_sessions": 16 }]);
    });
    n.kill();
    n.start_again();
    wait_on_air(&n, "tv");
    assert_eq!(transcoder(&n, "tv~transcode")["hw"], "nvenc");
}
