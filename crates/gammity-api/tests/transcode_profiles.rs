//! Transcode profiles in the API: `GET /transcoding/profiles` (every profile with its users)
//! and the effective settings of a transcoder and of a stream's `transcode`, with the profile
//! applied and the rendition overrides merged in.

#![allow(clippy::unwrap_used)]

use axum::body::Body;
use axum::http::{Request, StatusCode, header};
use gammity_api::{ApiState, LogBuffer, Roles, router_with_api};
use gammity_config::ConfigStore;
use gammity_core::{
    RuntimeRegistry, SessionRegistry, SourceRegistry, Supervisor, SupervisorConfig, TaskTracker,
};
use http_body_util::BodyExt;
use serde_json::{Value, json};
use tokio_util::sync::CancellationToken;
use tower::ServiceExt;

const TOKEN: &str = "gmt_profiles_test_token_0123456789abcdef";

fn app(tag: &str) -> axum::Router {
    let dir = std::env::temp_dir().join(format!("gammity-profiles-{tag}-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("gammity.json");
    let input =
        |port: u16| json!([{ "id": "i", "type": "udp", "address": "239.0.0.1", "port": port }]);
    let config = json!({
        "version": 1,
        "api_tokens": [{ "name": "test-admin", "role": "admin",
            "token_hash": gammity_api::auth::crypto::sha256_hex(TOKEN.as_bytes()) }],
        "transcode_profiles": [{
            "id": "hd", "description": "HD ladder", "gop_s": 4.0,
            "renditions": [
                { "id": "1080p", "video": { "codec": "h264", "height": 1080, "bitrate_kbps": 5000 } },
                { "id": "720p", "video": { "codec": "h264", "height": 720, "bitrate_kbps": 2800 } }
            ]
        }, { "id": "spare", "renditions": [{ "id": "a", "video": "copy" }] }],
        "streams": [
            { "id": "tv", "inputs": input(5000),
              "transcode": { "profile": "hd", "gop_s": 2.0,
                "rendition_overrides": [{ "id": "720p", "video": { "bitrate_kbps": 2000 } }] } },
            { "id": "src", "inputs": input(5001) },
            { "id": "plain", "inputs": input(5002) }
        ],
        "transcoders": [{ "id": "t", "source": "src", "profile": "hd" }]
    });
    std::fs::write(&path, config.to_string()).unwrap();
    let store = ConfigStore::open(&path).unwrap();
    let sessions = SessionRegistry::new();
    let sup = Supervisor::new(
        SourceRegistry::new(TaskTracker::new()),
        SupervisorConfig::default(),
    );
    let runtime = RuntimeRegistry::new(sup.view(), sessions);
    let (api, _commands) =
        ApiState::new(runtime, store, LogBuffer::new(10), CancellationToken::new());
    router_with_api(Roles::ALL, None, Some(api))
}

async fn get(app: &axum::Router, uri: &str) -> (StatusCode, Value) {
    let req = Request::builder()
        .uri(uri)
        .header(header::AUTHORIZATION, format!("Bearer {TOKEN}"))
        .extension(axum::extract::ConnectInfo(std::net::SocketAddr::from((
            [127, 0, 0, 1],
            40000,
        ))))
        .body(Body::empty())
        .unwrap();
    let res = app.clone().oneshot(req).await.unwrap();
    let status = res.status();
    let bytes = res.into_body().collect().await.unwrap().to_bytes();
    (
        status,
        serde_json::from_slice(&bytes).unwrap_or(Value::Null),
    )
}

#[tokio::test]
async fn profiles_list_their_users() {
    let app = app("list");
    let (status, body) = get(&app, "/api/v1/transcoding/profiles").await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let profiles = body["data"]["profiles"].as_array().unwrap();
    assert_eq!(profiles.len(), 2);
    assert_eq!(profiles[0]["id"], "hd");
    assert_eq!(profiles[0]["renditions"], json!(["1080p", "720p"]));
    assert_eq!(
        profiles[0]["users"],
        json!([
            { "kind": "stream", "id": "tv", "overrides": 2 },
            { "kind": "transcoder", "id": "t", "overrides": 0 }
        ])
    );
    assert_eq!(profiles[1]["users"], json!([]));
}

#[tokio::test]
async fn effective_settings_merge_the_profile_and_the_overrides() {
    let app = app("effective");
    let (status, body) = get(&app, "/api/v1/streams/tv/transcode/effective").await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let data = &body["data"];
    assert_eq!(data["profile"], "hd");
    assert_eq!(
        data["overrides"],
        json!(["gop_s", "renditions[720p].video.bitrate_kbps"])
    );
    assert_eq!(data["settings"]["gop_s"], 2.0);
    let renditions = data["settings"]["renditions"].as_array().unwrap();
    assert_eq!(renditions[0]["video"]["bitrate_kbps"], 5000);
    assert_eq!(renditions[1]["video"]["bitrate_kbps"], 2000);
    assert_eq!(renditions[1]["video"]["height"], 720);

    let (status, body) = get(&app, "/api/v1/transcoders/t/effective").await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["data"]["settings"]["gop_s"], 4.0);
    assert_eq!(body["data"]["overrides"], json!([]));

    assert_eq!(
        get(&app, "/api/v1/transcoders/nope/effective").await.0,
        StatusCode::NOT_FOUND
    );
    let (status, body) = get(&app, "/api/v1/streams/plain/transcode/effective").await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert_eq!(body["error"]["code"], "not_transcoded", "{body}");
}
