//! The HTTPS client of the key providers: rustls only, `https://` only, no redirects,
//! bounded answers, a timeout per request, retries with a growing pause, and optional
//! mutual TLS. Errors never contain a request body, a header value or a query string (they
//! may carry credentials).

use std::sync::Arc;
use std::time::Duration;

use reqwest::header::{HeaderMap, HeaderName, HeaderValue};
use reqwest::{Client, Method, StatusCode, Url};
use rustls::pki_types::pem::PemObject as _;
use rustls::pki_types::{CertificateDer, PrivateKeyDer};

/// Largest answer of a key server that is read.
pub const MAX_ANSWER: usize = 1024 * 1024;

/// Why a request to a key server failed. The message never holds a credential.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FetchError {
    /// For people (logs, the provider status).
    pub message: String,
    /// The server refused the credentials (401, 403): retrying does not help.
    pub auth: bool,
    /// A retry may succeed (connection error, timeout, 408, 429, 5xx).
    pub retryable: bool,
}

impl FetchError {
    /// A failure that a retry will not fix (a broken answer, a 4xx).
    pub fn fatal(message: impl Into<String>) -> Self {
        Self {
            message: message.into(),
            auth: false,
            retryable: false,
        }
    }

    /// A failure that a retry may fix.
    pub fn transient(message: impl Into<String>) -> Self {
        Self {
            message: message.into(),
            auth: false,
            retryable: true,
        }
    }
}

impl std::fmt::Display for FetchError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.message)
    }
}

/// TLS of a key server connection: an extra CA and a client certificate (PEM, already read).
#[derive(Default)]
pub struct TlsMaterial {
    /// CA certificates that replace the system's trust store.
    pub ca: Vec<CertificateDer<'static>>,
    /// Client certificate chain and key (mutual TLS).
    pub client: Option<(Vec<CertificateDer<'static>>, PrivateKeyDer<'static>)>,
}

impl std::fmt::Debug for TlsMaterial {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("TlsMaterial")
            .field("ca", &self.ca.len())
            .field("client", &self.client.is_some())
            .finish()
    }
}

impl TlsMaterial {
    /// Reads the PEM files of a provider's `tls`.
    ///
    /// # Errors
    ///
    /// A file cannot be read or holds no certificate (or no key).
    pub fn load(tls: &gammity_config::model::ProviderTls) -> Result<Self, String> {
        let mut m = Self::default();
        if let Some(path) = &tls.ca {
            m.ca = read_certs(path, "tls.ca")?;
        }
        if let (Some(cert), Some(key)) = (&tls.cert, &tls.key) {
            warn_if_readable(key);
            let chain = read_certs(cert, "tls.cert")?;
            let key = PrivateKeyDer::from_pem_file(key)
                .map_err(|e| format!("tls.key: cannot read a private key from {key:?}: {e}"))?;
            m.client = Some((chain, key));
        }
        Ok(m)
    }
}

/// Logs a warning when the private key file can be read by the group or by everyone.
fn warn_if_readable(path: &str) {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        if let Ok(meta) = std::fs::metadata(path)
            && meta.permissions().mode() & 0o044 != 0
        {
            tracing::warn!(
                file = %path,
                "the DRM key provider's TLS private key can be read by other users; chmod 600 it"
            );
        }
    }
    #[cfg(not(unix))]
    let _ = path;
}

fn read_certs(path: &str, what: &str) -> Result<Vec<CertificateDer<'static>>, String> {
    let certs: Vec<_> = CertificateDer::pem_file_iter(path)
        .map_err(|e| format!("{what}: cannot read {path:?}: {e}"))?
        .collect::<Result<_, _>>()
        .map_err(|e| format!("{what}: {path:?} is not PEM: {e}"))?;
    if certs.is_empty() {
        return Err(format!("{what}: {path:?} holds no certificate"));
    }
    Ok(certs)
}

/// The rustls client configuration: the platform verifier, or only the given CAs.
fn tls_config(tls: TlsMaterial) -> Result<rustls::ClientConfig, String> {
    crate::push::install_crypto_provider();
    let builder = if tls.ca.is_empty() {
        use rustls_platform_verifier::BuilderVerifierExt as _;
        rustls::ClientConfig::builder()
            .with_platform_verifier()
            .map_err(|e| format!("TLS setup: {e}"))?
    } else {
        let mut roots = rustls::RootCertStore::empty();
        for c in tls.ca {
            roots
                .add(c)
                .map_err(|e| format!("tls.ca: unusable CA certificate: {e}"))?;
        }
        rustls::ClientConfig::builder().with_root_certificates(roots)
    };
    match tls.client {
        Some((chain, key)) => builder
            .with_client_auth_cert(chain, key)
            .map_err(|e| format!("tls: unusable client certificate: {e}")),
        None => Ok(builder.with_no_client_auth()),
    }
}

/// An HTTPS client for one key provider.
#[derive(Debug, Clone)]
pub struct KeyClient {
    client: Client,
    timeout: Duration,
    retries: u32,
    /// Pause before the first retry; doubled per retry (at most 8 s).
    backoff: Duration,
}

/// What a key server answered: status and body (at most [`MAX_ANSWER`] bytes).
pub struct Answer {
    /// The HTTP status.
    pub status: StatusCode,
    /// The body (it may hold content keys: wiped when dropped, never in `Debug`).
    pub body: Vec<u8>,
}

impl std::fmt::Debug for Answer {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Answer")
            .field("status", &self.status)
            .field("bytes", &self.body.len())
            .finish()
    }
}

impl Drop for Answer {
    fn drop(&mut self) {
        use zeroize::Zeroize as _;
        self.body.zeroize();
    }
}

impl KeyClient {
    /// A client with a timeout per request and `retries` retries.
    ///
    /// # Errors
    ///
    /// The TLS material is unusable or the client cannot be built.
    pub fn new(timeout: Duration, retries: u32, tls: TlsMaterial) -> Result<Self, String> {
        let config = tls_config(tls)?;
        let client = Client::builder()
            .user_agent(concat!("gammity/", env!("CARGO_PKG_VERSION")))
            .connect_timeout(timeout)
            .timeout(timeout)
            .redirect(reqwest::redirect::Policy::none())
            .https_only(true)
            .tls_backend_preconfigured(config)
            .build()
            .map_err(|e| format!("cannot build the HTTP client: {}", e.without_url()))?;
        Ok(Self {
            client,
            timeout,
            retries,
            backoff: Duration::from_millis(500),
        })
    }

    /// The same client with another pause before the first retry (tests).
    #[must_use]
    pub fn with_backoff(mut self, backoff: Duration) -> Self {
        self.backoff = backoff;
        self
    }

    /// `POST`s `body` to `url` with `headers`, retrying transient failures. A non-2xx
    /// answer is an error; its body is never part of the message beyond a short, sanitised
    /// excerpt.
    ///
    /// # Errors
    ///
    /// See [`FetchError`].
    pub async fn post(
        &self,
        url: &Url,
        headers: &HeaderMap,
        body: Vec<u8>,
    ) -> Result<Answer, FetchError> {
        self.send(&Method::POST, url, headers, Some(body)).await
    }

    /// `GET`s `url` with `headers`, as [`Self::post`] does.
    ///
    /// # Errors
    ///
    /// See [`FetchError`].
    pub async fn get(&self, url: &Url, headers: &HeaderMap) -> Result<Answer, FetchError> {
        self.send(&Method::GET, url, headers, None).await
    }

    async fn send(
        &self,
        method: &Method,
        url: &Url,
        headers: &HeaderMap,
        body: Option<Vec<u8>>,
    ) -> Result<Answer, FetchError> {
        let mut attempt = 0u32;
        loop {
            let r = self.once(method, url, headers, body.clone()).await;
            match r {
                Ok(a) => return Ok(a),
                Err(e) if e.retryable && attempt < self.retries => {
                    let pause = self
                        .backoff
                        .saturating_mul(1 << attempt.min(4))
                        .min(Duration::from_secs(8));
                    tracing::debug!(error = %e.message, attempt, "key server request failed; retrying");
                    tokio::time::sleep(pause).await;
                    attempt += 1;
                }
                Err(e) => return Err(e),
            }
        }
    }

    async fn once(
        &self,
        method: &Method,
        url: &Url,
        headers: &HeaderMap,
        body: Option<Vec<u8>>,
    ) -> Result<Answer, FetchError> {
        let target = shown(url);
        let mut request = self
            .client
            .request(method.clone(), url.clone())
            .headers(headers.clone());
        if let Some(body) = body {
            request = request.body(body);
        }
        let resp = request.send().await.map_err(|e| {
            let what = if e.is_timeout() {
                format!("no answer within {} s", self.timeout.as_secs())
            } else {
                crate::push::error_chain(&e.without_url())
            };
            FetchError::transient(format!("key server {target}: {what}"))
        })?;
        let status = resp.status();
        if status.is_redirection() {
            return Err(FetchError::fatal(format!(
                "key server {target}: answered a redirect (HTTP {}); redirects are not followed, \
                 configure the final address",
                status.as_u16()
            )));
        }
        let body = read_bounded(resp)
            .await
            .map_err(|m| FetchError::transient(format!("key server {target}: {m}")))?;
        if status == StatusCode::UNAUTHORIZED || status == StatusCode::FORBIDDEN {
            return Err(FetchError {
                message: format!(
                    "key server {target}: the credentials were refused (HTTP {})",
                    status.as_u16()
                ),
                auth: true,
                retryable: false,
            });
        }
        if !status.is_success() {
            let msg = format!(
                "key server {target}: HTTP {}{}",
                status.as_u16(),
                excerpt(&body)
            );
            let retryable = status.is_server_error()
                || status == StatusCode::TOO_MANY_REQUESTS
                || status == StatusCode::REQUEST_TIMEOUT;
            return Err(FetchError {
                message: msg,
                auth: false,
                retryable,
            });
        }
        Ok(Answer { status, body })
    }
}

/// Reads at most [`MAX_ANSWER`] bytes of a body.
async fn read_bounded(mut resp: reqwest::Response) -> Result<Vec<u8>, String> {
    if resp.content_length().is_some_and(|n| n > MAX_ANSWER as u64) {
        return Err(format!("answer larger than {MAX_ANSWER} bytes"));
    }
    let mut out = Vec::new();
    while let Some(chunk) = resp.chunk().await.map_err(|e| {
        format!(
            "answer broken off: {}",
            crate::push::error_chain(&e.without_url())
        )
    })? {
        if out.len() + chunk.len() > MAX_ANSWER {
            return Err(format!("answer larger than {MAX_ANSWER} bytes"));
        }
        out.extend_from_slice(&chunk);
    }
    Ok(out)
}

/// The address for messages: scheme, host, port and path (no query: it may hold a token).
#[must_use]
pub fn shown(url: &Url) -> String {
    let mut u = url.clone();
    let _ = u.set_username("");
    let _ = u.set_password(None);
    u.set_query(None);
    u.set_fragment(None);
    u.to_string()
}

/// A short excerpt of an error answer for the status: printable ASCII only, at most 160
/// characters, and nothing that looks like key material is ever in an error answer, but
/// it is cut short anyway.
fn excerpt(body: &[u8]) -> String {
    let text: String = String::from_utf8_lossy(body)
        .chars()
        .filter(|c| c.is_ascii_graphic() || *c == ' ')
        .take(160)
        .collect();
    if text.trim().is_empty() {
        String::new()
    } else {
        format!(": {}", text.trim())
    }
}

/// Header map from configured name/value pairs (values resolved).
///
/// # Errors
///
/// A name or value that is not a valid header (the message names the header, not its value).
pub fn header_map(pairs: &[(String, String)]) -> Result<HeaderMap, String> {
    let mut map = HeaderMap::new();
    for (name, value) in pairs {
        let n = HeaderName::from_bytes(name.as_bytes())
            .map_err(|_| format!("headers.{name}: not a valid header name"))?;
        let mut v = HeaderValue::from_str(value)
            .map_err(|_| format!("headers.{name}: not a valid header value"))?;
        v.set_sensitive(true);
        map.insert(n, v);
    }
    Ok(map)
}

/// Shares a [`KeyClient`] between the sources of one provider.
pub type SharedClient = Arc<KeyClient>;
