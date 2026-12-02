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
const TOKEN_SECRET: &str = "play-token-for-tests";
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
        // A static access backend: its token is a secret, and it refers to stream `a`.
        "auth": { "backends": [{ "type": "static", "id": "list",
                                 "tokens": [{ "token": TOKEN_SECRET, "streams": ["a"] }] }] },
        "streams": [
            { "id": "a", "inputs": input, "outputs": [{ "type": "http_ts", "id": "http" }] },
            { "id": "b", "inputs": input,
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
    assert_eq!(r.body["data"]["outputs"][1]["passphrase"], "***");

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
    assert_eq!(config["auth"]["backends"][0]["tokens"][0]["token"], "***");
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
    assert_eq!(
        file["auth"]["backends"][0]["tokens"][0]["token"],
        TOKEN_SECRET
    );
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
            Some(json!({ "current_password": "wrong", "new_password": "mine now, for good" })),
        )
        .await;
    assert_eq!(r.status, StatusCode::FORBIDDEN, "{}", r.body);
    assert_eq!(r.body["error"]["code"], "wrong_password");
    let r = h
        .call(
            Method::POST,
            "/api/v1/auth/password",
            &session,
            Some(json!({ "current_password": "reset by admin", "new_password": "mine now, for good" })),
        )
        .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    assert!(h.login("nina", "mine now, for good").await.is_some());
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
    assert_eq!(config["auth"]["backends"][0]["tokens"][0]["token"], "***");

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

/// "Pin defaults" writes settings with the value they have when left out: the plan says nothing
/// restarts and applying it leaves the running streams alone.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn pinning_defaults_plans_nothing_and_restarts_no_stream() {
    let h = Harness::start("pin-defaults", false).await;
    let r = h
        .as_token(&h.tokens.admin, Method::GET, "/api/v1/config", None, None)
        .await;
    let mut config = r.body["data"]["config"].clone();
    // What "Pin all defaults" fills in: optional settings of the inputs and outputs, and the
    // sections the file leaves out.
    for stream in config["streams"].as_array_mut().unwrap() {
        stream["inputs"][0]["timeout_s"] = json!(5);
        stream["inputs"][0]["loop"] = json!(true);
        stream["inputs"][0]["pace"] = json!("pcr");
    }
    config["settings"] = json!({
        "ffmpeg_path": "ffmpeg", "update": { "api": true }, "quality": {}, "flush_ms": 5
    });
    config["epg"] =
        json!({ "defaults": { "language": "eng", "schedule": true, "schedule_days": 3 } });
    config["monitoring"] = json!({});

    let r = h
        .admin(Method::POST, "/api/v1/config/plan", Some(config.clone()))
        .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    let plan = &r.body["data"];
    assert_eq!(plan["validation"]["valid"], true, "{plan}");
    assert_eq!(plan["severity"], "none", "{plan}");
    assert_eq!(plan["items"], json!([]), "{plan}");

    let started = |h: &Harness| -> Vec<(u64, u64)> {
        ["a", "b"]
            .iter()
            .map(|id| {
                let s = h.view.stream(&StreamId::new(*id)).unwrap().stats.snapshot();
                (s.starts, s.restarts)
            })
            .collect()
    };
    let before = started(&h);
    let r = h.admin(Method::PUT, "/api/v1/config", Some(config)).await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    // The file now has the settings written down.
    assert_eq!(h.file_json()["streams"][0]["inputs"][0]["timeout_s"], 5);
    tokio::time::sleep(Duration::from_millis(800)).await;
    assert_eq!(started(&h), before, "no stream restarted");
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
    assert_eq!(b["outputs"][1]["passphrase"], "***");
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
    // References to `a`: a multiplex service and a token of the static access backend.
    let r = h
        .admin(
            Method::POST,
            "/api/v1/multiplexes",
            Some(mux_body("m", 15000)),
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
    // The token of the static backend follows the new id: a change of the access rules, which
    // is global (the stream itself is a wide change).
    assert_eq!(plan["severity"], "global", "{plan}");
    assert!(
        plan["items"]
            .as_array()
            .unwrap()
            .iter()
            .any(|i| i["id"] == "auth" && i["fields"] == json!(["auth.backends"])),
        "{plan}"
    );
    let item = plan["items"]
        .as_array()
        .unwrap()
        .iter()
        .find(|i| i["action"] == "rename")
        .expect("a rename item")
        .clone();
    assert_eq!(item["id"], "news");
    assert_eq!(item["interrupts"], true);
    assert_eq!(item["affected_streams"], json!([]));
    assert_eq!(item["affected_multiplexes"], json!(["m"]));
    let text = item["description"].as_str().unwrap();
    assert!(text.contains("`/play/a` becomes `/play/news`"), "{text}");
    assert!(text.contains("`m`"), "{text}");
    let fields = item["fields"].to_string();
    assert!(fields.contains("streams[a].id"), "{fields}");
    assert!(
        fields.contains("multiplexes[m].services[101].stream"),
        "{fields}"
    );
    assert!(
        fields.contains("auth.backends[list].tokens[0].streams[0]"),
        "{fields}"
    );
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
    assert!(
        r.body["plan"]["items"]
            .as_array()
            .unwrap()
            .iter()
            .any(|i| i["action"] == "rename"),
        "{}",
        r.body
    );
    let file = h.file_json();
    let ids: Vec<&str> = file["streams"]
        .as_array()
        .unwrap()
        .iter()
        .map(|s| s["id"].as_str().unwrap())
        .collect();
    assert_eq!(ids, vec!["news", "b"], "the stream keeps its position");
    assert_eq!(file["multiplexes"][0]["services"][0]["stream"], "news");
    assert_eq!(
        file["auth"]["backends"][0]["tokens"][0]["streams"][0],
        "news"
    );
    assert_eq!(
        file["auth"]["backends"][0]["tokens"][0]["token"], TOKEN_SECRET,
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
    let item = r.body["plan"]["items"]
        .as_array()
        .unwrap()
        .iter()
        .find(|i| i["action"] == "rename")
        .unwrap_or_else(|| panic!("a rename item: {}", r.body));
    assert!(
        item["description"]
            .as_str()
            .unwrap()
            .contains("`/play/news` becomes `/play/news2`"),
        "{item}"
    );
}

/// Adapters and multiplexes rename like streams: the references follow in the same change.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn renaming_an_adapter_and_a_multiplex_moves_their_references() {
    let h = Harness::start("rename-entities", false).await;
    let r = h
        .admin(
            Method::POST,
            "/api/v1/adapters",
            Some(adapter_body("a1", 11000)),
        )
        .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    let r = h
        .admin(
            Method::POST,
            "/api/v1/multiplexes",
            Some(mux_body("m", 15000)),
        )
        .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    // A stream with a `dvb` input on the adapter.
    let r = h
        .admin(
            Method::POST,
            "/api/v1/streams",
            Some(json!({
                "id": "sat", "enabled": false,
                "inputs": [{ "type": "dvb", "id": "dvb", "adapter": "a1", "pnr": 1 }],
                "outputs": []
            })),
        )
        .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);

    // The plan of an adapter rename writes nothing.
    let rev = h.revision();
    let r = h
        .admin(
            Method::POST,
            "/api/v1/adapters/a1/plan?action=rename",
            Some(json!({ "id": "dvbs2-1" })),
        )
        .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    assert_eq!(r.body["data"]["validation"]["valid"], true, "{}", r.body);
    assert_eq!(h.revision(), rev);

    // Collisions, unknown ids, a missing id.
    let r = h
        .admin(
            Method::POST,
            "/api/v1/adapters/a1/rename",
            Some(json!({ "id": "a1" })),
        )
        .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    let r = h
        .admin(
            Method::POST,
            "/api/v1/adapters/nope/rename",
            Some(json!({ "id": "x" })),
        )
        .await;
    assert_eq!(r.status, StatusCode::NOT_FOUND, "{}", r.body);
    assert_eq!(r.body["error"]["code"], "adapter_not_found");
    let r = h
        .admin(Method::POST, "/api/v1/adapters/a1/rename", Some(json!({})))
        .await;
    assert_eq!(r.status, StatusCode::BAD_REQUEST, "{}", r.body);

    // The adapter rename: the input follows.
    let r = h
        .admin(
            Method::POST,
            "/api/v1/adapters/a1/rename",
            Some(json!({ "id": "dvbs2-1" })),
        )
        .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    assert_eq!(r.body["data"]["id"], "dvbs2-1");
    let file = h.file_json();
    assert_eq!(file["adapters"][0]["id"], "dvbs2-1");
    let sat = file["streams"]
        .as_array()
        .unwrap()
        .iter()
        .find(|s| s["id"] == "sat")
        .unwrap()
        .clone();
    assert_eq!(sat["inputs"][0]["adapter"], "dvbs2-1");

    // A multiplex rename shares the id namespace with the streams.
    for taken in ["a", "b", "m"] {
        if taken == "m" {
            continue;
        }
        let r = h
            .admin(
                Method::POST,
                "/api/v1/multiplexes/m/rename",
                Some(json!({ "id": taken })),
            )
            .await;
        assert_eq!(r.status, StatusCode::CONFLICT, "{taken}: {}", r.body);
        assert_eq!(r.body["error"]["code"], "multiplex_exists");
    }
    let r = h
        .admin(
            Method::POST,
            "/api/v1/multiplexes/m/rename",
            Some(json!({ "id": "main" })),
        )
        .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    assert_eq!(h.file_json()["multiplexes"][0]["id"], "main");
}

/// `POST /config/rename-id` rewrites a config body and writes nothing.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn rename_id_rewrites_references_in_a_candidate_config() {
    let h = Harness::start("rename-id", false).await;
    let r = h
        .admin(
            Method::POST,
            "/api/v1/multiplexes",
            Some(mux_body("m", 15000)),
        )
        .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    let rev = h.revision();

    // Against the running config.
    let r = h
        .admin(
            Method::POST,
            "/api/v1/config/rename-id",
            Some(json!({ "renames": [{ "kind": "stream", "old": "a", "new": "news" }] })),
        )
        .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    let config = &r.body["data"]["config"];
    assert_eq!(config["streams"][0]["id"], "news");
    assert_eq!(config["multiplexes"][0]["services"][0]["stream"], "news");
    let refs = r.body["data"]["references"].to_string();
    assert!(
        refs.contains("streams[a].id") && refs.contains("multiplexes[m]"),
        "{refs}"
    );

    // Against a body of the caller, the entries already renamed (`own: false`).
    let r = h
        .admin(
            Method::POST,
            "/api/v1/config/rename-id",
            Some(json!({
                "renames": [{ "kind": "stream", "old": "a", "new": "news" }],
                "own": false,
                "config": { "version": 1,
                    "streams": [{ "id": "news", "inputs": [], "outputs": [] }],
                    "multiplexes": [{ "id": "m", "services": [{ "stream": "a", "service_id": 1 }] }] }
            })),
        )
        .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    assert_eq!(
        r.body["data"]["config"]["multiplexes"][0]["services"][0]["stream"],
        "news"
    );

    for bad in [
        json!({}),
        json!({ "renames": [{ "kind": "nope", "old": "a", "new": "b" }] }),
        json!({ "renames": [{ "kind": "input", "old": "a", "new": "b" }] }),
        json!({ "renames": [{ "kind": "stream", "old": "a" }] }),
    ] {
        let r = h
            .admin(Method::POST, "/api/v1/config/rename-id", Some(bad.clone()))
            .await;
        assert_eq!(r.status, StatusCode::BAD_REQUEST, "{bad}: {}", r.body);
    }
    // Observers may not call it (like every other change helper).
    assert_eq!(h.revision(), rev, "nothing was written");
}

/// The dashboard flow of renaming a softcam whose secrets it never saw: the rewrite of the
/// references, then `PUT /config` naming the rename. Without the rename the placeholders are
/// refused; with a rename that does not fit they are refused too.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_renamed_softcam_keeps_its_secrets_through_put_config() {
    let h = Harness::start("rename-softcam", false).await;
    let mut file = h.file_json();
    file["softcam"] = json!([
        { "id": "cam1", "type": "newcamd", "host": "cam.invalid", "port": 15050,
          "user": "u", "password": "cam-pw-secret", "des_key": "0102030405060708091011121314" },
        { "id": "cam2", "type": "newcamd", "host": "cam2.invalid", "port": 15050,
          "user": "u", "password": "other-pw-secret" }
    ]);
    file["streams"][0]["inputs"][0]["descramble"] = json!({ "type": "cam", "cams": ["cam1"] });
    file["descramble"] = json!({ "type": "cam", "cams": ["cam2", "cam1"] });
    let r = h.admin(Method::PUT, "/api/v1/config", Some(file)).await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);

    // What the dashboard holds: the redacted config, the first softcam renamed in the form.
    let shown = h
        .as_token(&h.tokens.admin, Method::GET, "/api/v1/config", None, None)
        .await
        .body["data"]["config"]
        .clone();
    let mut form = shown.clone();
    form["softcam"][0]["id"] = json!("renamed");
    let rename = json!({ "kind": "softcam", "old": "cam1", "new": "renamed" });
    let r = h
        .admin(
            Method::POST,
            "/api/v1/config/rename-id",
            Some(json!({ "renames": [rename], "own": false, "config": form })),
        )
        .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    let rewritten = r.body["data"]["config"].clone();
    assert_eq!(
        rewritten["streams"][0]["inputs"][0]["descramble"]["cams"],
        json!(["renamed"])
    );
    assert_eq!(rewritten["descramble"]["cams"], json!(["cam2", "renamed"]));
    assert!(
        !r.body.to_string().contains("cam-pw-secret"),
        "no plaintext in the answer"
    );

    // No rename named: the placeholders of the renamed softcam have no stored counterpart.
    let rev = h.revision();
    let r = h
        .admin(Method::PUT, "/api/v1/config", Some(rewritten.clone()))
        .await;
    assert_eq!(r.status, StatusCode::UNPROCESSABLE_ENTITY, "{}", r.body);
    assert_eq!(h.revision(), rev);
    // A rename that does not describe the change is refused as well.
    let mut wrong = rewritten.clone();
    wrong["renames"] = json!([{ "kind": "softcam", "old": "cam2", "new": "renamed" }]);
    let r = h.admin(Method::PUT, "/api/v1/config", Some(wrong)).await;
    assert_eq!(r.status, StatusCode::UNPROCESSABLE_ENTITY, "{}", r.body);

    // With the rename: accepted, the secrets stay and the references moved.
    let mut body = rewritten;
    body["renames"] = json!([rename]);
    let r = h.admin(Method::PUT, "/api/v1/config", Some(body)).await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    let file = h.file_json();
    assert_eq!(file["softcam"][0]["id"], "renamed");
    assert_eq!(file["softcam"][0]["password"], "cam-pw-secret");
    assert_eq!(file["softcam"][1]["password"], "other-pw-secret");
    assert_eq!(
        file["streams"][0]["inputs"][0]["descramble"]["cams"],
        json!(["renamed"])
    );
    assert_eq!(file["descramble"]["cams"], json!(["cam2", "renamed"]));
}

/// None of the rename routes answers with a plaintext secret.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn rename_routes_never_answer_with_plaintext_secrets() {
    let h = Harness::start("rename-secrets", false).await;
    let r = h
        .admin(
            Method::POST,
            "/api/v1/adapters",
            Some(adapter_body("a1", 11000)),
        )
        .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    let r = h
        .admin(
            Method::POST,
            "/api/v1/multiplexes",
            Some(mux_body("m", 15000)),
        )
        .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    let secrets = [PASSPHRASE];
    let replies = [
        h.admin(
            Method::POST,
            "/api/v1/config/rename-id",
            Some(json!({ "renames": [{ "kind": "stream", "old": "b", "new": "bb" }] })),
        )
        .await,
        h.admin(
            Method::POST,
            "/api/v1/streams/b/plan?action=rename",
            Some(json!({ "id": "bb" })),
        )
        .await,
        h.admin(
            Method::POST,
            "/api/v1/streams/b/rename",
            Some(json!({ "id": "bb" })),
        )
        .await,
        h.admin(
            Method::POST,
            "/api/v1/adapters/a1/rename",
            Some(json!({ "id": "dvbs2-1" })),
        )
        .await,
        h.admin(
            Method::POST,
            "/api/v1/multiplexes/m/rename",
            Some(json!({ "id": "main" })),
        )
        .await,
    ];
    for r in &replies {
        assert_eq!(r.status, StatusCode::OK, "{}", r.body);
        let text = r.body.to_string();
        for secret in secrets {
            assert!(!text.contains(secret), "plaintext secret in {text}");
        }
    }
    // The stream rename kept b's secrets in the file (the placeholders were restored).
    let file = h.file_json();
    let renamed = &file["streams"][1];
    assert_eq!(renamed["id"], "bb");
    assert_eq!(renamed["outputs"][1]["passphrase"], PASSPHRASE);
}

/// One bulk request as `token`, based on the running revision.
async fn bulk(h: &Harness, token: &str, entity: &str, plan: bool, body: Value) -> Reply {
    let rev = h.revision();
    let uri = format!("/api/v1/bulk/{entity}{}", if plan { "/plan" } else { "" });
    h.as_token(token, Method::POST, &uri, Some(&rev), Some(body))
        .await
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn bulk_actions_on_streams_are_one_change_with_a_plan_and_a_revision() {
    let h = Harness::start("bulk-streams", false).await;
    let admin = h.tokens.admin.clone();
    let b_before = h.stats_of("b").expect("b runs");

    // The dry run says what saving does and writes nothing.
    let file_before = h.file();
    let revision_before = h.revision();
    let r = bulk(
        &h,
        &admin,
        "streams",
        true,
        json!({ "action": "disable", "ids": ["a", "b"] }),
    )
    .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    assert_eq!(r.body["data"]["validation"]["valid"], true, "{}", r.body);
    assert_ne!(r.body["data"]["severity"], "none", "{}", r.body);
    assert_eq!(h.file(), file_before);
    assert_eq!(h.revision(), revision_before);

    // The write: both streams in one change, one new revision.
    let r = bulk(
        &h,
        &admin,
        "streams",
        false,
        json!({ "action": "disable", "ids": ["a", "b", "a"] }),
    )
    .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    assert_eq!(r.body["data"]["count"], 2, "an id is counted once");
    assert_eq!(r.body["data"]["ids"], json!(["a", "b"]));
    assert_ne!(h.revision(), revision_before);
    assert_eq!(r.body["revision"], r.body["data"]["revision"]);
    let file = h.file_json();
    assert_eq!(file["streams"][0]["enabled"], false);
    assert_eq!(file["streams"][1]["enabled"], false);
    h.wait_for("both streams to stop", || {
        h.stats_of("a").is_none() && h.stats_of("b").is_none()
    })
    .await;

    // Back on, as an operator (turning streams on and off is an operator action).
    let operator = h.tokens.operator.clone();
    let r = bulk(
        &h,
        &operator,
        "streams",
        false,
        json!({ "action": "enable", "ids": ["a", "b"] }),
    )
    .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    assert!(h.file_json()["streams"][0].get("enabled").is_none());
    h.wait_for("both streams to start", || {
        h.stats_of("a").is_some() && h.stats_of("b").is_some()
    })
    .await;
    assert_ne!(
        h.stats_of("b"),
        Some(b_before),
        "b restarted after being off"
    );

    // Tags and category.
    let r = bulk(
        &h,
        &admin,
        "streams",
        false,
        json!({ "action": "add_tags", "ids": ["a", "b"], "tags": ["news", " hd ", "news", ""] }),
    )
    .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    assert_eq!(h.file_json()["streams"][0]["tags"], json!(["news", "hd"]));
    let r = bulk(
        &h,
        &admin,
        "streams",
        false,
        json!({ "action": "remove_tags", "ids": ["a"], "tags": ["news"] }),
    )
    .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    let file = h.file_json();
    assert_eq!(file["streams"][0]["tags"], json!(["hd"]));
    assert_eq!(file["streams"][1]["tags"], json!(["news", "hd"]));
    let r = bulk(
        &h,
        &admin,
        "streams",
        false,
        json!({ "action": "set_tags", "ids": ["b"], "tags": ["only"] }),
    )
    .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    assert_eq!(h.file_json()["streams"][1]["tags"], json!(["only"]));
    let r = bulk(
        &h,
        &admin,
        "streams",
        false,
        json!({ "action": "set_category", "ids": ["a", "b"], "category": "Sports" }),
    )
    .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    assert_eq!(h.file_json()["streams"][0]["category"], "Sports");
    let r = bulk(
        &h,
        &admin,
        "streams",
        false,
        json!({ "action": "set_category", "ids": ["a"] }),
    )
    .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    assert!(h.file_json()["streams"][0].get("category").is_none());

    // A change that changes nothing is a plan without items.
    let r = bulk(
        &h,
        &admin,
        "streams",
        true,
        json!({ "action": "add_tags", "ids": ["b"], "tags": ["only"] }),
    )
    .await;
    assert_eq!(r.body["data"]["severity"], "none", "{}", r.body);

    // Delete.
    let r = bulk(
        &h,
        &admin,
        "streams",
        false,
        json!({ "action": "delete", "ids": ["a", "b"] }),
    )
    .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    assert!(
        h.file_json()
            .get("streams")
            .is_none_or(|v| v.as_array().unwrap().is_empty())
    );
    h.wait_for("both streams to be gone", || {
        h.stats_of("a").is_none() && h.stats_of("b").is_none()
    })
    .await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_bulk_change_that_cannot_be_applied_changes_nothing() {
    let h = Harness::start("bulk-refused", false).await;
    let admin = h.tokens.admin.clone();
    let file_before = h.file();

    // An unknown id refuses the whole change, naming the ids.
    let r = bulk(
        &h,
        &admin,
        "streams",
        false,
        json!({ "action": "disable", "ids": ["a", "ghost", "ghost2"] }),
    )
    .await;
    assert_eq!(r.status, StatusCode::NOT_FOUND, "{}", r.body);
    assert_eq!(r.body["error"]["code"], "stream_not_found");
    let message = r.body["error"]["message"].as_str().unwrap();
    assert!(
        message.contains("'ghost'") && message.contains("'ghost2'"),
        "{message}"
    );
    assert!(message.contains("nothing was changed"), "{message}");
    assert_eq!(h.file(), file_before);

    // The same in the dry run.
    let r = bulk(
        &h,
        &admin,
        "streams",
        true,
        json!({ "action": "disable", "ids": ["ghost"] }),
    )
    .await;
    assert_eq!(r.status, StatusCode::NOT_FOUND, "{}", r.body);

    // Bad requests.
    for body in [
        json!({ "action": "disable", "ids": [] }),
        json!({ "action": "disable", "ids": [""] }),
        json!({ "action": "explode", "ids": ["a"] }),
        json!({ "action": "disable" }),
        json!({ "action": "disable", "ids": ["a"], "surprise": 1 }),
        json!({ "action": "disable", "ids": [{ "x": 1 }] }),
    ] {
        let r = bulk(&h, &admin, "streams", false, body.clone()).await;
        assert_eq!(r.status, StatusCode::BAD_REQUEST, "{body}: {}", r.body);
        assert_eq!(r.body["error"]["code"], "bad_request");
    }
    let r = bulk(
        &h,
        &admin,
        "nonsense",
        false,
        json!({ "action": "x", "ids": ["a"] }),
    )
    .await;
    assert_eq!(r.status, StatusCode::NOT_FOUND);
    assert_eq!(h.file(), file_before);

    // A stale revision is the usual conflict, and a missing one is a 428; a plan needs none.
    let stale = h.revision();
    let r = h
        .as_token(
            &admin,
            Method::POST,
            "/api/v1/bulk/streams",
            Some(&stale),
            Some(json!({ "action": "add_tags", "ids": ["a"], "tags": ["x"] })),
        )
        .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    let r = h
        .as_token(
            &admin,
            Method::POST,
            "/api/v1/bulk/streams",
            Some(&stale),
            Some(json!({ "action": "add_tags", "ids": ["a"], "tags": ["y"] })),
        )
        .await;
    assert_eq!(r.status, StatusCode::CONFLICT, "{}", r.body);
    assert_eq!(r.body["error"]["code"], "revision_conflict");
    let r = h
        .as_token(
            &admin,
            Method::POST,
            "/api/v1/bulk/streams",
            None,
            Some(json!({ "action": "add_tags", "ids": ["a"], "tags": ["y"] })),
        )
        .await;
    assert_eq!(r.status, StatusCode::PRECONDITION_REQUIRED, "{}", r.body);
    let r = h
        .as_token(
            &admin,
            Method::POST,
            "/api/v1/bulk/streams/plan",
            None,
            Some(json!({ "action": "add_tags", "ids": ["a"], "tags": ["y"] })),
        )
        .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);

    // Deleting a stream a multiplex uses is refused with the validation problems.
    let r = h
        .admin(
            Method::POST,
            "/api/v1/multiplexes",
            Some(mux_body("m", 20000)),
        )
        .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    let file_with_mux = h.file();
    let r = bulk(
        &h,
        &admin,
        "streams",
        true,
        json!({ "action": "delete", "ids": ["a"] }),
    )
    .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    assert_eq!(r.body["data"]["validation"]["valid"], false, "{}", r.body);
    let problem = &r.body["data"]["validation"]["problems"][0];
    assert_eq!(problem["path"], "multiplexes[0].services[0].stream");
    assert!(
        problem["message"]
            .as_str()
            .unwrap()
            .contains("is not a stream"),
        "{problem}"
    );
    let r = bulk(
        &h,
        &admin,
        "streams",
        false,
        json!({ "action": "delete", "ids": ["a"] }),
    )
    .await;
    assert_eq!(r.status, StatusCode::UNPROCESSABLE_ENTITY, "{}", r.body);
    assert_eq!(r.body["error"]["code"], "config_invalid");
    assert_eq!(h.file(), file_with_mux);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn bulk_actions_follow_the_roles_of_the_single_actions() {
    let h = Harness::start("bulk-roles", false).await;
    let admin = h.tokens.admin.clone();
    let operator = h.tokens.operator.clone();
    let observer = h.tokens.observer.clone();
    let ok = StatusCode::OK;
    let no = StatusCode::FORBIDDEN;
    let bad = StatusCode::BAD_REQUEST;
    let missing = StatusCode::NOT_FOUND;
    // (entity, plan, body, [admin, operator, observer]); every call leaves the config as it was.
    let cases: Vec<(&str, bool, Value, [StatusCode; 3])> = vec![
        (
            "streams",
            false,
            json!({ "action": "enable", "ids": ["a"] }),
            [ok, ok, no],
        ),
        (
            "streams",
            true,
            json!({ "action": "disable", "ids": ["a"] }),
            [ok, ok, no],
        ),
        (
            "streams",
            true,
            json!({ "action": "delete", "ids": ["a"] }),
            [ok, no, no],
        ),
        (
            "streams",
            false,
            json!({ "action": "set_tags", "ids": ["a"], "tags": [] }),
            [ok, no, no],
        ),
        (
            "streams",
            false,
            json!({ "action": "set_category", "ids": ["a"] }),
            [ok, no, no],
        ),
        (
            "multiplexes",
            false,
            json!({ "action": "enable", "ids": [] }),
            [bad, bad, no],
        ),
        (
            "adapters",
            false,
            json!({ "action": "enable", "ids": ["x"] }),
            [missing, no, no],
        ),
        (
            "users",
            false,
            json!({ "action": "enable", "ids": ["olga"] }),
            [ok, no, no],
        ),
        (
            "sessions",
            false,
            json!({ "action": "disconnect", "ids": ["1"] }),
            [ok, ok, no],
        ),
    ];
    for (entity, plan, body, expected) in cases {
        for (token, want) in [&admin, &operator, &observer].into_iter().zip(expected) {
            let r = bulk(&h, token, entity, plan, body.clone()).await;
            assert_eq!(r.status, want, "{entity} {body}: {}", r.body);
            if want == no {
                assert_eq!(r.body["error"]["code"], "forbidden_role");
            }
        }
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn bulk_actions_on_users_keep_an_admin_and_on_the_others_work() {
    let h = Harness::start("bulk-users", false).await;
    let admin = h.tokens.admin.clone();

    // Every admin disabled is refused, with nothing changed.
    let file_before = h.file();
    let r = bulk(
        &h,
        &admin,
        "users",
        false,
        json!({ "action": "disable", "ids": ["ann"] }),
    )
    .await;
    assert_eq!(r.status, StatusCode::CONFLICT, "{}", r.body);
    assert_eq!(r.body["error"]["code"], "last_admin");
    let r = bulk(
        &h,
        &admin,
        "users",
        false,
        json!({ "action": "delete", "ids": ["ann", "olga"] }),
    )
    .await;
    assert_eq!(r.status, StatusCode::CONFLICT, "{}", r.body);
    assert_eq!(h.file(), file_before);

    let r = bulk(
        &h,
        &admin,
        "users",
        false,
        json!({ "action": "disable", "ids": ["oscar", "olga"] }),
    )
    .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    let users = h.file_json()["users"].clone();
    assert_eq!(users[1]["enabled"], false);
    assert_eq!(users[2]["enabled"], false);
    let r = bulk(
        &h,
        &admin,
        "users",
        false,
        json!({ "action": "delete", "ids": ["oscar", "olga"] }),
    )
    .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    assert_eq!(h.file_json()["users"].as_array().unwrap().len(), 1);
    let r = bulk(
        &h,
        &admin,
        "users",
        false,
        json!({ "action": "delete", "ids": ["oscar"] }),
    )
    .await;
    assert_eq!(r.status, StatusCode::NOT_FOUND, "{}", r.body);
    assert_eq!(r.body["error"]["code"], "user_not_found");

    // Multiplexes and adapters: off and gone.
    let r = h
        .admin(
            Method::POST,
            "/api/v1/multiplexes",
            Some(mux_body("m1", 20000)),
        )
        .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    let r = h
        .admin(
            Method::POST,
            "/api/v1/adapters",
            Some(adapter_body("ad1", 11778)),
        )
        .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    for (entity, id) in [("multiplexes", "m1"), ("adapters", "ad1")] {
        let r = bulk(
            &h,
            &admin,
            entity,
            false,
            json!({ "action": "disable", "ids": [id] }),
        )
        .await;
        assert_eq!(r.status, StatusCode::OK, "{entity}: {}", r.body);
        assert_eq!(h.file_json()[entity][0]["enabled"], false);
        let r = bulk(
            &h,
            &admin,
            entity,
            false,
            json!({ "action": "delete", "ids": [id] }),
        )
        .await;
        assert_eq!(r.status, StatusCode::OK, "{entity}: {}", r.body);
        assert!(
            h.file_json()
                .get(entity)
                .is_none_or(|v| v.as_array().unwrap().is_empty())
        );
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn bulk_session_actions_report_every_id_and_read_only_config_blocks_config_actions() {
    let h = Harness::start("bulk-sessions", false).await;
    let operator = h.tokens.operator.clone();
    // Sessions that do not exist: the request works, each id says what happened.
    let r = bulk(
        &h,
        &operator,
        "sessions",
        false,
        json!({ "action": "disconnect", "ids": [12345, "67890", "abc", 12345] }),
    )
    .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    assert_eq!(r.body["data"]["done"], 0);
    assert_eq!(r.body["data"]["failed"], 3);
    let results = r.body["data"]["results"].as_array().unwrap();
    assert_eq!(results.len(), 3);
    assert_eq!(results[0]["id"], "12345");
    assert_eq!(results[0]["ok"], false);
    assert_eq!(results[0]["error"]["code"], "session_not_found");
    // There is no plan of a runtime action.
    let r = bulk(
        &h,
        &operator,
        "sessions",
        true,
        json!({ "action": "disconnect", "ids": ["1"] }),
    )
    .await;
    assert_eq!(r.status, StatusCode::BAD_REQUEST, "{}", r.body);

    let ro = Harness::start("bulk-ro", true).await;
    let r = bulk(
        &ro,
        &ro.tokens.admin.clone(),
        "streams",
        false,
        json!({ "action": "disable", "ids": ["a"] }),
    )
    .await;
    assert_eq!(r.status, StatusCode::FORBIDDEN, "{}", r.body);
    assert_eq!(r.body["error"]["code"], "config_read_only");
    // Runtime actions still work.
    let r = bulk(
        &ro,
        &ro.tokens.operator.clone(),
        "sessions",
        false,
        json!({ "action": "disconnect", "ids": ["1"] }),
    )
    .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_stream_write_can_add_the_epg_source_it_points_at_in_the_same_change() {
    let h = Harness::start("new-epg-source", false).await;
    let admin = h.tokens.admin.clone();
    let mut stream = h.file_json()["streams"][0].clone();
    stream["epg"] = json!({ "source": "npo", "channel": "npo1.nl" });
    let source = json!({ "id": "npo", "url": "https://epg.example.net/npo.xml" });

    // Without the source the reference is a plain, actionable problem.
    let r = h
        .as_token(
            &admin,
            Method::PUT,
            "/api/v1/streams/a",
            Some(&h.revision()),
            Some(stream.clone()),
        )
        .await;
    assert_eq!(r.status, StatusCode::UNPROCESSABLE_ENTITY, "{}", r.body);
    let detail = &r.body["error"]["details"][0];
    assert_eq!(detail["path"], "streams[0].epg.source");
    assert!(
        detail["message"]
            .as_str()
            .unwrap()
            .contains("is not an EPG source"),
        "{detail}"
    );

    // With it, one change writes both; the plan is a dry run of the same.
    let mut body = stream.clone();
    body["new_epg_sources"] = json!([source]);
    let before = h.file();
    let r = h
        .as_token(
            &admin,
            Method::POST,
            "/api/v1/streams/a/plan",
            None,
            Some(body.clone()),
        )
        .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    assert_eq!(r.body["data"]["validation"]["valid"], true, "{}", r.body);
    assert_eq!(h.file(), before);
    let r = h
        .as_token(
            &admin,
            Method::PUT,
            "/api/v1/streams/a",
            Some(&h.revision()),
            Some(body.clone()),
        )
        .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    let file = h.file_json();
    assert_eq!(file["epg"]["sources"][0]["id"], "npo");
    assert_eq!(file["streams"][0]["epg"]["source"], "npo");
    assert!(file["streams"][0].get("new_epg_sources").is_none());

    // The id is taken now.
    let r = h
        .as_token(
            &admin,
            Method::PUT,
            "/api/v1/streams/a",
            Some(&h.revision()),
            Some(body),
        )
        .await;
    assert_eq!(r.status, StatusCode::CONFLICT, "{}", r.body);
    assert_eq!(r.body["error"]["code"], "epg_source_exists");

    // Not a list of sources.
    let mut bad = stream;
    bad["new_epg_sources"] = json!("npo");
    let r = h
        .as_token(
            &admin,
            Method::PUT,
            "/api/v1/streams/a",
            Some(&h.revision()),
            Some(bad),
        )
        .await;
    assert_eq!(r.status, StatusCode::BAD_REQUEST, "{}", r.body);
}

// -- Bulk edit of streams (task 18.3) ---------------------------------------------------------

/// A harness with two more streams, `c` and `d`, that each send UDP to their own port.
async fn bulk_edit_harness(tag: &str) -> Harness {
    let h = Harness::start(tag, false).await;
    for (id, port) in [("c", 39301), ("d", 39302)] {
        let r = h
            .admin(Method::POST, "/api/v1/streams", Some(udp_stream(id, port)))
            .await;
        assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    }
    h
}

#[allow(
    clippy::needless_pass_by_value,
    reason = "the call sites build the list in place"
)]
fn edit(ids: &[&str], operations: Value) -> Value {
    json!({ "action": "edit", "ids": ids, "operations": operations })
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn bulk_edit_changes_settings_and_outputs_of_many_streams_in_one_change() {
    let h = bulk_edit_harness("bulk-edit").await;
    let admin = h.tokens.admin.clone();
    h.wait_for("c and d to run", || {
        h.stats_of("c").is_some() && h.stats_of("d").is_some()
    })
    .await;
    let a_before = h.stats_of("a").unwrap();
    let body = edit(
        &["c", "d"],
        json!([
            { "op": "set", "target": "outputs", "match": { "type": "udp" },
              "path": "cbr_kbps", "value": 6000 },
            { "op": "set", "path": "processing.psi.tdt", "value": "generate" },
            { "op": "set", "path": "processing.psi.tot",
              "value": { "country": "NLD", "timezone": "Europe/Amsterdam" } },
            { "op": "set", "path": "description", "value": "{stream.id} number {n}" },
        ]),
    );

    // The dry run answers with the plan and writes nothing.
    let file_before = h.file();
    let r = bulk(&h, &admin, "streams", true, body.clone()).await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    assert_eq!(r.body["data"]["validation"]["valid"], true, "{}", r.body);
    assert_ne!(r.body["data"]["severity"], "none", "{}", r.body);
    let plan_items = r.body["data"]["items"].clone();
    assert_eq!(h.file(), file_before);

    // The write is one change; its plan is the plan of the dry run.
    let r = bulk(&h, &admin, "streams", false, body).await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    assert_eq!(r.body["data"]["count"], 2);
    assert_eq!(r.body["plan"]["items"], plan_items, "plan == apply");
    let file = h.file_json();
    let streams = file["streams"].as_array().unwrap();
    let find = |id: &str| streams.iter().find(|s| s["id"] == id).unwrap();
    for (id, n) in [("c", 0), ("d", 1)] {
        let s = find(id);
        assert_eq!(s["outputs"][0]["cbr_kbps"], 6000, "{id}");
        assert_eq!(s["processing"]["psi"]["tot"]["country"], "NLD", "{id}");
        assert_eq!(s["description"], format!("{id} number {n}"));
    }
    // The streams the edit did not name are unchanged and kept running.
    assert!(find("a").get("description").is_none());
    assert_eq!(h.stats_of("a"), Some(a_before), "a was not touched");

    // Unset puts a setting back to its default.
    let r = bulk(
        &h,
        &admin,
        "streams",
        false,
        edit(
            &["c"],
            json!([{ "op": "unset", "target": "outputs", "match": { "id": "u" },
                     "path": "cbr_kbps" }]),
        ),
    )
    .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    let file = h.file_json();
    let c = file["streams"]
        .as_array()
        .unwrap()
        .iter()
        .find(|s| s["id"] == "c")
        .unwrap()
        .clone();
    assert!(c["outputs"][0].get("cbr_kbps").is_none());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn bulk_edit_adds_and_removes_outputs_with_a_placeholder_per_stream() {
    let h = bulk_edit_harness("bulk-edit-add").await;
    let admin = h.tokens.admin.clone();
    let add = |port: Value| {
        edit(
            &["c", "d"],
            json!([{ "op": "add", "target": "outputs",
                     "value": { "type": "udp", "id": "mc", "address": "239.9.0.1", "port": port } }]),
        )
    };

    // The same port on both streams is the same destination twice: refused, nothing written.
    let file_before = h.file();
    let r = bulk(&h, &admin, "streams", false, add(json!(5000))).await;
    assert_eq!(r.status, StatusCode::CONFLICT, "{}", r.body);
    assert_eq!(r.body["error"]["code"], "output_clash");
    assert!(
        r.body["error"]["message"]
            .as_str()
            .unwrap()
            .contains("239.9.0.1:5000"),
        "{}",
        r.body
    );
    assert_eq!(h.file(), file_before);
    let r = bulk(&h, &admin, "streams", true, add(json!(5000))).await;
    assert_eq!(
        r.status,
        StatusCode::CONFLICT,
        "the plan refuses it too: {}",
        r.body
    );

    // With {n} each stream gets its own port.
    let r = bulk(&h, &admin, "streams", false, add(json!("{5000+n}"))).await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    let file = h.file_json();
    let ports: Vec<Value> = ["c", "d"]
        .iter()
        .map(|id| {
            let s = file["streams"]
                .as_array()
                .unwrap()
                .iter()
                .find(|s| s["id"] == *id)
                .unwrap();
            s["outputs"][1]["port"].clone()
        })
        .collect();
    assert_eq!(ports, [json!(5000), json!(5001)]);

    // Adding it again is skipped (it exists), reported in the plan, not an error.
    let r = bulk(&h, &admin, "streams", true, add(json!("{5000+n}"))).await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    assert_eq!(r.body["data"]["severity"], "none", "{}", r.body);
    assert_eq!(r.body["data"]["skipped"].as_array().unwrap().len(), 2);
    assert_eq!(r.body["data"]["skipped"][0]["id"], "c");
    assert_eq!(r.body["data"]["skipped"][0]["operation"], 0);

    // Remove by match; a stream without a match is skipped, or refuses the change on request.
    let remove = json!([{ "op": "remove", "target": "outputs", "match": { "type": "icecast" } }]);
    let r = bulk(
        &h,
        &admin,
        "streams",
        true,
        edit(&["c", "a"], remove.clone()),
    )
    .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    assert_eq!(r.body["data"]["skipped"].as_array().unwrap().len(), 2);
    let mut strict = edit(&["c"], remove);
    strict["on_missing"] = json!("error");
    let r = bulk(&h, &admin, "streams", false, strict).await;
    assert_eq!(r.status, StatusCode::UNPROCESSABLE_ENTITY, "{}", r.body);
    assert_eq!(r.body["error"]["code"], "no_match");
    let r = bulk(
        &h,
        &admin,
        "streams",
        false,
        edit(
            &["c", "d"],
            json!([{ "op": "remove", "target": "outputs", "match": { "id": "mc" } }]),
        ),
    )
    .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    let file = h.file_json();
    for s in file["streams"].as_array().unwrap() {
        if s["id"] == "c" || s["id"] == "d" {
            assert_eq!(s["outputs"].as_array().unwrap().len(), 1);
        }
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_bulk_edit_that_is_invalid_for_one_stream_changes_none_and_names_the_stream() {
    let h = bulk_edit_harness("bulk-edit-invalid").await;
    let admin = h.tokens.admin.clone();
    let file_before = h.file();

    // A value of the wrong type for every stream: refused, with the path of each stream.
    let body = edit(
        &["c", "d"],
        json!([{ "op": "set", "target": "outputs", "match": { "type": "udp" },
                 "path": "cbr_kbps", "value": "fast" }]),
    );
    let r = bulk(&h, &admin, "streams", false, body.clone()).await;
    assert_eq!(r.status, StatusCode::UNPROCESSABLE_ENTITY, "{}", r.body);
    assert_eq!(r.body["error"]["code"], "config_invalid");
    let details = r.body["error"]["details"].as_array().unwrap();
    assert!(!details.is_empty(), "{}", r.body);
    assert!(
        details[0]["path"].as_str().unwrap().starts_with("streams["),
        "{}",
        r.body
    );
    assert!(
        details[0]["message"]
            .as_str()
            .unwrap()
            .starts_with("stream '"),
        "the stream is named: {}",
        r.body
    );
    assert_eq!(h.file(), file_before);

    // The dry run shows the same problems in the plan.
    let r = bulk(&h, &admin, "streams", true, body).await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    assert_eq!(r.body["data"]["validation"]["valid"], false);
    assert_eq!(r.body["data"]["items"], json!([]));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn bulk_edit_checks_its_request_and_needs_an_administrator() {
    let h = bulk_edit_harness("bulk-edit-request").await;
    let admin = h.tokens.admin.clone();
    let file_before = h.file();

    // An unknown path is 400 and names the path.
    let r = bulk(
        &h,
        &admin,
        "streams",
        false,
        edit(
            &["c"],
            json!([{ "op": "set", "path": "processing.psi.nope", "value": 1 }]),
        ),
    )
    .await;
    assert_eq!(r.status, StatusCode::BAD_REQUEST, "{}", r.body);
    assert_eq!(r.body["error"]["code"], "unknown_path");
    assert!(
        r.body["error"]["message"]
            .as_str()
            .unwrap()
            .contains("processing.psi.nope"),
        "{}",
        r.body
    );
    // A path that exists on some output types but not on the one matched.
    let r = bulk(
        &h,
        &admin,
        "streams",
        false,
        edit(
            &["c"],
            json!([{ "op": "set", "target": "outputs", "match": { "type": "hls" },
                     "path": "cbr_kbps", "value": 1 }]),
        ),
    )
    .await;
    assert_eq!(r.body["error"]["code"], "unknown_path", "{}", r.body);

    for operations in [
        json!([]),
        json!([{ "op": "set", "path": "description" }]),
        json!([{ "op": "set", "path": "id", "value": "x" }]),
        json!([{ "op": "add", "path": "x", "value": 1 }]),
        json!([{ "op": "remove", "target": "outputs" }]),
        json!([{ "op": "remove", "target": "outputs", "match": {} }]),
        json!([{ "op": "set", "match": { "type": "udp" }, "path": "description", "value": "x" }]),
        json!([{ "op": "add", "target": "outputs", "value": { "type": "nope", "id": "x" } }]),
        json!([{ "op": "set", "path": "description", "value": "x", "surprise": true }]),
    ] {
        let r = bulk(
            &h,
            &admin,
            "streams",
            false,
            edit(&["c"], operations.clone()),
        )
        .await;
        assert_eq!(
            r.status,
            StatusCode::BAD_REQUEST,
            "{operations}: {}",
            r.body
        );
    }
    // Operations belong to `edit` only.
    let r = bulk(
        &h,
        &admin,
        "streams",
        false,
        json!({ "action": "disable", "ids": ["c"],
                "operations": [{ "op": "set", "path": "description", "value": "x" }] }),
    )
    .await;
    assert_eq!(r.status, StatusCode::BAD_REQUEST, "{}", r.body);
    // An unknown id refuses the change like every bulk action.
    let r = bulk(
        &h,
        &admin,
        "streams",
        false,
        edit(
            &["c", "ghost"],
            json!([{ "op": "set", "path": "description", "value": "x" }]),
        ),
    )
    .await;
    assert_eq!(r.status, StatusCode::NOT_FOUND, "{}", r.body);
    assert_eq!(h.file(), file_before);

    // An operator may turn streams on and off, but not edit them.
    let operator = h.tokens.operator.clone();
    for plan in [false, true] {
        let r = bulk(
            &h,
            &operator,
            "streams",
            plan,
            edit(
                &["c"],
                json!([{ "op": "set", "path": "description", "value": "x" }]),
            ),
        )
        .await;
        assert_eq!(r.status, StatusCode::FORBIDDEN, "{}", r.body);
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn bulk_edit_never_copies_secrets_between_streams() {
    let h = bulk_edit_harness("bulk-edit-secrets").await;
    let admin = h.tokens.admin.clone();

    // The placeholder as a value is refused: it would have no stored counterpart to take.
    let r = bulk(
        &h,
        &admin,
        "streams",
        false,
        edit(
            &["a", "c"],
            json!([{ "op": "add", "target": "outputs",
                     "value": { "type": "srt", "id": "s2", "mode": "listener",
                                "port": "{39500+n}", "passphrase": "***" } }]),
        ),
    )
    .await;
    assert_eq!(r.status, StatusCode::BAD_REQUEST, "{}", r.body);

    // Edits around a secret leave it where it is: b keeps its passphrase while its other
    // output is removed, and a new output on a and b gets no secret from anywhere.
    let r = bulk(
        &h,
        &admin,
        "streams",
        false,
        edit(
            &["a", "b"],
            json!([
                { "op": "remove", "target": "outputs", "match": { "id": "http" } },
                { "op": "add", "target": "outputs",
                  "value": { "type": "srt", "id": "s2", "mode": "listener",
                             "port": "{39500+n}", "passphrase": "fresh-secret-phrase" } },
            ]),
        ),
    )
    .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    let file = h.file_json();
    let b = file["streams"]
        .as_array()
        .unwrap()
        .iter()
        .find(|s| s["id"] == "b")
        .unwrap()
        .clone();
    let find = |id: &str| {
        b["outputs"]
            .as_array()
            .unwrap()
            .iter()
            .find(|o| o["id"] == id)
            .unwrap()
            .clone()
    };
    assert_eq!(find("srt")["passphrase"], PASSPHRASE);
    assert_eq!(find("s2")["passphrase"], "fresh-secret-phrase");
    assert!(
        !h.file().contains("***"),
        "no placeholder is ever written to the file"
    );
    // Neither answer shows a secret.
    assert!(!r.body.to_string().contains(PASSPHRASE));
}

/// `body` without its `id`.
fn without_id(mut body: Value) -> Value {
    body.as_object_mut().unwrap().remove("id");
    body
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_new_entry_without_an_id_gets_a_generated_one_that_the_answer_carries() {
    let h = Harness::start("new-ids", false).await;
    let create = |uri: &'static str, body: Value| h.admin(Method::POST, uri, Some(body));

    // A stream: the slug of its name, `-2` when taken, else `stream-1`.
    let mut named = without_id(udp_stream("x", 39401));
    named["name"] = json!("NPO 1");
    let r = create("/api/v1/streams", named.clone()).await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    assert_eq!(r.body["data"]["id"], "npo-1");
    named["outputs"][0]["port"] = json!(39402);
    let r = create("/api/v1/streams", named).await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    assert_eq!(r.body["data"]["id"], "npo-1-2");
    let r = create("/api/v1/streams", without_id(udp_stream("x", 39403))).await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    assert_eq!(r.body["data"]["id"], "stream-1");
    let file = h.file_json();
    let ids: Vec<&str> = file["streams"]
        .as_array()
        .unwrap()
        .iter()
        .map(|s| s["id"].as_str().unwrap())
        .collect();
    assert!(ids.contains(&"npo-1") && ids.contains(&"npo-1-2") && ids.contains(&"stream-1"));

    // A multiplex shares the id namespace of the streams.
    let r = create("/api/v1/multiplexes", without_id(mux_body("m", 15000))).await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    assert_eq!(r.body["data"]["id"], "multiplex-1");
    let mut named = without_id(mux_body("m", 15000));
    named["name"] = json!("Stream 1");
    named["tsid"] = json!(2);
    let r = create("/api/v1/multiplexes", named).await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    assert_eq!(
        r.body["data"]["id"], "stream-1-2",
        "the id of a stream is taken for a multiplex too: {}",
        r.body
    );

    // An adapter starts as its delivery system.
    let r = create("/api/v1/adapters", without_id(adapter_body("x", 11778))).await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    assert_eq!(r.body["data"]["id"], "dvbs2-1");

    // A user without a name.
    let r = create(
        "/api/v1/users",
        json!({ "password": "a long enough password", "role": "observer" }),
    )
    .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    assert_eq!(r.body["data"]["name"], "user-1");
    let r = create(
        "/api/v1/users",
        json!({ "name": "", "password": "a long enough password", "role": "observer" }),
    )
    .await;
    assert_eq!(r.status, StatusCode::BAD_REQUEST, "{}", r.body);

    // An id that is given is used as it is (and a clash is still a 409).
    let r = create("/api/v1/streams", udp_stream("npo-1", 39404)).await;
    assert_eq!(r.status, StatusCode::CONFLICT, "{}", r.body);
    assert_eq!(r.body["error"]["code"], "stream_exists");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn bulk_edit_adds_an_output_without_an_id_per_stream() {
    let h = bulk_edit_harness("bulk-edit-add-no-id").await;
    let admin = h.tokens.admin.clone();
    // `c` gets an HLS output called `http`; then both get an HTTP-TS output without an id: its
    // base is `http`, which `c` has taken, so `c` gets `http-2` and `d` plain `http`.
    let taken =
        json!([{ "op": "add", "target": "outputs", "value": { "type": "hls", "id": "http" } }]);
    let r = bulk(&h, &admin, "streams", false, edit(&["c"], taken)).await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    let ts = json!([{ "op": "add", "target": "outputs", "value": { "type": "http_ts" } }]);
    let r = bulk(&h, &admin, "streams", false, edit(&["c", "d"], ts)).await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    let file = h.file_json();
    let outputs_of = |id: &str| -> Vec<String> {
        file["streams"]
            .as_array()
            .unwrap()
            .iter()
            .find(|s| s["id"] == id)
            .unwrap()["outputs"]
            .as_array()
            .unwrap()
            .iter()
            .map(|o| o["id"].as_str().unwrap().to_owned())
            .collect()
    };
    assert_eq!(outputs_of("c"), ["u", "http", "http-2"]);
    assert_eq!(outputs_of("d"), ["u", "http"]);
}

/// A stream of the file as written.
fn stream_in_file(h: &Harness, id: &str) -> Value {
    h.file_json()["streams"]
        .as_array()
        .unwrap()
        .iter()
        .find(|s| s["id"] == id)
        .cloned()
        .unwrap_or(Value::Null)
}

fn keys_of(v: &Value) -> Vec<String> {
    v.as_object().unwrap().keys().cloned().collect()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn values_written_down_stay_written_through_every_change() {
    let h = Harness::start("pinned", false).await;

    // A save of the unchanged config writes nothing, not even to normalise the hand-written
    // file.
    let before = h.file();
    let r = h.admin(Method::GET, "/api/v1/config", None).await;
    let config = r.body["data"]["config"].clone();
    let r = h
        .admin(Method::PUT, "/api/v1/config", Some(config.clone()))
        .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    assert_eq!(r.body["plan"]["severity"], "none", "{}", r.body);
    assert_eq!(
        h.file(),
        before,
        "a no-op save keeps the file byte for byte"
    );

    // PUT /config pins defaults: a bool, default_value! numbers, a changed default.
    let mut pinned = config.clone();
    pinned["settings"] = json!({ "flush_ms": 5, "udp_flush_ms": 4, "update": { "api": true } });
    pinned["streams"][0]["enabled"] = json!(true);
    let r = h.admin(Method::PUT, "/api/v1/config", Some(pinned)).await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    let file = h.file_json();
    assert_eq!(file["settings"]["flush_ms"], 5);
    assert_eq!(file["settings"]["udp_flush_ms"], 4);
    assert_eq!(file["streams"][0]["enabled"], true);
    // The secrets kept their stored values.
    assert_eq!(
        file["auth"]["backends"][0]["tokens"][0]["token"],
        TOKEN_SECRET
    );
    // GET /config and GET /streams/{id} show what is written down.
    let r = h.admin(Method::GET, "/api/v1/config", None).await;
    assert_eq!(r.body["data"]["config"]["settings"]["flush_ms"], 5);
    let r = h.admin(Method::GET, "/api/v1/streams/a", None).await;
    assert_eq!(r.body["data"]["enabled"], true, "{}", r.body);
    // The finding for a changed default clears once the setting is written down.
    let r = h
        .admin(Method::GET, "/api/v1/config/changed-defaults", None)
        .await;
    let paths: Vec<String> = r.body["data"]["changed"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|c| c["path"].as_str().map(str::to_owned))
        .collect();
    assert!(
        !paths.iter().any(|p| p == "settings.update.api"),
        "{paths:?}"
    );
    let order = keys_of(&h.file_json());

    // A PATCH of another stream keeps the pins and the key order.
    let r = h
        .admin(
            Method::PATCH,
            "/api/v1/streams/b",
            Some(json!({ "name": "Bee" })),
        )
        .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    let file = h.file_json();
    assert_eq!(keys_of(&file), order);
    assert_eq!(file["settings"]["flush_ms"], 5);
    assert_eq!(stream_in_file(&h, "a")["enabled"], true);
    assert_eq!(stream_in_file(&h, "b")["name"], "Bee");
    // A PATCH that writes a default writes it; null removes it.
    let r = h
        .admin(
            Method::PATCH,
            "/api/v1/streams/b",
            Some(json!({ "enabled": true })),
        )
        .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    assert_eq!(stream_in_file(&h, "b")["enabled"], true);
    let r = h
        .admin(
            Method::PATCH,
            "/api/v1/streams/b",
            Some(json!({ "enabled": null })),
        )
        .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    assert!(stream_in_file(&h, "b").get("enabled").is_none());

    // A bulk edit of stream b keeps the pin of stream a.
    let admin = h.tokens.admin.clone();
    let r = bulk(
        &h,
        &admin,
        "streams",
        false,
        edit(
            &["b"],
            json!([{ "op": "set", "path": "description", "value": "bulk" }]),
        ),
    )
    .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    assert_eq!(stream_in_file(&h, "a")["enabled"], true);
    assert_eq!(stream_in_file(&h, "b")["description"], "bulk");

    // A rename keeps what the renamed stream wrote down.
    let pinned_rev = h.revision();
    let r = h
        .admin(
            Method::POST,
            "/api/v1/streams/a/rename",
            Some(json!({ "id": "news" })),
        )
        .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    assert_eq!(stream_in_file(&h, "news")["enabled"], true);
    assert_eq!(h.file_json()["settings"]["udp_flush_ms"], 4);

    // Unpinning through PUT removes the key again ...
    let r = h.admin(Method::GET, "/api/v1/config", None).await;
    let mut config = r.body["data"]["config"].clone();
    config["settings"]
        .as_object_mut()
        .unwrap()
        .remove("flush_ms");
    let r = h.admin(Method::PUT, "/api/v1/config", Some(config)).await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    assert!(h.file_json()["settings"].get("flush_ms").is_none());
    // ... and restoring a version brings the version's document back, pins included.
    let r = h
        .admin(
            Method::POST,
            &format!("/api/v1/config/history/{pinned_rev}/restore"),
            None,
        )
        .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    let file = h.file_json();
    assert_eq!(file["settings"]["flush_ms"], 5);
    assert_eq!(stream_in_file(&h, "a")["enabled"], true);
    assert_eq!(keys_of(&file), order);
}

const SRT_URL: &str = "srt://198.51.100.1:9000#passphrase=pass-phrase-xyz&latency=200&mode=caller";
const HTTP_URL: &str = "http://user:secret-pw@198.51.100.2/live.ts#timeout=10";

/// The input `id` of stream `stream` in the file.
fn input_in_file(h: &Harness, stream: &str, id: &str) -> Value {
    stream_in_file(h, stream)["inputs"]
        .as_array()
        .unwrap()
        .iter()
        .find(|i| i["id"] == id)
        .cloned()
        .unwrap_or(Value::Null)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn astra_urls_are_redacted_kept_and_written_structured_when_touched() {
    let h = Harness::start("astra-urls", false).await;
    // Streams written by hand with Astra-style URLs.
    let mut file = h.file_json();
    for (id, phrase) in [("u", "pass-phrase-xyz"), ("v", "gone-secret-123")] {
        file["streams"].as_array_mut().unwrap().push(json!({
            "id": id,
            "inputs": [
                { "type": "srt", "id": "s", "url": SRT_URL.replace("pass-phrase-xyz", phrase) },
                { "type": "http", "id": "h", "url": HTTP_URL }
            ]
        }));
    }
    std::fs::write(&h.path, serde_json::to_string_pretty(&file).unwrap()).unwrap();
    let r = h.admin(Method::POST, "/api/v1/config/reload", None).await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    assert!(stream_in_file(&h, "u").is_object());

    // GET /config and GET /streams/{id} show the fields the URLs stand for, secrets redacted.
    let r = h.admin(Method::GET, "/api/v1/config", None).await;
    let text = r.body.to_string();
    for secret in ["pass-phrase-xyz", "gone-secret-123", "secret-pw"] {
        assert!(!text.contains(secret), "{secret} leaked: {text}");
    }
    let view = r.body["data"]["config"].clone();
    let u = view["streams"]
        .as_array()
        .unwrap()
        .iter()
        .find(|s| s["id"] == "u")
        .unwrap()
        .clone();
    assert_eq!(u["inputs"][0]["passphrase"], "***", "{u}");
    assert_eq!(u["inputs"][0]["latency_ms"], 200, "{u}");
    assert_eq!(u["inputs"][1]["timeout_s"], 10, "{u}");
    let r = h.admin(Method::GET, "/api/v1/streams/u", None).await;
    assert_eq!(r.body["data"]["inputs"][0]["passphrase"], "***");
    assert!(!r.body.to_string().contains("secret-pw"), "{}", r.body);

    // Sending that view back changes nothing: the file keeps its URLs byte for byte.
    let before = h.file();
    let r = h.admin(Method::PUT, "/api/v1/config", Some(view)).await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    assert_eq!(h.file(), before);

    // A bulk edit sees the same view: `match` on a field a URL stands for, `set` and `unset`
    // of such fields. The touched inputs are written in the structured form, without the URL
    // options; the others keep their URL.
    let admin = h.tokens.admin.clone();
    let r = bulk(
        &h,
        &admin,
        "streams",
        false,
        edit(
            &["u"],
            json!([
                { "op": "set", "target": "inputs", "match": { "latency_ms": 200 },
                  "path": "latency_ms", "value": 300 },
                { "op": "unset", "target": "inputs", "match": { "timeout_s": 10 },
                  "path": "timeout_s" },
            ]),
        ),
    )
    .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    let s = input_in_file(&h, "u", "s");
    assert!(s.get("url").is_none(), "{s}");
    assert_eq!(s["latency_ms"], 300, "{s}");
    assert_eq!(s["passphrase"], "pass-phrase-xyz", "{s}");
    let hh = input_in_file(&h, "u", "h");
    assert_eq!(
        hh["url"], "http://user:secret-pw@198.51.100.2/live.ts",
        "{hh}"
    );
    assert!(hh.get("timeout_s").is_none(), "{hh}");
    // Stream v was not touched: its URLs stay as written.
    assert_eq!(input_in_file(&h, "v", "h")["url"], HTTP_URL);
    assert!(h.file().contains("#passphrase=gone-secret-123"));

    // Removing the stream removes its secret-bearing URL from the file.
    let r = h.admin(Method::DELETE, "/api/v1/streams/v", None).await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    assert!(!h.file().contains("gone-secret-123"), "{}", h.file());
}
