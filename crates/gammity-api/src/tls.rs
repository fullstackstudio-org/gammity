//! Native TLS for HTTP listeners (`http.listeners[].tls`), with rustls.
//!
//! [`TlsServer::load`] reads the certificate chain and the private key (PEM files) and fails
//! with a message for people when they are missing or do not match. [`serve_tls`] then
//! serves a router over TLS: connections are accepted and their handshakes run in tasks of
//! their own (a slow client cannot hold up the others), completed connections are handed to
//! the same server code as plain HTTP.
//!
//! The certificate is not fixed for the life of the listener: a watcher task looks at the
//! two files every [`RELOAD_POLL`] (the modification time and size, following symlinks, so
//! the symlink swaps of certbot and cert-manager count too) and loads the new pair when they
//! changed. A pair that does not load or does not match is refused and the old certificate
//! stays in use, so a half-written renewal never takes the listener down. New connections
//! use the new certificate at once; open ones keep theirs.
//!
//! Only HTTP/1.1 is offered (ALPN `http/1.1`): the dashboard's WebSocket and the long-lived
//! media responses rely on it.

use std::fmt;
use std::io;
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, SystemTime};

use arc_swap::ArcSwap;
use axum::Router;
use axum::serve::{Listener, ListenerExt};
use rustls::ServerConfig;
use rustls::crypto::ring::default_provider;
use rustls::pki_types::pem::PemObject;
use rustls::pki_types::{CertificateDer, PrivateKeyDer};
use rustls::server::{ClientHello, ResolvesServerCert};
use rustls::sign::CertifiedKey;
use tokio::net::TcpListener;
use tokio::sync::mpsc;
use tokio_rustls::TlsAcceptor;
use tokio_rustls::server::TlsStream;
use tokio_util::sync::CancellationToken;

/// How often the certificate files are looked at.
pub const RELOAD_POLL: Duration = Duration::from_secs(5);

/// Longest a TLS handshake may take.
const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(10);

/// Handshakes that completed but were not picked up by the server yet.
const READY_QUEUE: usize = 128;

/// Marks the requests of a listener that speaks TLS itself (the session cookie gets `Secure`).
#[derive(Debug, Clone, Copy)]
pub(crate) struct ListenerTls;

/// Serves the certificate that is current at the moment of a handshake.
struct Resolver {
    current: ArcSwap<CertifiedKey>,
}

impl fmt::Debug for Resolver {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Resolver")
    }
}

impl ResolvesServerCert for Resolver {
    fn resolve(&self, _client_hello: ClientHello<'_>) -> Option<Arc<CertifiedKey>> {
        Some(self.current.load_full())
    }
}

/// What identifies a version of a file.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Signature(Vec<Option<(SystemTime, u64)>>);

/// The certificate and key of one listener, reloadable.
#[derive(Debug, Clone)]
pub struct TlsServer {
    cert: PathBuf,
    key: PathBuf,
    resolver: Arc<Resolver>,
    config: Arc<ServerConfig>,
    signature: Arc<ArcSwap<Signature>>,
    poll: Duration,
}

/// Reads a certificate chain and a private key and checks that they belong together.
fn load_certified(cert: &Path, key: &Path) -> Result<CertifiedKey, String> {
    let chain: Vec<CertificateDer<'static>> = CertificateDer::pem_file_iter(cert)
        .map_err(|e| format!("cannot read the certificate {}: {e}", cert.display()))?
        .collect::<Result<_, _>>()
        .map_err(|e| format!("invalid certificate {}: {e}", cert.display()))?;
    if chain.is_empty() {
        return Err(format!(
            "{} holds no PEM certificate (expected -----BEGIN CERTIFICATE-----)",
            cert.display()
        ));
    }
    let key_der = PrivateKeyDer::from_pem_file(key)
        .map_err(|e| format!("cannot read the private key {}: {e}", key.display()))?;
    let certified = CertifiedKey::from_der(chain, key_der, &default_provider())
        .map_err(|e| format!("the private key does not work with the certificate: {e}"))?;
    certified
        .keys_match()
        .map_err(|e| format!("the private key does not match the certificate: {e}"))?;
    Ok(certified)
}

fn signature(paths: &[&Path]) -> Signature {
    Signature(
        paths
            .iter()
            .map(|p| {
                std::fs::metadata(p)
                    .ok()
                    .map(|m| (m.modified().unwrap_or(SystemTime::UNIX_EPOCH), m.len()))
            })
            .collect(),
    )
}

impl TlsServer {
    /// Loads the PEM files. The error is a message for people.
    pub fn load(cert: impl Into<PathBuf>, key: impl Into<PathBuf>) -> Result<Self, String> {
        let cert = cert.into();
        let key = key.into();
        let sig = signature(&[&cert, &key]);
        let certified = load_certified(&cert, &key)?;
        let resolver = Arc::new(Resolver {
            current: ArcSwap::from_pointee(certified),
        });
        let mut config = ServerConfig::builder_with_provider(Arc::new(default_provider()))
            .with_safe_default_protocol_versions()
            .map_err(|e| format!("no usable TLS protocol version: {e}"))?
            .with_no_client_auth()
            .with_cert_resolver(Arc::clone(&resolver) as Arc<dyn ResolvesServerCert>);
        config.alpn_protocols = vec![b"http/1.1".to_vec()];
        Ok(Self {
            cert,
            key,
            resolver,
            config: Arc::new(config),
            signature: Arc::new(ArcSwap::from_pointee(sig)),
            poll: RELOAD_POLL,
        })
    }

    /// Loads the PEM files for a listener with the `cluster` role under `cluster.tls`: it
    /// presents `cert` and demands a client certificate that chains to `ca` (mutual TLS,
    /// AD-45). The certificate is reloaded like that of other listeners; the CA is read once.
    pub fn load_mtls(
        cert: impl Into<PathBuf>,
        key: impl Into<PathBuf>,
        ca: impl AsRef<Path>,
    ) -> Result<Self, String> {
        let mut server = Self::load(cert, key)?;
        let ca = ca.as_ref();
        let mut roots = rustls::RootCertStore::empty();
        for cert in CertificateDer::pem_file_iter(ca)
            .map_err(|e| format!("cannot read the cluster CA {}: {e}", ca.display()))?
        {
            let cert = cert.map_err(|e| format!("invalid cluster CA {}: {e}", ca.display()))?;
            roots
                .add(cert)
                .map_err(|e| format!("unusable cluster CA {}: {e}", ca.display()))?;
        }
        if roots.is_empty() {
            return Err(format!("{} holds no PEM certificate", ca.display()));
        }
        let provider = Arc::new(default_provider());
        let verifier =
            rustls::server::WebPkiClientVerifier::builder_with_provider(Arc::new(roots), provider)
                .build()
                .map_err(|e| format!("cannot use the cluster CA {}: {e}", ca.display()))?;
        let mut config = ServerConfig::builder_with_provider(Arc::new(default_provider()))
            .with_safe_default_protocol_versions()
            .map_err(|e| format!("no usable TLS protocol version: {e}"))?
            .with_client_cert_verifier(verifier)
            .with_cert_resolver(Arc::clone(&server.resolver) as Arc<dyn ResolvesServerCert>);
        config.alpn_protocols = vec![b"http/1.1".to_vec()];
        server.config = Arc::new(config);
        Ok(server)
    }

    /// Looks at the files this often instead of every [`RELOAD_POLL`].
    #[must_use]
    pub fn with_reload_interval(mut self, poll: Duration) -> Self {
        self.poll = poll.max(Duration::from_millis(10));
        self
    }

    /// Reloads the certificate when the files changed. Returns whether a new certificate is
    /// in use now; a failure is an error message and leaves the old certificate in place.
    pub fn reload_if_changed(&self) -> Result<bool, String> {
        let now = signature(&[&self.cert, &self.key]);
        if now == **self.signature.load() {
            return Ok(false);
        }
        // Remember the attempt either way: a broken pair is reported once, not every poll,
        // and retried as soon as a file changes again.
        self.signature.store(Arc::new(now));
        let certified = load_certified(&self.cert, &self.key)?;
        self.resolver.current.store(Arc::new(certified));
        Ok(true)
    }

    /// A TLS acceptor with this certificate (reloaded like the HTTP listeners') that offers
    /// no ALPN protocol: for RTMPS listeners. Call [`TlsServer::watch`] to follow renewals.
    pub fn acceptor_without_alpn(&self) -> Result<TlsAcceptor, String> {
        let config = ServerConfig::builder_with_provider(Arc::new(default_provider()))
            .with_safe_default_protocol_versions()
            .map_err(|e| format!("no usable TLS protocol version: {e}"))?
            .with_no_client_auth()
            .with_cert_resolver(Arc::clone(&self.resolver) as Arc<dyn ResolvesServerCert>);
        Ok(TlsAcceptor::from(Arc::new(config)))
    }

    /// Looks at the certificate files every poll interval and loads a renewed pair, until
    /// `cancel` fires.
    pub fn watch(&self, cancel: CancellationToken) {
        self.spawn_watcher(cancel);
    }

    fn spawn_watcher(&self, cancel: CancellationToken) {
        let server = self.clone();
        tokio::spawn(async move {
            let mut tick = tokio::time::interval(server.poll);
            tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
            loop {
                tokio::select! {
                    () = cancel.cancelled() => return,
                    _ = tick.tick() => {}
                }
                let this = server.clone();
                match tokio::task::spawn_blocking(move || this.reload_if_changed()).await {
                    Ok(Ok(true)) => tracing::info!(
                        cert = %server.cert.display(),
                        "TLS certificate reloaded"
                    ),
                    Ok(Ok(false)) => {}
                    Ok(Err(e)) => tracing::warn!(
                        cert = %server.cert.display(),
                        "TLS certificate not reloaded, the previous one stays in use: {e}"
                    ),
                    Err(_) => {}
                }
            }
        });
    }
}

/// The accepted, handshaken connections of one TLS listener.
struct TlsListener {
    ready: mpsc::Receiver<(TlsStream<tokio::net::TcpStream>, SocketAddr)>,
    local: SocketAddr,
}

impl Listener for TlsListener {
    type Io = TlsStream<tokio::net::TcpStream>;
    type Addr = SocketAddr;

    async fn accept(&mut self) -> (Self::Io, Self::Addr) {
        // The accept task owns the socket; when it ended (shutdown) nothing arrives anymore.
        match self.ready.recv().await {
            Some(c) => c,
            None => std::future::pending().await,
        }
    }

    fn local_addr(&self) -> io::Result<Self::Addr> {
        Ok(self.local)
    }
}

/// Accepts TCP connections and runs their TLS handshakes in tasks of their own.
fn accept_loop(
    tcp: TcpListener,
    acceptor: TlsAcceptor,
    ready: mpsc::Sender<(TlsStream<tokio::net::TcpStream>, SocketAddr)>,
    cancel: CancellationToken,
) {
    tokio::spawn(async move {
        loop {
            let (mut stream, peer) = tokio::select! {
                () = cancel.cancelled() => return,
                // The server side is gone.
                () = ready.closed() => return,
                accepted = tcp.accept() => match accepted {
                    Ok(c) => c,
                    Err(e) => {
                        // Out of descriptors and the like: wait a moment instead of spinning.
                        tracing::warn!("accept failed: {e}");
                        tokio::time::sleep(Duration::from_millis(100)).await;
                        continue;
                    }
                },
            };
            crate::tune_connection(&mut stream);
            let acceptor = acceptor.clone();
            let ready = ready.clone();
            tokio::spawn(async move {
                match tokio::time::timeout(HANDSHAKE_TIMEOUT, acceptor.accept(stream)).await {
                    Ok(Ok(tls)) => {
                        let _ = ready.send((tls, peer)).await;
                    }
                    Ok(Err(e)) => tracing::debug!(%peer, "TLS handshake failed: {e}"),
                    Err(_) => tracing::debug!(%peer, "TLS handshake timed out"),
                }
            });
        }
    });
}

/// Serves `app` over TLS on `listener` until `cancel` fires, like [`crate::serve_router`]
/// does for plain HTTP, with the certificate of `tls` (reloaded when its files change).
pub async fn serve_tls(
    listener: TcpListener,
    cancel: CancellationToken,
    app: Router,
    tls: TlsServer,
) -> io::Result<()> {
    let local = listener.local_addr()?;
    tls.spawn_watcher(cancel.clone());
    let (tx, rx) = mpsc::channel(READY_QUEUE);
    accept_loop(
        listener,
        TlsAcceptor::from(Arc::clone(&tls.config)),
        tx,
        cancel.clone(),
    );
    let tls_listener = TlsListener { ready: rx, local }.tap_io(|_| {});
    let app = app
        .layer(axum::Extension(crate::router::ListenerAddr(local)))
        .layer(axum::Extension(ListenerTls));
    let service = app.into_make_service_with_connect_info::<SocketAddr>();
    let shutdown = cancel.clone();
    let server = axum::serve(tls_listener, service).with_graceful_shutdown(async move {
        shutdown.cancelled().await;
    });
    crate::drain(server, &cancel).await
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;
    use std::io::Write;

    use rcgen::{CertifiedKey as GeneratedKey, generate_simple_self_signed};

    /// A self-signed certificate for `localhost`, as PEM texts.
    pub(crate) fn self_signed(names: &[&str]) -> (String, String) {
        let GeneratedKey { cert, signing_key } =
            generate_simple_self_signed(names.iter().map(|n| (*n).to_owned()).collect::<Vec<_>>())
                .unwrap();
        (cert.pem(), signing_key.serialize_pem())
    }

    fn dir(tag: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("gammity-tls-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    #[test]
    fn missing_garbage_and_mismatched_files_are_refused() {
        let d = dir("load");
        let (cert, key) = self_signed(&["localhost"]);
        let (_, other_key) = self_signed(&["other.test"]);
        let cert_path = d.join("cert.pem");
        let key_path = d.join("key.pem");
        assert!(TlsServer::load(&cert_path, &key_path).is_err(), "missing");
        std::fs::write(&cert_path, "not pem").unwrap();
        std::fs::write(&key_path, &key).unwrap();
        let e = TlsServer::load(&cert_path, &key_path).unwrap_err();
        assert!(e.contains("PEM certificate"), "{e}");
        std::fs::write(&cert_path, &cert).unwrap();
        std::fs::write(&key_path, &other_key).unwrap();
        let e = TlsServer::load(&cert_path, &key_path).unwrap_err();
        assert!(e.contains("match"), "{e}");
        std::fs::write(&key_path, &key).unwrap();
        assert!(TlsServer::load(&cert_path, &key_path).is_ok());
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn a_changed_pair_is_loaded_and_a_broken_one_is_refused() {
        let d = dir("reload");
        let (cert, key) = self_signed(&["localhost"]);
        let cert_path = d.join("cert.pem");
        let key_path = d.join("key.pem");
        std::fs::write(&cert_path, &cert).unwrap();
        std::fs::write(&key_path, &key).unwrap();
        let server = TlsServer::load(&cert_path, &key_path).unwrap();
        let first = server.resolver.current.load_full();
        assert_eq!(server.reload_if_changed(), Ok(false), "nothing changed");

        // A renewal: new files.
        let (cert2, key2) = self_signed(&["localhost"]);
        std::fs::write(&key_path, &key2).unwrap();
        let mut f = std::fs::File::create(&cert_path).unwrap();
        f.write_all(cert2.as_bytes()).unwrap();
        f.write_all(b"\n").unwrap();
        drop(f);
        assert_eq!(server.reload_if_changed(), Ok(true));
        let second = server.resolver.current.load_full();
        assert!(!Arc::ptr_eq(&first, &second));
        assert_ne!(first.cert[0], second.cert[0]);

        // A broken pair keeps the working certificate; the same broken pair is not retried.
        let (_, wrong_key) = self_signed(&["x.test"]);
        std::fs::write(&key_path, &wrong_key).unwrap();
        assert!(server.reload_if_changed().is_err());
        assert!(Arc::ptr_eq(&second, &server.resolver.current.load_full()));
        assert_eq!(server.reload_if_changed(), Ok(false));
        let _ = std::fs::remove_dir_all(&d);
    }
}
