//! Capture inputs (AD-74): parsing, the transcoder a capture input stands for, the platform
//! rule, the diff and the schema.

#![allow(clippy::unwrap_used)]

mod support;

use gammity_config::diff::{StreamChange, diff};
use gammity_config::model::{CAPTURE_RENDITION, CaptureFormat, Input, Video, VideoCodec};
use gammity_config::{parse_value, validate};
use serde_json::{Value, json};
use support::{assert_error, base, errors};

fn capture() -> Value {
    json!({
        "id": "usb", "type": "capture",
        "video_device": "/dev/v4l/by-id/usb-Elgato_Cam_Link_4K-video-index0",
        "audio_device": "hw:CARD=Link,DEV=0",
        "format": "mjpeg", "width": 1280, "height": 720, "fps": 30
    })
}

/// Stream `a` (udp) and stream `cam` (capture).
fn config(input: &Value) -> Value {
    let mut c = base();
    c["streams"].as_array_mut().unwrap().push(json!({
        "id": "cam",
        "inputs": [input],
        "outputs": [{ "id": "o", "type": "http_ts" }]
    }));
    c
}

fn input_of(c: &Value) -> gammity_config::model::CaptureInput {
    let config = parse_value(c).unwrap();
    let Input::Capture(i) = config.streams[1].inputs[0].clone() else {
        panic!("not a capture input");
    };
    i
}

#[test]
fn a_capture_input_round_trips_and_omits_its_defaults() {
    let c = config(&capture());
    let config = parse_value(&c).unwrap();
    let out = serde_json::to_value(&config).unwrap();
    let back = &out["streams"][1]["inputs"][0];
    assert_eq!(back["type"], "capture");
    assert_eq!(back["format"], "mjpeg");
    assert!(back.get("enabled").is_none());
    assert_eq!(parse_value(&out).unwrap(), config);
    // `auto` is the default and is not written.
    let mut plain = capture();
    plain["format"] = json!("auto");
    let out = serde_json::to_value(parse_value(&config_with(&plain)).unwrap()).unwrap();
    assert!(out["streams"][1]["inputs"][0].get("format").is_none());
}

fn config_with(input: &Value) -> Value {
    config(input)
}

#[test]
fn unknown_fields_and_formats_are_refused() {
    let mut bad = capture();
    bad["bitrate"] = json!(1);
    assert!(parse_value(&config(&bad)).is_err());
    let mut bad = capture();
    bad["format"] = json!("rgb");
    assert!(parse_value(&config(&bad)).is_err());
}

#[test]
fn the_transcoder_of_an_input_has_one_main_rendition() {
    let i = input_of(&config(&capture()));
    let config = parse_value(&config(&capture())).unwrap();
    let t = i.as_transcoder("cam", &config);
    assert_eq!(t.id, "capture:cam:usb");
    assert_eq!(t.source, "cam");
    assert_eq!(t.renditions.len(), 1);
    assert_eq!(t.renditions[0].id, CAPTURE_RENDITION);
    // The default is an H.264 encode with a bitrate (the validation insists on one).
    let Video::Encode(v) = &t.renditions[0].video else {
        panic!("expected an encode");
    };
    assert_eq!(v.codec, VideoCodec::H264);
    assert!(v.bitrate_kbps.is_some());
    assert_eq!(i.format, CaptureFormat::Mjpeg);
}

#[test]
fn an_h264_device_is_passed_through_unless_an_encode_is_configured() {
    let mut c = capture();
    c["format"] = json!("h264");
    let cfg = config(&c);
    let parsed = parse_value(&cfg).unwrap();
    let t = input_of(&cfg).as_transcoder("cam", &parsed);
    assert_eq!(t.renditions[0].video, Video::copy());

    c["video"] = json!({ "codec": "h264", "bitrate_kbps": 2000 });
    let cfg = config(&c);
    let parsed = parse_value(&cfg).unwrap();
    let t = input_of(&cfg).as_transcoder("cam", &parsed);
    assert!(matches!(t.renditions[0].video, Video::Encode(_)));
}

#[test]
fn a_profile_lends_its_first_rendition_and_its_settings() {
    let mut cfg = config(&{
        let mut c = capture();
        c["profile"] = json!("p");
        c
    });
    cfg["transcode_profiles"] = json!([{
        "id": "p", "hw": "nvenc", "gop_s": 1.0,
        "renditions": [
            { "id": "hd", "video": { "codec": "hevc", "height": 720, "bitrate_kbps": 3000 } },
            { "id": "sd", "video": { "codec": "h264", "height": 360, "bitrate_kbps": 800 } }
        ]
    }]);
    let parsed = parse_value(&cfg).unwrap();
    let t = input_of(&cfg).as_transcoder("cam", &parsed);
    assert_eq!(t.profile.as_deref(), Some("p"));
    assert_eq!(t.renditions.len(), 1, "the profile's ladder is replaced");
    let Video::Encode(v) = &t.renditions[0].video else {
        panic!("expected an encode");
    };
    assert_eq!(v.codec, VideoCodec::Hevc);
    // The settings other than the video come through `profile` at resolve time.
    assert!(
        support::errors(&cfg)
            .iter()
            .all(|e| !e.path.contains("capture"))
    );
}

#[test]
fn on_linux_the_rules_apply_and_elsewhere_the_input_is_refused() {
    let valid = config(&capture());
    let found = errors(&valid);
    if cfg!(target_os = "linux") {
        assert!(found.is_empty(), "{found:?}");
        let mut bad = capture();
        bad["video_device"] = json!("/dev/sda");
        assert_error(
            &config(&bad),
            "streams[1].inputs[0].video_device",
            "/dev/videoN",
        );
    } else {
        assert!(
            found
                .iter()
                .any(|i| i.path == "streams[1].inputs[0].type" && i.message.contains("Linux")),
            "{found:?}"
        );
    }
    // Whatever the platform: the validation of a whole config does not panic.
    let _ = validate(&parse_value(&valid).unwrap());
}

#[test]
fn changing_a_capture_input_restarts_only_its_stream() {
    let old = parse_value(&config(&capture())).unwrap();
    let mut changed = capture();
    changed["fps"] = json!(25);
    let new = parse_value(&config(&changed)).unwrap();
    let d = diff(&old, &new);
    let change = |id: &str| d.streams.iter().find(|s| s.id == id).map(|s| s.change);
    assert_eq!(change("cam"), Some(StreamChange::Restart));
    assert!(
        matches!(change("a"), None | Some(StreamChange::Unchanged)),
        "the other stream must not be touched: {:?}",
        change("a")
    );
    // Removing it removes only that stream's input; the stream restarts.
    let mut without = config(&capture());
    without["streams"][1]["inputs"] =
        json!([{ "id": "i", "type": "udp", "address": "239.1.1.2", "port": 5002 }]);
    let d = diff(&old, &parse_value(&without).unwrap());
    assert_eq!(
        d.streams.iter().find(|s| s.id == "cam").map(|s| s.change),
        Some(StreamChange::Restart)
    );
}

#[test]
fn the_schema_knows_the_input() {
    let schema = gammity_config::json_schema();
    let text = serde_json::to_string(&schema).unwrap();
    assert!(text.contains("\"capture\""));
    assert!(text.contains("video_device"));
}
