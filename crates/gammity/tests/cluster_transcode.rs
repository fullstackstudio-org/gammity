//! Transcode ladders on a cluster (task 15.8) end to end: four real `gammity run` processes on
//! loopback (`support/cluster.rs`) and the fake transcoding backend
//! (`GAMMITY_TRANSCODE_BACKEND`, workers that echo their source, capabilities without ffmpeg):
//!
//! - `n0` ingests the looping source stream `src` (group `in`);
//! - `n1` has "a GPU" (the fake backend reports one NVIDIA GPU with NVENC) and `n2` has none,
//!   both in the group `tc`; the ladder of the transcoder `ladder` (`hw: auto`) goes to the GPU
//!   node because the scheduler counts the GPU, not because of its id or its load;
//! - `n3` delivers (group `edge`) and serves the ABR master of the ladder: the HLS output of
//!   the rendition `hd` lists `sd` as a variant, and both renditions are pulled from whichever
//!   node runs the ladder.
//!
//! The node reports show the GPU and the capability set; the ladder holds sessions on the GPU;
//! when `n1` is killed the ladder starts on `n2` (in software: the CPU is the last resort, and
//! the only one left) and the ABR master of `n3` keeps serving playlists that advance. When
//! `n1` comes back, the ladder moves back to its GPU once it has had room for
//! `cluster.scheduler.gpu_upgrade_after_s` (`gpu_upgrade`, make-before-break).
//!
//! A transcoding policy per node (AD-N13): the ladder uses a profile, and the weak node `n2`
//! runs it with its own lighter settings (software, a lower bitrate and size) under the same
//! rendition ids, while the profile keeps its settings everywhere else.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::needless_pass_by_value
)]

mod support;

use std::collections::BTreeSet;
use std::path::PathBuf;
use std::time::{Duration, Instant};

use serde_json::{Value, json};
use support::cluster::{Options, TestCluster, get};

fn fixture() -> String {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../tests/fixtures/h264_aac_spts.ts")
        .display()
        .to_string()
}

fn api(c: &TestCluster, i: usize, path: &str) -> Value {
    get(c.nodes[i].api(), path, &[])
        .map(|r| r.json())
        .unwrap_or(Value::Null)
}

/// The node `job` is on, as node `i` has it.
fn job_node(c: &TestCluster, i: usize, job: &str) -> Option<String> {
    api(c, i, "/api/v1/cluster/jobs")["data"]["jobs"]
        .as_array()?
        .iter()
        .find(|j| j["id"] == job)?["node"]
        .as_str()
        .map(str::to_owned)
}

fn start(tag: &str) -> TestCluster {
    start_with(tag, &json!({}))
}

/// [`start`] with extra keys of the `cluster` section on every node.
fn start_with(tag: &str, cluster: &Value) -> TestCluster {
    let rendition = |id: &str, variants: Value| {
        json!({
            "id": id,
            "inputs": [ { "id": "r", "type": "transcode", "transcoder": "ladder", "rendition": id } ],
            "outputs": [ { "type": "hls", "id": "hls", "segment_s": 2, "window": 6, "variants": variants } ],
        })
    };
    let streams = json!([
        {
            "id": "src",
            "inputs": [ { "id": "f", "type": "file", "path": fixture(), "loop": true } ],
            "outputs": [ { "type": "http_ts", "id": "ts" } ],
            "placement": { "ingest": "in", "deliver": ["edge"], "bitrate_mbps": 2 },
        },
        rendition("hd", json!(["sd"])),
        rendition("sd", json!([])),
    ]);
    let transcoders = json!([{
        "id": "ladder", "source": "src", "hw": "auto", "gop_s": 2,
        "renditions": [
            { "id": "hd", "video": { "codec": "h264", "height": 720, "bitrate_kbps": 2000 } },
            { "id": "sd", "video": { "codec": "h264", "height": 360, "bitrate_kbps": 600 } },
        ],
        "placement": { "group": "tc" },
    }]);
    let mut groups = json!({ "groups": [
        { "id": "in", "nodes": ["n0"], "roles": ["ingest"] },
        { "id": "tc", "nodes": ["n1", "n2"], "roles": ["transcode"] },
        { "id": "edge", "nodes": ["n3"], "roles": ["deliver"] },
    ] });
    if let (Some(g), Some(extra)) = (groups.as_object_mut(), cluster.as_object()) {
        g.extend(extra.clone());
    }
    let options = Options {
        roles: vec![
            (0, json!(["controller", "ingest"])),
            (1, json!(["transcode"])),
            (2, json!(["transcode"])),
            (3, json!(["deliver"])),
        ],
        cluster_extra: (0..4).map(|i| (i, groups.clone())).collect(),
        env: vec![
            (
                1,
                "GAMMITY_TRANSCODE_BACKEND".to_owned(),
                r#"fake:{"gpus":1,"memory_mb":11264}"#.to_owned(),
            ),
            (
                2,
                "GAMMITY_TRANSCODE_BACKEND".to_owned(),
                r#"fake:{"gpus":0}"#.to_owned(),
            ),
        ],
        play: vec![3],
        play_urls: true,
        ..Options::default()
    };
    // The ladder is configured once every node is up with its capabilities: it is placed
    // once and kept, so a GPU node that joins late would never get it.
    let c = TestCluster::start(tag, 4, &options);
    c.wait_ready_for_ladders(0, &[1, 2]);
    for i in 0..4 {
        c.apply_config(
            i,
            &json!({ "streams": streams, "transcoders": transcoders }),
        );
    }
    c
}

/// The status document of node `id` as node `observer` has it.
fn status_of(c: &TestCluster, observer: usize, id: &str) -> Value {
    api(c, observer, "/api/v1/cluster/nodes")["data"]
        .as_array()
        .and_then(|l| l.iter().find(|n| n["id"] == id))
        .map(|n| n["status"].clone())
        .unwrap_or(Value::Null)
}

/// `GET path` of the delivery node (n3) as text, when it answers 200.
fn text(c: &TestCluster, path: &str) -> Option<String> {
    get(c.nodes[3].api(), path, &[])
        .filter(|r| r.status == 200)
        .map(|r| r.body)
}

/// The master playlist of the ladder and the media playlists it lists, when all of them are
/// there: `(number of variants, media sequence of the first rendition)`.
fn master(c: &TestCluster) -> Option<(usize, u64)> {
    let master = text(c, "/hls/hd/index.m3u8")?;
    let variants = master.matches("#EXT-X-STREAM-INF").count();
    let uris: Vec<&str> = master
        .lines()
        .filter(|l| !l.starts_with('#') && !l.is_empty())
        .collect();
    if variants < 2 || uris.len() < 2 {
        return None;
    }
    let mut first = None;
    for uri in uris {
        let media = text(c, &format!("/hls/hd/{uri}"))?;
        if !media.contains("#EXTINF") {
            return None;
        }
        let seq: u64 = media
            .lines()
            .find_map(|l| l.strip_prefix("#EXT-X-MEDIA-SEQUENCE:"))?
            .parse()
            .ok()?;
        first.get_or_insert(seq);
    }
    Some((variants, first?))
}

#[test]
fn a_ladder_goes_to_the_gpu_node_and_follows_the_survivor_when_it_dies() {
    let mut c = start("transcode");
    // The controller is n0 (the only candidate); the ladder is placed on the node with the GPU.
    c.wait_until("the ladder on the GPU node", Duration::from_secs(40), |c| {
        job_node(c, 0, "transcode:ladder").as_deref() == Some("n1")
    });

    // What the nodes report: the GPU and the capability set of n1, only the CPU of n2.
    c.wait_until("the node reports", Duration::from_secs(20), |c| {
        let gpu = &status_of(c, 0, "n1")["capacity"];
        let cpu = &status_of(c, 0, "n2")["capacity"];
        gpu["gpus"].as_array().is_some_and(|g| g.len() == 1) && cpu["transcode"].is_object()
    });
    let n1 = status_of(&c, 0, "n1");
    let gpu = &n1["capacity"]["gpus"][0];
    assert_eq!(gpu["id"], "nvidia:0", "{n1}");
    assert_eq!(gpu["vendor"], "nvidia");
    assert_eq!(gpu["degraded"], false);
    assert_eq!(gpu["memory_max_mb"], 11264);
    let encoders: BTreeSet<&str> = gpu["encoders"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(Value::as_str)
        .collect();
    assert!(
        encoders.contains("h264_nvenc") && encoders.contains("hevc_nvenc"),
        "{gpu}"
    );
    assert!(
        n1["capacity"]["transcode"]["encoders"]
            .as_array()
            .unwrap()
            .iter()
            .any(|e| e == "libx264"),
        "{n1}"
    );
    let n2 = status_of(&c, 0, "n2");
    assert_eq!(
        n2["capacity"]["gpus"].as_array().map_or(0, Vec::len),
        0,
        "{n2}"
    );

    // The ladder runs there on the GPU: the worker holds sessions on it (decode and two
    // encodes) and the job reports what it holds.
    c.wait_until("the ladder on the GPU", Duration::from_secs(40), |c| {
        let t = &api(c, 1, "/api/v1/transcoders/ladder")["data"];
        t["state"] == "running" && t["hw"] == "nvenc" && t["device"] == "nvidia:0"
    });
    c.wait_until("the sessions in the report", Duration::from_secs(20), |c| {
        let n1 = status_of(c, 0, "n1");
        n1["capacity"]["gpus"][0]["sessions"].as_u64().unwrap_or(0) >= 2
            && n1["jobs"]
                .as_array()
                .and_then(|j| j.iter().find(|j| j["id"] == "transcode:ladder"))
                .is_some_and(|j| {
                    j["state"] == "running"
                        && j["gpu"][0]["device"] == "nvidia:0"
                        && j["gpu"][0]["encode_sessions"].as_u64().unwrap_or(0) == 2
                })
    });

    // The ABR master on the delivery node plays and advances.
    let started = c.wait_until("the ABR master on n3", Duration::from_secs(60), |c| {
        master(c).is_some()
    });
    eprintln!("master after {started:?}");
    let (variants, seq0) = master(&c).unwrap();
    assert_eq!(variants, 2);

    // Kill the GPU node: the ladder starts on n2, in software.
    let killed = Instant::now();
    c.stop(1);
    c.wait_until("the ladder on n2", Duration::from_secs(40), |c| {
        job_node(c, 0, "transcode:ladder").as_deref() == Some("n2")
    });
    eprintln!("ladder on n2 after {:?}", killed.elapsed());
    c.wait_until("the ladder runs on n2", Duration::from_secs(40), |c| {
        let t = &api(c, 2, "/api/v1/transcoders/ladder")["data"];
        t["state"] == "running" && t["hw"] == "none"
    });

    // The master of n3 recovers: it lists both variants again and its playlists advance.
    let seen: std::cell::RefCell<BTreeSet<u64>> = std::cell::RefCell::new(BTreeSet::new());
    c.wait_until("the ABR master recovers", Duration::from_secs(60), |c| {
        if let Some((2, seq)) = master(c)
            && killed.elapsed() > Duration::from_secs(1)
        {
            seen.borrow_mut().insert(seq);
        }
        let seen = seen.borrow();
        seen.len() >= 3 && seen.iter().any(|s| *s > seq0)
    });
    // And the controller still has it there.
    assert_eq!(job_node(&c, 0, "transcode:ladder").as_deref(), Some("n2"));
}

/// The job `transcode:ladder` in the jobs view of node `i`.
fn ladder_job(c: &TestCluster, i: usize) -> Value {
    api(c, i, "/api/v1/cluster/jobs")["data"]["jobs"]
        .as_array()
        .and_then(|l| l.iter().find(|j| j["id"] == "transcode:ladder"))
        .cloned()
        .unwrap_or(Value::Null)
}

#[test]
fn a_ladder_on_the_cpu_moves_to_the_gpu_node_once_it_is_back() {
    let mut c = start_with(
        "transcode-upgrade",
        &json!({ "scheduler": { "gpu_upgrade_after_s": 5 } }),
    );
    c.wait_until("the ladder on the GPU node", Duration::from_secs(40), |c| {
        job_node(c, 0, "transcode:ladder").as_deref() == Some("n1")
    });
    // The GPU node goes away: the ladder fails over to the CPU of n2 (the late-join case of a
    // cold start, where the CPU node got the ladder first).
    c.stop(1);
    c.wait_until(
        "the ladder runs on the CPU of n2",
        Duration::from_secs(60),
        |c| {
            let j = ladder_job(c, 0);
            j["node"] == "n2" && j["reported"] == "running" && j["encoding"] == "cpu"
        },
    );
    c.wait_until("the ABR master on n3", Duration::from_secs(60), |c| {
        master(c).is_some()
    });
    let (_, seq0) = master(&c).unwrap();

    // The GPU node comes back: after the wait the ladder moves there, make-before-break.
    let back = Instant::now();
    c.restart(1);
    c.wait_until(
        "the ladder moved to the GPU",
        Duration::from_secs(90),
        |c| {
            let j = ladder_job(c, 0);
            j["node"] == "n1" && j["cause"] == "gpu_upgrade"
        },
    );
    let took = back.elapsed();
    eprintln!("moved to the GPU {took:?} after the restart");
    assert!(took >= Duration::from_secs(5), "before the wait: {took:?}");
    c.wait_until(
        "the ladder runs on the GPU of n1",
        Duration::from_secs(60),
        |c| {
            let j = ladder_job(c, 0);
            let t = &api(c, 1, "/api/v1/transcoders/ladder")["data"];
            j["state"] == "assigned" && j["encoding"] == "gpu" && t["hw"] == "nvenc"
        },
    );
    let log = c.nodes[0].log();
    assert!(
        log.contains("gpu_upgrade"),
        "no gpu_upgrade move in the controller's log"
    );
    // The master of n3 kept both variants and advances.
    c.wait_until("the ABR master advances", Duration::from_secs(60), |c| {
        master(c).is_some_and(|(v, seq)| v == 2 && seq > seq0)
    });
    // Once moved it stays: no further move within the hold.
    std::thread::sleep(Duration::from_secs(8));
    assert_eq!(ladder_job(&c, 0)["node"], "n1");
    c.stop(0);
}

#[test]
fn a_ladder_that_needs_an_encoder_no_node_has_waits_and_says_why() {
    // The ladder is placed; then the transcoder is pinned to a GPU no node has (a constraint
    // that load cannot change): the job waits and the message names the GPU.
    let mut c = start("transcode-pinned");
    c.wait_until("the ladder placed", Duration::from_secs(40), |c| {
        job_node(c, 0, "transcode:ladder").is_some()
    });
    // Rewrite the transcoder on every node to pin a device that does not exist, and reload.
    for i in 0..4 {
        let path = c.nodes[i].config_path();
        let mut config: Value =
            serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
        config["transcoders"][0]["hw"] = json!("nvenc");
        config["transcoders"][0]["device"] = json!("7");
        std::fs::write(&path, serde_json::to_string_pretty(&config).unwrap()).unwrap();
        c.reload(i);
    }
    c.wait_until("the ladder waits", Duration::from_secs(40), |c| {
        api(c, 0, "/api/v1/cluster/jobs")["data"]["jobs"]
            .as_array()
            .and_then(|l| l.iter().find(|j| j["id"] == "transcode:ladder"))
            .is_some_and(|j| {
                j["state"] == "pending"
                    && j["pending"]["message"]
                        .as_str()
                        .is_some_and(|m| m.contains("nvidia:7"))
            })
    });
    c.stop(0);
}

/// The arguments of the ffmpeg command of `id` on node `i`.
fn command(c: &TestCluster, i: usize, id: &str) -> Vec<String> {
    api(c, i, &format!("/api/v1/transcoders/{id}"))["data"]["command"]
        .as_array()
        .map(|a| {
            a.iter()
                .filter_map(Value::as_str)
                .map(str::to_owned)
                .collect()
        })
        .unwrap_or_default()
}

#[test]
fn the_weak_node_runs_the_profile_with_its_lighter_settings() {
    // n2 has no GPU and changes the profile `ladder` for itself: software, and the rendition
    // `hd` at 540p and 1200 kbit/s. The ladder is placed in a group of n2 alone.
    let policy = json!({ "transcoding": { "profiles": [ { "id": "ladder", "hw": "none",
        "rendition_overrides": [
            { "id": "hd", "video": { "height": 540, "bitrate_kbps": 1200 } } ] } ] } });
    let groups = json!({ "groups": [
        { "id": "in", "nodes": ["n0"], "roles": ["ingest"] },
        { "id": "weak", "nodes": ["n2"], "roles": ["transcode"] },
    ] });
    let profiles = json!([{
        "id": "ladder", "hw": "nvenc", "gop_s": 2,
        "renditions": [
            { "id": "hd", "video": { "codec": "h264", "height": 720, "bitrate_kbps": 2000 } },
            { "id": "sd", "video": { "codec": "h264", "height": 360, "bitrate_kbps": 600 } },
        ],
    }]);
    let options = Options {
        roles: vec![
            (0, json!(["controller", "ingest"])),
            (1, json!(["transcode"])),
            (2, json!(["transcode"])),
        ],
        cluster_extra: (0..3).map(|i| (i, groups.clone())).collect(),
        node_extra: vec![(2, policy)],
        // The profile is in every file from the start: the policy names it.
        extra: (0..3)
            .map(|i| (i, json!({ "transcode_profiles": profiles })))
            .collect(),
        env: vec![
            (
                1,
                "GAMMITY_TRANSCODE_BACKEND".to_owned(),
                r#"fake:{"gpus":1,"memory_mb":11264}"#.to_owned(),
            ),
            (
                2,
                "GAMMITY_TRANSCODE_BACKEND".to_owned(),
                r#"fake:{"gpus":0}"#.to_owned(),
            ),
        ],
        ..Options::default()
    };
    let c = TestCluster::start("transcode-node-policy", 3, &options);
    c.wait_ready_for_ladders(0, &[1, 2]);
    // The rendition streams keep the ladder running (an HLS output pulls all the time).
    let rendition = |id: &str| {
        json!({
            "id": id,
            "inputs": [ { "id": "r", "type": "transcode", "transcoder": "ladder", "rendition": id } ],
            "outputs": [ { "type": "hls", "id": "hls", "segment_s": 2, "window": 6 } ],
        })
    };
    let streams = json!([
        {
            "id": "src",
            "inputs": [ { "id": "f", "type": "file", "path": fixture(), "loop": true } ],
            "outputs": [ { "type": "http_ts", "id": "ts" } ],
            "placement": { "ingest": "in", "bitrate_mbps": 2 },
        },
        rendition("hd"),
        rendition("sd"),
    ]);
    let transcoders = json!([{
        "id": "ladder", "source": "src", "profile": "ladder", "placement": { "group": "weak" },
    }]);
    for i in 0..3 {
        c.apply_config(
            i,
            &json!({ "transcode_profiles": profiles, "streams": streams, "transcoders": transcoders }),
        );
    }
    // The profile wants NVENC, which n2 lacks: only its own `hw: none` lets the ladder go there.
    c.wait_until(
        "the ladder on the weak node",
        Duration::from_secs(40),
        |c| job_node(c, 0, "transcode:ladder").as_deref() == Some("n2"),
    );
    c.wait_until(
        "the ladder runs in software",
        Duration::from_secs(40),
        |c| {
            let t = &api(c, 2, "/api/v1/transcoders/ladder")["data"];
            t["state"] == "running" && t["hw"] == "none"
        },
    );
    // The worker of n2 encodes `hd` at the node's bitrate; `sd` keeps the profile's.
    let cmd = command(&c, 2, "ladder");
    assert!(cmd.iter().any(|a| a == "1200k"), "{cmd:?}");
    assert!(cmd.iter().any(|a| a == "600k"), "{cmd:?}");
    assert!(!cmd.iter().any(|a| a == "2000k"), "{cmd:?}");
    // The same rendition ids.
    let ids: Vec<String> = api(&c, 2, "/api/v1/transcoders/ladder")["data"]["renditions"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|r| r["id"].as_str().map(str::to_owned))
        .collect();
    assert_eq!(ids, ["hd", "sd"]);
    // The settings in force: n2 has its own, n1 the profile's.
    let on =
        |i: usize| api(&c, i, "/api/v1/transcoders/ladder/effective")["data"]["settings"].clone();
    let weak = on(2);
    assert_eq!(weak["hw"], "none", "{weak}");
    assert_eq!(
        weak["renditions"][0]["video"]["bitrate_kbps"], 1200,
        "{weak}"
    );
    assert_eq!(weak["renditions"][0]["video"]["height"], 540, "{weak}");
    let strong = on(1);
    assert_eq!(strong["hw"], "nvenc", "{strong}");
    assert_eq!(
        strong["renditions"][0]["video"]["bitrate_kbps"], 2000,
        "{strong}"
    );
}
