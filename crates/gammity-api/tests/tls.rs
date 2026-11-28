//! Native TLS: a real handshake against a self-signed certificate, the certificate swap when
//! the files change, and the refusal of a plain-HTTP client.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use axum::Router;
use axum::routing::get;
use gammity_api::tls::{TlsServer, serve_tls};
use rustls::RootCertStore;
use rustls::pki_types::{CertificateDer, ServerName, pem::PemObject};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio_rustls::TlsConnector;
use tokio_util::sync::CancellationToken;

/// A self-signed certificate for `localhost` as PEM texts (certificate, key).
fn self_signed() -> (String, String) {
    let generated = rcgen::generate_simple_self_signed(vec!["localhost".to_owned()]).unwrap();
    (generated.cert.pem(), generated.signing_key.serialize_pem())
}

fn temp_dir(tag: &str) -> PathBuf {
    let d = std::env::temp_dir().join(format!("gammity-api-tls-{tag}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).unwrap();
    d
}

/// A client that trusts exactly `trusted` (PEM file).
fn connector(trusted: &Path) -> TlsConnector {
    let mut roots = RootCertStore::empty();
    for cert in CertificateDer::pem_file_iter(trusted).unwrap() {
        roots.add(cert.unwrap()).unwrap();
    }
    let mut config = rustls::ClientConfig::builder_with_provider(Arc::new(
        rustls::crypto::ring::default_provider(),
    ))
    .with_safe_default_protocol_versions()
    .unwrap()
    .with_root_certificates(roots)
    .with_no_client_auth();
    config.alpn_protocols = vec![b"h2".to_vec(), b"http/1.1".to_vec()];
    TlsConnector::from(Arc::new(config))
}

/// `GET path` over TLS; returns the response text and the certificate the server showed.
async fn https_get(
    addr: SocketAddr,
    trusted: &Path,
    path: &str,
) -> std::io::Result<(String, Vec<u8>)> {
    let tcp = TcpStream::connect(addr).await?;
    let mut tls = connector(trusted)
        .connect(ServerName::try_from("localhost").unwrap(), tcp)
        .await?;
    let cert = tls.get_ref().1.peer_certificates().unwrap()[0].to_vec();
    assert_eq!(
        tls.get_ref().1.alpn_protocol(),
        Some(&b"http/1.1"[..]),
        "only HTTP/1.1 is offered"
    );
    tls.write_all(
        format!("GET {path} HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n").as_bytes(),
    )
    .await?;
    let mut text = String::new();
    let _ = tls.read_to_string(&mut text).await;
    Ok((text, cert))
}

async fn start(server: TlsServer) -> (SocketAddr, CancellationToken) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let cancel = CancellationToken::new();
    let app = Router::new().route("/hello", get(|| async { "hello over tls" }));
    tokio::spawn(serve_tls(listener, cancel.clone(), app, server));
    (addr, cancel)
}

#[tokio::test]
async fn serves_https_and_picks_up_a_renewed_certificate() {
    let dir = temp_dir("serve");
    let (cert, key) = self_signed();
    let cert_path = dir.join("cert.pem");
    let key_path = dir.join("key.pem");
    std::fs::write(&cert_path, &cert).unwrap();
    std::fs::write(&key_path, &key).unwrap();
    let server = TlsServer::load(&cert_path, &key_path)
        .unwrap()
        .with_reload_interval(Duration::from_millis(50));
    let (addr, cancel) = start(server).await;

    let (response, shown) = https_get(addr, &cert_path, "/hello").await.unwrap();
    assert!(response.starts_with("HTTP/1.1 200"), "{response}");
    assert!(response.ends_with("hello over tls"), "{response}");
    let first = CertificateDer::pem_file_iter(&cert_path)
        .unwrap()
        .next()
        .unwrap()
        .unwrap();
    assert_eq!(shown, first.to_vec());

    // A client that does not trust the certificate refuses it.
    let other_dir = temp_dir("other");
    let (other_cert, _) = self_signed();
    std::fs::write(other_dir.join("cert.pem"), &other_cert).unwrap();
    assert!(
        https_get(addr, &other_dir.join("cert.pem"), "/hello")
            .await
            .is_err(),
        "an untrusted certificate must fail the handshake"
    );

    // Renewal: both files are replaced; new connections get the new certificate.
    let (cert2, key2) = self_signed();
    std::fs::write(&key_path, &key2).unwrap();
    std::fs::write(&cert_path, &cert2).unwrap();
    let mut second = None;
    for _ in 0..100 {
        tokio::time::sleep(Duration::from_millis(50)).await;
        // The client trusts the renewed certificate only, so success means the swap happened.
        if let Ok((response, shown)) = https_get(addr, &cert_path, "/hello").await {
            assert!(response.starts_with("HTTP/1.1 200"), "{response}");
            second = Some(shown);
            break;
        }
    }
    let second = second.expect("the renewed certificate was loaded");
    assert_ne!(second, first.to_vec());

    // A plain-HTTP client gets no response (its bytes are not a TLS handshake).
    let mut plain = TcpStream::connect(addr).await.unwrap();
    plain
        .write_all(b"GET /hello HTTP/1.1\r\nHost: localhost\r\n\r\n")
        .await
        .unwrap();
    let mut buf = Vec::new();
    let _ = tokio::time::timeout(Duration::from_secs(5), plain.read_to_end(&mut buf)).await;
    assert!(
        !String::from_utf8_lossy(&buf).contains("hello over tls"),
        "plain HTTP must not be served on a TLS port"
    );

    cancel.cancel();
    let _ = std::fs::remove_dir_all(&dir);
    let _ = std::fs::remove_dir_all(&other_dir);
}
