//! On-demand streams: idle until the first play client, on air while somebody watches, idle
//! again after `idle_timeout_s` without sessions.

#![allow(clippy::unwrap_used, clippy::expect_used)]

mod common;

use std::time::Duration;

use common::{Server, fixture};
use serde_json::Value;

fn config() -> String {
    let input = format!(
        r#"[{{ "type": "file", "id": "f", "path": "{}" }}]"#,
        fixture("h264_aac_spts.ts")
    );
    format!(
        r#"{{ "version": 1, "streams": [
            {{ "id": "od", "on_demand": {{ "idle_timeout_s": 1 }}, "inputs": {input},
               "outputs": [ {{ "type": "http_ts", "id": "http" }},
                            {{ "type": "hls", "id": "hls" }} ] }},
            {{ "id": "live", "inputs": {input}, "outputs": [ {{ "type": "http_ts", "id": "http" }} ] }}
          ] }}"#
    )
}

async fn status(s: &Server, id: &str) -> Value {
    s.get(&format!("/api/v1/streams/{id}/status")).await.json()["data"].clone()
}

#[tokio::test]
async fn an_on_demand_stream_runs_only_while_somebody_watches() {
    let s = Server::start("on-demand", &config()).await;
    s.wait_until("the always-on stream is on air", async |s| {
        s.row("live").await["status"] == "onair"
    })
    .await;

    // Nobody watches: idle, and its source was never used.
    assert_eq!(s.row("od").await["status"], "idle");
    let st = status(&s, "od").await;
    assert_eq!(st["counters"]["starts"], 0, "{st}");
    assert_eq!(st["counters"]["input_packets"], 0, "{st}");
    assert_eq!(st["inputs"][0]["running"], false, "{st}");
    // The idle stream is not an error for the fleet.
    let system = s.get("/api/v1/system").await.json();
    assert_eq!(system["data"]["stats"]["streams_error"], 0, "{system}");

    // The first client starts it and gets data.
    let (head, conn) = s.open_stream("/play/od", 1316).await;
    assert!(head.starts_with("HTTP/1.1 200"), "{head}");
    s.wait_until("the stream is on air", async |s| {
        s.row("od").await["status"] == "onair"
    })
    .await;
    assert_eq!(status(&s, "od").await["counters"]["starts"], 1);

    // While the client is connected the stream stays up, well past the idle timeout.
    tokio::time::sleep(Duration::from_millis(2500)).await;
    assert_eq!(s.row("od").await["status"], "onair");

    // The client leaves: after the idle timeout the stream stops and releases its source.
    drop(conn);
    s.wait_until("the stream is idle again", async |s| {
        s.row("od").await["status"] == "idle"
    })
    .await;
    let st = status(&s, "od").await;
    assert_eq!(st["inputs"][0]["running"], false, "{st}");

    // And it comes back with the next client.
    let (head, _conn) = s.open_stream("/play/od", 1316).await;
    assert!(head.starts_with("HTTP/1.1 200"), "{head}");
    assert_eq!(status(&s, "od").await["counters"]["starts"], 2);
}
