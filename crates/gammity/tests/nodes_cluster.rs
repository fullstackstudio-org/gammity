//! The neighbor rows of the Nodes API with a running cluster: two real `gammity run`
//! processes on loopback (`support/cluster.rs`). `GET /nodes` lists both members as
//! neighbors (this one flagged), the other one `up` with its version, load and capacity once
//! it answers, and the conversion preview moves the members of `cluster.nodes` to `nodes[]`
//! without touching anything else.

#![allow(clippy::unwrap_used, clippy::expect_used)]

mod support;

use std::time::Duration;

use serde_json::{Value, json};
use support::cluster::{Options, TestCluster, get, send};

fn neighbors(view: &Value) -> Vec<&Value> {
    view["data"]["nodes"]
        .as_array()
        .map(|rows| {
            rows.iter()
                .filter(|n| n["relation"] == "neighbor")
                .collect()
        })
        .unwrap_or_default()
}

#[test]
fn the_neighbors_are_listed_with_their_live_state() {
    let cluster = TestCluster::start("nodes-neighbors", 2, &Options::default());
    let api = cluster.nodes[0].api();
    cluster.wait_until(
        "the other member is up for n0",
        Duration::from_secs(30),
        |c| c.state(0, 1).as_deref() == Some("up"),
    );

    let view = get(api, "/api/v1/nodes", &[]).unwrap().json();
    assert_eq!(view["data"]["self"]["id"], "n0");
    assert_eq!(view["data"]["self"]["cluster"], true);
    assert_eq!(view["data"]["legacy"]["cluster_nodes"], 2);
    let rows = neighbors(&view);
    assert_eq!(rows.len(), 2, "{view}");
    let this = rows.iter().find(|n| n["id"] == "n0").unwrap();
    let other = rows.iter().find(|n| n["id"] == "n1").unwrap();
    assert_eq!(this["this_server"], true);
    assert_eq!(other["this_server"], false);
    assert_eq!(other["spelling"], "cluster.nodes");
    assert_eq!(other["state"], "up", "{other}");
    assert_eq!(other["live"]["kind"], "neighbor");
    assert_eq!(other["live"]["state"], "up");
    assert!(other["version"].is_string(), "{other}");
    assert!(other["live"]["load"].is_object(), "{other}");
    assert_eq!(other["roles"], json!(["ingest"]));
    // A member without a `manage` block has no dashboard access of its own.
    assert_eq!(other["manage"], Value::Null);

    // The detail carries what the cluster view knows.
    let detail = get(api, "/api/v1/nodes/n1", &[]).unwrap().json();
    assert_eq!(detail["data"]["entries"][0]["cluster"]["id"], "n1");

    // A preview of the conversion moves both members and writes nothing.
    let preview = send(
        api,
        "POST",
        "/api/v1/nodes/convert?preview=1",
        Some(&json!({})),
        &[],
    )
    .unwrap()
    .json();
    assert_eq!(preview["data"]["moved"]["neighbors"], 2, "{preview}");
    assert_eq!(preview["data"]["lossless"], true, "{preview}");
    let again = get(api, "/api/v1/nodes", &[]).unwrap().json();
    assert_eq!(again["data"]["legacy"]["cluster_nodes"], 2);
}
