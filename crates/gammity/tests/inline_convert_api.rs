//! The converter between the two ways of transcoding through the API (task 13.13b.8):
//! `POST /transcoders/{id}/convert/inline` and `POST /streams/{id}/transcode/convert/standalone`
//! answer a proposal and write nothing; the proposal is the body of the next config plan.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::needless_pass_by_value
)]

mod common;

use axum::http::{Method, StatusCode};
use common::Server;
use serde_json::{Value, json};

fn input() -> Value {
    json!([{ "type": "file", "id": "f", "path": common::fixture("h264_aac_spts.ts") }])
}

fn renditions() -> Value {
    json!([
        { "id": "hd", "video": { "codec": "h264", "height": 1080, "bitrate_kbps": 6000 } },
        { "id": "sd", "video": { "codec": "h264", "height": 576, "bitrate_kbps": 2000 } }
    ])
}

fn rendition(id: &str, rendition: &str, outputs: Value) -> Value {
    json!({ "id": id, "outputs": outputs,
            "inputs": [{ "type": "transcode", "id": "transcode", "transcoder": "t", "rendition": rendition }] })
}

/// A standalone transcoder with a source stream and two rendition streams, next to a stream
/// that has nothing to do with it (written with a pinned default, to see the raw document kept).
fn standalone_text() -> String {
    json!({
        "version": 1,
        "transcoders": [{ "id": "t", "source": "tv1", "renditions": renditions() }],
        "streams": [
            { "id": "tv1", "inputs": input(), "outputs": [{ "type": "http_ts", "id": "src" }] },
            rendition("tv1-hd", "hd", json!([{ "type": "http_ts", "id": "http" }])),
            rendition("tv1-sd", "sd", json!([{ "type": "http_ts", "id": "http" }])),
            { "id": "other", "enabled": true, "inputs": input(), "outputs": [{ "type": "http_ts", "id": "http" }] }
        ]
    })
    .to_string()
}

fn inline_text() -> String {
    json!({
        "version": 1,
        "streams": [
            { "id": "tv1", "inputs": input(),
              "transcode": { "renditions": renditions(), "record": "output" },
              "outputs": [{ "type": "http_ts", "id": "http" },
                          { "type": "http_ts", "id": "orig", "rendition": "source" }] }
        ]
    })
    .to_string()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_transcoder_converts_to_inline_without_writing() {
    let server = Server::start("conv-inline", &standalone_text()).await;
    let revision = server.revision();
    let file = std::fs::read_to_string(&server.path).unwrap();

    let reply = server
        .call_json(
            Method::POST,
            "/api/v1/transcoders/t/convert/inline",
            None,
            &json!({}),
        )
        .await;
    assert_eq!(reply.status, StatusCode::OK, "{}", reply.text);
    let data = reply.json()["data"].clone();
    assert_eq!(data["kind"], "inline");
    assert_eq!(data["stream"], "tv1");
    assert_eq!(data["applicable"], true, "{data}");
    assert_eq!(data["blockers"], json!([]));
    let config = &data["config"];
    assert_eq!(config["transcoders"], Value::Null, "{config}");
    let streams: Vec<&str> = config["streams"]
        .as_array()
        .unwrap()
        .iter()
        .map(|s| s["id"].as_str().unwrap())
        .collect();
    assert_eq!(streams, ["tv1", "other"]);
    assert_eq!(
        config["streams"][0]["transcode"]["renditions"][1]["id"],
        "sd"
    );
    // Every old address is pinned.
    let paths: Vec<&str> = config["streams"][0]["outputs"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|o| o["path"].as_str())
        .collect();
    assert_eq!(paths, ["/play/tv1", "/play/tv1-hd", "/play/tv1-sd"]);
    assert!(
        data["changes"].as_array().is_some_and(|c| !c.is_empty()),
        "{data}"
    );
    assert!(
        data["notes"]
            .as_array()
            .unwrap()
            .iter()
            .any(|n| n["code"] == "ids_change"),
        "{data}"
    );
    // Nothing was written.
    assert_eq!(server.revision(), revision);
    assert_eq!(std::fs::read_to_string(&server.path).unwrap(), file);

    // The proposal is the body of the next plan, and it is a valid config.
    let plan = server
        .call_json(
            Method::POST,
            "/api/v1/config/plan",
            None,
            &json!({ "config": config }),
        )
        .await;
    assert_eq!(plan.status, StatusCode::OK, "{}", plan.text);
    assert_eq!(
        plan.json()["data"]["validation"]["valid"],
        true,
        "{}",
        plan.text
    );
    server.cancel.cancel();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_blocker_is_reported_and_a_confirmable_one_can_be_confirmed() {
    let mut v: Value = serde_json::from_str(&standalone_text()).unwrap();
    v["streams"][2]["dvr"] = json!({ "retention_h": 24 });
    let server = Server::start("conv-blocker", &v.to_string()).await;

    let reply = server
        .call_json(
            Method::POST,
            "/api/v1/transcoders/t/convert/inline",
            None,
            &json!({}),
        )
        .await;
    assert_eq!(reply.status, StatusCode::OK, "{}", reply.text);
    let data = reply.json()["data"].clone();
    assert_eq!(data["applicable"], false);
    assert_eq!(data["blockers"][0]["code"], "rendition_dvr");
    assert_eq!(data["blockers"][0]["confirmable"], true);

    let reply = server
        .call_json(
            Method::POST,
            "/api/v1/transcoders/t/convert/inline",
            None,
            &json!({ "confirm": ["rendition_dvr"] }),
        )
        .await;
    let data = reply.json()["data"].clone();
    assert_eq!(data["applicable"], true, "{data}");
    assert!(
        data["notes"]
            .as_array()
            .unwrap()
            .iter()
            .any(|n| n["code"] == "dvr_dropped")
    );
    server.cancel.cancel();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_stream_converts_to_a_standalone_transcoder() {
    let server = Server::start("conv-standalone", &inline_text()).await;
    let revision = server.revision();
    let reply = server
        .call_json(
            Method::POST,
            "/api/v1/streams/tv1/transcode/convert/standalone",
            None,
            &Value::Null,
        )
        .await;
    assert_eq!(reply.status, StatusCode::OK, "{}", reply.text);
    let data = reply.json()["data"].clone();
    assert_eq!(data["kind"], "standalone");
    assert_eq!(data["applicable"], true, "{data}");
    let config = &data["config"];
    assert_eq!(config["transcoders"][0]["id"], "tv1");
    assert_eq!(config["transcoders"][0]["source"], "tv1");
    let ids: Vec<&str> = config["streams"]
        .as_array()
        .unwrap()
        .iter()
        .map(|s| s["id"].as_str().unwrap())
        .collect();
    assert_eq!(ids, ["tv1-hd", "tv1", "tv1-sd"]);
    assert!(config["streams"][0].get("transcode").is_none());
    assert_eq!(server.revision(), revision, "nothing is written");
    server.cancel.cancel();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn unknown_entries_and_bad_bodies_are_refused() {
    let server = Server::start("conv-errors", &standalone_text()).await;
    let reply = server
        .call_json(
            Method::POST,
            "/api/v1/transcoders/nope/convert/inline",
            None,
            &json!({}),
        )
        .await;
    assert_eq!(reply.status, StatusCode::NOT_FOUND);
    assert_eq!(reply.json()["error"]["code"], "transcoder_not_found");
    let reply = server
        .call_json(
            Method::POST,
            "/api/v1/streams/nope/transcode/convert/standalone",
            None,
            &json!({}),
        )
        .await;
    assert_eq!(reply.status, StatusCode::NOT_FOUND);
    assert_eq!(reply.json()["error"]["code"], "stream_not_found");
    let reply = server
        .call_json(
            Method::POST,
            "/api/v1/transcoders/t/convert/inline",
            None,
            &json!({ "confirm": ["nonsense"] }),
        )
        .await;
    assert_eq!(reply.status, StatusCode::BAD_REQUEST, "{}", reply.text);
    // A stream without transcoding has nothing to convert: a blocker, not an error.
    let reply = server
        .call_json(
            Method::POST,
            "/api/v1/streams/other/transcode/convert/standalone",
            None,
            &json!({}),
        )
        .await;
    assert_eq!(reply.status, StatusCode::OK);
    assert_eq!(
        reply.json()["data"]["blockers"][0]["code"],
        "not_transcoded"
    );
    server.cancel.cancel();
}
