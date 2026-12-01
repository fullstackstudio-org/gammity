//! The cluster on the gammity link (task 15.4), with three real processes on loopback and a
//! `cluster` section but **no `link` section** on any of them: node n1 pulls a stream from
//! n0 or n2 (whichever the cluster view ranks first) with a clean analyzer, continues from
//! the other origin within `timeout_s` + 2 s when its provider dies, starts an on-demand
//! stream of n0 by its first pull, and shows the guide and the preview picture of n0 without
//! any configuration. `GET /api/v1/sources` lists the streams of both origins, searchable,
//! for an observer too, without a URL or a secret.

#![allow(clippy::unwrap_used, clippy::expect_used)]

mod support;

use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use serde_json::{Value, json};
use support::cluster::{Options, SECRET, TestCluster, get};
use support::link::fixture;

const SECS_30: Duration = Duration::from_secs(30);

/// The observer token of n1 (test value only).
const OBSERVER: &str = "gmt_test_observer_token_0123456789abcdef";

/// The picture n0's stand-in `ffmpeg` prints: a JPEG as far as the markers go.
const PICTURE: &[u8] = &[
    0xFF, 0xD8, 0xFF, 0xFE, 0x00, 0x08, b'l', b'i', b'n', b'k', 0xFF, 0xD9,
];

fn looping(id: &str) -> Value {
    json!({ "type": "file", "id": id, "path": fixture("h264_aac_spts.ts"), "loop": true })
}

/// An executable that reads its input and prints [`PICTURE`], like `ffmpeg -f mjpeg pipe:1`.
fn stand_in_ffmpeg(dir: &Path) -> String {
    let picture = dir.join("picture.jpg");
    std::fs::write(&picture, PICTURE).unwrap();
    let script = dir.join("ffmpeg");
    std::fs::write(
        &script,
        format!("#!/bin/sh\ncat >/dev/null\ncat '{}'\n", picture.display()),
    )
    .unwrap();
    std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();
    script.display().to_string()
}

fn xmltv_time(unix: i64) -> String {
    let days = unix.div_euclid(86_400);
    let secs = unix.rem_euclid(86_400);
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = yoe + era * 400 + i64::from(m <= 2);
    format!(
        "{y:04}{m:02}{d:02}{:02}{:02}{:02} +0000",
        secs / 3600,
        secs % 3600 / 60,
        secs % 60
    )
}

fn guide() -> String {
    let n = i64::try_from(
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_secs(),
    )
    .unwrap();
    format!(
        r#"<tv>
  <channel id="c1"><display-name>Guide channel one</display-name></channel>
  <programme start="{}" stop="{}" channel="c1"><title>News</title></programme>
  <programme start="{}" stop="{}" channel="c1"><title>Film</title></programme>
</tv>"#,
        xmltv_time(n - 1800),
        xmltv_time(n + 1800),
        xmltv_time(n + 1800),
        xmltv_time(n + 7200),
    )
}

/// The data directory the harness gives node `i` of a cluster started with `tag`.
fn data_dir(tag: &str, i: usize) -> PathBuf {
    std::env::temp_dir()
        .join(format!("gammity-cluster-{tag}-{}", std::process::id()))
        .join(format!("n{i}"))
        .join("data")
}

fn data(c: &TestCluster, i: usize, path: &str) -> Value {
    get(c.nodes[i].api(), path, &[])
        .map(|r| r.json()["data"].clone())
        .unwrap_or(Value::Null)
}

fn input(c: &TestCluster, i: usize, stream: &str) -> Value {
    data(c, i, "/api/v1/link")["inputs"]
        .as_array()
        .and_then(|a| {
            a.iter()
                .find(|x| x["stream"] == stream && x["input"] == "main")
                .cloned()
        })
        .unwrap_or(Value::Null)
}

fn row(c: &TestCluster, i: usize, stream: &str) -> Value {
    data(c, i, "/api/v1/streams")
        .as_array()
        .and_then(|rows| rows.iter().find(|r| r["id"] == stream).cloned())
        .unwrap_or(Value::Null)
}

fn on_air(c: &TestCluster, i: usize, stream: &str) -> bool {
    row(c, i, stream)["status"] == "onair"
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
        "timed out waiting for {what}\n--- n1 link ---\n{}\n--- n1 log ---\n{}",
        data(c, 1, "/api/v1/link"),
        c.nodes[1].log()
    );
}

#[test]
fn a_node_pulls_from_another_node_without_any_link_configuration() {
    let tag = "link";
    let tools =
        std::env::temp_dir().join(format!("gammity-cluster-link-tools-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&tools);
    std::fs::create_dir_all(&tools).unwrap();
    let ffmpeg = stand_in_ffmpeg(&tools);
    let guide_file = tools.join("guide.xml");
    std::fs::write(&guide_file, guide()).unwrap();

    let origin = |i: usize, extra: Value| {
        let mut config = json!({
            "streams": [{
                "id": "ch1", "name": "Channel One",
                "inputs": [looping("main")],
            }]
        });
        if let (Some(c), Some(e)) = (config.as_object_mut(), extra.as_object()) {
            for (k, v) in e {
                c.insert(k.clone(), v.clone());
            }
        }
        (i, config)
    };
    let mut observer_tokens = vec![support::test_auth::token_entry()];
    observer_tokens.push(json!({
        "name": "watcher", "role": "observer",
        "token_hash": gammity_api::auth::crypto::sha256_hex(OBSERVER.as_bytes()),
    }));
    let options = Options {
        extra: vec![
            // n0: ch1 with a guide and a preview picture, and an on-demand stream.
            origin(
                0,
                json!({
                    "settings": { "data_dir": data_dir(tag, 0), "ffmpeg_path": ffmpeg },
                    "epg": { "sources": [{ "id": "guide", "path": guide_file.display().to_string() }] },
                    "streams": [
                        { "id": "ch1", "name": "Channel One", "inputs": [looping("main")],
                          "epg": { "source": "guide", "channel": "c1", "present_following": false, "schedule": false },
                          "outputs": [{ "type": "preview", "id": "pv", "mode": "enabled", "interval_s": 2 }] },
                        { "id": "od", "on_demand": { "idle_timeout_s": 2 }, "inputs": [looping("main")] }
                    ]
                }),
            ),
            // n1: pulls ch1 from either origin, od from n0; nothing about the link.
            (
                1,
                json!({
                    "api_tokens": observer_tokens,
                    "streams": [
                        { "id": "ch1", "inputs": [
                            { "type": "gammity", "id": "main", "from": ["n0", "n2"], "timeout_s": 3 }
                        ] },
                        { "id": "od", "inputs": [{ "type": "gammity", "id": "main", "from": ["n0"] }] }
                    ]
                }),
            ),
            // n2: the second origin of ch1.
            origin(2, json!({})),
        ],
        env: vec![
            (0, "GAMMITY_LINK_EPG_REBUILD_S".into(), "2".into()),
            (1, "GAMMITY_LINK_EPG_REFRESH_S".into(), "2".into()),
            (1, "GAMMITY_LINK_EPG_FOLLOW_UP_S".into(), "6".into()),
        ],
        ..Options::default()
    };
    let mut c = TestCluster::start(tag, 3, &options);
    for node in &c.nodes {
        let config = std::fs::read_to_string(node.config_path()).unwrap();
        assert!(
            !config.contains("\"link\""),
            "no link section on {}",
            node.id
        );
    }
    wait(&c, "the nodes see each other", SECS_30, || c.all_see("up"));

    // n1 pulls ch1 from one of the origins, over the link of the cluster listener.
    wait(&c, "n1 pulls ch1", SECS_30, || {
        let i = input(&c, 1, "ch1");
        i["state"] == "running" && (i["provider"] == "n0" || i["provider"] == "n2")
    });
    wait(&c, "n1 on air", SECS_30, || on_air(&c, 1, "ch1"));
    let provider = input(&c, 1, "ch1")["provider"].as_str().unwrap().to_owned();
    let (dead, other) = if provider == "n0" {
        (0, "n2")
    } else {
        (2, "n0")
    };
    // The analyzer is clean: the continuity errors of the join, none after it.
    std::thread::sleep(Duration::from_secs(2));
    let joined = row(&c, 1, "ch1")["cc_errors"].as_u64().unwrap();
    assert!(joined <= 4, "{}", row(&c, 1, "ch1"));
    std::thread::sleep(Duration::from_secs(4));
    assert_eq!(
        row(&c, 1, "ch1")["cc_errors"],
        joined,
        "{}",
        row(&c, 1, "ch1")
    );
    // The hop shows what the topology view needs: provider, bitrate, reconnects.
    let hop = input(&c, 1, "ch1");
    assert_eq!(hop["cluster_hop"], true, "{hop}");
    assert!(hop["bitrate_bps"].as_u64().unwrap() > 0, "{hop}");
    assert!(hop["reconnects"].is_u64(), "{hop}");
    // The origin shows the pull as a peer session of the node, not a viewer.
    let sessions = data(&c, dead, "/api/v1/link")["sessions"].clone();
    assert!(
        sessions
            .as_array()
            .unwrap()
            .iter()
            .any(|s| s["peer"] == "n1" && s["stream"] == "ch1"),
        "{sessions}"
    );
    // The upstreams of n1 are the other nodes, implicit.
    let ups = data(&c, 1, "/api/v1/link")["upstreams"].clone();
    for id in ["n0", "n2"] {
        let up = ups
            .as_array()
            .unwrap()
            .iter()
            .find(|u| u["id"] == id)
            .cloned()
            .unwrap_or(Value::Null);
        assert_eq!(up["cluster_node"], true, "{ups}");
        assert_eq!(up["state"], "up", "{ups}");
    }

    // The on-demand stream of n0 starts with the first pull.
    wait(&c, "od on air at n1", SECS_30, || on_air(&c, 1, "od"));
    assert!(on_air(&c, 0, "od"), "the first pull started it");

    // The guide and the preview picture of n0 arrive at n1 without configuration.
    wait(&c, "n1 shows the guide of n0", SECS_30, || {
        get(
            c.nodes[1].api(),
            "/api/v1/epg/channels/ch1/now?source=_link_n0",
            &[],
        )
        .is_some_and(|r| r.json()["data"]["now"]["titles"][0]["text"] == "News")
    });
    wait(&c, "n1 shows the picture of n0", SECS_30, || {
        get(c.nodes[1].api(), "/api/v1/streams/ch1/preview.jpg", &[]).is_some_and(|r| {
            r.status == 200
                && r.header("content-type") == Some("image/jpeg")
                && r.body.contains("link")
        })
    });

    // The merged catalogue lists both origins, searchable, for an observer too.
    wait(&c, "the sources list both origins", SECS_30, || {
        let s = data(&c, 1, "/api/v1/sources?kind=gammity&q=channel");
        let providers: Vec<&str> = s["sources"]
            .as_array()
            .map(|a| {
                a.iter()
                    .filter(|e| e["stream"] == "ch1")
                    .filter_map(|e| e["provider"].as_str())
                    .collect()
            })
            .unwrap_or_default();
        providers.contains(&"n0") && providers.contains(&"n2")
    });
    let auth = format!("Bearer {OBSERVER}");
    let reply = get(
        c.nodes[1].api(),
        "/api/v1/sources?q=ch1",
        &[("Authorization", auth.as_str())],
    )
    .unwrap();
    assert_eq!(reply.status, 200, "{}", reply.body);
    let body = reply.json();
    let entry = body["data"]["sources"]
        .as_array()
        .unwrap()
        .iter()
        .find(|e| e["provider"] == "n0")
        .cloned()
        .unwrap();
    assert_eq!(entry["provider_kind"], "node", "{entry}");
    assert_eq!(entry["provider_state"], "up", "{entry}");
    assert_eq!(entry["transports"], json!(["cluster"]), "{entry}");
    assert!(
        entry["codecs"]
            .as_array()
            .is_some_and(|c| c.iter().any(|x| x == "h264")),
        "{entry}"
    );
    for leak in [SECRET, "127.0.0.1", "http://", "secret", "url"] {
        assert!(!reply.body.contains(leak), "{leak} in {}", reply.body);
    }
    assert!(
        get(
            c.nodes[1].api(),
            "/api/v1/sources?kind=rtsp",
            &[("Authorization", auth.as_str())]
        )
        .is_some_and(|r| r.status == 400)
    );

    // The provider dies: n1 continues from the other origin within timeout_s + 2 s.
    let reconnects = input(&c, 1, "ch1")["reconnects"].as_u64().unwrap();
    c.stop(dead);
    let took = wait(
        &c,
        "n1 moves to the other origin",
        Duration::from_secs(15),
        || {
            let i = input(&c, 1, "ch1");
            i["state"] == "running" && i["provider"] == other
        },
    );
    assert!(took < Duration::from_secs(5), "failover took {took:?}");
    wait(&c, "n1 on air again", SECS_30, || on_air(&c, 1, "ch1"));
    assert!(input(&c, 1, "ch1")["reconnects"].as_u64().unwrap() > reconnects);
    let _ = std::fs::remove_dir_all(&tools);
}
