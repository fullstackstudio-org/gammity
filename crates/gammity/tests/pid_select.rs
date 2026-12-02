//! PID selectors through a real engine playing a fixture with two audio tracks (AC-3 `eng` on
//! `0xFB1`, E-AC-3 `deu` on `0xFB2`): a compound selector in `pid_map` rewrites the right PID,
//! one that matches nothing leaves the stream alone, `GET /streams/{id}/pids/select` resolves
//! selectors on the live input, and `settings.service.provider` reaches the SDT of the streams
//! that do not set their own, live on a change.

#![allow(clippy::unwrap_used, clippy::expect_used)]

mod common;

use axum::http::StatusCode;
use common::{Server, fixture};
use serde_json::Value;

fn config(provider: &str) -> String {
    format!(
        r#"{{ "version": 1,
  "settings": {{ "service": {{ "provider": "{provider}" }} }},
  "streams": [
    {{ "id": "sel", "inputs": [{{ "type": "file", "id": "f", "path": "{hevc}" }}],
       "processing": {{ "pid_map": [
         {{ "from": "audio:eac3:de", "to": 600 }},
         {{ "from": "audio:fra", "to": 601 }}
       ] }},
       "outputs": [{{ "type": "http_ts", "id": "http" }}] }},
    {{ "id": "own", "inputs": [{{ "type": "file", "id": "f", "path": "{hevc}" }}],
       "processing": {{ "service": {{ "provider": "Own" }} }},
       "outputs": [{{ "type": "http_ts", "id": "http" }}] }}
  ] }}"#,
        hevc = fixture("hevc_ac3_spts.ts"),
    )
}

/// The PIDs of the outgoing stream of `stream`, with their language.
async fn output_pids(s: &Server, stream: &str) -> Vec<(u64, Option<String>)> {
    let r = s.get(&format!("/api/v1/streams/{stream}/pids")).await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text);
    r.json()["data"]["analyzer"]["pids"]
        .as_array()
        .unwrap()
        .iter()
        .map(|p| {
            (
                p["pid"].as_u64().unwrap(),
                p["language"].as_str().map(str::to_owned),
            )
        })
        .collect()
}

/// The SDT provider name of the outgoing stream of `stream`, once an SDT arrived.
async fn sdt_provider(s: &Server, stream: &str) -> Option<String> {
    let r = s.get(&format!("/api/v1/streams/{stream}/psi")).await;
    let tree = r.json()["data"]["tree"].clone();
    tree["sdt_actual"]["services"][0]["provider"]
        .as_str()
        .map(str::to_owned)
}

async fn starts(s: &Server, stream: &str) -> Value {
    s.get(&format!("/api/v1/streams/{stream}/status"))
        .await
        .json()["data"]["counters"]["starts"]
        .clone()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn selector_pid_map_and_global_provider() {
    let s = Server::start("pid-select", &config("Global One")).await;

    // The E-AC-3 track in German moves to 600; the AC-3 track stays; nothing is French.
    s.wait_until("the remapped track is on the output", async |s| {
        let pids = output_pids(s, "sel").await;
        pids.contains(&(600, Some("deu".to_owned()))) && pids.iter().any(|(p, _)| *p == 0xFB1)
    })
    .await;
    let pids = output_pids(&s, "sel").await;
    assert!(!pids.iter().any(|(p, _)| *p == 0xFB2), "{pids:?}");
    assert!(!pids.iter().any(|(p, _)| *p == 601), "{pids:?}");

    // The selector preview reads the input program.
    let r = s
        .get("/api/v1/streams/sel/pids/select?select=audio:eac3:de")
        .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text);
    let d = r.json()["data"].clone();
    assert_eq!(d["input"], "f");
    assert_eq!(d["program"], 0x2001);
    assert_eq!(d["pmt_pid"], 0x0FA0);
    assert_eq!(d["select"], "audio:eac3:deu");
    assert_eq!(d["matched"], serde_json::json!([0xFB2]));
    assert_eq!(d["resolved"], 0xFB2);
    let rows = d["streams"].as_array().unwrap();
    let row = |pid: u64| rows.iter().find(|r| r["pid"] == pid).unwrap();
    assert_eq!(row(0xFB0)["kind"], "video");
    assert_eq!(row(0xFB0)["codec"], "hevc");
    assert_eq!(row(0xFB1)["codec"], "ac3");
    assert_eq!(row(0xFB1)["language"], "eng");
    assert_eq!(row(0xFB1)["selector"], "audio:ac3");
    assert_eq!(row(0xFB2)["position"], 1);
    assert_eq!(row(0xFB2)["matched"], true);
    assert_eq!(row(0xFB1)["matched"], false);
    // The first audio track, and a selector that matches nothing.
    let first = s
        .get("/api/v1/streams/sel/pids/select?select=audio%230")
        .await;
    assert_eq!(first.json()["data"]["resolved"], 0xFB1);
    let none = s
        .get("/api/v1/streams/sel/pids/select?select=audio:fra")
        .await;
    assert_eq!(none.status, StatusCode::OK);
    assert!(none.json()["data"].get("resolved").is_none());
    // Mistakes are explained.
    let bad = s
        .get("/api/v1/streams/sel/pids/select?select=video:aac")
        .await;
    assert_eq!(bad.status, StatusCode::BAD_REQUEST, "{}", bad.text);
    assert!(bad.text.contains("invalid_selector"), "{}", bad.text);
    assert!(bad.text.contains("not video"), "{}", bad.text);
    let missing = s.get("/api/v1/streams/nope/pids/select").await;
    assert_eq!(missing.status, StatusCode::NOT_FOUND);

    // The global provider is in the SDT of the stream without one; its own wins elsewhere.
    s.wait_until("the global provider is in the SDT", async |s| {
        sdt_provider(s, "sel").await.as_deref() == Some("Global One")
    })
    .await;
    s.wait_until("the own provider is in the SDT", async |s| {
        sdt_provider(s, "own").await.as_deref() == Some("Own")
    })
    .await;

    // A new global provider applies live: the SDT changes, the stream does not restart.
    let before = starts(&s, "sel").await;
    assert!(before.as_u64().is_some_and(|n| n >= 1), "{before}");
    s.write_config(&config("Global Two"));
    s.wait_until("the new provider is in the SDT", async |s| {
        sdt_provider(s, "sel").await.as_deref() == Some("Global Two")
    })
    .await;
    assert_eq!(starts(&s, "sel").await, before);
    assert_eq!(sdt_provider(&s, "own").await.as_deref(), Some("Own"));
}
