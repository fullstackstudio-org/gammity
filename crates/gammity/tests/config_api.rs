//! Config mutations through the API (task 3.5, AD-11): stream CRUD, enable/disable applied
//! live, whole-config replacement with redacted secrets, validation with paths, user
//! management, role checks, read-only mode and optimistic locking.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use argon2::password_hash::PasswordHasher;
use argon2::{Algorithm, Argon2, Params, Version};
use axum::body::Body;
use axum::extract::ConnectInfo;
use axum::http::{HeaderMap, Method, Request, StatusCode, header};
use gammity::engine::Engine;
use gammity_api::{ApiState, ControlCommand, LogBuffer, PlayState, Roles, router_with_api};
use gammity_config::{ConfigEvent, ConfigStore};
use gammity_core::{StreamId, SupervisorView, TaskTracker};
use http_body_util::BodyExt;
use serde_json::{Value, json};
use tokio_util::sync::CancellationToken;
use tower::ServiceExt;

const PASSWORD: &str = "correct horse battery staple";
const TOKEN_SECRET: &str = "play-token-secret-for-tests";
const PASSPHRASE: &str = "srt-passphrase-for-tests";

/// A cheap argon2id hash (tests only).
fn hash(password: &str) -> String {
    let params = Params::new(8, 1, 1, None).unwrap();
    Argon2::new(Algorithm::Argon2id, Version::V0x13, params)
        .hash_password(password.as_bytes())
        .unwrap()
        .to_string()
}

fn fixture(name: &str) -> String {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../tests/fixtures")
        .join(name)
        .display()
        .to_string()
}

fn config_text(token_hashes: &[(&str, &str, String)]) -> String {
    let input = json!([{ "type": "file", "id": "f", "path": fixture("h264_aac_spts.ts") }]);
    let users: Vec<Value> = [
        ("ann", "admin"),
        ("oscar", "operator"),
        ("olga", "observer"),
    ]
    .iter()
    .map(|(name, role)| json!({ "name": name, "role": role, "password_hash": hash(PASSWORD) }))
    .collect();
    let tokens: Vec<Value> = token_hashes
        .iter()
        .map(|(name, role, hash)| json!({ "name": name, "role": role, "token_hash": hash }))
        .collect();
    let config = json!({
        "version": 1,
        "users": users,
        "api_tokens": tokens,
        "streams": [
            { "id": "a", "inputs": input, "outputs": [{ "type": "http_ts", "id": "http" }] },
            { "id": "b", "inputs": input,
              "play": { "require": "token", "token_secret": TOKEN_SECRET },
              "outputs": [
                  { "type": "http_ts", "id": "http" },
                  { "type": "srt", "id": "srt", "enabled": false, "mode": "listener",
                    "port": 39001, "passphrase": PASSPHRASE }
              ] }
        ]
    });
    // Deliberately not canonical (key order and indentation differ from the written form).
    serde_json::to_string_pretty(&config).unwrap()
}

struct Tokens {
    admin: String,
    operator: String,
    observer: String,
}

struct Harness {
    dir: PathBuf,
    path: PathBuf,
    store: ConfigStore,
    view: SupervisorView,
    app: axum::Router,
    cancel: CancellationToken,
    tokens: Tokens,
}

struct Reply {
    status: StatusCode,
    headers: HeaderMap,
    body: Value,
}

impl Harness {
    async fn start(tag: &str, read_only: bool) -> Self {
        let dir = std::env::temp_dir().join(format!("gammity-cfgapi-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("gammity.json");
        let (admin, admin_hash) = gammity_api::auth::new_api_token().unwrap();
        let (operator, operator_hash) = gammity_api::auth::new_api_token().unwrap();
        let (observer, observer_hash) = gammity_api::auth::new_api_token().unwrap();
        let text = config_text(&[
            ("t-admin", "admin", admin_hash),
            ("t-operator", "operator", operator_hash),
            ("t-observer", "observer", observer_hash),
        ]);
        std::fs::write(&path, text).unwrap();
        let store = ConfigStore::open_with(&path, read_only).expect("open config");
        let mut engine = Engine::new(store.boot_settings(), TaskTracker::new());
        let mut events = store.subscribe();
        engine.apply(store.config()).await;
        let view = engine.view();
        let cancel = CancellationToken::new();
        let (api, mut commands) = ApiState::new(
            engine.runtime().clone(),
            store.clone(),
            LogBuffer::new(100),
            cancel.child_token(),
        );
        engine
            .play()
            .sessions()
            .access()
            .set(Arc::new(gammity_api::PolicyDecider::new(store.clone())));
        let play =
            PlayState::new(engine.play().clone(), engine.view()).with_auth(api.auth().clone());
        let app = router_with_api(Roles::ALL, Some(play), Some(api));
        let loop_store = store.clone();
        let loop_cancel = cancel.clone();
        tokio::spawn(async move {
            loop {
                tokio::select! {
                    () = loop_cancel.cancelled() => break,
                    event = events.recv() => {
                        if matches!(event, Ok(ConfigEvent::Changed { .. }) | Err(_)) {
                            engine.apply(loop_store.config()).await;
                        }
                    }
                    Some(ControlCommand::RestartStream { id, reply }) = commands.recv() => {
                        let _ = reply.send(engine.restart_stream(&id).await);
                    }
                }
            }
            engine.shutdown().await;
        });
        Self {
            dir,
            path,
            store,
            view,
            app,
            cancel,
            tokens: Tokens {
                admin,
                operator,
                observer,
            },
        }
    }

    async fn call(
        &self,
        method: Method,
        uri: &str,
        headers: &[(&str, &str)],
        body: Option<Value>,
    ) -> Reply {
        let mut builder = Request::builder().method(method).uri(uri);
        for (name, value) in headers {
            builder = builder.header(*name, *value);
        }
        let body = match body {
            Some(v) => {
                builder = builder.header(header::CONTENT_TYPE, "application/json");
                Body::from(v.to_string())
            }
            None => Body::empty(),
        };
        let mut request = builder.body(body).unwrap();
        let peer: SocketAddr = "192.0.2.10:50000".parse().unwrap();
        request.extensions_mut().insert(ConnectInfo(peer));
        let response = self.app.clone().oneshot(request).await.unwrap();
        let status = response.status();
        let headers = response.headers().clone();
        let bytes = response.into_body().collect().await.unwrap().to_bytes();
        let body = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
        Reply {
            status,
            headers,
            body,
        }
    }

    /// A request with a bearer token and (optionally) `If-Match`.
    async fn as_token(
        &self,
        token: &str,
        method: Method,
        uri: &str,
        if_match: Option<&str>,
        body: Option<Value>,
    ) -> Reply {
        let auth = format!("Bearer {token}");
        let mut headers = vec![("authorization", auth.as_str())];
        if let Some(rev) = if_match {
            headers.push(("if-match", rev));
        }
        self.call(method, uri, &headers, body).await
    }

    async fn admin(&self, method: Method, uri: &str, body: Option<Value>) -> Reply {
        let rev = self.revision();
        self.as_token(&self.tokens.admin, method, uri, Some(&rev), body)
            .await
    }

    fn revision(&self) -> String {
        self.store.revision().short().to_owned()
    }

    fn file(&self) -> String {
        std::fs::read_to_string(&self.path).unwrap()
    }

    fn file_json(&self) -> Value {
        serde_json::from_str(&self.file()).unwrap()
    }

    async fn login(&self, user: &str, password: &str) -> Option<(String, String)> {
        let r = self
            .call(
                Method::POST,
                "/api/v1/auth/login",
                &[],
                Some(json!({ "user": user, "password": password })),
            )
            .await;
        if r.status != StatusCode::OK {
            return None;
        }
        let cookie = r.headers[header::SET_COOKIE]
            .to_str()
            .unwrap()
            .split(';')
            .next()
            .unwrap()
            .to_owned();
        Some((cookie, r.body["data"]["csrf_token"].as_str()?.to_owned()))
    }

    fn stats_of(&self, id: &str) -> Option<usize> {
        self.view
            .stream(&StreamId::new(id))
            .map(|s| Arc::as_ptr(&s.stats) as usize)
    }

    async fn wait_for(&self, what: &str, mut check: impl FnMut() -> bool) {
        for _ in 0..200 {
            if check() {
                return;
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
        panic!("timed out waiting for {what}");
    }
}

impl Drop for Harness {
    fn drop(&mut self) {
        self.cancel.cancel();
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

fn udp_stream(id: &str, port: u16) -> Value {
    json!({ "id": id,
            "inputs": [{ "type": "file", "id": "f", "path": fixture("h264_aac_spts.ts") }],
            "outputs": [{ "type": "udp", "id": "u", "address": "127.0.0.1", "port": port }] })
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn stream_crud_with_revisions_and_paths() {
    let h = Harness::start("crud", false).await;
    let token = h.tokens.admin.clone();
    let rev0 = h.revision();

    // No revision: 428. Stale revision: 409 with the running one.
    let r = h
        .as_token(
            &token,
            Method::POST,
            "/api/v1/streams",
            None,
            Some(udp_stream("c", 39100)),
        )
        .await;
    assert_eq!(r.status, StatusCode::PRECONDITION_REQUIRED, "{}", r.body);
    assert_eq!(r.body["error"]["code"], "revision_required");
    let r = h
        .as_token(
            &token,
            Method::POST,
            "/api/v1/streams",
            Some("0000000000000000"),
            Some(udp_stream("c", 39100)),
        )
        .await;
    assert_eq!(r.status, StatusCode::CONFLICT, "{}", r.body);
    assert_eq!(r.body["error"]["code"], "revision_conflict");
    assert_eq!(r.body["revision"], rev0);

    // Create (revision in the body this time).
    let mut body = udp_stream("c", 39100);
    body["revision"] = json!(rev0);
    let r = h
        .as_token(&token, Method::POST, "/api/v1/streams", None, Some(body))
        .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    let rev1 = r.body["revision"].as_str().unwrap().to_owned();
    assert_ne!(rev1, rev0);
    assert_eq!(rev1, h.revision());
    assert_eq!(r.body["data"]["id"], "c");
    assert_eq!(h.file_json()["streams"][2]["id"], "c");
    assert!(h.path.with_file_name("gammity.json.bak").exists());
    // The old revision is stale now.
    let r = h
        .as_token(
            &token,
            Method::DELETE,
            "/api/v1/streams/c",
            Some(&rev0),
            None,
        )
        .await;
    assert_eq!(r.status, StatusCode::CONFLICT);

    // Duplicate id.
    let r = h
        .admin(
            Method::POST,
            "/api/v1/streams",
            Some(udp_stream("c", 39101)),
        )
        .await;
    assert_eq!(r.status, StatusCode::CONFLICT, "{}", r.body);
    assert_eq!(r.body["error"]["code"], "stream_exists");

    // Validation errors come back with the config path of the field.
    let r = h
        .admin(
            Method::PATCH,
            "/api/v1/streams/c",
            Some(json!({ "outputs": [{ "type": "udp", "id": "u", "address": "127.0.0.1", "port": 0 }] })),
        )
        .await;
    assert_eq!(r.status, StatusCode::UNPROCESSABLE_ENTITY, "{}", r.body);
    assert_eq!(r.body["error"]["code"], "config_invalid");
    let paths: Vec<&str> = r.body["error"]["details"]
        .as_array()
        .unwrap()
        .iter()
        .map(|d| d["path"].as_str().unwrap())
        .collect();
    assert!(paths.contains(&"streams[2].outputs[0].port"), "{paths:?}");
    // A type error is reported with its path as well.
    let r = h
        .admin(Method::PATCH, "/api/v1/streams/c", Some(json!({ "outputs": [{ "type": "udp", "id": "u", "address": "127.0.0.1", "port": "x" }] })))
        .await;
    assert_eq!(r.status, StatusCode::UNPROCESSABLE_ENTITY, "{}", r.body);
    assert_eq!(
        r.body["error"]["details"][0]["path"],
        "streams[2].outputs[0].port"
    );
    assert_eq!(h.revision(), rev1, "a refused change writes nothing");

    // Merge patch, then a replace; the id cannot change.
    let r = h
        .admin(
            Method::PATCH,
            "/api/v1/streams/c",
            Some(json!({ "name": "Channel C", "tags": ["news"] })),
        )
        .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    assert_eq!(
        h.store.config().stream("c").unwrap().name.as_deref(),
        Some("Channel C")
    );
    let r = h
        .admin(
            Method::PATCH,
            "/api/v1/streams/c",
            Some(json!({ "name": null })),
        )
        .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    assert_eq!(h.store.config().stream("c").unwrap().name, None);
    let r = h
        .admin(
            Method::PUT,
            "/api/v1/streams/c",
            Some(udp_stream("other", 39100)),
        )
        .await;
    assert_eq!(r.status, StatusCode::BAD_REQUEST, "{}", r.body);
    assert_eq!(r.body["error"]["code"], "id_mismatch");
    let mut replacement = udp_stream("c", 39102);
    replacement.as_object_mut().unwrap().remove("id");
    let r = h
        .admin(Method::PUT, "/api/v1/streams/c", Some(replacement))
        .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    assert_eq!(h.file_json()["streams"][2]["outputs"][0]["port"], 39102);

    // Read one stream (secrets redacted).
    let r = h
        .as_token(&token, Method::GET, "/api/v1/streams/b", None, None)
        .await;
    assert_eq!(r.status, StatusCode::OK);
    assert_eq!(r.body["data"]["play"]["token_secret"], "***");

    // Delete; unknown streams are 404.
    let r = h.admin(Method::DELETE, "/api/v1/streams/c", None).await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    assert!(h.store.config().stream("c").is_none());
    let r = h.admin(Method::DELETE, "/api/v1/streams/c", None).await;
    assert_eq!(r.status, StatusCode::NOT_FOUND);
    assert_eq!(r.body["error"]["code"], "stream_not_found");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn enable_and_disable_apply_live_without_touching_other_streams() {
    let h = Harness::start("enable", false).await;
    let b_before = h.stats_of("b").expect("b runs");
    assert!(h.stats_of("a").is_some());
    let op = h.tokens.operator.clone();

    let rev = h.revision();
    let r = h
        .as_token(
            &op,
            Method::POST,
            "/api/v1/streams/a/disable",
            Some(&rev),
            None,
        )
        .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    assert_eq!(h.file_json()["streams"][0]["enabled"], false);
    h.wait_for("a to stop", || h.stats_of("a").is_none()).await;
    assert_eq!(h.stats_of("b"), Some(b_before), "b was restarted");

    let rev = h.revision();
    let r = h
        .as_token(
            &op,
            Method::POST,
            "/api/v1/streams/a/enable",
            Some(&rev),
            None,
        )
        .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    assert!(
        h.file_json()["streams"][0].get("enabled").is_none(),
        "default omitted"
    );
    h.wait_for("a to start", || h.stats_of("a").is_some()).await;
    assert_eq!(h.stats_of("b"), Some(b_before), "b was restarted");

    let r = h
        .as_token(
            &op,
            Method::POST,
            "/api/v1/streams/nope/enable",
            Some(&h.revision()),
            None,
        )
        .await;
    assert_eq!(r.status, StatusCode::NOT_FOUND);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn redacted_secrets_sent_back_keep_their_values() {
    let h = Harness::start("secrets", false).await;
    let r = h
        .as_token(&h.tokens.admin, Method::GET, "/api/v1/config", None, None)
        .await;
    assert_eq!(r.status, StatusCode::OK);
    let mut config = r.body["data"]["config"].clone();
    assert_eq!(config["streams"][1]["play"]["token_secret"], "***");
    assert_eq!(config["streams"][1]["outputs"][1]["passphrase"], "***");
    assert_eq!(config["users"][0]["password_hash"], "***");
    let hashes_before: Vec<Value> = h.file_json()["users"]
        .as_array()
        .unwrap()
        .iter()
        .map(|u| u["password_hash"].clone())
        .collect();

    // Change something unrelated and send the redacted config back.
    config["streams"][0]["name"] = json!("Stream A");
    let r = h
        .admin(
            Method::PUT,
            "/api/v1/config",
            Some(json!({ "config": config.clone() })),
        )
        .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    let text = h.file();
    assert!(!text.contains("\"***\""), "placeholder written: {text}");
    let file = h.file_json();
    assert_eq!(file["streams"][1]["play"]["token_secret"], TOKEN_SECRET);
    assert_eq!(file["streams"][1]["outputs"][1]["passphrase"], PASSPHRASE);
    let hashes_after: Vec<Value> = file["users"]
        .as_array()
        .unwrap()
        .iter()
        .map(|u| u["password_hash"].clone())
        .collect();
    assert_eq!(hashes_after, hashes_before);
    assert_eq!(file["streams"][0]["name"], "Stream A");

    // Writing back the unchanged (normalised) config leaves the file byte-identical.
    let before = h.file();
    let rev = h.revision();
    let r = h
        .admin(Method::PUT, "/api/v1/config", Some(config.clone()))
        .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    assert_eq!(r.body["revision"], rev);
    assert_eq!(h.file(), before);

    // A placeholder for a secret that does not exist yet is refused with its path.
    let mut with_new = config.clone();
    with_new["streams"][0]["outputs"]
        .as_array_mut()
        .unwrap()
        .push(
            json!({ "type": "srt", "id": "srt", "enabled": false, "mode": "listener",
                      "port": 39002, "passphrase": "***" }),
        );
    let r = h.admin(Method::PUT, "/api/v1/config", Some(with_new)).await;
    assert_eq!(r.status, StatusCode::UNPROCESSABLE_ENTITY, "{}", r.body);
    assert_eq!(
        r.body["error"]["details"][0]["path"],
        "streams[0].outputs[1].passphrase"
    );
    assert_eq!(h.file(), before);

    // Validation without writing: same rules, problems with paths.
    let mut broken = config.clone();
    broken["streams"][0]["outputs"] =
        json!([{ "type": "udp", "id": "u", "address": "127.0.0.1", "port": 0 }]);
    let r = h
        .as_token(
            &h.tokens.admin,
            Method::POST,
            "/api/v1/config/validate",
            None,
            Some(broken),
        )
        .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    assert_eq!(r.body["data"]["valid"], false, "{}", r.body);
    assert_eq!(
        r.body["data"]["problems"][0]["path"], "streams[0].outputs[0].port",
        "{}",
        r.body
    );
    let r = h
        .as_token(
            &h.tokens.admin,
            Method::POST,
            "/api/v1/config/validate",
            None,
            Some(config),
        )
        .await;
    assert_eq!(r.body["data"]["valid"], true, "{}", r.body);
    assert_eq!(h.file(), before);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn read_only_mode_refuses_mutations_but_runtime_actions_work() {
    let h = Harness::start("readonly", true).await;
    let before = h.file();
    for (method, uri, body) in [
        (Method::PUT, "/api/v1/config", Some(h.file_json())),
        (
            Method::POST,
            "/api/v1/streams",
            Some(udp_stream("c", 39100)),
        ),
        (Method::POST, "/api/v1/streams/a/disable", None),
        (Method::DELETE, "/api/v1/users/olga", None),
    ] {
        let r = h.admin(method.clone(), uri, body).await;
        assert_eq!(
            r.status,
            StatusCode::FORBIDDEN,
            "{method} {uri}: {}",
            r.body
        );
        assert_eq!(r.body["error"]["code"], "config_read_only");
    }
    assert_eq!(h.file(), before);
    let r = h
        .admin(Method::POST, "/api/v1/streams/a/restart", None)
        .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    let r = h
        .as_token(&h.tokens.admin, Method::GET, "/api/v1/config", None, None)
        .await;
    assert_eq!(r.body["data"]["writable"], false);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn roles_per_mutation_route() {
    let h = Harness::start("roles", false).await;
    let ok = StatusCode::OK;
    let no = StatusCode::FORBIDDEN;
    // (method, uri, body, [admin, operator, observer]); every call is valid for an admin
    // and leaves the config as it was, so the order does not matter.
    let cases: Vec<(Method, &str, Option<Value>, [StatusCode; 3])> = vec![
        (Method::GET, "/api/v1/users", None, [ok, no, no]),
        (Method::GET, "/api/v1/streams/a", None, [ok, ok, ok]),
        (
            Method::POST,
            "/api/v1/config/validate",
            Some(h.file_json()),
            [ok, no, no],
        ),
        (
            Method::PUT,
            "/api/v1/config",
            Some(h.file_json()),
            [ok, no, no],
        ),
        (
            Method::PATCH,
            "/api/v1/streams/a",
            Some(json!({})),
            [ok, no, no],
        ),
        (Method::POST, "/api/v1/streams/a/enable", None, [ok, ok, no]),
        (
            Method::PUT,
            "/api/v1/users/olga",
            Some(json!({})),
            [ok, no, no],
        ),
    ];
    let tokens = [&h.tokens.admin, &h.tokens.operator, &h.tokens.observer];
    for (method, uri, body, expected) in cases {
        for (token, want) in tokens.iter().zip(expected) {
            let rev = h.revision();
            let r = h
                .as_token(token, method.clone(), uri, Some(&rev), body.clone())
                .await;
            assert_eq!(r.status, want, "{method} {uri}: {}", r.body);
            if want == no {
                assert_eq!(r.body["error"]["code"], "forbidden_role");
            }
        }
    }
    // A session needs the CSRF header for mutations, as everywhere.
    let (cookie, _csrf) = h.login("oscar", PASSWORD).await.unwrap();
    let r = h
        .call(
            Method::POST,
            "/api/v1/streams/a/enable",
            &[("cookie", &cookie), ("if-match", &h.revision())],
            None,
        )
        .await;
    assert_eq!(r.status, StatusCode::FORBIDDEN);
    assert_eq!(r.body["error"]["code"], "csrf_failed");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn user_management_and_own_password() {
    let h = Harness::start("users", false).await;
    let r = h
        .as_token(&h.tokens.admin, Method::GET, "/api/v1/users", None, None)
        .await;
    assert_eq!(r.status, StatusCode::OK);
    let users = r.body["data"].as_array().unwrap();
    assert_eq!(users.len(), 3);
    assert!(
        users.iter().all(|u| u.get("password_hash").is_none()),
        "{users:?}"
    );
    assert_eq!(users[0]["role"], "admin");

    // Create: the password is hashed server-side and works for login.
    let r = h
        .admin(
            Method::POST,
            "/api/v1/users",
            Some(json!({ "name": "nina", "password": "nina's password", "role": "operator" })),
        )
        .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    let stored = h.file_json()["users"][3]["password_hash"]
        .as_str()
        .unwrap()
        .to_owned();
    assert!(stored.starts_with("$argon2id$"), "{stored}");
    assert!(!h.file().contains("nina's password"));
    assert!(h.login("nina", "nina's password").await.is_some());
    let r = h
        .admin(
            Method::POST,
            "/api/v1/users",
            Some(json!({ "name": "nina", "password": "x", "role": "operator" })),
        )
        .await;
    assert_eq!(r.status, StatusCode::CONFLICT);
    assert_eq!(r.body["error"]["code"], "user_exists");

    // Update and admin password reset.
    let r = h
        .admin(
            Method::PUT,
            "/api/v1/users/nina",
            Some(json!({ "role": "observer", "allow": ["10.0.0.0/8"] })),
        )
        .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    let nina = h.store.config().users[3].clone();
    assert_eq!(nina.role, gammity_config::model::Role::Observer);
    assert_eq!(nina.allow.len(), 1);
    let r = h
        .admin(
            Method::PUT,
            "/api/v1/users/nina",
            Some(json!({ "allow": [] })),
        )
        .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    let r = h
        .admin(
            Method::POST,
            "/api/v1/users/nina/password",
            Some(json!({ "password": "reset by admin" })),
        )
        .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    assert!(h.login("nina", "nina's password").await.is_none());

    // Own password: proves the current one, needs a session (and its CSRF token).
    let (cookie, csrf) = h.login("nina", "reset by admin").await.unwrap();
    let session = [("cookie", cookie.as_str()), ("x-csrf-token", csrf.as_str())];
    let r = h
        .call(
            Method::POST,
            "/api/v1/auth/password",
            &session,
            Some(json!({ "current_password": "wrong", "new_password": "mine now" })),
        )
        .await;
    assert_eq!(r.status, StatusCode::FORBIDDEN, "{}", r.body);
    assert_eq!(r.body["error"]["code"], "wrong_password");
    let r = h
        .call(
            Method::POST,
            "/api/v1/auth/password",
            &session,
            Some(json!({ "current_password": "reset by admin", "new_password": "mine now" })),
        )
        .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    assert!(h.login("nina", "mine now").await.is_some());
    let r = h
        .as_token(
            &h.tokens.observer,
            Method::POST,
            "/api/v1/auth/password",
            None,
            Some(json!({ "current_password": "x", "new_password": "y" })),
        )
        .await;
    assert_eq!(
        r.status,
        StatusCode::BAD_REQUEST,
        "API tokens have no password"
    );

    // The last enabled admin cannot be removed, disabled or demoted.
    for (method, uri, body) in [
        (Method::DELETE, "/api/v1/users/ann", None),
        (
            Method::PUT,
            "/api/v1/users/ann",
            Some(json!({ "enabled": false })),
        ),
        (
            Method::PUT,
            "/api/v1/users/ann",
            Some(json!({ "role": "operator" })),
        ),
    ] {
        let r = h.admin(method, uri, body).await;
        assert_eq!(r.status, StatusCode::CONFLICT, "{uri}: {}", r.body);
        assert_eq!(r.body["error"]["code"], "last_admin");
    }
    let r = h.admin(Method::DELETE, "/api/v1/users/nina", None).await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    assert_eq!(h.store.config().users.len(), 3);
    let r = h.admin(Method::DELETE, "/api/v1/users/nina", None).await;
    assert_eq!(r.status, StatusCode::NOT_FOUND);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn concurrent_mutations_with_one_revision_let_one_win() {
    let h = Arc::new(Harness::start("race", false).await);
    let rev = h.revision();
    let calls = (0..6).map(|n| {
        let h = Arc::clone(&h);
        let rev = rev.clone();
        tokio::spawn(async move {
            h.as_token(
                &h.tokens.admin,
                Method::PATCH,
                "/api/v1/streams/a",
                Some(&rev),
                Some(json!({ "name": format!("writer {n}") })),
            )
            .await
            .status
        })
    });
    let mut statuses = Vec::new();
    for call in calls {
        statuses.push(call.await.unwrap());
    }
    let won = statuses.iter().filter(|s| **s == StatusCode::OK).count();
    let lost = statuses
        .iter()
        .filter(|s| **s == StatusCode::CONFLICT)
        .count();
    assert_eq!((won, lost), (1, 5), "{statuses:?}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_external_change_not_yet_loaded_is_a_conflict() {
    let h = Harness::start("external", false).await;
    let rev = h.revision();
    let mut edited = h.file_json();
    edited["streams"][0]["name"] = json!("edited by hand");
    let text = serde_json::to_string_pretty(&edited).unwrap();
    std::fs::write(&h.path, &text).unwrap();
    let r = h
        .as_token(
            &h.tokens.admin,
            Method::POST,
            "/api/v1/streams/a/disable",
            Some(&rev),
            None,
        )
        .await;
    assert_eq!(r.status, StatusCode::CONFLICT, "{}", r.body);
    assert_eq!(r.body["revision"], rev);
    assert_eq!(h.file(), text, "the external change was not overwritten");
}

// -- Change plans (dry runs) and the plan of every write -------------------------------------

fn mux_body(id: &str, bitrate: u32) -> Value {
    json!({
        "id": id, "tsid": 1, "onid": 2, "network_id": 2, "network_name": "Test net",
        "bitrate_kbps": bitrate,
        "services": [{ "stream": "a", "service_id": 101 }],
        "outputs": [{ "type": "http_ts", "id": "h" }]
    })
}

fn adapter_body(id: &str, frequency: u32) -> Value {
    json!({
        "id": id, "adapter": 9,
        "tune": { "system": "dvbs2", "frequency_mhz": frequency, "polarization": "v",
                  "symbol_rate": 27500 }
    })
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn config_plan_is_a_dry_run_with_secret_placeholders() {
    let h = Harness::start("plan-config", false).await;
    let rev = h.revision();
    let file = h.file();
    let r = h
        .as_token(&h.tokens.admin, Method::GET, "/api/v1/config", None, None)
        .await;
    let mut config = r.body["data"]["config"].clone();
    assert_eq!(config["streams"][1]["play"]["token_secret"], "***");

    // The redacted config sent back unchanged: nothing would change.
    let r = h
        .admin(Method::POST, "/api/v1/config/plan", Some(config.clone()))
        .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    let plan = &r.body["data"];
    assert_eq!(plan["severity"], "none", "{plan}");
    assert_eq!(plan["validation"]["valid"], true, "{plan}");
    assert_eq!(plan["base_revision"], rev.as_str());

    // A change to the stream with secrets: placeholders keep their values, only `b` moves.
    config["streams"][1]["outputs"][1]["port"] = json!(39005);
    let r = h
        .admin(
            Method::POST,
            "/api/v1/config/plan",
            Some(json!({ "config": config.clone() })),
        )
        .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    let plan = &r.body["data"];
    assert_eq!(plan["validation"]["valid"], true, "{plan}");
    assert_eq!(plan["severity"], "local", "{plan}");
    assert_eq!(plan["items"].as_array().unwrap().len(), 1, "{plan}");
    assert_eq!(plan["items"][0]["id"], "b");
    assert_eq!(plan["items"][0]["action"], "reconcile_outputs");
    assert_eq!(
        plan["items"][0]["fields"],
        json!(["streams[b].outputs[srt]"])
    );
    assert!(
        !plan.to_string().contains(PASSPHRASE) && !plan.to_string().contains(TOKEN_SECRET),
        "no secret in the plan: {plan}"
    );

    // flush_ms: every stream restarts.
    let mut global = config.clone();
    global["settings"] = json!({ "flush_ms": 25 });
    let r = h
        .admin(Method::POST, "/api/v1/config/plan", Some(global))
        .await;
    let plan = &r.body["data"];
    assert_eq!(plan["severity"], "global", "{plan}");
    assert_eq!(plan["items"][0]["affected_streams"], json!(["a", "b"]));

    // A placeholder for a secret that does not exist: invalid, with the path, still 200.
    let mut invalid = config.clone();
    invalid["streams"][0]["outputs"]
        .as_array_mut()
        .unwrap()
        .push(json!({
            "type": "srt", "id": "srt", "enabled": false, "mode": "listener", "port": 39002,
            "passphrase": "***"
        }));
    let r = h
        .admin(Method::POST, "/api/v1/config/plan", Some(invalid))
        .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    let plan = &r.body["data"];
    assert_eq!(plan["validation"]["valid"], false, "{plan}");
    assert_eq!(
        plan["validation"]["problems"][0]["path"],
        "streams[0].outputs[1].passphrase"
    );
    assert_eq!(plan["severity"], "none");
    assert_eq!(plan["items"], json!([]));

    // A semantic error is reported like /config/validate.
    let mut bad = config.clone();
    bad["streams"][0]["outputs"][0]["type"] = json!("udp");
    let r = h
        .admin(Method::POST, "/api/v1/config/plan", Some(bad))
        .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    assert_eq!(r.body["data"]["validation"]["valid"], false, "{}", r.body);

    // The revision is optional; a stale one is a conflict.
    let r = h
        .as_token(
            &h.tokens.admin,
            Method::POST,
            "/api/v1/config/plan",
            None,
            Some(config.clone()),
        )
        .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    let r = h
        .as_token(
            &h.tokens.admin,
            Method::POST,
            "/api/v1/config/plan",
            Some("0000000000000000"),
            Some(config.clone()),
        )
        .await;
    assert_eq!(r.status, StatusCode::CONFLICT, "{}", r.body);
    assert_eq!(r.body["revision"], rev.as_str());

    // Nothing was written by any plan.
    assert_eq!(h.revision(), rev);
    assert_eq!(h.file(), file);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn stream_plans_for_every_action() {
    let h = Harness::start("plan-streams", false).await;
    let rev = h.revision();
    let file = h.file();

    // Replace (default action) with the redacted stream: placeholders keep their values.
    let r = h
        .as_token(
            &h.tokens.admin,
            Method::GET,
            "/api/v1/streams/b",
            None,
            None,
        )
        .await;
    let mut b = r.body["data"].clone();
    assert_eq!(b["play"]["token_secret"], "***");
    b["name"] = json!("Stream B");
    let r = h
        .admin(Method::POST, "/api/v1/streams/b/plan", Some(b.clone()))
        .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    let plan = &r.body["data"];
    assert_eq!(plan["severity"], "meta", "{plan}");
    assert_eq!(plan["items"][0]["action"], "update_meta");
    assert_eq!(plan["items"][0]["fields"], json!(["streams[b].name"]));

    // An input change restarts only `b`.
    b["inputs"][0]["path"] = json!(fixture("mpeg2_mp2_spts.ts"));
    let r = h
        .admin(
            Method::POST,
            "/api/v1/streams/b/plan?action=replace",
            Some(b),
        )
        .await;
    let plan = &r.body["data"];
    assert_eq!(plan["severity"], "local", "{plan}");
    assert_eq!(plan["items"][0]["action"], "restart");
    assert_eq!(
        plan["summary"],
        "Only stream `b` restarts; the other 1 stream keeps running."
    );

    // Patch.
    let r = h
        .admin(
            Method::POST,
            "/api/v1/streams/a/plan?action=patch",
            Some(json!({ "tags": ["news"] })),
        )
        .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    assert_eq!(r.body["data"]["items"][0]["action"], "update_meta");

    // Create: the id comes from the path; an existing id is the same 409 as the write.
    let r = h
        .admin(
            Method::POST,
            "/api/v1/streams/c/plan?action=create",
            Some(udp_stream("c", 39100)),
        )
        .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    assert_eq!(r.body["data"]["items"][0]["action"], "add");
    assert_eq!(r.body["data"]["items"][0]["id"], "c");
    let r = h
        .admin(
            Method::POST,
            "/api/v1/streams/a/plan?action=create",
            Some(udp_stream("a", 39100)),
        )
        .await;
    assert_eq!(r.status, StatusCode::CONFLICT, "{}", r.body);
    assert_eq!(r.body["error"]["code"], "stream_exists");
    let r = h
        .admin(
            Method::POST,
            "/api/v1/streams/c/plan?action=create",
            Some(udp_stream("d", 39100)),
        )
        .await;
    assert_eq!(r.status, StatusCode::BAD_REQUEST, "{}", r.body);

    // Delete.
    let r = h
        .admin(Method::POST, "/api/v1/streams/a/plan?action=delete", None)
        .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    let plan = &r.body["data"];
    assert_eq!(plan["items"][0]["action"], "remove");
    assert!(
        plan["items"][0]["description"]
            .as_str()
            .unwrap()
            .starts_with("Deletes stream `a`"),
        "{plan}"
    );

    // Unknown stream, unknown action, invalid body.
    let r = h
        .admin(
            Method::POST,
            "/api/v1/streams/nope/plan",
            Some(udp_stream("nope", 1)),
        )
        .await;
    assert_eq!(r.status, StatusCode::NOT_FOUND, "{}", r.body);
    let r = h
        .admin(Method::POST, "/api/v1/streams/a/plan?action=bogus", None)
        .await;
    assert_eq!(r.status, StatusCode::BAD_REQUEST, "{}", r.body);
    let r = h
        .admin(
            Method::POST,
            "/api/v1/streams/a/plan",
            Some(json!({ "id": "a", "inputs": [] })),
        )
        .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    assert_eq!(r.body["data"]["validation"]["valid"], false, "{}", r.body);

    assert_eq!(h.revision(), rev, "plans write nothing");
    assert_eq!(h.file(), file);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn multiplex_and_adapter_plans() {
    let h = Harness::start("plan-mux", false).await;

    // Multiplex: create (plan, then for real), replace with a new bitrate, delete.
    let r = h
        .admin(
            Method::POST,
            "/api/v1/multiplexes/m/plan?action=create",
            Some(mux_body("m", 15000)),
        )
        .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    assert_eq!(r.body["data"]["validation"]["valid"], true, "{}", r.body);
    assert_eq!(r.body["data"]["items"][0]["kind"], "multiplex");
    assert_eq!(r.body["data"]["items"][0]["action"], "added");
    let r = h
        .admin(
            Method::POST,
            "/api/v1/multiplexes",
            Some(mux_body("m", 15000)),
        )
        .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    assert_eq!(r.body["plan"]["items"][0]["action"], "added", "{}", r.body);
    let r = h
        .admin(
            Method::POST,
            "/api/v1/multiplexes/m/plan",
            Some(mux_body("m", 20000)),
        )
        .await;
    let plan = &r.body["data"];
    assert_eq!(plan["severity"], "wide", "{plan}");
    assert_eq!(plan["items"][0]["action"], "restart");
    assert_eq!(plan["items"][0]["affected_streams"], json!(["a"]));
    let r = h
        .admin(
            Method::POST,
            "/api/v1/multiplexes/m/plan?action=patch",
            Some(json!({ "name": "Mux" })),
        )
        .await;
    assert_eq!(r.body["data"]["severity"], "meta", "{}", r.body);
    let r = h
        .admin(
            Method::POST,
            "/api/v1/multiplexes/m/plan?action=delete",
            None,
        )
        .await;
    assert_eq!(
        r.body["data"]["items"][0]["action"], "removed",
        "{}",
        r.body
    );

    // A restart of stream `a` now reaches the multiplex.
    let r = h
        .admin(
            Method::POST,
            "/api/v1/streams/a/plan?action=patch",
            Some(json!({ "processing": { "drop_pids": [256] } })),
        )
        .await;
    let plan = &r.body["data"];
    assert_eq!(plan["severity"], "wide", "{plan}");
    assert_eq!(plan["items"][0]["affected_multiplexes"], json!(["m"]));

    // Adapters: create, replace (retune), delete; no patch.
    let r = h
        .admin(
            Method::POST,
            "/api/v1/adapters/a1/plan?action=create",
            Some(adapter_body("a1", 11778)),
        )
        .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    assert_eq!(r.body["data"]["items"][0]["action"], "added", "{}", r.body);
    let r = h
        .admin(
            Method::POST,
            "/api/v1/adapters",
            Some(adapter_body("a1", 11778)),
        )
        .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    let r = h
        .admin(
            Method::POST,
            "/api/v1/adapters/a1/plan",
            Some(adapter_body("a1", 11954)),
        )
        .await;
    let plan = &r.body["data"];
    assert_eq!(plan["items"][0]["action"], "retune", "{plan}");
    assert_eq!(
        plan["severity"], "local",
        "no stream uses the adapter: {plan}"
    );
    let r = h
        .admin(Method::POST, "/api/v1/adapters/a1/plan?action=delete", None)
        .await;
    assert_eq!(
        r.body["data"]["items"][0]["action"], "removed",
        "{}",
        r.body
    );
    let r = h
        .admin(
            Method::POST,
            "/api/v1/adapters/a1/plan?action=patch",
            Some(json!({})),
        )
        .await;
    assert_eq!(r.status, StatusCode::BAD_REQUEST, "{}", r.body);
    let r = h
        .admin(
            Method::POST,
            "/api/v1/adapters/zz/plan",
            Some(adapter_body("zz", 11778)),
        )
        .await;
    assert_eq!(r.status, StatusCode::NOT_FOUND, "{}", r.body);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn plan_routes_need_the_role_of_the_write() {
    let h = Harness::start("plan-roles", false).await;
    let ok = StatusCode::OK;
    let no = StatusCode::FORBIDDEN;
    let cases: Vec<(&str, Option<Value>)> = vec![
        ("/api/v1/config/plan", Some(h.file_json())),
        ("/api/v1/streams/a/plan", Some(udp_stream("a", 39200))),
        ("/api/v1/streams/a/plan?action=delete", None),
        (
            "/api/v1/multiplexes/m/plan?action=create",
            Some(mux_body("m", 15000)),
        ),
        (
            "/api/v1/adapters/a1/plan?action=create",
            Some(adapter_body("a1", 11778)),
        ),
    ];
    let tokens = [
        (&h.tokens.admin, ok),
        (&h.tokens.operator, no),
        (&h.tokens.observer, no),
    ];
    for (uri, body) in cases {
        for (token, want) in tokens {
            let r = h
                .as_token(token, Method::POST, uri, None, body.clone())
                .await;
            assert_eq!(r.status, want, "POST {uri}: {}", r.body);
            if want == no {
                assert_eq!(r.body["error"]["code"], "forbidden_role");
            }
        }
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn writes_answer_with_the_applied_plan() {
    let h = Harness::start("plan-writes", false).await;
    let before = h.stats_of("a");
    let r = h
        .admin(
            Method::PATCH,
            "/api/v1/streams/a",
            Some(json!({ "name": "Stream A" })),
        )
        .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    // The old fields stay where they were.
    assert_eq!(r.body["data"]["id"], "a");
    assert_eq!(r.body["data"]["revision"], r.body["revision"]);
    let plan = &r.body["plan"];
    assert_eq!(plan["severity"], "meta", "{plan}");
    assert_eq!(plan["items"][0]["fields"], json!(["streams[a].name"]));
    assert_ne!(plan["base_revision"], r.body["revision"]);

    let r = h
        .admin(
            Method::PATCH,
            "/api/v1/streams/a",
            Some(json!({ "outputs": [{ "type": "http_ts", "id": "http" },
                                      { "type": "http_ts", "id": "http2", "path": "/play/a2" }] })),
        )
        .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    assert_eq!(r.body["plan"]["items"][0]["action"], "reconcile_outputs");
    assert_eq!(
        h.stats_of("a"),
        before,
        "an output change does not restart a"
    );

    // Operator actions answer with a plan too.
    let r = h
        .admin(Method::POST, "/api/v1/streams/b/disable", None)
        .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    assert_eq!(r.body["plan"]["items"][0]["action"], "remove", "{}", r.body);
    assert!(
        r.body["plan"]["items"][0]["description"]
            .as_str()
            .unwrap()
            .starts_with("Disables stream `b`"),
        "{}",
        r.body
    );

    // A no-op write: same revision, plan `none`.
    let rev = h.revision();
    let r = h
        .admin(
            Method::PATCH,
            "/api/v1/streams/a",
            Some(json!({ "name": "Stream A" })),
        )
        .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    assert_eq!(r.body["revision"], rev.as_str());
    assert_eq!(r.body["plan"]["severity"], "none", "{}", r.body);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn renaming_a_stream_moves_every_reference() {
    let h = Harness::start("rename", false).await;
    // References to `a`: a multiplex service and the promo of b's access policy.
    let r = h
        .admin(
            Method::POST,
            "/api/v1/multiplexes",
            Some(mux_body("m", 15000)),
        )
        .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    let r = h
        .admin(
            Method::PATCH,
            "/api/v1/streams/b",
            Some(json!({ "play": { "promo": { "stream": "a" } } })),
        )
        .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);

    // The plan of the rename names the URLs and the references.
    let rev = h.revision();
    let r = h
        .admin(
            Method::POST,
            "/api/v1/streams/a/plan?action=rename",
            Some(json!({ "id": "news" })),
        )
        .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    let plan = &r.body["data"];
    assert_eq!(plan["validation"]["valid"], true, "{plan}");
    assert_eq!(plan["severity"], "wide", "{plan}");
    let item = plan["items"]
        .as_array()
        .unwrap()
        .iter()
        .find(|i| i["action"] == "rename")
        .expect("a rename item")
        .clone();
    assert_eq!(item["id"], "news");
    assert_eq!(item["interrupts"], true);
    assert_eq!(item["affected_streams"], json!(["b"]));
    assert_eq!(item["affected_multiplexes"], json!(["m"]));
    let text = item["description"].as_str().unwrap();
    assert!(text.contains("`/play/a` becomes `/play/news`"), "{text}");
    assert!(text.contains("`m`") && text.contains("`b`"), "{text}");
    let fields = item["fields"].to_string();
    assert!(fields.contains("streams[a].id"), "{fields}");
    assert!(
        fields.contains("multiplexes[m].services[101].stream"),
        "{fields}"
    );
    assert!(fields.contains("streams[b].play.promo.stream"), "{fields}");
    // No separate remove/add items for the stream.
    assert!(
        !plan["items"]
            .as_array()
            .unwrap()
            .iter()
            .any(|i| i["kind"] == "stream" && (i["action"] == "remove" || i["action"] == "add")),
        "{plan}"
    );
    assert_eq!(h.revision(), rev, "the plan wrote nothing");

    // Collisions with a stream or a multiplex id.
    for taken in ["b", "m"] {
        let r = h
            .admin(
                Method::POST,
                "/api/v1/streams/a/rename",
                Some(json!({ "id": taken })),
            )
            .await;
        assert_eq!(r.status, StatusCode::CONFLICT, "{taken}: {}", r.body);
        assert_eq!(r.body["error"]["code"], "stream_exists");
    }
    let r = h
        .admin(Method::POST, "/api/v1/streams/a/rename", Some(json!({})))
        .await;
    assert_eq!(r.status, StatusCode::BAD_REQUEST, "{}", r.body);
    let r = h
        .admin(
            Method::POST,
            "/api/v1/streams/nope/rename",
            Some(json!({ "id": "x" })),
        )
        .await;
    assert_eq!(r.status, StatusCode::NOT_FOUND, "{}", r.body);
    assert_eq!(h.revision(), rev);

    // The rename itself: every reference follows, the stream runs under the new id.
    let r = h
        .admin(
            Method::POST,
            "/api/v1/streams/a/rename",
            Some(json!({ "id": "news" })),
        )
        .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    assert_eq!(r.body["data"]["id"], "news");
    assert_eq!(r.body["plan"]["items"][0]["action"], "rename", "{}", r.body);
    let file = h.file_json();
    let ids: Vec<&str> = file["streams"]
        .as_array()
        .unwrap()
        .iter()
        .map(|s| s["id"].as_str().unwrap())
        .collect();
    assert_eq!(ids, vec!["news", "b"], "the stream keeps its position");
    assert_eq!(file["multiplexes"][0]["services"][0]["stream"], "news");
    assert_eq!(file["streams"][1]["play"]["promo"]["stream"], "news");
    assert_eq!(
        file["streams"][1]["play"]["token_secret"], TOKEN_SECRET,
        "secrets survive"
    );
    h.wait_for("news runs and a is gone", || {
        h.view.stream(&StreamId::new("news")).is_some()
            && h.view.stream(&StreamId::new("a")).is_none()
    })
    .await;

    // A rename and a settings change in one save.
    let mut stream = h.file_json()["streams"][0].clone();
    stream["name"] = json!("News");
    stream.as_object_mut().unwrap().remove("id");
    let r = h
        .admin(
            Method::POST,
            "/api/v1/streams/news/rename",
            Some(json!({ "id": "news2", "stream": stream })),
        )
        .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    let file = h.file_json();
    assert_eq!(file["streams"][0]["id"], "news2");
    assert_eq!(file["streams"][0]["name"], "News");
    assert_eq!(file["multiplexes"][0]["services"][0]["stream"], "news2");
    let item = &r.body["plan"]["items"][0];
    assert_eq!(item["action"], "rename", "{}", r.body);
    assert!(
        item["description"]
            .as_str()
            .unwrap()
            .contains("`/play/news` becomes `/play/news2`"),
        "{item}"
    );
}
