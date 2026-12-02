//! A stream transcoded inline (AD-75, package 13.13b.5) on a cluster, end to end: four real
//! `gammity run` processes on loopback (`support/cluster.rs`) and the fake transcoding backend
//! (`GAMMITY_TRANSCODE_BACKEND`, workers that echo their source, capabilities without ffmpeg):
//!
//! - one stream `tv` with `transcode` (two renditions) and `placement`, nothing else: no
//!   transcoder and no rendition streams in the config;
//! - `n0` ingests it (group `in`), the transcoding goes to the GPU node `n1` of the group `tc`
//!   (`n2` has no GPU), `n3` delivers (group `edge`) and serves the ABR master under the
//!   stream's own URL;
//! - the jobs page and `GET /cluster/streams/tv` name the stream with the stage of each job;
//! - when `n1` is killed the transcode job moves to `n2` and the master of `n3` recovers.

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

const TRANSCODE_JOB: &str = "transcode:tv~transcode";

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

/// Job `job` as node `i` has it.
fn job(c: &TestCluster, i: usize, job: &str) -> Value {
    api(c, i, "/api/v1/cluster/jobs")["data"]["jobs"]
        .as_array()
        .and_then(|l| l.iter().find(|j| j["id"] == job).cloned())
        .unwrap_or(Value::Null)
}

/// The node `job` is on, as node `i` has it.
fn job_node(c: &TestCluster, i: usize, id: &str) -> Option<String> {
    job(c, i, id)["node"].as_str().map(str::to_owned)
}

fn start(tag: &str) -> TestCluster {
    let streams = json!([{
        "id": "tv",
        "inputs": [ { "id": "f", "type": "file", "path": fixture(), "loop": true } ],
        "transcode": {
            "hw": "auto", "gop_s": 2,
            "renditions": [
                { "id": "hd", "video": { "codec": "h264", "height": 720, "bitrate_kbps": 2000 } },
                { "id": "sd", "video": { "codec": "h264", "height": 360, "bitrate_kbps": 600 } },
            ],
            "placement": { "group": "tc" },
        },
        "outputs": [ { "type": "hls", "id": "hls", "segment_s": 2, "window": 6 } ],
        "placement": { "ingest": "in", "deliver": ["edge"], "bitrate_mbps": 2 },
    }]);
    let groups = json!({ "groups": [
        { "id": "in", "nodes": ["n0"], "roles": ["ingest"] },
        { "id": "tc", "nodes": ["n1", "n2"], "roles": ["transcode"] },
        { "id": "edge", "nodes": ["n3"], "roles": ["deliver"] },
    ] });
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
    // The stream is configured once every node is up with its capabilities: the ladder is
    // placed once and kept, so a GPU node that joins late would never get it.
    let c = TestCluster::start(tag, 4, &options);
    c.wait_ready_for_ladders(0, &[1, 2]);
    for i in 0..4 {
        c.apply_config(i, &json!({ "streams": streams }));
    }
    c
}

/// `GET path` of the delivery node (n3) as text, when it answers 200.
fn text(c: &TestCluster, path: &str) -> Option<String> {
    get(c.nodes[3].api(), path, &[])
        .filter(|r| r.status == 200)
        .map(|r| r.body)
}

/// The master playlist of the stream on n3 and the media playlists it lists, when all of them
/// are there: `(number of variants, media sequence of the first rendition)`.
fn master(c: &TestCluster) -> Option<(usize, u64)> {
    let master = text(c, "/hls/tv/index.m3u8")?;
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
        let media = text(c, &format!("/hls/tv/{uri}"))?;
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
fn an_inline_ladder_is_split_across_nodes_and_follows_the_survivor_when_its_gpu_node_dies() {
    let mut c = start("inline");
    // The controller (n0) places the parts: ingest on n0, the transcoding on the GPU node.
    c.wait_until("the jobs placed", Duration::from_secs(40), |c| {
        job_node(c, 0, "ingest:tv~source").as_deref() == Some("n0")
            && job_node(c, 0, TRANSCODE_JOB).as_deref() == Some("n1")
    });
    // The jobs page names the stream, with the stage of each job as its kind.
    let ingest = job(&c, 0, "ingest:tv~source");
    assert_eq!(ingest["subject"], "tv", "{ingest}");
    assert_eq!(ingest["kind"], "ingest");
    let transcode = job(&c, 0, TRANSCODE_JOB);
    assert_eq!(transcode["subject"], "tv", "{transcode}");
    assert_eq!(transcode["kind"], "transcode");

    // The worker runs on n1 on its GPU.
    c.wait_until("the ladder on the GPU", Duration::from_secs(40), |c| {
        let t = &api(c, 1, "/api/v1/transcoders/tv~transcode")["data"];
        t["state"] == "running" && t["hw"] == "nvenc"
    });

    // The ABR master on the delivery node plays under the stream's own URL and advances.
    let started = c.wait_until("the ABR master on n3", Duration::from_secs(60), |c| {
        master(c).is_some()
    });
    eprintln!("master after {started:?}");
    let (variants, seq0) = master(&c).unwrap();
    assert_eq!(variants, 2);
    // The delivery node pulls the renditions, never the untranscoded source.
    let parts = api(&c, 3, "/api/v1/streams?parts=true")["data"].clone();
    let on_n3 = |id: &str| {
        parts
            .as_array()
            .and_then(|l| l.iter().find(|s| s["id"] == id).cloned())
            .unwrap_or(Value::Null)
    };
    assert_eq!(on_n3("tv~sd")["enabled"], true, "{parts}");
    assert_ne!(on_n3("tv~source")["enabled"], true, "{parts}");

    // Where each stage runs, as the stream.
    let view = &api(&c, 0, "/api/v1/cluster/streams/tv")["data"];
    assert_eq!(view["inline"], true, "{view}");
    assert_eq!(view["ingest"]["job"], "ingest:tv~source");
    assert_eq!(view["ingest"]["node"], "n0");
    assert_eq!(view["transcoders"][0]["job"], TRANSCODE_JOB);
    assert_eq!(view["transcoders"][0]["node"], "n1");
    // An internal id is not a stream of its own there.
    assert_eq!(
        get(c.nodes[0].api(), "/api/v1/cluster/streams/tv~source", &[]).map(|r| r.status),
        Some(404)
    );

    // Kill the GPU node: the transcoding moves to n2 (in software, the only one left).
    let killed = Instant::now();
    c.stop(1);
    c.wait_until("the ladder on n2", Duration::from_secs(40), |c| {
        job_node(c, 0, TRANSCODE_JOB).as_deref() == Some("n2")
    });
    eprintln!("ladder on n2 after {:?}", killed.elapsed());
    c.wait_until("the ladder runs on n2", Duration::from_secs(40), |c| {
        let t = &api(c, 2, "/api/v1/transcoders/tv~transcode")["data"];
        t["state"] == "running" && t["hw"] == "none"
    });

    // The master of n3 recovers: both variants again, and its playlists advance.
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
    assert_eq!(job_node(&c, 0, TRANSCODE_JOB).as_deref(), Some("n2"));
    assert_eq!(job_node(&c, 0, "ingest:tv~source").as_deref(), Some("n0"));
}
