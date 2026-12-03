//! SRT as a transport of the gammity link (AD-72, task 15L.11), with real processes on
//! loopback and no `cluster` section: a subscriber pulls over SRT while HTTP stays the default
//! for the inputs that do not ask for it, an explicit `srt` is never silently HTTP, a provider
//! that dies is replaced by the next one, a removed peer loses its pull and is refused in the
//! handshake, and (on a Linux machine with a lossy loopback) the stream arrives clean.

#![allow(clippy::unwrap_used, clippy::expect_used)]

mod support;

use std::time::Duration;

use serde_json::{Value, json};
use support::cluster::{Options, TestCluster, free_port, get};
use support::link::{
    KEY_A, KEY_C, LinkNode, LinkRig, Ports, file_input, peer, upstream, wait_until,
};

const SECS_20: Duration = Duration::from_secs(20);

fn offered(id: &str, name: &str) -> Value {
    json!({
        "id": id, "name": name,
        "inputs": [file_input("main")],
        "outputs": [{ "type": "link", "id": "link" }]
    })
}

/// A publisher with an SRT listener on `srt`; the peer `b` signs with `key`.
fn publisher(
    rig: &LinkRig,
    name: &str,
    ports: Ports,
    srt: u16,
    key: &str,
    streams: Value,
) -> LinkNode {
    LinkNode::start(
        rig.root(),
        name,
        ports,
        json!({ "peers": [peer("b", key)], "srt_port": srt }),
        streams,
    )
}

fn gammity_input(id: &str, from: &[&str], extra: Value) -> Value {
    let mut input = json!({ "type": "gammity", "id": id, "from": from });
    if let Value::Object(extra) = extra {
        for (k, v) in extra {
            input[k] = v;
        }
    }
    input
}

/// Continuity errors of a stream row: the join of a new reader may count a few, none may
/// follow.
fn assert_clean(b: &LinkNode, stream: &str) {
    std::thread::sleep(Duration::from_secs(2));
    let joined = b.row(stream)["cc_errors"].as_u64().unwrap();
    assert!(joined <= 4, "{}", b.row(stream));
    std::thread::sleep(Duration::from_secs(5));
    let row = b.row(stream);
    assert_eq!(row["cc_errors"], joined, "no errors after the join: {row}");
}

#[test]
fn a_subscriber_pulls_over_srt_and_http_stays_the_default_elsewhere() {
    let rig = LinkRig::new("srt-pull");
    let (pa, pb) = (Ports::new(), Ports::new());
    let srt = free_port();
    let a = publisher(
        &rig,
        "a",
        pa,
        srt,
        KEY_A,
        json!([offered("ch1", "Over SRT"), offered("ch2", "Over HTTP")]),
    );
    let b = LinkNode::start(
        rig.root(),
        "b",
        pb,
        json!({ "upstreams": [upstream("a", pa, "b", KEY_A)] }),
        json!([
            { "id": "ch1", "inputs": [gammity_input("main", &["a"], json!({ "transport": "srt" }))] },
            { "id": "ch2", "inputs": [gammity_input("main", &["a"], json!({}))] }
        ]),
    );
    wait_until("both are on air", SECS_20, || {
        b.on_air("ch1") && b.on_air("ch2")
    });
    wait_until("both inputs run", SECS_20, || {
        b.input("ch1", "main")["state"] == "running" && b.input("ch2", "main")["state"] == "running"
    });
    // The input that asked for SRT pulls over it, at the latency the publisher offers; the
    // other one stays with HTTP-TS.
    let over_srt = b.input("ch1", "main");
    assert_eq!(over_srt["transport"], "srt", "{over_srt}");
    assert_eq!(over_srt["provider"], "a");
    assert_eq!(over_srt["srt"]["latency_ms"], 200, "{over_srt}");
    assert!(over_srt["bytes"].as_u64().unwrap() > 0, "{over_srt}");
    let over_http = b.input("ch2", "main");
    assert_eq!(over_http["transport"], "http", "{over_http}");
    assert!(over_http["srt"].is_null(), "{over_http}");
    assert_clean(&b, "ch1");
    assert_clean(&b, "ch2");
    assert_eq!(b.row("ch1")["active_input"]["id"], "main");

    // The publisher shows both pulls as peer sessions, the SRT one with its link statistics.
    let link = a.link();
    assert_eq!(link["srt"]["port"], srt, "{link}");
    assert_eq!(link["srt"]["listening"], true, "{link}");
    let sessions = link["sessions"].as_array().unwrap();
    let find = |stream: &str| {
        sessions
            .iter()
            .find(|s| s["stream"] == stream)
            .unwrap_or_else(|| panic!("no session for {stream}: {link}"))
    };
    assert_eq!(find("ch1")["transport"], "srt");
    assert_eq!(find("ch1")["peer"], "b");
    assert!(find("ch1")["srt"]["rtt_us"].is_u64(), "{link}");
    assert_eq!(find("ch2")["transport"], "http");
    assert!(find("ch2")["srt"].is_null());
    // The receiver shows its own statistics.
    wait_until(
        "the receiver measured the round trip",
        Duration::from_secs(5),
        || {
            b.input("ch1", "main")["srt"]["rtt_us"]
                .as_u64()
                .unwrap_or(0)
                > 0
        },
    );

    // Neither side shows a key, a passphrase or a stream id anywhere.
    for shown in [a.link().to_string(), b.link().to_string(), a.log(), b.log()] {
        assert!(!shown.contains(KEY_A), "the key leaked");
        assert!(!shown.contains("#!::"), "a stream id leaked");
    }
}

/// Without `link.srt_port` the publisher's listener runs on a port of its own; the
/// descriptor announces it and the subscriber pulls over SRT with no port configured anywhere.
#[test]
fn a_subscriber_pulls_over_the_announced_automatic_port() {
    let rig = LinkRig::new("srt-auto");
    let (pa, pb) = (Ports::new(), Ports::new());
    let a = LinkNode::start(
        rig.root(),
        "a",
        pa,
        json!({ "peers": [peer("b", KEY_A)] }),
        json!([offered("ch1", "Automatic port")]),
    );
    wait_until("the automatic listener is up", SECS_20, || {
        a.link()["srt"]["listening"] == true
    });
    let link = a.link();
    assert_eq!(link["srt"]["automatic"], true, "{link}");
    let port = link["srt"]["port"].as_u64().unwrap();
    assert!(port > 0, "{link}");
    let b = LinkNode::start(
        rig.root(),
        "b",
        pb,
        json!({ "upstreams": [upstream("a", pa, "b", KEY_A)] }),
        json!([{ "id": "ch1", "inputs": [gammity_input("main", &["a"], json!({ "transport": "srt" }))] }]),
    );
    wait_until("B pulls over SRT", SECS_20, || {
        let i = b.input("ch1", "main");
        i["state"] == "running" && i["transport"] == "srt"
    });
    wait_until("B on air", SECS_20, || b.on_air("ch1"));
    // The pull is a session on the publisher's automatic listener.
    let link = a.link();
    let session = &link["sessions"][0];
    assert_eq!(session["transport"], "srt", "{link}");
    assert_eq!(link["srt"]["port"], port, "the port did not move: {link}");
}

const SRT_PASS: &str = "link-srt-passphrase-01";

/// `srt: outputs`: a stream with an SRT output in listener mode (encrypted with the link SRT
/// passphrase) is pulled from that output; a stream without one is pulled over HTTP-TS although
/// the input asks for SRT.
#[test]
fn with_outputs_a_stream_is_pulled_from_its_own_srt_output_or_over_http() {
    let rig = LinkRig::new("srt-outputs");
    let (pa, pb) = (Ports::new(), Ports::new());
    let out = free_port();
    let mut with_output = offered("ch1", "Own SRT output");
    with_output["outputs"].as_array_mut().unwrap().push(json!({
        "type": "srt", "id": "srt", "mode": "listener", "port": out, "passphrase": SRT_PASS
    }));
    let a = LinkNode::start(
        rig.root(),
        "a",
        pa,
        json!({ "peers": [peer("b", KEY_A)], "srt": "outputs", "srt_passphrase": SRT_PASS }),
        json!([with_output, offered("ch2", "No SRT output")]),
    );
    let mut up = upstream("a", pa, "b", KEY_A);
    up["srt_passphrase"] = json!(SRT_PASS);
    let b = LinkNode::start(
        rig.root(),
        "b",
        pb,
        json!({ "upstreams": [up] }),
        json!([
            { "id": "ch1", "inputs": [gammity_input("main", &["a"], json!({ "transport": "srt" }))] },
            { "id": "ch2", "inputs": [gammity_input("main", &["a"], json!({ "transport": "srt" }))] }
        ]),
    );
    wait_until("both run", SECS_20, || {
        b.input("ch1", "main")["state"] == "running" && b.input("ch2", "main")["state"] == "running"
    });
    assert_eq!(b.input("ch1", "main")["transport"], "srt");
    assert_eq!(b.input("ch2", "main")["transport"], "http");
    wait_until("both on air", SECS_20, || {
        b.on_air("ch1") && b.on_air("ch2")
    });
    // No listener of the link runs; the passphrase shows nowhere.
    let link = a.link();
    assert!(link["srt"].is_null(), "{link}");
    assert_eq!(link["srt_mode"], "outputs");
    for shown in [a.link().to_string(), b.link().to_string(), a.log(), b.log()] {
        assert!(!shown.contains(SRT_PASS), "the passphrase leaked");
    }
}

/// `srt: auto` with a link SRT passphrase: a subscriber without it is told why it cannot pull
/// over SRT; with it the pull runs.
#[test]
fn the_link_passphrase_is_needed_on_the_automatic_listener() {
    let rig = LinkRig::new("srt-pass");
    let (pa, pb) = (Ports::new(), Ports::new());
    let a = LinkNode::start(
        rig.root(),
        "a",
        pa,
        json!({ "peers": [peer("b", KEY_A)], "srt_passphrase": SRT_PASS }),
        json!([offered("ch1", "Passphrase")]),
    );
    let b = LinkNode::start(
        rig.root(),
        "b",
        pb,
        json!({ "upstreams": [upstream("a", pa, "b", KEY_A)] }),
        json!([{ "id": "ch1", "inputs": [gammity_input("main", &["a"], json!({ "transport": "srt" }))] }]),
    );
    // The reason alternates with "waiting before trying again": the test looks at the
    // failures and at the fact that nothing arrived.
    wait_until(
        "the pull fails for want of the passphrase",
        Duration::from_secs(40),
        || {
            let i = b.input("ch1", "main");
            i["state"] == "failed" && i["reconnects"].as_u64().unwrap_or(0) >= 1
        },
    );
    assert_eq!(b.input("ch1", "main")["bytes"], 0);
    b.edit(|c| c["link"]["upstreams"][0]["srt_passphrase"] = json!(SRT_PASS));
    wait_until("B pulls over SRT", Duration::from_secs(60), || {
        let i = b.input("ch1", "main");
        i["state"] == "running" && i["transport"] == "srt"
    });
    assert_eq!(a.link()["sessions"][0]["transport"], "srt");
}

#[test]
fn an_explicit_srt_is_never_silently_http_and_the_listener_follows_the_config() {
    let rig = LinkRig::new("srt-explicit");
    let (pa, pb) = (Ports::new(), Ports::new());
    let srt = free_port();
    // The publisher has no SRT listener yet (`0` turns it off).
    let a = LinkNode::start(
        rig.root(),
        "a",
        pa,
        json!({ "peers": [peer("b", KEY_A)], "srt_port": 0 }),
        json!([offered("ch1", "A")]),
    );
    let b = LinkNode::start(
        rig.root(),
        "b",
        pb,
        json!({ "upstreams": [upstream("a", pa, "b", KEY_A)] }),
        json!([{ "id": "ch1", "inputs": [
            gammity_input("main", &["a"], json!({ "transport": "srt" })),
            file_input("backup")
        ] }]),
    );
    // The input fails (it shows the transport it was asked for, and keeps trying), and the
    // backup input carries the stream.
    wait_until("the input fails", SECS_20, || {
        let i = b.input("ch1", "main");
        i["state"] == "failed" && i["reconnects"].as_u64().unwrap_or(0) >= 1
    });
    assert_eq!(b.input("ch1", "main")["transport"], "srt");
    assert_eq!(b.input("ch1", "main")["bytes"], 0);
    wait_until("the backup is on air", SECS_20, || {
        b.on_air("ch1") && b.row("ch1")["active_input"]["id"] == "backup"
    });
    assert!(a.link()["srt"].is_null());
    assert!(
        a.link()["sessions"].as_array().unwrap().is_empty(),
        "nothing was pulled over HTTP either"
    );

    // The publisher gets a listener: the descriptor now offers SRT and the input takes over.
    a.edit(|c| c["link"]["srt_port"] = json!(srt));
    wait_until("the listener is up", SECS_20, || {
        a.link()["srt"]["listening"] == true
    });
    wait_until("the input pulls over SRT", Duration::from_secs(60), || {
        let i = b.input("ch1", "main");
        i["state"] == "running" && i["transport"] == "srt"
    });
    wait_until("the main input is the active one", SECS_20, || {
        b.row("ch1")["active_input"]["id"] == "main"
    });
    assert_eq!(a.link()["sessions"][0]["transport"], "srt");

    // Turning the listener off stops only the listener: the pull that is running is not cut
    // (as a changed descriptor never cuts an HTTP pull either), but no new caller gets in.
    a.edit(|c| c["link"]["srt_port"] = json!(0));
    wait_until("the listener is gone", SECS_20, || {
        a.link()["srt"].is_null()
    });
    std::thread::sleep(Duration::from_secs(3));
    let input = b.input("ch1", "main");
    assert_eq!(input["state"], "running", "{input}");
    assert_eq!(input["transport"], "srt");
}

#[test]
fn the_subscriber_fails_over_between_two_srt_upstreams_and_does_not_flap_back() {
    let rig = LinkRig::new("srt-failover");
    let (pa, pc, pb) = (Ports::new(), Ports::new(), Ports::new());
    let (sa, sc) = (free_port(), free_port());
    let a = publisher(&rig, "a", pa, sa, KEY_A, json!([offered("ch1", "A")]));
    let c = publisher(&rig, "c", pc, sc, KEY_C, json!([offered("ch1", "C")]));
    let b = LinkNode::start(
        rig.root(),
        "b",
        pb,
        json!({ "upstreams": [
            upstream("a", pa, "b", KEY_A),
            upstream("c", pc, "b", KEY_C),
        ] }),
        json!([{ "id": "ch1", "inputs": [
            gammity_input("main", &["a", "c"], json!({ "transport": "srt", "timeout_s": 3 }))
        ] }]),
    );
    // The first provider is the first one whose descriptor arrives: usually A, but a loaded
    // machine may deliver C's first. Either way the other one must take over.
    wait_until("B pulls over SRT", SECS_20, || {
        let i = b.input("ch1", "main");
        i["state"] == "running" && i["transport"] == "srt"
    });
    wait_until("B on air", SECS_20, || b.on_air("ch1"));
    let first = b.input("ch1", "main")["provider"]
        .as_str()
        .unwrap()
        .to_owned();
    let (mut first_node, second_node, second) = if first == "a" {
        (a, c, "c")
    } else {
        (c, a, "a")
    };

    // The provider dies: B moves to the other within timeout_s plus the time to connect.
    first_node.kill();
    let took = wait_until("B moves to the other", Duration::from_secs(15), || {
        let i = b.input("ch1", "main");
        i["state"] == "running" && i["provider"] == second && i["transport"] == "srt"
    });
    assert!(took < Duration::from_secs(9), "failover took {took:?}");
    wait_until("B on air again", SECS_20, || b.on_air("ch1"));

    // The first one comes back: B stays with the other while it works.
    first_node.start_again();
    wait_until("the first is up again", SECS_20, || {
        b.upstream(&first)["state"] == "up"
    });
    std::thread::sleep(Duration::from_secs(6));
    let i = b.input("ch1", "main");
    assert_eq!(i["provider"], second, "no flapping back: {i}");
    assert_eq!(i["state"], "running");
    drop(second_node);
}

#[test]
fn a_removed_peer_loses_its_srt_pull_and_is_refused_in_the_handshake() {
    let rig = LinkRig::new("srt-revoke");
    let (pa, pb) = (Ports::new(), Ports::new());
    let srt = free_port();
    let a = LinkNode::start(
        rig.root(),
        "a",
        pa,
        json!({ "peers": [peer("b", KEY_A), peer("other", KEY_C)], "srt_port": srt }),
        json!([offered("ch1", "A")]),
    );
    let b = LinkNode::start(
        rig.root(),
        "b",
        pb,
        json!({ "upstreams": [upstream("a", pa, "b", KEY_A)] }),
        json!([{ "id": "ch1", "inputs": [
            gammity_input("main", &["a"], json!({ "transport": "srt" })),
            file_input("backup")
        ] }]),
    );
    wait_until("B pulls over SRT", SECS_20, || {
        let i = b.input("ch1", "main");
        i["state"] == "running" && i["transport"] == "srt"
    });
    assert_eq!(a.link()["sessions"].as_array().unwrap().len(), 1);

    // The peer is removed: its running pull ends within a second or two, and a new one is
    // refused (the hello is unauthorized, so the input never gets as far as the handshake).
    a.edit(|c| c["link"]["peers"] = json!([peer("other", KEY_C)]));
    let took = wait_until("the pull ends", Duration::from_secs(5), || {
        a.link()["sessions"].as_array().unwrap().is_empty()
    });
    assert!(took < Duration::from_secs(3), "{took:?}");
    wait_until(
        "the upstream is unauthorized",
        Duration::from_secs(60),
        || b.upstream("a")["state"] == "unauthorized",
    );
    wait_until("the backup carries the stream", SECS_20, || {
        b.row("ch1")["active_input"]["id"] == "backup"
    });
    assert!(a.link()["sessions"].as_array().unwrap().is_empty());
}

/// The acceptance run on a Linux machine: 2 % loss on loopback in a network namespace of its own
/// (`ip netns add srt15; ip netns exec srt15 ip link set lo up;
/// ip netns exec srt15 tc qdisc add dev lo root netem loss 2%`), and this test run inside it
/// with `GAMMITY_TEST_NETEM=1`. SRT recovers within 200 ms; the stream has no continuity
/// errors after the join, and the retransmissions are the proof that there was loss. The HTTP
/// input in the same run is the default and is not asked to be clean (TCP retransmits, it
/// stalls instead). Skipped without the variable.
#[test]
fn a_lossy_link_gives_a_clean_stream_over_srt_at_200_ms() {
    if std::env::var_os("GAMMITY_TEST_NETEM").is_none() {
        eprintln!("skipped: needs GAMMITY_TEST_NETEM=1 and a lossy loopback (see the test)");
        return;
    }
    let rig = LinkRig::new("srt-netem");
    let (pa, pb) = (Ports::new(), Ports::new());
    let srt = free_port();
    let a = publisher(
        &rig,
        "a",
        pa,
        srt,
        KEY_A,
        json!([offered("ch1", "Over SRT"), offered("ch2", "Over HTTP")]),
    );
    let b = LinkNode::start(
        rig.root(),
        "b",
        pb,
        json!({ "upstreams": [upstream("a", pa, "b", KEY_A)] }),
        json!([
            { "id": "ch1", "inputs": [gammity_input("main", &["a"], json!({ "transport": "srt", "latency_ms": 200 }))] },
            { "id": "ch2", "inputs": [gammity_input("main", &["a"], json!({}))] }
        ]),
    );
    wait_until("the SRT input runs", Duration::from_secs(30), || {
        let i = b.input("ch1", "main");
        i["state"] == "running" && i["transport"] == "srt"
    });
    wait_until("B on air", SECS_20, || b.on_air("ch1"));
    std::thread::sleep(Duration::from_secs(3));
    let joined = b.row("ch1")["cc_errors"].as_u64().unwrap();
    std::thread::sleep(Duration::from_secs(40));
    let row = b.row("ch1");
    assert_eq!(row["cc_errors"], joined, "no continuity errors: {row}");
    let input = b.input("ch1", "main");
    assert_eq!(input["state"], "running", "{input}");
    assert_eq!(input["reconnects"], 0, "{input}");
    assert!(
        input["srt"]["retransmitted"].as_u64().unwrap() > 0,
        "the loss was recovered by retransmissions: {input}"
    );
    assert_eq!(input["srt"]["dropped"], 0, "{input}");
    assert_eq!(b.input("ch2", "main")["transport"], "http");
    drop(a);
}

/// The same on the cluster link: two nodes, no `link.peers` and no `link.upstreams`, only
/// `link.srt_port` on the origin. The other node pulls over SRT, authorised in the handshake
/// with the link keys of the cluster secret and signed to the origin's node id.
#[test]
fn a_cluster_node_pulls_from_another_node_over_srt() {
    let tag = "srt-cluster";
    let srt = free_port();
    let looping = |id: &str| json!({ "type": "file", "id": id, "path": support::link::fixture("h264_aac_spts.ts"), "loop": true });
    let options = Options {
        extra: vec![
            (
                0,
                json!({
                    "link": { "srt_port": srt },
                    "streams": [{ "id": "ch1", "name": "Channel One", "inputs": [looping("main")] }]
                }),
            ),
            (
                1,
                json!({
                    "streams": [{ "id": "ch1", "inputs": [
                        { "type": "gammity", "id": "main", "from": ["n0"], "transport": "srt", "timeout_s": 3 }
                    ] }]
                }),
            ),
        ],
        ..Options::default()
    };
    let c = TestCluster::start(tag, 2, &options);
    let data = |i: usize, path: &str| {
        get(
            c.nodes[i].api(),
            path,
            &[("authorization", support::test_auth::BEARER)],
        )
        .map(|r| r.json()["data"].clone())
        .unwrap_or(Value::Null)
    };
    let input = || {
        data(1, "/api/v1/link")["inputs"]
            .as_array()
            .and_then(|a| a.iter().find(|x| x["stream"] == "ch1").cloned())
            .unwrap_or(Value::Null)
    };
    wait_until("the nodes see each other", Duration::from_secs(30), || {
        c.all_see("up")
    });
    wait_until("n1 pulls over SRT", Duration::from_secs(40), || {
        let i = input();
        i["state"] == "running" && i["provider"] == "n0" && i["transport"] == "srt"
    });
    // n0 shows the pull as a session of the node n1, over SRT.
    let link = data(0, "/api/v1/link");
    let session = link["sessions"]
        .as_array()
        .and_then(|a| a.iter().find(|s| s["peer"] == "n1"))
        .cloned()
        .unwrap_or_else(|| panic!("no session of n1: {link}"));
    assert_eq!(session["transport"], "srt", "{session}");
    assert_eq!(link["srt"]["listening"], true, "{link}");
    // The analyzer is clean after the join.
    std::thread::sleep(Duration::from_secs(2));
    let row = |i: usize| {
        data(i, "/api/v1/streams")
            .as_array()
            .and_then(|r| r.iter().find(|x| x["id"] == "ch1").cloned())
            .unwrap_or(Value::Null)
    };
    let joined = row(1)["cc_errors"].as_u64().unwrap();
    assert!(joined <= 4, "{}", row(1));
    std::thread::sleep(Duration::from_secs(4));
    assert_eq!(row(1)["cc_errors"], joined, "{}", row(1));
    assert_eq!(row(1)["status"], "onair");
}

/// Three cluster nodes on two "sites" (groups `site-a`: n0 and n1, `site-b`: n2). n0 ingests
/// `ch1`; n1 and n2 pull it from n0. Every node has an SRT listener, because the rule sends the
/// cross-site hops over SRT; `rules` is `cluster.transport_rules` of every node. With
/// `origin_offers_srt` false n0 has neither the listener nor the rule: a node whose config
/// disagrees with the others.
fn two_sites(tag: &str, rules: &Value, origin_offers_srt: bool) -> TestCluster {
    let looping = json!({ "type": "file", "id": "main", "path": support::link::fixture("h264_aac_spts.ts"), "loop": true });
    let pulling = || {
        json!({
            "link": { "srt_port": free_port() },
            "streams": [{ "id": "ch1", "inputs": [
                { "type": "gammity", "id": "main", "from": ["n0"], "timeout_s": 3 }
            ] }]
        })
    };
    let groups = json!([
        { "id": "site-a", "nodes": ["n0", "n1"] },
        { "id": "site-b", "nodes": ["n2"] }
    ]);
    let cluster = |rules: &Value| json!({ "groups": groups, "transport_rules": rules });
    let origin = if origin_offers_srt {
        json!({
            "link": { "srt_port": free_port() },
            "streams": [{ "id": "ch1", "name": "Channel One", "inputs": [looping] }]
        })
    } else {
        // `0`: no listener (without a port it would start on an automatic one).
        json!({
            "link": { "srt_port": 0 },
            "streams": [{ "id": "ch1", "name": "Channel One", "inputs": [looping] }]
        })
    };
    let no_rules = json!([]);
    let options = Options {
        extra: vec![(0, origin), (1, pulling()), (2, pulling())],
        cluster_extra: vec![
            (
                0,
                cluster(if origin_offers_srt { rules } else { &no_rules }),
            ),
            (1, cluster(rules)),
            (2, cluster(rules)),
        ],
        ..Options::default()
    };
    TestCluster::start(tag, 3, &options)
}

fn cluster_data(c: &TestCluster, i: usize, path: &str) -> Value {
    get(
        c.nodes[i].api(),
        path,
        &[("authorization", support::test_auth::BEARER)],
    )
    .map(|r| r.json()["data"].clone())
    .unwrap_or(Value::Null)
}

/// The `ch1` input of node `i` in `GET /api/v1/link`.
fn cluster_input(c: &TestCluster, i: usize) -> Value {
    cluster_data(c, i, "/api/v1/link")["inputs"]
        .as_array()
        .and_then(|a| a.iter().find(|x| x["stream"] == "ch1").cloned())
        .unwrap_or(Value::Null)
}

/// The row of `ch1` of node `i` in `GET /api/v1/streams`.
fn cluster_row(c: &TestCluster, i: usize) -> Value {
    cluster_data(c, i, "/api/v1/streams")
        .as_array()
        .and_then(|r| r.iter().find(|x| x["id"] == "ch1").cloned())
        .unwrap_or(Value::Null)
}

/// Rewrites the `cluster.transport_rules` of the nodes `nodes` and makes them reload.
fn set_rules(c: &TestCluster, nodes: &[usize], rules: &Value) {
    for &i in nodes {
        c.edit_cluster(i, &json!({ "transport_rules": rules }), &[]);
        c.reload(i);
    }
}

/// The transport rules on the cluster link (task 15.13): the hop between the two sites runs over
/// SRT, the hop inside a site stays on HTTP-TS, each hop says which rule decided and shows its
/// SRT statistics, and a change of the rules applies live: the pull the change concerns is
/// restarted over the other transport and the pull it does not concern is not touched.
#[test]
fn cluster_transport_rules_send_cross_site_hops_over_srt_and_keep_the_local_hop_on_http() {
    let srt_rule =
        json!([{ "a": ["site-a"], "b": ["site-b"], "transport": "srt", "latency_ms": 250 }]);
    let c = two_sites("srt-rules", &srt_rule, true);
    wait_until("the nodes see each other", Duration::from_secs(30), || {
        c.all_see("up")
    });
    wait_until("both nodes pull", Duration::from_secs(40), || {
        cluster_input(&c, 1)["state"] == "running" && cluster_input(&c, 2)["state"] == "running"
    });
    let local = cluster_input(&c, 1);
    let far = cluster_input(&c, 2);
    assert_eq!(local["provider"], "n0", "{local}");
    assert_eq!(local["transport"], "http", "same site: HTTP {local}");
    assert_eq!(local["transport_rule"], "cluster.transport", "{local}");
    assert_eq!(local["cluster_hop"], true, "{local}");
    assert_eq!(far["provider"], "n0", "{far}");
    assert_eq!(far["transport"], "srt", "other site: SRT {far}");
    assert_eq!(far["transport_rule"], "cluster.transport_rules[0]", "{far}");
    assert_eq!(far["srt"]["latency_ms"], 250, "{far}");
    // n0 shows both pulls as sessions, one per transport.
    let link = cluster_data(&c, 0, "/api/v1/link");
    let transport_of = |peer: &str| {
        link["sessions"]
            .as_array()
            .and_then(|a| a.iter().find(|s| s["peer"] == peer))
            .map_or(Value::Null, |s| s["transport"].clone())
    };
    assert_eq!(transport_of("n1"), "http", "{link}");
    assert_eq!(transport_of("n2"), "srt", "{link}");
    // The per-hop numbers of the SRT hop are measured; an HTTP hop has none.
    wait_until("the SRT hop is measured", Duration::from_secs(15), || {
        cluster_input(&c, 2)["srt"]["rtt_us"].as_u64().unwrap_or(0) > 0
    });
    assert_eq!(
        cluster_input(&c, 1)["srt"],
        Value::Null,
        "an HTTP hop has no SRT numbers"
    );
    let local_reconnects = local["reconnects"].clone();
    let local_bytes = cluster_input(&c, 1)["bytes"].as_u64().unwrap();

    // Switch the cross-site hops to HTTP: n2's pull restarts over HTTP, n1's (same site, not
    // covered by the rule) is not touched.
    let http_rule = json!([{ "a": ["site-a"], "b": ["site-b"], "transport": "http" }]);
    set_rules(&c, &[1, 2], &http_rule);
    wait_until("n2 pulls over HTTP", Duration::from_secs(20), || {
        let i = cluster_input(&c, 2);
        i["state"] == "running" && i["transport"] == "http"
    });
    let far = cluster_input(&c, 2);
    assert_eq!(far["transport_rule"], "cluster.transport_rules[0]", "{far}");
    assert_eq!(far["reconnects"], 1, "restarted once: {far}");
    let local = cluster_input(&c, 1);
    assert_eq!(local["reconnects"], local_reconnects, "untouched: {local}");
    assert_eq!(local["transport"], "http", "{local}");
    assert!(local["bytes"].as_u64().unwrap() > local_bytes, "{local}");

    // And back to SRT with another latency: only the cross-site hop is restarted again.
    let back = json!([{ "a": ["site-a"], "b": ["site-b"], "transport": "srt", "latency_ms": 400 }]);
    set_rules(&c, &[1, 2], &back);
    wait_until("n2 pulls over SRT again", Duration::from_secs(20), || {
        let i = cluster_input(&c, 2);
        i["state"] == "running" && i["transport"] == "srt" && i["srt"]["latency_ms"] == 400
    });
    assert_eq!(cluster_input(&c, 2)["reconnects"], 2);
    assert_eq!(cluster_input(&c, 1)["reconnects"], local_reconnects);
    // Both nodes are on air with the stream.
    wait_until("both nodes on air", SECS_20, || {
        cluster_row(&c, 1)["status"] == "onair" && cluster_row(&c, 2)["status"] == "onair"
    });
}

/// A hop that the rules send over SRT to a node without the listener fails with the reason (it
/// is never silently HTTP, and the same-site hop is not affected); the input's own `transport`
/// wins over the rules and gets the stream through.
#[test]
fn a_rule_never_silently_becomes_http_and_an_inputs_own_transport_wins() {
    let srt_rule = json!([{ "a": ["site-a"], "b": ["site-b"], "transport": "srt" }]);
    let c = two_sites("srt-rules-input", &srt_rule, false);
    wait_until("the nodes see each other", Duration::from_secs(30), || {
        c.all_see("up")
    });
    // The reason text alternates between the failure and "waiting before trying again", so the
    // test looks at what the hop is asked to be and at the fact that nothing ever arrived.
    wait_until(
        "n2's SRT pull keeps failing",
        Duration::from_secs(40),
        || {
            let i = cluster_input(&c, 2);
            i["state"] == "failed" && i["reconnects"].as_u64().unwrap_or(0) >= 1
        },
    );
    let failing = cluster_input(&c, 2);
    assert_eq!(failing["transport"], "srt", "{failing}");
    assert_eq!(
        failing["transport_rule"], "cluster.transport_rules[0]",
        "{failing}"
    );
    assert_eq!(failing["bytes"], 0, "no byte over HTTP either: {failing}");
    wait_until("the local hop pulls", SECS_20, || {
        cluster_input(&c, 1)["state"] == "running"
    });
    let local = cluster_input(&c, 1);
    assert_eq!(local["transport"], "http", "{local}");
    // n2's input asks for HTTP itself: the rule does not matter any more.
    let path = c.nodes[2].config_path();
    let mut config: Value = serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
    config["streams"][0]["inputs"][0]["transport"] = json!("http");
    std::fs::write(&path, serde_json::to_string_pretty(&config).unwrap()).unwrap();
    c.reload(2);
    wait_until("n2 pulls over HTTP by its own say", SECS_20, || {
        let i = cluster_input(&c, 2);
        i["state"] == "running" && i["transport"] == "http"
    });
    assert_eq!(cluster_input(&c, 2)["transport_rule"], "input");
}

/// The acceptance run on a Linux machine (see `a_lossy_link_gives_a_clean_stream_over_srt_at_200_ms`
/// for the setup): 2 % loss on loopback, `GAMMITY_TEST_NETEM=1`. The cross-site hop runs over SRT
/// at 200 ms and recovers every packet (no continuity errors after the join, retransmissions as
/// the proof); the same-site hop stays on HTTP-TS. Skipped without the variable.
#[test]
fn a_lossy_cross_site_hop_is_clean_over_srt_at_200_ms_while_the_local_hop_stays_http() {
    if std::env::var_os("GAMMITY_TEST_NETEM").is_none() {
        eprintln!("skipped: needs GAMMITY_TEST_NETEM=1 and a lossy loopback (see the test)");
        return;
    }
    let rule = json!([{ "a": ["site-a"], "b": ["site-b"], "transport": "srt", "latency_ms": 200 }]);
    let c = two_sites("srt-rules-netem", &rule, true);
    wait_until("both nodes pull", Duration::from_secs(60), || {
        let (local, far) = (cluster_input(&c, 1), cluster_input(&c, 2));
        local["state"] == "running" && far["transport"] == "srt" && far["state"] == "running"
    });
    let cc = |i: usize| cluster_row(&c, i)["cc_errors"].as_u64().unwrap_or(u64::MAX);
    std::thread::sleep(Duration::from_secs(3));
    let joined = cc(2);
    std::thread::sleep(Duration::from_secs(40));
    assert_eq!(cc(2), joined, "no continuity errors over the lossy SRT hop");
    let far = cluster_input(&c, 2);
    assert_eq!(far["state"], "running", "{far}");
    assert_eq!(far["reconnects"], 0, "{far}");
    assert!(far["srt"]["retransmitted"].as_u64().unwrap() > 0, "{far}");
    assert_eq!(far["srt"]["dropped"], 0, "{far}");
    assert_eq!(cluster_input(&c, 1)["transport"], "http");
}
