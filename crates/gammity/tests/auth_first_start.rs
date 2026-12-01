//! The default account, the forced password change and two-factor authentication (task
//! 18.4): the first start writes `admin` / `gammity`, a flagged session may only change its
//! password, the password rules, TOTP setup and login (RFC 6238 codes, replay, recovery
//! codes, rate limit), `auth.require_2fa`, the admin reset and the local CLI resets.

#![allow(clippy::unwrap_used, clippy::expect_used)]

mod common;

use std::net::SocketAddr;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use argon2::Argon2;
use argon2::password_hash::{PasswordHasher, PasswordVerifier, phc::PasswordHash};
use axum::body::Body;
use axum::extract::ConnectInfo;
use axum::http::{Method, Request, StatusCode, header};
use common::Server;
use gammity_api::auth::totp;
use gammity_config::base32;
use http_body_util::BodyExt;
use serde_json::{Value, json};
use tower::ServiceExt;

const ANN_PASSWORD: &str = "ann's long password";
const TOKEN: &str = "gmt_first_start_admin_token";

fn hash(password: &str) -> String {
    Argon2::default()
        .hash_password(password.as_bytes())
        .unwrap()
        .to_string()
}

fn verifies(hash: &str, password: &str) -> bool {
    PasswordHash::new(hash).is_ok_and(|p| {
        Argon2::default()
            .verify_password(password.as_bytes(), &p)
            .is_ok()
    })
}

/// A config with the default account (still flagged), `ann` (admin), `otto` (operator) and an
/// admin API token; `auth` is merged into the `auth` section.
fn config(auth: &Value) -> String {
    let admin = gammity::first_start::default_admin().unwrap();
    let mut auth_section = json!({ "login_rate_limit": 3 });
    if let (Some(a), Some(extra)) = (auth_section.as_object_mut(), auth.as_object()) {
        for (k, v) in extra {
            a.insert(k.clone(), v.clone());
        }
    }
    json!({
        "version": 1,
        "auth": auth_section,
        "users": [
            serde_json::to_value(&admin).unwrap(),
            { "name": "ann", "role": "admin", "password_hash": hash(ANN_PASSWORD) },
            { "name": "otto", "role": "operator", "password_hash": hash(ANN_PASSWORD) },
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
    cookie: Option<String>,
}

/// A logged-in browser: the session cookie and its CSRF token.
#[derive(Debug, Clone)]
struct Session {
    cookie: String,
    csrf: String,
}

/// The client of the tests: an address on a local network (the default password is only
/// accepted from such addresses).
const LOCAL: &str = "10.0.0.7";

async fn request(
    s: &Server,
    method: Method,
    uri: &str,
    session: Option<&Session>,
    extra: &[(&str, &str)],
    body: Option<Value>,
) -> Reply {
    request_from(s, LOCAL, method, uri, session, extra, body).await
}

async fn request_from(
    s: &Server,
    peer: &str,
    method: Method,
    uri: &str,
    session: Option<&Session>,
    extra: &[(&str, &str)],
    body: Option<Value>,
) -> Reply {
    let mut builder = Request::builder().method(method).uri(uri);
    if let Some(session) = session {
        builder = builder
            .header(header::COOKIE, &session.cookie)
            .header("x-csrf-token", &session.csrf);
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
    let peer: SocketAddr = if peer.contains(':') {
        format!("[{peer}]:50000").parse().unwrap()
    } else {
        format!("{peer}:50000").parse().unwrap()
    };
    request.extensions_mut().insert(ConnectInfo(peer));
    let response = s.app.clone().oneshot(request).await.unwrap();
    let status = response.status();
    let cookie = response
        .headers()
        .get(header::SET_COOKIE)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.split(';').next())
        .map(str::to_owned);
    let bytes = response.into_body().collect().await.unwrap().to_bytes();
    Reply {
        status,
        body: serde_json::from_slice(&bytes).unwrap_or(Value::Null),
        cookie,
    }
}

async fn login(s: &Server, user: &str, password: &str, code: Option<&str>) -> Reply {
    login_from(s, LOCAL, user, password, code).await
}

async fn login_from(
    s: &Server,
    peer: &str,
    user: &str,
    password: &str,
    code: Option<&str>,
) -> Reply {
    let mut body = json!({ "user": user, "password": password });
    if let Some(code) = code {
        body["code"] = json!(code);
    }
    request_from(
        s,
        peer,
        Method::POST,
        "/api/v1/auth/login",
        None,
        &[],
        Some(body),
    )
    .await
}

fn session_of(r: &Reply) -> Session {
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    Session {
        cookie: r.cookie.clone().expect("cookie"),
        csrf: r.body["data"]["csrf_token"].as_str().unwrap().to_owned(),
    }
}

async fn get(s: &Server, uri: &str, session: &Session) -> Reply {
    request(s, Method::GET, uri, Some(session), &[], None).await
}

async fn post(s: &Server, uri: &str, session: &Session, body: Value) -> Reply {
    request(s, Method::POST, uri, Some(session), &[], Some(body)).await
}

fn now_step() -> u64 {
    totp::step_of(
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_secs(),
    )
}

/// The session after an own credential change answered `r`: the server rotated it (new
/// cookie, new CSRF token from `GET /auth/me`) and the old cookie no longer works.
async fn renewed(s: &Server, old: &Session, r: &Reply) -> Session {
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    let cookie = r.cookie.clone().expect("a new session cookie");
    assert_ne!(cookie, old.cookie);
    let probe = Session {
        cookie,
        csrf: String::new(),
    };
    let me = get(s, "/api/v1/auth/me", &probe).await;
    assert_eq!(me.status, StatusCode::OK, "{}", me.body);
    let csrf = me.body["data"]["csrf_token"].as_str().unwrap().to_owned();
    assert_ne!(csrf, old.csrf);
    assert_eq!(
        get(s, "/api/v1/auth/me", old).await.status,
        StatusCode::UNAUTHORIZED
    );
    Session {
        cookie: probe.cookie,
        csrf,
    }
}

/// Sets up two-factor authentication for a session (which is rotated); the secret and the
/// recovery codes.
async fn enrol(s: &Server, session: &mut Session) -> (Vec<u8>, Vec<String>, u64) {
    let r = post(s, "/api/v1/auth/2fa/setup", session, json!({})).await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    let secret = r.body["data"]["secret"].as_str().unwrap().to_owned();
    let uri = r.body["data"]["otpauth_uri"].as_str().unwrap();
    assert!(uri.starts_with("otpauth://totp/gammity:"), "{uri}");
    assert!(uri.contains(&format!("secret={secret}")), "{uri}");
    assert!(
        r.body["data"]["qr_svg"]
            .as_str()
            .is_some_and(|svg| svg.contains("<svg"))
    );
    let key = base32::decode(&secret).unwrap();
    assert_eq!(key.len(), 20);
    // A wrong code does not confirm.
    let r = post(
        s,
        "/api/v1/auth/2fa/confirm",
        session,
        json!({ "code": "000000" }),
    )
    .await;
    if r.status != StatusCode::OK {
        assert_eq!(r.body["error"]["code"], "invalid_code", "{}", r.body);
    }
    let step = now_step();
    let r = post(
        s,
        "/api/v1/auth/2fa/confirm",
        session,
        json!({ "code": totp::code_at(&key, step) }),
    )
    .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    *session = renewed(s, session, &r).await;
    let codes: Vec<String> = r.body["data"]["recovery_codes"]
        .as_array()
        .unwrap()
        .iter()
        .map(|c| c.as_str().unwrap().to_owned())
        .collect();
    assert_eq!(codes.len(), 10);
    (key, codes, step)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_flagged_session_may_only_change_its_password() {
    let s = Server::start("fs-flag", &config(&json!({ "login_rate_limit": 20 }))).await;
    // The default password only counts from local networks.
    for peer in ["192.0.2.7", "2001:db8::7"] {
        let r = login_from(&s, peer, "admin", "gammity", None).await;
        assert_eq!(r.status, StatusCode::UNAUTHORIZED, "{peer}");
        assert_eq!(r.body["error"]["code"], "invalid_credentials", "{peer}");
    }
    for peer in [
        "127.0.0.1",
        "192.168.1.9",
        "172.20.0.1",
        "169.254.3.4",
        "fd00::5",
        "fe80::1",
    ] {
        let r = login_from(&s, peer, "admin", "gammity", None).await;
        assert_eq!(r.status, StatusCode::OK, "{peer}: {}", r.body);
    }
    // Who still has the default password is for admins and the account itself.
    let otto = login(&s, "otto", ANN_PASSWORD, None).await;
    assert_eq!(otto.body["data"]["default_password"], false);
    let ann = login(&s, "ann", ANN_PASSWORD, None).await;
    assert_eq!(ann.body["data"]["default_password"], true);
    let r = login(&s, "admin", "gammity", None).await;
    let mut admin = session_of(&r);
    assert_eq!(r.body["data"]["must_change_password"], true);
    assert_eq!(r.body["data"]["default_password"], true);

    // Everything but me, the password change and logout is refused.
    for uri in ["/api/v1/streams", "/api/v1/config", "/api/v1/users"] {
        let r = get(&s, uri, &admin).await;
        assert_eq!(r.status, StatusCode::FORBIDDEN, "{uri}: {}", r.body);
        assert_eq!(r.body["error"]["code"], "password_change_required");
    }
    let r = post(&s, "/api/v1/auth/2fa/setup", &admin, json!({})).await;
    assert_eq!(r.body["error"]["code"], "password_change_required");
    let r = get(&s, "/api/v1/auth/me", &admin).await;
    assert_eq!(r.status, StatusCode::OK);
    assert_eq!(r.body["data"]["must_change_password"], true);
    // The WebSocket is refused as well.
    let r = get(&s, "/api/v1/ws", &admin).await;
    assert_eq!(r.status, StatusCode::FORBIDDEN);
    // API tokens are not affected.
    let bearer = format!("Bearer {TOKEN}");
    let r = request(
        &s,
        Method::GET,
        "/api/v1/streams",
        None,
        &[("authorization", &bearer)],
        None,
    )
    .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);

    // The password rules.
    for (new, code) in [
        ("short one", "weak_password"),
        ("gammity", "weak_password"),
        ("ADMIN", "weak_password"),
        ("  Gammity ", "weak_password"),
    ] {
        let r = post(
            &s,
            "/api/v1/auth/password",
            &admin,
            json!({ "current_password": "gammity", "new_password": new }),
        )
        .await;
        assert_eq!(r.status, StatusCode::BAD_REQUEST, "{new}: {}", r.body);
        assert_eq!(r.body["error"]["code"], code, "{new}");
    }
    let r = post(
        &s,
        "/api/v1/auth/password",
        &admin,
        json!({ "current_password": "wrong", "new_password": "a much better passphrase" }),
    )
    .await;
    assert_eq!(r.body["error"]["code"], "wrong_password");
    let r = post(
        &s,
        "/api/v1/auth/password",
        &admin,
        json!({ "current_password": "gammity", "new_password": "a much better passphrase" }),
    )
    .await;
    // The session went from pending to full: it was rotated (new cookie and CSRF token).
    admin = renewed(&s, &admin, &r).await;
    // A prune right after the change (as on a config reload) keeps it.
    s.api.auth().prune();

    // The flag is gone: the same session may use the dashboard now.
    let user = s.store.config().users[0].clone();
    assert!(!user.must_change_password);
    assert!(verifies(&user.password_hash, "a much better passphrase"));
    let r = get(&s, "/api/v1/streams", &admin).await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    let r = get(&s, "/api/v1/auth/me", &admin).await;
    assert_eq!(r.body["data"]["must_change_password"], false);
    assert_eq!(r.body["data"]["default_password"], false);
    // The same password again is refused (it equals the current one).
    let r = post(
        &s,
        "/api/v1/auth/password",
        &admin,
        json!({ "current_password": "a much better passphrase",
                "new_password": "a much better passphrase" }),
    )
    .await;
    assert_eq!(r.body["error"]["code"], "same_password", "{}", r.body);
    let users = get(&s, "/api/v1/users", &admin).await;
    assert_eq!(users.body["data"][0]["must_change_password"], false);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn totp_setup_login_replay_and_recovery_codes() {
    let s = Server::start("fs-totp", &config(&json!({ "login_rate_limit": 20 }))).await;
    let mut ann = session_of(&login(&s, "ann", ANN_PASSWORD, None).await);
    let (key, codes, step) = enrol(&s, &mut ann).await;
    let me = get(&s, "/api/v1/auth/me", &ann).await;
    assert_eq!(me.body["data"]["two_factor_enabled"], true);
    // Set up already: a second setup is refused.
    let r = post(&s, "/api/v1/auth/2fa/setup", &ann, json!({})).await;
    assert_eq!(r.body["error"]["code"], "two_factor_enabled");

    // The config keeps the secret and only hashes of the codes; views redact both.
    let stored = s.store.config().users[1].totp.clone().unwrap();
    assert_eq!(stored.secret.raw(), base32::encode(&key));
    assert_eq!(stored.recovery_codes.len(), 10);
    assert!(!stored.recovery_codes.contains(&codes[0]));
    let view = get(&s, "/api/v1/config", &ann).await;
    let totp_view = &view.body["data"]["config"]["users"][1]["totp"];
    assert_eq!(totp_view["secret"], "***", "{totp_view}");
    assert!(
        totp_view["recovery_codes"]
            .as_array()
            .unwrap()
            .iter()
            .all(|c| c == "***")
    );
    let users = get(&s, "/api/v1/users", &ann).await;
    assert_eq!(users.body["data"][1]["two_factor"], true);

    // Login: the password alone asks for the code (only once the password is right).
    let r = login(&s, "ann", ANN_PASSWORD, None).await;
    assert_eq!(r.status, StatusCode::UNAUTHORIZED);
    assert_eq!(r.body["error"]["code"], "two_factor_required");
    let r = login(&s, "ann", "wrong", None).await;
    assert_eq!(r.body["error"]["code"], "invalid_credentials");
    let r = login(&s, "ann", "wrong", Some(&totp::code_at(&key, step + 1))).await;
    assert_eq!(r.body["error"]["code"], "invalid_credentials");
    // The code that confirmed the setup was used: refused within its window.
    let r = login(&s, "ann", ANN_PASSWORD, Some(&totp::code_at(&key, step))).await;
    assert_eq!(r.body["error"]["code"], "invalid_code", "{}", r.body);
    // The next step's code (clock drift of one step) works once...
    let next = totp::code_at(&key, step + 1);
    let r = login(&s, "ann", ANN_PASSWORD, Some(&next)).await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    // ...and not twice.
    let r = login(&s, "ann", ANN_PASSWORD, Some(&next)).await;
    assert_eq!(r.body["error"]["code"], "invalid_code");
    let r = login(&s, "ann", ANN_PASSWORD, Some("123")).await;
    assert_eq!(r.body["error"]["code"], "invalid_code");

    // A recovery code works once (in any spelling) and is removed from the config.
    let spelled = codes[4].to_uppercase().replace('-', " ");
    let r = login(&s, "ann", ANN_PASSWORD, Some(&spelled)).await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    assert_eq!(
        s.store.config().users[1]
            .totp
            .as_ref()
            .unwrap()
            .recovery_codes
            .len(),
        9
    );
    let r = login(&s, "ann", ANN_PASSWORD, Some(&codes[4])).await;
    assert_eq!(r.body["error"]["code"], "invalid_code");
    let r = login(&s, "ann", ANN_PASSWORD, Some(&codes[5])).await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);

    // Turning it off needs the password and a code.
    let r = post(
        &s,
        "/api/v1/auth/2fa/disable",
        &ann,
        json!({ "password": "wrong", "code": codes[6] }),
    )
    .await;
    assert_eq!(r.body["error"]["code"], "wrong_password");
    let r = post(
        &s,
        "/api/v1/auth/2fa/disable",
        &ann,
        json!({ "password": ANN_PASSWORD, "code": "000000" }),
    )
    .await;
    assert_eq!(r.body["error"]["code"], "invalid_code", "{}", r.body);
    let r = post(
        &s,
        "/api/v1/auth/2fa/disable",
        &ann,
        json!({ "password": ANN_PASSWORD, "code": codes[6] }),
    )
    .await;
    ann = renewed(&s, &ann, &r).await;
    s.api.auth().prune();
    assert_eq!(
        get(&s, "/api/v1/streams", &ann).await.status,
        StatusCode::OK
    );
    assert!(s.store.config().users[1].totp.is_none());
    let r = login(&s, "ann", ANN_PASSWORD, None).await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn wrong_codes_count_towards_the_login_rate_limit() {
    let s = Server::start("fs-rate", &config(&json!({}))).await;
    let mut ann = session_of(&login(&s, "ann", ANN_PASSWORD, None).await);
    let (_key, _codes, _) = enrol(&s, &mut ann).await;
    // A missing code is no failed attempt.
    for _ in 0..5 {
        let r = login(&s, "ann", ANN_PASSWORD, None).await;
        assert_eq!(r.body["error"]["code"], "two_factor_required");
    }
    // Wrong codes are: three of them (login_rate_limit) block the address.
    for _ in 0..3 {
        let r = login(&s, "ann", ANN_PASSWORD, Some("000000")).await;
        assert_eq!(r.status, StatusCode::UNAUTHORIZED, "{}", r.body);
    }
    let r = login(&s, "ann", ANN_PASSWORD, Some("000000")).await;
    assert_eq!(r.status, StatusCode::TOO_MANY_REQUESTS, "{}", r.body);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn require_2fa_forces_the_setup_and_admins_can_reset_it() {
    let s = Server::start("fs-require", &config(&json!({ "require_2fa": "admins" }))).await;
    // An admin without 2FA can only set it up.
    let r = login(&s, "ann", ANN_PASSWORD, None).await;
    let mut ann = session_of(&r);
    assert_eq!(r.body["data"]["two_factor_setup_required"], true);
    let r = get(&s, "/api/v1/streams", &ann).await;
    assert_eq!(r.status, StatusCode::FORBIDDEN);
    assert_eq!(r.body["error"]["code"], "two_factor_setup_required");
    // The operator is not concerned by "admins".
    let otto = session_of(&login(&s, "otto", ANN_PASSWORD, None).await);
    assert_eq!(
        get(&s, "/api/v1/streams", &otto).await.status,
        StatusCode::OK
    );
    let (_key, _codes, _) = enrol(&s, &mut ann).await;
    assert_eq!(
        get(&s, "/api/v1/streams", &ann).await.status,
        StatusCode::OK
    );
    // Required: turning it off is refused.
    let r = post(
        &s,
        "/api/v1/auth/2fa/disable",
        &ann,
        json!({ "password": ANN_PASSWORD, "code": "000000" }),
    )
    .await;
    assert_eq!(r.status, StatusCode::CONFLICT);
    assert_eq!(r.body["error"]["code"], "two_factor_required");

    // An admin resets the second factor of another user (with the revision).
    let revision = s.revision();
    let bearer = format!("Bearer {TOKEN}");
    let r = request(
        &s,
        Method::POST,
        "/api/v1/users/ann/2fa/reset",
        None,
        &[("authorization", &bearer), ("if-match", &revision)],
        None,
    )
    .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    assert!(s.store.config().users[1].totp.is_none());
    // The second factor changed: the open session of ann has ended.
    let r = get(&s, "/api/v1/streams", &ann).await;
    assert_eq!(r.status, StatusCode::UNAUTHORIZED, "{}", r.body);
    // An operator may not reset anybody.
    let r = request(
        &s,
        Method::POST,
        "/api/v1/users/ann/2fa/reset",
        Some(&otto),
        &[("if-match", &s.revision())],
        None,
    )
    .await;
    assert_eq!(r.status, StatusCode::FORBIDDEN);

    // "all" concerns the operator too.
    let mut text: Value = serde_json::from_str(&std::fs::read_to_string(&s.path).unwrap()).unwrap();
    text["auth"]["require_2fa"] = json!("all");
    s.write_config(&text.to_string());
    let otto_pending = async || {
        get(&s, "/api/v1/streams", &otto).await.body["error"]["code"] == "two_factor_setup_required"
    };
    let deadline = Instant::now() + Duration::from_secs(10);
    while !otto_pending().await {
        assert!(Instant::now() < deadline, "require_2fa all not applied");
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

// ---- the binary ----------------------------------------------------------------------

fn temp_dir(tag: &str) -> std::path::PathBuf {
    let dir = std::env::temp_dir().join(format!("gammity-fs-{tag}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

fn free_port() -> u16 {
    std::net::TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port()
}

/// Runs `gammity run` on `config` until its health check answers, then stops it; the log.
fn run_once(config: &std::path::Path, port: u16, extra: &[&str]) -> String {
    let log = config.with_extension("log");
    let file = std::fs::File::create(&log).unwrap();
    let mut child = Command::new(env!("CARGO_BIN_EXE_gammity"))
        .args(["run", "-c"])
        .arg(config)
        .args(extra)
        .env("NO_COLOR", "1")
        .stdin(Stdio::null())
        .stdout(file.try_clone().unwrap())
        .stderr(file)
        .spawn()
        .unwrap();
    let deadline = Instant::now() + Duration::from_secs(30);
    loop {
        let up = std::net::TcpStream::connect(("127.0.0.1", port)).is_ok_and(|mut s| {
            use std::io::{Read, Write};
            let _ = s.write_all(b"GET /api/v1/health HTTP/1.0\r\nHost: localhost\r\n\r\n");
            let mut text = String::new();
            let _ = s.read_to_string(&mut text);
            text.starts_with("HTTP/1.1 200") || text.starts_with("HTTP/1.0 200")
        });
        if up {
            break;
        }
        assert!(Instant::now() < deadline, "gammity did not start");
        std::thread::sleep(Duration::from_millis(50));
    }
    let _ = child.kill();
    let _ = child.wait();
    std::fs::read_to_string(log).unwrap_or_default()
}

fn minimal(port: u16) -> String {
    json!({
        "version": 1,
        "http": { "listeners": [{ "bind": format!("127.0.0.1:{port}") }] },
    })
    .to_string()
}

#[test]
fn the_first_start_writes_the_default_account_and_warns_until_it_is_changed() {
    let dir = temp_dir("first");
    let port = free_port();
    let path = dir.join("gammity.json");
    std::fs::write(&path, minimal(port)).unwrap();
    let log = run_once(&path, port, &[]);
    assert!(log.contains("created the account 'admin'"), "{log}");
    let file: Value = serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
    let users = file["users"].as_array().unwrap();
    assert_eq!(users.len(), 1, "{file}");
    assert_eq!(users[0]["name"], "admin");
    assert_eq!(users[0]["role"], "admin");
    assert_eq!(users[0]["must_change_password"], true);
    let hash = users[0]["password_hash"].as_str().unwrap();
    assert!(hash.starts_with("$argon2id$"), "{hash}");
    assert!(verifies(hash, "gammity"));

    // Every later start warns while the default password is in use, and writes nothing.
    let before = std::fs::read_to_string(&path).unwrap();
    let log = run_once(&path, port, &[]);
    assert!(log.contains("still has the default password"), "{log}");
    assert!(!log.contains("created the account"), "{log}");
    assert_eq!(std::fs::read_to_string(&path).unwrap(), before);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn a_read_only_config_gets_no_default_account() {
    let dir = temp_dir("readonly");
    let port = free_port();
    let path = dir.join("gammity.json");
    std::fs::write(&path, minimal(port)).unwrap();
    let before = std::fs::read_to_string(&path).unwrap();
    let log = run_once(&path, port, &["--read-only-config"]);
    assert!(log.contains("configuration is read-only"), "{log}");
    assert_eq!(std::fs::read_to_string(&path).unwrap(), before);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn the_cli_resets_a_password_and_two_factor_authentication() {
    let dir = temp_dir("cli");
    let path = dir.join("gammity.json");
    let mut text: Value = serde_json::from_str(&config(&json!({}))).unwrap();
    text["users"][1]["totp"] = json!({
        "secret": base32::encode(&[7u8; 20]),
        "recovery_codes": [gammity_api::auth::crypto::sha256_hex(b"abcd")],
    });
    std::fs::write(&path, text.to_string()).unwrap();

    let out = Command::new(env!("CARGO_BIN_EXE_gammity"))
        .args(["user", "reset-password", "ann", "-c"])
        .arg(&path)
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let stdout = String::from_utf8_lossy(&out.stdout);
    let password = stdout
        .lines()
        .find_map(|l| l.strip_prefix("New password of 'ann': "))
        .unwrap()
        .trim()
        .to_owned();
    let file: Value = serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
    assert_eq!(file["users"][1]["must_change_password"], true);
    assert!(verifies(
        file["users"][1]["password_hash"].as_str().unwrap(),
        &password
    ));

    let out = Command::new(env!("CARGO_BIN_EXE_gammity"))
        .args(["user", "reset-2fa", "ann", "-c"])
        .arg(&path)
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let file: Value = serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
    assert!(file["users"][1].get("totp").is_none(), "{file}");

    let out = Command::new(env!("CARGO_BIN_EXE_gammity"))
        .args(["user", "reset-password", "nobody", "-c"])
        .arg(&path)
        .output()
        .unwrap();
    assert!(!out.status.success());
    assert!(String::from_utf8_lossy(&out.stderr).contains("does not exist"));
    let _ = std::fs::remove_dir_all(&dir);
}

// ---- sessions end when the credentials change ------------------------------------------

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn other_sessions_end_when_the_credentials_change() {
    let s = Server::start(
        "fs-fingerprint",
        &config(&json!({ "login_rate_limit": 50 })),
    )
    .await;
    // Two logins with the default password: the second one (an attacker) keeps its pending
    // cookie while the owner sets a new password in the first.
    let mut owner = session_of(&login(&s, "admin", "gammity", None).await);
    let attacker = session_of(&login(&s, "admin", "gammity", None).await);
    let r = post(
        &s,
        "/api/v1/auth/password",
        &owner,
        json!({ "current_password": "gammity", "new_password": "the owner's own passphrase" }),
    )
    .await;
    owner = renewed(&s, &owner, &r).await;
    s.api.auth().prune();
    assert_eq!(
        get(&s, "/api/v1/streams", &owner).await.status,
        StatusCode::OK
    );
    let r = get(&s, "/api/v1/streams", &attacker).await;
    assert_eq!(r.status, StatusCode::UNAUTHORIZED, "{}", r.body);
    assert_eq!(
        get(&s, "/api/v1/auth/me", &attacker).await.status,
        StatusCode::UNAUTHORIZED
    );

    // A reset of the password by the CLI (an edit of the file) ends the owner's session too.
    let out = Command::new(env!("CARGO_BIN_EXE_gammity"))
        .args(["user", "reset-password", "admin", "-c"])
        .arg(&s.path)
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let deadline = Instant::now() + Duration::from_secs(10);
    while get(&s, "/api/v1/streams", &owner).await.status != StatusCode::UNAUTHORIZED {
        assert!(Instant::now() < deadline, "the session outlived the reset");
        tokio::time::sleep(Duration::from_millis(100)).await;
    }

    // 2FA: confirming it in one session ends the other, and so does an admin reset.
    let mut first = session_of(&login(&s, "ann", ANN_PASSWORD, None).await);
    let second = session_of(&login(&s, "ann", ANN_PASSWORD, None).await);
    let (_key, codes, _) = enrol(&s, &mut first).await;
    assert_eq!(
        get(&s, "/api/v1/streams", &first).await.status,
        StatusCode::OK
    );
    assert_eq!(
        get(&s, "/api/v1/streams", &second).await.status,
        StatusCode::UNAUTHORIZED
    );
    // Using a recovery code does not end other sessions.
    let third = session_of(&login(&s, "ann", ANN_PASSWORD, Some(&codes[0])).await);
    assert_eq!(
        get(&s, "/api/v1/streams", &first).await.status,
        StatusCode::OK
    );
    let bearer = format!("Bearer {TOKEN}");
    let r = request(
        &s,
        Method::POST,
        "/api/v1/users/ann/2fa/reset",
        None,
        &[("authorization", &bearer), ("if-match", &s.revision())],
        None,
    )
    .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    for session in [&first, &third] {
        assert_eq!(
            get(&s, "/api/v1/streams", session).await.status,
            StatusCode::UNAUTHORIZED
        );
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn wrong_codes_from_rotating_addresses_lock_the_account_for_a_while() {
    let s = Server::start("fs-rotate", &config(&json!({}))).await;
    let mut ann = session_of(&login(&s, "ann", ANN_PASSWORD, None).await);
    let (key, _codes, step) = enrol(&s, &mut ann).await;
    // Ten wrong codes, each from another address (the per-address limit is 3).
    for i in 0..10 {
        let peer = format!("10.1.{i}.1");
        let r = login_from(&s, &peer, "ann", ANN_PASSWORD, Some("000000")).await;
        assert_eq!(r.body["error"]["code"], "invalid_code", "{i}: {}", r.body);
    }
    // Now even the right code from a fresh address is refused for a while, answered like a
    // wrong password (no hint that the password was right).
    let r = login_from(
        &s,
        "10.2.0.1",
        "ann",
        ANN_PASSWORD,
        Some(&totp::code_at(&key, step + 1)),
    )
    .await;
    assert_eq!(r.status, StatusCode::UNAUTHORIZED, "{}", r.body);
    assert_eq!(r.body["error"]["code"], "invalid_credentials");
    let r = login_from(&s, "10.2.0.2", "ann", "wrong", None).await;
    assert_eq!(r.body["error"]["code"], "invalid_credentials");
    // Turning 2FA off counts as locked too.
    let r = post(
        &s,
        "/api/v1/auth/2fa/disable",
        &ann,
        json!({ "password": ANN_PASSWORD, "code": totp::code_at(&key, step + 1) }),
    )
    .await;
    assert_eq!(r.body["error"]["code"], "invalid_code", "{}", r.body);
    let bearer = format!("Bearer {TOKEN}");
    let audit = request(
        &s,
        Method::GET,
        "/api/v1/audit?action=auth.2fa_locked",
        None,
        &[("authorization", &bearer)],
        None,
    )
    .await;
    assert!(
        audit.body.to_string().contains("auth.2fa_locked"),
        "{}",
        audit.body
    );

    // Password checks inside a session are limited too (per user and address).
    // (the wrong code above was the first of three attempts)
    for _ in 0..2 {
        let r = post(
            &s,
            "/api/v1/auth/password",
            &ann,
            json!({ "current_password": "wrong", "new_password": "something long enough" }),
        )
        .await;
        assert_eq!(r.body["error"]["code"], "wrong_password");
    }
    let r = post(
        &s,
        "/api/v1/auth/password",
        &ann,
        json!({ "current_password": ANN_PASSWORD, "new_password": "something long enough" }),
    )
    .await;
    assert_eq!(r.status, StatusCode::TOO_MANY_REQUESTS, "{}", r.body);
}

async fn playlist_text(s: &Server, session: &Session) -> String {
    let mut req = Request::builder()
        .uri("/playlist.m3u")
        .header(header::COOKIE, &session.cookie)
        .body(Body::empty())
        .unwrap();
    req.extensions_mut()
        .insert(ConnectInfo("10.0.0.7:50000".parse::<SocketAddr>().unwrap()));
    let resp = s.app.clone().oneshot(req).await.unwrap();
    let bytes = resp.into_body().collect().await.unwrap().to_bytes();
    String::from_utf8_lossy(&bytes).into_owned()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn play_routes_and_the_playlist_treat_a_pending_session_as_anonymous() {
    let mut text: Value = serde_json::from_str(&config(&json!({}))).unwrap();
    text["http"] = json!({ "playlist": { "enabled": true } });
    text["streams"] = json!([{
        "id": "usr",
        "inputs": [{ "type": "file", "id": "f", "path": common::fixture("h264_aac_spts.ts") }],
        "play": { "require": "user" },
        "outputs": [{ "type": "http_ts", "id": "ts" }],
    }]);
    let s = Server::start("fs-play", &text.to_string()).await;
    let pending = session_of(&login(&s, "admin", "gammity", None).await);
    let full = session_of(&login(&s, "ann", ANN_PASSWORD, None).await);
    let r = request(&s, Method::HEAD, "/play/usr", Some(&pending), &[], None).await;
    assert_eq!(r.status, StatusCode::UNAUTHORIZED);
    let r = request(&s, Method::HEAD, "/play/usr", Some(&full), &[], None).await;
    assert_ne!(r.status, StatusCode::UNAUTHORIZED);
    assert!(!playlist_text(&s, &pending).await.contains("/play/usr"));
    assert!(playlist_text(&s, &full).await.contains("/play/usr"));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_recovery_code_works_once_even_in_parallel() {
    let s = Server::start("fs-parallel", &config(&json!({ "login_rate_limit": 20 }))).await;
    let mut ann = session_of(&login(&s, "ann", ANN_PASSWORD, None).await);
    let (_key, codes, _) = enrol(&s, &mut ann).await;
    let (a, b) = tokio::join!(
        login(&s, "ann", ANN_PASSWORD, Some(&codes[2])),
        login(&s, "ann", ANN_PASSWORD, Some(&codes[2])),
    );
    let ok = [&a, &b]
        .iter()
        .filter(|r| r.status == StatusCode::OK)
        .count();
    assert_eq!(ok, 1, "{} / {}", a.body, b.body);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn recovery_codes_need_a_writable_config() {
    let mut text: Value = serde_json::from_str(&config(&json!({}))).unwrap();
    text["settings"] = json!({ "config_writable": false });
    text["users"][1]["totp"] = json!({
        "secret": base32::encode(&[7u8; 20]),
        "recovery_codes": [totp::hash_recovery_code("abcd-efgh-ijkl-mnop")],
    });
    let s = Server::start("fs-ro-code", &text.to_string()).await;
    let r = login(&s, "ann", ANN_PASSWORD, Some("abcd-efgh-ijkl-mnop")).await;
    assert_eq!(r.status, StatusCode::FORBIDDEN, "{}", r.body);
    assert_eq!(r.body["error"]["code"], "config_read_only");
    // The code of the app still works.
    let code = totp::code_at(&[7u8; 20], now_step());
    let r = login(&s, "ann", ANN_PASSWORD, Some(&code)).await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn placeholders_cannot_move_a_second_factor_to_another_user() {
    let mut text: Value = serde_json::from_str(&config(&json!({}))).unwrap();
    text["users"][1]["totp"] = json!({
        "secret": base32::encode(&[7u8; 20]),
        "recovery_codes": [totp::hash_recovery_code("abcd-efgh-ijkl-mnop")],
    });
    let s = Server::start("fs-placeholder", &text.to_string()).await;
    let bearer = format!("Bearer {TOKEN}");
    let view = request(
        &s,
        Method::GET,
        "/api/v1/config",
        None,
        &[("authorization", &bearer)],
        None,
    )
    .await;
    let mut config = view.body["data"]["config"].clone();
    assert_eq!(config["users"][1]["totp"]["secret"], "***");
    // otto gets the redacted second factor of ann.
    config["users"][2]["totp"] = json!({ "secret": "***", "recovery_codes": ["***"] });
    let revision = s.revision();
    let r = request(
        &s,
        Method::PUT,
        "/api/v1/config",
        None,
        &[("authorization", &bearer), ("if-match", &revision)],
        Some(json!({ "config": config })),
    )
    .await;
    assert_eq!(r.status, StatusCode::UNPROCESSABLE_ENTITY, "{}", r.body);
    let paths = r.body["error"]["details"].to_string();
    assert!(paths.contains("users[2].totp.secret"), "{paths}");
    assert!(s.store.config().users[2].totp.is_none());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_restore_keeps_the_current_second_factors() {
    let s = Server::start("fs-restore", &config(&json!({}))).await;
    let start = s.revision();
    let mut ann = session_of(&login(&s, "ann", ANN_PASSWORD, None).await);
    let (_key, _codes, _) = enrol(&s, &mut ann).await;
    let before = s.store.config().users[1].totp.clone();
    assert!(before.is_some());
    // ann changes her password, otto is deleted.
    let r = post(
        &s,
        "/api/v1/auth/password",
        &ann,
        json!({ "current_password": ANN_PASSWORD, "new_password": "ann's newer passphrase" }),
    )
    .await;
    let ann = renewed(&s, &ann, &r).await;
    let bearer = format!("Bearer {TOKEN}");
    let r = request(
        &s,
        Method::DELETE,
        "/api/v1/users/otto",
        None,
        &[("authorization", &bearer), ("if-match", &s.revision())],
        None,
    )
    .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    let hash_before = s.store.config().users[1].password_hash.clone();
    let r = request(
        &s,
        Method::POST,
        &format!("/api/v1/config/history/{start}/restore"),
        None,
        &[("authorization", &bearer), ("if-match", &s.revision())],
        None,
    )
    .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    // The version had no 2FA for ann; the restore did not take it away (nor would it bring
    // back used recovery codes).
    let config = s.store.config();
    assert_eq!(config.users[1].totp, before);
    // Nor the old password: ann keeps the current one and stays logged in.
    assert_eq!(config.users[1].password_hash, hash_before);
    assert!(!config.users[1].must_change_password);
    assert_eq!(
        get(&s, "/api/v1/streams", &ann).await.status,
        StatusCode::OK
    );
    // otto comes back with his stored password, which he must change at the next login.
    let otto = config.users.iter().find(|u| u.name == "otto").unwrap();
    assert!(otto.must_change_password);
    assert!(otto.totp.is_none());
}
