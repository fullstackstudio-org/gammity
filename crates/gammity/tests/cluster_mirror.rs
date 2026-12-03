//! Mirror rules in a cluster (task 15.5), with three real processes on loopback, a `cluster`
//! section and **no `link` section** on any of them: n0 and n1 are origins (group
//! `origins`), n2 is the edge (group `edges`). One mirror rule, entered on the controller and
//! shared through it (`link.mirrors` travels, nothing else does), makes the edge derive the
//! streams of both origins. The edge serves HLS for a stream that exists only on the
//! origins, the pull starts at the first request, killing the origin that provides the
//! stream moves the edge to the other one, and a stream added on an origin is playable on the
//! edge within 5 s. The origins ignore the rule: a node outside its scope derives nothing.

#![allow(clippy::unwrap_used, clippy::expect_used)]

mod support;

use std::collections::BTreeSet;
use std::time::{Duration, Instant};

use serde_json::{Value, json};
use support::cluster::{Options, TestCluster, get, send};
use support::link::fixture;

const SECS_30: Duration = Duration::from_secs(30);

fn looping(id: &str) -> Value {
    json!({ "type": "file", "id": id, "path": fixture("h264_aac_spts.ts"), "loop": true })
}

fn offered(id: &str, name: &str) -> Value {
    json!({ "id": id, "name": name, "category": "tv", "inputs": [looping("main")] })
}

fn data(c: &TestCluster, i: usize, path: &str) -> Value {
    get(c.nodes[i].api(), path, &[])
        .map(|r| r.json()["data"].clone())
        .unwrap_or(Value::Null)
}

fn row(c: &TestCluster, i: usize, stream: &str) -> Value {
    data(c, i, "/api/v1/streams")
        .as_array()
        .and_then(|rows| rows.iter().find(|r| r["id"] == stream).cloned())
        .unwrap_or(Value::Null)
}

/// The derived `gammity` input of `stream` on node `i`.
fn input(c: &TestCluster, i: usize, stream: &str) -> Value {
    data(c, i, "/api/v1/link")["inputs"]
        .as_array()
        .and_then(|a| {
            a.iter()
                .find(|x| x["stream"] == stream && x["input"] == "link")
                .cloned()
        })
        .unwrap_or(Value::Null)
}

/// Whether node `i` answers an HLS playlist with segments for `stream` (asking keeps an
/// on-demand stream running).
fn playable(c: &TestCluster, i: usize, stream: &str) -> bool {
    get(
        c.nodes[i].api(),
        &format!("/hls/{stream}/index.m3u8"),
        &[("Accept", "*/*")],
    )
    .is_some_and(|r| r.status == 200 && r.body.contains("#EXTINF"))
}

/// The ids of the origins' sessions of node `i` that are pulls of `stream` by `peer`.
fn pulls(c: &TestCluster, i: usize, stream: &str, peer: &str) -> usize {
    data(c, i, "/api/v1/link")["sessions"]
        .as_array()
        .map_or(0, |s| {
            s.iter()
                .filter(|x| x["stream"] == stream && x["peer"] == peer)
                .count()
        })
}

fn controller(c: &TestCluster, i: usize) -> Value {
    get(c.nodes[i].api(), "/api/v1/cluster/controller", &[])
        .map(|r| r.json()["data"].clone())
        .unwrap_or(Value::Null)
}

/// The controller every node agrees on (and that says so itself).
fn agreed(c: &TestCluster) -> Option<usize> {
    let ids: BTreeSet<String> = (0..c.nodes.len())
        .map(|i| controller(c, i)["id"].as_str().unwrap_or("").to_owned())
        .collect();
    if ids.len() != 1 {
        return None;
    }
    let index: usize = ids.into_iter().next()?.strip_prefix('n')?.parse().ok()?;
    (controller(c, index)["self"] == true).then_some(index)
}

/// Replaces the `link` section of node `i`'s config through the API.
fn put_link(c: &TestCluster, i: usize, link: &Value) {
    let r = until_ready(|| {
        let view = get(c.nodes[i].api(), "/api/v1/config", &[])
            .expect("the node answers")
            .json();
        let mut config = view["data"]["config"].clone();
        config["link"] = link.clone();
        config["revision"] = view["revision"].clone();
        send(
            c.nodes[i].api(),
            "PUT",
            "/api/v1/config",
            Some(&config),
            &[],
        )
        .unwrap()
    });
    assert_eq!(r.status, 200, "{}", r.body);
}

/// Sends a change again while the node answers `shared_not_ready` (a controller that just
/// took over; on a busy host that can last a few seconds), for at most 30 s.
fn until_ready(send: impl Fn() -> support::cluster::Reply) -> support::cluster::Reply {
    let started = Instant::now();
    loop {
        let r = send();
        let not_ready = r.status == 503 && r.json()["error"]["code"] == "shared_not_ready";
        if !not_ready || started.elapsed() > Duration::from_secs(30) {
            return r;
        }
        std::thread::sleep(Duration::from_millis(200));
    }
}

/// Adds a stream to node `i` through the API.
fn create_stream(c: &TestCluster, i: usize, stream: &Value) {
    let r = until_ready(|| {
        let view = get(c.nodes[i].api(), "/api/v1/config", &[])
            .expect("the node answers")
            .json();
        let revision = view["revision"].as_str().unwrap().to_owned();
        send(
            c.nodes[i].api(),
            "POST",
            "/api/v1/streams",
            Some(stream),
            &[("If-Match", revision.as_str())],
        )
        .unwrap()
    });
    assert_eq!(r.status, 200, "{}", r.body);
}

fn wait(c: &TestCluster, what: &str, timeout: Duration, f: impl Fn() -> bool) -> Duration {
    let started = Instant::now();
    while started.elapsed() < timeout {
        if f() {
            return started.elapsed();
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    panic!(
        "timed out waiting for {what}\n--- n2 link ---\n{}\n--- n2 log ---\n{}",
        data(c, 2, "/api/v1/link"),
        c.nodes[2].log()
    );
}

#[test]
fn an_edge_mirrors_the_streams_of_the_origins_through_one_shared_rule() {
    let groups = json!([
        { "id": "origins", "nodes": ["n0", "n1"] },
        { "id": "edges", "nodes": ["n2"] }
    ]);
    let options = Options {
        // `link.mirrors` is shared; the rule itself is entered on the controller below.
        cluster_extra: (0..3)
            .map(|i| {
                (
                    i,
                    json!({ "groups": groups, "sync": { "share": ["link.mirrors"] } }),
                )
            })
            .collect(),
        extra: vec![
            (
                0,
                json!({ "streams": [offered("ch1", "Channel One"), offered("only0", "Only on n0")] }),
            ),
            (
                1,
                json!({ "streams": [offered("ch1", "Channel One"), offered("only1", "Only on n1")] }),
            ),
        ],
        play: vec![2],
        ..Options::default()
    };
    let mut c = TestCluster::start("mirror", 3, &options);
    for node in &c.nodes {
        let config = std::fs::read_to_string(node.config_path()).unwrap();
        assert!(
            !config.contains("\"link\""),
            "no link section on {}",
            node.id
        );
    }
    c.wait_until("the nodes see each other", SECS_30, |c| c.all_see("up"));
    c.wait_until("a controller", SECS_30, |c| agreed(c).is_some());
    let ctrl = agreed(&c).unwrap();

    // One rule, entered on the controller; it scopes itself to the edge group.
    put_link(
        &c,
        ctrl,
        &json!({ "mirrors": [{
            "id": "mirror", "from": ["origins"], "nodes": ["edges"],
            "outputs": [{ "type": "hls", "id": "hls", "segment_s": 2 }],
            "on_demand": { "idle_timeout_s": 4 }
        }] }),
    );

    // The edge derives every stream the origins offer; ch1 once, with both providers.
    wait(&c, "n2 derives the streams of the origins", SECS_30, || {
        ["ch1", "only0", "only1"]
            .iter()
            .all(|s| !row(&c, 2, s).is_null())
    });
    let ch1 = row(&c, 2, "ch1");
    assert_eq!(ch1["origin"]["origin"], "link", "{ch1}");
    assert_eq!(ch1["origin"]["rule"], "mirror", "{ch1}");
    assert_eq!(ch1["origin"]["providers"], json!(["n0", "n1"]), "{ch1}");
    assert_eq!(ch1["name"], "Channel One", "metadata of the origin: {ch1}");
    assert_eq!(
        row(&c, 2, "only0")["origin"]["providers"],
        json!(["n0"]),
        "only one origin has it"
    );
    assert_eq!(
        row(&c, 2, "only1")["origin"]["providers"],
        json!(["n1"]),
        "only one origin has it"
    );
    // The rule reached every node (it is shared), but the origins are outside its scope:
    // they derive nothing, and a stream the other origin has is not theirs.
    // (A follower applies the shared change on its own tick: on a busy host it can come a
    // little after the edge derived from it.)
    for i in [0, 1] {
        wait(
            &c,
            &format!("the rule travelled to n{i}"),
            Duration::from_secs(30),
            || data(&c, i, "/api/v1/config")["config"]["link"]["mirrors"][0]["id"] == "mirror",
        );
    }
    assert!(row(&c, 0, "only1").is_null(), "n0 ignores the rule");
    assert!(row(&c, 1, "only0").is_null(), "n1 ignores the rule");

    // On demand: nothing is pulled before the first request.
    std::thread::sleep(Duration::from_secs(1));
    for i in [0, 1] {
        assert_eq!(pulls(&c, i, "ch1", "n2"), 0, "no pull before a viewer");
    }
    // The first request starts the pull; the edge serves HLS for a stream that exists
    // only on the origins.
    let started = Instant::now();
    wait(&c, "n2 serves HLS of ch1", SECS_30, || {
        playable(&c, 2, "ch1")
    });
    eprintln!("first HLS playlist of ch1 after {:?}", started.elapsed());
    let hop = input(&c, 2, "ch1");
    assert_eq!(hop["cluster_hop"], true, "{hop}");
    let provider = hop["provider"].as_str().unwrap().to_owned();
    assert!(provider == "n0" || provider == "n1", "{hop}");
    let (dead, other) = if provider == "n0" { (0, 1) } else { (1, 0) };
    assert_eq!(
        pulls(&c, dead, "ch1", "n2"),
        1,
        "the provider sees the pull"
    );

    // Killing the provider moves the edge to the other origin; the viewer keeps playing.
    c.stop(dead);
    let moved = wait(&c, "n2 moves to the other origin", SECS_30, || {
        let _ = playable(&c, 2, "ch1");
        let i = input(&c, 2, "ch1");
        i["state"] == "running" && i["provider"] == format!("n{other}")
    });
    eprintln!("moved to n{other} after {moved:?}");
    wait(&c, "n2 serves HLS after the move", SECS_30, || {
        playable(&c, 2, "ch1")
    });
    assert_eq!(
        pulls(&c, other, "ch1", "n2"),
        1,
        "the other origin serves it"
    );

    // A stream added on the surviving origin is playable on the edge within 5 s.
    create_stream(&c, other, &offered("added", "Added later"));
    let took = wait(
        &c,
        "n2 derives the new stream",
        Duration::from_secs(10),
        || !row(&c, 2, "added").is_null(),
    );
    assert!(took < Duration::from_secs(5), "followed in {took:?}");
    wait(&c, "n2 serves HLS of the new stream", SECS_30, || {
        playable(&c, 2, "added")
    });
    assert!(!row(&c, 2, "ch1").is_null());
}
