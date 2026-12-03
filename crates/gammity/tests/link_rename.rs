//! A stream rename on the link, with real processes on loopback and no `cluster` section: the
//! publisher keeps the old id as an alias, the subscriber follows by itself (its `gammity`
//! input names the new id) and the publisher sees it follow.

#![allow(clippy::unwrap_used, clippy::expect_used)]

mod support;

use std::time::Duration;

use serde_json::{Value, json};
use support::cluster::send;
use support::link::{KEY_A, LinkNode, LinkRig, Ports, file_input, peer, upstream, wait_until};

const SECS_30: Duration = Duration::from_secs(30);

/// The `stream` of B's input `main` of stream `ch1`, as B's config file holds it.
fn input_stream(b: &LinkNode) -> Value {
    let config: Value =
        serde_json::from_str(&std::fs::read_to_string(b.config_path()).unwrap()).unwrap();
    config["streams"][0]["inputs"][0]["stream"].clone()
}

#[test]
fn a_gammity_input_on_another_server_follows_a_rename_of_its_stream() {
    let rig = LinkRig::new("rename");
    let (pa, pb) = (Ports::new(), Ports::new());
    let a = LinkNode::start(
        rig.root(),
        "a",
        pa,
        json!({ "peers": [peer("b", KEY_A)] }),
        json!([{
            "id": "ch1", "name": "Channel 1",
            "inputs": [file_input("main")],
            "outputs": [{ "type": "link", "id": "link" }]
        }]),
    );
    let b = LinkNode::start(
        rig.root(),
        "b",
        pb,
        json!({ "upstreams": [upstream("a", pa, "b", KEY_A)] }),
        json!([{ "id": "ch1", "inputs": [{ "type": "gammity", "id": "main", "from": ["a"] }] }]),
    );
    wait_until("B on air", SECS_30, || b.on_air("ch1"));

    // The plan of the rename on A names B as a server that follows.
    let revision = a.get("/api/v1/config").unwrap().json()["revision"]
        .as_str()
        .unwrap()
        .to_owned();
    let plan = send(
        a.api(),
        "POST",
        "/api/v1/streams/ch1/plan?action=rename",
        Some(&json!({ "id": "sport" })),
        &[],
    )
    .unwrap();
    assert_eq!(plan.status, 200, "{}", plan.body);
    let plan = plan.json();
    assert_eq!(plan["data"]["link_followers"][0]["server"], "b", "{plan}");
    assert_eq!(plan["data"]["link_followers"][0]["kind"], "peer", "{plan}");

    // A renames ch1 to sport.
    let renamed = send(
        a.api(),
        "POST",
        "/api/v1/streams/ch1/rename",
        Some(&json!({ "id": "sport" })),
        &[("if-match", &revision)],
    )
    .unwrap();
    assert_eq!(renamed.status, 200, "{}", renamed.body);
    assert_eq!(
        renamed.json()["plan"]["link_followers"][0]["state"],
        "pending"
    );

    // B rewrites its own input to the new id, through its config write path.
    wait_until("B's input names the new id", SECS_30, || {
        input_stream(&b) == "sport"
            && b.data("/api/v1/link/renames")["followed"]
                .as_array()
                .is_some_and(|f| !f.is_empty())
    });
    let followed = b.data("/api/v1/link/renames");
    assert_eq!(followed["followed"][0]["from"], "ch1", "{followed}");
    assert_eq!(followed["followed"][0]["to"], "sport", "{followed}");
    assert_eq!(
        followed["followed"][0]["place"],
        "streams[ch1].inputs[main].stream"
    );
    // The change is a config version with an audit record of its own.
    let history = b.data("/api/v1/config/history");
    assert!(history.to_string().contains("link:a"), "{history}");

    // B pulls the new id, which A counts as B having followed.
    wait_until("A sees B follow", SECS_30, || {
        let aliases = a.data("/api/v1/link/renames")["aliases"].clone();
        aliases[0]["from"] == "ch1" && aliases[0]["dependents"]["b"]["followed_ms"].is_u64()
    });
    wait_until("B on air under the new id", SECS_30, || {
        b.on_air("ch1") && b.input("ch1", "main")["state"] == "running"
    });
    let link = a.link();
    assert_eq!(link["sessions"][0]["stream"], "sport", "{link}");
}
