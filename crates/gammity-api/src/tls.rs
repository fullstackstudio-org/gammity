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
use axum::serve::Listener;

use crate::conn_limit::{Cap, Permitted};
use rustls::ServerConfig;
use rustls::client::ResolvesClientCert;
use rustls::crypto::ring::default_provider;
use rustls::pki_types::UnixTime;
use rustls::pki_types::pem::PemObject;
use rustls::pki_types::{CertificateDer, PrivateKeyDer};
use rustls::server::danger::ClientCertVerifier;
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

/// Told about a renewed certificate that could not be loaded (the message says why).
#[derive(Clone)]
struct ReloadHook(Arc<dyn Fn(&str) + Send + Sync>);

impl fmt::Debug for ReloadHook {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("ReloadHook")
    }
}

/// The certificate and key of one listener, reloadable.
#[derive(Debug, Clone)]
pub struct TlsServer {
    cert: PathBuf,
    key: PathBuf,
    resolver: Arc<Resolver>,
    config: Arc<ServerConfig>,
    signature: Arc<ArcSwap<Signature>>,
    poll: Duration,
    on_reload_error: Option<ReloadHook>,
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

/// The certificates of a CA file (PEM).
fn load_roots(ca: &Path) -> Result<rustls::RootCertStore, String> {
    let mut roots = rustls::RootCertStore::empty();
    for cert in CertificateDer::pem_file_iter(ca)
        .map_err(|e| format!("cannot read the CA {}: {e}", ca.display()))?
    {
        let cert = cert.map_err(|e| format!("invalid CA {}: {e}", ca.display()))?;
        roots
            .add(cert)
            .map_err(|e| format!("unusable CA {}: {e}", ca.display()))?;
    }
    if roots.is_empty() {
        return Err(format!("{} holds no PEM certificate", ca.display()));
    }
    Ok(roots)
}

/// A verifier that accepts client certificates chaining to `roots`.
fn client_verifier(
    roots: rustls::RootCertStore,
    ca: &Path,
) -> Result<Arc<dyn ClientCertVerifier>, String> {
    rustls::server::WebPkiClientVerifier::builder_with_provider(
        Arc::new(roots),
        Arc::new(default_provider()),
    )
    .build()
    .map_err(|e| format!("cannot use the CA {}: {e}", ca.display()))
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
            on_reload_error: None,
        })
    }

    /// Calls `hook` with the reason whenever a renewed pair cannot be loaded (the previous
    /// certificate stays in use), for the `listener_failed` alert.
    #[must_use]
    pub fn with_reload_hook(mut self, hook: impl Fn(&str) + Send + Sync + 'static) -> Self {
        self.on_reload_error = Some(ReloadHook(Arc::new(hook)));
        self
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
        let verifier = client_verifier(load_roots(ca)?, ca)?;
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
                    Ok(Err(e)) => {
                        tracing::warn!(
                            cert = %server.cert.display(),
                            "TLS certificate not reloaded, the previous one stays in use: {e}"
                        );
                        if let Some(hook) = &server.on_reload_error {
                            (hook.0)(&e);
                        }
                    }
                    Err(_) => {}
                }
            }
        });
    }
}

/// Presents the client certificate that is current at the moment of a handshake.
struct ClientResolver {
    current: ArcSwap<CertifiedKey>,
}

impl fmt::Debug for ClientResolver {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("ClientResolver")
    }
}

impl ResolvesClientCert for ClientResolver {
    fn resolve(
        &self,
        _root_hint_subjects: &[&[u8]],
        _sigschemes: &[rustls::SignatureScheme],
    ) -> Option<Arc<CertifiedKey>> {
        Some(self.current.load_full())
    }

    fn has_certs(&self) -> bool {
        true
    }
}

/// The client certificate of a mutual-TLS peer client (`cluster.tls`), reloadable like a
/// listener's certificate. A renewed pair is used only when it chains to the configured CA
/// (exactly the check the peers' listeners make), so a certificate of another CA never
/// replaces a working one.
#[derive(Clone)]
pub struct TlsClientCert {
    cert: PathBuf,
    key: PathBuf,
    resolver: Arc<ClientResolver>,
    verifier: Arc<dyn ClientCertVerifier>,
    config: Arc<rustls::ClientConfig>,
    signature: Arc<ArcSwap<Signature>>,
    poll: Duration,
}

impl fmt::Debug for TlsClientCert {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("TlsClientCert")
            .field("cert", &self.cert)
            .field("key", &self.key)
            .finish_non_exhaustive()
    }
}

impl TlsClientCert {
    /// Loads the PEM files: the client presents `cert` and trusts servers that chain to `ca`.
    /// The error is a message for people.
    pub fn load(
        cert: impl Into<PathBuf>,
        key: impl Into<PathBuf>,
        ca: impl AsRef<Path>,
    ) -> Result<Self, String> {
        let cert = cert.into();
        let key = key.into();
        let ca = ca.as_ref();
        let sig = signature(&[&cert, &key]);
        let roots = load_roots(ca)?;
        let verifier = client_verifier(roots.clone(), ca)?;
        let certified = load_certified(&cert, &key)?;
        check_chain(verifier.as_ref(), &certified)?;
        let resolver = Arc::new(ClientResolver {
            current: ArcSwap::from_pointee(certified),
        });
        let mut config = rustls::ClientConfig::builder_with_provider(Arc::new(default_provider()))
            .with_safe_default_protocol_versions()
            .map_err(|e| format!("no usable TLS protocol version: {e}"))?
            .with_root_certificates(roots)
            .with_client_cert_resolver(Arc::clone(&resolver) as Arc<dyn ResolvesClientCert>);
        config.alpn_protocols = vec![b"http/1.1".to_vec()];
        Ok(Self {
            cert,
            key,
            resolver,
            verifier,
            config: Arc::new(config),
            signature: Arc::new(ArcSwap::from_pointee(sig)),
            poll: RELOAD_POLL,
        })
    }

    /// The rustls configuration for the HTTP client (it follows reloads).
    #[must_use]
    pub fn client_config(&self) -> rustls::ClientConfig {
        (*self.config).clone()
    }

    /// Looks at the files this often instead of every [`RELOAD_POLL`].
    #[must_use]
    pub fn with_reload_interval(mut self, poll: Duration) -> Self {
        self.poll = poll.max(Duration::from_millis(10));
        self
    }

    /// The certificate presented now (end entity first).
    #[must_use]
    pub fn current_chain(&self) -> Vec<CertificateDer<'static>> {
        self.resolver.current.load().cert.clone()
    }

    /// Reloads the pair when the files changed. Returns whether a new certificate is in use
    /// now; a failure (unreadable, mismatched, or not chaining to the CA) is an error message
    /// and leaves the old certificate in place.
    pub fn reload_if_changed(&self) -> Result<bool, String> {
        let now = signature(&[&self.cert, &self.key]);
        if now == **self.signature.load() {
            return Ok(false);
        }
        self.signature.store(Arc::new(now));
        let certified = load_certified(&self.cert, &self.key)?;
        check_chain(self.verifier.as_ref(), &certified)?;
        self.resolver.current.store(Arc::new(certified));
        Ok(true)
    }

    /// Looks at the files every poll interval and loads a renewed pair, until `cancel` fires.
    pub fn watch(&self, cancel: CancellationToken) {
        let this = self.clone();
        tokio::spawn(async move {
            let mut tick = tokio::time::interval(this.poll);
            tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
            loop {
                tokio::select! {
                    () = cancel.cancelled() => return,
                    _ = tick.tick() => {}
                }
                let probe = this.clone();
                match tokio::task::spawn_blocking(move || probe.reload_if_changed()).await {
                    Ok(Ok(true)) => tracing::info!(
                        cert = %this.cert.display(),
                        "TLS client certificate reloaded"
                    ),
                    Ok(Ok(false)) | Err(_) => {}
                    Ok(Err(e)) => tracing::warn!(
                        cert = %this.cert.display(),
                        "TLS client certificate not reloaded, the previous one stays in use: {e}"
                    ),
                }
            }
        });
    }
}

/// Whether `certified` chains to the CA of `verifier` as a client certificate.
fn check_chain(verifier: &dyn ClientCertVerifier, certified: &CertifiedKey) -> Result<(), String> {
    let (end, intermediates) = certified
        .cert
        .split_first()
        .ok_or_else(|| "the certificate file holds no certificate".to_owned())?;
    verifier
        .verify_client_cert(end, intermediates, UnixTime::now())
        .map(|_| ())
        .map_err(|e| format!("the certificate is not valid for the configured CA: {e}"))
}

/// The verified client certificate (end entity) of a mutual-TLS connection, as a request
/// extension. Only listeners that demand client certificates (`cluster.tls`) set it.
#[derive(Debug, Clone)]
pub struct PeerCertificate(pub Arc<CertificateDer<'static>>);

impl PeerCertificate {
    /// Whether the certificate names `id` as a DNS subject alternative name: a node's
    /// certificate must carry its node id, so a node cannot use its certificate to claim
    /// another node's id.
    #[must_use]
    pub fn names(&self, id: &str) -> bool {
        let Ok(name) = rustls::pki_types::ServerName::try_from(id) else {
            return false;
        };
        webpki::EndEntityCert::try_from(self.0.as_ref())
            .is_ok_and(|cert| cert.verify_is_valid_for_subject_name(&name).is_ok())
    }
}

/// What a TLS connection tells the router: the client address and, with mutual TLS, the
/// client certificate.
#[derive(Debug, Clone)]
struct TlsConnInfo {
    addr: SocketAddr,
    peer: Option<Arc<CertificateDer<'static>>>,
}

type TlsIo = Permitted<TlsStream<tokio::net::TcpStream>>;

impl axum::extract::connect_info::Connected<axum::serve::IncomingStream<'_, TlsListener>>
    for TlsConnInfo
{
    fn connect_info(stream: axum::serve::IncomingStream<'_, TlsListener>) -> Self {
        let peer = stream
            .io()
            .get_ref()
            .get_ref()
            .1
            .peer_certificates()
            .and_then(|c| c.first())
            .map(|c| Arc::new(c.clone().into_owned()));
        Self {
            addr: *stream.remote_addr(),
            peer,
        }
    }
}

/// Puts the parts of [`TlsConnInfo`] where the handlers look: `ConnectInfo<SocketAddr>` and
/// [`PeerCertificate`].
async fn split_conn_info(mut request: axum::extract::Request) -> axum::extract::Request {
    let info = request
        .extensions()
        .get::<axum::extract::ConnectInfo<TlsConnInfo>>()
        .map(|c| c.0.clone());
    if let Some(info) = info {
        request
            .extensions_mut()
            .insert(axum::extract::ConnectInfo(info.addr));
        if let Some(cert) = info.peer {
            request.extensions_mut().insert(PeerCertificate(cert));
        }
    }
    request
}

/// The accepted, handshaken connections of one TLS listener.
struct TlsListener {
    ready: mpsc::Receiver<(TlsIo, SocketAddr)>,
    local: SocketAddr,
}

impl Listener for TlsListener {
    type Io = TlsIo;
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

/// Accepts TCP connections and runs their TLS handshakes in tasks of their own; a connection
/// over the cap of `cap` is closed before its handshake.
fn accept_loop(
    tcp: TcpListener,
    acceptor: TlsAcceptor,
    ready: mpsc::Sender<(TlsIo, SocketAddr)>,
    cap: Cap,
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
            let Ok(permit) = cap.admit() else {
                continue;
            };
            crate::tune_connection(&mut stream);
            let acceptor = acceptor.clone();
            let ready = ready.clone();
            tokio::spawn(async move {
                match tokio::time::timeout(HANDSHAKE_TIMEOUT, acceptor.accept(stream)).await {
                    Ok(Ok(tls)) => {
                        let _ = ready.send((Permitted::new(tls, permit), peer)).await;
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
    serve_tls_limited(listener, cancel, app, tls, None).await
}

/// Like [`serve_tls`], closing new connections at once while `max_connections` are open
/// (the peer listeners use it).
pub async fn serve_tls_limited(
    listener: TcpListener,
    cancel: CancellationToken,
    app: Router,
    tls: TlsServer,
    max_connections: Option<usize>,
) -> io::Result<()> {
    let local = listener.local_addr()?;
    tls.spawn_watcher(cancel.clone());
    let (tx, rx) = mpsc::channel(READY_QUEUE);
    accept_loop(
        listener,
        TlsAcceptor::from(Arc::clone(&tls.config)),
        tx,
        Cap::new(max_connections),
        cancel.clone(),
    );
    let tls_listener = TlsListener { ready: rx, local };
    let app = app
        .layer(axum::middleware::map_request(split_conn_info))
        .layer(axum::Extension(crate::router::ListenerAddr(local)))
        .layer(axum::Extension(ListenerTls));
    let service = app.into_make_service_with_connect_info::<TlsConnInfo>();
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

    /// A CA as (issuer, PEM).
    fn ca() -> (rcgen::Issuer<'static, rcgen::KeyPair>, String) {
        use rcgen::{BasicConstraints, CertificateParams, IsCa, KeyPair, KeyUsagePurpose};
        let mut params = CertificateParams::new(Vec::<String>::new()).unwrap();
        params.is_ca = IsCa::Ca(BasicConstraints::Unconstrained);
        params.key_usages = vec![
            KeyUsagePurpose::KeyCertSign,
            KeyUsagePurpose::DigitalSignature,
        ];
        let key = KeyPair::generate().unwrap();
        let cert = params.self_signed(&key).unwrap();
        let pem = cert.pem();
        (rcgen::Issuer::new(params, key), pem)
    }

    /// A node certificate issued by `issuer` for `names`, as (cert PEM, key PEM).
    fn issued(issuer: &rcgen::Issuer<'static, rcgen::KeyPair>, names: &[&str]) -> (String, String) {
        use rcgen::{CertificateParams, ExtendedKeyUsagePurpose, KeyPair};
        let mut params =
            CertificateParams::new(names.iter().map(|n| (*n).to_owned()).collect::<Vec<_>>())
                .unwrap();
        params.extended_key_usages = vec![
            ExtendedKeyUsagePurpose::ServerAuth,
            ExtendedKeyUsagePurpose::ClientAuth,
        ];
        let key = KeyPair::generate().unwrap();
        let cert = params.signed_by(&key, issuer).unwrap();
        (cert.pem(), key.serialize_pem())
    }

    #[test]
    fn a_renewed_client_certificate_is_used_and_one_of_another_ca_refused() {
        let d = dir("client");
        let (issuer, ca_pem) = ca();
        let (other_issuer, _) = ca();
        let ca_path = d.join("ca.pem");
        let cert_path = d.join("n0.pem");
        let key_path = d.join("n0.key");
        std::fs::write(&ca_path, &ca_pem).unwrap();
        let (cert, key) = issued(&issuer, &["n0"]);
        std::fs::write(&cert_path, &cert).unwrap();
        std::fs::write(&key_path, &key).unwrap();
        let client = TlsClientCert::load(&cert_path, &key_path, &ca_path).unwrap();
        let first = client.current_chain();
        assert_eq!(client.reload_if_changed(), Ok(false));

        // A renewal from the same CA is picked up.
        let (cert2, key2) = issued(&issuer, &["n0"]);
        std::fs::write(&key_path, &key2).unwrap();
        std::fs::write(&cert_path, format!("{cert2}\n")).unwrap();
        assert_eq!(client.reload_if_changed(), Ok(true));
        let second = client.current_chain();
        assert_ne!(first[0], second[0]);

        // A certificate of another CA is refused and the renewed one stays.
        let (cert3, key3) = issued(&other_issuer, &["n0"]);
        std::fs::write(&key_path, &key3).unwrap();
        std::fs::write(&cert_path, &cert3).unwrap();
        let e = client.reload_if_changed().unwrap_err();
        assert!(e.contains("configured CA"), "{e}");
        assert_eq!(client.current_chain()[0], second[0]);
        // And such a pair does not even load.
        assert!(TlsClientCert::load(&cert_path, &key_path, &ca_path).is_err());
        let _ = std::fs::remove_dir_all(&d);
    }

    #[tokio::test]
    async fn the_mtls_listener_refuses_a_client_of_another_ca() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let d = dir("mtls");
        let (issuer, ca_pem) = ca();
        let (other_issuer, other_pem) = ca();
        std::fs::write(d.join("ca.pem"), &ca_pem).unwrap();
        std::fs::write(d.join("other.pem"), &other_pem).unwrap();
        for (name, iss) in [("srv", &issuer), ("good", &issuer), ("bad", &other_issuer)] {
            let (c, k) = issued(iss, &["localhost", name]);
            std::fs::write(d.join(format!("{name}.pem")), c).unwrap();
            std::fs::write(d.join(format!("{name}.key")), k).unwrap();
        }
        let server =
            TlsServer::load_mtls(d.join("srv.pem"), d.join("srv.key"), d.join("ca.pem")).unwrap();
        let acceptor = TlsAcceptor::from(Arc::clone(&server.config));
        let tcp = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = tcp.local_addr().unwrap();
        let accepted = tokio::spawn(async move {
            let mut results = Vec::new();
            for _ in 0..2 {
                let (s, _) = tcp.accept().await.unwrap();
                let r = acceptor.accept(s).await;
                results.push(match r {
                    Ok(mut tls) => {
                        let names = tls
                            .get_ref()
                            .1
                            .peer_certificates()
                            .and_then(|c| c.first())
                            .map(|c| PeerCertificate(Arc::new(c.clone().into_owned())));
                        let _ = tls.write_all(b"ok").await;
                        let _ = tls.shutdown().await;
                        names.map(|p| (p.names("good"), p.names("bad"), p.names("srv")))
                    }
                    Err(_) => None,
                });
            }
            results
        });
        // The good client trusts the server's CA; the bad one is set up to trust it as well,
        // but presents a certificate of another CA (built without the chain check).
        for name in ["good", "bad"] {
            let mut roots = rustls::RootCertStore::empty();
            for c in CertificateDer::pem_file_iter(d.join("ca.pem")).unwrap() {
                roots.add(c.unwrap()).unwrap();
            }
            let chain: Vec<CertificateDer<'static>> =
                CertificateDer::pem_file_iter(d.join(format!("{name}.pem")))
                    .unwrap()
                    .collect::<Result<_, _>>()
                    .unwrap();
            let key = PrivateKeyDer::from_pem_file(d.join(format!("{name}.key"))).unwrap();
            let config = rustls::ClientConfig::builder_with_provider(Arc::new(default_provider()))
                .with_safe_default_protocol_versions()
                .unwrap()
                .with_root_certificates(roots)
                .with_client_auth_cert(chain, key)
                .unwrap();
            let connector = tokio_rustls::TlsConnector::from(Arc::new(config));
            let s = tokio::net::TcpStream::connect(addr).await.unwrap();
            let sni = rustls::pki_types::ServerName::try_from("localhost").unwrap();
            if let Ok(mut tls) = connector.connect(sni, s).await {
                let mut buf = Vec::new();
                let _ = tls.read_to_end(&mut buf).await;
            }
        }
        let results = accepted.await.unwrap();
        assert_eq!(results[0], Some((true, false, false)), "good client");
        assert_eq!(results[1], None, "a client of another CA must be refused");
        let _ = std::fs::remove_dir_all(&d);
    }
}
