//! The neighbor rows of the Nodes API with a running cluster: two real `gammity run`
//! processes on loopback (`support/cluster.rs`). `GET /nodes` lists both members as
//! neighbors (this one flagged), the other one `up` with its version, load and capacity once
//! it answers, and the conversion preview moves the members of `cluster.nodes` to `nodes[]`
//! without touching anything else.

#![allow(clippy::unwrap_used, clippy::expect_used)]

mod support;

use std::collections::BTreeSet;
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

/// The controller every node of `among` agrees on (and that says so itself).
fn agreed(c: &TestCluster, among: &[usize]) -> Option<usize> {
    let ask = |i: usize| {
        get(c.nodes[i].api(), "/api/v1/cluster/controller", &[])
            .map(|r| r.json()["data"].clone())
            .unwrap_or(Value::Null)
    };
    let ids: BTreeSet<String> = among
        .iter()
        .map(|&i| ask(i)["id"].as_str().unwrap_or("").to_owned())
        .collect();
    if ids.len() != 1 {
        return None;
    }
    let index: usize = ids.into_iter().next()?.strip_prefix('n')?.parse().ok()?;
    (among.contains(&index) && ask(index)["self"] == true).then_some(index)
}

/// What node `i` answers for `path` as the `data` of the envelope.
fn data(c: &TestCluster, i: usize, path: &str) -> Value {
    get(c.nodes[i].api(), path, &[])
        .map(|r| r.json()["data"].clone())
        .unwrap_or(Value::Null)
}

fn component<'a>(components: &'a Value, id: &str) -> &'a Value {
    components
        .as_array()
        .and_then(|l| l.iter().find(|c| c["id"] == id))
        .unwrap_or_else(|| panic!("no component {id} in {components}"))
}

/// `components[]` of `GET /nodes/{id}` and `GET /cluster/shared` (task 10) on a running
/// cluster: n1 takes only the `hd` channels, n2 everything and keeps its own outputs. The
/// answer says what each takes, from where, and "1 of 3 channels"; it carries no secret.
#[test]
fn the_components_of_a_node_show_what_it_takes_and_from_where() {
    let mut c = TestCluster::start(
        "nodes-components",
        3,
        &Options {
            cluster_extra: (0..3)
                .map(|i| (i, json!({ "sync": { "share": ["streams"] } })))
                .collect(),
            node_extra: vec![
                (1, json!({ "sync": { "streams": { "tags": ["hd"] } } })),
                (2, json!({ "sync": { "own": ["outputs"] } })),
            ],
            ..Options::default()
        },
    );
    // Make n0 the controller (stop the others in turn while a majority stays up).
    let all = [0, 1, 2];
    let mut made = false;
    for _ in 0..8 {
        let ctrl = c.wait_for_value("a controller", Duration::from_secs(20), |c| agreed(c, &all));
        if ctrl == 0 {
            made = true;
            break;
        }
        c.stop(ctrl);
        let rest: Vec<usize> = all.iter().copied().filter(|&i| i != ctrl).collect();
        c.wait_until("a new controller", Duration::from_secs(20), |c| {
            agreed(c, &rest).is_some()
        });
        c.restart(ctrl);
    }
    assert!(made, "n0 never became controller");

    for (id, tag) in [("hd1", "hd"), ("hd2", "hd"), ("sd1", "sd")] {
        let rev = get(c.nodes[0].api(), "/api/v1/config", &[]).unwrap().json()["revision"]
            .as_str()
            .unwrap()
            .to_owned();
        let body = json!({
            "id": id, "tags": [tag],
            "inputs": [{ "type": "file", "id": "f", "path": format!("/nonexistent/{id}.ts") }]
        });
        let r = send(
            c.nodes[0].api(),
            "POST",
            "/api/v1/streams",
            Some(&body),
            &[("If-Match", rev.as_str())],
        )
        .unwrap();
        assert_eq!(r.status, 200, "{}", r.body);
    }
    // Every node holds the documents once they applied the revision.
    c.wait_until("the documents on n0", Duration::from_secs(30), |c| {
        let n1 = data(c, 0, "/api/v1/nodes/n1");
        component(&n1["entries"][0]["components"], "channels")["counts"][0]["total"] == 3
    });

    // n1: a selection of its own policy, 2 of 3 channels (hd1, hd2).
    let n1 = data(&c, 0, "/api/v1/nodes/n1");
    let components = &n1["entries"][0]["components"];
    let channels = component(components, "channels");
    assert_eq!(channels["state"], "selection", "{channels}");
    assert_eq!(channels["source"]["kind"], "node");
    assert_eq!(channels["overridden"], true);
    assert_eq!(channels["detail"], "2 of 3 channels");
    assert_eq!(channels["inherited"]["state"], "shared");
    assert_eq!(channels["inherited"]["source"]["kind"], "cluster");
    // What is not named stays local, and says so.
    let access = component(components, "access");
    assert_eq!(access["state"], "local");
    assert_eq!(access["source"]["kind"], "none");

    // n2: everything, with its own outputs from its own policy.
    let n2 = data(&c, 0, "/api/v1/nodes/n2");
    let components = &n2["entries"][0]["components"];
    assert_eq!(
        component(components, "channels")["detail"],
        "all 3 channels"
    );
    assert_eq!(
        component(components, "channels")["source"]["kind"],
        "cluster"
    );
    let outputs = component(components, "outputs");
    assert_eq!(
        (
            outputs["state"].as_str(),
            outputs["source"]["kind"].as_str()
        ),
        (Some("own"), Some("node"))
    );
    assert_eq!(component(components, "inputs")["state"], "shared");

    // The same answer per node on the shared configuration view, from any member.
    for i in [0, 2] {
        c.wait_until(
            "the documents on the member",
            Duration::from_secs(30),
            |c| {
                let shared = data(c, i, "/api/v1/cluster/shared");
                shared["nodes"].as_array().is_some_and(|nodes| {
                    nodes.iter().any(|n| {
                        n["id"] == "n1"
                            && n["components"].as_array().is_some_and(|l| {
                                l.iter().any(|x| {
                                    x["id"] == "channels" && x["detail"] == "2 of 3 channels"
                                })
                            })
                    })
                })
            },
        );
        let shared = data(&c, i, "/api/v1/cluster/shared");
        let node = shared["nodes"]
            .as_array()
            .unwrap()
            .iter()
            .find(|n| n["id"] == "n1")
            .unwrap();
        assert_eq!(
            component(&node["components"], "channels")["detail"],
            "2 of 3 channels",
            "seen from n{i}"
        );
    }

    // No secret, no stream value.
    for path in ["/api/v1/nodes/n1", "/api/v1/cluster/shared"] {
        let text = get(c.nodes[0].api(), path, &[]).unwrap().body;
        assert!(!text.contains(support::cluster::SECRET), "{path}");
    }
    // A node that is not a neighbor has no components.
    assert_eq!(
        get(c.nodes[0].api(), "/api/v1/nodes/nobody", &[])
            .unwrap()
            .status,
        404
    );
}
