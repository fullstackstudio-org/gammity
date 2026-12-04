//! The API facade of inline stream transcoding (AD-75, package 13.13b.3), end to end: a real
//! `gammity run` process with the fake transcoding backend (`GAMMITY_TRANSCODE_BACKEND=fake:{}`,
//! no ffmpeg) runs a stream with `transcode`, and the API shows it as one stream:
//!
//! - `GET /streams` lists the stream once, with its transcoding; `?parts=true` adds the parts;
//! - the status is composed (inputs of the source part, outputs of every part, the parts, the
//!   transcoder) and `?part=` reads one part;
//! - `GET /streams/{id}/transcode` and its restart and burn-in routes, `kind` and `stream` on
//!   the transcoders;
//! - routed actions (manual input selection, restart of the whole group) and `409
//!   managed_by_stream` for every write to a part;
//! - plans of the stream report what its parts do;
//! - no listing (streams, playlists, EPG sources, sources, sessions, archives, the link
//!   catalogue of a peer with `streams: "all"`) carries an internal id.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::needless_pass_by_value
)]

mod support;

use std::time::Duration;

use serde_json::{Value, json};
use support::cluster::{get, send};
use support::link::{LinkNode, LinkRig, Ports, fixture, upstream, wait_until};

const FAKE: [(&str, &str); 1] = [("GAMMITY_TRANSCODE_BACKEND", "fake:{}")];
const LONG: Duration = Duration::from_secs(30);
/// Test key only.
const KEY: &str = "00112233445566778899aabbccddeeff";

fn file(id: &str) -> Value {
    json!({ "type": "file", "id": id, "path": fixture("h264_aac_spts.ts") })
}

fn rendition(id: &str, height: u32, kbps: u32) -> Value {
    json!({ "id": id, "video": { "codec": "h264", "height": height, "bitrate_kbps": kbps } })
}

fn streams() -> Value {
    json!([
        {
            "id": "tv", "inputs": [file("f")],
            "transcode": { "gop_s": 2, "renditions": [rendition("hd", 720, 2000), rendition("sd", 360, 800)] },
            "outputs": [
                { "type": "hls", "id": "hls", "segment_s": 2, "window": 6 },
                { "type": "http_ts", "id": "play" },
                { "type": "http_ts", "id": "orig", "rendition": "source", "path": "/play/tv-orig" },
                { "type": "link", "id": "link" }
            ]
        },
        { "id": "plain", "inputs": [file("f")], "outputs": [{ "type": "http_ts", "id": "play" }] }
    ])
}

fn extra() -> Value {
    json!({
        "epg": { "sources": [{ "id": "sig", "type": "eit", "stream": "tv" }] },
        "http": { "playlist": { "enabled": true } }
    })
}

fn node(rig: &LinkRig, name: &str, ports: Ports, link: Value) -> LinkNode {
    LinkNode::start_full(
        rig.root(),
        name,
        ports,
        link,
        streams(),
        &json!(["api", "play"]),
        &extra(),
        &FAKE,
    )
}

/// A request on the API; the reply's status and JSON.
fn call(n: &LinkNode, method: &str, path: &str, body: Option<&Value>) -> (u16, Value) {
    let r = send(n.api(), method, path, body, &[]).expect("the API answers");
    (r.status, r.json())
}

fn ids(list: &Value) -> Vec<String> {
    list.as_array()
        .map(|l| {
            l.iter()
                .filter_map(|s| s["id"].as_str().map(str::to_owned))
                .collect()
        })
        .unwrap_or_default()
}

fn running(n: &LinkNode) -> bool {
    n.data("/api/v1/transcoders/tv~transcode")["state"] == "running"
}

#[test]
fn an_inline_stream_is_one_stream_in_the_api() {
    let rig = LinkRig::new("inline-api");
    let n = node(&rig, "n", Ports::new(), json!({}));
    wait_until("the worker runs", LONG, || running(&n));
    wait_until("the stream is on air", LONG, || {
        n.data("/api/v1/streams")
            .as_array()
            .and_then(|l| l.iter().find(|r| r["id"] == "tv").cloned())
            .is_some_and(|r| r["status"] == "onair")
    });

    // The list shows the stream once, with its transcoding and the input of its source part.
    let rows = n.data("/api/v1/streams");
    assert_eq!(ids(&rows), ["tv", "plain"], "{rows}");
    let tv = rows[0].clone();
    assert_eq!(tv["transcode"]["state"], "running", "{tv}");
    assert_eq!(tv["transcode"]["renditions"], 2, "{tv}");
    assert_eq!(tv["active_input"]["id"], "f", "{tv}");
    assert_eq!(tv["inputs_total"], 1, "{tv}");
    assert!(tv.get("part_of").is_none(), "{tv}");
    assert!(rows[1].get("transcode").is_none());

    // With `parts=true` the parts are listed and marked.
    let all = n.data("/api/v1/streams?parts=true");
    let all_ids = ids(&all);
    for id in ["tv", "plain", "tv~source", "tv~sd"] {
        assert!(all_ids.iter().any(|x| x == id), "{id}: {all_ids:?}");
    }
    let source = all
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["id"] == "tv~source")
        .unwrap();
    assert_eq!(source["part_of"], "tv");
    assert_eq!(source["role"], "source");

    // The composed status.
    let status = n.data("/api/v1/streams/tv/status");
    assert_eq!(status["summary"]["id"], "tv");
    assert_eq!(ids(&status["inputs"]), ["f"], "{}", status["inputs"]);
    assert_eq!(status["transcode"]["state"], "running");
    let parts: Vec<(String, String)> = status["parts"]
        .as_array()
        .unwrap()
        .iter()
        .map(|p| {
            (
                p["id"].as_str().unwrap().to_owned(),
                p["role"].as_str().unwrap().to_owned(),
            )
        })
        .collect();
    assert_eq!(
        parts,
        [
            ("tv".to_owned(), "rendition".to_owned()),
            ("tv~source".to_owned(), "source".to_owned()),
            ("tv~sd".to_owned(), "rendition".to_owned()),
        ]
    );
    let outputs = status["outputs"].as_array().unwrap();
    let orig = outputs.iter().find(|o| o["id"] == "orig").expect("orig");
    assert_eq!(orig["rendition"], "source", "{orig}");
    assert_eq!(
        outputs.iter().filter(|o| o["id"] == "hls").count(),
        1,
        "the ladder copies are not outputs of their own: {outputs:?}"
    );

    // `?part=` reads one part; unknown parts and streams without parts are refused.
    let part = n.data("/api/v1/streams/tv/status?part=source");
    assert_eq!(part["summary"]["id"], "tv~source");
    assert_eq!(part["summary"]["part_of"], "tv");
    assert_eq!(
        n.data("/api/v1/streams/tv/status?part=sd")["summary"]["id"],
        "tv~sd"
    );
    let (code, body) = call(&n, "GET", "/api/v1/streams/tv/status?part=xx", None);
    assert_eq!(
        (code, body["error"]["code"].clone()),
        (404, json!("part_not_found"))
    );
    let (code, body) = call(&n, "GET", "/api/v1/streams/plain/status?part=source", None);
    assert_eq!(
        (code, body["error"]["code"].clone()),
        (400, json!("not_transcoded"))
    );
    // Read-only by internal id.
    assert_eq!(
        n.data("/api/v1/streams/tv~sd/status")["summary"]["id"],
        "tv~sd"
    );
    let (code, _) = call(&n, "GET", "/api/v1/streams/tv/psi?input=f", None);
    assert_eq!(code, 200);
    let (code, body) = call(&n, "GET", "/api/v1/streams/tv/pids?part=sd", None);
    assert_eq!(code, 200, "{body}");
    assert_eq!(body["data"]["stream"], "tv");

    // The transcoding of the stream and the transcoders of both kinds.
    let t = n.data("/api/v1/streams/tv/transcode");
    assert_eq!(t["kind"], "inline", "{t}");
    assert_eq!(t["stream"], "tv");
    assert_eq!(t["transcoder"]["kind"], "inline");
    assert_eq!(t["transcoder"]["stream"], "tv");
    let renditions: Vec<(Value, Value, Value)> = t["renditions"]
        .as_array()
        .unwrap()
        .iter()
        .map(|r| (r["id"].clone(), r["stream"].clone(), r["primary"].clone()))
        .collect();
    assert_eq!(
        renditions,
        [
            (json!("hd"), json!("tv"), json!(true)),
            (json!("sd"), json!("tv~sd"), json!(false))
        ]
    );
    let (code, body) = call(&n, "GET", "/api/v1/streams/plain/transcode", None);
    assert_eq!(
        (code, body["error"]["code"].clone()),
        (404, json!("not_transcoded"))
    );
    let list = n.data("/api/v1/transcoders");
    let entry = list
        .as_array()
        .unwrap()
        .iter()
        .find(|t| t["id"] == "tv~transcode")
        .expect("the inline transcoder is listed");
    assert_eq!(entry["kind"], "inline");
    assert_eq!(entry["stream"], "tv");
    let (code, body) = call(&n, "GET", "/api/v1/streams/tv/transcode/burn", None);
    assert_eq!(code, 200, "{body}");
    let caps = n.data_slow("/api/v1/transcoding/capabilities");
    assert_eq!(caps["separate_streams"]["offered"], false, "{caps}");
    assert_eq!(caps["separate_streams"]["setting"], false, "{caps}");

    // Writes to a part are refused, naming the stream.
    let stream_body = json!({ "revision": "0000000000000000", "inputs": [file("f")] });
    for (method, path, body) in [
        ("PUT", "/api/v1/streams/tv~sd", Some(&stream_body)),
        ("PATCH", "/api/v1/streams/tv~source", Some(&stream_body)),
        (
            "DELETE",
            "/api/v1/streams/tv~sd",
            Some(&json!({ "revision": "0000000000000000" })),
        ),
        (
            "POST",
            "/api/v1/streams/tv~sd/enable",
            Some(&json!({ "revision": "0000000000000000" })),
        ),
        (
            "POST",
            "/api/v1/streams/tv~sd/disable",
            Some(&json!({ "revision": "0000000000000000" })),
        ),
        (
            "POST",
            "/api/v1/streams/tv~sd/rename",
            Some(&json!({ "revision": "0000000000000000", "id": "x" })),
        ),
        ("POST", "/api/v1/streams/tv~source/restart", None),
        (
            "POST",
            "/api/v1/streams/tv~source/input",
            Some(&json!({ "auto": true })),
        ),
        (
            "POST",
            "/api/v1/streams/tv~source/scte35",
            Some(&json!({ "type": "out", "duration_s": 30 })),
        ),
        (
            "POST",
            "/api/v1/streams/tv~sd/plan?action=patch",
            Some(&json!({ "name": "x" })),
        ),
        (
            "POST",
            "/api/v1/transcoders/tv~transcode/convert/inline",
            None,
        ),
    ] {
        let (code, reply) = call(&n, method, path, body);
        assert_eq!(code, 409, "{method} {path}: {reply}");
        assert_eq!(
            reply["error"]["code"], "managed_by_stream",
            "{method} {path}: {reply}"
        );
        assert!(
            reply["error"]["message"]
                .as_str()
                .unwrap()
                .contains("stream 'tv'"),
            "{reply}"
        );
    }

    // Actions on the stream reach its parts: manual input selection goes to the source part,
    // a restart restarts the whole group, the worker restarts on its own route.
    let (code, body) = call(
        &n,
        "POST",
        "/api/v1/streams/tv/input",
        Some(&json!({ "input": "f" })),
    );
    assert_eq!(code, 200, "{body}");
    assert_eq!(body["data"]["input"], "f", "{body}");
    let (code, body) = call(&n, "POST", "/api/v1/streams/tv/restart", None);
    assert_eq!(code, 200, "{body}");
    let (code, body) = call(&n, "POST", "/api/v1/streams/tv/transcode/restart", None);
    assert_eq!(code, 200, "{body}");
    let (code, _) = call(&n, "POST", "/api/v1/streams/plain/transcode/restart", None);
    assert_eq!(code, 404);

    // A plan of a change of the renditions restarts only the worker; a new backup input is
    // taken by the running parts, and the plan says what each part does.
    let patch = json!({ "transcode": { "renditions": [rendition("hd", 720, 2000), rendition("sd", 360, 900)] } });
    let (code, plan) = call(
        &n,
        "POST",
        "/api/v1/streams/tv/plan?action=patch",
        Some(&patch),
    );
    assert_eq!(code, 200, "{plan}");
    let items = plan["data"]["items"].as_array().unwrap();
    let item = items
        .iter()
        .find(|i| i["id"] == "tv")
        .unwrap_or_else(|| panic!("{plan}"));
    assert_eq!(item["action"], "restart_transcoder", "{plan}");
    assert!(
        items
            .iter()
            .all(|i| !i["id"].as_str().unwrap().contains('~')),
        "{plan}"
    );
    let patch = json!({ "inputs": [file("f"), file("g")] });
    let (code, plan) = call(
        &n,
        "POST",
        "/api/v1/streams/tv/plan?action=patch",
        Some(&patch),
    );
    assert_eq!(code, 200, "{plan}");
    let item = plan["data"]["items"]
        .as_array()
        .unwrap()
        .iter()
        .find(|i| i["id"] == "tv")
        .cloned()
        .expect("an item of the stream");
    // A new backup input reaches the running parts without a restart.
    assert_eq!(item["action"], "reconcile_inputs", "{plan}");
    assert_eq!(item["interrupts"], false, "{plan}");
    let text = item["description"].as_str().unwrap();
    assert!(
        text.contains("the source part updates its inputs while it runs"),
        "{text}"
    );
    assert!(!text.contains('~'), "{text}");

    // No listing names an internal id.
    wait_until("the EIT source is known", LONG, || {
        n.data("/api/v1/epg/sources")
            .as_array()
            .is_some_and(|l| !l.is_empty())
    });
    for path in [
        "/api/v1/streams",
        "/api/v1/epg/sources",
        "/api/v1/sessions",
        "/api/v1/dvr",
        "/api/v1/sources",
        "/api/v1/multiplexes",
        "/api/v1/stats/summary",
        "/api/v1/system",
        "/playlist.m3u8",
        "/playlist.m3u8?type=ts",
    ] {
        let r = get(
            n.api(),
            path,
            &[("authorization", support::test_auth::BEARER)],
        )
        .expect("answers");
        assert!(r.status < 500, "{path}: {}", r.status);
        assert!(
            !r.body.contains('~'),
            "{path} names an internal id: {}",
            r.body
        );
    }
    let epg = n.data("/api/v1/epg/sources");
    assert_eq!(epg[0]["location"], "stream tv", "{epg}");
    let playlist = get(n.api(), "/playlist.m3u8", &[]).expect("answers").body;
    assert!(playlist.contains("/hls/tv/index.m3u8"), "{playlist}");
}

#[test]
fn a_peer_with_all_streams_sees_only_the_stream() {
    let rig = LinkRig::new("inline-api-link");
    let up_ports = Ports::new();
    let up = node(
        &rig,
        "up",
        up_ports,
        json!({ "peers": [{ "id": "edge", "key": KEY, "streams": "all" }] }),
    );
    let edge = LinkNode::start_full(
        rig.root(),
        "edge",
        Ports::new(),
        json!({ "upstreams": [upstream("up", up_ports, "edge", KEY)] }),
        json!([]),
        &json!(["api", "play"]),
        &json!({}),
        &[],
    );
    wait_until("the worker runs", LONG, || running(&up));
    let mut catalogue = Value::Null;
    wait_until("the peer reads the catalogue", LONG, || {
        catalogue = edge.data("/api/v1/link/upstreams/up/catalogue");
        catalogue.to_string().contains("\"tv\"")
    });
    let text = catalogue.to_string();
    assert!(text.contains("\"plain\""), "{text}");
    assert!(!text.contains('~'), "the catalogue names a part: {text}");
}
