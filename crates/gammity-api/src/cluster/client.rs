//! The small HTTP client nodes use to talk to each other (AD-45).
//!
//! Every request is signed ([`super::auth`]), has a timeout, never follows a redirect, and
//! reads at most a given number of body bytes. Every answer must carry a valid signature of
//! the node that was asked, bound to the request's nonce; otherwise it is refused, so a
//! process without the secret cannot pose as a peer. With `cluster.tls` the client presents
//! the node's certificate and accepts only peers whose certificate chains to the cluster CA.
//!
//! **Test-only fault hook.** When the environment variable [`FAULTS_ENV`] names a file, the
//! client drops every request to the node ids listed in it (whitespace separated), as if the
//! network between them were cut. The multi-node tests partition a cluster this way; the
//! variable is meant for tests only and gammity logs a warning when it is set.

use std::sync::Mutex;
use std::time::{Duration, Instant};

use axum::body::Bytes;
use reqwest::header::{HeaderMap, HeaderValue};
use rustls::pki_types::pem::PemObject;
use rustls::pki_types::{CertificateDer, PrivateKeyDer};
use serde::de::DeserializeOwned;

use super::auth::{
    NODE_HEADER, NONCE_HEADER, SIGNATURE_HEADER, SigningKeys, TIMESTAMP_HEADER, new_nonce, now_ms,
};
use gammity_config::model::ClusterTls;

/// Environment variable naming the fault file of the test-only fault hook.
pub const FAULTS_ENV: &str = "GAMMITY_CLUSTER_FAULTS";

/// How long the connection may take.
const CONNECT_TIMEOUT: Duration = Duration::from_secs(1);

/// How often the fault file is read again.
const FAULTS_REFRESH: Duration = Duration::from_millis(100);

/// Why a request failed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FetchError {
    /// The peer refused our signature (401), with its error code.
    Refused(String),
    /// The answer has no valid signature of the peer.
    BadSignature,
    /// No usable answer: connection, timeout, too large, an error status.
    Unreachable(String),
}

/// A successful, verified answer.
#[derive(Debug, Clone)]
pub struct Fetched {
    /// HTTP status (2xx).
    pub status: u16,
    /// The body.
    pub body: Bytes,
    /// Time from sending to the end of the body.
    pub rtt: Duration,
    /// Our clock (Unix ms) halfway through the request.
    pub local_mid_ms: u64,
}

/// The test-only fault hook.
#[derive(Debug)]
struct Faults {
    path: std::path::PathBuf,
    cached: Mutex<(Option<Instant>, Vec<String>)>,
}

impl Faults {
    fn from_env() -> Option<Self> {
        let path = std::env::var_os(FAULTS_ENV)?;
        tracing::warn!(
            "{FAULTS_ENV} is set: cluster traffic to the nodes listed in that file is dropped (test-only fault hook)"
        );
        Some(Self {
            path: path.into(),
            cached: Mutex::new((None, Vec::new())),
        })
    }

    fn blocks(&self, node: &str) -> bool {
        let mut cached = self
            .cached
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if cached.0.is_none_or(|t| t.elapsed() >= FAULTS_REFRESH) {
            let text = std::fs::read_to_string(&self.path).unwrap_or_default();
            cached.1 = text.split_whitespace().map(str::to_owned).collect();
            cached.0 = Some(Instant::now());
        }
        cached.1.iter().any(|n| n == node)
    }
}

/// The cluster HTTP client of one node. Cheap to clone.
#[derive(Debug, Clone)]
pub struct ClusterClient {
    http: reqwest::Client,
    own_id: String,
    faults: std::sync::Arc<Option<Faults>>,
}

fn load_tls(tls: &ClusterTls) -> Result<rustls::ClientConfig, String> {
    let mut roots = rustls::RootCertStore::empty();
    for cert in CertificateDer::pem_file_iter(&tls.ca)
        .map_err(|e| format!("cannot read the cluster CA {}: {e}", tls.ca))?
    {
        let cert = cert.map_err(|e| format!("invalid cluster CA {}: {e}", tls.ca))?;
        roots
            .add(cert)
            .map_err(|e| format!("unusable cluster CA {}: {e}", tls.ca))?;
    }
    if roots.is_empty() {
        return Err(format!("{} holds no PEM certificate", tls.ca));
    }
    let chain: Vec<CertificateDer<'static>> = CertificateDer::pem_file_iter(&tls.cert)
        .map_err(|e| format!("cannot read the certificate {}: {e}", tls.cert))?
        .collect::<Result<_, _>>()
        .map_err(|e| format!("invalid certificate {}: {e}", tls.cert))?;
    let key = PrivateKeyDer::from_pem_file(&tls.key)
        .map_err(|e| format!("cannot read the private key {}: {e}", tls.key))?;
    let provider = std::sync::Arc::new(rustls::crypto::ring::default_provider());
    let mut config = rustls::ClientConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()
        .map_err(|e| format!("no usable TLS protocol version: {e}"))?
        .with_root_certificates(roots)
        .with_client_auth_cert(chain, key)
        .map_err(|e| format!("the cluster certificate and key do not work together: {e}"))?;
    config.alpn_protocols = vec![b"http/1.1".to_vec()];
    Ok(config)
}

impl ClusterClient {
    /// A client for node `own_id`; with `tls` it speaks mutual TLS. The error is a message
    /// for people.
    pub fn new(own_id: &str, tls: Option<&ClusterTls>) -> Result<Self, String> {
        crate::auth::backend::install_crypto_provider();
        let mut builder = reqwest::Client::builder()
            .user_agent(concat!("gammity-cluster/", env!("CARGO_PKG_VERSION")))
            .connect_timeout(CONNECT_TIMEOUT)
            .redirect(reqwest::redirect::Policy::none())
            .pool_idle_timeout(Duration::from_secs(30))
            .http1_only();
        if let Some(tls) = tls {
            builder = builder.tls_backend_preconfigured(load_tls(tls)?);
        }
        let http = builder
            .build()
            .map_err(|e| format!("cannot build the cluster HTTP client: {}", e.without_url()))?;
        Ok(Self {
            http,
            own_id: own_id.to_owned(),
            faults: std::sync::Arc::new(Faults::from_env()),
        })
    }

    /// A signed `GET base_url + path` to node `peer`, reading at most `limit` body bytes
    /// within `timeout`; the answer must be signed by `peer`.
    pub async fn get(
        &self,
        keys: &SigningKeys,
        peer: &str,
        base_url: &str,
        path: &str,
        limit: usize,
        timeout: Duration,
    ) -> Result<Fetched, FetchError> {
        if (*self.faults).as_ref().is_some_and(|f| f.blocks(peer)) {
            // Behave like a cut network: nothing arrives within the timeout.
            tokio::time::sleep(timeout).await;
            return Err(FetchError::Unreachable("timed out (fault hook)".to_owned()));
        }
        let nonce = new_nonce().ok_or_else(|| FetchError::Unreachable("no randomness".into()))?;
        let started = Instant::now();
        let sent_ms = now_ms();
        let signed = keys.sign_request(&self.own_id, "GET", path, b"", sent_ms, &nonce);
        let mut headers = HeaderMap::new();
        for (name, value) in [
            (NODE_HEADER, signed.node.as_str()),
            (TIMESTAMP_HEADER, signed.timestamp.as_str()),
            (NONCE_HEADER, signed.nonce.as_str()),
            (SIGNATURE_HEADER, signed.signature.as_str()),
        ] {
            let value = HeaderValue::from_str(value)
                .map_err(|_| FetchError::Unreachable("invalid header".into()))?;
            headers.insert(name, value);
        }
        let url = format!("{}{path}", base_url.trim_end_matches('/'));
        let work = async {
            let mut response = self
                .http
                .get(&url)
                .headers(headers)
                .send()
                .await
                .map_err(|e| FetchError::Unreachable(describe(&e)))?;
            let status = response.status().as_u16();
            if status == 401 {
                // A peer with another secret cannot sign its refusal in a way we could check.
                let code = read_limited(&mut response, 4096)
                    .await
                    .ok()
                    .and_then(|b| serde_json::from_slice::<serde_json::Value>(&b).ok())
                    .and_then(|v| v["error"]["code"].as_str().map(str::to_owned))
                    .unwrap_or_else(|| "unauthorized".to_owned());
                return Err(FetchError::Refused(code));
            }
            let responder = response
                .headers()
                .get(NODE_HEADER)
                .and_then(|v| v.to_str().ok())
                .map(str::to_owned);
            let signature = response
                .headers()
                .get(SIGNATURE_HEADER)
                .and_then(|v| v.to_str().ok())
                .map(str::to_owned);
            let body = read_limited(&mut response, limit).await?;
            let signed_ok = responder.as_deref() == Some(peer)
                && signature
                    .as_deref()
                    .is_some_and(|sig| keys.verify_response(peer, &nonce, status, &body, sig));
            if !(200..300).contains(&status) {
                return Err(FetchError::Unreachable(if signed_ok {
                    format!("HTTP {status}")
                } else {
                    format!(
                        "HTTP {status} without a cluster signature (is this a cluster listener?)"
                    )
                }));
            }
            if !signed_ok {
                return Err(FetchError::BadSignature);
            }
            Ok((status, body))
        };
        let (status, body) = tokio::time::timeout(timeout, work)
            .await
            .map_err(|_| FetchError::Unreachable("timed out".to_owned()))??;
        let rtt = started.elapsed();
        let half = u64::try_from(rtt.as_millis() / 2).unwrap_or(0);
        Ok(Fetched {
            status,
            body,
            rtt,
            local_mid_ms: sent_ms.saturating_add(half),
        })
    }

    /// [`ClusterClient::get`] and parse the JSON body as `T`.
    pub async fn get_json<T: DeserializeOwned>(
        &self,
        keys: &SigningKeys,
        peer: &str,
        base_url: &str,
        path: &str,
        limit: usize,
        timeout: Duration,
    ) -> Result<(T, Fetched), FetchError> {
        let fetched = self.get(keys, peer, base_url, path, limit, timeout).await?;
        let value = serde_json::from_slice(&fetched.body)
            .map_err(|e| FetchError::Unreachable(format!("invalid answer: {e}")))?;
        Ok((value, fetched))
    }
}

/// A short description of a request error, without the URL's secrets (there are none, but
/// the form stays the same as elsewhere).
fn describe(e: &reqwest::Error) -> String {
    let kind = if e.is_connect() {
        "cannot connect"
    } else if e.is_timeout() {
        "timed out"
    } else {
        "request failed"
    };
    let mut text = kind.to_owned();
    let mut source = std::error::Error::source(e);
    if let Some(s) = source.take() {
        text.push_str(": ");
        text.push_str(&s.to_string());
    }
    text
}

/// Reads the body, refusing more than `limit` bytes.
async fn read_limited(response: &mut reqwest::Response, limit: usize) -> Result<Bytes, FetchError> {
    if response
        .content_length()
        .is_some_and(|n| n > u64::try_from(limit).unwrap_or(u64::MAX))
    {
        return Err(FetchError::Unreachable(format!(
            "answer larger than {limit} bytes"
        )));
    }
    let mut out = Vec::new();
    while let Some(chunk) = response
        .chunk()
        .await
        .map_err(|e| FetchError::Unreachable(describe(&e)))?
    {
        if out.len() + chunk.len() > limit {
            return Err(FetchError::Unreachable(format!(
                "answer larger than {limit} bytes"
            )));
        }
        out.extend_from_slice(&chunk);
    }
    Ok(Bytes::from(out))
}
