//! The descriptor, the catalogue and the watch of the gammity link (AD-72, task 15L.3), in
//! process against a real engine.
//!
//! The leak test plants a unique marker in every place of a config that must never reach a
//! link peer (keys, passwords, tokens, input URLs and headers, backend
//! URLs, file paths, other peers' ids, streams
//! outside the grant) and scans **every** answer of `/link/v1/` for each of them, for every
//! peer and every share combination, including the refusals and the unauthorised answers.
//! Positive controls make sure the scan could find something: what a peer may read does
//! appear.

#![allow(clippy::unwrap_used, clippy::expect_used)]

mod common;

use std::sync::Mutex;
use std::time::{Duration, Instant};

use argon2::password_hash::PasswordHasher;
use argon2::{Algorithm, Argon2, Params, Version};
use axum::http::{Method, StatusCode};
use common::{Server, fixture};
use gammity_api::peer::auth::{
    LINK, NODE_HEADER, NONCE_HEADER, RequestFacts, SIGNATURE_HEADER, SigningKeys, TIMESTAMP_HEADER,
    body_hash, new_nonce, now_ms,
};
use gammity_api::peer::client::{Call, FetchError, PeerClient};
use serde_json::Value;

// Test keys only. Every one carries a marker.
const EDGE_KEY: &str = "KEYMARK-edge-0123456789abcdef-0123456789";
const EDGE_OLD_KEY: &str = "KEYMARK-edge-old-0123456789abcdef-0123456";
const PARTNER_KEY: &str = "KEYMARK-partner-0123456789abcdef-01234567";
const NARROW_KEY: &str = "KEYMARK-narrow-0123456789abcdef-012345678";
const OFF_KEY: &str = "KEYMARK-off-0123456789abcdef-0123456789ab";

/// Peer ids; the markers are in the ids themselves.
const EDGE: &str = "edgemark";
const PARTNER: &str = "partnermark";
const NARROW: &str = "narrowmark";
const OFF: &str = "offmark";

/// Never in any link answer, for any peer.
const SECRETS: [&str; 13] = [
    "KEYMARK",
    "INPUTHOSTMARK",
    "INPUTQUERYMARK",
    "HEADERMARK",
    "BACKENDTOKENMARK",
    "BACKENDURLMARK",
    "BACKENDHEADERMARK",
    "LOGOPATHMARK",
    "DVRPATHMARK",
    "STATICUSERMARK",
    "$argon2",
    "password",
    "api_token",
];

/// Never in the answers to the peers that do not see the stream.
const NOT_SHARED: [&str; 2] = ["hidden-stream-marker", "HIDDENDESCMARK"];

fn hash(text: &str) -> String {
    let params = Params::new(8, 1, 1, None).unwrap();
    Argon2::new(Algorithm::Argon2id, Version::V0x13, params)
        .hash_password(text.as_bytes())
        .unwrap()
        .to_string()
}

fn input() -> String {
    format!(
        r#"[{{ "type": "file", "id": "f", "path": "{}" }}]"#,
        fixture("h264_aac_spts.ts")
    )
}

/// A config with a marker in every place a secret, an address or a path can live.
fn config(token_hash: &str, link_output: &str, dvr: &str) -> String {
    let input = input();
    format!(
        r#"{{ "version": 1,
          "users": [{{ "name": "ann", "role": "admin", "password_hash": "{user}" }}],
          "api_tokens": [{{ "name": "ci", "role": "operator", "token_hash": "{token_hash}" }}],
          "settings": {{ "dvr": {{ "dir": "{dvr}" }} }},
          "auth": {{ "backends": [
            {{ "type": "static", "id": "list", "tokens": [ {{ "token": "BACKENDTOKENMARK-0123456789" }} ],
               "users": [ {{ "name": "STATICUSERMARK", "password": "BACKENDTOKENMARK-pw" }} ] }},
            {{ "type": "http", "id": "php", "url": "https://BACKENDURLMARK.invalid/auth",
               "headers": {{ "X-Key": "BACKENDHEADERMARK-0123456789" }} }} ] }},
          "link": {{ "id": "origin", "peers": [
            {{ "id": "{EDGE}", "key": "{EDGE_KEY}", "previous_key": "{EDGE_OLD_KEY}" }},
            {{ "id": "{PARTNER}", "key": "{PARTNER_KEY}", "streams": "all",
               "share": ["ts", "meta", "epg", "preview", "dvr", "dvr_mirror"] }},
            {{ "id": "{NARROW}", "key": "{NARROW_KEY}", "share": ["ts"] }},
            {{ "id": "{OFF}", "key": "{OFF_KEY}", "enabled": false }} ] }},
          "streams": [
            {{ "id": "ch1", "name": "Channel 1", "description": "The first channel", "category": "tv",
               "tags": ["hd"], "tvg_id": "ch1.example", "logo": "https://cdn.example.net/ch1.png",
               "inputs": {input},
               "dvr": {{ "retention_h": 1 }},
               "play": {{ "backend": "php" }},
               "outputs": [ {link_output}, {{ "type": "http_ts", "id": "http" }} ] }},
            {{ "id": "ch2", "name": "Channel 2", "category": "radio", "image": "/srv/logos/LOGOPATHMARK.png",
               "on_demand": {{ "idle_timeout_s": 1 }},
               "inputs": [ {{ "type": "http", "id": "up", "url": "http://INPUTHOSTMARK.invalid/live?key=INPUTQUERYMARK",
                              "headers": {{ "X-Token": "HEADERMARK-0123456789" }} }} ],
               "outputs": [ {{ "type": "link", "id": "link" }} ] }},
            {{ "id": "hidden-stream-marker", "description": "HIDDENDESCMARK", "inputs": {input},
               "outputs": [ {{ "type": "http_ts", "id": "http" }} ] }}
          ] }}"#,
        user = hash("password-not-used-in-these-tests"),
    )
}

const LINK_OUTPUT: &str = r#"{ "type": "link", "id": "link" }"#;

/// `text` with the peers written as downstream nodes (`nodes[]`) when `nodes` is set.
fn spelled(text: String, nodes: bool) -> String {
    if !nodes {
        return text;
    }
    let mut doc: Value = serde_json::from_str(&text).unwrap();
    let peers = doc["link"]
        .as_object_mut()
        .unwrap()
        .shift_remove("peers")
        .unwrap();
    let nodes: Vec<Value> = peers
        .as_array()
        .unwrap()
        .iter()
        .map(|p| {
            let mut n = serde_json::Map::new();
            n.insert("relation".to_owned(), "downstream".into());
            n.extend(p.as_object().unwrap().clone());
            Value::Object(n)
        })
        .collect();
    doc["nodes"] = Value::Array(nodes);
    serde_json::to_string_pretty(&doc).unwrap()
}

fn keys(secret: &str) -> SigningKeys {
    SigningKeys::single(LINK, secret.as_bytes())
}

fn key_of(peer: &str) -> &'static str {
    match peer {
        EDGE => EDGE_KEY,
        PARTNER => PARTNER_KEY,
        NARROW => NARROW_KEY,
        _ => OFF_KEY,
    }
}

/// The signing headers of a GET of `path` by `sender` to `audience`.
fn signed(keys: &SigningKeys, sender: &str, audience: &str, path: &str) -> Vec<(String, String)> {
    let nonce = new_nonce().unwrap();
    let h = keys.sign_request(
        sender,
        &RequestFacts {
            method: "GET",
            path_and_query: path,
            body_hash: &body_hash(b""),
            audience,
            range: "",
            if_none_match: "",
        },
        now_ms(),
        &nonce,
    );
    vec![
        (NODE_HEADER.to_owned(), h.node),
        (TIMESTAMP_HEADER.to_owned(), h.timestamp),
        (NONCE_HEADER.to_owned(), h.nonce),
        (SIGNATURE_HEADER.to_owned(), h.signature),
    ]
}

/// One answer a peer got, for the scan.
struct Seen {
    peer: String,
    what: String,
    text: String,
}

struct Rig {
    server: Server,
    app: axum::Router,
    base: String,
    seen: Mutex<Vec<Seen>>,
    dvr: String,
    /// The peers are written in `nodes[]`.
    nodes: bool,
    /// The API token of the config (`api_tokens`), for `/api/v1/`.
    token: String,
}

impl Rig {
    async fn start(tag: &str) -> Self {
        Self::start_as(tag, false).await
    }

    async fn start_as(tag: &str, nodes: bool) -> Self {
        let (token, token_hash) = gammity_api::auth::new_api_token().unwrap();
        let dvr = std::env::temp_dir()
            .join(format!("gammity-DVRPATHMARK-{tag}-{}", std::process::id()))
            .display()
            .to_string();
        let _ = std::fs::remove_dir_all(&dvr);
        let server =
            Server::start(tag, &spelled(config(&token_hash, LINK_OUTPUT, &dvr), nodes)).await;
        let app = server
            .app
            .clone()
            .merge(gammity_api::link::peer_router(server.api.clone()));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        tokio::spawn(gammity_api::serve_router(
            listener,
            server.cancel.clone(),
            app.clone(),
        ));
        let rig = Self {
            server,
            app,
            base,
            seen: Mutex::new(Vec::new()),
            dvr,
            nodes,
            token,
        };
        rig.wait_for(
            "ch1 on air and recording",
            |d| d["state"]["on_air"] == true && d["dvr"]["state"] == "recording",
            "ch1",
        )
        .await;
        rig
    }

    /// Polls the descriptor of `id` as the partner until `ok`.
    async fn wait_for(&self, what: &str, ok: impl Fn(&Value) -> bool, id: &str) {
        let deadline = Instant::now() + Duration::from_secs(20);
        loop {
            if let Ok(d) = self.json(PARTNER, &format!("/link/v1/streams/{id}")).await
                && ok(&d)
            {
                return;
            }
            assert!(Instant::now() < deadline, "never saw {what}");
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    }

    fn client(peer: &str) -> PeerClient {
        PeerClient::new(LINK, peer, None).unwrap()
    }

    /// A verified GET as `peer`; the answer is recorded for the scan.
    async fn get(
        &self,
        peer: &str,
        path: &str,
    ) -> Result<gammity_api::peer::client::Fetched, FetchError> {
        let k = keys(key_of(peer));
        let r = Self::client(peer)
            .get(&Call {
                keys: std::sync::Arc::new(k),
                peer: "origin",
                base_url: &self.base,
                path,
                limit: 4 << 20,
                timeout: Duration::from_secs(30),
            })
            .await;
        if let Ok(f) = &r {
            self.seen.lock().unwrap().push(Seen {
                peer: peer.to_owned(),
                what: path.to_owned(),
                text: String::from_utf8_lossy(&f.body).into_owned(),
            });
        }
        r
    }

    async fn json(&self, peer: &str, path: &str) -> Result<Value, FetchError> {
        let f = self.get(peer, path).await?;
        serde_json::from_slice(&f.body).map_err(|e| FetchError::Unreachable(e.to_string()))
    }

    /// A raw signed GET through the router (so refusals can be read too); recorded.
    async fn raw(&self, peer: &str, sender_key: &str, path: &str, ip: &str) -> common::Reply {
        let headers = signed(&keys(sender_key), peer, "origin", path);
        let pairs: Vec<(&str, &str)> = headers
            .iter()
            .map(|(k, v)| (k.as_str(), v.as_str()))
            .collect();
        let r = self
            .server
            .call_to(&self.app, Method::GET, path, ip, &pairs)
            .await;
        self.seen.lock().unwrap().push(Seen {
            peer: peer.to_owned(),
            what: format!("raw {path}"),
            text: r.text.clone(),
        });
        r
    }

    /// Every id of the catalogue of `peer`, following the pages.
    async fn catalogue_ids(&self, peer: &str, limit: usize) -> Vec<String> {
        let mut ids = Vec::new();
        let mut path = format!("/link/v1/catalogue?limit={limit}");
        loop {
            let page = self.json(peer, &path).await.unwrap();
            ids.extend(
                page["streams"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .map(|s| s["id"].as_str().unwrap().to_owned()),
            );
            match page["next"].as_str() {
                Some(next) => path = format!("/link/v1/catalogue?limit={limit}&cursor={next}"),
                None => return ids,
            }
        }
    }

    /// A watch cursor after which nothing moves for a moment (the first seconds of a stream
    /// still raise the bitrate hint).
    async fn settled(&self, peer: &str) -> u64 {
        for _ in 0..15 {
            let cursor = self.json(peer, "/link/v1/catalogue").await.unwrap()["cursor"]
                .as_u64()
                .unwrap();
            let w = self
                .json(peer, &format!("/link/v1/watch?cursor={cursor}&wait=2"))
                .await
                .unwrap();
            if w["streams"].as_array().unwrap().is_empty() {
                return cursor;
            }
        }
        panic!("the streams never settled");
    }

    /// The config text with `link_output` on `ch1` (the token hash of the run is kept).
    fn config_text(&self, link_output: &str) -> String {
        let current: Value =
            serde_json::from_str(&std::fs::read_to_string(&self.server.path).unwrap()).unwrap();
        let token_hash = current["api_tokens"][0]["token_hash"].as_str().unwrap();
        spelled(config(token_hash, link_output, &self.dvr), self.nodes)
    }

    fn rewrite(&self, link_output: &str) {
        self.server.write_config(&self.config_text(link_output));
        let outcome = self.server.store.reload();
        assert!(
            !matches!(outcome, gammity_config::ReloadOutcome::Invalid(_)),
            "{outcome:?}"
        );
    }
}

fn assert_no(text: &str, markers: &[&str], who: &str, what: &str) {
    for m in markers {
        assert!(
            !text.contains(m),
            "{m:?} leaked to {who} in {what}:\n{text}"
        );
    }
}

#[tokio::test]
async fn no_link_answer_carries_a_secret_an_address_a_path_or_what_is_not_shared() {
    scan_every_answer("link-leak", false).await;
}

/// The same with the peers written as downstream nodes (`nodes[]`).
#[tokio::test]
async fn no_link_answer_leaks_with_the_peers_written_as_nodes() {
    scan_every_answer("link-leak-nodes", true).await;
}

async fn scan_every_answer(tag: &str, nodes: bool) {
    let rig = Rig::start_as(tag, nodes).await;
    let others = |me: &str| -> Vec<&'static str> {
        [EDGE, PARTNER, NARROW, OFF]
            .into_iter()
            .filter(|p| *p != me)
            .collect()
    };

    for peer in [EDGE, PARTNER, NARROW] {
        // hello, the catalogue in pages of one and of everything, every descriptor (also of
        // streams the peer must not see and of one that does not exist), the watch.
        rig.get(peer, "/link/v1/hello").await.unwrap();
        let ids = rig.catalogue_ids(peer, 1).await;
        assert_eq!(ids, rig.catalogue_ids(peer, 500).await, "{peer}");
        for id in ["ch1", "ch2", "hidden-stream-marker", "nope"] {
            let _ = rig.get(peer, &format!("/link/v1/streams/{id}")).await;
        }
        let first = rig.json(peer, "/link/v1/catalogue").await.unwrap();
        let cursor = first["cursor"].as_u64().unwrap();
        rig.json(peer, &format!("/link/v1/watch?cursor={cursor}&wait=0"))
            .await
            .unwrap();
        // The cursor 0 is a reset.
        let reset = rig
            .json(peer, "/link/v1/watch?cursor=0&wait=0")
            .await
            .unwrap();
        assert_eq!(reset["reset"], true, "{peer}: {reset}");
        // The pulls of streams outside the grant are not found (the same as unknown ones).
        let _ = rig
            .get(peer, "/link/v1/streams/hidden-stream-marker/ts")
            .await;
    }

    // The same through changes: a rename and a stream that leaves the grant.
    let cursor = rig.json(EDGE, "/link/v1/catalogue").await.unwrap()["cursor"]
        .as_u64()
        .unwrap();
    rig.rewrite(r#"{ "type": "link", "id": "link", "enabled": false }"#);
    let mut tries = 0;
    let removed = loop {
        tries += 1;
        assert!(tries < 10, "ch1 never left the grant");
        let w = rig
            .json(EDGE, &format!("/link/v1/watch?cursor={cursor}&wait=5"))
            .await
            .unwrap();
        if !w["streams"].as_array().unwrap().is_empty() {
            break w;
        }
    };
    assert!(
        removed["streams"]
            .as_array()
            .unwrap()
            .iter()
            .any(|s| s["id"] == "ch1" && s["removed"] == true),
        "{removed}"
    );

    // Refusals: unknown peer, bad signature, a disabled peer, an address ... and the unknown
    // paths of a good peer.
    for (peer, key) in [("ghostmark", EDGE_KEY), (EDGE, NARROW_KEY), (OFF, OFF_KEY)] {
        let r = rig.raw(peer, key, "/link/v1/catalogue", "192.0.2.10").await;
        assert_eq!(r.status, StatusCode::UNAUTHORIZED, "{peer}");
    }
    for path in [
        "/link/v1/nope",
        "/link/v1/streams/ch1/dvr/x.ts",
        "/link/v1/streams",
    ] {
        rig.raw(EDGE, EDGE_KEY, path, "192.0.2.10").await;
    }

    let seen = rig.seen.lock().unwrap();
    assert!(seen.len() > 40, "only {} answers were scanned", seen.len());
    for s in seen.iter() {
        let who = format!("{} ({})", s.peer, s.what);
        assert_no(&s.text, &SECRETS, &who, &s.what);
        assert_no(&s.text, &others(&s.peer), &who, &s.what);
        // Only the partner may know the stream that is not linked.
        if s.peer != PARTNER {
            assert_no(&s.text, &NOT_SHARED, &who, &s.what);
        }
    }

    // Positive controls: the scan can find what is shared.
    let all: String = seen
        .iter()
        .map(|s| s.text.as_str())
        .collect::<Vec<_>>()
        .join("\n");
    for expected in [
        "ch1",
        "Channel 1",
        "https://cdn.example.net/ch1.png",
        "hidden-stream-marker",
        "HIDDENDESCMARK",
    ] {
        assert!(all.contains(expected), "the scan never saw {expected:?}");
    }
}

#[tokio::test]
async fn the_descriptor_follows_the_share_the_facilities_and_the_stream() {
    let rig = Rig::start("link-descriptor").await;

    // With peers the link's SRT listener runs on an automatic port (no `link.srt_port`). The
    // descriptor offers SRT only once that listener is bound, so wait for it rather than race
    // the bind.
    rig.wait_for(
        "the SRT transport",
        |d| d["transports"].as_array().is_some_and(|t| t.len() == 2),
        "ch1",
    )
    .await;
    let bearer = format!("Bearer {}", rig.token);
    let reply = rig
        .server
        .call(
            Method::GET,
            "/api/v1/link",
            "127.0.0.1",
            &[("authorization", bearer.as_str())],
        )
        .await;
    assert_eq!(reply.status, StatusCode::OK, "{}", reply.text);
    let link = reply.json()["data"].clone();
    assert_eq!(link["srt"]["automatic"], true, "{link}");
    assert_eq!(link["srt"]["listening"], true, "{link}");
    let srt_port = link["srt"]["port"].as_u64().unwrap();
    assert!(srt_port > 0, "{link}");

    let edge = rig.json(EDGE, "/link/v1/streams/ch1").await.unwrap();
    assert_eq!(edge["v"], 1);
    assert_eq!(edge["instance"].as_str().unwrap().len(), 32, "{edge}");
    assert_eq!(edge["via"], serde_json::json!([edge["instance"]]));
    assert!(edge["generation"].as_u64().unwrap() >= 1);
    assert_eq!(edge["stream"]["name"], "Channel 1");
    assert_eq!(edge["stream"]["category"], "tv");
    assert_eq!(edge["stream"]["tags"], serde_json::json!(["hd"]));
    assert_eq!(edge["stream"]["tvg_id"], "ch1.example");
    assert_eq!(
        edge["stream"]["logo_url"],
        "https://cdn.example.net/ch1.png"
    );
    assert_eq!(edge["state"]["on_air"], true);
    assert_eq!(edge["state"]["on_demand"], false);
    assert!(edge["state"]["since"].as_u64().is_some());
    // The fixture is H.264 + AAC.
    let tracks = edge["service"]["tracks"].as_array().unwrap();
    assert!(
        tracks
            .iter()
            .any(|t| t["kind"] == "video" && t["codec"] == "h264"),
        "{edge}"
    );
    assert!(tracks.iter().any(|t| t["kind"] == "audio"), "{edge}");
    assert_eq!(edge["service"]["scrambled"], false);
    assert_eq!(edge["hints"]["start_s"], 0);
    assert_eq!(edge["hints"]["segment_s"], 6, "the archive segment");
    assert_eq!(edge["transports"][0]["type"], "http_ts");
    assert_eq!(edge["transports"][0]["path"], "/link/v1/streams/ch1/ts");
    // The automatic SRT listener, with the default latency and no passphrase configured.
    assert_eq!(edge["transports"].as_array().unwrap().len(), 2, "{edge}");
    assert_eq!(edge["transports"][1]["type"], "srt", "{edge}");
    assert_eq!(edge["transports"][1]["port"], srt_port, "{edge}");
    assert_eq!(edge["transports"][1]["latency_ms"], 200, "{edge}");
    assert!(edge["transports"][1].get("passphrase").is_none(), "{edge}");
    assert!(
        edge.get("epg").is_none() && edge.get("preview").is_none(),
        "none configured"
    );
    assert_eq!(edge["dvr"]["base"], "/link/v1/streams/ch1/dvr/");
    assert_eq!(edge["dvr"]["mirror"], false, "the raw archive is opt-in");

    // The partner has everything.
    let partner = rig.json(PARTNER, "/link/v1/streams/ch1").await.unwrap();
    assert_eq!(partner["dvr"]["mirror"], true);
    assert!(
        partner["generation"].as_u64() >= edge["generation"].as_u64(),
        "one generation per stream"
    );

    // A transport-only peer gets no metadata and no facilities, but the technical blocks.
    let narrow = rig.json(NARROW, "/link/v1/streams/ch1").await.unwrap();
    assert_eq!(narrow["stream"], serde_json::json!({ "id": "ch1" }));
    assert!(narrow.get("dvr").is_none() && narrow.get("epg").is_none());
    assert!(narrow["service"]["tracks"].is_array() && narrow["hints"].is_object());

    // The on-demand stream is idle and says so; its input URL does not travel.
    let ch2 = rig.json(PARTNER, "/link/v1/streams/ch2").await.unwrap();
    assert_eq!(ch2["state"]["on_air"], false);
    assert_eq!(ch2["state"]["on_demand"], true);
    assert_eq!(ch2["hints"]["start_s"], 10);
    assert!(
        ch2["stream"].get("logo_url").is_none(),
        "the image path does not travel"
    );

    // Streams outside the grant do not exist (the same answer as an unknown stream).
    let key = EDGE_KEY;
    let hidden = rig
        .raw(
            EDGE,
            key,
            "/link/v1/streams/hidden-stream-marker",
            "192.0.2.10",
        )
        .await;
    let nope = rig
        .raw(EDGE, key, "/link/v1/streams/nope-stream", "192.0.2.10")
        .await;
    assert_eq!(hidden.status, StatusCode::NOT_FOUND);
    assert_eq!(hidden.text, nope.text);
    let catalogue = rig.catalogue_ids(EDGE, 500).await;
    assert_eq!(catalogue, ["ch1", "ch2"], "linked streams only");
    assert_eq!(
        rig.catalogue_ids(PARTNER, 500).await,
        ["ch1", "ch2", "hidden-stream-marker"]
    );

    // Conditional fetch: the same generation and share is a 304, a changed one is not.
    let k = keys(EDGE_KEY);
    let call = Call {
        keys: std::sync::Arc::new(k),
        peer: "origin",
        base_url: &rig.base,
        path: "/link/v1/streams/ch1",
        limit: 1 << 20,
        timeout: Duration::from_secs(10),
    };
    let client = Rig::client(EDGE);
    let fetched = client.get(&call).await.unwrap();
    let etag = fetched.etag.clone().expect("an ETag");
    assert!(
        client
            .get_if_none_match(&call, &etag)
            .await
            .unwrap()
            .is_none(),
        "304"
    );
    let other = client.get_if_none_match(&call, "\"0-0\"").await.unwrap();
    assert!(other.is_some(), "another tag gets the document");

    // Changing the name moves the generation, once.
    let before = edge["generation"].as_u64().unwrap();
    rig.server.write_config(
        &rig.config_text(LINK_OUTPUT)
            .replace("\"Channel 1\"", "\"Channel One\""),
    );
    assert!(!matches!(
        rig.server.store.reload(),
        gammity_config::ReloadOutcome::Invalid(_)
    ));
    rig.wait_for(
        "the new name",
        |d| d["stream"]["name"] == "Channel One",
        "ch1",
    )
    .await;
    let after = rig.json(EDGE, "/link/v1/streams/ch1").await.unwrap();
    assert!(after["generation"].as_u64().unwrap() > before, "{after}");
    assert!(
        client
            .get_if_none_match(&call, &etag)
            .await
            .unwrap()
            .is_some(),
        "the old tag is stale"
    );
}

#[tokio::test]
async fn the_watch_tells_a_peer_what_changed_and_only_what_it_may_see() {
    let rig = Rig::start("link-watch").await;
    rig.settled(EDGE).await;
    let first = rig.json(EDGE, "/link/v1/catalogue").await.unwrap();
    let cursor = first["cursor"].as_u64().unwrap();
    let generation = first["catalogue_generation"].as_u64().unwrap();
    let ch1 = first["streams"][0].clone();
    assert_eq!(ch1["id"], "ch1");
    assert_eq!(ch1["name"], "Channel 1");
    assert_eq!(ch1["dvr"], true);
    assert!(first["epg_revision"].as_str().unwrap().contains('.'));

    // Nothing changed: the answer comes after the wait, with the same cursor.
    let t0 = Instant::now();
    let idle = rig
        .json(EDGE, &format!("/link/v1/watch?cursor={cursor}&wait=1"))
        .await
        .unwrap();
    assert!(
        t0.elapsed() >= Duration::from_millis(900),
        "{:?}",
        t0.elapsed()
    );
    assert_eq!(idle["streams"], serde_json::json!([]));
    assert_eq!(idle["cursor"], cursor);
    assert_eq!(idle["catalogue_generation"], generation);
    assert!(idle.get("reset").is_none());

    // A change the peer may see wakes the wait: ch1 is renamed while the edge waits.
    let waiting = {
        let base = rig.base.clone();
        tokio::spawn(async move {
            let k = keys(EDGE_KEY);
            let path = format!("/link/v1/watch?cursor={cursor}&wait=20");
            let started = Instant::now();
            let (v, _) = Rig::client(EDGE)
                .get_json::<Value>(&Call {
                    keys: std::sync::Arc::new(k),
                    peer: "origin",
                    base_url: &base,
                    path: &path,
                    limit: 1 << 20,
                    timeout: Duration::from_secs(30),
                })
                .await
                .unwrap();
            (v, started.elapsed())
        })
    };
    tokio::time::sleep(Duration::from_millis(500)).await;
    rig.server.write_config(
        &rig.config_text(LINK_OUTPUT)
            .replace("\"Channel 1\"", "\"Channel Uno\""),
    );
    assert!(!matches!(
        rig.server.store.reload(),
        gammity_config::ReloadOutcome::Invalid(_)
    ));
    let (woken, took) = waiting.await.unwrap();
    assert!(took < Duration::from_secs(10), "woken after {took:?}");
    let streams = woken["streams"].as_array().unwrap();
    assert_eq!(streams.len(), 1, "{woken}");
    assert_eq!(streams[0]["id"], "ch1");
    assert!(streams[0]["generation"].as_u64().unwrap() > ch1["generation"].as_u64().unwrap());
    assert!(woken["catalogue_generation"].as_u64().unwrap() > generation);
    let next = woken["cursor"].as_u64().unwrap();
    assert!(next > cursor);

    // From the new cursor there is nothing more.
    let calm = rig
        .json(EDGE, &format!("/link/v1/watch?cursor={next}&wait=0"))
        .await
        .unwrap();
    assert_eq!(calm["streams"], serde_json::json!([]));

    // The partner sees streams the edge does not: a change of the hidden stream is told to
    // the partner only.
    let partner_cursor = rig.settled(PARTNER).await;
    rig.server.write_config(
        &rig.config_text(LINK_OUTPUT)
            .replace("\"Channel 1\"", "\"Channel Uno\"")
            .replace("HIDDENDESCMARK", "HIDDENDESCMARK-2"),
    );
    assert!(!matches!(
        rig.server.store.reload(),
        gammity_config::ReloadOutcome::Invalid(_)
    ));
    let deadline = Instant::now() + Duration::from_secs(10);
    let told = loop {
        let w = rig
            .json(
                PARTNER,
                &format!("/link/v1/watch?cursor={partner_cursor}&wait=2"),
            )
            .await
            .unwrap();
        if !w["streams"].as_array().unwrap().is_empty() {
            break w;
        }
        assert!(Instant::now() < deadline, "the partner was never told");
    };
    assert_eq!(told["streams"][0]["id"], "hidden-stream-marker", "{told}");
    let edge_view = rig
        .json(EDGE, &format!("/link/v1/watch?cursor={next}&wait=0"))
        .await
        .unwrap();
    assert_eq!(edge_view["streams"], serde_json::json!([]), "{edge_view}");

    // A cursor from before this run is a reset, and so is one from the future.
    for c in [0u64, u64::MAX] {
        let w = rig
            .json(EDGE, &format!("/link/v1/watch?cursor={c}&wait=0"))
            .await
            .unwrap();
        assert_eq!(w["reset"], true, "{w}");
    }
}

#[tokio::test]
async fn a_peer_has_at_most_four_waits_and_they_cost_no_request_slot() {
    let rig = Rig::start("link-waits").await;
    let cursor = rig.json(EDGE, "/link/v1/catalogue").await.unwrap()["cursor"]
        .as_u64()
        .unwrap();
    let mut waits = Vec::new();
    for _ in 0..4 {
        let base = rig.base.clone();
        waits.push(tokio::spawn(async move {
            let k = keys(EDGE_KEY);
            let path = format!("/link/v1/watch?cursor={cursor}&wait=4");
            Rig::client(EDGE)
                .get(&Call {
                    keys: std::sync::Arc::new(k),
                    peer: "origin",
                    base_url: &base,
                    path: &path,
                    limit: 1 << 20,
                    timeout: Duration::from_secs(30),
                })
                .await
        }));
    }
    tokio::time::sleep(Duration::from_millis(700)).await;
    let path = format!("/link/v1/watch?cursor={cursor}&wait=1");
    let fifth = rig.raw(EDGE, EDGE_KEY, &path, "192.0.2.10").await;
    assert_eq!(
        fifth.status,
        StatusCode::TOO_MANY_REQUESTS,
        "{}",
        fifth.text
    );
    assert_eq!(fifth.headers["retry-after"], "1");
    assert!(
        fifth.headers.contains_key(SIGNATURE_HEADER),
        "an authentic answer is signed"
    );
    // Another peer is not affected, and the small routes still answer while four waits run.
    rig.json(PARTNER, &format!("/link/v1/watch?cursor={cursor}&wait=0"))
        .await
        .unwrap();
    rig.json(EDGE, "/link/v1/hello").await.unwrap();
    for w in waits {
        assert!(w.await.unwrap().is_ok());
    }
}
