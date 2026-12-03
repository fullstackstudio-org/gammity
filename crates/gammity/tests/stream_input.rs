//! The `stream` input and the global fallback, with a real process: stream `b` reads the
//! output of stream `a` of the same server; when `a` stops, `b` fails over to the global
//! fallback (appended as its last input, never in the config), and returns to `a` once `a`
//! is back.

#![allow(clippy::unwrap_used, clippy::expect_used)]

mod support;

use std::time::Duration;

use serde_json::{Value, json};
use support::link::{LinkNode, LinkRig, Ports, file_input, fixture, wait_until};

const SECS_20: Duration = Duration::from_secs(20);

fn status(node: &LinkNode, stream: &str) -> Value {
    node.data(&format!("/api/v1/streams/{stream}/status"))
}

fn on_air_input(node: &LinkNode, stream: &str) -> Option<String> {
    status(node, stream)["backup"]["on_air"]
        .as_str()
        .map(str::to_owned)
}

#[test]
fn a_stream_reads_another_stream_and_falls_back_to_the_global_fallback() {
    let rig = LinkRig::new("stream-input");
    let node = LinkNode::start_full(
        rig.root(),
        "n",
        Ports::new(),
        json!({}),
        json!([
            { "id": "a", "inputs": [file_input("main")] },
            { "id": "b",
              "inputs": [{ "type": "stream", "id": "from-a", "stream": "a" }],
              "backup": { "down_after_s": 1, "return_after_s": 1, "start_delay_s": 1 } }
        ]),
        &json!(["api"]),
        &json!({ "settings": { "failover": {
            "fallback": { "file": { "path": fixture("h264_aac_spts.ts") } }
        } } }),
        &[],
    );
    wait_until("a on air", SECS_20, || node.on_air("a"));
    wait_until("b on air from a", SECS_20, || {
        node.on_air("b") && on_air_input(&node, "b").as_deref() == Some("from-a")
    });
    // The global fallback is b's last input at runtime, not in its config.
    let st = status(&node, "b");
    let fallback = &st["backup"]["fallback"];
    assert_eq!(fallback["origin"], "global", "{st}");
    assert_eq!(fallback["kind"], "file");
    assert_eq!(fallback["input"], "fallback");
    let inputs: Vec<&str> = st["inputs"]
        .as_array()
        .unwrap()
        .iter()
        .map(|i| i["id"].as_str().unwrap())
        .collect();
    assert_eq!(inputs, vec!["from-a", "fallback"]);
    let config: Value =
        serde_json::from_str(&std::fs::read_to_string(node.config_path()).unwrap()).unwrap();
    assert_eq!(config["streams"][1]["inputs"].as_array().unwrap().len(), 1);

    // a stops: b fails over to the fallback.
    node.edit(|c| c["streams"][0]["enabled"] = json!(false));
    wait_until("b on its fallback", SECS_20, || {
        on_air_input(&node, "b").as_deref() == Some("fallback")
    });
    wait_until("b on air from the fallback", SECS_20, || node.on_air("b"));

    // a is back: b returns to it.
    node.edit(|c| c["streams"][0]["enabled"] = json!(true));
    wait_until("b back on a", SECS_20, || {
        on_air_input(&node, "b").as_deref() == Some("from-a")
    });
    wait_until("b on air from a again", SECS_20, || node.on_air("b"));

    // b opts out of the global fallback: only b restarts, without the appended input.
    node.edit(|c| c["streams"][1]["backup"]["fallback"] = json!("none"));
    wait_until("b without fallback", SECS_20, || {
        status(&node, "b")["backup"]["fallback"]["origin"] == "none"
    });
    let st = status(&node, "b");
    assert_eq!(st["inputs"].as_array().unwrap().len(), 1, "{st}");
    assert_eq!(status(&node, "a")["backup"]["fallback"]["origin"], "global");
}
