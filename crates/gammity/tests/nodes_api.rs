//! The Nodes API (`/api/v1/nodes*` and the `nodes` WebSocket topic) in process against a real
//! engine: one row per relation (upstream, downstream, neighbor, managed) and for a mutual pair
//! (the same server is an upstream and a downstream), in both spellings; no secret in any
//! answer (a marker is planted in every place a secret can live); an observer sees the list
//! and no token; the conversion previews and writes one config version and changes nothing
//! about the rows; the topic sends a snapshot and then updates.

#![allow(clippy::unwrap_used, clippy::expect_used)]

mod common;

use std::time::Duration;

use axum::http::{Method, StatusCode};
use common::{Server, test_auth};
use futures_util::{SinkExt, StreamExt};
use serde_json::{Map, Value, json};
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::tungstenite::client::IntoClientRequest;

// Test keys only. Every secret carries a marker the scan looks for.
const UP_KEY: &str = "NODEKEYMARK-origin-0123456789abcdef-0123456789";
const UP_OLD_KEY: &str = "NODEKEYMARK-origin-old-0123456789abcdef-01234";
const UP_SRT: &str = "NODESRTMARK-0123456789abcdef";
const UP_MANAGE_TOKEN: &str = "NODETOKENMARK-upstream-manage";
const PARTNER_UP_KEY: &str = "NODEKEYMARK-partner-up-0123456789abcdef-012345";
const PARTNER_DOWN_KEY: &str = "NODEKEYMARK-partner-down-0123456789abcdef-0123";
const EDGE_KEY: &str = "NODEKEYMARK-edge-0123456789abcdef-0123456789012";
const EDGE_OLD_KEY: &str = "NODEKEYMARK-edge-old-0123456789abcdef-012345678";
const EDGE_MANAGE_TOKEN: &str = "NODETOKENMARK-downstream-manage";
const MANAGED_TOKEN: &str = "NODETOKENMARK-managed";
const NEIGHBOR_MANAGE_TOKEN: &str = "NODETOKENMARK-neighbor-manage";
const CLUSTER_SECRET: &str = "NODESECRETMARK-cluster-0123456789abcdef-0123456";

/// Everything the scan must never find.
const MARKERS: [&str; 12] = [
    UP_KEY,
    UP_OLD_KEY,
    UP_SRT,
    UP_MANAGE_TOKEN,
    PARTNER_UP_KEY,
    PARTNER_DOWN_KEY,
    EDGE_KEY,
    EDGE_OLD_KEY,
    EDGE_MANAGE_TOKEN,
    MANAGED_TOKEN,
    NEIGHBOR_MANAGE_TOKEN,
    CLUSTER_SECRET,
];

/// The ids of the rows, as `relation:id`.
const ROWS: [&str; 7] = [
    "upstream:origin",
    "upstream:partner",
    "downstream:partner",
    "downstream:edge",
    "neighbor:a",
    "neighbor:b",
    "managed:other",
];

/// The nodes as `nodes[]` writes them.
fn node_entries() -> Vec<Value> {
    vec![
        json!({ "relation": "upstream", "id": "origin", "url": "http://127.0.0.1:1",
                "allow_plaintext": true, "peer": "hub", "key": UP_KEY, "previous_key": UP_OLD_KEY,
                "srt_passphrase": UP_SRT,
                "manage": { "url": "http://127.0.0.1:2", "token": UP_MANAGE_TOKEN, "name": "Origin" } }),
        // A mutual pair: the same server is an upstream and a downstream.
        json!({ "relation": "upstream", "id": "partner", "url": "http://127.0.0.1:3",
                "allow_plaintext": true, "peer": "hub", "key": PARTNER_UP_KEY }),
        json!({ "relation": "downstream", "id": "partner", "key": PARTNER_DOWN_KEY }),
        json!({ "relation": "downstream", "id": "edge", "key": EDGE_KEY, "previous_key": EDGE_OLD_KEY,
                "manage": { "url": "http://127.0.0.1:4", "token": EDGE_MANAGE_TOKEN } }),
        json!({ "relation": "neighbor", "id": "a", "url": "http://127.0.0.1:5",
                "roles": ["controller", "ingest"] }),
        json!({ "relation": "neighbor", "id": "b", "url": "http://127.0.0.1:6",
                "roles": ["ingest"], "zone": "ams",
                "manage": { "url": "http://127.0.0.1:7", "token": NEIGHBOR_MANAGE_TOKEN } }),
        json!({ "relation": "managed", "id": "other", "url": "http://127.0.0.1:8",
                "token": MANAGED_TOKEN }),
    ]
}

/// The config with the nodes written in `nodes[]` (`written_as_nodes`) or in the older lists.
fn config(written_as_nodes: bool) -> String {
    let (_, observer_hash) = gammity_api::auth::new_api_token().unwrap();
    let mut doc = json!({
        "version": 1,
        "api_tokens": [ test_auth::token_entry(),
                        { "name": "olga", "role": "observer", "token_hash": observer_hash } ],
        "http": { "listeners": [ { "bind": "127.0.0.1:0", "roles": ["api", "link", "cluster"] } ] },
        "link": { "id": "hub" },
        "cluster": { "id": "a", "secret": CLUSTER_SECRET, "allow_plaintext": true },
    });
    if written_as_nodes {
        doc["nodes"] = Value::Array(node_entries());
    } else {
        let mut upstreams = Vec::new();
        let mut peers = Vec::new();
        let mut neighbors = Vec::new();
        let mut servers = Vec::new();
        for entry in node_entries() {
            let mut map: Map<String, Value> = entry.as_object().unwrap().clone();
            let relation = map.remove("relation").unwrap();
            match relation.as_str().unwrap() {
                "upstream" => upstreams.push(Value::Object(map)),
                "downstream" => peers.push(Value::Object(map)),
                "neighbor" => neighbors.push(Value::Object(map)),
                _ => {
                    let id = map.remove("id").unwrap();
                    map.insert("name".to_owned(), id);
                    servers.push(Value::Object(map));
                }
            }
        }
        doc["link"]["upstreams"] = Value::Array(upstreams);
        doc["link"]["peers"] = Value::Array(peers);
        doc["cluster"]["nodes"] = Value::Array(neighbors);
        doc["ui"] = json!({ "servers": servers });
    }
    serde_json::to_string_pretty(&doc).unwrap()
}

/// A server whose admin token is the harness token (so `call_json` and `call` carry it).
async fn start(tag: &str, written_as_nodes: bool) -> Server {
    let mut server = Server::start(tag, &config(written_as_nodes)).await;
    server.auto_auth = true;
    server
}

async fn json_of(server: &Server, uri: &str) -> Value {
    let reply = server.get(uri).await;
    assert_eq!(reply.status, StatusCode::OK, "{uri}: {}", reply.text);
    reply.json()["data"].clone()
}

fn row_keys(overview: &Value) -> Vec<String> {
    overview["nodes"]
        .as_array()
        .unwrap()
        .iter()
        .map(|n| {
            format!(
                "{}:{}",
                n["relation"].as_str().unwrap(),
                n["id"].as_str().unwrap()
            )
        })
        .collect()
}

fn find<'a>(overview: &'a Value, key: &str) -> &'a Value {
    overview["nodes"]
        .as_array()
        .unwrap()
        .iter()
        .find(|n| {
            format!(
                "{}:{}",
                n["relation"].as_str().unwrap(),
                n["id"].as_str().unwrap()
            ) == key
        })
        .unwrap_or_else(|| panic!("no row {key} in {overview}"))
}

fn assert_clean(text: &str, what: &str) {
    for marker in MARKERS {
        assert!(
            !text.contains(marker),
            "{marker:?} leaked in {what}:\n{text}"
        );
    }
}

#[tokio::test]
async fn the_list_has_a_row_per_relation_and_for_a_mutual_pair() {
    for (tag, nodes) in [("nodes-list-new", true), ("nodes-list-old", false)] {
        let server = start(tag, nodes).await;
        let overview = json_of(&server, "/api/v1/nodes").await;
        let mut keys = row_keys(&overview);
        keys.sort();
        let mut want: Vec<String> = ROWS.iter().map(|s| (*s).to_owned()).collect();
        want.sort();
        assert_eq!(keys, want, "{tag}");
        let spelling = |key: &str| {
            find(&overview, key)["spelling"]
                .as_str()
                .unwrap()
                .to_owned()
        };
        if nodes {
            assert!(keys.iter().all(|k| spelling(k) == "nodes"), "{tag}");
            assert_eq!(overview["legacy"]["peers"], 0);
            assert_eq!(overview["legacy"]["servers"], 0);
        } else {
            assert_eq!(spelling("upstream:origin"), "link.upstreams");
            assert_eq!(spelling("downstream:edge"), "link.peers");
            assert_eq!(spelling("neighbor:b"), "cluster.nodes");
            assert_eq!(spelling("managed:other"), "ui.servers");
            assert_eq!(overview["legacy"]["peers"], 2, "{tag}");
            assert_eq!(overview["legacy"]["upstreams"], 2);
            assert_eq!(overview["legacy"]["cluster_nodes"], 2);
            assert_eq!(overview["legacy"]["servers"], 1);
        }
        assert_eq!(overview["self"]["cluster"], true);
        assert_eq!(overview["self"]["id"], "a");
        assert_eq!(overview["self"]["link_id"], "hub");

        // Upstream: its address, never its key; the manage block has no token.
        let origin = find(&overview, "upstream:origin");
        assert_eq!(origin["address"], "http://127.0.0.1:1");
        assert_eq!(origin["live"]["kind"], "upstream");
        assert_eq!(origin["manage"]["has_token"], true);
        assert_eq!(origin["manage"]["url"], "http://127.0.0.1:2");
        assert_eq!(origin["name"], "Origin");
        // Downstream: it connects to us, so it has no address; state from the link.
        let edge = find(&overview, "downstream:edge");
        assert_eq!(edge["address"], Value::Null);
        assert_eq!(edge["live"]["kind"], "downstream");
        assert_eq!(edge["live"]["usable"], true);
        assert_eq!(edge["state"], "idle");
        assert_eq!(edge["manage"]["has_token"], true);
        // The pair is two rows with their own relation.
        assert_eq!(
            find(&overview, "upstream:partner")["live"]["kind"],
            "upstream"
        );
        assert_eq!(
            find(&overview, "downstream:partner")["live"]["kind"],
            "downstream"
        );
        // Neighbor: this harness runs no cluster, so the rows say so; roles and zone come
        // from the entry.
        let b = find(&overview, "neighbor:b");
        assert_eq!(b["roles"], json!(["ingest"]));
        assert_eq!(b["zone"], "ams");
        assert_eq!(b["state"], "unavailable");
        assert_eq!(b["live"]["kind"], "neighbor");
        assert_eq!(find(&overview, "neighbor:a")["this_server"], true);
        assert_eq!(b["this_server"], false);
        // Managed: nothing answers on that port.
        let other = find(&overview, "managed:other");
        assert_eq!(other["live"]["kind"], "managed");
        assert_eq!(other["live"]["reachable"], false);
        assert_eq!(other["state"], "unreachable");
        assert_eq!(other["manage"]["has_token"], true);
        assert_clean(&overview.to_string(), tag);
    }
}

#[tokio::test]
async fn a_node_shows_its_entries_with_the_secrets_hidden() {
    for (tag, nodes) in [("nodes-detail-new", true), ("nodes-detail-old", false)] {
        let server = start(tag, nodes).await;
        // The pair has two entries under one id.
        let partner = json_of(&server, "/api/v1/nodes/partner").await;
        let entries = partner["entries"].as_array().unwrap();
        assert_eq!(entries.len(), 2, "{tag}");
        let relations: Vec<&str> = entries
            .iter()
            .map(|e| e["row"]["relation"].as_str().unwrap())
            .collect();
        assert!(relations.contains(&"upstream") && relations.contains(&"downstream"));
        // The entry as written: the secrets are placeholders, the rest is there.
        let origin = json_of(&server, "/api/v1/nodes/origin").await;
        let entry = &origin["entries"][0]["entry"];
        assert_eq!(entry["relation"], "upstream");
        assert_eq!(entry["url"], "http://127.0.0.1:1");
        assert_eq!(entry["key"], "***");
        assert_eq!(entry["previous_key"], "***");
        assert_eq!(entry["srt_passphrase"], "***");
        assert_eq!(entry["manage"]["token"], "***");
        let managed = json_of(&server, "/api/v1/nodes/other").await;
        assert_eq!(managed["entries"][0]["entry"]["token"], "***");
        assert_eq!(managed["entries"][0]["entry"]["relation"], "managed");
        for id in ["origin", "partner", "edge", "a", "b", "other"] {
            let text = server.get(&format!("/api/v1/nodes/{id}")).await.text;
            assert_clean(&text, &format!("{tag} /nodes/{id}"));
        }
        // An unknown id.
        let missing = server.get("/api/v1/nodes/nobody").await;
        assert_eq!(missing.status, StatusCode::NOT_FOUND);
        assert_eq!(missing.json()["error"]["code"], "node_not_found");
    }
}

#[tokio::test]
async fn no_answer_of_the_nodes_api_carries_a_secret() {
    for (tag, nodes) in [("nodes-leak-new", true), ("nodes-leak-old", false)] {
        let server = start(tag, nodes).await;
        // Reads.
        let mut scanned = vec![server.get("/api/v1/nodes").await.text];
        // The previews of the conversion and the tests, with placeholders and with the
        // values themselves in the candidate (the answer must not echo them).
        scanned.push(
            server
                .call_json(
                    Method::POST,
                    "/api/v1/nodes/convert?preview=1",
                    None,
                    &json!({}),
                )
                .await
                .text,
        );
        for (relation, id, node) in [
            (
                "downstream",
                "edge",
                json!({ "id": "edge", "key": "***", "previous_key": "***" }),
            ),
            (
                "upstream",
                "origin",
                json!({ "id": "origin", "url": "http://127.0.0.1:1", "allow_plaintext": true,
                        "peer": "hub", "key": "***" }),
            ),
            (
                "managed",
                "other",
                json!({ "id": "other", "url": "http://127.0.0.1:8", "token": "***" }),
            ),
        ] {
            let reply = server
                .call_json(
                    Method::POST,
                    "/api/v1/nodes/test",
                    None,
                    &json!({ "relation": relation, "id": id, "node": node }),
                )
                .await;
            assert_eq!(
                reply.status,
                StatusCode::OK,
                "{tag} {relation}: {}",
                reply.text
            );
            scanned.push(reply.text);
        }
        for text in &scanned {
            assert_clean(text, tag);
        }
        // The same through a write and a rotation.
        let convert = server
            .call_json(
                Method::POST,
                "/api/v1/nodes/convert",
                Some(&server.revision()),
                &json!({}),
            )
            .await;
        if nodes {
            assert_eq!(convert.status, StatusCode::CONFLICT, "{}", convert.text);
        } else {
            assert_eq!(convert.status, StatusCode::OK, "{}", convert.text);
        }
        assert_clean(&convert.text, tag);
        let rotate = server
            .call_json(
                Method::POST,
                "/api/v1/nodes/partner/rotate?relation=downstream",
                None,
                &json!({}),
            )
            .await;
        assert_eq!(rotate.status, StatusCode::OK, "{tag}: {}", rotate.text);
        assert_clean(&rotate.text, tag);
        assert_clean(&server.get("/api/v1/nodes").await.text, tag);
        assert_clean(&server.get("/api/v1/nodes/edge").await.text, tag);
    }
}

#[tokio::test]
async fn an_observer_reads_the_list_and_sees_no_token() {
    let (observer, observer_hash) = gammity_api::auth::new_api_token().unwrap();
    let mut doc: Value = serde_json::from_str(&config(true)).unwrap();
    doc["api_tokens"][1]["token_hash"] = observer_hash.into();
    let mut server = Server::start("nodes-observer", &doc.to_string()).await;
    server.auto_auth = true;
    let bearer = format!("Bearer {observer}");
    let as_observer = |method: Method, uri: &'static str| {
        let (server, bearer) = (&server, bearer.clone());
        async move {
            server
                .call(method, uri, "127.0.0.1", &[("authorization", &bearer)])
                .await
        }
    };
    for uri in [
        "/api/v1/nodes",
        "/api/v1/nodes/origin",
        "/api/v1/nodes/other",
    ] {
        let reply = as_observer(Method::GET, uri).await;
        assert_eq!(reply.status, StatusCode::OK, "{uri}: {}", reply.text);
        assert_clean(&reply.text, uri);
        assert!(!reply.text.contains(&observer));
    }
    let list = as_observer(Method::GET, "/api/v1/nodes").await.json()["data"].clone();
    assert_eq!(find(&list, "managed:other")["manage"]["has_token"], true);
    assert!(
        find(&list, "managed:other")["manage"]
            .get("token")
            .is_none()
    );
    // Everything that writes or tests is for admins.
    for uri in [
        "/api/v1/nodes/convert",
        "/api/v1/nodes/convert?preview=1",
        "/api/v1/nodes/test",
        "/api/v1/nodes/edge/rotate",
    ] {
        let reply = as_observer(Method::POST, uri).await;
        assert_eq!(reply.status, StatusCode::FORBIDDEN, "{uri}");
    }
}

/// The identity of a row that a conversion must not change.
fn identity(overview: &Value) -> Vec<Value> {
    let mut rows: Vec<Value> = overview["nodes"]
        .as_array()
        .unwrap()
        .iter()
        .map(|n| {
            json!({
                "id": n["id"], "relation": n["relation"], "name": n["name"], "address": n["address"],
                "roles": n["roles"], "zone": n["zone"], "manage": n["manage"],
            })
        })
        .collect();
    rows.sort_by_key(Value::to_string);
    rows
}

#[tokio::test]
async fn the_conversion_previews_then_writes_one_version_and_keeps_every_row() {
    let server = start("nodes-convert", false).await;
    let before = json_of(&server, "/api/v1/nodes").await;
    assert_eq!(before["legacy"]["upstreams"], 2);

    // A preview writes nothing and says what changes, with the secrets hidden.
    let revision = server.revision();
    let preview = server
        .call_json(
            Method::POST,
            "/api/v1/nodes/convert?preview=1",
            None,
            &json!({}),
        )
        .await;
    assert_eq!(preview.status, StatusCode::OK, "{}", preview.text);
    let data = &preview.json()["data"];
    assert_eq!(data["preview"], true);
    assert_eq!(data["lossless"], true);
    assert_eq!(data["moved"]["upstreams"], 2);
    assert_eq!(data["moved"]["downstreams"], 2);
    assert_eq!(data["moved"]["neighbors"], 2);
    assert_eq!(data["moved"]["managed"], 1);
    assert!(!data["changes"].as_array().unwrap().is_empty());
    assert_clean(&preview.text, "the preview");
    assert_eq!(server.revision(), revision);

    // A write needs the revision.
    let no_revision = server
        .call_json(Method::POST, "/api/v1/nodes/convert", None, &json!({}))
        .await;
    assert_eq!(no_revision.status.as_u16(), 428, "{}", no_revision.text);
    assert_eq!(server.revision(), revision);

    // The write is one config version and the answer carries the plan.
    let written = server
        .call_json(
            Method::POST,
            "/api/v1/nodes/convert",
            Some(&revision),
            &json!({}),
        )
        .await;
    assert_eq!(written.status, StatusCode::OK, "{}", written.text);
    let body = written.json();
    assert_eq!(body["data"]["preview"], false);
    assert_eq!(body["data"]["moved"]["upstreams"], 2);
    assert!(body["revision"].is_string());
    assert_ne!(server.revision(), revision);
    assert_clean(&written.text, "the conversion");

    // The rows are the same servers, now written as nodes, and nothing is left to convert.
    let after = json_of(&server, "/api/v1/nodes").await;
    assert_eq!(identity(&before), identity(&after));
    assert!(
        after["nodes"]
            .as_array()
            .unwrap()
            .iter()
            .all(|n| n["spelling"] == "nodes")
    );
    assert_eq!(after["legacy"]["peers"], 0);
    assert_eq!(after["legacy"]["upstreams"], 0);
    assert_eq!(after["legacy"]["cluster_nodes"], 0);
    assert_eq!(after["legacy"]["servers"], 0);
    let on_disk: Value =
        serde_json::from_str(&std::fs::read_to_string(&server.path).unwrap()).unwrap();
    assert_eq!(on_disk["nodes"].as_array().unwrap().len(), 7);
    assert!(on_disk["link"].get("peers").is_none());
    // The secrets are still in the file, as they were written.
    assert_eq!(on_disk["nodes"][0]["key"], UP_KEY);

    let again = server
        .call_json(
            Method::POST,
            "/api/v1/nodes/convert",
            Some(&server.revision()),
            &json!({}),
        )
        .await;
    assert_eq!(again.status, StatusCode::CONFLICT, "{}", again.text);
    assert_eq!(again.json()["error"]["code"], "nothing_to_convert");
    let preview = server
        .call_json(
            Method::POST,
            "/api/v1/nodes/convert?preview=1",
            None,
            &json!({}),
        )
        .await;
    assert_eq!(preview.json()["data"]["changes"], json!([]));
}

#[tokio::test]
async fn a_stale_revision_is_refused_by_the_conversion() {
    let server = start("nodes-convert-stale", false).await;
    let stale = server
        .call_json(
            Method::POST,
            "/api/v1/nodes/convert",
            Some("0000000000000000"),
            &json!({}),
        )
        .await;
    assert_eq!(stale.status, StatusCode::CONFLICT, "{}", stale.text);
    assert_eq!(stale.json()["error"]["code"], "revision_conflict");
}

#[tokio::test]
async fn a_test_takes_a_hidden_secret_from_the_stored_entry() {
    for (tag, nodes) in [("nodes-test-new", true), ("nodes-test-old", false)] {
        let server = start(tag, nodes).await;
        let test = |relation: &'static str, node: Value| {
            let server = &server;
            async move {
                server
                    .call_json(
                        Method::POST,
                        "/api/v1/nodes/test",
                        None,
                        &json!({ "relation": relation, "id": node["id"], "node": node }),
                    )
                    .await
            }
        };
        // A peer entry with its key shown as ***: the stored key is used.
        let reply = test("downstream", json!({ "id": "edge", "key": "***" })).await;
        assert_eq!(reply.status, StatusCode::OK, "{tag}: {}", reply.text);
        assert_eq!(reply.json()["data"]["ok"], true, "{tag}: {}", reply.text);
        // A hidden secret of an entry that is not stored cannot be filled in.
        let reply = test("downstream", json!({ "id": "stranger", "key": "***" })).await;
        assert_eq!(
            reply.status,
            StatusCode::UNPROCESSABLE_ENTITY,
            "{tag}: {}",
            reply.text
        );
        // Nothing answers at the other server: the test fails, with a reason.
        let reply = test(
            "managed",
            json!({ "id": "other", "url": "http://127.0.0.1:8", "token": "***" }),
        )
        .await;
        assert_eq!(reply.status, StatusCode::OK, "{tag}: {}", reply.text);
        assert_eq!(reply.json()["data"]["ok"], false);
        // A neighbor is checked by the cluster.
        let reply = test("neighbor", json!({ "id": "b" })).await;
        assert_eq!(reply.status, StatusCode::BAD_REQUEST);
    }
}

#[tokio::test]
async fn a_rotation_names_the_key_when_an_id_has_two() {
    let server = start("nodes-rotate", true).await;
    let rotate = |uri: &'static str| {
        let server = &server;
        async move { server.call_json(Method::POST, uri, None, &json!({})).await }
    };
    assert_eq!(
        rotate("/api/v1/nodes/nobody/rotate").await.status,
        StatusCode::NOT_FOUND
    );
    // The pair: which key?
    let ambiguous = rotate("/api/v1/nodes/partner/rotate").await;
    assert_eq!(
        ambiguous.status,
        StatusCode::BAD_REQUEST,
        "{}",
        ambiguous.text
    );
    // A neighbor has no link key.
    assert_eq!(
        rotate("/api/v1/nodes/b/rotate").await.status,
        StatusCode::BAD_REQUEST
    );
    assert_eq!(
        rotate("/api/v1/nodes/edge/rotate?relation=upstream")
            .await
            .status,
        StatusCode::BAD_REQUEST
    );
    // A rotation that is under way already is refused (the edge peer has a previous key).
    let busy = rotate("/api/v1/nodes/edge/rotate").await;
    assert_eq!(busy.status, StatusCode::CONFLICT, "{}", busy.text);
    assert_eq!(busy.json()["error"]["code"], "rotation_refused");
    // The pair, with the relation named: the key moves to `previous_key` and the answer says
    // it is rotating.
    let done = rotate("/api/v1/nodes/partner/rotate?relation=downstream").await;
    assert_eq!(done.status, StatusCode::OK, "{}", done.text);
    assert_eq!(done.json()["data"]["relation"], "downstream");
    assert_eq!(done.json()["data"]["rotating"], true);
    let detail = json_of(&server, "/api/v1/nodes/partner").await;
    let peer = detail["entries"]
        .as_array()
        .unwrap()
        .iter()
        .find(|e| e["row"]["relation"] == "downstream")
        .unwrap();
    assert_eq!(peer["entry"]["previous_key"], "***");
    let list = json_of(&server, "/api/v1/nodes").await;
    assert_eq!(find(&list, "downstream:partner")["live"]["usable"], true);
}

async fn next_json(
    ws: &mut tokio_tungstenite::WebSocketStream<
        tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>,
    >,
    kind: &str,
) -> Value {
    let wait = async {
        loop {
            match ws.next().await {
                Some(Ok(Message::Text(text))) => {
                    let value: Value = serde_json::from_str(text.as_str()).unwrap();
                    if value["type"] == kind {
                        return value;
                    }
                }
                Some(Ok(_)) => {}
                other => panic!("the socket ended while waiting for {kind}: {other:?}"),
            }
        }
    };
    tokio::time::timeout(Duration::from_secs(8), wait)
        .await
        .unwrap_or_else(|_| panic!("no {kind} within 8 s"))
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_topic_sends_a_snapshot_and_then_updates() {
    let server = start("nodes-topic", false).await;
    let mut request = format!("ws://{}/api/v1/ws", server.addr)
        .into_client_request()
        .unwrap();
    request
        .headers_mut()
        .insert("authorization", test_auth::BEARER.parse().unwrap());
    let (mut ws, _) = tokio_tungstenite::connect_async(request).await.unwrap();
    next_json(&mut ws, "hello").await;
    ws.send(Message::text(
        json!({ "type": "subscribe", "topics": ["nodes"] }).to_string(),
    ))
    .await
    .unwrap();
    let snapshot = next_json(&mut ws, "nodes.snapshot").await;
    let mut keys = row_keys(&snapshot);
    keys.sort();
    let mut want: Vec<String> = ROWS.iter().map(|s| (*s).to_owned()).collect();
    want.sort();
    assert_eq!(keys, want);
    assert_eq!(snapshot["legacy"]["servers"], 1);
    assert_clean(&snapshot.to_string(), "the nodes snapshot");

    // A change of the list arrives as an update: the older spelling is converted.
    let written = server
        .call_json(
            Method::POST,
            "/api/v1/nodes/convert",
            Some(&server.revision()),
            &json!({}),
        )
        .await;
    assert_eq!(written.status, StatusCode::OK, "{}", written.text);
    // (An update may come first for another reason: the managed server just was asked.)
    let mut update = next_json(&mut ws, "nodes.update").await;
    for _ in 0..5 {
        if update["legacy"]["servers"] == 0 {
            break;
        }
        assert_clean(&update.to_string(), "an early nodes update");
        update = next_json(&mut ws, "nodes.update").await;
    }
    assert_eq!(update["legacy"]["servers"], 0, "{update}");
    assert!(
        update["nodes"]
            .as_array()
            .unwrap()
            .iter()
            .all(|n| n["spelling"] == "nodes"),
        "{update}"
    );
    assert_clean(&update.to_string(), "the nodes update");

    // After an unsubscribe nothing more is sent, and a new subscription starts with a snapshot.
    ws.send(Message::text(
        json!({ "type": "unsubscribe", "topics": ["nodes"] }).to_string(),
    ))
    .await
    .unwrap();
    ws.send(Message::text(
        json!({ "type": "subscribe", "topics": ["nodes"] }).to_string(),
    ))
    .await
    .unwrap();
    let again = next_json(&mut ws, "nodes.snapshot").await;
    assert_eq!(again["legacy"]["servers"], 0);
}
