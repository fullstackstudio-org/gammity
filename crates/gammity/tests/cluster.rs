//! Cluster foundation (task 15.1) end to end: real `gammity run` processes on loopback that
//! find, authenticate and watch each other (see `support/cluster.rs` for the harness).

#![allow(clippy::unwrap_used, clippy::expect_used)]

mod support;

use std::process::Command;
use std::time::Duration;

use gammity_api::cluster::auth::{SigningKeys, new_nonce, now_ms};
use serde_json::json;
use support::cluster::{Options, SECRET, TestCluster, get};

/// A cheap argon2id hash (tests only).
const HASH: &str = "$argon2id$v=19$m=19456,t=2,p=1$d0ZwXkR2fwK3m8bHB6UJxg$DxdZ98jucdLps3iiwYEbI8dfqu3rYpg/94DrKVP2D5M";

/// Signing headers of a `GET path` from node `node` with `secret`, and the nonce.
fn signed(secret: &str, node: &str, path: &str) -> (Vec<(String, String)>, String) {
    let keys = SigningKeys::new(secret.as_bytes(), None);
    let nonce = new_nonce().unwrap();
    let h = keys.sign_request(node, "GET", path, b"", now_ms(), &nonce);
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
    assert_eq!(n1["status"]["protocol"], "1.0");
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
    assert_eq!(
        get(n0.cluster_addr(), path, &as_refs(&wrong))
            .unwrap()
            .status,
        401
    );
    let (stranger, _) = signed(SECRET, "intruder", path);
    assert_eq!(
        get(n0.cluster_addr(), path, &as_refs(&stranger))
            .unwrap()
            .status,
        401
    );

    let (good, nonce) = signed(SECRET, "n1", path);
    let r = get(n0.cluster_addr(), path, &as_refs(&good)).unwrap();
    assert_eq!(r.status, 200, "{}", r.body);
    assert_eq!(r.json()["node"], "n0");
    assert_eq!(r.header("x-gammity-node"), Some("n0"));
    let keys = SigningKeys::new(SECRET.as_bytes(), None);
    assert!(keys.verify_response(
        "n0",
        &nonce,
        200,
        r.body.as_bytes(),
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
