//! DVB-CI through the engine and the API, against the fake backend with a fake CAM: a stream
//! input with `descramble.type = "ci"` makes the CAM of its adapter descramble its program,
//! the adapter detail shows the module, and the input reports `descrambling`; a second
//! program beyond `max_services` reports `ci_limit`.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use axum::body::Body;
use axum::extract::ConnectInfo;
use axum::http::{Method, Request, StatusCode, header};
use gammity::engine::Engine;
use gammity_api::{ApiState, LogBuffer, Roles, router_with_api};
use gammity_cas::ci::FakeCamFactory;
use gammity_config::ConfigStore;
use gammity_core::TaskTracker;
use gammity_dvb::backend::fake::{
    CamScript, DeviceScript, FakeBackend, Scenario, TransponderScript,
};
use http_body_util::BodyExt;
use serde_json::{Value, json};
use tokio_util::sync::CancellationToken;
use tower::ServiceExt;

fn fixture(name: &str) -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../tests/fixtures")
        .join(name)
}

async fn get(app: &axum::Router, token: &str, uri: &str) -> (StatusCode, Value) {
    let mut request = Request::builder()
        .method(Method::GET)
        .uri(uri)
        .header(header::AUTHORIZATION, format!("Bearer {token}"))
        .body(Body::empty())
        .unwrap();
    request.extensions_mut().insert(ConnectInfo(
        "127.0.0.1:50000".parse::<std::net::SocketAddr>().unwrap(),
    ));
    let response = app.clone().oneshot(request).await.unwrap();
    let status = response.status();
    let bytes = response.into_body().collect().await.unwrap().to_bytes();
    (
        status,
        serde_json::from_slice(&bytes).unwrap_or(Value::Null),
    )
}

/// Every `descramble` object in `v`.
fn descrambles(v: &Value, out: &mut Vec<Value>) {
    match v {
        Value::Object(map) => {
            for (k, x) in map {
                if k == "descramble" && x.is_object() {
                    out.push(x.clone());
                }
                descrambles(x, out);
            }
        }
        Value::Array(items) => items.iter().for_each(|x| descrambles(x, out)),
        _ => {}
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn ci_inputs_descramble_through_the_cam_and_show_in_the_api() {
    let (token, token_hash) = gammity_api::auth::new_api_token().unwrap();
    let dir = std::env::temp_dir().join(format!("gammity-ci-api-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("gammity.json");
    let streams: Vec<Value> = [101, 102]
        .into_iter()
        .map(|pnr| {
            json!({
                "id": format!("ch{pnr}"),
                "inputs": [{ "type": "dvb", "id": "sat", "adapter": "a1", "pnr": pnr,
                             "descramble": { "type": "ci" } }],
                "outputs": [{ "type": "http_ts", "id": "http" }]
            })
        })
        .collect();
    let config = json!({
        "version": 1,
        "api_tokens": [{ "name": "admin", "role": "admin", "token_hash": token_hash }],
        "adapters": [{ "id": "a1", "adapter": 0, "tune": { "system": "dvbt", "frequency_mhz": 474 },
                       "ci": { "max_services": 1 } }],
        "streams": streams
    });
    std::fs::write(&path, config.to_string()).unwrap();
    let store = ConfigStore::open(&path).unwrap();

    let mpts = std::fs::read(fixture("mpts_3programs.ts")).unwrap();
    let backend = FakeBackend::new(Scenario {
        devices: vec![
            DeviceScript::new(0, 0).with_transponder(TransponderScript::new(474.0).with_data(mpts)),
        ],
        cams: vec![CamScript::default()],
    });
    let cams = Arc::new(FakeCamFactory::new());
    backend.set_ca_factory(Arc::clone(&cams) as _);
    let mut engine =
        Engine::with_backend(store.boot_settings(), TaskTracker::new(), Arc::new(backend));
    let cancel = CancellationToken::new();
    let (api, _commands) = ApiState::new(
        engine.runtime().clone(),
        store.clone(),
        LogBuffer::new(100),
        cancel.child_token(),
    );
    let api = api
        .with_adapters(engine.adapters().clone())
        .with_cas(engine.cas().clone());
    api.start();
    engine.apply(store.config()).await;
    let app = router_with_api(Roles::ALL, None, Some(api));

    let mut detail = Value::Null;
    for _ in 0..150 {
        let (status, body) = get(&app, &token, "/api/v1/adapters/a1").await;
        assert_eq!(status, StatusCode::OK, "{body}");
        detail = body["data"].clone();
        let programs = &detail["status"]["ci"]["programs"];
        if detail["status"]["ci"]["state"] == "ready"
            && programs
                == &json!([
                    { "pnr": 101, "state": "descrambling" },
                    { "pnr": 102, "state": "ci_limit" }
                ])
        {
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    let ci = &detail["status"]["ci"];
    assert_eq!(ci["state"], "ready", "{detail}");
    assert_eq!(ci["module"], "Fake CAM");
    assert_eq!(ci["caids"], json!(["0B00"]));
    assert_eq!(
        ci["programs"],
        json!([{ "pnr": 101, "state": "descrambling" }, { "pnr": 102, "state": "ci_limit" }])
    );
    let cam = cams.cam(0, 0).unwrap();
    assert_eq!(cam.active_programs(), [101]);

    for (stream, want) in [("ch101", "descrambling"), ("ch102", "ci_limit")] {
        let (_, body) = get(&app, &token, &format!("/api/v1/streams/{stream}/status")).await;
        let mut found = Vec::new();
        descrambles(&body, &mut found);
        assert!(
            found
                .iter()
                .any(|d| d["mode"] == "ci" && d["state"] == want),
            "{stream}: {body}"
        );
    }
    cancel.cancel();
    engine.shutdown().await;
    let _ = std::fs::remove_dir_all(&dir);
}
