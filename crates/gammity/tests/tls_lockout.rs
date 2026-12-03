//! TLS certificate upload, lock-out protection of listener changes and Let's Encrypt with
//! certbot (docs/tls.md): the upload API (admins only, audited, files 0600, the listener set),
//! a changed listener with unusable TLS keeps the old one running, a config reload with a
//! mismatched key is refused, the confirm-or-rollback window of the dashboard's own listener,
//! and `gammity tls letsencrypt` / `deploy-hook` with a fake certbot.

#![allow(clippy::unwrap_used, clippy::expect_used)]

mod common;

use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Duration;

use axum::body::Body;
use axum::extract::ConnectInfo;
use axum::http::{Method, Request, StatusCode, header};
use common::{Reply, Server};
use gammity::engine::Engine;
use gammity::http::Listeners;
use gammity_api::{ApiState, LogBuffer, PlayState};
use gammity_config::model::{Listener, ListenerRole, Tls};
use gammity_config::{ConfigStore, ReloadOutcome};
use gammity_core::TaskTracker;
use http_body_util::BodyExt;
use serde_json::{Value, json};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tower::ServiceExt;

/// A certificate for `name` with its key, as PEM.
fn pair(name: &str) -> (String, String) {
    let key = rcgen::KeyPair::generate().unwrap();
    let mut params = rcgen::CertificateParams::new(vec![name.to_owned()]).unwrap();
    params.distinguished_name = rcgen::DistinguishedName::new();
    params
        .distinguished_name
        .push(rcgen::DnType::CommonName, name);
    let cert = params.self_signed(&key).unwrap();
    (cert.pem(), key.serialize_pem())
}

fn b64(data: &[u8]) -> String {
    data_encoding::BASE64.encode(data)
}

fn free_port() -> u16 {
    let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    l.local_addr().unwrap().port()
}

fn tokens() -> (String, String, String, String) {
    let (admin, admin_hash) = gammity_api::auth::new_api_token().unwrap();
    let (operator, operator_hash) = gammity_api::auth::new_api_token().unwrap();
    (admin, admin_hash, operator, operator_hash)
}

async fn call(
    app: &axum::Router,
    token: &str,
    method: Method,
    uri: &str,
    body: Option<Value>,
) -> Reply {
    let mut builder = Request::builder()
        .method(method)
        .uri(uri)
        .header(header::AUTHORIZATION, format!("Bearer {token}"));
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
    let response = app.clone().oneshot(request).await.unwrap();
    let status = response.status();
    let headers = response.headers().clone();
    let bytes = response.into_body().collect().await.unwrap().to_bytes();
    Reply {
        status,
        headers,
        text: String::from_utf8_lossy(&bytes).into_owned(),
    }
}

fn config_text(admin_hash: &str, operator_hash: &str, listeners: &Value) -> String {
    json!({
        "version": 1,
        "http": { "listeners": listeners },
        "users": [{ "name": "ann", "role": "admin", "password_hash": common::test_auth::USER_HASH }],
        "api_tokens": [
            { "name": "root", "role": "admin", "token_hash": admin_hash },
            { "name": "ops", "role": "operator", "token_hash": operator_hash },
        ],
    })
    .to_string()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_upload_is_for_admins_audited_private_and_points_the_listener_at_it() {
    let (admin, admin_hash, operator, operator_hash) = tokens();
    let text = config_text(
        &admin_hash,
        &operator_hash,
        &json!([{ "bind": "127.0.0.1:18443" }, { "bind": "127.0.0.1:18080" }]),
    );
    let s = Server::start("tls-upload", &text).await;
    s.store
        .set_extra_check(gammity_api::listener_check::extra_check());
    let (cert, key) = pair("tv.example.com");
    let body = json!({
        "listener": "127.0.0.1:18443",
        "files": [
            { "name": "privkey.pem", "data": b64(key.as_bytes()) },
            { "name": "cert.pem", "data": b64(cert.as_bytes()) },
        ],
        "hosts": ["tv.example.com"],
    });

    // Operators may neither look nor upload.
    let r = call(
        &s.app,
        &operator,
        Method::POST,
        "/api/v1/tls/upload",
        Some(body.clone()),
    )
    .await;
    assert_eq!(r.status, StatusCode::FORBIDDEN, "{}", r.text);
    let r = call(&s.app, &operator, Method::GET, "/api/v1/tls", None).await;
    assert_eq!(r.status, StatusCode::FORBIDDEN, "{}", r.text);

    // Inspect stores nothing.
    let r = call(
        &s.app,
        &admin,
        Method::POST,
        "/api/v1/tls/inspect",
        Some(body.clone()),
    )
    .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text);
    let a = &r.json()["data"]["analysis"];
    assert_eq!(a["errors"], json!([]), "{a}");
    assert_eq!(a["chain"][0]["names"], json!(["tv.example.com"]));
    let tls_dir = s.dir.join("data/tls/tv.example.com");
    assert!(!tls_dir.exists());

    // A key of another certificate is refused with the reason, nothing written.
    let (_, other_key) = pair("other.example.com");
    let bad = json!({
        "listener": "127.0.0.1:18443",
        "files": [
            { "name": "cert.pem", "data": b64(cert.as_bytes()) },
            { "name": "key.pem", "data": b64(other_key.as_bytes()) },
        ],
    });
    let r = call(
        &s.app,
        &admin,
        Method::POST,
        "/api/v1/tls/upload",
        Some(bad),
    )
    .await;
    assert_eq!(r.status, StatusCode::UNPROCESSABLE_ENTITY, "{}", r.text);
    assert!(r.text.contains("does not belong"), "{}", r.text);
    assert!(!tls_dir.exists());

    let r = call(
        &s.app,
        &admin,
        Method::POST,
        "/api/v1/tls/upload",
        Some(body),
    )
    .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text);
    let reply = r.json();
    let cert_path = tls_dir.join("fullchain.pem");
    let key_path = tls_dir.join("privkey.pem");
    assert_eq!(reply["data"]["cert"], cert_path.display().to_string());
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        for p in [&cert_path, &key_path] {
            assert_eq!(
                std::fs::metadata(p).unwrap().permissions().mode() & 0o777,
                0o600
            );
        }
    }
    let config = s.store.config();
    assert_eq!(
        config.http.listeners[0].tls,
        Some(Tls {
            cert: cert_path.display().to_string(),
            key: key_path.display().to_string(),
            acme: None,
        })
    );
    assert!(config.http.listeners[1].tls.is_none());

    // The status shows it.
    let r = call(&s.app, &admin, Method::GET, "/api/v1/tls", None).await;
    let o = r.json();
    let l = &o["data"]["listeners"][0];
    assert_eq!(l["bind"], "127.0.0.1:18443");
    assert_eq!(l["source"], "uploaded");
    assert_eq!(l["chain"][0]["names"], json!(["tv.example.com"]));
    assert_eq!(o["data"]["expiry_days"], 14);

    // One audit record, with the fingerprint, never the key.
    s.api.audit().flush().await;
    let r = call(&s.app, &admin, Method::GET, "/api/v1/audit?limit=100", None).await;
    let records = r.json()["data"]["records"].as_array().unwrap().clone();
    let uploads: Vec<&Value> = records
        .iter()
        .filter(|r| r["action"] == "tls.upload")
        .collect();
    assert_eq!(uploads.len(), 1, "{records:?}");
    assert_eq!(uploads[0]["target"], "127.0.0.1:18443");
    assert!(uploads[0]["detail"]["fingerprint_sha256"].is_string());
    assert!(!r.text.contains("PRIVATE KEY"));
}

/// The router of `s` as seen through listener `l` (what `gammity run` gives each listener).
fn through(s: &Server, l: &Listener) -> axum::Router {
    gammity_api::listener_guard::with_serving_listener(s.app.clone(), l.clone())
}

fn plain(bind: &str) -> Listener {
    Listener {
        bind: bind.parse().unwrap(),
        roles: vec![ListenerRole::Api, ListenerRole::Ui, ListenerRole::Play],
        tls: None,
    }
}

async fn put_listeners(app: &axum::Router, s: &Server, token: &str, listeners: Value) -> Reply {
    let mut config: Value = serde_json::to_value(&*s.store.config()).unwrap();
    config["http"]["listeners"] = listeners;
    let mut builder = Request::builder()
        .method(Method::PUT)
        .uri("/api/v1/config")
        .header(header::AUTHORIZATION, format!("Bearer {token}"))
        .header(header::CONTENT_TYPE, "application/json")
        .header(header::IF_MATCH, s.revision());
    builder = builder.header("x-test", "1");
    let mut request = builder.body(Body::from(config.to_string())).unwrap();
    request.extensions_mut().insert(ConnectInfo(
        "192.0.2.10:50000".parse::<SocketAddr>().unwrap(),
    ));
    let response = app.clone().oneshot(request).await.unwrap();
    let status = response.status();
    let headers = response.headers().clone();
    let bytes = response.into_body().collect().await.unwrap().to_bytes();
    Reply {
        status,
        headers,
        text: String::from_utf8_lossy(&bytes).into_owned(),
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_unconfirmed_change_of_the_own_listener_is_rolled_back_by_the_server() {
    let (admin, admin_hash, _, operator_hash) = tokens();
    let text = config_text(
        &admin_hash,
        &operator_hash,
        &json!([{ "bind": "127.0.0.1:18100" }]),
    );
    let s = Server::start("tls-rollback", &text).await;
    s.api
        .listener_guard()
        .set_window(Duration::from_millis(600));
    let mut events = s.api.runtime().events().subscribe();
    let old = plain("127.0.0.1:18100");

    // A change of another setting through this listener needs no confirmation.
    let r = put_listeners(
        &through(&s, &old),
        &s,
        &admin,
        json!([{ "bind": "127.0.0.1:18100" }]),
    )
    .await;
    assert!(r.json().get("listener_change").is_none(), "{}", r.text);

    let r = put_listeners(
        &through(&s, &old),
        &s,
        &admin,
        json!([{ "bind": "127.0.0.1:18101" }]),
    )
    .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text);
    let change = r.json()["listener_change"].clone();
    assert!(change["token"].is_string(), "{}", r.text);
    assert_eq!(change["from"], "127.0.0.1:18100");
    assert_eq!(change["listeners"][0]["bind"], "127.0.0.1:18101");
    assert_eq!(change["confirmable_here"], false);
    assert_eq!(s.store.config().http.listeners[0].bind.port(), 18101);

    // Nobody confirms (the browser went away): the server restores the old listener.
    let mut restored = false;
    for _ in 0..50 {
        tokio::time::sleep(Duration::from_millis(100)).await;
        if s.store.config().http.listeners[0].bind.port() == 18100 {
            restored = true;
            break;
        }
    }
    assert!(restored, "the previous listener is restored");
    let alert = tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            match events.recv().await {
                Ok(e) if e.kind == gammity_core::StreamEventKind::ListenerFailed => break e,
                Ok(_) => {}
                Err(e) => panic!("{e}"),
            }
        }
    })
    .await
    .expect("listener_failed is raised");
    assert!(alert.reason.contains("not confirmed"), "{}", alert.reason);
    s.api.audit().flush().await;
    let r = call(&s.app, &admin, Method::GET, "/api/v1/audit?limit=100", None).await;
    assert!(r.text.contains("config.listener_rollback"), "{}", r.text);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_change_confirmed_from_the_new_address_stays() {
    let (admin, admin_hash, _, operator_hash) = tokens();
    let text = config_text(
        &admin_hash,
        &operator_hash,
        &json!([{ "bind": "127.0.0.1:18200" }]),
    );
    let s = Server::start("tls-confirm", &text).await;
    s.api
        .listener_guard()
        .set_window(Duration::from_millis(800));
    let old = plain("127.0.0.1:18200");
    let new = plain("127.0.0.1:18201");
    let r = put_listeners(
        &through(&s, &old),
        &s,
        &admin,
        json!([{ "bind": "127.0.0.1:18201" }]),
    )
    .await;
    let token = r.json()["listener_change"]["token"]
        .as_str()
        .unwrap()
        .to_owned();

    // The new listener sees the change as confirmable; the old one cannot confirm it.
    let r = call(
        &through(&s, &new),
        &admin,
        Method::GET,
        "/api/v1/config/listeners/pending",
        None,
    )
    .await;
    assert_eq!(
        r.json()["data"]["pending"]["confirmable_here"],
        true,
        "{}",
        r.text
    );
    let r = call(
        &through(&s, &old),
        &admin,
        Method::POST,
        "/api/v1/config/listeners/confirm",
        Some(json!({ "token": token })),
    )
    .await;
    assert_eq!(r.status, StatusCode::CONFLICT, "{}", r.text);
    let r = call(
        &through(&s, &new),
        &admin,
        Method::POST,
        "/api/v1/config/listeners/confirm",
        Some(json!({ "token": "nope" })),
    )
    .await;
    assert_eq!(r.status, StatusCode::NOT_FOUND, "{}", r.text);
    let r = call(
        &through(&s, &new),
        &admin,
        Method::POST,
        "/api/v1/config/listeners/confirm",
        Some(json!({ "token": token })),
    )
    .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text);
    tokio::time::sleep(Duration::from_millis(1500)).await;
    assert_eq!(
        s.store.config().http.listeners[0].bind.port(),
        18201,
        "kept"
    );
    let r = call(
        &through(&s, &new),
        &admin,
        Method::GET,
        "/api/v1/config/listeners/pending",
        None,
    )
    .await;
    assert_eq!(r.json()["data"]["pending"], Value::Null);
}

/// Real listeners (as `gammity run` runs them) for `config`.
async fn listeners_for(dir: &Path, text: &str) -> (ConfigStore, Listeners, ApiState) {
    std::fs::create_dir_all(dir).unwrap();
    let path = dir.join("gammity.json");
    std::fs::write(&path, text).unwrap();
    let store = ConfigStore::open(&path).unwrap();
    store.set_extra_check(gammity_api::listener_check::extra_check());
    let mut engine = Engine::new(store.boot_settings(), TaskTracker::new());
    engine.apply(store.config()).await;
    let (api, _commands) = ApiState::new(
        engine.runtime().clone(),
        store.clone(),
        LogBuffer::new(10),
        tokio_util::sync::CancellationToken::new(),
    );
    let play = PlayState::new(engine.play().clone(), engine.view());
    let listeners = Listeners::new(play, Some(api.clone()));
    std::mem::forget(engine);
    (store, listeners, api)
}

async fn health(addr: SocketAddr) -> Option<String> {
    let mut s = tokio::net::TcpStream::connect(addr).await.ok()?;
    s.write_all(b"GET /api/v1/health HTTP/1.1\r\nHost: 127.0.0.1\r\nConnection: close\r\n\r\n")
        .await
        .ok()?;
    let mut text = String::new();
    let _ = s.read_to_string(&mut text).await;
    Some(text)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_changed_listener_with_a_mismatched_key_keeps_the_old_one_running() {
    let dir = std::env::temp_dir().join(format!("gammity-lockout-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let port = free_port();
    let bind = format!("127.0.0.1:{port}");
    let (store, mut listeners, api) = listeners_for(
        &dir,
        &format!(r#"{{ "version": 1, "http": {{ "listeners": [{{ "bind": "{bind}" }}] }} }}"#),
    )
    .await;
    let mut events = api.runtime().events().subscribe();
    let config = store.config();
    assert!(listeners.apply(&config.http.listeners, 0).await.is_empty());
    let addr: SocketAddr = bind.parse().unwrap();
    assert!(health(addr).await.unwrap().contains("200 OK"));

    // The dashboard's own listener gets TLS with the key of another certificate.
    let (cert, _) = pair("a.example.com");
    let (_, other_key) = pair("b.example.com");
    std::fs::write(dir.join("c.pem"), cert).unwrap();
    std::fs::write(dir.join("k.pem"), other_key).unwrap();
    let changed = vec![Listener {
        tls: Some(Tls {
            cert: dir.join("c.pem").display().to_string(),
            key: dir.join("k.pem").display().to_string(),
            acme: None,
        }),
        ..plain(&bind)
    }];
    let failed = listeners.apply(&changed, 0).await;
    assert_eq!(failed.len(), 1, "{failed:?}");
    assert!(failed[0].1.contains("TLS"), "{}", failed[0].1);
    assert_eq!(
        listeners.bound(),
        vec![addr],
        "the old listener keeps running"
    );
    assert!(listeners.running()[0].tls.is_none());
    assert!(
        health(addr).await.unwrap().contains("200 OK"),
        "still plain HTTP"
    );
    let e = events.try_recv().unwrap();
    assert_eq!(e.kind, gammity_core::StreamEventKind::ListenerFailed);
    assert!(e.reason.contains("keeps running"), "{}", e.reason);

    // An address that cannot be bound: the removed dashboard listener stays as well.
    let failed = listeners.apply(&[plain("192.0.2.1:18555")], 0).await;
    assert_eq!(failed.len(), 1, "{failed:?}");
    assert!(failed[0].1.contains("cannot bind"), "{}", failed[0].1);
    assert_eq!(listeners.bound(), vec![addr]);
    assert!(health(addr).await.unwrap().contains("200 OK"));

    // The config file gets the same mismatched pair: the reload is refused.
    let text = format!(
        r#"{{ "version": 1, "http": {{ "listeners": [{{ "bind": "{bind}", "tls": {{ "cert": "{}", "key": "{}" }} }}] }} }}"#,
        dir.join("c.pem").display(),
        dir.join("k.pem").display()
    );
    std::fs::write(store.path(), text).unwrap();
    match store.reload() {
        ReloadOutcome::Invalid(problems) => {
            assert!(problems[0].path.ends_with(".tls.key"), "{problems:?}");
            assert!(
                problems[0].message.contains("does not belong"),
                "{problems:?}"
            );
        }
        other => panic!("expected a refused reload, got {other:?}"),
    }
    assert!(
        store.config().http.listeners[0].tls.is_none(),
        "the old config runs"
    );
    listeners.shutdown().await;
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn gammity_check_refuses_a_listener_with_a_mismatched_key() {
    let dir = std::env::temp_dir().join(format!("gammity-check-tls-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let (cert, key) = pair("a.example.com");
    let (_, other) = pair("b.example.com");
    std::fs::write(dir.join("c.pem"), cert).unwrap();
    std::fs::write(dir.join("k.pem"), key).unwrap();
    std::fs::write(dir.join("other.pem"), other).unwrap();
    let write = |key: &str| {
        let path = dir.join("g.json");
        std::fs::write(
            &path,
            format!(
                r#"{{ "version": 1, "http": {{ "listeners": [{{ "bind": "127.0.0.1:8443", "tls": {{ "cert": "{}", "key": "{}" }} }}] }} }}"#,
                dir.join("c.pem").display(),
                dir.join(key).display()
            ),
        )
        .unwrap();
        Command::new(env!("CARGO_BIN_EXE_gammity"))
            .args(["check"])
            .arg(&path)
            .output()
            .unwrap()
    };
    let ok = write("k.pem");
    assert!(
        ok.status.success(),
        "{}",
        String::from_utf8_lossy(&ok.stderr)
    );
    let bad = write("other.pem");
    assert!(!bad.status.success());
    let err = String::from_utf8_lossy(&bad.stderr);
    assert!(err.contains("http.listeners[0].tls.key"), "{err}");
    assert!(err.contains("does not belong"), "{err}");
    let _ = std::fs::remove_dir_all(&dir);
}

/// A fake `certbot` that records its arguments and "issues" the certificate in `src`.
fn fake_certbot(bin: &Path) {
    std::fs::create_dir_all(bin).unwrap();
    let script = bin.join("certbot");
    std::fs::write(
        &script,
        "#!/bin/sh\nprintf '%s\\n' \"$@\" > \"$FAKE_ARGS\"\nmkdir -p \"$FAKE_LIVE/tv.example.com\"\n\
         cp \"$FAKE_SRC/fullchain.pem\" \"$FAKE_SRC/privkey.pem\" \"$FAKE_LIVE/tv.example.com/\"\n",
    )
    .unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();
    }
}

struct LeFixture {
    dir: PathBuf,
    config: PathBuf,
    bin: PathBuf,
    live: PathBuf,
    args: PathBuf,
    src: PathBuf,
}

fn le_fixture(tag: &str) -> LeFixture {
    let dir = std::env::temp_dir().join(format!("gammity-le-{tag}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let src = dir.join("src");
    std::fs::create_dir_all(&src).unwrap();
    let (cert, key) = pair("tv.example.com");
    std::fs::write(src.join("fullchain.pem"), cert).unwrap();
    std::fs::write(src.join("privkey.pem"), key).unwrap();
    let config = dir.join("gammity.json");
    let challenge = free_port();
    std::fs::write(
        &config,
        format!(
            r#"{{ "version": 1, "http": {{ "listeners": [
                {{ "bind": "127.0.0.1:{}" }},
                {{ "bind": "127.0.0.1:{challenge}", "roles": ["acme"] }} ] }} }}"#,
            free_port()
        ),
    )
    .unwrap();
    LeFixture {
        bin: dir.join("bin"),
        live: dir.join("live"),
        args: dir.join("args.txt"),
        config,
        src,
        dir,
    }
}

fn le_command(f: &LeFixture, path: &str) -> Command {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_gammity"));
    cmd.env("PATH", path)
        .env("FAKE_ARGS", &f.args)
        .env("FAKE_LIVE", &f.live)
        .env("FAKE_SRC", &f.src);
    cmd
}

#[test]
fn letsencrypt_runs_certbot_with_a_deploy_hook_and_points_the_listener_at_the_copy() {
    let f = le_fixture("ok");
    fake_certbot(&f.bin);
    let out = le_command(&f, &format!("{}:/usr/bin:/bin", f.bin.display()))
        .args(["tls", "letsencrypt", "-c"])
        .arg(&f.config)
        .args([
            "--domain",
            "tv.example.com",
            "--email",
            "ops@example.com",
            "--listener",
            "127.0.0.1:18443",
            "--staging",
            "--live-dir",
        ])
        .arg(&f.live)
        .output()
        .unwrap();
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(
        out.status.success(),
        "{stdout}\n{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let args: Vec<String> = std::fs::read_to_string(&f.args)
        .unwrap()
        .lines()
        .map(str::to_owned)
        .collect();
    let data = f.dir.join("data");
    let webroot = data.join("acme-webroot");
    let at = |flag: &str| args.iter().position(|a| a == flag).unwrap();
    assert_eq!(args[0], "certonly");
    assert!(args.contains(&"--non-interactive".to_owned()));
    assert!(args.contains(&"--agree-tos".to_owned()));
    assert!(args.contains(&"--staging".to_owned()));
    assert_eq!(args[at("--email") + 1], "ops@example.com");
    assert_eq!(args[at("-d") + 1], "tv.example.com");
    assert_eq!(args[at("--cert-name") + 1], "tv.example.com");
    assert!(args.contains(&"--webroot".to_owned()));
    assert_eq!(PathBuf::from(&args[at("-w") + 1]), webroot);
    let hook = &args[at("--deploy-hook") + 1];
    assert!(hook.contains(" tls deploy-hook -c "), "{hook}");
    assert!(hook.ends_with("--name tv.example.com"), "{hook}");
    assert!(webroot.join(".well-known/acme-challenge").is_dir());

    let copy = data.join("tls/tv.example.com");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        for name in ["fullchain.pem", "privkey.pem"] {
            let mode = std::fs::metadata(copy.join(name))
                .unwrap()
                .permissions()
                .mode()
                & 0o777;
            assert_eq!(mode, 0o600, "{name}");
        }
    }
    assert_eq!(
        std::fs::read_to_string(copy.join("source")).unwrap().trim(),
        "letsencrypt"
    );
    let config = gammity_config::load_file(&f.config).unwrap().config;
    let l = config
        .http
        .listeners
        .iter()
        .find(|l| l.bind.port() == 18443)
        .expect("the listener was added");
    let tls = l.tls.as_ref().unwrap();
    assert_eq!(PathBuf::from(&tls.cert), copy.join("fullchain.pem"));
    assert_eq!(PathBuf::from(&tls.key), copy.join("privkey.pem"));

    // A renewal: certbot calls the deploy hook with RENEWED_LINEAGE.
    let (cert2, key2) = pair("tv.example.com");
    let lineage = f.live.join("tv.example.com");
    std::fs::write(lineage.join("fullchain.pem"), &cert2).unwrap();
    std::fs::write(lineage.join("privkey.pem"), &key2).unwrap();
    let out = le_command(&f, "/usr/bin:/bin")
        .env("RENEWED_LINEAGE", &lineage)
        .args(["tls", "deploy-hook", "-c"])
        .arg(&f.config)
        .args(["--name", "tv.example.com"])
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert_eq!(
        std::fs::read_to_string(copy.join("fullchain.pem")).unwrap(),
        cert2
    );
    let _ = std::fs::remove_dir_all(&f.dir);
}

#[test]
fn letsencrypt_without_certbot_says_how_to_install_it() {
    let f = le_fixture("missing");
    std::fs::create_dir_all(&f.bin).unwrap();
    let out = le_command(&f, &f.bin.display().to_string())
        .args(["tls", "letsencrypt", "-c"])
        .arg(&f.config)
        .args(["--domain", "tv.example.com", "--email", "ops@example.com"])
        .output()
        .unwrap();
    assert!(!out.status.success());
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(err.contains("certbot is not installed"), "{err}");
    assert!(err.contains("apt install certbot"), "{err}");
    assert!(err.contains("snap install --classic certbot"), "{err}");
    let _ = std::fs::remove_dir_all(&f.dir);
}
