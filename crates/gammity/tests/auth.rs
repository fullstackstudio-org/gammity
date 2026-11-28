//! Authentication end to end (task 3.4): login sessions, roles per route, API tokens, CSRF
//! and Origin checks, the login rate limit, trusted proxies, session expiry on reload and the
//! play access policy.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use argon2::password_hash::PasswordHasher;
use argon2::{Algorithm, Argon2, Params, Version};
use axum::body::Body;
use axum::extract::ConnectInfo;
use axum::http::{HeaderMap, Method, Request, StatusCode, header};
use gammity::engine::Engine;
use gammity_api::{ApiState, ControlCommand, LogBuffer, PlayState, Roles, router_with_api};
use gammity_config::{ConfigStore, ReloadOutcome};
use gammity_core::TaskTracker;
use http_body_util::BodyExt;
use serde_json::Value;
use tokio_util::sync::CancellationToken;
use tower::ServiceExt;

const PASSWORD: &str = "correct horse battery staple";
const TOKEN_SECRET: &str = "play-token-secret-for-tests";

/// A cheap argon2id hash (tests only; production uses the OWASP defaults).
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

struct Tokens {
    observer: String,
    operator: String,
}

fn config_text(users: &[(&str, &str)], tokens: &[(&str, &str, &str)], extra: &str) -> String {
    let users: Vec<String> = users
        .iter()
        .map(|(name, role)| {
            format!(
                r#"{{ "name": "{name}", "role": "{role}", "password_hash": "{}" }}"#,
                hash(PASSWORD)
            )
        })
        .collect();
    let tokens: Vec<String> = tokens
        .iter()
        .map(|(name, role, hash)| {
            format!(r#"{{ "name": "{name}", "role": "{role}", "token_hash": "{hash}" }}"#)
        })
        .collect();
    let input = format!(
        r#"[{{ "type": "file", "id": "f", "path": "{}" }}]"#,
        fixture("h264_aac_spts.ts")
    );
    format!(
        r#"{{ "version": 1, {extra}
          "users": [{}],
          "api_tokens": [{}],
          "streams": [
            {{ "id": "a", "inputs": {input}, "outputs": [{{ "type": "http_ts", "id": "http" }}] }},
            {{ "id": "tok", "inputs": {input},
               "play": {{ "require": "token", "token_secret": "{TOKEN_SECRET}" }},
               "outputs": [
                 {{ "type": "http_ts", "id": "http" }},
                 {{ "type": "http_ts", "id": "bound", "path": "/bound/tok",
                    "play": {{ "require": "token", "token_secret": "{TOKEN_SECRET}", "token_bind_ip": true }} }} ] }},
            {{ "id": "usr", "inputs": {input},
               "play": {{ "require": "user" }},
               "outputs": [{{ "type": "http_ts", "id": "http" }}] }},
            {{ "id": "lan", "inputs": {input},
               "play": {{ "allow": ["10.0.0.0/8"] }},
               "outputs": [{{ "type": "http_ts", "id": "http" }}] }}
          ] }}"#,
        users.join(", "),
        tokens.join(", ")
    )
}

const USERS: &[(&str, &str)] = &[
    ("ann", "admin"),
    ("oscar", "operator"),
    ("olga", "observer"),
    ("sam", "stream"),
];

struct Harness {
    dir: PathBuf,
    path: PathBuf,
    store: ConfigStore,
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
    async fn start(tag: &str, extra: &str) -> Self {
        let dir = std::env::temp_dir().join(format!("gammity-auth-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("gammity.json");
        let (observer, observer_hash) = gammity_api::auth::new_api_token().unwrap();
        let (operator, operator_hash) = gammity_api::auth::new_api_token().unwrap();
        let text = config_text(
            USERS,
            &[
                ("dash", "observer", &observer_hash),
                ("ci", "operator", &operator_hash),
            ],
            extra,
        );
        std::fs::write(&path, text).unwrap();
        let store = ConfigStore::open(&path).expect("open config");
        let mut engine = Engine::new(store.boot_settings(), TaskTracker::new());
        engine.apply(store.config()).await;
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
        play.set_trusted_proxies(store.config().http.trusted_proxies.clone());
        let app = router_with_api(Roles::ALL, Some(play), Some(api));
        let loop_cancel = cancel.clone();
        tokio::spawn(async move {
            loop {
                tokio::select! {
                    () = loop_cancel.cancelled() => break,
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
            app,
            cancel,
            tokens: Tokens { observer, operator },
        }
    }

    async fn call(
        &self,
        method: Method,
        uri: &str,
        peer: &str,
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
        let peer: SocketAddr = format!("{peer}:50000").parse().unwrap();
        request.extensions_mut().insert(ConnectInfo(peer));
        let response = self.app.clone().oneshot(request).await.unwrap();
        let status = response.status();
        let headers = response.headers().clone();
        // Play responses stream forever; only read API bodies.
        let body = if headers
            .get(header::CONTENT_TYPE)
            .is_some_and(|c| c.as_bytes().starts_with(b"application/json"))
        {
            let bytes = response.into_body().collect().await.unwrap().to_bytes();
            serde_json::from_slice(&bytes).unwrap_or(Value::Null)
        } else {
            Value::Null
        };
        Reply {
            status,
            headers,
            body,
        }
    }

    async fn login_from(&self, user: &str, password: &str, peer: &str) -> Reply {
        self.call(
            Method::POST,
            "/api/v1/auth/login",
            peer,
            &[],
            Some(serde_json::json!({ "user": user, "password": password })),
        )
        .await
    }

    /// Logs in and returns the session cookie (`name=value`) and the CSRF token.
    async fn login(&self, user: &str) -> Session {
        let r = self.login_from(user, PASSWORD, "192.0.2.10").await;
        assert_eq!(r.status, StatusCode::OK, "{user}: {}", r.body);
        let set_cookie = r.headers[header::SET_COOKIE].to_str().unwrap().to_owned();
        assert!(set_cookie.contains("HttpOnly"), "{set_cookie}");
        assert!(set_cookie.contains("SameSite=Strict"), "{set_cookie}");
        assert!(set_cookie.contains("Path=/"), "{set_cookie}");
        assert!(!set_cookie.contains("Secure"), "plain HTTP: {set_cookie}");
        let cookie = set_cookie.split(';').next().unwrap().to_owned();
        Session {
            cookie,
            csrf: r.body["data"]["csrf_token"].as_str().unwrap().to_owned(),
        }
    }

    async fn as_session(&self, s: &Session, method: Method, uri: &str) -> Reply {
        self.call(
            method,
            uri,
            "192.0.2.10",
            &[("cookie", &s.cookie), ("x-csrf-token", &s.csrf)],
            None,
        )
        .await
    }

    async fn as_bearer(&self, token: &str, method: Method, uri: &str) -> Reply {
        let auth = format!("Bearer {token}");
        self.call(method, uri, "192.0.2.10", &[("authorization", &auth)], None)
            .await
    }

    fn rewrite(&self, users: &[(&str, &str)]) {
        let text = std::fs::read_to_string(&self.path).unwrap();
        let mut v: Value = serde_json::from_str(&text).unwrap();
        let hashes: Vec<Value> = v["users"].as_array().unwrap().clone();
        v["users"] = Value::Array(
            hashes
                .into_iter()
                .filter(|u| users.iter().any(|(n, _)| u["name"] == *n))
                .collect(),
        );
        std::fs::write(&self.path, serde_json::to_string_pretty(&v).unwrap()).unwrap();
        assert!(matches!(self.store.reload(), ReloadOutcome::Changed { .. }));
    }
}

impl Drop for Harness {
    fn drop(&mut self) {
        self.cancel.cancel();
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

struct Session {
    cookie: String,
    csrf: String,
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn role_by_route_matrix() {
    let h = Harness::start("matrix", "").await;
    let sessions = [
        ("ann", h.login("ann").await),
        ("oscar", h.login("oscar").await),
        ("olga", h.login("olga").await),
        ("sam", h.login("sam").await),
    ];
    // (method, uri, expected status for admin, operator, observer, stream)
    let ok = StatusCode::OK;
    let forbidden = StatusCode::FORBIDDEN;
    let not_found = StatusCode::NOT_FOUND;
    let matrix: &[(Method, &str, [StatusCode; 4])] = &[
        (Method::GET, "/api/v1/auth/me", [ok, ok, ok, ok]),
        (Method::GET, "/api/v1/streams", [ok, ok, ok, forbidden]),
        (Method::GET, "/api/v1/config", [ok, ok, ok, forbidden]),
        (Method::GET, "/api/v1/sessions", [ok, ok, ok, forbidden]),
        (Method::GET, "/api/v1/logs", [ok, ok, ok, forbidden]),
        (Method::GET, "/api/v1/system", [ok, ok, ok, forbidden]),
        (
            Method::DELETE,
            "/api/v1/sessions/999999",
            [not_found, not_found, forbidden, forbidden],
        ),
        (
            Method::POST,
            "/api/v1/streams/a/restart",
            [ok, ok, forbidden, forbidden],
        ),
        (
            Method::POST,
            "/api/v1/config/reload",
            [ok, forbidden, forbidden, forbidden],
        ),
    ];
    for (method, uri, expected) in matrix {
        for ((name, session), want) in sessions.iter().zip(expected) {
            let r = h.as_session(session, method.clone(), uri).await;
            assert_eq!(r.status, *want, "{name} {method} {uri}: {}", r.body);
            if *want == forbidden {
                assert_eq!(r.body["error"]["code"], "forbidden_role", "{name} {uri}");
            }
        }
    }
    let me = h
        .as_session(&sessions[1].1, Method::GET, "/api/v1/auth/me")
        .await;
    assert_eq!(me.body["data"]["user"], "oscar");
    assert_eq!(me.body["data"]["role"], "operator");
    assert_eq!(me.body["data"]["auth_enabled"], true);

    // API tokens carry their role; no CSRF token is needed for Bearer requests.
    let r = h
        .as_bearer(&h.tokens.observer, Method::GET, "/api/v1/streams")
        .await;
    assert_eq!(r.status, StatusCode::OK);
    let r = h
        .as_bearer(
            &h.tokens.observer,
            Method::POST,
            "/api/v1/streams/a/restart",
        )
        .await;
    assert_eq!(r.status, StatusCode::FORBIDDEN);
    let r = h
        .as_bearer(
            &h.tokens.operator,
            Method::POST,
            "/api/v1/streams/a/restart",
        )
        .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    let r = h
        .as_bearer(&h.tokens.operator, Method::POST, "/api/v1/config/reload")
        .await;
    assert_eq!(r.status, StatusCode::FORBIDDEN);
    let r = h
        .as_bearer("gmt_nope", Method::GET, "/api/v1/streams")
        .await;
    assert_eq!(r.status, StatusCode::UNAUTHORIZED);
    assert_eq!(r.body["error"]["code"], "invalid_token");

    // Without credentials: 401, also from localhost (users exist, so no anonymous admin).
    let r = h
        .call(Method::GET, "/api/v1/streams", "127.0.0.1", &[], None)
        .await;
    assert_eq!(r.status, StatusCode::UNAUTHORIZED);
    let r = h
        .call(Method::GET, "/api/v1/health", "192.0.2.10", &[], None)
        .await;
    assert_eq!(r.status, StatusCode::OK);

    // Logout ends the session.
    let r = h
        .as_session(&sessions[0].1, Method::POST, "/api/v1/auth/logout")
        .await;
    assert_eq!(r.status, StatusCode::OK);
    assert!(
        r.headers[header::SET_COOKIE]
            .to_str()
            .unwrap()
            .contains("Max-Age=0")
    );
    let r = h
        .as_session(&sessions[0].1, Method::GET, "/api/v1/streams")
        .await;
    assert_eq!(r.status, StatusCode::UNAUTHORIZED);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn csrf_token_and_origin_are_required_for_cookie_mutations() {
    let h = Harness::start("csrf", "").await;
    let s = h.login("ann").await;
    let uri = "/api/v1/config/reload";
    let cookie = ("cookie", s.cookie.as_str());
    let r = h
        .call(Method::POST, uri, "192.0.2.10", &[cookie], None)
        .await;
    assert_eq!(r.status, StatusCode::FORBIDDEN);
    assert_eq!(r.body["error"]["code"], "csrf_failed");
    let r = h
        .call(
            Method::POST,
            uri,
            "192.0.2.10",
            &[cookie, ("x-csrf-token", "wrong")],
            None,
        )
        .await;
    assert_eq!(r.body["error"]["code"], "csrf_failed");
    let r = h
        .call(
            Method::POST,
            uri,
            "192.0.2.10",
            &[
                cookie,
                ("x-csrf-token", &s.csrf),
                ("host", "gammity.example:8000"),
                ("origin", "https://evil.example"),
            ],
            None,
        )
        .await;
    assert_eq!(r.status, StatusCode::FORBIDDEN);
    assert_eq!(r.body["error"]["code"], "forbidden_origin");
    let r = h
        .call(
            Method::POST,
            uri,
            "192.0.2.10",
            &[
                cookie,
                ("x-csrf-token", &s.csrf),
                ("host", "gammity.example:8000"),
                ("origin", "http://gammity.example:8000"),
            ],
            None,
        )
        .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    // Reads need no CSRF token.
    let r = h
        .call(
            Method::GET,
            "/api/v1/streams",
            "192.0.2.10",
            &[cookie],
            None,
        )
        .await;
    assert_eq!(r.status, StatusCode::OK);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn sixth_login_attempt_within_a_minute_is_rate_limited() {
    let h = Harness::start("ratelimit", "").await;
    for i in 0..5 {
        let r = h.login_from("ann", "wrong", "192.0.2.20").await;
        assert_eq!(r.status, StatusCode::UNAUTHORIZED, "attempt {i}");
        assert_eq!(r.body["error"]["code"], "invalid_credentials");
    }
    // The sixth is refused even with the right password.
    let r = h.login_from("ann", PASSWORD, "192.0.2.20").await;
    assert_eq!(r.status, StatusCode::TOO_MANY_REQUESTS);
    let retry: u64 = r.headers[header::RETRY_AFTER]
        .to_str()
        .unwrap()
        .parse()
        .unwrap();
    assert!((55..=60).contains(&retry), "{retry}");
    // Unknown users count as failures too, and other addresses are not affected.
    let r = h.login_from("ann", PASSWORD, "192.0.2.21").await;
    assert_eq!(r.status, StatusCode::OK);
    let r = h.login_from("nobody", PASSWORD, "192.0.2.22").await;
    assert_eq!(r.status, StatusCode::UNAUTHORIZED);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn parallel_login_attempts_cannot_bypass_the_rate_limit() {
    let h = Harness::start("ratelimit-parallel", "").await;
    // Twenty wrong passwords at once from one address: the attempts are counted when they
    // start, so no more than the limit (5) reach the password check.
    let replies =
        futures_util::future::join_all((0..20).map(|_| h.login_from("ann", "wrong", "192.0.2.40")))
            .await;
    let checked = replies
        .iter()
        .filter(|r| r.status == StatusCode::UNAUTHORIZED)
        .count();
    let limited = replies
        .iter()
        .filter(|r| r.status == StatusCode::TOO_MANY_REQUESTS)
        .count();
    assert_eq!(checked + limited, 20);
    assert!(
        checked <= 5,
        "{checked} attempts reached the password check"
    );
    // And the address is blocked now, even for the right password.
    let r = h.login_from("ann", PASSWORD, "192.0.2.40").await;
    assert_eq!(r.status, StatusCode::TOO_MANY_REQUESTS);
    // A malformed body is no attempt and does not use up the quota of another address.
    for _ in 0..10 {
        let r = h
            .call(
                Method::POST,
                "/api/v1/auth/login",
                "192.0.2.41",
                &[],
                Some(serde_json::json!({ "nope": true })),
            )
            .await;
        assert_eq!(r.status, StatusCode::BAD_REQUEST);
    }
    let r = h.login_from("ann", PASSWORD, "192.0.2.41").await;
    assert_eq!(r.status, StatusCode::OK);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn forwarded_for_from_an_untrusted_address_is_ignored() {
    // 10.0.0.0/8 is a trusted proxy; 192.0.2.30 is not.
    let h = Harness::start("xff", r#""http": { "trusted_proxies": ["10.0.0.0/8"] },"#).await;
    // An untrusted client cannot dodge the rate limit with a fresh X-Forwarded-For each time.
    for i in 0..6 {
        let fake = format!("198.51.100.{i}");
        let r = h
            .call(
                Method::POST,
                "/api/v1/auth/login",
                "192.0.2.30",
                &[("x-forwarded-for", &fake)],
                Some(serde_json::json!({ "user": "ann", "password": "wrong" })),
            )
            .await;
        let want = if i < 5 {
            StatusCode::UNAUTHORIZED
        } else {
            StatusCode::TOO_MANY_REQUESTS
        };
        assert_eq!(r.status, want, "attempt {i}");
    }
    // Through the trusted proxy the forwarded client is what counts.
    for i in 0..6 {
        let r = h
            .call(
                Method::POST,
                "/api/v1/auth/login",
                "10.0.0.1",
                &[("x-forwarded-for", &format!("198.51.100.{i}"))],
                Some(serde_json::json!({ "user": "ann", "password": "wrong" })),
            )
            .await;
        assert_eq!(r.status, StatusCode::UNAUTHORIZED, "client {i}");
    }
    // An `allow`-listed play stream sees the forwarded client only through the proxy.
    let r = h
        .call(
            Method::HEAD,
            "/play/lan",
            "192.0.2.30",
            &[("x-forwarded-for", "10.1.1.1")],
            None,
        )
        .await;
    assert_eq!(r.status, StatusCode::FORBIDDEN);
    let r = h
        .call(
            Method::HEAD,
            "/play/lan",
            "10.0.0.1",
            &[("x-forwarded-for", "10.1.1.1")],
            None,
        )
        .await;
    assert_eq!(r.status, StatusCode::OK);
    // HTTPS at the trusted proxy makes the cookie Secure.
    let r = h
        .call(
            Method::POST,
            "/api/v1/auth/login",
            "10.0.0.1",
            &[
                ("x-forwarded-for", "198.51.100.200"),
                ("x-forwarded-proto", "https"),
            ],
            Some(serde_json::json!({ "user": "ann", "password": PASSWORD })),
        )
        .await;
    assert_eq!(r.status, StatusCode::OK);
    assert!(
        r.headers[header::SET_COOKIE]
            .to_str()
            .unwrap()
            .contains("; Secure")
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn sessions_of_removed_users_expire_on_reload() {
    let h = Harness::start("reload", "").await;
    let oscar = h.login("oscar").await;
    let ann = h.login("ann").await;
    assert_eq!(
        h.as_session(&oscar, Method::GET, "/api/v1/streams")
            .await
            .status,
        StatusCode::OK
    );
    h.rewrite(&[("ann", "admin")]);
    assert_eq!(
        h.as_session(&oscar, Method::GET, "/api/v1/streams")
            .await
            .status,
        StatusCode::UNAUTHORIZED
    );
    assert_eq!(
        h.as_session(&ann, Method::GET, "/api/v1/streams")
            .await
            .status,
        StatusCode::OK
    );
    let r = h.login_from("oscar", PASSWORD, "192.0.2.40").await;
    assert_eq!(r.status, StatusCode::UNAUTHORIZED);
}

fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_secs()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn play_policy_tokens_users_and_networks() {
    let h = Harness::start("play", "").await;
    let peer = "192.0.2.50";
    let head = async |uri: &str, headers: &[(&str, &str)]| {
        h.call(Method::HEAD, uri, peer, headers, None).await.status
    };
    // The streams register their play endpoints shortly after `apply`: wait for that first, so
    // a 404 below means a refused stream and not a stream that is not up yet.
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    while head("/play/a", &[]).await == StatusCode::NOT_FOUND
        && std::time::Instant::now() < deadline
    {
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }
    // Open stream.
    assert_eq!(head("/play/a", &[]).await, StatusCode::OK);

    // Token streams.
    assert_eq!(head("/play/tok", &[]).await, StatusCode::UNAUTHORIZED);
    let exp = now() + 60;
    let token = gammity_api::auth::sign_play_token(TOKEN_SECRET.as_bytes(), "tok", exp, None);
    let uri = format!("/play/tok?token={token}&expires={exp}");
    assert_eq!(head(&uri, &[]).await, StatusCode::OK);
    // Expired.
    let old = now() - 1;
    let expired = gammity_api::auth::sign_play_token(TOKEN_SECRET.as_bytes(), "tok", old, None);
    let uri = format!("/play/tok?token={expired}&expires={old}");
    assert_eq!(head(&uri, &[]).await, StatusCode::UNAUTHORIZED);
    // A token for another stream.
    let other = gammity_api::auth::sign_play_token(TOKEN_SECRET.as_bytes(), "a", exp, None);
    let uri = format!("/play/tok?token={other}&expires={exp}");
    assert_eq!(head(&uri, &[]).await, StatusCode::UNAUTHORIZED);
    // Bound to an address: only valid from that address.
    let ip = peer.parse().unwrap();
    let bound = gammity_api::auth::sign_play_token(TOKEN_SECRET.as_bytes(), "tok", exp, Some(ip));
    let uri = format!("/bound/tok?token={bound}&expires={exp}");
    assert_eq!(head(&uri, &[]).await, StatusCode::OK);
    let r = h.call(Method::HEAD, &uri, "192.0.2.51", &[], None).await;
    assert_eq!(r.status, StatusCode::UNAUTHORIZED);
    // An unbound token is not enough on the bound output.
    let uri = format!("/bound/tok?token={token}&expires={exp}");
    assert_eq!(head(&uri, &[]).await, StatusCode::UNAUTHORIZED);

    // User streams: a dashboard session or an API token, any role (also `stream`).
    assert_eq!(head("/play/usr", &[]).await, StatusCode::UNAUTHORIZED);
    let sam = h.login("sam").await;
    assert_eq!(
        head("/play/usr", &[("cookie", &sam.cookie)]).await,
        StatusCode::OK
    );
    let bearer = format!("Bearer {}", h.tokens.observer);
    assert_eq!(
        head("/play/usr", &[("authorization", &bearer)]).await,
        StatusCode::OK
    );

    // The user of the decision is recorded in the session (kept open while the body lives).
    let mut request = Request::builder()
        .uri("/play/usr")
        .header("cookie", &sam.cookie)
        .body(Body::empty())
        .unwrap();
    let addr: SocketAddr = format!("{peer}:50000").parse().unwrap();
    request.extensions_mut().insert(ConnectInfo(addr));
    let viewer = h.app.clone().oneshot(request).await.unwrap();
    assert_eq!(viewer.status(), StatusCode::OK);
    let admin = h.login("ann").await;
    let deadline = tokio::time::Instant::now() + Duration::from_secs(20);
    loop {
        let list = h.as_session(&admin, Method::GET, "/api/v1/sessions").await;
        let users: Vec<String> = list.body["data"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|s| s["user"].as_str().map(str::to_owned))
            .collect();
        if users == ["sam"] {
            break;
        }
        assert!(tokio::time::Instant::now() < deadline, "{}", list.body);
        tokio::time::sleep(Duration::from_millis(50)).await;
    }

    drop(viewer);

    // Network lists.
    assert_eq!(head("/play/lan", &[]).await, StatusCode::FORBIDDEN);
    let r = h
        .call(Method::HEAD, "/play/lan", "10.2.3.4", &[], None)
        .await;
    assert_eq!(r.status, StatusCode::OK);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn websocket_uses_the_session_cookie_and_ends_when_the_user_is_removed() {
    use futures_util::StreamExt;
    use tokio_tungstenite::tungstenite::Message as WsMessage;
    use tokio_tungstenite::tungstenite::client::IntoClientRequest;

    let h = Harness::start("ws", "").await;
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(gammity_api::serve_router(
        listener,
        h.cancel.clone(),
        h.app.clone(),
    ));
    let url = format!("ws://{addr}/api/v1/ws");

    // Without a session: 401.
    let err = tokio_tungstenite::connect_async(url.as_str())
        .await
        .unwrap_err();
    match err {
        tokio_tungstenite::tungstenite::Error::Http(response) => {
            assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
        }
        other => panic!("expected an HTTP 401, got {other:?}"),
    }

    // With the cookie of an observer: `hello` announces the role.
    let olga = h.login("olga").await;
    let mut request = url.as_str().into_client_request().unwrap();
    request
        .headers_mut()
        .insert("cookie", olga.cookie.parse().unwrap());
    let (mut client, _) = tokio_tungstenite::connect_async(request).await.unwrap();
    let hello = loop {
        if let WsMessage::Text(text) = client.next().await.unwrap().unwrap() {
            break serde_json::from_str::<Value>(&text).unwrap();
        }
    };
    assert_eq!(hello["type"], "hello");
    assert_eq!(hello["role"], "observer");
    // The connection works (and outlives the first credential re-check).
    tokio::time::sleep(Duration::from_millis(200)).await;
    use futures_util::SinkExt;
    client
        .send(WsMessage::text(r#"{"type":"ping"}"#))
        .await
        .unwrap();
    let pong = loop {
        if let WsMessage::Text(text) = client.next().await.unwrap().unwrap() {
            let v: Value = serde_json::from_str(&text).unwrap();
            if v["type"] == "pong" {
                break v;
            }
        }
    };
    assert_eq!(pong["type"], "pong");

    // Removing the user ends the connection within the re-check interval.
    h.rewrite(&[("ann", "admin")]);
    let ended = tokio::time::timeout(Duration::from_secs(30), async {
        while let Some(Ok(message)) = client.next().await {
            if matches!(message, WsMessage::Close(_)) {
                break;
            }
        }
    })
    .await;
    assert!(ended.is_ok(), "the WebSocket stayed open");
}
