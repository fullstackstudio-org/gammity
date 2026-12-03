//! A stream without inputs, with a real process: without a fallback it runs as "no input"
//! (outputs bound, play paths answer like an off-air stream, nothing panics); with the global
//! fallback it plays the fallback; adding the first input later brings it on air.

#![allow(clippy::unwrap_used, clippy::expect_used)]

mod support;

use std::time::Duration;

use serde_json::{Value, json};
use support::link::{LinkNode, LinkRig, Ports, file_input, fixture, wait_until};

const SECS_20: Duration = Duration::from_secs(20);

fn status(node: &LinkNode, stream: &str) -> Value {
    node.data(&format!("/api/v1/streams/{stream}/status"))
}

#[test]
fn a_stream_without_inputs_is_no_input_and_comes_on_air_with_its_first_input() {
    let rig = LinkRig::new("no-input");
    let node = LinkNode::start_full(
        rig.root(),
        "n",
        Ports::new(),
        json!({}),
        json!([
            { "id": "empty", "inputs": [],
              "outputs": [{ "id": "h", "type": "hls" }] }
        ]),
        &json!(["api", "play"]),
        &json!({}),
        &[],
    );
    wait_until("no input state", SECS_20, || {
        node.row("empty")["status"] == "no_input"
    });
    let row = node.row("empty");
    assert_eq!(row["inputs_total"], 0, "{row}");
    assert!(
        row["issue"]
            .as_str()
            .unwrap_or_default()
            .contains("no input"),
        "{row}"
    );
    // It stays "no input" (no error after the start-up grace).
    std::thread::sleep(Duration::from_secs(4));
    assert_eq!(node.row("empty")["status"], "no_input");
    let st = status(&node, "empty");
    assert_eq!(st["backup"]["fallback"]["origin"], "none", "{st}");
    assert!(st["backup"]["on_air"].is_null(), "{st}");

    // The play path answers like an off-air stream: no playlist yet.
    let reply = support::cluster::get(node.api(), "/hls/empty/index.m3u8", &[("x", "y")])
        .expect("play path answers");
    assert!(
        reply.status == 404 || reply.status == 503,
        "status {}",
        reply.status
    );

    // The first input: on air like after any other input change.
    node.edit(|c| c["streams"][0]["inputs"] = json!([file_input("main")]));
    wait_until("on air with the first input", SECS_20, || {
        node.on_air("empty")
    });
    assert_eq!(status(&node, "empty")["backup"]["on_air"], "main");
    assert!(!node.log().contains("panicked"), "{}", node.log());
}

#[test]
fn a_stream_without_inputs_plays_the_global_fallback() {
    let rig = LinkRig::new("no-input-fallback");
    let node = LinkNode::start_full(
        rig.root(),
        "n",
        Ports::new(),
        json!({}),
        json!([{ "id": "empty", "inputs": [] }]),
        &json!(["api"]),
        &json!({ "settings": { "failover": {
            "fallback": { "file": { "path": fixture("h264_aac_spts.ts") } }
        } } }),
        &[],
    );
    wait_until("on air from the fallback", SECS_20, || node.on_air("empty"));
    let st = status(&node, "empty");
    assert_eq!(st["backup"]["fallback"]["origin"], "global", "{st}");
    assert_eq!(st["backup"]["on_air"], "fallback", "{st}");
    // The config itself still has no inputs.
    let config: Value =
        serde_json::from_str(&std::fs::read_to_string(node.config_path()).unwrap()).unwrap();
    assert!(
        config["streams"][0]["inputs"]
            .as_array()
            .unwrap()
            .is_empty()
    );
    assert!(!node.log().contains("panicked"), "{}", node.log());
}
