//! The `gammity` input over the link (AD-72, task 15L.4), with real processes on loopback and
//! no `cluster` section: a subscriber pulls a stream of a publisher, follows a change of its
//! descriptor, fails over between two upstreams without flapping back, falls back to a
//! backup input when its key is wrong, refuses a loop and starts an on-demand stream by its
//! first pull.

#![allow(clippy::unwrap_used, clippy::expect_used)]

mod support;

use std::time::Duration;

use serde_json::{Value, json};
use support::link::{
    KEY_A, KEY_B, KEY_C, LinkNode, LinkRig, Ports, WRONG_KEY, file_input, peer, upstream,
    wait_until,
};

const SECS_20: Duration = Duration::from_secs(20);

/// A publisher: `ch1` (and optionally more streams) offered to the peer `b` with its key.
fn publisher(rig: &LinkRig, name: &str, ports: Ports, key: &str, streams: Value) -> LinkNode {
    LinkNode::start(
        rig.root(),
        name,
        ports,
        json!({ "peers": [peer("b", key)] }),
        streams,
    )
}

fn offered(name: &str) -> Value {
    json!({
        "id": "ch1", "name": name,
        "inputs": [file_input("main")],
        "outputs": [{ "type": "link", "id": "link" }]
    })
}

#[test]
fn a_subscriber_pulls_a_stream_and_follows_a_change_of_its_descriptor() {
    let rig = LinkRig::new("pull");
    let (pa, pb) = (Ports::new(), Ports::new());
    let a = publisher(&rig, "a", pa, KEY_A, json!([offered("Channel A")]));
    let b = LinkNode::start(
        rig.root(),
        "b",
        pb,
        json!({ "upstreams": [upstream("a", pa, "b", KEY_A)] }),
        json!([{ "id": "ch1", "inputs": [{ "type": "gammity", "id": "main", "from": ["a"] }] }]),
    );
    wait_until("B on air", SECS_20, || b.on_air("ch1"));
    wait_until("the upstream is up", SECS_20, || {
        b.upstream("a")["state"] == "up"
    });
    // B's input shows where the stream comes from.
    wait_until("the input runs", SECS_20, || {
        b.input("ch1", "main")["state"] == "running"
    });
    let input = b.input("ch1", "main");
    assert_eq!(input["provider"], "a", "{input}");
    assert_eq!(input["transport"], "http");
    assert!(input["bytes"].as_u64().unwrap() > 0, "{input}");
    // The stream is clean: the only continuity errors are the join (the PAT and PMT a new
    // reader gets first are out of sequence), and none follow.
    std::thread::sleep(Duration::from_secs(2));
    let row = b.row("ch1");
    let joined = row["cc_errors"].as_u64().unwrap();
    assert!(joined <= 4, "{row}");
    std::thread::sleep(Duration::from_secs(4));
    let row = b.row("ch1");
    assert_eq!(row["cc_errors"], joined, "no errors after the join: {row}");
    assert_eq!(row["active_input"]["id"], "main");
    // A sees B's pull as a peer session, not a viewer.
    let link = a.link();
    assert_eq!(link["sessions"][0]["peer"], "b", "{link}");
    assert_eq!(link["sessions"][0]["stream"], "ch1");
    // B knows the descriptor of the stream.
    let up = b.upstream("a");
    assert_eq!(up["streams"][0]["id"], "ch1", "{up}");
    assert_eq!(up["streams"][0]["name"], "Channel A", "{up}");
    assert_eq!(up["streams"][0]["on_air"], true);
    let generation = up["streams"][0]["generation"].as_u64().unwrap();

    // A renames the stream: B follows within a few seconds, without restarting the pull.
    let reconnects = b.input("ch1", "main")["reconnects"].as_u64().unwrap();
    a.edit(|c| c["streams"][0]["name"] = json!("Renamed on A"));
    let took = wait_until("B sees the new name", Duration::from_secs(10), || {
        b.upstream("a")["streams"][0]["name"] == "Renamed on A"
    });
    assert!(took < Duration::from_secs(6), "followed in {took:?}");
    let after = b.upstream("a");
    assert!(after["streams"][0]["generation"].as_u64().unwrap() > generation);
    assert_eq!(b.input("ch1", "main")["reconnects"], reconnects);
    assert!(b.on_air("ch1"));
}

#[test]
fn the_subscriber_fails_over_between_two_upstreams_and_does_not_flap_back() {
    let rig = LinkRig::new("failover");
    let (pa, pc, pb) = (Ports::new(), Ports::new(), Ports::new());
    let mut a = publisher(&rig, "a", pa, KEY_A, json!([offered("A")]));
    let b = LinkNode::start(
        rig.root(),
        "b",
        pb,
        json!({ "upstreams": [
            upstream("a", pa, "b", KEY_A),
            upstream("c", pc, "b", KEY_C),
        ] }),
        json!([{ "id": "ch1", "inputs": [
            { "type": "gammity", "id": "main", "from": ["a", "c"], "timeout_s": 3 }
        ] }]),
    );
    wait_until("B pulls from A", SECS_20, || {
        let i = b.input("ch1", "main");
        i["state"] == "running" && i["provider"] == "a"
    });
    wait_until("B on air", SECS_20, || b.on_air("ch1"));
    // C starts only now: with both up from the start, a loaded machine can bring C's
    // descriptor to B first, and B rightly stays with the provider it started on.
    let c = publisher(&rig, "c", pc, KEY_C, json!([offered("C")]));
    wait_until("B knows both providers", SECS_20, || {
        b.input("ch1", "main")["providers"]
            .as_array()
            .is_some_and(|p| p.len() == 2 && p.iter().all(|p| p["state"] == "ready"))
    });
    assert_eq!(b.input("ch1", "main")["provider"], "a");

    // A dies: B moves to C within timeout_s + 2 s.
    a.kill();
    let took = wait_until("B moves to C", Duration::from_secs(10), || {
        let i = b.input("ch1", "main");
        i["state"] == "running" && i["provider"] == "c"
    });
    assert!(took < Duration::from_secs(5), "failover took {took:?}");
    wait_until("B on air again", SECS_20, || b.on_air("ch1"));

    // A comes back: B stays with C while C works.
    a.start_again();
    wait_until("A is up again", SECS_20, || {
        b.upstream("a")["state"] == "up"
    });
    std::thread::sleep(Duration::from_secs(6));
    let i = b.input("ch1", "main");
    assert_eq!(i["provider"], "c", "no flapping back: {i}");
    assert_eq!(i["state"], "running");
    // The input knows both providers (A is ready again, C is the one in use).
    let states: Vec<&str> = i["providers"]
        .as_array()
        .unwrap()
        .iter()
        .map(|p| p["state"].as_str().unwrap())
        .collect();
    assert_eq!(states, vec!["ready", "ready"], "{i}");
    drop(c);
}

#[test]
fn a_wrong_key_is_unauthorized_and_the_stream_falls_back_to_a_backup_input() {
    let rig = LinkRig::new("wrongkey");
    let (pa, pb) = (Ports::new(), Ports::new());
    let _a = publisher(&rig, "a", pa, KEY_A, json!([offered("A")]));
    let b = LinkNode::start(
        rig.root(),
        "b",
        pb,
        json!({ "upstreams": [upstream("a", pa, "b", WRONG_KEY)] }),
        json!([{ "id": "ch1", "inputs": [
            { "type": "gammity", "id": "main", "from": ["a"] },
            file_input("backup")
        ] }]),
    );
    wait_until("the upstream is unauthorized", SECS_20, || {
        b.upstream("a")["state"] == "unauthorized"
    });
    let up = b.upstream("a");
    assert!(
        up["error"].as_str().unwrap().contains("check the key"),
        "{up}"
    );
    // The backup input carries the stream.
    wait_until("the backup is on air", SECS_20, || {
        b.on_air("ch1") && b.row("ch1")["active_input"]["id"] == "backup"
    });
    let i = b.input("ch1", "main");
    assert_eq!(i["providers"][0]["state"], "unauthorized", "{i}");
    // The key is not in anything the API shows.
    let shown = b.link().to_string();
    assert!(!shown.contains(WRONG_KEY) && !shown.contains(KEY_A));
    // The key is fixed (the file is read again): the main input takes over.
    b.edit(|c| c["link"]["upstreams"][0]["key"] = json!(KEY_A));
    wait_until("the upstream comes up", Duration::from_secs(60), || {
        b.upstream("a")["state"] == "up"
    });
}

#[test]
fn a_loop_is_refused_with_link_loop() {
    let rig = LinkRig::new("loop");
    let (pa, pb) = (Ports::new(), Ports::new());
    // A has the real source and, by mistake, a backup input that pulls the same stream back
    // from B, which pulls it from A.
    let a = LinkNode::start(
        rig.root(),
        "a",
        pa,
        json!({ "peers": [peer("b", KEY_A)],
                "upstreams": [upstream("b", pb, "a", KEY_B)] }),
        json!([{ "id": "ch1", "outputs": [{ "type": "link", "id": "link" }],
                 "inputs": [
                     file_input("main"),
                     { "type": "gammity", "id": "back", "from": ["b"] }
                 ] }]),
    );
    let b = LinkNode::start(
        rig.root(),
        "b",
        pb,
        json!({ "peers": [peer("a", KEY_B)],
                "upstreams": [upstream("a", pa, "b", KEY_A)] }),
        json!([{ "id": "ch1", "outputs": [{ "type": "link", "id": "link" }],
                 "inputs": [{ "type": "gammity", "id": "main", "from": ["a"] }] }]),
    );
    wait_until("B on air through A", SECS_20, || b.on_air("ch1"));
    // B's copy went through A and B, and A recognises its own id in it.
    wait_until("A refuses the loop", SECS_20, || {
        a.input("ch1", "back")["providers"][0]["state"] == "loop"
    });
    let back = a.input("ch1", "back");
    assert_ne!(back["state"], "running", "{back}");
    if back["state"] == "failed" {
        assert!(
            back["reason"].as_str().unwrap().starts_with("link_loop"),
            "{back}"
        );
    }
    // A's own stream is not disturbed, and B never pulled anything from A through the loop.
    assert!(a.on_air("ch1"));
    assert_eq!(a.row("ch1")["active_input"]["id"], "main");
    let descriptor_via = b.upstream("a")["streams"][0]["via"].clone();
    assert_eq!(
        descriptor_via.as_array().unwrap().len(),
        1,
        "{descriptor_via}"
    );
}

#[test]
fn an_on_demand_stream_starts_with_the_first_pull() {
    let rig = LinkRig::new("ondemand");
    let (pa, pb) = (Ports::new(), Ports::new());
    let a = publisher(
        &rig,
        "a",
        pa,
        KEY_A,
        json!([{ "id": "od", "on_demand": { "idle_timeout_s": 2 },
                 "inputs": [file_input("main")],
                 "outputs": [{ "type": "link", "id": "link" }] }]),
    );
    // Nobody pulls: it is off air.
    std::thread::sleep(Duration::from_secs(1));
    assert!(!a.on_air("od"));
    let b = LinkNode::start(
        rig.root(),
        "b",
        pb,
        json!({ "upstreams": [upstream("a", pa, "b", KEY_A)] }),
        json!([{ "id": "od", "inputs": [{ "type": "gammity", "id": "main", "from": ["a"] }] }]),
    );
    wait_until("B on air", SECS_20, || b.on_air("od"));
    assert!(a.on_air("od"), "the first pull started it");
    assert_eq!(b.input("od", "main")["provider"], "a");
}
