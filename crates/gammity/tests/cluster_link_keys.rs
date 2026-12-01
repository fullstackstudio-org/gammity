//! The key ring of the cluster on the link (task 15.4), in process: the other nodes sign
//! `/link/v1/` with keys derived from the cluster secret and are answered on `cluster`
//! listeners only; a `link.peers` id is refused there, a node id is refused on a listener
//! with only the `link` role, both secrets work during a rotation, and a server without the
//! secret (or with a cluster signature) gets nothing.

#![allow(clippy::unwrap_used, clippy::expect_used)]

mod common;

use axum::http::{Method, StatusCode};
use common::{Server, fixture};
use gammity_api::link::LinkListener;
use gammity_api::peer::auth::{
    CLUSTER, LINK, NODE_HEADER, NONCE_HEADER, RequestFacts, SIGNATURE_HEADER, Secrets, SigningKeys,
    TIMESTAMP_HEADER, body_hash, new_nonce, now_ms,
};
use serde_json::Value;

/// Test values only.
const SECRET: &str = "new-cluster-secret-0123456789abcdef-01";
const OLD_SECRET: &str = "old-cluster-secret-0123456789abcdef-01";
const OUTSIDER: &str = "other-cluster-secret-0123456789abcdef";
const EDGE_KEY: &str = "edge-link-key-0123456789abcdef-0123456789";

/// The config with `extra` more on-demand streams (`od000`, ...), all offered to `edge`.
fn config_with(extra: usize) -> String {
    let more: String = (0..extra)
        .map(|i| {
            format!(
                r#", {{ "id": "od{i:03}", "on_demand": {{ "idle_timeout_s": 5 }},
                     "inputs": [{{ "type": "file", "id": "f", "path": "{}" }}],
                     "outputs": [ {{ "type": "link", "id": "link" }} ] }}"#,
                fixture("h264_aac_spts.ts")
            )
        })
        .collect();
    format!(
        r#"{{ "version": 1,
          "http": {{ "listeners": [ {{ "bind": "127.0.0.1:0" }},
                                   {{ "bind": "127.0.0.1:1", "roles": ["cluster"] }} ] }},
          "cluster": {{ "id": "a", "secret": "{SECRET}", "previous_secret": "{OLD_SECRET}",
            "allow_plaintext": true,
            "nodes": [ {{ "id": "a", "url": "http://127.0.0.1:1" }},
                       {{ "id": "b", "url": "http://127.0.0.1:2" }} ] }},
          "link": {{ "id": "origin", "peers": [ {{ "id": "edge", "key": "{EDGE_KEY}" }} ] }},
          "streams": [
            {{ "id": "ch1", "inputs": [{{ "type": "file", "id": "f", "path": "{}" }}],
               "outputs": [ {{ "type": "link", "id": "link", "peers": ["edge"] }} ] }},
            {{ "id": "inner", "inputs": [{{ "type": "file", "id": "f", "path": "{}" }}] }}
            {more}
          ] }}"#,
        fixture("h264_aac_spts.ts"),
        fixture("h264_aac_spts.ts"),
    )
}

/// The link keys a node of a cluster with `secret` signs with.
fn node_keys(secret: &str) -> SigningKeys {
    gammity_api::cluster::link_keys::derive(Secrets {
        current: secret.as_bytes(),
        previous: None,
        next: None,
    })
}

/// The signing headers of a GET of `path` by `sender` to `audience`.
fn signed(keys: &SigningKeys, sender: &str, audience: &str, path: &str) -> Vec<(String, String)> {
    let nonce = new_nonce().unwrap();
    let h = keys.sign_request(
        sender,
        &RequestFacts {
            method: "GET",
            path_and_query: path,
            body_hash: &body_hash(b""),
            audience,
            range: "",
            if_none_match: "",
        },
        now_ms(),
        &nonce,
    );
    vec![
        (NODE_HEADER.to_owned(), h.node),
        (TIMESTAMP_HEADER.to_owned(), h.timestamp),
        (NONCE_HEADER.to_owned(), h.nonce),
        (SIGNATURE_HEADER.to_owned(), h.signature),
    ]
}

struct Rig {
    server: Server,
    link_only: axum::Router,
    cluster_only: axum::Router,
    both: axum::Router,
}

impl Rig {
    async fn start(tag: &str) -> Self {
        Self::start_with(tag, 0).await
    }

    async fn start_with(tag: &str, extra: usize) -> Self {
        let server = Server::start(tag, &config_with(extra)).await;
        let cluster = server.store.config().cluster.clone().unwrap();
        let service = gammity_api::cluster::ClusterService::new(&server.store, &cluster).unwrap();
        server.api.set_cluster(service);
        let router = |listener| gammity_api::link::peer_router_for(server.api.clone(), listener);
        let link_only = router(LinkListener::LINK);
        let cluster_only = router(LinkListener::CLUSTER);
        let both = router(LinkListener {
            link: true,
            cluster: true,
        });
        Self {
            server,
            link_only,
            cluster_only,
            both,
        }
    }

    async fn get(
        &self,
        app: &axum::Router,
        path: &str,
        headers: &[(String, String)],
    ) -> common::Reply {
        let headers: Vec<(&str, &str)> = headers
            .iter()
            .map(|(k, v)| (k.as_str(), v.as_str()))
            .collect();
        self.server
            .call_to(app, Method::GET, path, "127.0.0.1", &headers)
            .await
    }

    /// The status of a GET of `path` signed by `sender` with `keys` to `audience`.
    async fn status(
        &self,
        app: &axum::Router,
        keys: &SigningKeys,
        sender: &str,
        audience: &str,
        path: &str,
    ) -> StatusCode {
        self.get(app, path, &signed(keys, sender, audience, path))
            .await
            .status
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn nodes_are_answered_on_cluster_listeners_and_peers_on_link_listeners() {
    let rig = Rig::start("cluster-link-keys").await;
    let node = node_keys(SECRET);
    let edge = SigningKeys::single(LINK, EDGE_KEY.as_bytes());
    let hello = "/link/v1/hello";

    // A node on a cluster listener: answered, signed to this node's id.
    assert_eq!(
        rig.status(&rig.cluster_only, &node, "b", "a", hello).await,
        StatusCode::OK
    );
    let r = rig
        .get(&rig.cluster_only, hello, &signed(&node, "b", "a", hello))
        .await;
    let body: Value = r.json();
    assert_eq!(body["id"], "a", "{body}");
    assert_eq!(
        body["share"].as_array().unwrap().len(),
        6,
        "every share: {body}"
    );
    // The same node on a listener with only the link role: refused like an unknown peer.
    assert_eq!(
        rig.status(&rig.link_only, &node, "b", "a", hello).await,
        StatusCode::UNAUTHORIZED
    );
    assert_eq!(
        rig.status(&rig.link_only, &node, "b", "origin", hello)
            .await,
        StatusCode::UNAUTHORIZED
    );
    // A link peer on the link listener: answered; on the cluster listener: refused.
    assert_eq!(
        rig.status(&rig.link_only, &edge, "edge", "origin", hello)
            .await,
        StatusCode::OK
    );
    assert_eq!(
        rig.status(&rig.cluster_only, &edge, "edge", "origin", hello)
            .await,
        StatusCode::UNAUTHORIZED
    );
    assert_eq!(
        rig.status(&rig.cluster_only, &edge, "edge", "a", hello)
            .await,
        StatusCode::UNAUTHORIZED
    );
    // A listener with both roles answers both, each with its own audience.
    assert_eq!(
        rig.status(&rig.both, &node, "b", "a", hello).await,
        StatusCode::OK
    );
    assert_eq!(
        rig.status(&rig.both, &edge, "edge", "origin", hello).await,
        StatusCode::OK
    );
    // A node is not a peer under the link id, a peer not a node under the node id.
    assert_eq!(
        rig.status(&rig.both, &edge, "edge", "a", hello).await,
        StatusCode::UNAUTHORIZED
    );
    // This node's own id is no sender.
    assert_eq!(
        rig.status(&rig.cluster_only, &node, "a", "a", hello).await,
        StatusCode::UNAUTHORIZED
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_node_sees_every_stream_and_an_outsider_nothing() {
    let rig = Rig::start("cluster-link-grant").await;
    let node = node_keys(SECRET);
    // `ch1` is offered to `edge` only and `inner` has no link output: a node sees both.
    for id in ["ch1", "inner"] {
        let path = format!("/link/v1/streams/{id}");
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
        loop {
            let s = rig.status(&rig.cluster_only, &node, "b", "a", &path).await;
            if s == StatusCode::OK {
                break;
            }
            assert!(std::time::Instant::now() < deadline, "{id}: {s}");
            tokio::time::sleep(std::time::Duration::from_millis(200)).await;
        }
    }
    // The descriptor of a node pull names the stage this node runs the stream as.
    let path = "/link/v1/streams/inner";
    let d: Value = rig
        .get(&rig.cluster_only, path, &signed(&node, "b", "a", path))
        .await
        .json();
    assert_eq!(d["state"]["stage"], "local", "{d}");
    // The edge peer sees `ch1` only.
    let edge = SigningKeys::single(LINK, EDGE_KEY.as_bytes());
    assert_eq!(
        rig.status(
            &rig.link_only,
            &edge,
            "edge",
            "origin",
            "/link/v1/streams/inner"
        )
        .await,
        StatusCode::NOT_FOUND
    );
    // A server with another secret, the raw cluster secret and a cluster signature: nothing.
    let hello = "/link/v1/hello";
    for keys in [
        node_keys(OUTSIDER),
        SigningKeys::single(LINK, SECRET.as_bytes()),
        SigningKeys::single(CLUSTER, SECRET.as_bytes()),
    ] {
        assert_eq!(
            rig.status(&rig.cluster_only, &keys, "b", "a", hello).await,
            StatusCode::UNAUTHORIZED
        );
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn both_secrets_work_during_a_rotation() {
    let rig = Rig::start("cluster-link-rotation").await;
    let hello = "/link/v1/hello";
    // This node runs with the new secret and still accepts the previous one.
    for secret in [SECRET, OLD_SECRET] {
        assert_eq!(
            rig.status(&rig.cluster_only, &node_keys(secret), "b", "a", hello)
                .await,
            StatusCode::OK,
            "signed with one of the two secrets"
        );
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_node_is_not_rate_limited_when_it_reads_many_descriptors() {
    // 120 streams a node relays at once: every descriptor in one burst, no 429 (a peer of
    // the link gets one after its burst of 40).
    let rig = Rig::start_with("cluster-link-burst", 120).await;
    let node = node_keys(SECRET);
    let edge = SigningKeys::single(LINK, EDGE_KEY.as_bytes());
    // The tick knows the streams first.
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    while rig
        .status(&rig.cluster_only, &node, "b", "a", "/link/v1/streams/od119")
        .await
        != StatusCode::OK
    {
        assert!(
            std::time::Instant::now() < deadline,
            "od119 never described"
        );
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    }
    for round in 0..2 {
        for i in 0..120 {
            let path = format!("/link/v1/streams/od{i:03}");
            let s = rig.status(&rig.cluster_only, &node, "b", "a", &path).await;
            assert_eq!(s, StatusCode::OK, "round {round}, stream {i}");
        }
    }
    let mut limited = false;
    for i in 0..120 {
        let path = format!("/link/v1/streams/od{i:03}");
        if rig
            .status(&rig.link_only, &edge, "edge", "origin", &path)
            .await
            == StatusCode::TOO_MANY_REQUESTS
        {
            limited = true;
            break;
        }
    }
    assert!(limited, "a link peer still has its rate limit");
}
