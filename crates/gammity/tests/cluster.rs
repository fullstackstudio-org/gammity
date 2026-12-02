//! Cluster foundation (task 15.1) end to end: real `gammity run` processes on loopback that
//! find, authenticate and watch each other (see `support/cluster.rs` for the harness).

#![allow(clippy::unwrap_used, clippy::expect_used)]

mod support;

use std::process::Command;
use std::time::Duration;

use gammity_api::peer::auth::{
    CLUSTER, RequestFacts, ResponseBody, ResponseFacts, SigningKeys, body_hash, new_nonce, now_ms,
};
use serde_json::json;
use support::cluster::{Options, SECRET, TestCluster, get};

/// A cheap argon2id hash (tests only).
const HASH: &str = "$argon2id$v=19$m=19456,t=2,p=1$d0ZwXkR2fwK3m8bHB6UJxg$DxdZ98jucdLps3iiwYEbI8dfqu3rYpg/94DrKVP2D5M";

/// Signing headers of a `GET path` from node `node` to node `n0` with `secret`, and the nonce.
fn signed(secret: &str, node: &str, path: &str) -> (Vec<(String, String)>, String) {
    signed_to(secret, node, "n0", path)
}

/// Signing headers of a `GET path` from node `node` to node `to` with `secret`, and the nonce.
fn signed_to(secret: &str, node: &str, to: &str, path: &str) -> (Vec<(String, String)>, String) {
    signed_with(
        &SigningKeys::single(CLUSTER, secret.as_bytes()),
        node,
        to,
        path,
    )
}

/// Signing headers of a `GET path` from `node` to `to` with `keys`, and the nonce.
fn signed_with(
    keys: &SigningKeys,
    node: &str,
    to: &str,
    path: &str,
) -> (Vec<(String, String)>, String) {
    let nonce = new_nonce().unwrap();
    let h = keys.sign_request(
        node,
        &RequestFacts {
            method: "GET",
            path_and_query: path,
            body_hash: &body_hash(b""),
            audience: to,
            range: "",
            if_none_match: "",
        },
        now_ms(),
        &nonce,
    );
    (
        vec![
            ("X-Gammity-Node".into(), h.node),
            ("X-Gammity-Timestamp".into(), h.timestamp),
            ("X-Gammity-Nonce".into(), h.nonce),
            ("X-Gammity-Signature".into(), h.signature),
        ],
        nonce,
    )
}

/// Sends `head` as it is and returns what arrives within 5 s (the answer must not wait for a
/// body that is never sent).
fn raw(addr: std::net::SocketAddr, head: &str) -> String {
    use std::io::{Read, Write};
    let mut s = std::net::TcpStream::connect(addr).unwrap();
    s.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
    s.write_all(head.as_bytes()).unwrap();
    let mut buf = [0u8; 4096];
    let n = s.read(&mut buf).unwrap_or(0);
    String::from_utf8_lossy(&buf[..n]).into_owned()
}

fn as_refs(headers: &[(String, String)]) -> Vec<(&str, &str)> {
    headers
        .iter()
        .map(|(n, v)| (n.as_str(), v.as_str()))
        .collect()
}

#[test]
fn three_nodes_see_each_other_within_three_seconds() {
    let cluster = TestCluster::start("see", 3, &Options::default());
    let took = cluster.wait_until("every node up everywhere", Duration::from_secs(3), |c| {
        c.all_see("up")
    });
    eprintln!("cluster converged in {took:?}");

    let view = cluster.nodes_view(0);
    let nodes = view.as_array().unwrap();
    assert_eq!(nodes.len(), 3);
    assert_eq!(nodes[0]["id"], "n0");
    assert_eq!(nodes[0]["self"], true);
    let n1 = &nodes[1];
    assert_eq!(n1["id"], "n1");
    assert!(n1["rtt_ms"].as_f64().is_some(), "{n1}");
    assert!(n1["clock_skew_ms"].as_i64().unwrap().abs() < 1000, "{n1}");
    assert_eq!(n1["status"]["node"], "n1");
    assert_eq!(n1["status"]["protocol"], "1.1");
    assert!(n1["status"]["capacity"]["cpu"].as_f64().unwrap() > 0.0);
    // The catalogue is fetched once its generation is known.
    cluster.wait_until("catalogue of n1 on n0", Duration::from_secs(3), |c| {
        c.nodes_view(0)[1]["catalogue_streams"].as_u64() == Some(0)
    });

    let overview = get(cluster.nodes[0].api(), "/api/v1/cluster", &[])
        .unwrap()
        .json();
    assert_eq!(overview["data"]["enabled"], true);
    assert_eq!(overview["data"]["node"], "n0");
    let one = get(cluster.nodes[0].api(), "/api/v1/cluster/nodes/n2", &[]).unwrap();
    assert_eq!(one.status, 200);
    assert_eq!(one.json()["data"]["state"], "up");
    assert_eq!(
        get(cluster.nodes[0].api(), "/api/v1/cluster/nodes/zz", &[])
            .unwrap()
            .status,
        404
    );

    // No secret anywhere in the answers or in the shown config.
    for path in ["/api/v1/cluster", "/api/v1/cluster/nodes", "/api/v1/config"] {
        let body = get(cluster.nodes[0].api(), path, &[]).unwrap().body;
        assert!(!body.contains(SECRET), "{path} leaks the secret");
    }

    let metrics = get(cluster.nodes[0].api(), "/metrics", &[]).unwrap().body;
    assert!(
        metrics.contains("gammity_cluster_node_up{node=\"n1\"} 1"),
        "{metrics}"
    );
    assert!(
        metrics.contains("gammity_cluster_rtt_seconds{node=\"n2\"}"),
        "{metrics}"
    );
    assert!(
        metrics.contains("gammity_cluster_clock_skew_seconds{node=\"n1\"}"),
        "{metrics}"
    );

    let out = Command::new(env!("CARGO_BIN_EXE_gammity"))
        .args(["cluster", "status", "-c"])
        .arg(cluster.nodes[0].config_path())
        .env("GAMMITY_TOKEN", support::test_auth::TOKEN)
        .output()
        .unwrap();
    let text = String::from_utf8_lossy(&out.stdout);
    assert!(
        out.status.success(),
        "{text}\n{}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(text.contains("n0 *") && text.contains("n2"), "{text}");

    for node in &cluster.nodes {
        assert!(!node.log().contains(SECRET), "{} logs the secret", node.id);
    }
}

#[test]
fn a_wrong_secret_is_unauthorized_both_ways() {
    let options = Options {
        secrets: vec![(2, "another-secret-of-the-third-node-xyz".to_owned())],
        ..Options::default()
    };
    let cluster = TestCluster::start("secret", 3, &options);
    cluster.wait_until(
        "the odd node is unauthorized",
        Duration::from_secs(5),
        |c| {
            c.state(0, 1).as_deref() == Some("up")
                && c.state(0, 2).as_deref() == Some("unauthorized")
                && c.state(1, 2).as_deref() == Some("unauthorized")
                && c.state(2, 0).as_deref() == Some("unauthorized")
        },
    );
    let n2 = &cluster.nodes_view(0)[2];
    assert!(n2["error"].as_str().unwrap().contains("signature"), "{n2}");
}

/// The documented three-step rotation on a running cluster, one node restart at a time:
/// after every single restart every node still sees every other node `up`, in both
/// directions of every pair.
#[test]
fn the_secret_rotates_without_losing_a_node() {
    const NEW: &str = "the-new-cluster-secret-after-rotation-0123";
    let mut cluster = TestCluster::start("rotate", 3, &Options::default());
    cluster.wait_until("all up on the old secret", Duration::from_secs(5), |c| {
        c.all_see("up")
    });
    let steps: [(&str, serde_json::Value, &[&str]); 3] = [
        // 1. Accept the new secret everywhere.
        ("accept the new secret", json!({ "next_secret": NEW }), &[]),
        // 2. Sign with it; the old one is still accepted.
        (
            "sign with the new secret",
            json!({ "secret": NEW, "previous_secret": SECRET }),
            &["next_secret"],
        ),
        // 3. Drop the old one.
        ("drop the old secret", json!({}), &["previous_secret"]),
    ];
    for (what, set, remove) in &steps {
        for i in 0..3 {
            cluster.edit_cluster(i, set, remove);
            cluster.restart(i);
            cluster.wait_until(
                &format!("{what}: all up after restarting n{i}"),
                Duration::from_secs(6),
                |c| c.all_see("up"),
            );
            // The other nodes' views of the restarted one may predate it: let a few polls
            // go by in both directions and look again.
            std::thread::sleep(Duration::from_millis(2500));
            cluster.wait_until(
                &format!("{what}: still all up after restarting n{i}"),
                Duration::from_millis(500),
                |c| c.all_see("up"),
            );
        }
    }
    // The old secret is now refused everywhere.
    let (old, _) = signed(SECRET, "n1", "/cluster/v1/status");
    let r = get(
        cluster.nodes[0].cluster_addr(),
        "/cluster/v1/status",
        &as_refs(&old),
    )
    .unwrap();
    assert_eq!(r.status, 401);
    for node in &cluster.nodes {
        let log = node.log();
        assert!(
            !log.contains(SECRET) && !log.contains(NEW),
            "{} logs a secret",
            node.id
        );
    }
}

/// Why the first step exists: a node that signs with a secret its peer does not accept yet is
/// `unauthorized` there, while the other direction works because every answer is signed with
/// the key that verified the request.
#[test]
fn signing_with_a_secret_the_peer_does_not_accept_is_unauthorized_one_way() {
    const NEW: &str = "the-new-cluster-secret-after-rotation-0123";
    let options = Options {
        cluster_extra: vec![(0, json!({ "secret": NEW, "previous_secret": SECRET }))],
        ..Options::default()
    };
    let cluster = TestCluster::start("oneway", 2, &options);
    // n0 signs with the new secret, which n1 refuses; n1 signs with the old one, which n0
    // still accepts and answers with.
    cluster.wait_until(
        "n0 sees n1 refusing, n1 sees n0 up",
        Duration::from_secs(6),
        |c| {
            c.state(0, 1).as_deref() == Some("unauthorized")
                && c.state(1, 0).as_deref() == Some("up")
        },
    );
}

#[test]
fn a_partition_gives_down_and_heals() {
    let cluster = TestCluster::start("partition", 3, &Options::default());
    cluster.wait_until("all up", Duration::from_secs(5), |c| c.all_see("up"));
    cluster.partition(&[2], &[0, 1]);
    cluster.wait_until("n2 cut off", Duration::from_secs(8), |c| {
        c.state(0, 2).as_deref() == Some("down")
            && c.state(1, 2).as_deref() == Some("down")
            && c.state(2, 0).as_deref() == Some("down")
            && c.state(2, 1).as_deref() == Some("down")
            && c.state(0, 1).as_deref() == Some("up")
    });
    cluster.heal();
    cluster.wait_until("healed", Duration::from_secs(5), |c| c.all_see("up"));
}

#[test]
fn cluster_routes_take_only_cluster_signatures_and_api_routes_never() {
    let options = Options {
        extra: vec![(
            0,
            json!({ "users": [ { "name": "admin", "role": "admin", "password_hash": HASH } ] }),
        )],
        ..Options::default()
    };
    let cluster = TestCluster::start("routes", 2, &options);
    let n0 = &cluster.nodes[0];
    let path = "/cluster/v1/status";

    // No signature, a wrong secret, a stranger and a replay: all refused.
    let r = get(n0.cluster_addr(), path, &[]).unwrap();
    assert_eq!(r.status, 401);
    assert_eq!(r.json()["error"]["code"], "unauthorized");
    let (wrong, _) = signed("not-the-cluster-secret-at-all-000", "n1", path);
    let wrong = get(n0.cluster_addr(), path, &as_refs(&wrong)).unwrap();
    assert_eq!(wrong.status, 401);
    let (stranger, _) = signed(SECRET, "intruder", path);
    let stranger = get(n0.cluster_addr(), path, &as_refs(&stranger)).unwrap();
    assert_eq!(stranger.status, 401);
    // An unknown node and a bad signature cannot be told apart.
    assert_eq!(stranger.body, wrong.body);
    // Signed by a real node for another node (n1 -> "n2"): useless at n0.
    let (elsewhere, _) = signed_to(SECRET, "n1", "n2", path);
    assert_eq!(
        get(n0.cluster_addr(), path, &as_refs(&elsewhere))
            .unwrap()
            .status,
        401
    );
    // A link signature made from the very same secret bytes is not a cluster signature.
    let (link, _) = signed_with(
        &SigningKeys::single(gammity_api::peer::auth::LINK, SECRET.as_bytes()),
        "n1",
        "n0",
        path,
    );
    assert_eq!(
        get(n0.cluster_addr(), path, &as_refs(&link))
            .unwrap()
            .status,
        401
    );
    // A large body is refused before it is read, signed or not.
    let r = raw(
        n0.cluster_addr(),
        "POST /cluster/v1/status HTTP/1.1\r\nHost: 127.0.0.1\r\nContent-Length: 100000000\r\n\r\n",
    );
    assert!(r.starts_with("HTTP/1.1 401"), "{r}");
    let (good, _) = signed(SECRET, "n1", path);
    let mut head = String::from(
        "GET /cluster/v1/status HTTP/1.1\r\nHost: 127.0.0.1\r\nContent-Length: 100000000\r\n",
    );
    for (n, v) in &good {
        head.push_str(&format!("{n}: {v}\r\n"));
    }
    head.push_str("\r\n");
    let r = raw(n0.cluster_addr(), &head);
    assert!(r.starts_with("HTTP/1.1 413"), "{r}");

    let (good, nonce) = signed(SECRET, "n1", path);
    let r = get(n0.cluster_addr(), path, &as_refs(&good)).unwrap();
    assert_eq!(r.status, 200, "{}", r.body);
    assert_eq!(r.json()["node"], "n0");
    assert_eq!(r.header("x-gammity-node"), Some("n0"));
    let keys = SigningKeys::single(CLUSTER, SECRET.as_bytes());
    assert!(keys.verify_response(
        &ResponseFacts {
            nonce: &nonce,
            status: 200,
            body: ResponseBody::Bytes(r.body.as_bytes()),
            responder: "n0",
            requester: "n1",
            etag: "",
            content_range: "",
        },
        r.header("x-gammity-signature").unwrap()
    ));
    let replay = get(n0.cluster_addr(), path, &as_refs(&good)).unwrap();
    assert_eq!(replay.status, 401);
    assert!(replay.body.contains("used before"), "{}", replay.body);

    // The cluster listener serves no API, the API listener no cluster routes, and a cluster
    // signature opens no API route.
    assert_eq!(
        get(n0.cluster_addr(), "/api/v1/cluster", &[])
            .unwrap()
            .status,
        404
    );
    let (good, _) = signed(SECRET, "n1", path);
    assert_ne!(get(n0.api(), path, &as_refs(&good)).unwrap().status, 200);
    let (good, _) = signed(SECRET, "n1", "/api/v1/config");
    let r = get(n0.api(), "/api/v1/config", &as_refs(&good)).unwrap();
    assert_eq!(r.status, 401, "{}", r.body);
}

#[test]
fn mutual_tls_between_nodes() {
    let options = Options {
        tls: true,
        ..Options::default()
    };
    let cluster = TestCluster::start("mtls", 3, &options);
    cluster.wait_until("every node up over mTLS", Duration::from_secs(5), |c| {
        c.all_see("up")
    });
    // Plain HTTP gets nowhere, and neither does a TLS client that trusts the CA but has no
    // certificate of its own.
    let r = get(cluster.nodes[0].cluster_addr(), "/cluster/v1/status", &[]);
    assert!(r.is_none_or(|r| r.status != 200));
    assert!(
        tls_without_client_cert(&cluster).is_err(),
        "a client without a certificate was served"
    );
    let log = cluster.nodes[0].log();
    assert!(
        log.contains("mtls=true") || log.contains("mtls: true"),
        "{log}"
    );
}

/// A node whose certificate chains to the cluster CA but does not name its node id cannot
/// speak as that node; its listener still answers the others.
#[test]
fn a_node_certificate_must_name_the_node_id() {
    let options = Options {
        tls: true,
        tls_without_id: Some(2),
        ..Options::default()
    };
    let cluster = TestCluster::start("mtls-id", 3, &options);
    cluster.wait_until("n2's requests are refused", Duration::from_secs(6), |c| {
        c.state(0, 1).as_deref() == Some("up")
            && c.state(0, 2).as_deref() == Some("up")
            && c.state(2, 0).as_deref() == Some("unauthorized")
            && c.state(2, 1).as_deref() == Some("unauthorized")
    });
}

/// A TLS request without a client certificate to node 0's cluster listener; `Ok` with the
/// answer when the server let it through.
fn tls_without_client_cert(cluster: &TestCluster) -> Result<String, String> {
    use std::io::{Read, Write};
    use std::sync::Arc;

    use rustls::pki_types::pem::PemObject;
    use rustls::pki_types::{CertificateDer, ServerName};

    let ca = cluster.root().join("tls/ca.pem");
    let mut roots = rustls::RootCertStore::empty();
    for cert in CertificateDer::pem_file_iter(&ca).unwrap() {
        roots.add(cert.unwrap()).unwrap();
    }
    let config = rustls::ClientConfig::builder_with_provider(Arc::new(
        rustls::crypto::ring::default_provider(),
    ))
    .with_safe_default_protocol_versions()
    .unwrap()
    .with_root_certificates(roots)
    .with_no_client_auth();
    let name = ServerName::try_from("127.0.0.1").unwrap();
    let conn = rustls::ClientConnection::new(Arc::new(config), name).map_err(|e| e.to_string())?;
    let tcp =
        std::net::TcpStream::connect(cluster.nodes[0].cluster_addr()).map_err(|e| e.to_string())?;
    tcp.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
    let mut tls = rustls::StreamOwned::new(conn, tcp);
    tls.write_all(
        b"GET /cluster/v1/status HTTP/1.1\r\nHost: 127.0.0.1\r\nConnection: close\r\n\r\n",
    )
    .map_err(|e| e.to_string())?;
    let mut out = Vec::new();
    tls.read_to_end(&mut out).map_err(|e| e.to_string())?;
    if out.is_empty() {
        return Err("closed".into());
    }
    Ok(String::from_utf8_lossy(&out).into_owned())
}
