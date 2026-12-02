//! `GET /api/v1/streams/{id}/media` of a stream that is transcoded inline, in a real `gammity run`
//! process with the fake transcoding backend (`GAMMITY_TRANSCODE_BACKEND=fake:{}`, no ffmpeg;
//! the worker echoes its source to every rendition): the input side is the active input of the
//! source part, the output side the primary rendition, and every rendition has a compact line.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::needless_pass_by_value
)]

mod support;

use std::time::Duration;

use serde_json::{Value, json};
use support::link::{LinkNode, LinkRig, Ports, fixture, wait_until};

const FAKE: [(&str, &str); 1] = [("GAMMITY_TRANSCODE_BACKEND", "fake:{}")];
const LONG: Duration = Duration::from_secs(60);

fn rendition(id: &str, height: u32, kbps: u32) -> Value {
    json!({ "id": id, "video": { "codec": "h264", "height": height, "bitrate_kbps": kbps } })
}

fn streams() -> Value {
    json!([{
        "id": "tv",
        "inputs": [{ "type": "file", "id": "f", "path": fixture("subtitles_spts.ts") }],
        "transcode": { "gop_s": 2, "renditions": [rendition("hd", 720, 2000), rendition("sd", 360, 800)] },
        "outputs": [{ "type": "http_ts", "id": "play" }]
    }])
}

fn media(n: &LinkNode) -> Value {
    n.data("/api/v1/streams/tv/media")
}

fn complete(m: &Value) -> bool {
    m["output"]["renditions"]
        .as_array()
        .is_some_and(|r| r.len() == 2 && r.iter().all(|r| r["video"]["width"].is_u64()))
        && m["input"]["tracks"].as_array().is_some_and(|t| {
            t.iter()
                .any(|t| t["kind"] == "video" && t["width"].is_u64())
        })
}

#[test]
fn an_inline_stream_shows_the_source_as_input_and_every_rendition() {
    let rig = LinkRig::new("stream-media-inline");
    let n = LinkNode::start_full(
        rig.root(),
        "n",
        Ports::new(),
        json!({}),
        streams(),
        &json!(["api", "play"]),
        &json!({}),
        &FAKE,
    );
    wait_until("the media of both sides is sampled", LONG, || {
        complete(&media(&n))
    });
    let m = media(&n);
    assert_eq!(m["stream"], "tv");
    assert_eq!(m["running"], true);

    // The input is the file input of the source part, with the tracks of the fixture.
    assert_eq!(m["input"]["input"], "f", "{m}");
    let ids = |side: &Value| -> Vec<String> {
        side["tracks"]
            .as_array()
            .unwrap()
            .iter()
            .map(|t| t["id"].as_str().unwrap().to_owned())
            .collect()
    };
    assert_eq!(ids(&m["input"]), ["v1", "a1", "l1", "t1"], "{m}");
    assert_eq!(m["input"]["tracks"][0]["codec"], "h264");
    assert_eq!(m["input"]["tracks"][0]["width"], 320);

    // The output is the primary rendition, never an internal part id.
    assert!(!ids(&m["output"]).is_empty(), "{m}");
    assert_eq!(m["output"]["tracks"][0]["id"], "v1");

    // One compact line per rendition, the primary first.
    let renditions = m["output"]["renditions"].as_array().unwrap();
    let names: Vec<(&str, bool)> = renditions
        .iter()
        .map(|r| (r["id"].as_str().unwrap(), r["primary"].as_bool().unwrap()))
        .collect();
    assert_eq!(names, [("hd", true), ("sd", false)], "{m}");
    for r in renditions {
        assert_eq!(r["video"]["id"], "v1", "{r}");
        assert_eq!(r["video"]["codec"], "h264");
        assert!(r["bitrate_bps"].as_u64().unwrap() > 0, "{r}");
    }
    // No internal part id leaks into the answer.
    assert!(!m.to_string().contains('~'), "{m}");
}
