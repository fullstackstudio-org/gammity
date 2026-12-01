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
        "x264-params",
        "x265-params",
        "svtav1-params",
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
        "one of index, language or pid",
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

#[test]
fn extra_args_accept_encoder_overrides() {
    let at = format!("{HD}.extra_args");
    assert_valid(&with(&at, args(&["-bf", "0"])));
    assert_valid(&with(&at, args(&["-tune", "zerolatency"])));
    assert_valid(&with(
        &at,
        args(&["-x264-params", "keyint=50:bframes=0:scenecut=0"]),
    ));
    // A negative number is a value, not an option; an option may stand without a value.
    assert_valid(&with(
        &at,
        args(&["-qmin", "-1", "-strict", "experimental"]),
    ));
    assert_valid(&with(&at, args(&["-bf", "0", "-flags", "+cgop"])));
    assert_valid(&with(&at, args(&[])));
}

#[test]
fn extra_args_refuse_every_denied_class() {
    let at = format!("{HD}.extra_args");
    for denied in [
        "-i",
        "-f",
        "-y",
        "-n",
        "-map",
        "-filter_complex",
        "-lavfi",
        "-filter_script",
        "-vf",
        "-af",
        "-filter",
        "-reinit_filter",
        "-progress",
        "-report",
        "-stats",
        "-stats_period",
        "-stats_enc_pre",
        "-dump",
        "-dump_attachment",
        "-attach",
        "-copyts",
        "-start_at_zero",
        "-protocol_whitelist",
        "-vsync",
        "-fps_mode",
        "-c",
        "-codec",
        "-metadata",
        "-shortest",
        "-t",
        "-ss",
        "-an",
        "-hwaccel",
        "-mpegts_flags",
    ] {
        let found = errors(&with(&at, args(&[denied, "1"])));
        assert!(
            found
                .iter()
                .any(|i| i.path == format!("{at}[0]") && i.message.contains("not allowed")),
            "{denied} must be refused: {found:?}"
        );
    }
    assert_error(
        &with(&at, args(&["-i", "x"])),
        &format!("{at}[0]"),
        "\"-i\" is not allowed",
    );
    assert_error(
        &with(&at, args(&["-bf", "0", "-vf", "scale=1:1"])),
        &format!("{at}[2]"),
        "filters are typed",
    );
    assert_error(&with(&at, args(&["-copyts"])), &format!("{at}[0]"), "AD-36");
}

#[test]
fn extra_args_refuse_urls_paths_and_files() {
    let at = format!("{HD}.extra_args");
    for bad in [
        "http://example.invalid/x",
        "rtmp://example.invalid/live",
        "/etc/passwd",
        "dir/file",
        "../x",
        ".hidden",
        "@list",
        "file:out.txt",
        "pipe:1",
        "unix:sock",
    ] {
        let found = errors(&with(&at, args(&["-tune", bad])));
        assert!(
            found.iter().any(|i| i.path == format!("{at}[1]")),
            "value {bad:?} must be refused: {found:?}"
        );
    }
    // A file named inside a parameter list.
    assert_error(
        &with(&at, args(&["-x264-params", "stats=run.log:bframes=0"])),
        &format!("{at}[1]"),
        "inside the parameter list",
    );
    assert_error(
        &with(&at, args(&["-x265-params", "pass=2"])),
        &format!("{at}[1]"),
        "inside the parameter list",
    );
}

#[test]
fn extra_args_have_shape_and_limits() {
    let at = format!("{HD}.extra_args");
    // A value without an option, and two values in a row.
    assert_error(
        &with(&at, args(&["0"])),
        &format!("{at}[0]"),
        "value without an option",
    );
    assert_error(
        &with(&at, args(&["-bf", "0", "1"])),
        &format!("{at}[2]"),
        "at most one value",
    );
    // The stream specifier is gammity's.
    assert_error(
        &with(&at, args(&["-bf:v", "0"])),
        &format!("{at}[0]"),
        "plain option name",
    );
    assert_error(
        &with(&at, args(&["--bf", "0"])),
        &format!("{at}[0]"),
        "plain option name",
    );
    // Printable ASCII, 1 to 256 bytes, at most 32 items.
    assert_error(
        &with(&at, args(&["-tune", "caf\u{e9}"])),
        &format!("{at}[1]"),
        "printable ASCII",
    );
    assert_error(
        &with(&at, args(&["-tune", "a\nb"])),
        &format!("{at}[1]"),
        "printable ASCII",
    );
    assert_error(
        &with(&at, args(&["-tune", ""])),
        &format!("{at}[1]"),
        "1 to 256 bytes",
    );
    let long = "a".repeat(257);
    assert_error(
        &with(&at, args(&["-tune", &long])),
        &format!("{at}[1]"),
        "1 to 256 bytes",
    );
    assert_valid(&with(&at, args(&["-tune", &"a".repeat(256)])));
    let many: Vec<String> = (0..33).map(|n| format!("-o{n}")).collect();
    assert_error(&with(&at, json!(many)), &at, "at most 32 arguments");
    let ok: Vec<String> = (0..32).map(|n| format!("-o{n}")).collect();
    assert_valid(&with(&at, json!(ok)));
}

#[test]
fn audio_extra_args_follow_the_same_rules() {
    let aud = "transcoders[0].audio";
    let extra = |list: Value| with(aud, json!({ "codec": "aac", "extra_args": list }));
    assert_valid(&extra(json!(["-aac_coder", "twoloop"])));
    assert_error(
        &extra(json!(["-af", "volume=2"])),
        &format!("{aud}.extra_args[0]"),
        "not allowed",
    );
    assert_error(
        &extra(json!(["-q", "/x"])),
        &format!("{aud}.extra_args[1]"),
        "path or a URL",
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
