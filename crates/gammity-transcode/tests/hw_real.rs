//! The VAAPI pipeline against the real ffmpeg and the real render node of this machine (task
//! 13.5). Skipped with a message when there is no ffmpeg or no render node with a VAAPI driver
//! (macOS, CI, a host whose only GPUs are NVIDIA: its `renderD128` belongs to the NVIDIA driver
//! and VAAPI does not run on it); `E2E_REQUIRE` naming `ffmpeg` or `vaapi` (or `all`) makes the
//! skip a failure.
//!
//! On a node whose VAAPI works (an Intel or AMD GPU) the test runs the built command end to end
//! and checks that every rendition delivers MPEG-TS. On a node whose VAAPI does not work (the
//! test VM's `vmwgfx` render node, a software renderer without a VAAPI driver) it checks the
//! failure path for real: the probe records the failing tests, `hw: "vaapi"` is refused with
//! the probe's reason, `hw: "auto"` falls back to the CPU, and a VAAPI command forced onto the
//! node fails with an ffmpeg message the supervisor classifies as permanent.

#![allow(
    clippy::unwrap_used,
    clippy::print_stderr,
    clippy::needless_pass_by_value
)]

use std::io::{Read, Write};
use std::os::unix::net::UnixListener;
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use gammity_config::{model::Config, parse_value};
use gammity_transcode::probe::{DeviceTestKind, EncoderFamily};
use gammity_transcode::{
    BuildRequest, DecodeOn, FieldOrder, HwDevice, HwFamily, HwPipeline, OutputTarget, Pipeline,
    ProbeOptions, SourceCodec, SourceFacts, build, probe, resolve, select,
};
use serde_json::json;

/// Kernel drivers whose render nodes can run VAAPI (Intel, AMD).
const VAAPI_DRIVERS: [&str; 4] = ["i915", "xe", "amdgpu", "radeon"];

/// Drivers of virtual or software GPUs: VAAPI does not work on them, which is what the failure
/// path of the test checks for real (the test VM's `vmwgfx` node).
const FAILURE_PATH_DRIVERS: [&str; 5] = ["vmwgfx", "virtio_gpu", "vkms", "vgem", "bochs-drm"];

/// The kernel driver behind a render node, from `/sys/class/drm/<node>/device/driver`.
fn driver_of(node_name: &str) -> Option<String> {
    let link = std::fs::read_link(format!("/sys/class/drm/{node_name}/device/driver")).ok()?;
    Some(link.file_name()?.to_str()?.to_owned())
}

/// The first render node whose driver is a VAAPI driver (or a virtual one that exercises the
/// failure path). A host with an NVIDIA GPU lists its render node first, and VAAPI is not
/// served by it, so the nodes are chosen by driver and not by name.
fn render_node() -> Result<String, String> {
    let mut names: Vec<String> = std::fs::read_dir("/dev/dri")
        .map_err(|_| "no DRM render node (/dev/dri/renderD*)".to_owned())?
        .filter_map(|e| e.ok()?.file_name().into_string().ok())
        .filter(|n| n.starts_with("renderD"))
        .collect();
    names.sort();
    if names.is_empty() {
        return Err("no DRM render node (/dev/dri/renderD*)".to_owned());
    }
    let mut passed_over = Vec::new();
    for name in &names {
        let driver = driver_of(name);
        let usable = driver
            .as_deref()
            .is_some_and(|d| VAAPI_DRIVERS.contains(&d) || FAILURE_PATH_DRIVERS.contains(&d));
        if usable {
            return Ok(format!("/dev/dri/{name}"));
        }
        passed_over.push(format!(
            "{name} ({})",
            driver.as_deref().unwrap_or("unknown driver")
        ));
    }
    Err(format!(
        "no render node with a VAAPI driver ({}); found {}",
        VAAPI_DRIVERS.join(", "),
        passed_over.join(", ")
    ))
}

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

fn resolved(fields: serde_json::Value) -> gammity_transcode::ResolvedTranscoder {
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

/// Two seconds of H.264 in MPEG-TS, made by the real ffmpeg.
fn sample(ffmpeg: &PathBuf) -> Vec<u8> {
    let out = Command::new(ffmpeg)
        .args([
            "-hide_banner",
            "-loglevel",
            "error",
            "-f",
            "lavfi",
            "-i",
            "testsrc2=s=1280x720:r=25:d=2",
            "-c:v",
            "libx264",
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
                let deadline = Instant::now() + Duration::from_secs(20);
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
    // Unblock listeners that were never connected.
    let bytes = readers.into_iter().map(|r| r.join().unwrap()).collect();
    (status.success(), stderr, bytes)
}

#[test]
fn vaapi_on_the_real_render_node() {
    let opts = ProbeOptions::detect(None);
    let Some(ffmpeg) = opts.ffmpeg.clone() else {
        skip("ffmpeg", "no ffmpeg in PATH");
        return;
    };
    let node = match render_node() {
        Ok(node) => node,
        Err(why) => {
            skip("vaapi", &why);
            return;
        }
    };
    let caps = probe(&opts);
    if !caps.has_encoder("h264_vaapi") || !caps.has_filter("scale_vaapi") {
        skip("vaapi", "this ffmpeg has no VAAPI support");
        return;
    }
    // The probe lists the render nodes it found; a node it did not test cannot be checked.
    if !caps
        .tests
        .iter()
        .any(|t| t.device == node && t.encoder == "h264_vaapi")
    {
        skip(
            "vaapi",
            &format!("the probe recorded no h264_vaapi test for {node}"),
        );
        return;
    }
    let works = caps.encoder_works(&node, "h264_vaapi")
        && caps
            .device_test(
                &node,
                EncoderFamily::Vaapi,
                DeviceTestKind::Filter,
                "scale_vaapi",
            )
            .is_some_and(|t| t.ok);
    let explicit = resolved(json!({ "hw": "vaapi", "device": node }));
    let auto = resolved(json!({}));
    let dir = std::env::temp_dir().join(format!("gmhw-{}", std::process::id()));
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

    if works {
        eprintln!("{node}: VAAPI works, running the pipeline");
        let s = select(&explicit, &caps, &facts()).unwrap();
        let Pipeline::Hardware(hw) = &s.pipeline else {
            panic!("{s:?}")
        };
        assert_eq!(hw.family, HwFamily::Vaapi);
        let cmd = build(&BuildRequest {
            transcoder: &explicit,
            capabilities: &caps,
            source: &facts(),
            outputs: &outputs,
            pipeline: s.pipeline.clone(),
        })
        .unwrap();
        let (ok, stderr, bytes) = run(&ffmpeg, &cmd.args, &paths, sample(&ffmpeg));
        assert!(ok, "{stderr}");
        assert!(bytes.iter().all(|b| *b >= 188 * 10), "{bytes:?}\n{stderr}");
    } else {
        eprintln!("{node}: VAAPI does not work here, checking the failure path");
        // The probe recorded why.
        let failed = caps
            .tests
            .iter()
            .find(|t| t.device == node && t.encoder == "h264_vaapi")
            .unwrap();
        assert!(!failed.ok);
        eprintln!("probe: {}", failed.error.as_deref().unwrap_or(""));
        // An explicit family is refused with that reason.
        let err = select(&explicit, &caps, &facts()).unwrap_err();
        assert!(err.to_string().contains("did not pass"), "{err}");
        // auto falls back to the CPU and says so.
        let s = select(&auto, &caps, &facts()).unwrap();
        assert_eq!(s.pipeline, Pipeline::Software);
        assert!(s.notes.iter().any(|n| n.contains(&node)), "{:?}", s.notes);
        // A VAAPI command forced onto the node fails with a permanent error.
        let forced = Pipeline::Hardware(HwPipeline {
            family: HwFamily::Vaapi,
            device: HwDevice::RenderNode(node.clone()),
            decode: DecodeOn::Software,
            decode_reason: Some("forced by the test".into()),
            cpu_renditions: Vec::new(),
            split: None,
        });
        let cmd = build(&BuildRequest {
            transcoder: &explicit,
            capabilities: &caps,
            source: &facts(),
            outputs: &outputs,
            pipeline: forced,
        })
        .unwrap();
        let (ok, stderr, _) = run(&ffmpeg, &cmd.args, &paths, sample(&ffmpeg));
        assert!(!ok, "VAAPI ran although the probe failed:\n{stderr}");
        assert!(
            stderr
                .lines()
                .any(gammity_transcode::worker::is_permanent_error),
            "no permanent error in:\n{stderr}"
        );
        eprintln!(
            "ffmpeg: {}",
            stderr
                .lines()
                .find(|l| gammity_transcode::worker::is_permanent_error(l))
                .unwrap_or("")
        );
    }
    let _ = std::fs::remove_dir_all(&dir);
}
