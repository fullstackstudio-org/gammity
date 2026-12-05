//! The cluster-wide stream list end to end: three `gammity run` processes, each with streams
//! of its own. One node's `GET /api/v1/cluster/streams` shows every stream on every node
//! (asked over the cluster link), and an operator starts, stops and restarts a stream of
//! another node from that one node: the other node runs its own stream route, both audit logs
//! record it, and an observer may read the list but not act.

#![allow(clippy::unwrap_used, clippy::expect_used)]

mod support;

use std::net::SocketAddr;
use std::time::Duration;

use serde_json::{Value, json};
use support::cluster::{Options, TestCluster, free_port, get, send};
use support::test_auth;

/// The API token of an observer on node 0.
const OBSERVER: &str = "gmt_test_observer_token_0123456789abcd";

fn udp_stream(id: &str, name: &str, enabled: bool) -> Value {
    json!({
        "id": id,
        "name": name,
        "enabled": enabled,
        "inputs": [ { "type": "udp", "id": "in", "address": "127.0.0.1", "port": free_port() } ],
    })
}

fn streams_view(addr: SocketAddr) -> Value {
    get(addr, "/api/v1/cluster/streams", &[])
        .map(|r| r.json()["data"].clone())
        .unwrap_or(Value::Null)
}

fn stream<'a>(view: &'a Value, id: &str) -> Option<&'a Value> {
    view["streams"].as_array()?.iter().find(|s| s["id"] == id)
}

fn cell<'a>(view: &'a Value, id: &str, node: &str) -> Option<&'a Value> {
    stream(view, id)?["nodes"]
        .as_array()?
        .iter()
        .find(|c| c["node"] == node)
}

fn node_source(view: &Value, node: &str) -> Option<String> {
    view["nodes"].as_array()?.iter().find(|n| n["id"] == node)?["source"]
        .as_str()
        .map(str::to_owned)
}

/// `POST /api/v1/cluster/nodes/{node}/streams/{id}/{action}` on `addr` with the admin token
/// (or `bearer`).
fn act(addr: SocketAddr, node: &str, id: &str, action: &str, bearer: Option<&str>) -> (u16, Value) {
    let auth = bearer.map(|t| format!("Bearer {t}"));
    let headers: Vec<(&str, &str)> = auth
        .as_deref()
        .map(|a| vec![("Authorization", a)])
        .unwrap_or_default();
    let r = send(
        addr,
        "POST",
        &format!("/api/v1/cluster/nodes/{node}/streams/{id}/{action}"),
        None,
        &headers,
    )
    .expect("the API answers");
    (r.status, r.json())
}

/// Whether stream `id` of the node at `addr` is enabled (its own stream list).
fn enabled_on(addr: SocketAddr, id: &str) -> Option<bool> {
    get(addr, "/api/v1/streams", &[])?.json()["data"]
        .as_array()?
        .iter()
        .find(|s| s["id"] == id)?["enabled"]
        .as_bool()
}

/// The audit records of the node at `addr`, newest first.
fn audit(addr: SocketAddr) -> Vec<Value> {
    get(addr, "/api/v1/audit?limit=1000", &[])
        .and_then(|r| r.json()["data"]["records"].as_array().cloned())
        .unwrap_or_default()
}

#[test]
fn one_node_lists_every_stream_on_every_node_and_acts_on_another_node() {
    let observer = json!({
        "api_tokens": [
            {
                "name": test_auth::TOKEN_NAME,
                "role": "admin",
                "token_hash": gammity_api::auth::crypto::sha256_hex(test_auth::TOKEN.as_bytes()),
            },
            {
                "name": "watcher",
                "role": "observer",
                "token_hash": gammity_api::auth::crypto::sha256_hex(OBSERVER.as_bytes()),
            }
        ]
    });
    let mut extra0 = observer.as_object().unwrap().clone();
    extra0.insert("streams".into(), json!([udp_stream("news", "News", true)]));
    let mut c = TestCluster::start(
        "streams",
        3,
        &Options {
            extra: vec![
                (0, Value::Object(extra0)),
                (
                    1,
                    json!({ "streams": [
                        udp_stream("news", "News", true),
                        udp_stream("film", "Film", false),
                    ] }),
                ),
                (
                    2,
                    json!({ "streams": [ udp_stream("sport", "Sport", true) ] }),
                ),
            ],
            ..Options::default()
        },
    );
    c.wait_until(
        "every node sees the others up",
        Duration::from_secs(30),
        |c| c.all_see("up"),
    );
    let n0 = c.nodes[0].api();
    let n1 = c.nodes[1].api();

    // Every stream on every node, from node 0 alone.
    let view = c.wait_for_value(
        "the stream lists of every node",
        Duration::from_secs(20),
        |c| {
            let v = streams_view(c.nodes[0].api());
            let live = ["n0", "n1", "n2"]
                .iter()
                .all(|n| node_source(&v, n).as_deref() == Some("live"));
            (live && cell(&v, "sport", "n2").is_some()).then_some(v)
        },
    );
    assert_eq!(view["enabled"], true);
    assert_eq!(view["node"], "n0");
    let ids: Vec<&str> = view["nodes"]
        .as_array()
        .unwrap()
        .iter()
        .map(|n| n["id"].as_str().unwrap())
        .collect();
    assert_eq!(ids, ["n0", "n1", "n2"], "this node first");
    let names: Vec<&str> = view["streams"]
        .as_array()
        .unwrap()
        .iter()
        .map(|s| s["name"].as_str().unwrap())
        .collect();
    assert_eq!(names, ["Film", "News", "Sport"]);
    assert_eq!(stream(&view, "news").unwrap()["local"], true);
    assert_eq!(stream(&view, "sport").unwrap()["local"], false);
    assert!(cell(&view, "news", "n0").is_some());
    assert!(cell(&view, "news", "n1").is_some());
    assert!(cell(&view, "news", "n2").is_none(), "n2 has no news");
    let film = cell(&view, "film", "n1").unwrap();
    assert_eq!(film["enabled"], false);
    assert_eq!(film["state"], "off");
    assert_eq!(film["stage"], "local");
    assert_eq!(film["viewers"], 0, "a live list has viewers");
    let n2 = view["nodes"].as_array().unwrap()[2].clone();
    assert_eq!(
        n2["dashboard_url"].as_str(),
        Some(format!("http://{}", c.nodes[2].api()).as_str())
    );

    // An observer reads the list but does not act.
    let auth = format!("Bearer {OBSERVER}");
    let r = get(n0, "/api/v1/cluster/streams", &[("Authorization", &auth)]).unwrap();
    assert_eq!(r.status, 200, "{}", r.body);
    let (status, body) = act(n0, "n1", "film", "start", Some(OBSERVER));
    assert_eq!(status, 403, "{body}");
    assert_eq!(enabled_on(n1, "film"), Some(false));

    // Start, stop and restart a stream of node 1 from node 0.
    let (status, body) = act(n0, "n1", "film", "start", None);
    assert_eq!(status, 200, "{body}");
    assert_eq!(body["ok"], true);
    // Node 1's own list follows its config.
    c.wait_until("film on in n1's list", Duration::from_secs(10), |_| {
        enabled_on(n1, "film") == Some(true)
    });
    let (status, body) = act(n0, "n1", "film", "restart", None);
    assert_eq!(status, 200, "{body}");
    let (status, body) = act(n0, "n1", "film", "stop", None);
    assert_eq!(status, 200, "{body}");
    c.wait_until("film off in n1's list", Duration::from_secs(10), |_| {
        enabled_on(n1, "film") == Some(false)
    });
    // The answer of node 1's own route comes back as it is.
    let (status, body) = act(n0, "n1", "film", "restart", None);
    assert_eq!(status, 409, "{body}");
    assert_eq!(body["error"]["code"], "stream_disabled");
    // This node's own streams go through the same route.
    let (status, body) = act(n0, "n0", "news", "restart", None);
    assert_eq!(status, 200, "{body}");
    // Unknown nodes, streams and actions.
    assert_eq!(act(n0, "n9", "film", "start", None).0, 404);
    assert_eq!(act(n0, "n1", "film", "delete", None).0, 404);
    assert_eq!(act(n0, "n1", "nothing", "restart", None).0, 404);
    // The list follows.
    c.wait_until(
        "the list shows film off on n1",
        Duration::from_secs(10),
        |c| {
            cell(&streams_view(c.nodes[0].api()), "film", "n1")
                .is_some_and(|f| f["enabled"] == false)
        },
    );

    // Both audit logs record it: here with the node, there as the cluster on behalf of the user.
    let here = c.wait_for_value("the audit record on n0", Duration::from_secs(10), |_| {
        audit(n0)
            .into_iter()
            .find(|r| r["action"] == "stream.enable" && r["target"] == "film")
    });
    assert_eq!(here["actor"], "token");
    assert_eq!(here["actor_name"], test_auth::TOKEN_NAME);
    assert_eq!(here["detail"]["node"], "n1");
    let there = c.wait_for_value("the audit record on n1", Duration::from_secs(10), |_| {
        audit(n1)
            .into_iter()
            .find(|r| r["action"] == "stream.enable" && r["target"] == "film")
    });
    assert_eq!(there["actor"], "cluster");
    assert_eq!(there["actor_name"], "cluster:n0");
    assert_eq!(there["detail"]["original_actor"], test_auth::TOKEN_NAME);
    assert!(
        audit(n1)
            .iter()
            .any(|r| r["action"] == "stream.restart" && r["actor_name"] == "cluster:n0"),
        "the restart is recorded on n1"
    );

    // A node that is down: nothing is known of its streams, the others stay.
    c.stop(2);
    let view = c.wait_for_value("n2 gone from the list", Duration::from_secs(20), |c| {
        let v = streams_view(c.nodes[0].api());
        (node_source(&v, "n2").as_deref() == Some("none")).then_some(v)
    });
    assert!(stream(&view, "sport").is_none(), "only n2 had sport");
    assert!(cell(&view, "news", "n1").is_some());
    let (status, body) = act(n0, "n2", "sport", "restart", None);
    assert_eq!(status, 502, "{body}");
}
