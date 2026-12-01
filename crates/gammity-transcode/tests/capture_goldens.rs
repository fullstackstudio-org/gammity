//! Golden argument vectors of capture inputs (AD-74): raw, MJPEG and H.264 devices, with and
//! without audio, on the CPU and on every hardware family.
//!
//! `UPDATE_GOLDENS=1 cargo test -p gammity-transcode --test capture_goldens` rewrites
//! `tests/goldens/capture.golden`; review the diff before committing it. Nothing here ran on a
//! capture device or a GPU: the vectors are checked against the option tables of ffmpeg 8.0
//! only.

#![allow(clippy::unwrap_used, clippy::needless_pass_by_value)]

#[path = "common/hw_matrix.rs"]
mod hw_matrix;

use std::fs;

use gammity_config::model::Input;
use gammity_config::parse_value;
use gammity_transcode::capture::CaptureSpec;
use gammity_transcode::{BuildRequest, FfmpegCommand, OutputTarget, resolve, select};
use serde_json::{Value, json};

const GOLDEN: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/goldens/capture.golden");

/// One argument per line, options on their own line with their value after them.
fn lines(args: &[String]) -> String {
    let mut out = String::new();
    for arg in args {
        if arg.starts_with('-')
            && arg.len() > 1
            && !arg[1..].starts_with(|c: char| c.is_ascii_digit())
        {
            if !out.is_empty() {
                out.push('\n');
            }
        } else {
            out.push(' ');
        }
        if arg.contains(char::is_whitespace) {
            out.push_str(&format!("{arg:?}"));
        } else {
            out.push_str(arg);
        }
    }
    out.push('\n');
    out
}

fn command(input: Value) -> FfmpegCommand {
    let config = parse_value(&json!({
        "version": 1,
        "streams": [{
            "id": "cam",
            "inputs": [input],
            "outputs": [{ "id": "o", "type": "http_ts" }]
        }]
    }))
    .unwrap();
    let Input::Capture(capture) = &config.streams[0].inputs[0] else {
        panic!("not a capture input");
    };
    let transcoder = capture.as_transcoder("cam", &config);
    let resolved = resolve(&config, &transcoder).unwrap();
    let facts = CaptureSpec::from_input("cam", capture).facts();
    let caps = hw_matrix::capabilities();
    let selection = select(&resolved, &caps, &facts).unwrap();
    let outputs = vec![OutputTarget {
        rendition: "main".into(),
        path: "/run/gammity/transcode/1/0.sock".into(),
        service_name: Some("cam".into()),
        service_provider: None,
    }];
    gammity_transcode::build(&BuildRequest {
        transcoder: &resolved,
        capabilities: &caps,
        source: &facts,
        outputs: &outputs,
        pipeline: selection.pipeline,
    })
    .unwrap()
}

fn cases() -> Vec<(&'static str, Value)> {
    let base = |extra: Value| {
        let mut v = json!({ "id": "usb", "type": "capture", "video_device": "/dev/video0" });
        for (k, val) in extra.as_object().unwrap() {
            v[k] = val.clone();
        }
        v
    };
    let video_x264 = json!({ "codec": "h264", "bitrate_kbps": 4000, "height": 720 });
    vec![
        (
            "raw_yuyv_audio_cpu",
            base(json!({
                "format": "yuyv", "width": 640, "height": 480, "fps": 30,
                "audio_device": "hw:1,0", "hw": "none"
            })),
        ),
        (
            "mjpeg_audio_cpu",
            base(json!({
                "format": "mjpeg", "width": 1920, "height": 1080, "fps": 30,
                "audio_device": "hw:CARD=Link,DEV=0", "hw": "none",
                "video": video_x264, "audio": { "codec": "aac", "bitrate_kbps": 96 }
            })),
        ),
        (
            "mjpeg_no_audio_cpu",
            base(json!({
                "format": "mjpeg", "width": 1280, "height": 720, "fps": 25, "hw": "none"
            })),
        ),
        (
            "auto_format_defaults_cpu",
            base(json!({ "audio_device": "plughw:1,0", "hw": "none" })),
        ),
        (
            "h264_passthrough_audio",
            base(json!({
                "format": "h264", "width": 1920, "height": 1080, "fps": 30,
                "audio_device": "hw:1,0"
            })),
        ),
        (
            "h264_passthrough_no_audio",
            base(json!({ "format": "h264", "width": 1280, "height": 720, "fps": 30 })),
        ),
        (
            "h264_reencode_cpu",
            base(json!({
                "format": "h264", "width": 1920, "height": 1080, "fps": 30, "hw": "none",
                "video": { "codec": "h264", "bitrate_kbps": 2500, "height": 720 }
            })),
        ),
        (
            "raw_nvenc",
            base(json!({
                "format": "yuyv", "width": 1280, "height": 720, "fps": 30,
                "audio_device": "hw:1,0", "hw": "nvenc", "device": "0",
                "video": video_x264
            })),
        ),
        (
            "mjpeg_qsv",
            base(json!({
                "format": "mjpeg", "width": 1280, "height": 720, "fps": 30,
                "audio_device": "hw:1,0", "hw": "qsv", "device": "/dev/dri/renderD128",
                "video": video_x264
            })),
        ),
        (
            "mjpeg_vaapi",
            base(json!({
                "format": "mjpeg", "width": 1280, "height": 720, "fps": 30,
                "audio_device": "hw:1,0", "hw": "vaapi", "device": "/dev/dri/renderD128",
                "video": video_x264
            })),
        ),
        (
            "raw_amf",
            base(json!({
                "format": "nv12", "width": 1280, "height": 720, "fps": 30,
                "audio_device": "hw:1,0", "hw": "amf", "device": "/dev/dri/renderD129",
                "video": video_x264
            })),
        ),
        (
            "h264_decoded_and_encoded_on_nvidia",
            base(json!({
                "format": "h264", "width": 1920, "height": 1080, "fps": 30,
                "audio_device": "hw:1,0", "hw": "nvenc", "device": "0",
                "video": { "codec": "h264", "bitrate_kbps": 2500, "height": 720 }
            })),
        ),
    ]
}

fn render() -> String {
    let mut out = String::new();
    for (name, input) in cases() {
        let command = command(input);
        out.push_str(&format!("### {name}\n"));
        out.push_str(&format!(
            "# hw={} device={} decoder={}\n",
            command.pipeline.hw,
            command.pipeline.device.as_deref().unwrap_or("-"),
            command.pipeline.decoder
        ));
        out.push_str(&lines(&command.args));
    }
    out
}

#[test]
fn golden_vectors() {
    let actual = render();
    if std::env::var_os("UPDATE_GOLDENS").is_some() {
        fs::write(GOLDEN, &actual).unwrap();
        return;
    }
    let expected = fs::read_to_string(GOLDEN).expect("run with UPDATE_GOLDENS=1 to create it");
    if expected != actual {
        let first = expected
            .split("### ")
            .zip(actual.split("### "))
            .find(|(e, a)| e != a)
            .map_or("a case was added or removed", |(_, a)| {
                a.lines().next().unwrap_or("")
            });
        panic!("golden vectors differ, first at case {first:?}; UPDATE_GOLDENS=1 to rewrite");
    }
}

#[test]
fn every_case_reads_devices_and_never_a_pipe() {
    for (name, input) in cases() {
        let has_audio = input.get("audio_device").is_some();
        let args = command(input).args;
        let text = args.join(" ");
        assert!(!text.contains("pipe:0"), "{name}: {text}");
        assert!(text.contains("-f v4l2"), "{name}: {text}");
        assert_eq!(text.contains("-f alsa"), has_audio, "{name}: {text}");
        let inputs = args.iter().filter(|a| *a == "-i").count();
        assert_eq!(inputs, 1 + usize::from(has_audio), "{name}: {text}");
        // The device is only ever an input: the one output is the unix socket.
        assert!(text.ends_with("0.sock"), "{name}: {text}");
        assert_eq!(text.contains("-map 1:a?"), has_audio, "{name}: {text}");
        assert_eq!(
            text.contains("aresample=async=1"),
            has_audio && !text.contains("-c:a copy"),
            "{name}: {text}"
        );
    }
}

#[test]
fn passthrough_copies_the_h264_and_nothing_else_touches_the_picture() {
    let args = command(
        cases()
            .into_iter()
            .find(|(n, _)| *n == "h264_passthrough_audio")
            .unwrap()
            .1,
    )
    .args
    .join(" ");
    assert!(args.contains("-map 0:v:0 -c:v copy"), "{args}");
    assert!(!args.contains("-filter_complex"), "{args}");
}
