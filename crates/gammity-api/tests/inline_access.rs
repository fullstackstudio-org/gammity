//! Access to the parts of an inline stream (AD-75): access checks, tokens and session limits
//! are those of the parent. A static backend's stream list names the parent, an HTTP backend
//! receives the parent id, and the policy of an output routed to a rendition still applies.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::net::SocketAddr;
use std::sync::{Arc, Mutex};

use axum::extract::RawQuery;
use gammity_api::PolicyDecider;
use gammity_config::ConfigStore;
use gammity_core::access::{AccessDecider, AccessProtocol, AccessRequest};
use gammity_core::{OutputId, StreamId};

/// An HTTP backend that admits everybody and records the `stream` field of every request.
async fn recording_backend(seen: Arc<Mutex<Vec<String>>>) -> SocketAddr {
    let app = axum::Router::new().fallback(move |RawQuery(q): RawQuery| {
        let seen = Arc::clone(&seen);
        async move {
            let stream = q
                .unwrap_or_default()
                .split('&')
                .find_map(|kv| kv.strip_prefix("stream=").map(str::to_owned))
                .unwrap_or_default();
            seen.lock().unwrap().push(stream);
            "{}"
        }
    });
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    addr
}

fn store(addr: SocketAddr) -> ConfigStore {
    let dir = std::env::temp_dir().join(format!("gammity-inline-access-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("gammity.json");
    let renditions = r#"[
        { "id": "hd", "video": { "codec": "h264", "height": 1080, "bitrate_kbps": 6000 } },
        { "id": "sd", "video": { "codec": "h264", "height": 576, "bitrate_kbps": 2000 } } ]"#;
    std::fs::write(
        &path,
        format!(
            r#"{{ "version": 1,
              "auth": {{ "backends": [
                {{ "type": "http", "id": "php", "url": "http://{addr}/check", "cache_s": 0 }},
                {{ "type": "static", "id": "list",
                   "tokens": [{{ "token": "tok-tv", "streams": ["tv"] }}] }} ] }},
              "rtsp": {{ "listeners": [{{ "bind": "127.0.0.1:18554" }}] }},
              "streams": [
                {{ "id": "tv", "inputs": [{{ "type": "udp", "id": "in", "address": "239.255.1.1", "port": 5000 }}],
                   "transcode": {{ "renditions": {renditions} }},
                   "play": {{ "backend": "list" }},
                   "outputs": [
                     {{ "type": "http_ts", "id": "play" }},
                     {{ "type": "http_ts", "id": "sdts", "rendition": "sd",
                        "play": {{ "allow": ["10.0.0.0/8"] }} }},
                     {{ "type": "rtsp", "id": "sdrtsp", "rendition": "sd", "name": "tv-sd",
                        "play": {{ "allow": ["10.0.0.0/8"] }} }},
                     {{ "type": "hls", "id": "hls" }} ] }},
                {{ "id": "radio", "inputs": [{{ "type": "udp", "id": "in", "address": "239.255.1.2", "port": 5000 }}],
                   "transcode": {{ "renditions": {renditions} }},
                   "play": {{ "backend": "php" }},
                   "outputs": [ {{ "type": "hls", "id": "hls" }} ] }}
              ] }}"#
        ),
    )
    .unwrap();
    ConfigStore::open(&path).unwrap()
}

fn request(stream: &str, output: &str, ip: &str, token: Option<&str>) -> AccessRequest {
    let mut r = AccessRequest::new(
        StreamId::new(stream),
        OutputId::new(output),
        AccessProtocol::HttpTs,
    );
    r.ip = Some(ip.parse().unwrap());
    r.token = token.map(str::to_owned);
    if let Some(t) = token {
        r.query = vec![("token".into(), t.into())];
    }
    r
}

#[tokio::test]
async fn parts_are_decided_as_their_parent_stream() {
    let seen = Arc::new(Mutex::new(Vec::new()));
    let addr = recording_backend(Arc::clone(&seen)).await;
    let decider = PolicyDecider::new(store(addr));

    // A token for `tv` admits the primary and every rendition part of `tv`.
    for (stream, output) in [("tv", "play"), ("tv~sd", "hls")] {
        let d = decider
            .decide(&request(stream, output, "10.1.1.1", Some("tok-tv")))
            .await;
        assert!(d.allow, "{stream}/{output}: {:?}", d.reason);
    }
    // The output routed to the rendition keeps its own policy (an allow list).
    let d = decider
        .decide(&request("tv~sd", "sdts", "203.0.113.9", Some("tok-tv")))
        .await;
    assert!(!d.allow, "the allow list of `sdts` applies");
    let d = decider
        .decide(&request("tv~sd", "sdts", "10.1.1.1", Some("tok-tv")))
        .await;
    assert!(d.allow, "{:?}", d.reason);
    // The same for an RTSP player of an output bound to the rendition (task 16.5).
    let rtsp = |ip: &str| {
        let mut r = request("tv~sd", "sdrtsp", ip, None);
        r.protocol = AccessProtocol::Rtsp;
        r
    };
    assert!(!decider.decide(&rtsp("203.0.113.9")).await.allow);
    let d = decider.decide(&rtsp("10.1.1.1")).await;
    assert!(d.allow, "{:?}", d.reason);

    // The HTTP backend never sees an internal id.
    for stream in ["radio", "radio~sd"] {
        let d = decider
            .decide(&request(stream, "hls", "10.1.1.1", None))
            .await;
        assert!(d.allow, "{stream}: {:?}", d.reason);
    }
    assert_eq!(*seen.lock().unwrap(), ["radio", "radio"]);
}
