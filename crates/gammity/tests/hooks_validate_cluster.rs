//! `config.validate` in a cluster that shares config (hooks plan, task 7): the controller asks
//! its validator before the shared gate, so a refused change of a shared part is stored on no
//! controller candidate and reaches no node. Real `gammity run` processes on loopback
//! (`support/cluster.rs`).

#![allow(clippy::unwrap_used, clippy::expect_used)]

mod support;

use std::collections::BTreeSet;
use std::io::{Read, Write};
use std::net::TcpListener;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use serde_json::{Value, json};
use support::cluster::{Options, TestCluster, get, send};

fn api(c: &TestCluster, i: usize, path: &str) -> Value {
    get(c.nodes[i].api(), path, &[])
        .map(|r| r.json())
        .unwrap_or(Value::Null)
}

fn controller(c: &TestCluster, i: usize) -> Value {
    api(c, i, "/api/v1/cluster/controller")["data"].clone()
}

fn agreed(c: &TestCluster, among: &[usize]) -> Option<usize> {
    let ids: BTreeSet<String> = among
        .iter()
        .map(|&i| controller(c, i)["id"].as_str().unwrap_or("").to_owned())
        .collect();
    if ids.len() != 1 {
        return None;
    }
    let id = ids.into_iter().next()?;
    let index: usize = id.strip_prefix('n')?.parse().ok()?;
    (among.contains(&index) && controller(c, index)["self"] == true).then_some(index)
}

fn shared(c: &TestCluster, i: usize) -> Value {
    api(c, i, "/api/v1/cluster/shared")["data"]["status"].clone()
}

fn streams(c: &TestCluster, i: usize) -> Vec<String> {
    api(c, i, "/api/v1/config")["data"]["config"]["streams"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|s| s["id"].as_str().map(str::to_owned))
        .collect()
}

fn in_sync(c: &TestCluster, ctrl: usize) -> bool {
    let committed = shared(c, ctrl)["committed"].clone();
    !committed.is_null() && (0..c.nodes.len()).all(|i| shared(c, i)["applied"] == committed)
}

/// A validator that refuses every change with one problem and counts its calls.
fn refusing_validator() -> (u16, Arc<AtomicUsize>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let calls = Arc::new(AtomicUsize::new(0));
    let counter = Arc::clone(&calls);
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut stream) = stream else { continue };
            let _ = stream.set_read_timeout(Some(Duration::from_secs(5)));
            // Read the head and the body (Content-Length).
            let mut buf = Vec::new();
            let mut chunk = [0u8; 8192];
            while let Ok(n) = stream.read(&mut chunk) {
                if n == 0 {
                    break;
                }
                buf.extend_from_slice(&chunk[..n]);
                let text = String::from_utf8_lossy(&buf).to_string();
                if let Some(end) = text.find("\r\n\r\n") {
                    let length = text[..end]
                        .lines()
                        .find_map(|l| {
                            let (k, v) = l.split_once(':')?;
                            k.eq_ignore_ascii_case("content-length")
                                .then(|| v.trim().parse::<usize>().ok())?
                        })
                        .unwrap_or(0);
                    if buf.len() >= end + 4 + length {
                        break;
                    }
                }
            }
            counter.fetch_add(1, Ordering::SeqCst);
            let body = json!({ "allow": false, "problems": [
                { "path": "streams", "message": "no new channels today" }
            ] })
            .to_string();
            let _ = write!(
                stream,
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
        }
    });
    (port, calls)
}

#[test]
fn a_refused_change_of_a_shared_part_is_stored_nowhere() {
    let (port, calls) = refusing_validator();
    let hooks = json!({ "hooks": { "endpoints": [{
        "type": "config_validate", "id": "policy",
        "url": format!("http://127.0.0.1:{port}/validate")
    }] } });
    let options = Options {
        cluster_extra: (0..3)
            .map(|i| (i, json!({ "sync": { "share": ["streams"] } })))
            .collect(),
        extra: (0..3).map(|i| (i, hooks.clone())).collect(),
        ..Options::default()
    };
    let c = TestCluster::start("hooks-validate", 3, &options);
    let all = [0, 1, 2];
    let ctrl = c.wait_for_value("a controller", Duration::from_secs(20), |c| agreed(c, &all));
    c.wait_until("in sync", Duration::from_secs(15), |c| in_sync(c, ctrl));
    let committed = shared(&c, ctrl)["committed"].clone();

    let rev = api(&c, ctrl, "/api/v1/config")["revision"]
        .as_str()
        .unwrap()
        .to_owned();
    let body = json!({
        "id": "refused",
        "inputs": [{ "type": "file", "id": "f", "path": "/nonexistent/refused.ts" }]
    });
    let r = send(
        c.nodes[ctrl].api(),
        "POST",
        "/api/v1/streams",
        Some(&body),
        &[("If-Match", rev.as_str())],
    )
    .unwrap();
    assert_eq!(r.status, 422, "{}", r.body);
    assert!(
        r.body.contains("hook policy: no new channels today"),
        "{}",
        r.body
    );
    assert_eq!(calls.load(Ordering::SeqCst), 1);

    // Give a stored revision time to travel, then check that none was made.
    std::thread::sleep(Duration::from_secs(3));
    for i in all {
        assert!(
            !streams(&c, i).contains(&"refused".to_owned()),
            "node {i} has the refused stream"
        );
        assert_eq!(
            shared(&c, i)["applied"],
            committed,
            "node {i} applied another shared revision"
        );
    }
    assert_eq!(shared(&c, ctrl)["committed"], committed);

    // Turning hook scripts on through the API: a clean refusal of the switch, before the
    // validator and the shared gate are asked.
    let view = api(&c, ctrl, "/api/v1/config");
    let rev = view["revision"].as_str().unwrap().to_owned();
    let mut doc = view["data"]["config"].clone();
    assert!(doc.is_object(), "{view}");
    doc["settings"]["hook_scripts"] = json!({ "enabled": true });
    let r = send(
        c.nodes[ctrl].api(),
        "PUT",
        "/api/v1/config",
        Some(&json!({ "config": doc })),
        &[("If-Match", rev.as_str())],
    )
    .unwrap();
    assert_eq!(r.status, 422, "{}", r.body);
    assert!(r.body.contains("settings.hook_scripts"), "{}", r.body);
    assert_eq!(calls.load(Ordering::SeqCst), 1);
    assert_eq!(shared(&c, ctrl)["committed"], committed);
}
