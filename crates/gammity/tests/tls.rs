//! TLS listeners from the config: HTTPS with a self-signed certificate, the `Secure` session
//! cookie, a listener with a bad certificate, and the certificate reload.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use argon2::password_hash::PasswordHasher;
use argon2::{Algorithm, Argon2, Params, Version};
use gammity::engine::Engine;
use gammity::http::Listeners;
use gammity_api::{ApiState, LogBuffer, PlayState};
use gammity_config::ConfigStore;
use gammity_core::TaskTracker;
use rustls::RootCertStore;
use rustls::pki_types::{CertificateDer, ServerName, pem::PemObject};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;
use tokio_rustls::TlsConnector;
use tokio_util::sync::CancellationToken;

const PASSWORD: &str = "correct horse battery staple";

fn hash(password: &str) -> String {
    let params = Params::new(8, 1, 1, None).unwrap();
    Argon2::new(Algorithm::Argon2id, Version::V0x13, params)
        .hash_password(password.as_bytes())
        .unwrap()
        .to_string()
}

fn self_signed() -> (String, String) {
    let g = rcgen::generate_simple_self_signed(vec!["localhost".to_owned()]).unwrap();
    (g.cert.pem(), g.signing_key.serialize_pem())
}

fn free_port() -> u16 {
    let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    l.local_addr().unwrap().port()
}

fn connector(trusted: &Path) -> TlsConnector {
    let mut roots = RootCertStore::empty();
    for cert in CertificateDer::pem_file_iter(trusted).unwrap() {
        roots.add(cert.unwrap()).unwrap();
    }
    let config = rustls::ClientConfig::builder_with_provider(Arc::new(
        rustls::crypto::ring::default_provider(),
    ))
    .with_safe_default_protocol_versions()
    .unwrap()
    .with_root_certificates(roots)
    .with_no_client_auth();
    TlsConnector::from(Arc::new(config))
}

/// One request over TLS; returns the response head and body text, and the certificate shown.
async fn https(
    addr: SocketAddr,
    trusted: &Path,
    request: &str,
) -> std::io::Result<(String, String, Vec<u8>)> {
    let tcp = TcpStream::connect(addr).await?;
    let mut tls = connector(trusted)
        .connect(ServerName::try_from("localhost").unwrap(), tcp)
        .await?;
    let cert = tls.get_ref().1.peer_certificates().unwrap()[0].to_vec();
    tls.write_all(request.as_bytes()).await?;
    let mut text = String::new();
    let _ = tls.read_to_string(&mut text).await;
    let (head, body) = text.split_once("\r\n\r\n").unwrap_or((&text, ""));
    Ok((head.to_owned(), body.to_owned(), cert))
}

struct Fixture {
    dir: PathBuf,
    cert: PathBuf,
    key: PathBuf,
    port: u16,
    listeners: Listeners,
    cancel: CancellationToken,
}

impl Fixture {
    async fn start(
        tag: &str,
        cert_files: Option<(&str, &str)>,
    ) -> (Self, Vec<(SocketAddr, String)>) {
        let dir = std::env::temp_dir().join(format!("gammity-tlsl-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let cert = dir.join("cert.pem");
        let key = dir.join("key.pem");
        if let Some((c, k)) = cert_files {
            std::fs::write(&cert, c).unwrap();
            std::fs::write(&key, k).unwrap();
        }
        let port = free_port();
        let path = dir.join("gammity.json");
        std::fs::write(
            &path,
            format!(
                r#"{{ "version": 1,
                    "http": {{ "listeners": [
                      {{ "bind": "127.0.0.1:{port}",
                         "tls": {{ "cert": "{}", "key": "{}" }} }} ] }},
                    "users": [{{ "name": "ann", "role": "admin", "password_hash": "{}" }}] }}"#,
                cert.display(),
                key.display(),
                hash(PASSWORD)
            ),
        )
        .unwrap();
        let store = ConfigStore::open(&path).unwrap();
        let mut engine = Engine::new(store.boot_settings(), TaskTracker::new());
        engine.apply(store.config()).await;
        let cancel = CancellationToken::new();
        let (api, _commands) = ApiState::new(
            engine.runtime().clone(),
            store.clone(),
            LogBuffer::new(10),
            cancel.child_token(),
        );
        let play = PlayState::new(engine.play().clone(), engine.view());
        let mut listeners = Listeners::new(play, Some(api));
        let config = store.config();
        let failed = listeners
            .apply(&config.http.listeners, config.users.len())
            .await;
        // Keep the engine alive for the life of the test.
        std::mem::forget(engine);
        (
            Self {
                dir,
                cert,
                key,
                port,
                listeners,
                cancel,
            },
            failed,
        )
    }

    fn addr(&self) -> SocketAddr {
        SocketAddr::from(([127, 0, 0, 1], self.port))
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        self.cancel.cancel();
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

#[tokio::test]
async fn an_https_listener_serves_the_api_and_sets_secure_cookies() {
    let (cert, key) = self_signed();
    let (mut f, failed) = Fixture::start("ok", Some((&cert, &key))).await;
    assert!(failed.is_empty(), "{failed:?}");
    assert_eq!(f.listeners.bound(), vec![f.addr()]);

    let (head, body, shown) = https(
        f.addr(),
        &f.cert,
        "GET /api/v1/health HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n",
    )
    .await
    .unwrap();
    assert!(head.starts_with("HTTP/1.1 200"), "{head}");
    assert!(body.contains("\"ok\":true"), "{body}");
    assert_eq!(
        shown,
        CertificateDer::pem_file_iter(&f.cert)
            .unwrap()
            .next()
            .unwrap()
            .unwrap()
            .to_vec()
    );

    // Logging in over TLS gives a Secure cookie without any proxy header.
    let login = format!(r#"{{"user":"ann","password":"{PASSWORD}"}}"#);
    let (head, _, _) = https(
        f.addr(),
        &f.cert,
        &format!(
            "POST /api/v1/auth/login HTTP/1.1\r\nHost: localhost\r\nContent-Type: application/json\r\n\
             Content-Length: {}\r\nConnection: close\r\n\r\n{login}",
            login.len()
        ),
    )
    .await
    .unwrap();
    assert!(head.starts_with("HTTP/1.1 200"), "{head}");
    let cookie = head
        .lines()
        .find(|l| l.to_lowercase().starts_with("set-cookie:"))
        .expect("a session cookie");
    assert!(cookie.contains("HttpOnly"), "{cookie}");
    assert!(cookie.contains("Secure"), "{cookie}");

    f.listeners.shutdown().await;
}

#[tokio::test]
async fn a_listener_with_a_bad_certificate_does_not_start() {
    let (mut f, failed) = Fixture::start("bad", None).await;
    assert_eq!(failed.len(), 1, "{failed:?}");
    assert!(failed[0].1.starts_with("TLS: "), "{}", failed[0].1);
    assert!(f.listeners.bound().is_empty());
    f.listeners.shutdown().await;
}

#[tokio::test]
async fn a_renewed_certificate_is_served_without_a_restart() {
    let (cert, key) = self_signed();
    let (mut f, failed) = Fixture::start("renew", Some((&cert, &key))).await;
    assert!(failed.is_empty(), "{failed:?}");
    let request = "GET /api/v1/health HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n";
    let (_, _, first) = https(f.addr(), &f.cert, request).await.unwrap();

    // The default poll interval is seconds; give the watcher time to notice.
    let (cert2, key2) = self_signed();
    std::fs::write(&f.key, &key2).unwrap();
    std::fs::write(&f.cert, &cert2).unwrap();
    let mut second = None;
    for _ in 0..200 {
        tokio::time::sleep(Duration::from_millis(100)).await;
        // The client trusts the new certificate only: success means the swap happened.
        if let Ok((_, _, shown)) = https(f.addr(), &f.cert, request).await {
            second = Some(shown);
            break;
        }
    }
    assert_ne!(second.expect("the renewed certificate is served"), first);
    f.listeners.shutdown().await;
}
