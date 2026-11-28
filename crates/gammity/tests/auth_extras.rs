//! Access extras end to end (Astra parity P.3 and P.4): token formats, stream packages,
//! promo redirects, revoked tokens (hot reload) and the Ministra / Smarty / IPTVPORTAL
//! middleware backends against a local fake portal.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use axum::body::Body;
use axum::extract::{ConnectInfo, State};
use axum::http::{HeaderMap, Request, StatusCode, Uri, header};
use axum::response::{IntoResponse, Response};
use gammity::engine::Engine;
use gammity_api::auth::token_format::{Signing, sign_query};
use gammity_api::{PlayState, Roles, router_with_api};
use gammity_config::ConfigStore;
use gammity_config::model::TokenFormat;
use gammity_core::TaskTracker;
use tower::ServiceExt;

const WAIT: Duration = Duration::from_secs(15);
const PEER: &str = "192.0.2.20";

fn fixture(name: &str) -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../tests/fixtures")
        .join(name)
}

/// What the fake portal saw of one request.
#[derive(Debug, Clone)]
struct Seen {
    uri: String,
    headers: Vec<(String, String)>,
}

impl Seen {
    fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(k, _)| k == name)
            .map(|(_, v)| v.as_str())
    }
}

#[derive(Clone, Default)]
struct Portal {
    seen: Arc<Mutex<Vec<Seen>>>,
}

/// The fake portal: admits `token=good` (as user `ann`), refuses everything else with 403.
async fn portal_handler(State(p): State<Portal>, uri: Uri, headers: HeaderMap) -> Response {
    let headers: Vec<(String, String)> = headers
        .iter()
        .map(|(k, v)| (k.as_str().to_owned(), v.to_str().unwrap_or("").to_owned()))
        .collect();
    let uri = uri.to_string();
    let good = uri.contains("token=good");
    p.seen.lock().unwrap().push(Seen { uri, headers });
    if good {
        (StatusCode::OK, [("x-session-name", "ann")], "").into_response()
    } else {
        StatusCode::FORBIDDEN.into_response()
    }
}

async fn start_portal() -> (Portal, SocketAddr) {
    let portal = Portal::default();
    let app = axum::Router::new()
        .fallback(portal_handler)
        .with_state(portal.clone());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    (portal, addr)
}

struct Harness {
    app: axum::Router,
    portal: Portal,
    store: ConfigStore,
    path: PathBuf,
    text: String,
}

fn now() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs()
}

impl Harness {
    async fn start() -> Self {
        let (portal, addr) = start_portal().await;
        let file = fixture("h264_aac_spts.ts").display().to_string();
        let input = format!(r#"[{{ "type": "file", "id": "f", "path": "{file}" }}]"#);
        let out = r#"[{ "type": "http_ts", "id": "http" }]"#;
        let token = |format: &str, extra: &str| {
            format!(
                r#""play": {{ "require": "token", "token_secret": "sek-ret", "token_format": "{format}",
                    "promo": {{ "stream": "promo" }} {extra} }}"#
            )
        };
        let text = format!(
            r#"{{ "version": 1,
              "auth": {{
                "token_deny": [],
                "backends": [
                  {{ "type": "static", "id": "list",
                     "packages": {{ "legacy": ["old"] }},
                     "tokens": [
                       {{ "token": "t-gold", "packages": ["gold"] }},
                       {{ "token": "t-basic", "packages": ["basic"] }},
                       {{ "token": "t-legacy", "packages": ["legacy"] }},
                       {{ "token": "t-all" }} ] }},
                  {{ "type": "smarty", "id": "smarty", "url": "http://{addr}", "cache_s": 0 }},
                  {{ "type": "ministra", "id": "ministra", "url": "http://{addr}",
                     "query": {{ "key": "portal-key" }}, "cache_s": 0 }},
                  {{ "type": "iptvportal", "id": "iptvportal", "url": "http://{addr}/custom/check",
                     "cache_s": 0 }} ] }},
              "streams": [
                {{ "id": "promo", "inputs": {input}, "outputs": {out} }},
                {{ "id": "md5", "inputs": {input}, "outputs": {out},
                   {md5} }},
                {{ "id": "ngx", "inputs": {input}, "outputs": {out},
                   {ngx} }},
                {{ "id": "flu", "inputs": {input}, "outputs": {out},
                   {flu} }},
                {{ "id": "url", "inputs": {input}, "outputs": {out},
                   "play": {{ "require": "user", "promo": {{ "url": "https://example.net/subscribe" }} }} }},
                {{ "id": "selfpromo", "inputs": {input}, "outputs": {out},
                   "play": {{ "require": "user", "promo": {{ "stream": "selfpromo" }} }} }},
                {{ "id": "gold", "packages": ["gold"], "inputs": {input}, "outputs": {out},
                   "play": {{ "backend": "list" }} }},
                {{ "id": "basic", "packages": ["basic"], "inputs": {input}, "outputs": {out},
                   "play": {{ "backend": "list" }} }},
                {{ "id": "old", "inputs": {input}, "outputs": {out}, "play": {{ "backend": "list" }} }},
                {{ "id": "sm", "packages": ["gold"], "inputs": {input}, "outputs": {out},
                   "play": {{ "backend": "smarty" }} }},
                {{ "id": "mi", "inputs": {input}, "outputs": {out}, "play": {{ "backend": "ministra" }} }},
                {{ "id": "ip", "inputs": {input}, "outputs": {out}, "play": {{ "backend": "iptvportal" }} }}
              ] }}"#,
            md5 = token("md5_secret_path_expiry", ""),
            ngx = token("nginx_secure_link_md5", r#", "token_bind_ip": true"#),
            flu = token("flussonic_sha1", ""),
        );
        let dir = std::env::temp_dir().join(format!("gammity-authextras-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("gammity.json");
        std::fs::write(&path, &text).unwrap();
        let store = ConfigStore::open(&path).expect("open config");
        let mut engine = Engine::new(store.boot_settings(), TaskTracker::new());
        engine
            .play()
            .sessions()
            .access()
            .set(Arc::new(gammity_api::PolicyDecider::new(store.clone())));
        engine.apply(store.config()).await;
        let registry = engine.play().clone();
        let ids = [
            "promo",
            "md5",
            "ngx",
            "flu",
            "url",
            "selfpromo",
            "gold",
            "basic",
            "old",
            "sm",
            "mi",
            "ip",
        ];
        assert!(
            wait_until(|| ids
                .iter()
                .all(|id| registry.lookup(&format!("/play/{id}")).is_some()))
            .await,
            "play paths not registered: {:?}",
            registry.paths()
        );
        let play = PlayState::new(engine.play().clone(), engine.view());
        let app = router_with_api(Roles::ALL, Some(play), None);
        // The engine lives as long as the test process.
        Box::leak(Box::new(engine));
        Self {
            app,
            portal,
            store,
            path,
            text,
        }
    }

    async fn get(&self, uri: &str) -> Response {
        let mut request = Request::builder()
            .uri(uri)
            .header(header::USER_AGENT, "VLC/3.0")
            .header(header::HOST, "gammity.test")
            .body(Body::empty())
            .unwrap();
        let peer: SocketAddr = format!("{PEER}:50000").parse().unwrap();
        request.extensions_mut().insert(ConnectInfo(peer));
        self.app.clone().oneshot(request).await.unwrap()
    }

    /// The status of `uri` once the stream is up (the file input needs a moment).
    async fn status(&self, uri: &str) -> StatusCode {
        self.response(uri).await.status()
    }

    async fn response(&self, uri: &str) -> Response {
        let deadline = tokio::time::Instant::now() + WAIT;
        loop {
            let r = self.get(uri).await;
            if !matches!(
                r.status(),
                StatusCode::SERVICE_UNAVAILABLE | StatusCode::NOT_FOUND
            ) || tokio::time::Instant::now() > deadline
            {
                return r;
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    }
}

async fn wait_until(mut f: impl FnMut() -> bool) -> bool {
    let deadline = tokio::time::Instant::now() + WAIT;
    while tokio::time::Instant::now() < deadline {
        if f() {
            return true;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    false
}

fn query(format: TokenFormat, stream: &str, path: &str, ip: Option<&str>, ttl: u64) -> String {
    let t = now();
    sign_query(
        format,
        &Signing {
            secret: b"sek-ret",
            stream,
            path,
            expires: t + ttl,
            start: t - 10,
            ip: ip.map(|ip| ip.parse().unwrap()),
            salt: "salt1234",
        },
    )
}

fn location(r: &Response) -> Option<&str> {
    r.headers()
        .get(header::LOCATION)
        .map(|v| v.to_str().unwrap())
}

#[tokio::test(flavor = "multi_thread")]
async fn token_formats_promo_packages_and_middleware() {
    let h = Harness::start().await;

    // --- md5_secret_path_expiry: valid, wrong path, expired -------------------------------
    let q = query(
        TokenFormat::Md5SecretPathExpiry,
        "md5",
        "/play/md5",
        None,
        600,
    );
    assert_eq!(h.status(&format!("/play/md5?{q}")).await, StatusCode::OK);
    // A token of another path does not open this stream; the refused client is sent to the
    // promo stream instead of getting a 401.
    let other = query(
        TokenFormat::Md5SecretPathExpiry,
        "md5",
        "/play/other",
        None,
        600,
    );
    let r = h.get(&format!("/play/md5?{other}")).await;
    assert_eq!(r.status(), StatusCode::FOUND);
    assert_eq!(location(&r), Some("/play/promo"));
    let r = h.get("/play/md5").await;
    assert_eq!(r.status(), StatusCode::FOUND);

    // The promo stream itself is open.
    assert_eq!(h.status("/play/promo").await, StatusCode::OK);

    // --- nginx secure_link_md5, bound to the client address -------------------------------
    let q = query(
        TokenFormat::NginxSecureLinkMd5,
        "ngx",
        "/play/ngx",
        Some(PEER),
        600,
    );
    assert!(q.starts_with("md5="), "{q}");
    assert_eq!(h.status(&format!("/play/ngx?{q}")).await, StatusCode::OK);
    let elsewhere = query(
        TokenFormat::NginxSecureLinkMd5,
        "ngx",
        "/play/ngx",
        Some("192.0.2.99"),
        600,
    );
    assert_eq!(
        h.get(&format!("/play/ngx?{elsewhere}")).await.status(),
        StatusCode::FOUND
    );

    // --- Flussonic style -------------------------------------------------------------------
    let q = query(TokenFormat::FlussonicSha1, "flu", "", None, 600);
    assert_eq!(h.status(&format!("/play/flu?{q}")).await, StatusCode::OK);
    let expired = query(TokenFormat::FlussonicSha1, "flu", "", None, 0);
    assert_eq!(
        h.get(&format!("/play/flu?{expired}")).await.status(),
        StatusCode::FOUND
    );

    // --- promo with a URL; a stream is never redirected to itself -------------------------
    let r = h.get("/play/url").await;
    assert_eq!(r.status(), StatusCode::FOUND);
    assert_eq!(location(&r), Some("https://example.net/subscribe"));
    assert_eq!(
        h.get("/play/selfpromo").await.status(),
        StatusCode::UNAUTHORIZED
    );

    // --- packages: the stream's packages must overlap the entry's -------------------------
    assert_eq!(h.status("/play/gold?token=t-gold").await, StatusCode::OK);
    assert_eq!(
        h.get("/play/gold?token=t-basic").await.status(),
        StatusCode::FORBIDDEN
    );
    assert_eq!(h.status("/play/basic?token=t-basic").await, StatusCode::OK);
    assert_eq!(
        h.get("/play/basic?token=t-gold").await.status(),
        StatusCode::FORBIDDEN
    );
    // An entry without streams and packages is valid everywhere; the backend's own package
    // map keeps working for streams that declare no packages.
    assert_eq!(h.status("/play/gold?token=t-all").await, StatusCode::OK);
    assert_eq!(h.status("/play/old?token=t-legacy").await, StatusCode::OK);
    assert_eq!(
        h.get("/play/old?token=t-gold").await.status(),
        StatusCode::FORBIDDEN
    );

    // --- middleware backends against the fake portal -------------------------------------
    assert_eq!(h.status("/play/sm?token=good&box=7").await, StatusCode::OK);
    assert_eq!(
        h.get("/play/sm?token=bad").await.status(),
        StatusCode::FORBIDDEN
    );
    let seen = h.portal.seen.lock().unwrap().clone();
    let first = &seen[0];
    // Smarty: default check path, the client's query forwarded, details in X-Real-* headers.
    assert!(
        first
            .uri
            .starts_with("/tvmiddleware/api/streamservice/token/check/?"),
        "{}",
        first.uri
    );
    assert!(first.uri.contains("token=good"), "{}", first.uri);
    assert!(first.uri.contains("box=7"), "{}", first.uri);
    assert_eq!(first.header("x-channel-id"), Some("sm"));
    assert_eq!(first.header("x-real-ip"), Some(PEER));
    assert_eq!(first.header("x-real-path"), Some("/play/sm"));
    assert_eq!(first.header("x-real-ua"), Some("VLC/3.0"));
    assert_eq!(first.header("x-real-host"), Some("gammity.test"));
    assert_eq!(first.header("x-gammity-packages"), Some("gold"));
    drop(seen);

    // Ministra: its default path and the configured query key.
    assert_eq!(h.status("/play/mi?token=good").await, StatusCode::OK);
    let seen = h.portal.seen.lock().unwrap().clone();
    let ministra = seen
        .iter()
        .find(|s| s.uri.contains("chk_flussonic"))
        .unwrap();
    assert!(ministra.uri.contains("key=portal-key"), "{}", ministra.uri);
    assert!(ministra.uri.contains("token=good"), "{}", ministra.uri);
    drop(seen);
    // A client parameter named like a configured one is dropped, not forwarded after it.
    h.portal.seen.lock().unwrap().clear();
    assert_eq!(
        h.status("/play/mi?key=client-key&token=good&other=1").await,
        StatusCode::OK
    );
    let seen = h.portal.seen.lock().unwrap().clone();
    let ministra = seen
        .iter()
        .find(|s| s.uri.contains("chk_flussonic"))
        .unwrap();
    assert_eq!(ministra.uri.matches("key=").count(), 1, "{}", ministra.uri);
    assert!(ministra.uri.contains("key=portal-key"), "{}", ministra.uri);
    assert!(!ministra.uri.contains("client-key"), "{}", ministra.uri);
    assert!(ministra.uri.contains("other=1"), "{}", ministra.uri);
    drop(seen);

    // IPTVPORTAL: a `url` that has a path is used as it is.
    assert_eq!(h.status("/play/ip?token=good").await, StatusCode::OK);
    assert_eq!(
        h.get("/play/ip").await.status(),
        StatusCode::FORBIDDEN,
        "no token: the portal refuses"
    );
    let seen = h.portal.seen.lock().unwrap().clone();
    assert!(seen.iter().any(|s| s.uri.starts_with("/custom/check?")));
    drop(seen);

    // --- revoked tokens: a config reload applies to the next client -----------------------
    assert_eq!(h.status("/play/gold?token=t-all").await, StatusCode::OK);
    let revoked = h
        .text
        .replace(r#""token_deny": []"#, r#""token_deny": ["t-all"]"#);
    assert_ne!(revoked, h.text);
    std::fs::write(&h.path, &revoked).unwrap();
    h.store.reload();
    assert_eq!(
        h.get("/play/gold?token=t-all").await.status(),
        StatusCode::FORBIDDEN
    );
    // Other tokens are unaffected, and so are signed tokens of other formats.
    assert_eq!(h.status("/play/gold?token=t-gold").await, StatusCode::OK);
    // Revoking a signed token (the value of its `token` parameter).
    let q = query(
        TokenFormat::Md5SecretPathExpiry,
        "md5",
        "/play/md5",
        None,
        600,
    );
    let value = q
        .strip_prefix("token=")
        .unwrap()
        .split('&')
        .next()
        .unwrap()
        .to_owned();
    assert_eq!(h.status(&format!("/play/md5?{q}")).await, StatusCode::OK);
    let revoked = h.text.replace(
        r#""token_deny": []"#,
        &format!(r#""token_deny": ["{value}"]"#),
    );
    std::fs::write(&h.path, &revoked).unwrap();
    h.store.reload();
    assert_eq!(
        h.get(&format!("/play/md5?{q}")).await.status(),
        StatusCode::FOUND,
        "revoked: sent to the promo"
    );
}
