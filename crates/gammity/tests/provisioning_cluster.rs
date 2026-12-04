//! Provisioning in a two-node cluster that shares `streams`, `hooks` and `provisioning` (task
//! R2-9 of the hooks plan): only the controller runs the schedule and asks the hook; the
//! streams it applies reach the member through the shared config. "Run now" works on the
//! node that is asked. Real `gammity run` processes on loopback (`support/cluster.rs`).

#![allow(clippy::unwrap_used, clippy::expect_used)]

mod support;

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

fn streams(c: &TestCluster, i: usize) -> Vec<String> {
    api(c, i, "/api/v1/config")["data"]["config"]["streams"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|s| s["id"].as_str().map(str::to_owned))
        .collect()
}

fn provisioning(c: &TestCluster, i: usize) -> Value {
    api(c, i, "/api/v1/provisioning")["data"].clone()
}

/// A `source.discover` hook that always lists two channels and counts its calls.
fn hook() -> (u16, Arc<AtomicUsize>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let calls = Arc::new(AtomicUsize::new(0));
    let counter = Arc::clone(&calls);
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut stream) = stream else { continue };
            let _ = stream.set_read_timeout(Some(Duration::from_secs(5)));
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
            let input = |key: &str| {
                json!([{ "type": "http", "id": "main",
                    "url": format!("http://127.0.0.1:9/{key}") }])
            };
            let body = json!({ "complete": true, "channels": [
                { "key": "news", "name": "Example News", "inputs": input("news") },
                { "key": "sport", "name": "Example Sport", "inputs": input("sport") }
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
fn only_the_controller_asks_and_the_member_gets_the_streams() {
    let (port, calls) = hook();
    let shared = json!({
        "hooks": { "endpoints": [{
            "type": "source_discover", "id": "channels",
            "url": format!("http://127.0.0.1:{port}/discover"),
            "allowed_hosts": ["127.0.0.1"]
        }] },
        "provisioning": { "sources": [{
            "type": "discover", "id": "prov", "hook": "channels", "template": "tpl",
            "id_prefix": "p-", "apply": "auto"
        }] },
        "streams": [{ "id": "tpl", "enabled": false, "inputs": [] }]
    });
    let options = Options {
        cluster_extra: (0..2)
            .map(|i| {
                (
                    i,
                    json!({ "sync": { "share": ["streams", "hooks", "provisioning"] } }),
                )
            })
            .collect(),
        extra: (0..2).map(|i| (i, shared.clone())).collect(),
        ..Options::default()
    };
    // n0 is the only controller candidate of two nodes.
    let c = TestCluster::start("provisioning", 2, &options);
    c.wait_until("n0 is the controller", Duration::from_secs(20), |c| {
        api(c, 0, "/api/v1/cluster/controller")["data"]["self"] == true
    });

    // The controller asks and applies; the streams reach the member.
    c.wait_until("the member has the streams", Duration::from_secs(30), |c| {
        let ids = streams(c, 1);
        ids.contains(&"p-news".to_owned()) && ids.contains(&"p-sport".to_owned())
    });
    // Give a second fetch time to happen, then check there was none.
    std::thread::sleep(Duration::from_secs(3));
    assert_eq!(calls.load(Ordering::SeqCst), 1);

    let ctrl = provisioning(&c, 0);
    assert_eq!(ctrl["schedules"], true, "{ctrl}");
    assert!(ctrl["sources"][0]["last_run"].is_object(), "{ctrl}");
    let member = provisioning(&c, 1);
    assert_eq!(member["schedules"], false, "{member}");
    assert!(member["sources"][0].get("last_run").is_none(), "{member}");
    assert!(member["sources"][0].get("next_run").is_none(), "{member}");
    // The member holds the streams through the shared config: nothing is pending there.
    assert_eq!(member["sources"][0]["managed"], 2, "{member}");

    // "Run now" works on the node that is asked; the proposal stays empty.
    let r = send(
        c.nodes[1].api(),
        "POST",
        "/api/v1/provisioning/prov/run",
        Some(&json!({})),
        &[],
    )
    .unwrap();
    assert_eq!(r.status, 200, "{}", r.body);
    assert_eq!(calls.load(Ordering::SeqCst), 2);
    let pending = &r.json()["data"]["pending"];
    assert_eq!(pending["add"], 0, "{}", r.body);
    assert_eq!(streams(&c, 1).len(), 3);
}
