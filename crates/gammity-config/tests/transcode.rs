//! Transcoding config (task 13.1): `transcoders[]`, `transcode_profiles[]`,
//! `settings.transcoding`, the `transcode` input, the diff and the schema round trip.

#![allow(clippy::unwrap_used)]
#![recursion_limit = "512"]

mod support;

use gammity_config::diff::{Section, SectionAction, diff};
use gammity_config::model::{Fps, Input, Video};
use gammity_config::{load_str, parse_value};
use serde_json::{Value, json};
use support::{assert_error, assert_valid, assert_warning, base, errors};

/// A valid config with one transcoder over stream `a`.
fn config() -> Value {
    let mut c = base();
    c["transcoders"] = json!([{
        "id": "t1",
        "source": "a",
        "renditions": [
            { "id": "hd", "video": { "codec": "h264", "width": 1280, "height": 720, "bitrate_kbps": 3000 } },
            { "id": "sd", "video": { "codec": "h264", "width": 640, "bitrate_kbps": 900 } }
        ]
    }]);
    c
}

/// Sets `value` at `path` ("transcoders[0].gop_s") in `c`.
fn set(c: &mut Value, path: &str, value: Value) {
    let mut cur = c;
    let parts: Vec<&str> = path.split('.').collect();
    for (n, part) in parts.iter().enumerate() {
        let (key, index) = match part.split_once('[') {
            Some((k, i)) => (k, Some(i.trim_end_matches(']').parse::<usize>().unwrap())),
            None => (*part, None),
        };
        let last = n == parts.len() - 1;
        if last && index.is_none() {
            cur[key] = value;
            return;
        }
        cur = &mut cur[key];
        if let Some(i) = index {
            cur = &mut cur[i];
            if last {
                *cur = value;
                return;
            }
        }
    }
}

fn with(path: &str, value: Value) -> Value {
    let mut c = config();
    set(&mut c, path, value);
    c
}

const HD: &str = "transcoders[0].renditions[0].video";

#[test]
fn a_plain_transcoder_is_valid() {
    assert_valid(&config());
}

#[test]
fn every_field_survives_a_round_trip() {
    let full = json!({
        "version": 1,
        "settings": { "transcoding": {
            "max_processes": 4, "nice": 10,
            "gpus": [
                { "device": "0", "max_sessions": 3, "max_memory_mb": 4096 },
                { "device": "/dev/dri/renderD128", "enabled": false }
            ]
        }},
        "streams": [{
            "id": "a",
            "inputs": [{ "id": "i", "type": "udp", "address": "239.1.1.1", "port": 5000 }],
            "outputs": [{ "id": "o", "type": "http_ts" }]
        }, {
            "id": "a_hd",
            "inputs": [{ "id": "t", "type": "transcode", "transcoder": "t1", "rendition": "hd",
                        "pnr": 1, "priority": 1, "timeout_s": 10 }],
            "outputs": [{ "id": "o", "type": "http_ts" }]
        }],
        "transcode_profiles": [{
            "id": "base",
            "description": "Common settings",
            "hw": "vaapi", "device": "/dev/dri/renderD128", "decode": "hw",
            "deinterlace": "adaptive", "deinterlace_rate": "field",
            "crop": { "x": 0, "y": 2, "width": 1920, "height": 1076 },
            "gop_frames": 50, "open_gop": false, "fps": "30000/1001",
            "logo": { "file": "brand/logo.png", "when": "before_resize", "position": "top_left",
                      "offset": { "x": 10, "y": 12 }, "opacity": 0.8 },
            "burn": [
                { "type": "text", "name": "slate", "text": "LIVE", "font": "brand/sans.ttf",
                  "size": 40, "color": "#ffcc00", "position": "top",
                  "offset": { "x": 0, "y": 20 },
                  "box": { "color": "#000000", "opacity": 0.4, "padding": 6 } },
                { "type": "time", "name": "clock", "format": "%H:%M:%S", "timezone": "Europe/Amsterdam" },
                { "type": "subtitles", "track": "nld" }
            ],
            "on_full": "split",
            "audio": { "codec": "aac", "bitrate_kbps": 128, "sample_rate": 48000, "layout": "stereo",
                       "volume_db": -3.0,
                       "loudness": { "target_lufs": -23.0, "true_peak_db": -1.0, "range_lu": 7.0 } },
            "audio_tracks": [
                { "language": "nld", "out_pid": 257, "out_language": "nld",
                  "audio": { "codec": "ac3", "bitrate_kbps": 384, "layout": "5.1" } },
                { "index": 1, "audio": { "codec": "copy" } },
                { "pid": 300, "audio": { "codec": "opus", "channels": 2, "volume": 1.5, "split_channels": false } }
            ],
            "subtitles": "copy", "data": "drop"
        }],
        "transcoders": [{
            "id": "t1", "source": "a", "profile": "base",
            "hw": "none",
            "renditions": [
                { "id": "hd",
                  "video": { "codec": "hevc", "width": 1920, "height": 1080, "resize": "fit",
                             "background": "#101010", "sar": "1:1", "rc": "vbr",
                             "bitrate_kbps": 6000, "max_bitrate_kbps": 8000, "buffer_ms": 3000,
                             "profile": "main10", "level": "4.1", "preset": "slow",
                             "b_frames": 3, "refs": 4, "interlace": "tff", "pix_fmt": "yuv420p10le",
                             "fps": 25, "logo": { "file": "hd.png" },
                             "burn": [{ "type": "text", "text": "HD" }],
                             "encoder_options": { "aq-mode": "3", "tune": "zerolatency" } },
                  "audio": { "codec": "mp2", "bitrate_kbps": 192 } },
                { "id": "crf", "video": { "codec": "av1", "width": 1280, "height": 720, "rc": "crf",
                                          "crf": 30, "max_bitrate_kbps": 3000, "dar": "16:9" } },
                { "id": "mpeg2", "video": { "codec": "mpeg2", "bitrate_kbps": 4000, "rc": "cbr" } },
                { "id": "audio_only", "video": "copy", "audio": { "codec": "alaw" } }
            ]
        }]
    });
    let issues = errors(&full);
    assert!(issues.is_empty(), "{}", support::render(&issues));
    let loaded = load_str(&full.to_string()).unwrap();
    let config = loaded.config;
    assert_eq!(config.transcoders[0].renditions.len(), 4);
    assert_eq!(
        config.transcode_profiles[0].fps,
        Some(Fps {
            num: 30_000,
            den: 1001
        })
    );
    let Video::Encode(hd) = &config.transcoders[0].renditions[0].video else {
        panic!("hd is an encoder setup");
    };
    assert_eq!(hd.fps, Some(Fps { num: 25, den: 1 }));
    assert_eq!(hd.encoder_options["tune"], "zerolatency");
    assert!(matches!(
        config.transcoders[0].renditions[3].video,
        Video::Copy(_)
    ));
    assert!(matches!(config.streams[1].inputs[0], Input::Transcode(_)));

    // Written back and read again: the same config; and the written value is the input value.
    let written = serde_json::to_value(&config).unwrap();
    assert_eq!(written, full);
    let again = parse_value(&written).unwrap();
    assert_eq!(again, config);

    // The schema accepts the example: no property of it is missing from the schema.
    let schema = gammity_config::json_schema();
    let defs = &schema["$defs"];
    for name in [
        "Transcoder",
        "TranscodeProfile",
        "VideoEncode",
        "AudioProfile",
        "Burn",
        "Logo",
    ] {
        assert!(defs.get(name).is_some(), "schema lacks {name}");
    }
    assert!(schema["properties"].get("transcoders").is_some());
    assert!(schema["properties"].get("transcode_profiles").is_some());
}

#[test]
fn defaults_stay_out_of_the_file() {
    let plain = serde_json::to_value(load_str(r#"{ "version": 1 }"#).unwrap().config).unwrap();
    assert!(plain.get("transcoders").is_none());
    assert!(plain.get("transcode_profiles").is_none());
    assert!(plain["settings"].get("transcoding").is_none());
}

#[test]
fn ids_are_checked_and_unique() {
    assert_error(
        &with("transcoders[0].id", json!("Bad Id")),
        "transcoders[0].id",
        "invalid id",
    );
    let mut c = config();
    let first = c["transcoders"][0].clone();
    c["transcoders"].as_array_mut().unwrap().push(first);
    assert_error(&c, "transcoders[1].id", "also appears in transcoders[0]");

    let mut c = config();
    c["transcode_profiles"] = json!([{ "id": "p" }, { "id": "p" }, { "id": "Bad" }]);
    assert_error(
        &c,
        "transcode_profiles[1].id",
        "also appears in transcode_profiles[0]",
    );
    assert_error(&c, "transcode_profiles[2].id", "invalid id");

    let mut c = config();
    c["transcoders"][0]["renditions"][1]["id"] = json!("hd");
    assert_error(&c, "transcoders[0].renditions[1].id", "also appears");
}

#[test]
fn references_must_exist() {
    assert_error(
        &with("transcoders[0].source", json!("nope")),
        "transcoders[0].source",
        "not a stream",
    );
    assert_error(
        &with("transcoders[0].profile", json!("nope")),
        "transcoders[0].profile",
        "not a transcode profile",
    );
    let mut c = config();
    c["transcoders"][0]["renditions"] = json!([]);
    assert_error(&c, "transcoders[0].renditions", "at least one rendition");
    // A profile can supply the ladder.
    c["transcode_profiles"] =
        json!([{ "id": "p", "renditions": [{ "id": "r", "video": "copy" }] }]);
    c["transcoders"][0]["profile"] = json!("p");
    assert_valid(&c);
}

fn transcode_input_config() -> Value {
    let mut c = config();
    c["streams"].as_array_mut().unwrap().push(json!({
        "id": "a_hd",
        "inputs": [{ "id": "t", "type": "transcode", "transcoder": "t1", "rendition": "hd" }],
        "outputs": [{ "id": "o", "type": "http_ts" }]
    }));
    c
}

#[test]
fn transcode_inputs_name_an_existing_rendition() {
    assert_valid(&transcode_input_config());
    let mut c = transcode_input_config();
    c["streams"][1]["inputs"][0]["transcoder"] = json!("zzz");
    assert_error(&c, "streams[1].inputs[0].transcoder", "not a transcoder");
    let mut c = transcode_input_config();
    c["streams"][1]["inputs"][0]["rendition"] = json!("uhd");
    assert_error(
        &c,
        "streams[1].inputs[0].rendition",
        "not a rendition of transcoder",
    );
    let mut c = transcode_input_config();
    c["transcoders"][0]["enabled"] = json!(false);
    assert_warning(&c, "streams[1].inputs[0].transcoder", "disabled");
}

#[test]
fn outputs_of_an_av1_rendition_are_checked() {
    let mut c = transcode_input_config();
    c["transcoders"][0]["renditions"][0]["video"] =
        json!({ "codec": "av1", "width": 1280, "height": 720, "bitrate_kbps": 2000 });
    c["streams"][1]["outputs"] = json!([
        { "id": "ts", "type": "http_ts" },
        { "id": "hls", "type": "hls", "container": "fmp4" },
        { "id": "hlsts", "type": "hls", "path": "/hlsts/a_hd" },
        { "id": "dash", "type": "dash" },
        { "id": "push", "type": "rtmp", "mode": "listener" },
        { "id": "rtsp", "type": "rtsp" },
        { "id": "jpg", "type": "preview" }
    ]);
    c["rtsp"] = json!({ "listeners": [{ "bind": "127.0.0.1:8554" }] });
    // TS, fMP4 HLS and DASH carry AV1 as they are.
    for i in [0, 1, 3] {
        let path = format!("streams[1].outputs[{i}]");
        assert!(
            support::warnings(&c)
                .iter()
                .all(|w| !w.path.starts_with(&path))
                && errors(&c).iter().all(|e| !e.path.starts_with(&path)),
            "{path}"
        );
    }
    assert_warning(
        &c,
        "streams[1].outputs[2].container",
        "use container \"fmp4\"",
    );
    assert_warning(&c, "streams[1].outputs[4]", "enhanced RTMP (av01)");
    assert_error(&c, "streams[1].outputs[5]", "RTSP server cannot send");
    assert_warning(&c, "streams[1].outputs[6]", "no preview images");

    // Encryption is refused; H.264 renditions are not concerned.
    c["drm"] = json!({ "providers": [
        { "id": "p", "type": "static", "keys": [
            { "key_id": "0123456789abcdef0123456789abcdef", "key": "00112233445566778899aabbccddeeff" }
        ] }
    ] });
    c["settings"] = json!({ "clearkey_licence": {} });
    c["streams"][1]["outputs"][3]["drm"] = json!({ "provider": "p", "systems": ["clearkey"] });
    assert_error(&c, "streams[1].outputs[3].drm", "cannot encrypt");
    c["transcoders"][0]["renditions"][0]["video"]["codec"] = json!("h264");
    assert!(errors(&c).iter().all(|e| !e.message.contains("AV1")));
}

#[test]
fn a_rendition_stream_with_a_plain_backup_gets_a_warning() {
    // A fallback on the rendition stream bypasses the transcoder (task 13.12).
    let mut c = transcode_input_config();
    c["streams"][1]["inputs"]
        .as_array_mut()
        .unwrap()
        .push(json!({ "id": "slate", "type": "image", "path": "/srv/slate.png" }));
    assert_warning(
        &c,
        "streams[1].inputs[1]",
        "put the fallback on the source stream \"a\"",
    );
    // Not when the backup is disabled, nor for a second rendition as backup.
    c["streams"][1]["inputs"][1]["enabled"] = json!(false);
    assert!(
        support::warnings(&c)
            .iter()
            .all(|w| w.path != "streams[1].inputs[1]")
    );
    let mut c = transcode_input_config();
    c["streams"][1]["inputs"]
        .as_array_mut()
        .unwrap()
        .push(json!({ "id": "t2", "type": "transcode", "transcoder": "t1", "rendition": "sd" }));
    assert!(
        support::warnings(&c)
            .iter()
            .all(|w| w.path != "streams[1].inputs[1]")
    );
}

#[test]
fn a_transcoder_must_not_feed_on_its_own_renditions() {
    // t1 reads stream a; a gets its input from a rendition of t1.
    let mut c = transcode_input_config();
    c["streams"][0]["inputs"] =
        json!([{ "id": "t", "type": "transcode", "transcoder": "t1", "rendition": "hd" }]);
    assert_error(&c, "transcoders[0].source", "would feed on its own output");

    // The loop can be longer: t1 reads a, a reads a rendition of t2, t2 reads b, b reads a rendition of t1.
    let mut c = config();
    c["streams"].as_array_mut().unwrap().push(json!({
        "id": "b",
        "inputs": [{ "id": "t", "type": "transcode", "transcoder": "t1", "rendition": "hd" }],
        "outputs": [{ "id": "o", "type": "http_ts" }]
    }));
    c["streams"][0]["inputs"] =
        json!([{ "id": "t", "type": "transcode", "transcoder": "t2", "rendition": "r" }]);
    c["transcoders"].as_array_mut().unwrap().push(json!({
        "id": "t2", "source": "b", "renditions": [{ "id": "r", "video": "copy" }]
    }));
    let found = errors(&c);
    assert!(
        found
            .iter()
            .any(|i| i.message.contains("would feed on its own output")),
        "{}",
        support::render(&found)
    );

    // A chain without a loop is fine: t2 reads a rendition of t1.
    let mut c = config();
    c["streams"].as_array_mut().unwrap().push(json!({
        "id": "b",
        "inputs": [{ "id": "t", "type": "transcode", "transcoder": "t1", "rendition": "hd" }],
        "outputs": [{ "id": "o", "type": "http_ts" }]
    }));
    c["transcoders"].as_array_mut().unwrap().push(json!({
        "id": "t2", "source": "b", "renditions": [{ "id": "r", "video": "copy" }]
    }));
    assert_valid(&c);
}

#[test]
fn dimensions_must_be_even_and_in_range() {
    assert_error(
        &with(&format!("{HD}.width"), json!(1281)),
        &format!("{HD}.width"),
        "even number",
    );
    assert_error(
        &with(&format!("{HD}.height"), json!(721)),
        &format!("{HD}.height"),
        "even number",
    );
    assert_error(
        &with(&format!("{HD}.width"), json!(8)),
        &format!("{HD}.width"),
        "between 16",
    );
    assert_error(
        &with(&format!("{HD}.height"), json!(5000)),
        &format!("{HD}.height"),
        "between 16",
    );
    assert_error(
        &with(
            "transcoders[0].crop",
            json!({ "x": 1, "y": 0, "width": 640, "height": 480 }),
        ),
        "transcoders[0].crop.x",
        "even",
    );
    assert_error(
        &with(
            "transcoders[0].crop",
            json!({ "x": 0, "y": 0, "width": 641, "height": 480 }),
        ),
        "transcoders[0].crop.width",
        "even",
    );
}

#[test]
fn resize_background_and_aspect_rules() {
    // sd has only a width: resize needs both.
    let mut c = config();
    c["transcoders"][0]["renditions"][1]["video"]["resize"] = json!("crop");
    assert_error(
        &c,
        "transcoders[0].renditions[1].video.resize",
        "needs both width and height",
    );
    let mut c = config();
    c["transcoders"][0]["renditions"][0]["video"]["resize"] = json!("scale");
    c["transcoders"][0]["renditions"][0]["video"]["background"] = json!("#000000");
    assert_error(
        &c,
        &format!("{HD}.background"),
        "only applies to resize \"fit\"",
    );
    assert_error(
        &with(&format!("{HD}.sar"), json!("16-9")),
        &format!("{HD}.sar"),
        "ratio N:D",
    );
    let mut c = config();
    c["transcoders"][0]["renditions"][0]["video"]["sar"] = json!("1:1");
    c["transcoders"][0]["renditions"][0]["video"]["dar"] = json!("16:9");
    assert_error(&c, &format!("{HD}.dar"), "exclusive");
}

#[test]
fn rate_control_rules() {
    let rc = |extra: Value| {
        let mut c = config();
        let video = &mut c["transcoders"][0]["renditions"][0]["video"];
        video.as_object_mut().unwrap().remove("bitrate_kbps");
        for (k, v) in extra.as_object().unwrap() {
            video[k] = v.clone();
        }
        c
    };
    assert_error(
        &rc(json!({ "rc": "cbr" })),
        &format!("{HD}.bitrate_kbps"),
        "required for rc \"cbr\"",
    );
    assert_error(
        &rc(json!({ "rc": "cbr", "bitrate_kbps": 2000, "max_bitrate_kbps": 3000 })),
        &format!("{HD}.max_bitrate_kbps"),
        "cbr has no peak",
    );
    assert_error(
        &rc(json!({ "rc": "vbr" })),
        &format!("{HD}.bitrate_kbps"),
        "required for rc \"vbr\"",
    );
    assert_error(
        &rc(json!({ "bitrate_kbps": 4000, "max_bitrate_kbps": 3000 })),
        &format!("{HD}.max_bitrate_kbps"),
        "at least bitrate_kbps",
    );
    assert_error(
        &rc(json!({ "rc": "crf" })),
        &format!("{HD}.crf"),
        "required for rc \"crf\"",
    );
    assert_error(
        &rc(json!({ "rc": "crf", "crf": 23, "bitrate_kbps": 2000 })),
        &format!("{HD}.bitrate_kbps"),
        "does not apply to rc \"crf\"",
    );
    assert_error(
        &rc(json!({})),
        &format!("{HD}.bitrate_kbps"),
        "no rate control",
    );
    assert_error(
        &rc(json!({ "rc": "crf", "crf": 52 })),
        &format!("{HD}.crf"),
        "between 0 and 51",
    );
    assert_error(
        &rc(json!({ "buffer_ms": 20, "bitrate_kbps": 1000 })),
        &format!("{HD}.buffer_ms"),
        "between 50",
    );
    assert_error(
        &rc(json!({ "rc": "crf", "crf": 20, "buffer_ms": 1000 })),
        &format!("{HD}.buffer_ms"),
        "needs bitrate_kbps",
    );
    assert_error(
        &rc(json!({ "bitrate_kbps": 8 })),
        &format!("{HD}.bitrate_kbps"),
        "between 16",
    );
    assert_error(
        &rc(json!({ "codec": "mpeg2", "rc": "crf", "crf": 20 })),
        &format!("{HD}.rc"),
        "no constant-quality mode",
    );
    // AV1 takes crf up to 63.
    assert_valid(&rc(json!({ "codec": "av1", "rc": "crf", "crf": 60 })));
    assert_error(
        &rc(json!({ "codec": "av1", "rc": "crf", "crf": 64 })),
        &format!("{HD}.crf"),
        "between 0 and 63",
    );
}

#[test]
fn values_are_checked_per_codec() {
    let video = |extra: Value| {
        let mut c = config();
        for (k, v) in extra.as_object().unwrap() {
            c["transcoders"][0]["renditions"][0]["video"][k] = v.clone();
        }
        c
    };
    assert_error(
        &video(json!({ "profile": "main10" })),
        &format!("{HD}.profile"),
        "not a H.264 profile",
    );
    assert_valid(&video(
        json!({ "codec": "hevc", "profile": "main10", "pix_fmt": "yuv420p10le" }),
    ));
    assert_error(
        &video(json!({ "level": "9" })),
        &format!("{HD}.level"),
        "not a H.264 level",
    );
    assert_error(
        &video(json!({ "preset": "turbo" })),
        &format!("{HD}.preset"),
        "must be ultrafast",
    );
    assert_error(
        &video(json!({ "preset": "9" })),
        &format!("{HD}.preset"),
        "must be ultrafast",
    );
    assert_valid(&video(json!({ "codec": "av1", "preset": "9" })));
    assert_error(
        &video(json!({ "codec": "av1", "b_frames": 2 })),
        &format!("{HD}.b_frames"),
        "AV1",
    );
    assert_error(
        &video(json!({ "b_frames": 17 })),
        &format!("{HD}.b_frames"),
        "between 0 and 16",
    );
    assert_error(
        &video(json!({ "refs": 0 })),
        &format!("{HD}.refs"),
        "between 1 and 16",
    );
    assert_error(
        &video(json!({ "codec": "mpeg2", "refs": 2 })),
        &format!("{HD}.refs"),
        "MPEG-2",
    );
    assert_error(
        &video(json!({ "codec": "av1", "interlace": "tff" })),
        &format!("{HD}.interlace"),
        "AV1",
    );
    assert_error(
        &video(json!({ "codec": "hevc", "interlace": "mbaff" })),
        &format!("{HD}.interlace"),
        "H.264 only",
    );
}

#[test]
fn ten_bit_needs_a_matching_profile() {
    let video = |extra: Value| {
        let mut c = config();
        for (k, v) in extra.as_object().unwrap() {
            c["transcoders"][0]["renditions"][0]["video"][k] = v.clone();
        }
        c
    };
    assert_error(
        &video(json!({ "profile": "high", "pix_fmt": "p010le" })),
        &format!("{HD}.pix_fmt"),
        "needs profile \"high10\"",
    );
    assert_error(
        &video(json!({ "codec": "hevc", "profile": "main", "pix_fmt": "yuv420p10le" })),
        &format!("{HD}.pix_fmt"),
        "needs profile \"main10\"",
    );
    assert_error(
        &video(json!({ "codec": "mpeg2", "pix_fmt": "yuv420p10le" })),
        &format!("{HD}.pix_fmt"),
        "8-bit only",
    );
    assert_error(
        &video(json!({ "codec": "hevc", "profile": "main10", "pix_fmt": "nv12" })),
        &format!("{HD}.pix_fmt"),
        "8-bit",
    );
}

#[test]
fn frame_rates_and_gops() {
    assert_error(
        &with(&format!("{HD}.fps"), json!(0)),
        &format!("{HD}.fps"),
        "frame rate",
    );
    assert_error(
        &with(&format!("{HD}.fps"), json!(500)),
        &format!("{HD}.fps"),
        "frame rate",
    );
    assert_error(
        &with(&format!("{HD}.fps"), json!("30/0")),
        &format!("{HD}.fps"),
        "non-zero denominator",
    );
    assert_valid(&with(&format!("{HD}.fps"), json!("30000/1001")));
    assert!(parse_value(&with(&format!("{HD}.fps"), json!("fast"))).is_err());

    let mut c = config();
    c["transcoders"][0]["gop_s"] = json!(2.0);
    c["transcoders"][0]["gop_frames"] = json!(50);
    assert_error(&c, "transcoders[0].gop_frames", "exclusive");
    assert_error(
        &with("transcoders[0].gop_s", json!(0.01)),
        "transcoders[0].gop_s",
        "between 0.1",
    );
    assert_error(
        &with("transcoders[0].gop_frames", json!(5000)),
        "transcoders[0].gop_frames",
        "between 1",
    );
}

#[test]
fn open_gop_needs_a_software_encoder() {
    let mut c = config();
    c["transcoders"][0]["open_gop"] = json!(true);
    c["transcoders"][0]["hw"] = json!("nvenc");
    assert_error(&c, "transcoders[0].open_gop", "software encoder");
    c["transcoders"][0]["hw"] = json!("none");
    assert_valid(&c);
    // The profile's hw counts too.
    let mut c = config();
    c["transcode_profiles"] = json!([{ "id": "gpu", "hw": "qsv" }]);
    c["transcoders"][0]["profile"] = json!("gpu");
    c["transcoders"][0]["open_gop"] = json!(true);
    assert_error(&c, "transcoders[0].open_gop", "software encoder");
}

#[test]
fn devices_are_checked() {
    assert_error(
        &with("transcoders[0].device", json!("gpu0")),
        "transcoders[0].device",
        "render node",
    );
    assert_error(
        &with("transcoders[0].device", json!("/dev/sda")),
        "transcoders[0].device",
        "render node",
    );
    assert_valid(&with("transcoders[0].device", json!("/dev/dri/renderD128")));
    assert_valid(&with("transcoders[0].device", json!("1")));
    assert_valid(&with("transcoders[0].device", json!("auto")));
    let mut c = config();
    c["transcoders"][0]["hw"] = json!("none");
    c["transcoders"][0]["device"] = json!("1");
    assert_warning(&c, "transcoders[0].device", "no effect");
}

#[test]
fn encoder_options_are_restricted() {
    let opts = |k: &str, v: &str| with(&format!("{HD}.encoder_options"), json!({ k: v }));
    assert_valid(&opts("aq-mode", "3"));
    assert_valid(&opts("tune", "zerolatency"));
    assert_error(
        &opts("AQ", "3"),
        &format!("{HD}.encoder_options.AQ"),
        "^[a-z0-9_-]{1,32}$",
    );
    assert_error(
        &opts("has space", "3"),
        &format!("{HD}.encoder_options.has space"),
        "^[a-z0-9_-]{1,32}$",
    );
    assert_error(
        &opts(&"a".repeat(33), "1"),
        &format!("{HD}.encoder_options.{}", "a".repeat(33)),
        "^[a-z0-9_-]{1,32}$",
    );
    for denied in [
        "passlogfile",
        "pass",
        "stats",
        "vf",
        "filter_complex",
        "map",
        "i",
        "f",
        "qpfile",
    ] {
        assert_error(
            &opts(denied, "1"),
            &format!("{HD}.encoder_options.{denied}"),
            "not allowed",
        );
    }
    assert_error(
        &opts("tune", "a b"),
        &format!("{HD}.encoder_options.tune"),
        "the value must be",
    );
    assert_error(
        &opts("tune", "/etc/passwd"),
        &format!("{HD}.encoder_options.tune"),
        "the value must be",
    );
    assert_error(
        &opts("tune", ""),
        &format!("{HD}.encoder_options.tune"),
        "the value must be",
    );
}

#[test]
fn encoder_options_refuse_program_container_and_file_options() {
    let opts = |k: &str, v: &str| with(&format!("{HD}.encoder_options"), json!({ k: v }));
    // The reproduction: a boolean program option whose value would become an output file.
    assert_error(
        &opts("vstats", "evil.ts"),
        &format!("{HD}.encoder_options.vstats"),
        "not allowed",
    );
    for key in [
        "vstats_file",
        "print_graphs",
        "print_graphs_file",
        "benchmark",
        "benchmark_all",
        "copy_unknown",
        "ignore_unknown",
        "stats_period",
        "stats_enc_pre",
        "progress",
        "report",
        "dump",
        "dump_attachment",
        "attach",
        "target",
        "pre",
        "fpre",
        "vpre",
        "apre",
        "spre",
        "map_metadata",
        "y",
        "n",
        "filter",
        "filter_script",
        "lavfi",
        "bsf",
        "absf",
        "vbsf",
        "copyts",
        "nocopyts",
        "start_at_zero",
        "itsoffset",
        "fflags",
        "avoid_negative_ts",
        "output_ts_offset",
        "mpegts_flags",
        "init_hw_device",
        "filter_hw_device",
        "vaapi_device",
        "qsv_device",
        "t",
        "ss",
        "to",
        "fs",
        "frames",
        "shortest",
        "metadata",
        "program",
        "stream_loop",
        "readrate",
        "g",
        "force_key_frames",
        "sc_threshold",
        "aom-params",
        "x265-stats",
    ] {
        assert_error(
            &opts(key, "1"),
            &format!("{HD}.encoder_options.{key}"),
            "not allowed",
        );
    }
    // Two-pass flags, and values that name files.
    assert_error(
        &opts("flags", "+pass1"),
        &format!("{HD}.encoder_options.flags"),
        "pass1 and pass2",
    );
    for value in ["file:x", "gopher:x", ".x"] {
        assert_error(
            &opts("tune", value),
            &format!("{HD}.encoder_options.tune"),
            "must not name files",
        );
    }
    // Plain encoder settings and the kept program options stay valid.
    for (k, v) in [
        ("tune", "zerolatency"),
        ("aq-mode", "3"),
        ("flags", "+cgop"),
        ("profile", "high"),
        ("b", "3000k"),
        ("spatial-aq", "1"),
        ("level", "4.1"),
    ] {
        assert_valid(&opts(k, v));
    }
    // Parameter lists go through the key allow-list and are merged.
    assert_valid(&opts("x264-params", "ref=3:me=umh"));
    assert_error(
        &opts("x264-params", "keyint=50"),
        &format!("{HD}.encoder_options.x264-params"),
        "must not set `keyint`",
    );
    assert_error(
        &opts("x264-params", "stats=x"),
        &format!("{HD}.encoder_options.x264-params"),
        "not in the allowed set",
    );
    assert_error(
        &opts("x265-params", "ref=3"),
        &format!("{HD}.encoder_options.x265-params"),
        "applies to libx265 only",
    );
}

#[test]
fn audio_encoder_options_follow_the_same_rules() {
    let aud = "transcoders[0].audio";
    let opts =
        |k: &str, v: &str| with(aud, json!({ "codec": "opus", "encoder_options": { k: v } }));
    assert_valid(&opts("application", "voip"));
    assert_error(
        &opts("Application", "voip"),
        &format!("{aud}.encoder_options.Application"),
        "^[a-z0-9_-]{1,32}$",
    );
    for denied in ["metadata", "af", "filter_complex", "passlogfile", "map"] {
        assert_error(
            &opts(denied, "1"),
            &format!("{aud}.encoder_options.{denied}"),
            "not allowed",
        );
    }
    assert_error(
        &opts("application", "/etc/passwd"),
        &format!("{aud}.encoder_options.application"),
        "the value must be",
    );
    // A copy passes the track through: it has no encoder.
    assert_error(
        &with(
            aud,
            json!({ "codec": "copy", "encoder_options": { "application": "voip" } }),
        ),
        &format!("{aud}.encoder_options"),
        "copy",
    );
    // The per-track and per-rendition audio profiles are checked too.
    assert_error(
        &with(
            "transcoders[0].audio_tracks",
            json!([{ "index": 0, "audio": { "encoder_options": { "map": "1" } } }]),
        ),
        "transcoders[0].audio_tracks[0].audio.encoder_options.map",
        "not allowed",
    );
    assert_error(
        &with(
            "transcoders[0].renditions[0].audio",
            json!({ "encoder_options": { "i": "1" } }),
        ),
        "transcoders[0].renditions[0].audio.encoder_options.i",
        "not allowed",
    );
}

#[test]
fn logo_and_font_files_stay_inside_the_data_dir() {
    let logo = |file: &str| with("transcoders[0].logo", json!({ "file": file }));
    assert_valid(&logo("brand/logo.png"));
    assert_valid(&logo("LOGO.PNG"));
    for bad in [
        "/etc/passwd.png",
        "../logo.png",
        "a/../../b.png",
        "a//b.png",
        "~/x.png",
        "a\\b.png",
        "logo.jpg",
        "",
    ] {
        let found = errors(&logo(bad));
        assert!(
            found.iter().any(|i| i.path == "transcoders[0].logo.file"),
            "{bad:?} should be refused, got {}",
            support::render(&found)
        );
    }
    let font = |file: &str| {
        with(
            "transcoders[0].burn",
            json!([{ "type": "text", "text": "x", "font": file }]),
        )
    };
    assert_valid(&font("fonts/a.ttf"));
    assert_valid(&font("b.otf"));
    assert_error(
        &font("/usr/share/fonts/a.ttf"),
        "transcoders[0].burn[0].font",
        "relative path",
    );
    assert_error(&font("../a.ttf"), "transcoders[0].burn[0].font", "`..`");
    assert_error(&font("a.png"), "transcoders[0].burn[0].font", "must end in");
    assert_error(
        &with(&format!("{HD}.logo"), json!({ "file": "/abs.png" })),
        &format!("{HD}.logo.file"),
        "relative path",
    );
    assert_error(
        &with(
            "transcoders[0].logo",
            json!({ "file": "a.png", "opacity": 2.0 }),
        ),
        "transcoders[0].logo.opacity",
        "between 0",
    );
}

#[test]
fn burn_ins_are_checked() {
    let burn = |b: Value| with("transcoders[0].burn", json!([b]));
    assert_error(
        &burn(json!({ "type": "text" })),
        "transcoders[0].burn[0].text",
        "required",
    );
    assert_error(
        &burn(json!({ "type": "text", "text": "" })),
        "transcoders[0].burn[0].text",
        "1 to 200",
    );
    assert_error(
        &burn(json!({ "type": "time", "text": "x" })),
        "transcoders[0].burn[0].text",
        "only applies",
    );
    assert_error(
        &burn(json!({ "type": "time", "format": "%q" })),
        "transcoders[0].burn[0].format",
        "unsupported directive",
    );
    assert_error(
        &burn(json!({ "type": "time", "timezone": "../etc" })),
        "transcoders[0].burn[0].timezone",
        "IANA",
    );
    assert_valid(&burn(
        json!({ "type": "time", "timezone": "utc", "format": "%H:%M" }),
    ));
    assert_error(
        &burn(json!({ "type": "subtitles", "track": "Dutch" })),
        "transcoders[0].burn[0].track",
        "ISO 639-2",
    );
    assert_error(
        &burn(json!({ "type": "text", "text": "x", "color": "red" })),
        "transcoders[0].burn[0].color",
        "colour",
    );
    assert_error(
        &burn(json!({ "type": "text", "text": "x", "name": "Bad Name" })),
        "transcoders[0].burn[0].name",
        "a-z",
    );
    let mut c = config();
    c["transcoders"][0]["burn"] = json!([
        { "type": "text", "text": "a", "name": "n" },
        { "type": "text", "text": "b", "name": "n" }
    ]);
    assert_error(&c, "transcoders[0].burn[1].name", "also appears");
}

#[test]
fn audio_rules() {
    let audio = |a: Value| with("transcoders[0].audio", a);
    assert_valid(&audio(
        json!({ "codec": "aac", "bitrate_kbps": 128, "layout": "stereo" }),
    ));
    assert_error(
        &audio(json!({ "codec": "copy", "bitrate_kbps": 128 })),
        "transcoders[0].audio.bitrate_kbps",
        "copy",
    );
    assert_error(
        &audio(json!({ "codec": "mp2", "bitrate_kbps": 600 })),
        "transcoders[0].audio.bitrate_kbps",
        "between 32 and 384",
    );
    assert_error(
        &audio(json!({ "codec": "alaw", "bitrate_kbps": 64 })),
        "transcoders[0].audio.bitrate_kbps",
        "fixed",
    );
    assert_error(
        &audio(json!({ "codec": "alaw", "sample_rate": 48000 })),
        "transcoders[0].audio.sample_rate",
        "8000",
    );
    assert_error(
        &audio(json!({ "codec": "mulaw", "channels": 2 })),
        "transcoders[0].audio.channels",
        "mono",
    );
    assert_error(
        &audio(json!({ "sample_rate": 12345 })),
        "transcoders[0].audio.sample_rate",
        "one of",
    );
    assert_error(
        &audio(json!({ "channels": 2, "layout": "stereo" })),
        "transcoders[0].audio.layout",
        "exclusive",
    );
    assert_error(
        &audio(json!({ "channels": 9 })),
        "transcoders[0].audio.channels",
        "between 1 and 8",
    );
    assert_error(
        &audio(json!({ "codec": "mp2", "channels": 6 })),
        "transcoders[0].audio.channels",
        "at most 2",
    );
    assert_error(
        &audio(json!({ "volume_db": 3.0, "volume": 2.0 })),
        "transcoders[0].audio.volume",
        "exclusive",
    );
    assert_error(
        &audio(json!({ "volume_db": 100.0 })),
        "transcoders[0].audio.volume_db",
        "between -60",
    );
    assert_error(
        &audio(json!({ "loudness": { "target_lufs": 5.0 } })),
        "transcoders[0].audio.loudness.target_lufs",
        "between -70",
    );
    assert_error(
        &audio(json!({ "loudness": { "range_lu": 50.0 } })),
        "transcoders[0].audio.loudness.range_lu",
        "between 1",
    );
    // A rendition may override the audio.
    assert_error(
        &with(
            "transcoders[0].renditions[0].audio",
            json!({ "codec": "opus", "bitrate_kbps": 1 }),
        ),
        "transcoders[0].renditions[0].audio.bitrate_kbps",
        "between 6 and 510",
    );
}

#[test]
fn audio_track_mapping_rules() {
    let tracks = |t: Value| with("transcoders[0].audio_tracks", t);
    assert_valid(&tracks(json!([
        { "language": "nld" }, { "index": 1 }, { "pid": 300, "out_pid": 400 }
    ])));
    assert_error(
        &tracks(json!([{ "index": 0, "language": "nld" }])),
        "transcoders[0].audio_tracks[0]",
        "one of index, language, pid or select",
    );
    assert_valid(&tracks(json!([
        { "select": "audio:nld#1 | audio:nl | audio#0" },
        { "select": "300 | audio#1" },
        { "select": "audio:eng#1" }
    ])));
    assert_error(
        &tracks(json!([{ "select": "audio:nld", "index": 0 }])),
        "transcoders[0].audio_tracks[0]",
        "not several",
    );
    for (sel, why) in [
        (
            "audio:nld | video#0",
            "video#0 cannot select a source audio track",
        ),
        ("audio:ac3 | audio#0", "audio:ac3 cannot select"),
        ("codec:aac", "codec:aac cannot select"),
        ("pmt", "pmt cannot select"),
        ("audio#0 | 5", "between 32"),
    ] {
        assert_error(
            &tracks(json!([{ "select": sel }])),
            "transcoders[0].audio_tracks[0].select",
            why,
        );
    }
    assert_warning(
        &tracks(json!([{ "select": "audio:nld | audio:dut | audio:nld" }])),
        "transcoders[0].audio_tracks[0].select",
        "listed twice",
    );
    assert_error(
        &tracks(json!([{}, {}])),
        "transcoders[0].audio_tracks[1]",
        "only one entry may select none",
    );
    assert_error(
        &tracks(json!([{ "language": "NL" }])),
        "transcoders[0].audio_tracks[0].language",
        "ISO 639-2",
    );
    assert_error(
        &tracks(json!([{ "out_language": "dutch" }])),
        "transcoders[0].audio_tracks[0].out_language",
        "ISO 639-2",
    );
    assert_error(
        &tracks(json!([{ "pid": 9000 }])),
        "transcoders[0].audio_tracks[0].pid",
        "between 32",
    );
    assert_error(
        &tracks(json!([{ "pid": 5 }])),
        "transcoders[0].audio_tracks[0].pid",
        "between 32",
    );
    assert_error(
        &tracks(json!([{ "index": 0, "out_pid": 300 }, { "index": 1, "out_pid": 300 }])),
        "transcoders[0].audio_tracks[1].out_pid",
        "also the out_pid",
    );
    assert_error(
        &tracks(json!([{ "index": 0, "audio": { "codec": "copy", "bitrate_kbps": 5 } }])),
        "transcoders[0].audio_tracks[0].audio.bitrate_kbps",
        "copy",
    );
}

#[test]
fn settings_transcoding_is_checked() {
    let s = |v: Value| {
        let mut c = config();
        c["settings"] = json!({ "transcoding": v });
        c
    };
    assert_valid(&s(
        json!({ "max_processes": 2, "nice": 19, "gpus": [{ "device": "0" }] }),
    ));
    assert_error(
        &s(json!({ "max_processes": 0 })),
        "settings.transcoding.max_processes",
        "between 1",
    );
    assert_error(
        &s(json!({ "max_processes": 1000 })),
        "settings.transcoding.max_processes",
        "between 1",
    );
    assert_error(
        &s(json!({ "nice": 25 })),
        "settings.transcoding.nice",
        "between 0 and 19",
    );
    assert_valid(&s(
        json!({ "start_grace_s": 60, "max_concurrent_starts": 2 }),
    ));
    assert_error(
        &s(json!({ "start_grace_s": 0 })),
        "settings.transcoding.start_grace_s",
        "between 1 and 300",
    );
    assert_error(
        &s(json!({ "start_grace_s": 301 })),
        "settings.transcoding.start_grace_s",
        "between 1 and 300",
    );
    assert_error(
        &s(json!({ "max_concurrent_starts": 0 })),
        "settings.transcoding.max_concurrent_starts",
        "between 1 and 256",
    );
    assert_error(
        &s(json!({ "gpus": [{ "device": "card0" }] })),
        "settings.transcoding.gpus[0].device",
        "GPU index",
    );
    assert_error(
        &s(json!({ "gpus": [{ "device": "auto" }] })),
        "settings.transcoding.gpus[0].device",
        "GPU index",
    );
    assert_error(
        &s(json!({ "gpus": [{ "device": "0" }, { "device": "0" }] })),
        "settings.transcoding.gpus[1].device",
        "also appears",
    );
    assert_error(
        &s(json!({ "gpus": [{ "device": "0", "max_sessions": 0 }] })),
        "settings.transcoding.gpus[0].max_sessions",
        "at least 1",
    );
}

#[test]
fn unknown_fields_are_refused() {
    let mut c = config();
    c["transcoders"][0]["ffmpeg_args"] = json!("-vf evil");
    assert!(
        parse_value(&c).is_err(),
        "free-form arguments must not parse"
    );
    let mut c = config();
    c["transcoders"][0]["renditions"][0]["video"]["extra"] = json!("x");
    assert!(parse_value(&c).is_err());
}

#[test]
fn changes_are_reported_as_a_transcoders_section() {
    let old = parse_value(&config()).unwrap();
    let mut changed = config();
    changed["transcoders"][0]["gop_s"] = json!(4.0);
    let new = parse_value(&changed).unwrap();
    let d = diff(&old, &new);
    let section = d
        .sections
        .iter()
        .find(|s| s.section == Section::Transcoders)
        .expect("a transcoders section");
    assert_eq!(section.fields, ["transcoders"]);
    assert_eq!(section.action, SectionAction::Live);

    let mut changed = config();
    changed["transcode_profiles"] = json!([{ "id": "p" }]);
    let d = diff(&old, &parse_value(&changed).unwrap());
    let section = d
        .sections
        .iter()
        .find(|s| s.section == Section::Transcoders)
        .unwrap();
    assert_eq!(section.fields, ["transcode_profiles"]);

    let mut changed = config();
    changed["settings"] = json!({ "transcoding": { "nice": 10 } });
    let d = diff(&old, &parse_value(&changed).unwrap());
    assert!(
        d.sections
            .iter()
            .any(|s| s.fields == ["settings.transcoding"])
    );
}

#[test]
fn the_example_config_is_valid() {
    let path =
        std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../examples/transcode.json");
    let loaded = gammity_config::load_file(&path).unwrap();
    let found: Vec<_> = gammity_config::validate(&loaded.config)
        .into_iter()
        .filter(|i| i.is_error())
        .collect();
    assert!(found.is_empty(), "{}", support::render(&found));
    assert_eq!(loaded.config.transcoders.len(), 1);
}

// ---- extra_args -----------------------------------------------------------------------------

fn args(list: &[&str]) -> Value {
    json!(list)
}

/// The errors of the video `extra_args` of the first rendition (libx264 on the CPU, or a GPU).
fn video_errors(list: &[&str]) -> Vec<gammity_config::Issue> {
    errors(&with(&format!("{HD}.extra_args"), args(list)))
}

/// Asserts the list is refused with a message containing `needle` at item `index`.
fn refused(list: &[&str], index: usize, needle: &str) {
    let at = format!("{HD}.extra_args[{index}]");
    let found = video_errors(list);
    assert!(
        found
            .iter()
            .any(|i| i.path == at && i.message.contains(needle)),
        "{list:?} must be refused at {at} with {needle:?}: {found:?}"
    );
}

#[test]
fn extra_args_accept_typical_tuning() {
    let at = format!("{HD}.extra_args");
    for list in [
        &["-bf", "0"][..],
        &["-tune", "zerolatency"],
        &["-preset", "p4", "-rc", "vbr"],
        &["-x264-params", "ref=3:me=umh"],
        &["-x264-params", "psy-rd=1.0,0.15:deblock=-1,-1"],
        &["-deblock", "-1:-1", "-psy-rd", "1.0:0.15"],
        &["-maxrate", "4000k", "-bufsize", "8M", "-refs", "3"],
        &["-flags", "+low_delay-loop", "-threads", "4"],
        &[
            "-spatial-aq",
            "1",
            "-temporal-aq",
            "1",
            "-multipass",
            "qres",
        ],
        &[],
    ] {
        assert_valid(&with(&at, args(list)));
    }
    // HEVC and AV1 have their own lists.
    let hevc = |list: &[&str]| {
        with(
            HD,
            json!({ "codec": "hevc", "bitrate_kbps": 3000, "extra_args": list }),
        )
    };
    assert_valid(&hevc(&["-x265-params", "ref=4:sao=0:aq-mode=3"]));
    let av1 = |list: &[&str]| with(HD, json!({ "codec": "av1", "crf": 30, "extra_args": list }));
    assert_valid(&av1(&[
        "-svtav1-params",
        "film-grain=8:tune=0",
        "-preset",
        "8",
    ]));
}

#[test]
fn extra_args_refuse_the_verified_bypasses() {
    // A boolean ffmpeg option followed by an item would make that item an output file.
    refused(&["-vstats", "no-signal.png"], 0, "writes a statistics file");
    refused(&["-ignore_unknown", "x.ts"], 0, "not in the allowed set");
    refused(&["-copy_unknown", "x.ts"], 0, "not in the allowed set");
    refused(&["-benchmark_all", "x.ts"], 0, "not in the allowed set");
    // An option that needs a value as the last item would swallow gammity's next argument.
    refused(&["-bf"], 0, "needs a value");
    refused(&["-tune", "zerolatency", "-preset"], 2, "needs a value");
    refused(&["-tag"], 0, "not in the allowed set");
    // An option as the value of another: never taken as a value.
    refused(
        &["-tune", "-bf", "0"],
        0,
        "needs a value after it, not the option",
    );
    // Negation of a boolean.
    refused(&["-nocopyts"], 0, "owns the timestamps");
    refused(&["-noaccurate_seek"], 0, "not in the allowed set");
    // File writers and readers.
    for (list, needle) in [
        (&["-vstats_file", "x"][..], "statistics"),
        (&["-print_graphs_file", "x"], "not in the allowed set"),
        (&["-target", "pal-dvd"], "container"),
        (&["-fpre", "x"], "preset file"),
        (&["-vpre", "x"], "preset file"),
        (&["-apre", "x"], "preset file"),
        (&["-spre", "x"], "preset file"),
        (&["-pre", "x"], "preset file"),
        (&["-vaapi_device", "x"], "device"),
        (&["-qsv_device", "x"], "device"),
        (&["-init_hw_device", "x"], "device"),
        (&["-sources", "x"], "not in the allowed set"),
        (&["-sinks", "x"], "not in the allowed set"),
        (&["-h", "full"], "not in the allowed set"),
        (&["-version"], "not in the allowed set"),
        (&["-pass", "1"], "statistics"),
        (&["-passlogfile", "x"], "statistics"),
        (&["-stats"], "statistics"),
    ] {
        refused(list, 0, needle);
    }
    // Two-pass flags write x264 logs.
    refused(&["-flags", "+pass1"], 1, "statistics");
    refused(&["-flags", "+pass2"], 1, "statistics");
    // Flags without a sign would replace gammity's, `-cgop` opens the GOP.
    refused(&["-flags", "low_delay"], 1, "with a sign");
    refused(&["-flags", "-cgop"], 1, "open_gop");
    // Bitstream filters can rewrite timestamps after the encoder.
    for bsf in ["-bsf", "-absf", "-vbsf"] {
        refused(&[bsf, "setts=ts=0"], 0, "bitstream filter");
    }
    // Keyframe placement belongs to gammity (AD-36).
    for (list, needle) in [
        (&["-g", "50"][..], "gop_s"),
        (&["-keyint_min", "50"], "gop_s"),
        (&["-force_key_frames", "expr:gte(t,n_forced*2)"], "gop_s"),
        (&["-forced-idr", "0"], "gop_s"),
        (&["-sc_threshold", "40"], "gop_s"),
        (&["-strict_gop", "1"], "gop_s"),
        (&["-no-scenecut", "1"], "gop_s"),
        (&["-intra-refresh", "1"], "gop_s"),
    ] {
        refused(list, 0, needle);
    }
    // gammity's own parameter-list keys, and every key outside the allow-list (files included).
    for (list, needle) in [
        ("keyint=50", "gop_s"),
        ("min-keyint=25", "gop_s"),
        ("scenecut=40", "gop_s"),
        ("open-gop=1", "gop_s"),
        ("nal-hrd=none", "rate control"),
        ("interlaced=1", "interlace"),
        ("tff=1", "interlace"),
        ("bff=1", "interlace"),
        ("stats=run.log", "not in the allowed set"),
        ("qpfile=x", "not in the allowed set"),
        ("pass=2", "not in the allowed set"),
        ("ref=3:dump-yuv=x", "not in the allowed set"),
        ("ref=3:ref=4", "twice"),
        ("ref=99", "from 1 to 16"),
        ("me=umh:x", "without `=`"),
    ] {
        refused(&["-x264-params", list], 1, needle);
    }
    let hevc = |list: &[&str]| {
        errors(&with(
            HD,
            json!({ "codec": "hevc", "bitrate_kbps": 3000, "extra_args": list }),
        ))
    };
    for key in [
        "dolby-vision-rpu=x",
        "dhdr10-info=x",
        "scaling-list=x",
        "analysis-save=x",
        "csv=x",
    ] {
        let found = hevc(&["-x265-params", key]);
        assert!(
            found
                .iter()
                .any(|i| i.message.contains("not in the allowed set")),
            "{key}: {found:?}"
        );
    }
    for key in [
        "keyint=50",
        "scenecut=0",
        "open-gop=0",
        "field=1",
        "level-idc=41",
    ] {
        let found = hevc(&["-x265-params", key]);
        assert!(
            found.iter().any(|i| i.message.contains("must not set")),
            "{key}: {found:?}"
        );
    }
    let av1 = |list: &[&str]| {
        errors(&with(
            HD,
            json!({ "codec": "av1", "crf": 30, "extra_args": list }),
        ))
    };
    for key in [
        "fgs-table=x",
        "irefresh-type=1",
        "keyint=10",
        "scd=1",
        "pred-struct=1",
    ] {
        let found = av1(&["-svtav1-params", key]);
        assert!(!found.is_empty(), "{key} must be refused");
    }
    // `-aom-params film-grain-table`: libaom is not an encoder gammity uses, the option is not listed.
    refused(
        &["-aom-params", "film-grain-table=x"],
        0,
        "not in the allowed set",
    );
    // Protocol detection: values are words and numbers only.
    refused(&["-tune", "subfile,,start,0,end,0,,:x"], 1, "protocol");
    for value in [
        "gopher:x",
        "ipfs:x",
        "file:x",
        "/etc/passwd",
        "a\\b",
        ".x",
        "@x",
    ] {
        refused(&["-tune", value], 1, "must not name files");
    }
    // A stream specifier is gammity's to add.
    refused(&["-bf:v", "0"], 0, "stream specifier");
}

#[test]
fn extra_args_messages_match_the_dashboard() {
    // The same strings are expected in ui/test/transcode-args.test.ts: the dashboard drops a
    // server message it already shows, so they must be identical.
    let at = format!("{HD}.extra_args");
    for (list, index, message) in [
        (
            &["-vstats", "x"][..],
            0,
            "\"-vstats\" is not allowed: writes a statistics file",
        ),
        (&["-bf"], 0, "\"-bf\" needs a value after it"),
        (
            &["-bf", "17"],
            1,
            "the value of -bf must be a whole number from 0 to 16",
        ),
        (
            &["-svtav1-params", "tune=0"],
            0,
            "\"-svtav1-params\" applies to libsvtav1 only; this stream encodes with libx264 or NVENC or QSV or VAAPI or AMF",
        ),
    ] {
        let found = errors(&with(&at, args(list)));
        assert!(
            found
                .iter()
                .any(|i| i.path == format!("{at}[{index}]") && i.message == message),
            "{list:?}: {found:?}"
        );
    }
    let aud = "transcoders[0].audio";
    let found = errors(&with(
        aud,
        json!({ "codec": "aac", "extra_args": ["-bf", "0"] }),
    ));
    assert_eq!(
        found[0].message,
        "\"-bf\" is a video option, not an audio option"
    );
}

#[test]
fn extra_args_check_values_and_families() {
    refused(&["-bf", "x"], 1, "whole number from 0 to 16");
    refused(&["-bf", "17"], 1, "whole number from 0 to 16");
    refused(&["-tune", "fast"], 1, "one of");
    refused(&["-maxrate", "lots"], 1, "bitrate");
    refused(&["-spatial-aq", "yes"], 1, "0, 1, true or false");
    // An AV1-only option on an H.264 stream.
    refused(
        &["-svtav1-params", "tune=0"],
        0,
        "applies to libsvtav1 only",
    );
    // A GPU option on MPEG-2, which only the CPU encodes.
    let found = errors(&with(
        HD,
        json!({ "codec": "mpeg2", "bitrate_kbps": 3000, "extra_args": ["-rc", "vbr"] }),
    ));
    assert!(
        found
            .iter()
            .any(|i| i.message.contains("applies to NVENC only")),
        "{found:?}"
    );
    // An audio option on video and the reverse.
    refused(&["-aac_coder", "fast"], 0, "is an audio option");
    let aud = "transcoders[0].audio";
    assert_error(
        &with(aud, json!({ "codec": "aac", "extra_args": ["-bf", "0"] })),
        &format!("{aud}.extra_args[0]"),
        "is a video option",
    );
    assert_error(
        &with(
            aud,
            json!({ "codec": "opus", "extra_args": ["-aac_coder", "fast"] }),
        ),
        &format!("{aud}.extra_args[0]"),
        "applies to aac only",
    );
}

#[test]
fn extra_args_have_shape_and_limits() {
    let at = format!("{HD}.extra_args");
    refused(&["0"], 0, "value without an option");
    refused(&["-bf", "0", "1"], 2, "value without an option");
    refused(&["-bf", "0", "-bf", "1"], 2, "given twice");
    refused(&["-tune", "caf\u{e9}"], 1, "printable ASCII");
    refused(&["-tune", "a\nb"], 1, "printable ASCII");
    refused(&["-tune", ""], 1, "1 to 256 bytes");
    refused(&["-tune", &"a".repeat(257)], 1, "1 to 256 bytes");
    let many: Vec<String> = (0..17)
        .flat_map(|_| ["-bf".to_owned(), "0".to_owned()])
        .collect();
    assert_error(&with(&at, json!(many)), &at, "at most 32 arguments");
}

#[test]
fn audio_extra_args_follow_the_same_rules() {
    let aud = "transcoders[0].audio";
    let extra = |list: Value| with(aud, json!({ "codec": "aac", "extra_args": list }));
    assert_valid(&extra(json!(["-aac_coder", "twoloop", "-cutoff", "18000"])));
    assert_valid(&with(
        aud,
        json!({ "codec": "ac3", "extra_args": ["-dialnorm", "-24"] }),
    ));
    assert_valid(&with(
        aud,
        json!({ "codec": "opus", "extra_args": ["-application", "lowdelay", "-vbr", "constrained"] }),
    ));
    assert_error(
        &extra(json!(["-af", "volume=2"])),
        &format!("{aud}.extra_args[0]"),
        "filters are typed",
    );
    assert_error(
        &extra(json!(["-aac_coder"])),
        &format!("{aud}.extra_args[0]"),
        "needs a value",
    );
    // A copy has no encoder.
    assert_error(
        &with(
            aud,
            json!({ "codec": "copy", "extra_args": ["-aac_coder", "fast"] }),
        ),
        &format!("{aud}.extra_args"),
        "copy",
    );
    // Per-track and per-rendition audio is checked too.
    assert_error(
        &with(
            "transcoders[0].audio_tracks",
            json!([{ "index": 0, "audio": { "extra_args": ["-map", "1"] } }]),
        ),
        "transcoders[0].audio_tracks[0].audio.extra_args[0]",
        "not allowed",
    );
    assert_error(
        &with(
            "transcoders[0].renditions[0].audio",
            json!({ "extra_args": ["-i", "1"] }),
        ),
        "transcoders[0].renditions[0].audio.extra_args[0]",
        "not allowed",
    );
}

#[test]
fn a_ladder_that_copies_everything_is_warned_about() {
    let mut c = config();
    c["transcoders"][0]["renditions"] = json!([
        { "id": "a", "video": "copy", "audio": { "codec": "copy" } },
        { "id": "b", "video": "copy" }
    ]);
    // `b` has the default audio (AAC): it still encodes.
    assert!(
        support::warnings(&c)
            .iter()
            .all(|w| !w.message.contains("nothing is transcoded"))
    );
    c["transcoders"][0]["audio"] = json!({ "codec": "copy" });
    assert_warning(&c, "transcoders[0].renditions", "nothing is transcoded");
    // Copy video with transcoded audio is the audio-only transcode.
    c["transcoders"][0]["renditions"] =
        json!([{ "id": "a", "video": "copy", "audio": { "codec": "aac", "bitrate_kbps": 96 } }]);
    assert_valid(&c);
    assert!(
        support::warnings(&c)
            .iter()
            .all(|w| !w.message.contains("nothing is transcoded"))
    );
}

#[test]
fn the_copy_check_follows_the_builders_override_order() {
    // The builder lets a rendition's audio override a track's audio, which overrides the
    // default: a rendition that copies copies every track, whatever the track says.
    let mut c = config();
    c["transcoders"][0]["audio_tracks"] =
        json!([{ "index": 0, "audio": { "codec": "aac", "bitrate_kbps": 96 } }]);
    c["transcoders"][0]["renditions"] =
        json!([{ "id": "a", "video": "copy", "audio": { "codec": "copy" } }]);
    assert_warning(&c, "transcoders[0].renditions", "nothing is transcoded");
    // A track that copies under a rendition that encodes: the rendition wins, it encodes.
    c["transcoders"][0]["audio_tracks"] = json!([{ "index": 0, "audio": { "codec": "copy" } }]);
    c["transcoders"][0]["renditions"] =
        json!([{ "id": "a", "video": "copy", "audio": { "codec": "aac", "bitrate_kbps": 96 } }]);
    assert!(
        support::warnings(&c)
            .iter()
            .all(|w| !w.message.contains("nothing is transcoded"))
    );
}

#[test]
fn extra_args_round_trip() {
    let mut c = config();
    set(&mut c, &format!("{HD}.extra_args"), args(&["-bf", "0"]));
    set(
        &mut c,
        "transcoders[0].audio",
        json!({ "codec": "aac", "extra_args": ["-aac_coder", "fast"] }),
    );
    let cfg = load_str(&c.to_string()).unwrap().config;
    let t = &cfg.transcoders[0];
    let Video::Encode(v) = &t.renditions[0].video else {
        panic!("encode")
    };
    assert_eq!(v.extra_args, ["-bf", "0"]);
    assert_eq!(t.audio.as_ref().unwrap().extra_args, ["-aac_coder", "fast"]);
    let again = serde_json::to_value(&cfg).unwrap();
    assert_eq!(
        again["transcoders"][0]["renditions"][0]["video"]["extra_args"],
        json!(["-bf", "0"])
    );
}
