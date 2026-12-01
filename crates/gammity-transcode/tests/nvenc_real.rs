//! NVENC against the real ffmpeg and the real NVIDIA GPUs of this machine (opt-in, like
//! `hw_real.rs`): the probe finds every GPU `nvidia-smi` lists, a ladder with `h264_nvenc` runs
//! end to end on a GPU chosen by index (and only on that one: `nvidia-smi` shows the encoder
//! session there and nowhere else), and the GPU manager spreads the sessions of several
//! transcoders over the GPUs.
//!
//! Skipped with a message when there is no ffmpeg, no `nvidia-smi` with a GPU, or no
//! `h264_nvenc` in ffmpeg; `E2E_REQUIRE` naming `nvenc` (or `all`) makes the skip a failure.
//! The spread test needs two GPUs. The GPU of the single-GPU test is the last one, or the one
//! named by `GAMMITY_TEST_NVENC_GPU`.

#![allow(
    clippy::unwrap_used,
    clippy::print_stderr,
    clippy::needless_pass_by_value
)]

use std::collections::BTreeSet;
use std::io::{Read, Write};
use std::os::unix::net::UnixListener;
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use gammity_config::{model::Config, parse_value};
use gammity_transcode::command::candidates;
use gammity_transcode::probe::EncoderFamily;
use gammity_transcode::{
    BuildRequest, Capabilities, FieldOrder, GpuManager, HwDevice, HwFamily, OutputTarget, Pipeline,
    ProbeOptions, ResolvedTranscoder, SourceCodec, SourceFacts, build, probe, resolve, select,
};
use serde_json::{Value, json};

/// Whether `E2E_REQUIRE` names `tool` (or `all`): a missing prerequisite is then a failure.
fn required(tool: &str) -> bool {
    std::env::var("E2E_REQUIRE")
        .unwrap_or_default()
        .split(',')
        .map(str::trim)
        .any(|r| r == "all" || r == tool)
}

/// Skips the test with `why`, or fails it when `E2E_REQUIRE` names `tool`.
fn skip(tool: &str, why: &str) {
    assert!(
        !required(tool),
        "required tool {tool:?} is not usable: {why} (E2E_REQUIRE={})",
        std::env::var("E2E_REQUIRE").unwrap_or_default()
    );
    eprintln!("SKIPPED: {why}");
}

/// The GPU indices `nvidia-smi` lists (empty without `nvidia-smi` or a GPU).
fn smi_gpus() -> Vec<u32> {
    let Ok(out) = Command::new("nvidia-smi")
        .args(["--query-gpu=index", "--format=csv,noheader,nounits"])
        .output()
    else {
        return Vec::new();
    };
    if !out.status.success() {
        return Vec::new();
    }
    String::from_utf8_lossy(&out.stdout)
        .lines()
        .filter_map(|l| l.trim().parse().ok())
        .collect()
}

/// The video encoder sessions `nvidia-smi` shows per GPU index.
fn encoder_sessions() -> Vec<(u32, u32)> {
    let Ok(out) = Command::new("nvidia-smi")
        .args([
            "--query-gpu=index,encoder.stats.sessionCount",
            "--format=csv,noheader,nounits",
        ])
        .output()
    else {
        return Vec::new();
    };
    String::from_utf8_lossy(&out.stdout)
        .lines()
        .filter_map(|l| {
            let (i, n) = l.split_once(',')?;
            Some((i.trim().parse().ok()?, n.trim().parse().ok()?))
        })
        .collect()
}

/// What the machine offers, or `None` after the skip.
struct Machine {
    ffmpeg: PathBuf,
    caps: Capabilities,
    gpus: Vec<u32>,
}

fn machine() -> Option<Machine> {
    let opts = ProbeOptions::detect(None);
    let Some(ffmpeg) = opts.ffmpeg.clone() else {
        skip("nvenc", "no ffmpeg in PATH");
        return None;
    };
    let gpus = smi_gpus();
    if gpus.is_empty() {
        skip("nvenc", "nvidia-smi lists no NVIDIA GPU");
        return None;
    }
    let caps = probe(&opts);
    if !caps.has_encoder("h264_nvenc") {
        skip("nvenc", "this ffmpeg has no h264_nvenc");
        return None;
    }
    Some(Machine { ffmpeg, caps, gpus })
}

fn resolved(fields: Value) -> ResolvedTranscoder {
    let mut t = json!({ "id": "tc", "source": "src", "renditions": [
        { "id": "a", "video": { "codec": "h264", "width": 640, "height": 360, "bitrate_kbps": 800 } },
        { "id": "b", "video": { "codec": "h264", "width": 320, "height": 180, "resize": "scale", "bitrate_kbps": 300 } }
    ] });
    t.as_object_mut()
        .unwrap()
        .extend(fields.as_object().unwrap().clone());
    let config: Config = parse_value(&json!({
        "version": 1,
        "streams": [{ "id": "src",
            "inputs": [{ "id": "i", "type": "udp", "address": "239.1.1.1", "port": 5000 }],
            "outputs": [{ "id": "o", "type": "http_ts" }] }],
        "transcoders": [t]
    }))
    .unwrap();
    resolve(&config, &config.transcoders[0]).unwrap()
}

fn facts() -> SourceFacts {
    SourceFacts {
        width: Some(1280),
        height: Some(720),
        fps: Some(gammity_config::model::Fps { num: 25, den: 1 }),
        sar: Some((1, 1)),
        field_order: FieldOrder::Progressive,
        video_codec: Some(SourceCodec::H264),
        ..SourceFacts::default()
    }
}

/// `secs` seconds of H.264 in MPEG-TS, made by the real ffmpeg.
fn sample(ffmpeg: &PathBuf, secs: u32) -> Vec<u8> {
    let out = Command::new(ffmpeg)
        .args([
            "-hide_banner",
            "-loglevel",
            "error",
            "-f",
            "lavfi",
            "-i",
            &format!("testsrc2=s=1280x720:r=25:d={secs}"),
            "-c:v",
            "libx264",
            "-preset",
            "ultrafast",
            "-f",
            "mpegts",
            "pipe:1",
        ])
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    out.stdout
}

/// Runs a built command with listeners on its sockets; returns (exit success, stderr, bytes per
/// rendition).
fn run(
    ffmpeg: &PathBuf,
    args: &[String],
    paths: &[PathBuf],
    input: Vec<u8>,
) -> (bool, String, Vec<usize>) {
    let exited = Arc::new(AtomicBool::new(false));
    let readers: Vec<_> = paths
        .iter()
        .map(|p| {
            let _ = std::fs::remove_file(p);
            let listener = UnixListener::bind(p).unwrap();
            listener.set_nonblocking(true).unwrap();
            let exited = Arc::clone(&exited);
            std::thread::spawn(move || {
                let deadline = Instant::now() + Duration::from_secs(60);
                loop {
                    match listener.accept() {
                        Ok((mut s, _)) => {
                            s.set_nonblocking(false).unwrap();
                            let mut buf = Vec::new();
                            let _ = s.read_to_end(&mut buf);
                            return buf.len();
                        }
                        Err(_) if Instant::now() < deadline && !exited.load(Ordering::Relaxed) => {
                            std::thread::sleep(Duration::from_millis(20));
                        }
                        Err(_) => return 0,
                    }
                }
            })
        })
        .collect();
    let mut child = Command::new(ffmpeg)
        .args(args)
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let mut stdin = child.stdin.take().unwrap();
    let writer = std::thread::spawn(move || {
        let _ = stdin.write_all(&input);
    });
    let mut stderr = String::new();
    child
        .stderr
        .take()
        .unwrap()
        .read_to_string(&mut stderr)
        .unwrap();
    let status = child.wait().unwrap();
    exited.store(true, Ordering::Relaxed);
    let _ = writer.join();
    let bytes = readers.into_iter().map(|r| r.join().unwrap()).collect();
    (status.success(), stderr, bytes)
}

#[test]
fn the_probe_finds_every_gpu_and_nvenc_works_on_each() {
    let Some(m) = machine() else { return };
    let found: BTreeSet<String> = m
        .caps
        .devices
        .iter()
        .filter(|d| d.id.starts_with("nvidia:"))
        .map(|d| d.id.clone())
        .collect();
    let expected: BTreeSet<String> = m.gpus.iter().map(|i| format!("nvidia:{i}")).collect();
    assert_eq!(found, expected, "the probe and nvidia-smi disagree");
    for id in &expected {
        assert!(
            m.caps.encoder_works(id, "h264_nvenc"),
            "h264_nvenc did not pass on {id}: {:?}",
            m.caps
                .tests
                .iter()
                .find(|t| t.device == *id && t.encoder == "h264_nvenc")
        );
    }
    eprintln!("probe: {expected:?}, h264_nvenc works on every one");
}

#[test]
fn a_ladder_runs_on_the_chosen_gpu_and_only_there() {
    let Some(m) = machine() else { return };
    let chosen: u32 = std::env::var("GAMMITY_TEST_NVENC_GPU")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or_else(|| *m.gpus.last().unwrap());
    assert!(m.gpus.contains(&chosen), "GPU {chosen} does not exist");
    let t = resolved(json!({ "hw": "nvenc", "device": chosen.to_string() }));
    let s = select(&t, &m.caps, &facts()).unwrap();
    let Pipeline::Hardware(hw) = &s.pipeline else {
        panic!("{s:?}")
    };
    assert_eq!(hw.family, HwFamily::Nvidia);
    assert_eq!(hw.device, HwDevice::Index(chosen));

    let dir = std::env::temp_dir().join(format!("gmnv-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let paths: Vec<PathBuf> = ["a", "b"]
        .iter()
        .map(|r| dir.join(format!("{r}.sock")))
        .collect();
    let outputs: Vec<OutputTarget> = ["a", "b"]
        .iter()
        .zip(&paths)
        .map(|(r, p)| OutputTarget {
            rendition: (*r).into(),
            path: p.display().to_string(),
            service_name: None,
            service_provider: None,
        })
        .collect();
    let cmd = build(&BuildRequest {
        transcoder: &t,
        capabilities: &m.caps,
        source: &facts(),
        outputs: &outputs,
        pipeline: s.pipeline.clone(),
    })
    .unwrap();
    assert!(
        cmd.args.iter().any(|a| a == "h264_nvenc"),
        "no h264_nvenc in {:?}",
        cmd.args
    );

    // Long enough to catch the encoder sessions with nvidia-smi while ffmpeg runs.
    let input = sample(&m.ffmpeg, 120);
    let seen: Arc<Mutex<Vec<(u32, u32)>>> = Arc::new(Mutex::new(Vec::new()));
    let stop = Arc::new(AtomicBool::new(false));
    let watcher = {
        let (seen, stop) = (Arc::clone(&seen), Arc::clone(&stop));
        std::thread::spawn(move || {
            while !stop.load(Ordering::Relaxed) {
                let now = encoder_sessions();
                {
                    let mut all = seen.lock().unwrap();
                    for (gpu, n) in now {
                        match all.iter_mut().find(|(g, _)| *g == gpu) {
                            Some((_, max)) => *max = (*max).max(n),
                            None => all.push((gpu, n)),
                        }
                    }
                }
                std::thread::sleep(Duration::from_millis(100));
            }
        })
    };
    let (ok, stderr, bytes) = run(&m.ffmpeg, &cmd.args, &paths, input);
    stop.store(true, Ordering::Relaxed);
    watcher.join().unwrap();
    assert!(ok, "{stderr}");
    assert!(bytes.iter().all(|b| *b >= 188 * 100), "{bytes:?}\n{stderr}");

    let seen = seen.lock().unwrap().clone();
    eprintln!("encoder sessions seen per GPU: {seen:?}, bytes per rendition: {bytes:?}");
    let on_chosen = seen
        .iter()
        .find(|(g, _)| *g == chosen)
        .map_or(0, |(_, n)| *n);
    assert!(
        on_chosen >= 2,
        "no encoder sessions on GPU {chosen} (two renditions): {seen:?}"
    );
    for (gpu, n) in &seen {
        if *gpu != chosen {
            assert_eq!(*n, 0, "GPU {gpu} had {n} encoder sessions: {seen:?}");
        }
    }
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn the_gpu_manager_spreads_sessions_over_the_gpus() {
    let Some(m) = machine() else { return };
    if m.gpus.len() < 2 {
        skip("nvenc", "the spread test needs two NVIDIA GPUs");
        return;
    }
    let gpus = GpuManager::new();
    gpus.sync(&m.caps);
    assert!(
        gpus.snapshot().iter().all(|g| g.max_sessions > 0),
        "{:?}",
        gpus.snapshot()
    );
    // Four automatic ladders of two renditions each, as four transcoders would ask.
    let t = resolved(json!({ "hw": "nvenc" }));
    let choice = candidates(&t, &m.caps, &facts());
    let mut held = Vec::new();
    for i in 0..4 {
        let p = gpus
            .place(&format!("tc{i}"), &t, &choice, &facts())
            .unwrap_or_else(|e| panic!("transcoder {i}: {e}"));
        held.push(p);
    }
    let snap = gpus.snapshot();
    let per_gpu: Vec<(String, u32)> = snap
        .iter()
        .filter(|g| g.vendor == gammity_transcode::GpuVendor::Nvidia)
        .map(|g| (g.id.clone(), g.sessions))
        .collect();
    eprintln!("sessions per GPU after four ladders: {per_gpu:?}");
    assert!(
        per_gpu.iter().all(|(_, n)| *n > 0),
        "a GPU got no session: {per_gpu:?}"
    );
    let most = per_gpu.iter().map(|(_, n)| *n).max().unwrap();
    let least = per_gpu.iter().map(|(_, n)| *n).min().unwrap();
    // One ladder is three sessions (the decoder and two encoders): the spread stays within it.
    assert!(
        most - least <= 3,
        "sessions are not spread over the GPUs: {per_gpu:?}"
    );
    let families: BTreeSet<_> = m
        .caps
        .tests
        .iter()
        .filter(|t| t.ok && t.family == EncoderFamily::Nvenc)
        .map(|t| t.device.clone())
        .collect();
    assert!(families.len() >= 2, "NVENC passed on {families:?}");
    drop(held);
    assert!(gpus.snapshot().iter().all(|g| g.sessions == 0));
}
