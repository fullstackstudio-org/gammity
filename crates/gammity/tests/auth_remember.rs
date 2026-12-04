//! "Keep me signed in" end to end: a remembered login survives a restart, is rotated on every
//! exchange (a reused old token revokes every device of the user), ends with any change of the
//! user (password, role, enabled, allow, deletion, the CLI, an edit of the file, a change of
//! the second factor or of `auth.require_2fa`), at logout and when signed out (one device,
//! everywhere, or by an admin), and stands in for the second factor it was issued with.

#![allow(clippy::unwrap_used, clippy::expect_used)]

mod common;

use std::net::SocketAddr;
use std::process::Command;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use argon2::password_hash::PasswordHasher;
use argon2::{Algorithm, Argon2, Params, Version};
use axum::body::Body;
use axum::extract::ConnectInfo;
use axum::http::{Method, Request, StatusCode, header};
use common::Server;
use gammity_api::auth::totp;
use gammity_config::base32;
use http_body_util::BodyExt;
use serde_json::{Value, json};
use tower::ServiceExt;

const PASSWORD: &str = "a long and good password";
const TOKEN: &str = "gmt_remember_admin_token";
const PEER: &str = "192.0.2.10";
/// The TOTP secret of `tom`.
const TOM_KEY: [u8; 20] = [9; 20];

/// A cheap argon2id hash (tests only).
fn hash(password: &str) -> String {
    let params = Params::new(8, 1, 1, None).unwrap();
    Argon2::new(Algorithm::Argon2id, Version::V0x13, params)
        .hash_password(password.as_bytes())
        .unwrap()
        .to_string()
}

/// `ann` (admin), `otto` (operator), `olga` (observer), `tom` (operator with 2FA) and an admin
/// API token; `auth` is merged into the `auth` section.
fn config(auth: &Value) -> String {
    config_with(auth, &json!({}))
}

/// [`config`] with an `http` section.
fn config_with(auth: &Value, http: &Value) -> String {
    let mut section = json!({ "login_rate_limit": 50 });
    if let (Some(a), Some(extra)) = (section.as_object_mut(), auth.as_object()) {
        for (k, v) in extra {
            a.insert(k.clone(), v.clone());
        }
    }
    let h = hash(PASSWORD);
    json!({
        "version": 1,
        "http": http,
        "auth": section,
        "users": [
            { "name": "ann", "role": "admin", "password_hash": h },
            { "name": "otto", "role": "operator", "password_hash": h },
            { "name": "olga", "role": "observer", "password_hash": h },
            { "name": "tom", "role": "operator", "password_hash": h,
              "totp": { "secret": base32::encode(&TOM_KEY) } },
        ],
        "api_tokens": [{
            "name": "ci", "role": "admin",
            "token_hash": gammity_api::auth::crypto::sha256_hex(TOKEN.as_bytes()),
        }],
    })
    .to_string()
}

#[derive(Debug)]
struct Reply {
    status: StatusCode,
    body: Value,
    /// Every `Set-Cookie` header, whole.
    set_cookies: Vec<String>,
}

impl Reply {
    /// The `Set-Cookie` header of cookie `name`.
    fn set_cookie(&self, name: &str) -> Option<&str> {
        self.set_cookies
            .iter()
            .find(|c| c.starts_with(&format!("{name}=")))
            .map(String::as_str)
    }

    /// `name=value` of a cookie that is set (not cleared).
    fn cookie(&self, name: &str) -> Option<String> {
        self.set_cookie(name)
            .and_then(|c| c.split(';').next())
            .filter(|c| !c.ends_with('='))
            .map(str::to_owned)
    }

    fn clears(&self, name: &str) -> bool {
        self.set_cookie(name)
            .is_some_and(|c| c.starts_with(&format!("{name}=;")) && c.contains("Max-Age=0"))
    }
}

/// A browser: its cookies and the CSRF token of its session.
#[derive(Debug, Clone, Default)]
struct Browser {
    session: Option<String>,
    remember: Option<String>,
    csrf: Option<String>,
}

impl Browser {
    fn cookie_header(&self) -> Option<String> {
        let parts: Vec<&str> = [self.session.as_deref(), self.remember.as_deref()]
            .into_iter()
            .flatten()
            .collect();
        (!parts.is_empty()).then(|| parts.join("; "))
    }

    /// Takes the cookies a reply sets or clears.
    fn absorb(&mut self, r: &Reply) {
        if let Some(c) = r.cookie("gammity_session") {
            self.session = Some(c);
        } else if r.clears("gammity_session") {
            self.session = None;
        }
        if let Some(c) = r.cookie("gammity_remember") {
            self.remember = Some(c);
        } else if r.clears("gammity_remember") {
            self.remember = None;
        }
        if let Some(csrf) = r.body["data"]["csrf_token"].as_str() {
            self.csrf = Some(csrf.to_owned());
        }
    }

    /// The browser after a restart of itself: the session cookie is gone (it was not kept, or
    /// the server forgot the session), the remember cookie stays.
    fn reopened(&self) -> Self {
        Self {
            session: None,
            remember: self.remember.clone(),
            csrf: None,
        }
    }
}

async fn send(
    s: &Server,
    method: Method,
    uri: &str,
    browser: Option<&Browser>,
    extra: &[(&str, &str)],
    body: Option<Value>,
) -> Reply {
    send_from(s, PEER, method, uri, browser, extra, body).await
}

async fn send_from(
    s: &Server,
    peer: &str,
    method: Method,
    uri: &str,
    browser: Option<&Browser>,
    extra: &[(&str, &str)],
    body: Option<Value>,
) -> Reply {
    let mut builder = Request::builder().method(method).uri(uri);
    // A browser of its own, unless the test names another one.
    if !extra
        .iter()
        .any(|(k, _)| k.eq_ignore_ascii_case("user-agent"))
    {
        builder = builder.header(
            header::USER_AGENT,
            "Mozilla/5.0 (X11; Linux x86_64) Firefox/128.0",
        );
    }
    if let Some(b) = browser {
        if let Some(cookie) = b.cookie_header() {
            builder = builder.header(header::COOKIE, cookie);
        }
        if let Some(csrf) = &b.csrf {
            builder = builder.header("x-csrf-token", csrf);
        }
    }
    for (k, v) in extra {
        builder = builder.header(*k, *v);
    }
    let body = match body {
        Some(b) => {
            builder = builder.header(header::CONTENT_TYPE, "application/json");
            Body::from(b.to_string())
        }
        None => Body::empty(),
    };
    let mut request = builder.body(body).unwrap();
    let peer: SocketAddr = format!("{peer}:50000").parse().unwrap();
    request.extensions_mut().insert(ConnectInfo(peer));
    let response = s.app.clone().oneshot(request).await.unwrap();
    let status = response.status();
    let set_cookies = response
        .headers()
        .get_all(header::SET_COOKIE)
        .iter()
        .filter_map(|v| v.to_str().ok())
        .map(str::to_owned)
        .collect();
    let bytes = response.into_body().collect().await.unwrap().to_bytes();
    Reply {
        status,
        body: serde_json::from_slice(&bytes).unwrap_or(Value::Null),
        set_cookies,
    }
}

async fn admin(s: &Server, method: Method, uri: &str, body: Option<Value>) -> Reply {
    let bearer = format!("Bearer {TOKEN}");
    let revision = s.revision();
    send(
        s,
        method,
        uri,
        None,
        &[("authorization", &bearer), ("if-match", &revision)],
        body,
    )
    .await
}

/// Logs `user` in with "Keep me signed in" (or without).
async fn login(s: &Server, user: &str, remember: bool, code: Option<&str>) -> Browser {
    let mut body = json!({ "user": user, "password": PASSWORD, "remember": remember });
    if let Some(code) = code {
        body["code"] = json!(code);
    }
    let r = send(s, Method::POST, "/api/v1/auth/login", None, &[], Some(body)).await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    let mut b = Browser::default();
    b.absorb(&r);
    assert!(b.session.is_some());
    assert_eq!(b.remember.is_some(), remember, "{:?}", r.set_cookies);
    b
}

/// The browser comes back without a session: `GET /auth/me` with only the remember cookie.
async fn come_back(s: &Server, browser: &Browser) -> (Reply, Browser) {
    let mut b = browser.reopened();
    let r = send(s, Method::GET, "/api/v1/auth/me", Some(&b), &[], None).await;
    b.absorb(&r);
    (r, b)
}

/// Asserts that `browser` comes back in as `user`; returns the browser with its new cookies.
async fn comes_back_as(s: &Server, browser: &Browser, user: &str) -> Browser {
    let (r, b) = come_back(s, browser).await;
    assert_eq!(r.status, StatusCode::OK, "{user}: {}", r.body);
    assert_eq!(r.body["data"]["user"], user);
    assert!(r.cookie("gammity_session").is_some(), "{:?}", r.set_cookies);
    let new = r
        .cookie("gammity_remember")
        .expect("a rotated remember cookie");
    assert_ne!(
        Some(&new),
        browser.remember.as_ref(),
        "the token must be rotated"
    );
    b
}

/// Asserts that the remember cookie of `browser` no longer brings it in (and is cleared).
async fn is_refused(s: &Server, browser: &Browser, what: &str) {
    let (r, _) = come_back(s, browser).await;
    assert_eq!(r.status, StatusCode::UNAUTHORIZED, "{what}: {}", r.body);
    assert!(r.clears("gammity_remember"), "{what}: {:?}", r.set_cookies);
    assert!(r.cookie("gammity_session").is_none(), "{what}");
}

fn code_now(key: &[u8]) -> String {
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_secs();
    totp::code_at(key, totp::step_of(now))
}

async fn audit_actions(s: &Server) -> Vec<Value> {
    s.api.audit().flush().await;
    let r = admin(s, Method::GET, "/api/v1/audit?limit=1000", None).await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    r.body["data"]["records"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|r| {
            r["action"]
                .as_str()
                .is_some_and(|a| a.starts_with("auth.remember"))
        })
        .cloned()
        .collect()
}

/// Waits until the remembered logins are in the file (they are written by a thread).
async fn flush(s: &Server) {
    let auth = s.api.auth().clone();
    tokio::task::spawn_blocking(move || auth.flush_remembered())
        .await
        .unwrap();
}

async fn wait_for_revision(s: &Server, before: &str) {
    let deadline = Instant::now() + Duration::from_secs(10);
    while s.revision() == before {
        assert!(Instant::now() < deadline, "the config was not reloaded");
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    // The reload loop prunes right after; give it a moment.
    tokio::time::sleep(Duration::from_millis(200)).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_remembered_login_survives_a_restart_and_is_rotated() {
    let s = Server::start("remember-restart", &config(&json!({}))).await;
    let r = send(&s, Method::GET, "/api/v1/auth/options", None, &[], None).await;
    assert_eq!(r.status, StatusCode::OK);
    assert_eq!(r.body["data"]["remember_days"], 30);

    let body = json!({ "user": "ann", "password": PASSWORD, "remember": true });
    let r = send(
        &s,
        Method::POST,
        "/api/v1/auth/login",
        None,
        &[],
        Some(body),
    )
    .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    let remember = r.set_cookie("gammity_remember").unwrap().to_owned();
    for flag in ["HttpOnly", "SameSite=Lax", "Path=/", "Max-Age=2592000"] {
        assert!(remember.contains(flag), "{remember}");
    }
    assert!(!remember.contains("Secure"), "plain HTTP: {remember}");
    let mut ann = Browser::default();
    ann.absorb(&r);

    // Only hashes are stored, in a private file under the data directory.
    flush(&s).await;
    let file = s.dir.join("data").join("auth").join("remember.json");
    let text = std::fs::read_to_string(&file).unwrap();
    let verifier = ann.remember.as_ref().unwrap().split('.').nth(1).unwrap();
    assert!(!text.contains(verifier));
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::metadata(&file).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600);
    }

    // A login without the option gets no remember cookie.
    let plain = login(&s, "otto", false, None).await;
    assert!(plain.remember.is_none());

    s.api.audit().flush().await;
    let s = s.restart("remember-restart").await;
    // The sessions are gone with the restart...
    let r = send(&s, Method::GET, "/api/v1/streams", Some(&plain), &[], None).await;
    assert_eq!(r.status, StatusCode::UNAUTHORIZED);
    // ...the remembered login is not: a fresh session with its own CSRF token.
    let old = ann.clone();
    let ann = comes_back_as(&s, &ann, "ann").await;
    assert_ne!(ann.csrf, old.csrf);
    let r = send(&s, Method::GET, "/api/v1/streams", Some(&ann), &[], None).await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);

    // The previous token, right after the rotation (a parallel request of the same browser):
    // the same answer again, no second rotation.
    let (r, again) = come_back(&s, &old).await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    assert_eq!(again.session, ann.session);
    assert_eq!(again.remember, ann.remember);

    // The device list shows this browser.
    let r = send(
        &s,
        Method::GET,
        "/api/v1/auth/devices",
        Some(&ann),
        &[],
        None,
    )
    .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    let devices = r.body["data"]["devices"].as_array().unwrap();
    assert_eq!(devices.len(), 1, "{}", r.body);
    assert_eq!(devices[0]["label"], "Firefox on Linux");
    assert_eq!(devices[0]["current"], true);
    assert_eq!(r.body["data"]["remember_days"], 30);

    // Mutations never exchange (the client could not know the new CSRF token).
    let fresh = Browser {
        session: None,
        remember: ann.remember.clone(),
        csrf: ann.csrf.clone(),
    };
    let r = send(
        &s,
        Method::POST,
        "/api/v1/auth/2fa/setup",
        Some(&fresh),
        &[("origin", "http://localhost")],
        None,
    )
    .await;
    assert_eq!(r.status, StatusCode::UNAUTHORIZED, "{}", r.body);
    assert!(r.set_cookies.is_empty(), "{:?}", r.set_cookies);
    // Nor does a request with an API token.
    let bearer = format!("Bearer {TOKEN}");
    let r = send(
        &s,
        Method::GET,
        "/api/v1/auth/me",
        Some(&fresh),
        &[("authorization", &bearer)],
        None,
    )
    .await;
    assert_eq!(r.status, StatusCode::OK);
    assert_eq!(r.body["data"]["user"], "ci");
    assert!(r.set_cookies.is_empty(), "{:?}", r.set_cookies);

    let actions: Vec<String> = audit_actions(&s)
        .await
        .iter()
        .map(|r| r["action"].as_str().unwrap().to_owned())
        .collect();
    assert!(
        actions.contains(&"auth.remember_used".to_owned()),
        "{actions:?}"
    );
    // The audit log is kept across the restart too.
    assert!(
        actions.contains(&"auth.remember_created".to_owned()),
        "{actions:?}"
    );
    let mut text = String::new();
    for entry in std::fs::read_dir(s.dir.join("data").join("audit")).unwrap() {
        text.push_str(&std::fs::read_to_string(entry.unwrap().path()).unwrap_or_default());
    }
    assert!(text.contains("auth.remember_used"));
    assert!(!text.contains(verifier), "tokens never reach the audit log");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_reused_token_revokes_every_device_of_the_user() {
    let s = Server::start("remember-reuse", &config(&json!({}))).await;
    let first = login(&s, "otto", true, None).await;
    let second = login(&s, "otto", true, None).await;
    let ann = login(&s, "ann", true, None).await;
    // Two rotations: the first token is now two generations old.
    let one = comes_back_as(&s, &first, "otto").await;
    let two = comes_back_as(&s, &one, "otto").await;
    let r = send(&s, Method::GET, "/api/v1/streams", Some(&two), &[], None).await;
    assert_eq!(r.status, StatusCode::OK);
    // The copy of the first token is used: everything of otto ends.
    is_refused(&s, &first, "the reused token").await;
    is_refused(&s, &two, "the newest token").await;
    is_refused(&s, &second, "the other device").await;
    let r = send(&s, Method::GET, "/api/v1/streams", Some(&two), &[], None).await;
    assert_eq!(r.status, StatusCode::UNAUTHORIZED, "the sessions end too");
    // Other users keep theirs.
    comes_back_as(&s, &ann, "ann").await;
    let records = audit_actions(&s).await;
    let reuse = records
        .iter()
        .find(|r| r["action"] == "auth.remember_reuse")
        .expect("the reuse is audited");
    assert_eq!(reuse["target"], "otto");
    assert_eq!(reuse["result"], "failed");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn any_change_of_the_user_ends_remembered_logins_and_sessions() {
    let s = Server::start("remember-changes", &config(&json!({}))).await;

    // An admin sets the password.
    let otto = login(&s, "otto", true, None).await;
    let r = admin(
        &s,
        Method::POST,
        "/api/v1/users/otto/password",
        Some(json!({ "password": "another long password" })),
    )
    .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    is_refused(&s, &otto, "password set by an admin").await;
    let r = admin(
        &s,
        Method::POST,
        "/api/v1/users/otto/password",
        Some(json!({ "password": PASSWORD })),
    )
    .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);

    // The role changes: the session ends as well (the fingerprint covers the role now).
    let otto = login(&s, "otto", true, None).await;
    let r = admin(
        &s,
        Method::PUT,
        "/api/v1/users/otto",
        Some(json!({ "role": "observer" })),
    )
    .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    let r = send(&s, Method::GET, "/api/v1/streams", Some(&otto), &[], None).await;
    assert_eq!(
        r.status,
        StatusCode::UNAUTHORIZED,
        "the session outlived a role change"
    );
    is_refused(&s, &otto, "role change").await;

    // Disabled (and enabled again).
    let otto = login(&s, "otto", true, None).await;
    let r = admin(
        &s,
        Method::PUT,
        "/api/v1/users/otto",
        Some(json!({ "enabled": false })),
    )
    .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    // The runtime prunes on every config change, from its event loop (the harness's loop does
    // the same); on a busy machine that loop may only get to it after the user is enabled
    // again, when the record matches once more. Prune here as the loop would after the first
    // change, so the test sees what that reload does.
    s.api.auth().prune();
    let r = admin(
        &s,
        Method::PUT,
        "/api/v1/users/otto",
        Some(json!({ "enabled": true })),
    )
    .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    is_refused(&s, &otto, "disabled and enabled again").await;

    // The allow list changes.
    let otto = login(&s, "otto", true, None).await;
    let r = admin(
        &s,
        Method::PUT,
        "/api/v1/users/otto",
        Some(json!({ "allow": ["192.0.2.0/24"] })),
    )
    .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    is_refused(&s, &otto, "allow list").await;
    // Not allowed from an address: refused for that address, but kept.
    let otto = login(&s, "otto", true, None).await;
    let b = otto.reopened();
    let r = send_from(
        &s,
        "198.51.100.7",
        Method::GET,
        "/api/v1/auth/me",
        Some(&b),
        &[],
        None,
    )
    .await;
    assert_eq!(r.status, StatusCode::UNAUTHORIZED);
    assert!(r.set_cookies.is_empty(), "{:?}", r.set_cookies);
    let otto = comes_back_as(&s, &otto, "otto").await;

    // Deleted (and created again with the same name and password).
    let r = admin(&s, Method::DELETE, "/api/v1/users/otto", None).await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    let r = admin(
        &s,
        Method::POST,
        "/api/v1/users",
        Some(json!({ "name": "otto", "role": "observer", "password": PASSWORD })),
    )
    .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    is_refused(&s, &otto, "deleted").await;

    // The CLI resets the password (an edit of the file while gammity runs).
    let olga = login(&s, "olga", true, None).await;
    let before = s.revision();
    let out = Command::new(env!("CARGO_BIN_EXE_gammity"))
        .args(["user", "reset-password", "olga", "-c"])
        .arg(&s.path)
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    wait_for_revision(&s, &before).await;
    is_refused(&s, &olga, "CLI reset-password").await;

    // An edit of the file by hand (the role of ann).
    let ann = login(&s, "ann", true, None).await;
    let tom = login(&s, "tom", true, Some(&code_now(&TOM_KEY))).await;
    let mut file: Value = serde_json::from_str(&std::fs::read_to_string(&s.path).unwrap()).unwrap();
    for user in file["users"].as_array_mut().unwrap() {
        match user["name"].as_str() {
            Some("ann") => user["role"] = json!("operator"),
            // Keep an admin.
            Some("olga") => user["role"] = json!("admin"),
            _ => {}
        }
    }
    let before = s.revision();
    s.write_config(&serde_json::to_string_pretty(&file).unwrap());
    wait_for_revision(&s, &before).await;
    is_refused(&s, &ann, "file edit").await;
    // Nothing else changed for tom.
    let tom = comes_back_as(&s, &tom, "tom").await;

    // The CLI removes the second factor of tom.
    let before = s.revision();
    let out = Command::new(env!("CARGO_BIN_EXE_gammity"))
        .args(["user", "reset-2fa", "tom", "-c"])
        .arg(&s.path)
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    wait_for_revision(&s, &before).await;
    is_refused(&s, &tom, "CLI reset-2fa").await;

    // The remembered logins that a prune found invalid are gone from the file as well.
    flush(&s).await;
    let text =
        std::fs::read_to_string(s.dir.join("data").join("auth").join("remember.json")).unwrap();
    let stored: Value = serde_json::from_str(&text).unwrap();
    assert!(
        stored["tokens"]
            .as_array()
            .unwrap()
            .iter()
            .all(|t| t["user"] == "otto"),
        "{text}"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_own_password_change_keeps_only_this_device() {
    let s = Server::start("remember-own", &config(&json!({}))).await;
    let mut mine = login(&s, "otto", true, None).await;
    let other = login(&s, "otto", true, None).await;
    let r = send(
        &s,
        Method::POST,
        "/api/v1/auth/password",
        Some(&mine),
        &[("origin", "http://localhost")],
        Some(json!({ "current_password": PASSWORD, "new_password": "my brand new password" })),
    )
    .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    let before = mine.remember.clone();
    mine.absorb(&r);
    assert_ne!(mine.remember, before, "the own device gets a rotated token");
    s.api.auth().prune();
    // The other device is gone, this one comes back after its session is lost.
    is_refused(&s, &other, "the other device").await;
    comes_back_as(&s, &mine, "otto").await;
    // The token from before the change is no good any more.
    let stale = Browser {
        remember: before,
        ..Browser::default()
    };
    let (r, _) = come_back(&s, &stale).await;
    assert_eq!(r.status, StatusCode::UNAUTHORIZED);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn logout_and_signing_out_devices() {
    let s = Server::start("remember-signout", &config(&json!({}))).await;
    let a = login(&s, "otto", true, None).await;
    let b = login(&s, "otto", true, None).await;
    let c = login(&s, "otto", true, None).await;
    let d = login(&s, "otto", true, None).await;
    let origin = [("origin", "http://localhost")];

    // Logout ends the remembered login of this browser.
    let r = send(
        &s,
        Method::POST,
        "/api/v1/auth/logout",
        Some(&a),
        &origin,
        None,
    )
    .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    assert!(r.clears("gammity_remember"), "{:?}", r.set_cookies);
    assert!(r.clears("gammity_session"));
    is_refused(&s, &a, "after logout").await;

    // Signing out one device from another ends its remembered login and its session.
    let r = send(&s, Method::GET, "/api/v1/auth/devices", Some(&c), &[], None).await;
    let devices = r.body["data"]["devices"].as_array().unwrap().clone();
    assert_eq!(devices.len(), 3, "{}", r.body);
    let current: Vec<&Value> = devices.iter().filter(|d| d["current"] == true).collect();
    assert_eq!(current.len(), 1);
    let b_id = s.api.auth().device_of(&headers_of(&b)).unwrap().id;
    let uri = format!("/api/v1/auth/devices/{b_id}");
    // Without the CSRF token: refused.
    let no_csrf = Browser {
        csrf: None,
        ..c.clone()
    };
    let r = send(&s, Method::DELETE, &uri, Some(&no_csrf), &origin, None).await;
    assert_eq!(r.status, StatusCode::FORBIDDEN, "{}", r.body);
    let r = send(&s, Method::DELETE, &uri, Some(&c), &origin, None).await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    assert_eq!(r.body["data"]["revoked"], 1);
    let r = send(&s, Method::GET, "/api/v1/streams", Some(&b), &[], None).await;
    assert_eq!(r.status, StatusCode::UNAUTHORIZED);
    is_refused(&s, &b, "signed out from another device").await;
    // Another user's device id is not found.
    let ann = login(&s, "ann", true, None).await;
    let ann_id = s.api.auth().device_of(&headers_of(&ann)).unwrap().id;
    let r = send(
        &s,
        Method::DELETE,
        &format!("/api/v1/auth/devices/{ann_id}"),
        Some(&c),
        &origin,
        None,
    )
    .await;
    assert_eq!(r.status, StatusCode::NOT_FOUND, "{}", r.body);

    // Sign out everywhere: this browser too.
    let r = send(
        &s,
        Method::DELETE,
        "/api/v1/auth/devices",
        Some(&c),
        &origin,
        None,
    )
    .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    assert_eq!(r.body["data"]["revoked"], 2);
    assert!(r.clears("gammity_remember") && r.clears("gammity_session"));
    for (browser, what) in [(&c, "this device"), (&d, "the last device")] {
        let r = send(&s, Method::GET, "/api/v1/streams", Some(browser), &[], None).await;
        assert_eq!(r.status, StatusCode::UNAUTHORIZED, "{what}");
        is_refused(&s, browser, what).await;
    }

    // An admin signs out every device of a user (observers cannot).
    let olga = login(&s, "olga", true, None).await;
    let r = send(
        &s,
        Method::DELETE,
        "/api/v1/users/ann/devices",
        Some(&olga),
        &origin,
        None,
    )
    .await;
    assert_eq!(r.status, StatusCode::FORBIDDEN, "{}", r.body);
    let r = admin(&s, Method::DELETE, "/api/v1/users/olga/devices", None).await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    assert_eq!(r.body["data"]["revoked"], 1);
    let r = send(&s, Method::GET, "/api/v1/streams", Some(&olga), &[], None).await;
    assert_eq!(r.status, StatusCode::UNAUTHORIZED);
    is_refused(&s, &olga, "signed out by an admin").await;
    let r = admin(&s, Method::DELETE, "/api/v1/users/nobody/devices", None).await;
    assert_eq!(r.status, StatusCode::NOT_FOUND);
    // API tokens have no devices.
    let bearer = format!("Bearer {TOKEN}");
    let r = send(
        &s,
        Method::GET,
        "/api/v1/auth/devices",
        None,
        &[("authorization", &bearer)],
        None,
    )
    .await;
    assert_eq!(r.status, StatusCode::BAD_REQUEST, "{}", r.body);

    let records = audit_actions(&s).await;
    let reasons: Vec<&str> = records
        .iter()
        .filter(|r| r["action"] == "auth.remember_revoked")
        .filter_map(|r| r["detail"]["reason"].as_str())
        .collect();
    for reason in [
        "logout",
        "signed out",
        "signed out everywhere",
        "signed out by an admin",
    ] {
        assert!(reasons.contains(&reason), "{reason}: {reasons:?}");
    }
}

fn headers_of(b: &Browser) -> axum::http::HeaderMap {
    let mut h = axum::http::HeaderMap::new();
    h.insert(
        header::COOKIE,
        b.remember.as_deref().unwrap().parse().unwrap(),
    );
    h
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_remembered_login_stands_in_for_the_second_factor_it_was_issued_with() {
    let s = Server::start("remember-2fa", &config(&json!({}))).await;
    let tom = login(&s, "tom", true, Some(&code_now(&TOM_KEY))).await;
    let otto = login(&s, "otto", true, None).await;
    let s = s.restart("remember-2fa").await;
    // No code needed: the token was issued after the second factor.
    let (r, tom) = come_back(&s, &tom).await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    assert_eq!(r.body["data"]["two_factor_enabled"], true);
    assert_eq!(r.body["data"]["two_factor_setup_required"], false);
    let r = send(&s, Method::GET, "/api/v1/streams", Some(&tom), &[], None).await;
    assert_eq!(r.status, StatusCode::OK);

    // auth.require_2fa starts to apply to operators: everybody it affects signs in again.
    let mut file: Value = serde_json::from_str(&std::fs::read_to_string(&s.path).unwrap()).unwrap();
    file["auth"]["require_2fa"] = json!("all");
    let before = s.revision();
    s.write_config(&serde_json::to_string_pretty(&file).unwrap());
    wait_for_revision(&s, &before).await;
    is_refused(&s, &otto, "require_2fa without a second factor").await;
    is_refused(&s, &tom, "require_2fa changed").await;
    // A fresh login of otto is pending the setup, as before (and gets no remember cookie).
    let otto = login(&s, "otto", false, None).await;
    let r = send(&s, Method::GET, "/api/v1/auth/me", Some(&otto), &[], None).await;
    assert_eq!(
        r.body["data"]["two_factor_setup_required"], true,
        "{}",
        r.body
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn zero_days_turns_the_option_off_and_bad_cookies_are_rate_limited() {
    let s = Server::start(
        "remember-off",
        &config(&json!({ "remember_days": 0, "login_rate_limit": 3 })),
    )
    .await;
    let r = send(&s, Method::GET, "/api/v1/auth/options", None, &[], None).await;
    assert_eq!(r.body["data"]["remember_days"], 0);
    let ann = login(&s, "ann", false, None).await;
    let body = json!({ "user": "ann", "password": PASSWORD, "remember": true });
    let r = send(
        &s,
        Method::POST,
        "/api/v1/auth/login",
        Some(&ann),
        &[],
        Some(body),
    )
    .await;
    assert_eq!(r.status, StatusCode::OK);
    assert!(
        r.cookie("gammity_remember").is_none(),
        "{:?}",
        r.set_cookies
    );

    // Garbage remember cookies count as failed attempts of the address.
    let junk = Browser {
        remember: Some(format!(
            "gammity_remember={}.{}",
            "0".repeat(32),
            "1".repeat(64)
        )),
        ..Browser::default()
    };
    for _ in 0..3 {
        let r = send(&s, Method::GET, "/api/v1/auth/me", Some(&junk), &[], None).await;
        assert_eq!(r.status, StatusCode::UNAUTHORIZED);
        assert!(r.clears("gammity_remember"));
    }
    // Now the address is blocked: the cookie is not even looked at.
    let r = send(&s, Method::GET, "/api/v1/auth/me", Some(&junk), &[], None).await;
    assert_eq!(r.status, StatusCode::UNAUTHORIZED);
    assert!(r.set_cookies.is_empty(), "{:?}", r.set_cookies);
    // Another address is not.
    let r = send_from(
        &s,
        "198.51.100.9",
        Method::GET,
        "/api/v1/auth/me",
        Some(&junk),
        &[],
        None,
    )
    .await;
    assert!(r.clears("gammity_remember"));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn turning_the_option_off_ends_remembered_logins() {
    let s = Server::start("remember-turn-off", &config(&json!({}))).await;
    let ann = login(&s, "ann", true, None).await;
    let mut file: Value = serde_json::from_str(&std::fs::read_to_string(&s.path).unwrap()).unwrap();
    file["auth"]["remember_days"] = json!(0);
    let before = s.revision();
    s.write_config(&serde_json::to_string_pretty(&file).unwrap());
    wait_for_revision(&s, &before).await;
    is_refused(&s, &ann, "remember_days 0").await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn cross_site_requests_never_exchange() {
    let s = Server::start(
        "remember-cross-site",
        &config_with(
            &json!({}),
            &json!({ "cors_origins": ["https://other.example"] }),
        ),
    )
    .await;
    let ann = login(&s, "ann", true, None).await;
    let b = ann.reopened();
    let cases: [(&str, &[(&str, &str)]); 5] = [
        (
            "Sec-Fetch-Site cross-site",
            &[("sec-fetch-site", "cross-site")],
        ),
        (
            "Sec-Fetch-Site same-site",
            &[("sec-fetch-site", "same-site")],
        ),
        ("a foreign Origin", &[("origin", "https://evil.example")]),
        (
            "an Origin of http.cors_origins",
            &[("origin", "https://other.example")],
        ),
        (
            "a navigation to another API path",
            &[("sec-fetch-mode", "navigate"), ("sec-fetch-site", "none")],
        ),
    ];
    for (what, headers) in cases {
        let uri = if what.starts_with("a navigation") {
            "/api/v1/streams"
        } else {
            "/api/v1/auth/me"
        };
        let r = send(&s, Method::GET, uri, Some(&b), headers, None).await;
        assert_eq!(r.status, StatusCode::UNAUTHORIZED, "{what}: {}", r.body);
        assert!(
            r.set_cookies.iter().all(|c| !c.contains("gammity_")),
            "{what}: {:?}",
            r.set_cookies
        );
    }
    // The WebSocket never exchanges either.
    let r = send(
        &s,
        Method::GET,
        "/api/v1/ws",
        Some(&b),
        &[
            ("connection", "upgrade"),
            ("upgrade", "websocket"),
            ("sec-websocket-version", "13"),
            ("sec-websocket-key", "dGhlIHNhbXBsZSBub25jZQ=="),
            ("origin", "http://localhost"),
        ],
        None,
    )
    .await;
    assert!(r.set_cookies.is_empty(), "ws: {:?}", r.set_cookies);
    // The token is untouched: a same-origin request of the dashboard still comes back in,
    // as does the browser opening the dashboard (a navigation to /auth/me is allowed).
    let r = send(
        &s,
        Method::GET,
        "/api/v1/auth/me",
        Some(&b),
        &[
            ("sec-fetch-site", "same-origin"),
            ("sec-fetch-mode", "cors"),
        ],
        None,
    )
    .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_repeated_answer_is_bound_to_the_client_and_a_late_reuse_revokes() {
    let s = Server::start("remember-grace", &config(&json!({}))).await;
    let first = login(&s, "otto", true, None).await;
    let rotated = comes_back_as(&s, &first, "otto").await;
    // The old token from another browser within the grace period: no answer, no revocation.
    let b = first.reopened();
    let r = send(
        &s,
        Method::GET,
        "/api/v1/auth/me",
        Some(&b),
        &[("user-agent", "curl/8.0")],
        None,
    )
    .await;
    assert_eq!(r.status, StatusCode::UNAUTHORIZED, "{}", r.body);
    assert!(r.set_cookies.is_empty(), "{:?}", r.set_cookies);
    let r = send_from(
        &s,
        "198.51.100.20",
        Method::GET,
        "/api/v1/auth/me",
        Some(&b),
        &[],
        None,
    )
    .await;
    assert_eq!(r.status, StatusCode::UNAUTHORIZED, "{}", r.body);
    assert!(r.set_cookies.is_empty(), "{:?}", r.set_cookies);
    // The rotated token still works.
    let newest = comes_back_as(&s, &rotated, "otto").await;
    // After the grace period the old token is a reuse.
    s.api.auth().set_remember_grace(Duration::from_millis(50));
    tokio::time::sleep(Duration::from_millis(100)).await;
    is_refused(&s, &rotated, "a late reuse").await;
    is_refused(&s, &newest, "every device after a reuse").await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn no_remembered_login_while_a_step_is_pending_or_in_loopback_mode() {
    let s = Server::start(
        "remember-pending",
        &config_with(&json!({}), &json!({ "trusted_proxies": ["192.0.2.0/24"] })),
    )
    .await;
    // A user who must change the password first gets no remember cookie.
    let r = admin(
        &s,
        Method::POST,
        "/api/v1/users/otto/password",
        Some(json!({ "password": PASSWORD, "must_change_password": true })),
    )
    .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    let body = json!({ "user": "otto", "password": PASSWORD, "remember": true });
    let r = send(
        &s,
        Method::POST,
        "/api/v1/auth/login",
        None,
        &[],
        Some(body),
    )
    .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    assert!(r.body["data"]["must_change_password"] == true);
    assert!(
        r.cookie("gammity_remember").is_none(),
        "{:?}",
        r.set_cookies
    );

    // Over HTTPS (a trusted proxy says so) the cookie is Secure and __Host- prefixed.
    let body = json!({ "user": "ann", "password": PASSWORD, "remember": true });
    let r = send(
        &s,
        Method::POST,
        "/api/v1/auth/login",
        None,
        &[("x-forwarded-proto", "https")],
        Some(body),
    )
    .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    let cookie = r
        .set_cookie("__Host-gammity_remember")
        .expect("a __Host- cookie")
        .to_owned();
    assert!(
        cookie.contains("; Secure") && cookie.contains("Path=/"),
        "{cookie}"
    );
    assert!(!cookie.contains("Domain"), "{cookie}");
    let secure = Browser {
        remember: Some(cookie.split(';').next().unwrap().to_owned()),
        ..Browser::default()
    };
    let r = send(
        &s,
        Method::GET,
        "/api/v1/auth/me",
        Some(&secure),
        &[("x-forwarded-proto", "https")],
        None,
    )
    .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    assert!(
        r.set_cookie("__Host-gammity_remember").is_some(),
        "{:?}",
        r.set_cookies
    );

    // Without users the API only serves loopback clients and nothing is exchanged.
    let olga = login(&s, "olga", true, None).await;
    let mut file: Value = serde_json::from_str(&std::fs::read_to_string(&s.path).unwrap()).unwrap();
    file["users"] = json!([]);
    let before = s.revision();
    s.write_config(&serde_json::to_string_pretty(&file).unwrap());
    wait_for_revision(&s, &before).await;
    let b = olga.reopened();
    let bearer = format!("Bearer {TOKEN}");
    let _ = bearer;
    let r = send_from(
        &s,
        "127.0.0.1",
        Method::GET,
        "/api/v1/auth/me",
        Some(&b),
        &[],
        None,
    )
    .await;
    assert!(
        r.set_cookies.iter().all(|c| !c.contains("gammity_")),
        "loopback mode: {:?}",
        r.set_cookies
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn editing_the_own_user_through_put_config_ends_the_own_device() {
    let s = Server::start("remember-put-config", &config(&json!({}))).await;
    let ann = login(&s, "ann", true, None).await;
    let r = admin(&s, Method::GET, "/api/v1/config", None).await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    let mut config = r.body["data"]["config"].clone();
    for user in config["users"].as_array_mut().unwrap() {
        if user["name"] == "ann" {
            user["allow"] = json!(["192.0.2.0/24"]);
        }
    }
    let revision = s.revision();
    let r = send(
        &s,
        Method::PUT,
        "/api/v1/config",
        Some(&ann),
        &[("origin", "http://localhost"), ("if-match", &revision)],
        Some(config),
    )
    .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    // Not an own credential change: the session and the remembered login end like any other.
    let r = send(&s, Method::GET, "/api/v1/streams", Some(&ann), &[], None).await;
    assert_eq!(r.status, StatusCode::UNAUTHORIZED, "{}", r.body);
    is_refused(&s, &ann, "PUT /config of the own user").await;
}
