//! Mirror rules and the effective config over the link (AD-72 points 7 and 8, task 15L.5),
//! with real processes on loopback and no `cluster` section: an edge with one mirror rule
//! serves HLS for a stream that exists only on the origin, pulls it at the first request and
//! stops after the idle timeout, follows streams added and removed on the origin (removed
//! ones after a grace period), keeps its config file, `GET /config` and its saved versions
//! free of derived data, refuses edits of derived streams, and takes over the metadata the
//! origin has for a configured stream without restarting it.

#![allow(clippy::unwrap_used, clippy::expect_used)]

mod support;

use std::io::{Read, Write};
use std::net::{SocketAddr, TcpStream};
use std::path::Path;
use std::time::{Duration, Instant};

use serde_json::{Value, json};
use support::link::{KEY_A, LinkNode, LinkRig, Ports, file_input, peer, upstream, wait_until};

const SECS_20: Duration = Duration::from_secs(20);

/// A plain HTTP/1.1 request; the status and the body.
fn request(
    addr: SocketAddr,
    method: &str,
    path: &str,
    headers: &[(&str, &str)],
    body: &str,
) -> (u16, String) {
    let mut stream = TcpStream::connect_timeout(&addr, Duration::from_secs(2)).unwrap();
    stream
        .set_read_timeout(Some(Duration::from_secs(10)))
        .unwrap();
    let mut head = format!(
        "{method} {path} HTTP/1.1\r\nHost: 127.0.0.1\r\nConnection: close\r\nContent-Length: {}\r\n",
        body.len()
    );
    if !body.is_empty() {
        head.push_str("Content-Type: application/json\r\n");
    }
    for (n, v) in headers {
        head.push_str(&format!("{n}: {v}\r\n"));
    }
    if path.starts_with("/api/") && !support::test_auth::has_credentials(headers) {
        head.push_str(&format!(
            "Authorization: {}\r\n",
            support::test_auth::BEARER
        ));
    }
    head.push_str("\r\n");
    head.push_str(body);
    stream.write_all(head.as_bytes()).unwrap();
    let mut response = Vec::new();
    let _ = stream.read_to_end(&mut response);
    let text = String::from_utf8_lossy(&response).into_owned();
    let (head, body) = text.split_once("\r\n\r\n").unwrap_or((&text, ""));
    let status = head
        .lines()
        .next()
        .and_then(|l| l.split(' ').nth(1))
        .and_then(|s| s.parse().ok())
        .unwrap_or(0);
    (status, body.to_owned())
}

fn offered(id: &str, name: &str, category: &str) -> Value {
    json!({
        "id": id, "name": name, "category": category,
        "inputs": [file_input("main")],
        "outputs": [{ "type": "link", "id": "link" }]
    })
}

/// Every file below `dir` whose text contains `needle`.
fn files_containing(dir: &Path, needle: &str) -> Vec<String> {
    let mut found = Vec::new();
    let Ok(entries) = std::fs::read_dir(dir) else {
        return found;
    };
    for e in entries.flatten() {
        let path = e.path();
        if path.is_dir() {
            found.extend(files_containing(&path, needle));
        } else if let Ok(bytes) = std::fs::read(&path)
            && String::from_utf8_lossy(&bytes).contains(needle)
        {
            found.push(path.display().to_string());
        }
    }
    found
}

/// The HLS playlist of `stream` on `node` has a segment.
fn playable(node: &LinkNode, stream: &str) -> bool {
    let (status, body) = request(
        node.api(),
        "GET",
        &format!("/hls/{stream}/index.m3u8"),
        &[],
        "",
    );
    status == 200 && body.contains("#EXTINF")
}

#[test]
fn an_edge_with_one_mirror_rule_serves_streams_that_exist_only_on_the_origin() {
    let rig = LinkRig::new("mirror");
    let (pa, pb) = (Ports::new(), Ports::new());
    let a = LinkNode::start(
        rig.root(),
        "a",
        pa,
        json!({ "peers": [peer("b", KEY_A)] }),
        json!([
            offered("tvone", "Channel One", "tv"),
            offered("newsx", "News X", "news"),
            // Not offered: no link output, and outside the peer's grant.
            { "id": "private", "inputs": [file_input("main")] },
            // Offered for the configured stream of the edge.
            offered("feed", "Feed of A", "tv"),
        ]),
    );
    let b = LinkNode::start_with_roles(
        rig.root(),
        "b",
        pb,
        json!({
            "upstreams": [upstream("a", pa, "b", KEY_A)],
            "mirrors": [{
                "id": "tv", "from": ["a"],
                "include": { "categories": ["tv"] },
                "exclude": { "ids": ["feed"] },
                "outputs": [{ "type": "hls", "id": "hls", "segment_s": 2 }],
                "on_demand": { "idle_timeout_s": 4 }
            }]
        }),
        // A configured stream that pulls `feed` and leaves its name unset.
        json!([{ "id": "mine", "inputs": [
            { "type": "gammity", "id": "main", "from": ["a"], "stream": "feed" }
        ] }]),
        &json!(["api", "play"]),
    );

    // The rule derives exactly the tv streams of the catalogue, marked as derived.
    wait_until("B derives tvone", SECS_20, || !b.row("tvone").is_null());
    let row = b.row("tvone");
    assert_eq!(row["origin"]["origin"], "link", "{row}");
    assert_eq!(row["origin"]["rule"], "tv", "{row}");
    assert_eq!(row["origin"]["providers"], json!(["a"]), "{row}");
    assert_eq!(
        row["name"], "Channel One",
        "metadata of the upstream: {row}"
    );
    assert!(b.row("newsx").is_null(), "excluded by include");
    assert!(b.row("feed").is_null(), "excluded by exclude");
    assert!(b.row("private").is_null(), "not offered");
    let link = b.link();
    assert_eq!(link["mirrors"][0]["streams"], 1, "{link}");

    // The configured stream gets the metadata it leaves unset, marked as derived.
    wait_until("B mirrors the name of feed", SECS_20, || {
        b.row("mine")["name"] == "Feed of A"
    });
    let mine = b.row("mine");
    assert!(mine["origin"].is_null(), "{mine}");
    assert_eq!(mine["derived"][0]["kind"], "meta", "{mine}");

    // Nothing derived is in the file, in GET /config or in a saved version.
    let config = b.get("/api/v1/config").unwrap().json();
    assert!(!config.to_string().contains("tvone"), "{config}");
    assert!(!config.to_string().contains("Feed of A"), "{config}");
    assert!(
        !std::fs::read_to_string(b.config_path())
            .unwrap()
            .contains("tvone")
    );
    // GET /streams/{id} of a derived stream says where it comes from.
    let detail = b.data("/api/v1/streams/tvone");
    assert_eq!(detail["origin"]["rule"], "tv", "{detail}");

    // Derived streams cannot be edited or deleted.
    let revision = config["revision"].as_str().unwrap().to_owned();
    let (status, body) = request(
        b.api(),
        "DELETE",
        "/api/v1/streams/tvone",
        &[("if-match", &revision)],
        "",
    );
    assert_eq!(status, 409, "{body}");
    assert!(body.contains("derived_stream"), "{body}");
    let (status, body) = request(
        b.api(),
        "PATCH",
        "/api/v1/streams/tvone",
        &[("if-match", &revision)],
        r#"{ "name": "x" }"#,
    );
    assert_eq!(status, 409, "{body}");
    let (status, _) = request(
        b.api(),
        "POST",
        "/api/v1/streams/tvone/disable",
        &[("if-match", &revision)],
        "{}",
    );
    assert_eq!(status, 409);
    let (status, body) = request(
        b.api(),
        "POST",
        "/api/v1/bulk/streams",
        &[("if-match", &revision)],
        r#"{ "action": "disable", "ids": ["tvone"] }"#,
    );
    assert_eq!(status, 409, "{body}");
    assert!(body.contains("derived_stream"), "{body}");

    // On demand: nothing is pulled before the first request.
    std::thread::sleep(Duration::from_secs(1));
    assert!(
        a.link()["sessions"]
            .as_array()
            .unwrap()
            .iter()
            .all(|s| s["stream"] != "tvone"),
        "no pull before a viewer"
    );
    // The first request starts the pull; HLS comes within a few segments.
    let started = Instant::now();
    wait_until("B serves HLS of tvone", Duration::from_secs(30), || {
        playable(&b, "tvone")
    });
    let took = started.elapsed();
    let link = a.link();
    assert!(
        link["sessions"]
            .as_array()
            .unwrap()
            .iter()
            .any(|s| s["stream"] == "tvone" && s["peer"] == "b"),
        "A sees B's pull as a peer session: {link}"
    );
    eprintln!("first HLS playlist of tvone after {took:?}");
    // No viewer any more: the pull stops after the idle timeout.
    wait_until("the pull of tvone stops", Duration::from_secs(30), || {
        a.link()["sessions"]
            .as_array()
            .unwrap()
            .iter()
            .all(|s| s["stream"] != "tvone")
    });

    // A stream added on the origin appears on the edge within 5 s and is playable.
    let restarts = b.row("tvone")["restarts"].clone();
    a.edit(|c| {
        c["streams"]
            .as_array_mut()
            .unwrap()
            .push(offered("tvtwo", "Channel Two", "tv"));
    });
    let took = wait_until("B derives tvtwo", Duration::from_secs(10), || {
        !b.row("tvtwo").is_null()
    });
    assert!(took < Duration::from_secs(5), "followed in {took:?}");
    wait_until("B serves HLS of tvtwo", Duration::from_secs(30), || {
        playable(&b, "tvtwo")
    });
    // The other derived stream did not restart for it.
    assert_eq!(b.row("tvone")["restarts"], restarts);

    // A stream requested on the edge right after the origin has it: the first request does
    // not get a 404 (a miss reads the catalogue again before answering), whether or not the
    // watch already told the edge.
    a.edit(|c| {
        c["streams"]
            .as_array_mut()
            .unwrap()
            .push(offered("tvthree", "Channel Three", "tv"));
    });
    wait_until("A has tvthree", Duration::from_secs(10), || {
        !a.row("tvthree").is_null()
    });
    let (status, body) = request(b.api(), "GET", "/hls/tvthree/index.m3u8", &[], "");
    assert_ne!(status, 404, "{body}");

    // A renames a stream: the derived stream follows (metadata only).
    a.edit(|c| c["streams"][0]["name"] = json!("Channel One HD"));
    wait_until("B follows the new name", Duration::from_secs(10), || {
        b.row("tvone")["name"] == "Channel One HD"
    });

    // A stream removed upstream disappears after the grace period.
    a.edit(|c| {
        let streams = c["streams"].as_array_mut().unwrap();
        streams.retain(|s| s["id"] != "tvtwo");
    });
    let removed = Instant::now();
    wait_until("the removal reaches B", Duration::from_secs(10), || {
        b.upstream("a")["state"] == "up"
    });
    std::thread::sleep(Duration::from_secs(4));
    assert!(
        !b.row("tvtwo").is_null(),
        "still there inside the grace period"
    );
    wait_until("tvtwo is gone on B", SECS_20, || b.row("tvtwo").is_null());
    let gone = removed.elapsed();
    assert!(gone >= Duration::from_secs(9), "gone after {gone:?}");
    let (status, _) = request(b.api(), "GET", "/hls/tvtwo/index.m3u8", &[], "");
    assert_eq!(status, 404);

    // After all of that the file, every saved version and the audit log are still clean
    // (the session records name the streams viewers watched, which is right).
    assert!(b.data_dir().join("config-history").is_dir());
    for marker in ["tvone", "tvtwo", "Feed of A", "\"origin\""] {
        for dir in ["config-history", "audit"] {
            let found = files_containing(&b.data_dir().join(dir), marker);
            assert!(found.is_empty(), "{marker} in {found:?}");
        }
        assert!(
            !std::fs::read_to_string(b.config_path())
                .unwrap()
                .contains(marker),
            "{marker} in the config file"
        );
    }
}

#[test]
fn without_mirror_rules_and_upstreams_the_edge_derives_nothing() {
    let rig = LinkRig::new("mirror-none");
    let pb = Ports::new();
    let b = LinkNode::start(
        rig.root(),
        "b",
        pb,
        json!({}),
        json!([{ "id": "plain", "inputs": [file_input("main")] }]),
    );
    wait_until("on air", SECS_20, || b.on_air("plain"));
    let row = b.row("plain");
    assert!(row.get("origin").is_none(), "{row}");
    assert!(row.get("derived").is_none(), "{row}");
    let link = b.link();
    assert_eq!(link["mirrors"], json!([]));
    assert_eq!(link["derived_warnings"], json!([]));
}
