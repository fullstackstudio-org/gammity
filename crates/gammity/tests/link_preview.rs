//! The mirrored preview over the gammity link (AD-72 point 7, task 15L.7), with two real
//! processes on loopback: the origin makes pictures (with a stand-in `ffmpeg` that prints a
//! fixed JPEG, so the test needs no real one), the edge has **no ffmpeg at all**
//! (`settings.ffmpeg_path` points at a file that does not exist) and still serves the origin's
//! picture, for a stream that only has a `gammity` input (the output is derived) and for one
//! with an explicit `source: "link"` output. When the origin drops its preview output the edge
//! answers `preview_disabled` within five seconds, and nothing restarts.

#![allow(clippy::unwrap_used, clippy::expect_used)]

mod support;

use std::io::{Read, Write};
use std::net::{SocketAddr, TcpStream};
use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::time::Duration;

use serde_json::{Value, json};
use support::link::{KEY_A, LinkNode, LinkRig, Ports, fixture, peer, upstream, wait_until};

const SECS_30: Duration = Duration::from_secs(30);

/// The picture the origin's stand-in `ffmpeg` prints: a JPEG as far as the markers go.
const PICTURE: &[u8] = &[
    0xFF, 0xD8, 0xFF, 0xFE, 0x00, 0x08, b'l', b'i', b'n', b'k', 0xFF, 0xD9,
];

struct Reply {
    status: u16,
    headers: Vec<(String, String)>,
    body: Vec<u8>,
}

impl Reply {
    fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(n, _)| n == name)
            .map(|(_, v)| v.as_str())
    }

    fn text(&self) -> String {
        String::from_utf8_lossy(&self.body).into_owned()
    }
}

/// A plain HTTP/1.1 `GET` whose body may be binary.
fn fetch(addr: SocketAddr, path: &str, headers: &[(&str, &str)]) -> Reply {
    let mut stream = TcpStream::connect_timeout(&addr, Duration::from_secs(2)).unwrap();
    stream
        .set_read_timeout(Some(Duration::from_secs(10)))
        .unwrap();
    let mut head = format!("GET {path} HTTP/1.1\r\nHost: 127.0.0.1\r\nConnection: close\r\n");
    for (n, v) in headers {
        head.push_str(&format!("{n}: {v}\r\n"));
    }
    // The API needs the test token; play routes ignore it.
    if path.starts_with("/api/") {
        head.push_str(&format!(
            "Authorization: {}\r\n",
            support::test_auth::BEARER
        ));
    }
    head.push_str("\r\n");
    stream.write_all(head.as_bytes()).unwrap();
    let mut raw = Vec::new();
    let _ = stream.read_to_end(&mut raw);
    let split = raw
        .windows(4)
        .position(|w| w == b"\r\n\r\n")
        .expect("a complete answer");
    let text = String::from_utf8_lossy(&raw[..split]).into_owned();
    let mut lines = text.lines();
    let status = lines
        .next()
        .and_then(|l| l.split(' ').nth(1))
        .and_then(|s| s.parse().ok())
        .unwrap_or(0);
    Reply {
        status,
        headers: lines
            .filter_map(|l| l.split_once(':'))
            .map(|(n, v)| (n.trim().to_ascii_lowercase(), v.trim().to_owned()))
            .collect(),
        body: raw[split + 4..].to_vec(),
    }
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

fn looping_input(id: &str) -> Value {
    json!({ "type": "file", "id": id, "path": fixture("h264_aac_spts.ts"), "loop": true })
}

#[test]
fn an_edge_without_ffmpeg_shows_the_picture_of_the_origin() {
    let rig = LinkRig::new("preview");
    let (pa, pb) = (Ports::new(), Ports::new());
    let a = LinkNode::start_full(
        rig.root(),
        "a",
        pa,
        json!({ "peers": [peer("b", KEY_A)] }),
        json!([{
            "id": "cam",
            "inputs": [looping_input("main")],
            "outputs": [
                { "type": "link", "id": "link" },
                { "type": "preview", "id": "pv", "mode": "enabled", "interval_s": 2 }
            ]
        }]),
        &json!(["api"]),
        &json!({ "settings": { "ffmpeg_path": stand_in_ffmpeg(rig.root()) } }),
        &[],
    );
    let missing = rig.root().join("no-ffmpeg-here");
    let b = LinkNode::start_full(
        rig.root(),
        "b",
        pb,
        json!({ "upstreams": [upstream("a", pa, "b", KEY_A)] }),
        json!([
            // No preview output of its own: the derivation adds one.
            { "id": "auto", "inputs": [
                { "type": "gammity", "id": "g", "from": ["a"], "stream": "cam" }
            ] },
            // An explicit relay.
            { "id": "explicit",
              "inputs": [{ "type": "gammity", "id": "g", "from": ["a"], "stream": "cam" }],
              "outputs": [{ "type": "preview", "id": "pv", "source": "link" }] }
        ]),
        &json!(["api", "play"]),
        &json!({ "settings": { "ffmpeg_path": missing.display().to_string() } }),
        &[],
    );

    // The picture of the origin arrives at both streams of the edge, whose own ffmpeg does
    // not exist: it can only have come over the link.
    for path in ["/preview/auto.jpg", "/preview/explicit.jpg"] {
        wait_until(&format!("B serves {path}"), SECS_30, || {
            let r = fetch(b.api(), path, &[]);
            r.status == 200 && r.body == PICTURE
        });
    }
    let reply = fetch(b.api(), "/preview/auto.jpg", &[]);
    assert_eq!(reply.header("content-type"), Some("image/jpeg"));
    // The derived output is marked as such, and the row shows the picture as ready (the rows
    // are a snapshot of the last second).
    wait_until("the row shows the picture", Duration::from_secs(5), || {
        b.row("auto")["preview"]["state"] == "ready"
    });
    let row = b.row("auto");
    assert_eq!(row["preview"]["mode"], "on_demand", "{row}");
    let derived = row["derived"].to_string();
    assert!(derived.contains("preview"), "{row}");
    // The API route of the dashboard serves it too.
    let api = fetch(b.api(), "/api/v1/streams/auto/preview.jpg", &[]);
    assert_eq!((api.status, api.body.as_slice()), (200, PICTURE));

    // A conditional request: 304 without a body.
    let etag = reply.header("etag").expect("an etag").to_owned();
    let again = fetch(b.api(), "/preview/auto.jpg", &[("if-none-match", &etag)]);
    assert_eq!(again.status, 304, "{}", again.text());
    assert!(again.body.is_empty());

    // The origin drops its preview output: nothing restarts there or on the edge...
    let reconnects = b.input("explicit", "g")["reconnects"].clone();
    a.edit(|config| {
        config["streams"][0]["outputs"] = json!([{ "type": "link", "id": "link" }]);
    });
    // ...and the edge says so within five seconds, with the code of a disabled preview.
    let waited = wait_until("B says preview_disabled", Duration::from_secs(5), || {
        let r = fetch(b.api(), "/preview/explicit.jpg", &[]);
        r.status == 404 && r.text().starts_with("preview_disabled")
    });
    assert!(waited < Duration::from_secs(5), "{waited:?}");
    // The derived output goes away with the descriptor's preview block.
    wait_until(
        "B drops the derived output",
        Duration::from_secs(10),
        || {
            let r = fetch(b.api(), "/preview/auto.jpg", &[]);
            r.status == 404
        },
    );
    assert_eq!(
        b.input("explicit", "g")["reconnects"],
        reconnects,
        "the pull of the stream was not restarted"
    );
    // Removing an output reconciles the outputs only; the status row is a snapshot of the last
    // second, so give it a moment under load.
    wait_until("both streams stay on air", Duration::from_secs(5), || {
        b.on_air("explicit") && b.on_air("auto")
    });
    // The origin kept running too.
    assert!(a.on_air("cam"));

    // And back: a preview output at the origin brings the picture again, without a restart.
    a.edit(|config| {
        config["streams"][0]["outputs"] = json!([
            { "type": "link", "id": "link" },
            { "type": "preview", "id": "pv", "mode": "enabled", "interval_s": 2 }
        ]);
    });
    wait_until("B has the picture again", SECS_30, || {
        let r = fetch(b.api(), "/preview/explicit.jpg", &[]);
        r.status == 200 && r.body == PICTURE
    });
    assert_eq!(b.input("explicit", "g")["reconnects"], reconnects);
}
