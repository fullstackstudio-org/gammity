//! The ACME client against a small in-process ACME server (RFC 8555 subset): directory,
//! nonces, account, order, authorization, HTTP-01 validation (the mock fetches the answer
//! from the challenge route like a CA would), finalize with the CSR, certificate download.

use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::SystemTime;

use axum::Router;
use axum::body::Bytes;
use axum::extract::{Path as UrlPath, State};
use axum::http::{StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use data_encoding::BASE64URL_NOPAD;
use serde_json::{Value, json};
use sha2::{Digest as _, Sha256};

use super::*;

#[derive(Default)]
struct Mock {
    base: String,
    /// Where the mock fetches the challenge answers (the challenge route of gammity).
    challenge_server: Option<SocketAddr>,
    thumbprint: String,
    accounts: u32,
    orders: u32,
    domains: Vec<String>,
    token: String,
    validated: Option<bool>,
    chain: Option<String>,
    rate_limit: bool,
    ca: Option<(rcgen::CertificateParams, rcgen::KeyPair, String)>,
}

type Shared = Arc<Mutex<Mock>>;

fn nonce() -> (header::HeaderName, String) {
    (
        header::HeaderName::from_static("replay-nonce"),
        format!("n{}", rand_tag()),
    )
}

fn rand_tag() -> u64 {
    let mut b = [0u8; 8];
    getrandom::fill(&mut b).unwrap();
    u64::from_le_bytes(b)
}

fn jws(body: &Bytes) -> (Value, Value) {
    let v: Value = serde_json::from_slice(body).unwrap();
    let decode = |s: &str| -> Value {
        if s.is_empty() {
            return Value::Null;
        }
        serde_json::from_slice(&BASE64URL_NOPAD.decode(s.as_bytes()).unwrap()).unwrap()
    };
    (
        decode(v["protected"].as_str().unwrap()),
        decode(v["payload"].as_str().unwrap_or("")),
    )
}

fn order_json(m: &Mock) -> Value {
    let status = match (m.validated, &m.chain) {
        (_, Some(_)) => "valid",
        (Some(true), None) => "ready",
        (Some(false), None) => "invalid",
        (None, None) => "pending",
    };
    let mut o = json!({
        "status": status,
        "identifiers": m.domains.iter().map(|d| json!({"type": "dns", "value": d})).collect::<Vec<_>>(),
        "authorizations": [format!("{}/authz/1", m.base)],
        "finalize": format!("{}/finalize/1", m.base),
    });
    if m.chain.is_some() {
        o["certificate"] = json!(format!("{}/cert/1", m.base));
    }
    o
}

fn authz_json(m: &Mock) -> Value {
    let (status, chal) = match m.validated {
        Some(true) => ("valid", "valid"),
        Some(false) => ("invalid", "invalid"),
        None => ("pending", "pending"),
    };
    let mut challenge = json!({
        "type": "http-01",
        "url": format!("{}/chal/1", m.base),
        "token": m.token,
        "status": chal,
    });
    if m.validated == Some(false) {
        challenge["error"] = json!({
            "type": "urn:ietf:params:acme:error:unauthorized",
            "detail": "Invalid response from the challenge URL: 404",
        });
    }
    json!({
        "identifier": {"type": "dns", "value": m.domains.first().cloned().unwrap_or_default()},
        "status": status,
        "challenges": [challenge],
    })
}

async fn directory(State(s): State<Shared>) -> Response {
    let base = s.lock().unwrap().base.clone();
    axum::Json(json!({
        "newNonce": format!("{base}/nonce"),
        "newAccount": format!("{base}/account"),
        "newOrder": format!("{base}/order"),
    }))
    .into_response()
}

async fn new_nonce() -> Response {
    ([nonce()], "").into_response()
}

async fn new_account(State(s): State<Shared>, body: Bytes) -> Response {
    let (protected, payload) = jws(&body);
    assert_eq!(payload["termsOfServiceAgreed"], json!(true));
    let jwk = &protected["jwk"];
    let canonical = format!(
        r#"{{"crv":"{}","kty":"{}","x":"{}","y":"{}"}}"#,
        jwk["crv"].as_str().unwrap(),
        jwk["kty"].as_str().unwrap(),
        jwk["x"].as_str().unwrap(),
        jwk["y"].as_str().unwrap()
    );
    let mut m = s.lock().unwrap();
    m.thumbprint = BASE64URL_NOPAD.encode(&Sha256::digest(canonical.as_bytes()));
    m.accounts += 1;
    let location = format!("{}/acct/1", m.base);
    (
        StatusCode::CREATED,
        [nonce(), (header::LOCATION, location)],
        axum::Json(json!({"status": "valid"})),
    )
        .into_response()
}

async fn new_order(State(s): State<Shared>, body: Bytes) -> Response {
    let (_, payload) = jws(&body);
    let mut m = s.lock().unwrap();
    if m.rate_limit {
        return (
            StatusCode::TOO_MANY_REQUESTS,
            [nonce()],
            axum::Json(json!({
                "type": "urn:ietf:params:acme:error:rateLimited",
                "detail": "too many certificates already issued",
                "status": 429,
            })),
        )
            .into_response();
    }
    m.orders += 1;
    m.domains = payload["identifiers"]
        .as_array()
        .unwrap()
        .iter()
        .map(|i| i["value"].as_str().unwrap().to_owned())
        .collect();
    m.token = format!("tok-{}", rand_tag());
    m.validated = None;
    m.chain = None;
    let location = format!("{}/order/1", m.base);
    (
        StatusCode::CREATED,
        [nonce(), (header::LOCATION, location)],
        axum::Json(order_json(&m)),
    )
        .into_response()
}

async fn order(State(s): State<Shared>) -> Response {
    let m = s.lock().unwrap();
    ([nonce()], axum::Json(order_json(&m))).into_response()
}

async fn authz(State(s): State<Shared>) -> Response {
    let m = s.lock().unwrap();
    ([nonce()], axum::Json(authz_json(&m))).into_response()
}

async fn challenge(State(s): State<Shared>) -> Response {
    let (server, token, expected) = {
        let m = s.lock().unwrap();
        (
            m.challenge_server.unwrap(),
            m.token.clone(),
            format!("{}.{}", m.token, m.thumbprint),
        )
    };
    // Validate like a CA: fetch http://<domain>/.well-known/acme-challenge/<token>.
    let url = format!("http://{server}/.well-known/acme-challenge/{token}");
    let got = reqwest::get(&url).await.ok();
    let ok = match got {
        Some(r) if r.status().is_success() => r.text().await.ok().as_deref() == Some(&expected),
        _ => false,
    };
    let mut m = s.lock().unwrap();
    m.validated = Some(ok);
    // Like a real CA: the answer comes later, in the authorization and the order.
    let mut state = authz_json(&m)["challenges"][0].clone();
    state["status"] = json!("processing");
    if let Some(o) = state.as_object_mut() {
        o.remove("error");
    }
    ([nonce()], axum::Json(state)).into_response()
}

async fn finalize(State(s): State<Shared>, body: Bytes) -> Response {
    let (_, payload) = jws(&body);
    let csr = BASE64URL_NOPAD
        .decode(payload["csr"].as_str().unwrap().as_bytes())
        .unwrap();
    let mut m = s.lock().unwrap();
    assert_eq!(m.validated, Some(true), "finalize before validation");
    let csr = rcgen::CertificateSigningRequestParams::from_der(&csr.into()).unwrap();
    let names: Vec<String> = csr
        .params
        .subject_alt_names
        .iter()
        .map(|n| match n {
            rcgen::SanType::DnsName(d) => d.as_str().to_owned(),
            other => format!("{other:?}"),
        })
        .collect();
    assert_eq!(names, m.domains, "the CSR names the ordered domains");
    let (ca_params, ca_key, ca_pem) = m.ca.as_ref().unwrap();
    let issuer = rcgen::Issuer::from_params(ca_params, ca_key);
    let leaf = csr.signed_by(&issuer).unwrap();
    m.chain = Some(format!("{}{}", leaf.pem(), ca_pem));
    ([nonce()], axum::Json(order_json(&m))).into_response()
}

async fn certificate(State(s): State<Shared>) -> Response {
    let m = s.lock().unwrap();
    (
        [
            nonce(),
            (
                header::CONTENT_TYPE,
                "application/pem-certificate-chain".to_owned(),
            ),
        ],
        m.chain.clone().unwrap(),
    )
        .into_response()
}

async fn serve(router: Router) -> SocketAddr {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        axum::serve(listener, router).await.unwrap();
    });
    addr
}

/// The mock CA, and the challenge route of `manager` (what a port-80 listener serves).
async fn setup(manager: &Manager) -> (Shared, String) {
    // The tests (and the mock CA) call reqwest before the ACME client installs the process-wide
    // crypto provider; with one process per test (nextest) nothing else has installed it yet.
    crate::auth::backend::install_crypto_provider();
    let shared: Shared = Arc::default();
    let ca_key = rcgen::KeyPair::generate().unwrap();
    let mut ca_params = rcgen::CertificateParams::new(Vec::<String>::new()).unwrap();
    ca_params.is_ca = rcgen::IsCa::Ca(rcgen::BasicConstraints::Unconstrained);
    ca_params
        .distinguished_name
        .push(rcgen::DnType::CommonName, "Mock ACME CA");
    let ca_cert = ca_params.self_signed(&ca_key).unwrap();
    let ca_pem = ca_cert.pem();
    shared.lock().unwrap().ca = Some((ca_params, ca_key, ca_pem));
    let acme = Router::new()
        .route("/directory", get(directory))
        .route("/nonce", get(new_nonce).head(new_nonce))
        .route("/account", post(new_account))
        .route("/order", post(new_order))
        .route("/order/{n}", post(order))
        .route("/authz/{n}", post(authz))
        .route("/chal/{n}", post(challenge))
        .route("/finalize/{n}", post(finalize))
        .route("/cert/{n}", post(certificate))
        .with_state(Arc::clone(&shared));
    let addr = serve(acme).await;
    shared.lock().unwrap().base = format!("http://{addr}");
    let challenges = manager.challenges().clone();
    let route = Router::new().route(
        "/.well-known/acme-challenge/{token}",
        get(move |UrlPath(token): UrlPath<String>| {
            let challenges = challenges.clone();
            async move {
                match challenges.get(&token) {
                    Some(answer) => answer.into_response(),
                    None => StatusCode::NOT_FOUND.into_response(),
                }
            }
        }),
    );
    shared.lock().unwrap().challenge_server = Some(serve(route).await);
    (shared, format!("http://{addr}/directory"))
}

fn temp(tag: &str) -> PathBuf {
    let d = std::env::temp_dir().join(format!("gammity-acme-{tag}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    d
}

fn target(data_dir: &std::path::Path, directory: &str) -> Target {
    let (cert, key) = store::cert_paths(data_dir, "tv.example.com");
    Target {
        cert,
        key,
        acme: TlsAcme {
            domains: vec!["tv.example.com".into(), "www.tv.example.com".into()],
            email: "ops@example.com".into(),
            staging: false,
            directory: Some(directory.to_owned()),
            skip_dns_check: true,
        },
        listeners: vec!["0.0.0.0:443".into()],
    }
}

#[tokio::test]
async fn a_certificate_is_ordered_validated_and_installed() {
    let manager = Manager::default();
    let (mock, directory) = setup(&manager).await;
    let data = temp("issue");
    let t = target(&data, &directory);
    store::ensure_placeholder(&t.cert, &t.key, &t.acme.domains).unwrap();
    let server = crate::tls::TlsServer::load(&t.cert, &t.key).unwrap();

    manager.attempt(&data, &t).await.unwrap();

    let (disk, leaf) = store::on_disk(&t.cert, &t.key, SystemTime::now());
    match disk {
        OnDisk::Issued { names, .. } => assert_eq!(names, t.acme.domains),
        other => panic!("{other:?}"),
    }
    assert!(leaf.unwrap().issuer.contains("Mock ACME CA"));
    // The listener's reload path takes the new pair.
    assert!(server.reload_if_changed().unwrap());
    // The answers are gone once the order is done.
    let token = mock.lock().unwrap().token.clone();
    assert!(manager.challenges().get(&token).is_none());
    // The account is stored with mode 0600 and used again (no second account).
    let account = store::account_path(&data, &directory);
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::metadata(&account).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600);
    }
    manager.attempt(&data, &t).await.unwrap();
    let m = mock.lock().unwrap();
    assert_eq!(m.accounts, 1, "the stored account is reused");
    assert_eq!(m.orders, 2);
    drop(m);
    std::fs::remove_dir_all(&data).unwrap();
}

#[tokio::test]
async fn a_failed_validation_says_why_and_keeps_the_placeholder() {
    let manager = Manager::default();
    let (mock, directory) = setup(&manager).await;
    // The CA asks another server than ours: the answer is not found.
    let elsewhere = serve(Router::new()).await;
    mock.lock().unwrap().challenge_server = Some(elsewhere);
    let data = temp("invalid");
    let t = target(&data, &directory);
    store::ensure_placeholder(&t.cert, &t.key, &t.acme.domains).unwrap();
    let err = manager.attempt(&data, &t).await.unwrap_err();
    assert!(err.message.contains("not validated"), "{}", err.message);
    assert!(err.message.contains("404"), "{}", err.message);
    assert_eq!(err.rate_limited, None);
    assert_eq!(
        store::on_disk(&t.cert, &t.key, SystemTime::now()).0,
        OnDisk::Placeholder
    );
    std::fs::remove_dir_all(&data).unwrap();
}

#[tokio::test]
async fn a_rate_limit_is_recognised() {
    let manager = Manager::default();
    let (mock, directory) = setup(&manager).await;
    mock.lock().unwrap().rate_limit = true;
    let data = temp("ratelimit");
    let t = target(&data, &directory);
    let err = manager.attempt(&data, &t).await.unwrap_err();
    assert!(err.message.contains("rateLimited"), "{}", err.message);
    assert_eq!(err.rate_limited, Some(schedule::RATE_LIMIT_WAIT));
    std::fs::remove_dir_all(&data).unwrap();
}

#[test]
fn targets_share_a_certificate_and_skip_other_listeners() {
    let config = gammity_config::parse_str(
        r#"{ "version": 1, "http": { "listeners": [
            { "bind": "0.0.0.0:443", "tls": { "cert": "/d/acme/a/fullchain.pem", "key": "/d/acme/a/privkey.pem",
              "acme": { "domains": ["tv.example.com"], "email": "ops@example.com" } } },
            { "bind": "0.0.0.0:8443", "tls": { "cert": "/d/acme/a/fullchain.pem", "key": "/d/acme/a/privkey.pem",
              "acme": { "domains": ["tv.example.com"], "email": "ops@example.com" } } },
            { "bind": "0.0.0.0:9443", "tls": { "cert": "/d/up/c.pem", "key": "/d/up/k.pem" } },
            { "bind": "0.0.0.0:80" } ] }, "streams": [] }"#,
    )
    .unwrap();
    let t = targets(&config);
    assert_eq!(t.len(), 1);
    assert_eq!(t[0].listeners, vec!["0.0.0.0:443", "0.0.0.0:8443"]);
    assert_eq!(
        t[0].acme.directory_url(),
        TlsAcme::LETS_ENCRYPT,
        "Let's Encrypt by default"
    );
}

#[test]
fn a_request_while_running_is_refused() {
    let manager = Manager::default();
    let cert = PathBuf::from("/x/fullchain.pem");
    manager.request(&cert).unwrap();
    assert!(manager.is_forced(&cert));
    manager.update(&cert, |l| l.running = true);
    assert_eq!(manager.request(&cert), Err(RequestError::Running));
    assert!(manager.take_forced(&cert));
    assert!(!manager.is_forced(&cert));
}

#[test]
fn domains_are_validated_for_http01() {
    for ok in [
        "tv.example.com",
        "xn--bcher-kva.example",
        "a-b.example.co.uk",
    ] {
        assert_eq!(TlsAcme::domain_problem(ok), None, "{ok}");
    }
    for bad in [
        "*.example.com",
        "bücher.example",
        "localhost",
        "192.0.2.1",
        "TV.example.com",
        "-a.example.com",
        "a..example.com",
        "example.123",
        "",
    ] {
        assert!(TlsAcme::domain_problem(bad).is_some(), "{bad}");
    }
}

fn api_state(dir: &std::path::Path) -> ApiState {
    use gammity_core::{
        RuntimeRegistry, SessionRegistry, SourceRegistry, Supervisor, SupervisorConfig, TaskTracker,
    };
    std::fs::create_dir_all(dir).unwrap();
    let path = dir.join("gammity.json");
    std::fs::write(&path, r#"{ "version": 1, "streams": [] }"#).unwrap();
    let store = gammity_config::ConfigStore::open(&path).unwrap();
    let sup = Supervisor::new(
        SourceRegistry::new(TaskTracker::new()),
        SupervisorConfig::default(),
    );
    let runtime = RuntimeRegistry::new(sup.view(), SessionRegistry::new());
    let (api, _commands) = ApiState::new(
        runtime,
        store,
        crate::LogBuffer::new(100),
        CancellationToken::new(),
    );
    api
}

#[tokio::test]
async fn the_challenge_route_answers_from_memory_and_failures_are_kept_and_alerted() {
    let data = temp("route");
    let api = api_state(&data);
    let manager = api.letsencrypt().clone();
    let (mock, directory) = setup(&manager).await;
    // The CA validates against the real challenge route of a port-80 listener.
    let route = serve(crate::acme::challenge_router(api.clone())).await;
    mock.lock().unwrap().challenge_server = Some(route);
    // An unknown token is a 404 there.
    let missing = reqwest::get(format!("http://{route}/.well-known/acme-challenge/nope"))
        .await
        .unwrap();
    assert_eq!(missing.status(), reqwest::StatusCode::NOT_FOUND);

    let t = target(&data, &directory);
    store::ensure_placeholder(&t.cert, &t.key, &t.acme.domains).unwrap();
    let mut events = api.runtime().events().subscribe();
    manager
        .order(&api, &data, &t, History::default())
        .await
        .unwrap();
    let h = store::load_history(&t.cert);
    assert_eq!(h.failures, 0);
    assert!(h.last_success_ms.is_some());
    let status = manager.status(&config_of(&t), SystemTime::now());
    assert_eq!(status[0].state, super::State::Valid);
    assert!(status[0].next_attempt_ms > now_ms() + 50 * 24 * 3600 * 1000);

    // The CA cannot reach us any more: the failure is kept, backs off and is alerted.
    mock.lock().unwrap().challenge_server = Some(serve(Router::new()).await);
    let err = manager.order(&api, &data, &t, h).await.unwrap_err();
    assert!(err.contains("not validated"), "{err}");
    let h = store::load_history(&t.cert);
    assert_eq!(h.failures, 1);
    assert!(h.last_error.as_deref().is_some_and(|e| e.contains("404")));
    let status = manager.status(&config_of(&t), SystemTime::now());
    assert_eq!(status[0].state, super::State::Failed);
    assert!(status[0].last_error.is_some());
    let alert = tokio::time::timeout(std::time::Duration::from_secs(5), async {
        loop {
            let e = events.recv().await.unwrap();
            if e.kind == gammity_core::StreamEventKind::ListenerFailed {
                return e;
            }
        }
    })
    .await
    .unwrap();
    assert_eq!(alert.input.as_deref(), Some("0.0.0.0:443"));
    assert!(alert.reason.contains("tv.example.com"), "{}", alert.reason);
    // Nothing secret in the status or the alert.
    let text = serde_json::to_string(&status).unwrap() + &alert.reason;
    assert!(!text.contains("PRIVATE KEY"));
    std::fs::remove_dir_all(&data).unwrap();
}

fn config_of(t: &Target) -> Config {
    gammity_config::parse_str(&format!(
        r#"{{ "version": 1, "http": {{ "listeners": [ {{ "bind": "0.0.0.0:443", "tls": {{
            "cert": "{}", "key": "{}", "acme": {} }} }} ] }}, "streams": [] }}"#,
        t.cert.display(),
        t.key.display(),
        serde_json::to_string(&t.acme).unwrap()
    ))
    .unwrap()
}
