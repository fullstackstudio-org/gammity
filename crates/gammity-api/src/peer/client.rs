//! The HTTP client of the peer protocols (AD-45, AD-72 point 2).
//!
//! Every request is signed ([`super::auth`]) for the peer it goes to, has a timeout, never
//! follows a redirect, and reads at most a given number of body bytes. Every answer must carry
//! a valid signature of the peer that was asked, made with the key this side signed with and
//! bound to the request's nonce; otherwise it is refused, so a process without the key cannot
//! pose as a peer. With mutual TLS the client presents its certificate (reloaded when the
//! files change, [`crate::tls::TlsClientCert`]) and accepts only peers that chain to the CA.
//!
//! Besides plain and JSON GETs (and JSON POSTs to control routes) there are conditional GETs
//! (`If-None-Match`, `304`), ranged GETs (`Range`, `206`) and streams
//! ([`PeerClient::get_stream`]). Both request headers are part of the request signature, and
//! `ETag` and `Content-Range` part of the answer's. A
//! stream's answer is signed over the literal `streaming` instead of its body; whether a path
//! answers with a stream is decided by the caller per route, never by a header of the peer.
//!
//! **Test-only fault hook.** Built with the cargo feature `test-faults` (only the integration
//! tests enable it), the client drops every request to the peer ids listed in the file named
//! by the environment variable [`FAULTS_ENV`], as if the network between them were cut. A
//! release build has no such code.

use std::time::{Duration, Instant};

use axum::body::Bytes;
use reqwest::header::{HeaderMap, HeaderName, HeaderValue};
use serde::de::DeserializeOwned;

use super::auth::{
    Domain, NODE_HEADER, NONCE_HEADER, RequestFacts, ResponseBody, ResponseFacts, SIGNATURE_HEADER,
    SigningKeys, TIMESTAMP_HEADER, body_hash, new_nonce, now_ms,
};
use crate::tls::TlsClientCert;

/// Environment variable naming the fault file of the test-only fault hook.
pub const FAULTS_ENV: &str = "GAMMITY_CLUSTER_FAULTS";

/// How long the connection may take.
const CONNECT_TIMEOUT: Duration = Duration::from_secs(1);

/// The error codes an unsigned refusal may carry; anything else reads as `unauthorized`
/// (an unsigned body is untrusted text and is never shown as it is).
const KNOWN_REFUSAL_CODES: &[&str] = &["unauthorized", "busy", "not_found", "too_large"];

/// Why a request failed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FetchError {
    /// The peer refused our signature (401), with its error code.
    Refused(String),
    /// The answer has no valid signature of the peer.
    BadSignature,
    /// The peer verified our request but is over its request quota (a signed `503 busy`).
    Busy,
    /// No usable answer: connection, timeout, too large, an error status.
    Unreachable(String),
}

impl FetchError {
    /// The HTTP status of an error answer the peer signed (`404` for a stream outside the
    /// grant, `403` for a share that is not given, ...); `None` for every other failure,
    /// including an unsigned answer.
    #[must_use]
    pub fn signed_status(&self) -> Option<u16> {
        match self {
            Self::Unreachable(text) => text.strip_prefix("HTTP ")?.parse().ok(),
            _ => None,
        }
    }
}

/// A successful, verified answer.
#[derive(Debug, Clone)]
pub struct Fetched {
    /// HTTP status (2xx, or 304 for a conditional GET).
    pub status: u16,
    /// The body.
    pub body: Bytes,
    /// The `ETag` header.
    pub etag: Option<String>,
    /// The `Content-Range` header.
    pub content_range: Option<String>,
    /// Time from sending to the end of the body.
    pub rtt: Duration,
    /// Our clock (Unix ms) halfway through the request.
    pub local_mid_ms: u64,
    /// The cluster clock (`CLOCK_BOOTTIME` on Linux, see [`crate::cluster::clock`]) when the
    /// request was sent: whatever the peer says about "now" was true at or after this.
    pub sent_clock_ms: u64,
    /// The cluster clock when the answer had arrived.
    pub answered_clock_ms: u64,
}

/// What one request asks for.
#[derive(Debug, Clone)]
pub struct Call<'a> {
    /// The keys to sign with (and to check the answer with).
    pub keys: std::sync::Arc<SigningKeys>,
    /// The id of the peer: the audience of the request and the expected signer of the answer.
    pub peer: &'a str,
    /// The peer's base URL.
    pub base_url: &'a str,
    /// Path and query.
    pub path: &'a str,
    /// Most body bytes read (buffered calls).
    pub limit: usize,
    /// Longest the whole call may take (buffered calls), or the connection and the answer's
    /// head (streams).
    pub timeout: Duration,
}

/// The fault hook of the integration tests.
#[cfg(feature = "test-faults")]
#[derive(Debug)]
struct Faults {
    path: std::path::PathBuf,
    cached: std::sync::Mutex<(Option<Instant>, Vec<String>)>,
}

#[cfg(feature = "test-faults")]
impl Faults {
    const REFRESH: Duration = Duration::from_millis(100);

    fn from_env() -> Option<Self> {
        let path = std::env::var_os(FAULTS_ENV)?;
        tracing::warn!(
            "{FAULTS_ENV} is set: peer traffic to the ids listed in that file is dropped (test-only fault hook)"
        );
        Some(Self {
            path: path.into(),
            cached: std::sync::Mutex::new((None, Vec::new())),
        })
    }

    fn blocks(&self, peer: &str) -> bool {
        let mut cached = self
            .cached
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if cached.0.is_none_or(|t| t.elapsed() >= Self::REFRESH) {
            let text = std::fs::read_to_string(&self.path).unwrap_or_default();
            cached.1 = text.split_whitespace().map(str::to_owned).collect();
            cached.0 = Some(Instant::now());
        }
        cached.1.iter().any(|n| n == peer)
    }
}

/// The peer HTTP client of one side in one domain. Cheap to clone.
#[derive(Debug, Clone)]
pub struct PeerClient {
    domain: Domain,
    http: reqwest::Client,
    own_id: String,
    tls: Option<TlsClientCert>,
    #[cfg(feature = "test-faults")]
    faults: std::sync::Arc<Option<Faults>>,
}

/// The parts of a request that are signed and sent.
#[derive(Debug, Clone, Copy, Default)]
struct Extra<'a> {
    if_none_match: Option<&'a str>,
    range: Option<&'a str>,
    /// A JSON body: the request is a `POST` (control routes, at most
    /// [`super::CONTROL_BODY_LIMIT`] bytes).
    body: Option<&'a [u8]>,
    /// More headers of the protocol (not signed; never anything of a third party).
    headers: &'a [(&'static str, &'a str)],
}

/// A request that was sent and whose answer head arrived.
struct Sent {
    response: reqwest::Response,
    nonce: String,
    started: Instant,
    sent_ms: u64,
    sent_clock_ms: u64,
}

/// A verified streaming answer: the head was signed by the peer; the body arrives in chunks.
#[derive(Debug)]
pub struct PeerStream {
    /// HTTP status (2xx).
    pub status: u16,
    /// The `ETag` of the answer (signed with it).
    pub etag: Option<String>,
    /// The size of the body, when the answer says it.
    pub length: Option<u64>,
    response: reqwest::Response,
    idle: Duration,
}

impl PeerStream {
    /// A header of the answer (as text). Only `ETag` and `Content-Range` are covered by
    /// the signature; the others are protected by TLS.
    #[must_use]
    pub fn header(&self, name: &str) -> Option<&str> {
        header(&self.response, name)
    }

    /// The next chunk of the body; `Ok(None)` at its end. Fails when nothing arrives for the
    /// idle timeout of the call.
    pub async fn next_chunk(&mut self) -> Result<Option<Bytes>, FetchError> {
        match tokio::time::timeout(self.idle, self.response.chunk()).await {
            Err(_) => Err(FetchError::Unreachable(format!(
                "no data for {} ms",
                self.idle.as_millis()
            ))),
            Ok(Err(e)) => Err(FetchError::Unreachable(describe(&e))),
            Ok(Ok(chunk)) => Ok(chunk),
        }
    }
}

fn header<'a>(response: &'a reqwest::Response, name: &str) -> Option<&'a str> {
    response.headers().get(name).and_then(|v| v.to_str().ok())
}

impl PeerClient {
    /// A client of `domain` for the side `own_id`; with `tls` it speaks mutual TLS. The error
    /// is a message for people.
    pub fn new(domain: Domain, own_id: &str, tls: Option<TlsClientCert>) -> Result<Self, String> {
        Self::with_server_ca(domain, own_id, tls, None)
    }

    /// Like [`PeerClient::new`], and with `server_ca` (the PEM of one or more CA certificates)
    /// only certificates that chain to it are accepted from the peer, instead of the system
    /// roots: for a peer with a private CA.
    pub fn with_server_ca(
        domain: Domain,
        own_id: &str,
        tls: Option<TlsClientCert>,
        server_ca: Option<&[u8]>,
    ) -> Result<Self, String> {
        crate::auth::backend::install_crypto_provider();
        let agent = format!(
            "gammity-{}/{}",
            domain.label().split('/').nth(1).unwrap_or("peer"),
            env!("CARGO_PKG_VERSION")
        );
        let mut builder = reqwest::Client::builder()
            .user_agent(agent)
            .connect_timeout(CONNECT_TIMEOUT)
            .redirect(reqwest::redirect::Policy::none())
            .pool_idle_timeout(Duration::from_secs(30))
            .http1_only();
        if let Some(tls) = &tls {
            builder = builder.tls_backend_preconfigured(tls.client_config());
        }
        if let Some(pem) = server_ca {
            let certs = reqwest::Certificate::from_pem_bundle(pem)
                .map_err(|e| format!("the CA file holds no usable certificate: {e}"))?;
            if certs.is_empty() {
                return Err("the CA file holds no certificate".to_owned());
            }
            builder = builder.tls_certs_only(certs);
        }
        let http = builder
            .build()
            .map_err(|e| format!("cannot build the peer HTTP client: {}", e.without_url()))?;
        Ok(Self {
            domain,
            http,
            own_id: own_id.to_owned(),
            tls,
            #[cfg(feature = "test-faults")]
            faults: std::sync::Arc::new(Faults::from_env()),
        })
    }

    /// A client that accepts only the server certificate with the SHA-256 `fingerprint`
    /// (a link upstream paired with a join code, task 18.6).
    pub fn pinned(domain: Domain, own_id: &str, fingerprint: [u8; 32]) -> Result<Self, String> {
        Self::with_tls_config(
            domain,
            own_id,
            crate::pairing::pin::pinned_config(fingerprint)?,
        )
    }

    /// A client with its own TLS client config (the pinning cluster client, task 18.6).
    pub fn with_tls_config(
        domain: Domain,
        own_id: &str,
        tls: rustls::ClientConfig,
    ) -> Result<Self, String> {
        let mut client = Self::with_server_ca(domain, own_id, None, None)?;
        let agent = format!(
            "gammity-{}/{}",
            domain.label().split('/').nth(1).unwrap_or("peer"),
            env!("CARGO_PKG_VERSION")
        );
        client.http = reqwest::Client::builder()
            .user_agent(agent)
            .connect_timeout(CONNECT_TIMEOUT)
            .redirect(reqwest::redirect::Policy::none())
            .pool_idle_timeout(Duration::from_secs(30))
            .http1_only()
            .tls_backend_preconfigured(tls)
            .build()
            .map_err(|e| format!("cannot build the peer HTTP client: {}", e.without_url()))?;
        Ok(client)
    }

    /// The mutual-TLS client certificate, to follow renewals with
    /// [`TlsClientCert::watch`].
    #[must_use]
    pub fn tls(&self) -> Option<&TlsClientCert> {
        self.tls.as_ref()
    }

    #[cfg(feature = "test-faults")]
    fn blocked(&self, peer: &str) -> bool {
        (*self.faults).as_ref().is_some_and(|f| f.blocks(peer))
    }

    #[cfg(not(feature = "test-faults"))]
    #[allow(clippy::unused_self)]
    fn blocked(&self, _peer: &str) -> bool {
        false
    }

    /// Signs and sends `GET call.path` (`POST` with a body), and waits for the head of the
    /// answer.
    async fn send(&self, call: &Call<'_>, extra: Extra<'_>) -> Result<Sent, FetchError> {
        if call.keys.domain() != self.domain {
            return Err(FetchError::Unreachable(
                "keys of another protocol".to_owned(),
            ));
        }
        if self.blocked(call.peer) {
            // Behave like a cut network: nothing arrives within the timeout.
            tokio::time::sleep(call.timeout).await;
            return Err(FetchError::Unreachable("timed out (fault hook)".to_owned()));
        }
        if extra
            .body
            .is_some_and(|b| b.len() > super::CONTROL_BODY_LIMIT)
        {
            return Err(FetchError::Unreachable("request body too large".to_owned()));
        }
        let nonce = new_nonce().ok_or_else(|| FetchError::Unreachable("no randomness".into()))?;
        let started = Instant::now();
        let sent_ms = now_ms();
        let sent_clock_ms = crate::cluster::clock::now_ms();
        let method = if extra.body.is_some() { "POST" } else { "GET" };
        let signed = call.keys.sign_request(
            &self.own_id,
            &RequestFacts {
                method,
                path_and_query: call.path,
                body_hash: &body_hash(extra.body.unwrap_or(b"")),
                audience: call.peer,
                range: extra.range.unwrap_or(""),
                if_none_match: extra.if_none_match.unwrap_or(""),
            },
            sent_ms,
            &nonce,
        );
        let mut headers = HeaderMap::new();
        let mut put = |name: &'static str, value: &str| -> Result<(), FetchError> {
            let value = HeaderValue::from_str(value)
                .map_err(|_| FetchError::Unreachable("invalid header".into()))?;
            headers.insert(HeaderName::from_static(name), value);
            Ok(())
        };
        put(NODE_HEADER, &signed.node)?;
        put(TIMESTAMP_HEADER, &signed.timestamp)?;
        put(NONCE_HEADER, &signed.nonce)?;
        put(SIGNATURE_HEADER, &signed.signature)?;
        if let Some(v) = extra.range {
            put("range", v)?;
        }
        if let Some(v) = extra.if_none_match {
            put("if-none-match", v)?;
        }
        for (name, value) in extra.headers {
            put(name, value)?;
        }
        let url = format!("{}{}", call.base_url.trim_end_matches('/'), call.path);
        let request = match extra.body {
            Some(body) => {
                headers.insert(
                    reqwest::header::CONTENT_TYPE,
                    HeaderValue::from_static("application/json"),
                );
                self.http.post(&url).headers(headers).body(body.to_vec())
            }
            None => self.http.get(&url).headers(headers),
        };
        let response = request
            .send()
            .await
            .map_err(|e| FetchError::Unreachable(describe(&e)))?;
        Ok(Sent {
            response,
            nonce,
            started,
            sent_ms,
            sent_clock_ms,
        })
    }

    /// Whether the head (and, for buffered answers, the body) is signed by `call.peer`.
    fn signed_by_peer(
        &self,
        call: &Call<'_>,
        response: &reqwest::Response,
        nonce: &str,
        status: u16,
        body: ResponseBody<'_>,
    ) -> bool {
        let Some(signature) = header(response, SIGNATURE_HEADER) else {
            return false;
        };
        header(response, NODE_HEADER) == Some(call.peer)
            && call.keys.verify_response(
                &ResponseFacts {
                    nonce,
                    status,
                    body,
                    responder: call.peer,
                    requester: &self.own_id,
                    etag: header(response, "etag").unwrap_or(""),
                    content_range: header(response, "content-range").unwrap_or(""),
                },
                signature,
            )
    }

    /// A buffered request: send, check, read, verify.
    async fn fetch(&self, call: &Call<'_>, extra: Extra<'_>) -> Result<Fetched, FetchError> {
        let work = async {
            let Sent {
                mut response,
                nonce,
                started,
                sent_ms,
                sent_clock_ms,
            } = self.send(call, extra).await?;
            let status = response.status().as_u16();
            if status == 401 {
                return Err(FetchError::Refused(refusal_code(&mut response).await));
            }
            let etag = header(&response, "etag").map(str::to_owned);
            let content_range = header(&response, "content-range").map(str::to_owned);
            let body = read_limited(&mut response, call.limit).await?;
            let signed_ok =
                self.signed_by_peer(call, &response, &nonce, status, ResponseBody::Bytes(&body));
            if status == 503 && signed_ok {
                return Err(FetchError::Busy);
            }
            let wanted = (200..300).contains(&status) || status == 304;
            if !wanted {
                return Err(FetchError::Unreachable(if signed_ok {
                    format!("HTTP {status}")
                } else {
                    format!("HTTP {status} without a peer signature (is this a peer listener?)")
                }));
            }
            if !signed_ok {
                return Err(FetchError::BadSignature);
            }
            let rtt = started.elapsed();
            let half = u64::try_from(rtt.as_millis() / 2).unwrap_or(0);
            Ok(Fetched {
                status,
                body,
                etag,
                content_range,
                rtt,
                local_mid_ms: sent_ms.saturating_add(half),
                sent_clock_ms,
                answered_clock_ms: crate::cluster::clock::now_ms(),
            })
        };
        tokio::time::timeout(call.timeout, work)
            .await
            .map_err(|_| FetchError::Unreachable("timed out".to_owned()))?
    }

    /// A signed `GET`; the answer must be a 2xx signed by the peer.
    pub async fn get(&self, call: &Call<'_>) -> Result<Fetched, FetchError> {
        let f = self.fetch(call, Extra::default()).await?;
        if f.status == 304 {
            return Err(FetchError::Unreachable("unexpected HTTP 304".to_owned()));
        }
        Ok(f)
    }

    /// [`PeerClient::get`] and parse the JSON body as `T`.
    pub async fn get_json<T: DeserializeOwned>(
        &self,
        call: &Call<'_>,
    ) -> Result<(T, Fetched), FetchError> {
        let fetched = self.get(call).await?;
        let value = serde_json::from_slice(&fetched.body)
            .map_err(|e| FetchError::Unreachable(format!("invalid answer: {e}")))?;
        Ok((value, fetched))
    }

    /// A signed `POST` of `body` as JSON to a control route (at most
    /// [`super::CONTROL_BODY_LIMIT`] bytes); the answer must be a 2xx signed by the peer and
    /// is parsed as `T`.
    pub async fn post_json<B: serde::Serialize, T: DeserializeOwned>(
        &self,
        call: &Call<'_>,
        body: &B,
    ) -> Result<(T, Fetched), FetchError> {
        let bytes = serde_json::to_vec(body)
            .map_err(|e| FetchError::Unreachable(format!("cannot encode the request: {e}")))?;
        let fetched = self
            .fetch(
                call,
                Extra {
                    body: Some(&bytes),
                    ..Extra::default()
                },
            )
            .await?;
        if fetched.status == 304 {
            return Err(FetchError::Unreachable("unexpected HTTP 304".to_owned()));
        }
        let value = serde_json::from_slice(&fetched.body)
            .map_err(|e| FetchError::Unreachable(format!("invalid answer: {e}")))?;
        Ok((value, fetched))
    }

    /// A conditional `GET` with `If-None-Match: etag`: `Ok(None)` when the peer answers
    /// `304 Not Modified`.
    pub async fn get_if_none_match(
        &self,
        call: &Call<'_>,
        etag: &str,
    ) -> Result<Option<Fetched>, FetchError> {
        let f = self
            .fetch(
                call,
                Extra {
                    if_none_match: Some(etag),
                    ..Extra::default()
                },
            )
            .await?;
        Ok((f.status != 304).then_some(f))
    }

    /// A ranged `GET` of the bytes `start..=end` (`end` open when `None`); a `206` answer
    /// must name the requested start in its signed `Content-Range`.
    pub async fn get_range(
        &self,
        call: &Call<'_>,
        start: u64,
        end: Option<u64>,
    ) -> Result<Fetched, FetchError> {
        let range = match end {
            Some(e) => format!("bytes={start}-{e}"),
            None => format!("bytes={start}-"),
        };
        let f = self
            .fetch(
                call,
                Extra {
                    range: Some(&range),
                    ..Extra::default()
                },
            )
            .await?;
        if f.status == 206
            && !f
                .content_range
                .as_deref()
                .is_some_and(|c| c.starts_with(&format!("bytes {start}-")))
        {
            return Err(FetchError::Unreachable(
                "the answer covers another range".to_owned(),
            ));
        }
        Ok(f)
    }

    /// A streaming `GET`: the answer head must be signed by the peer over `streaming`; the
    /// body is then read chunk by chunk, failing after `idle` without data.
    pub async fn get_stream(
        &self,
        call: &Call<'_>,
        idle: Duration,
    ) -> Result<PeerStream, FetchError> {
        self.stream_head(call, idle, Extra::default())
            .await?
            .ok_or_else(|| FetchError::Unreachable("unexpected HTTP 304".to_owned()))
    }

    /// [`PeerClient::get_stream`] with `If-None-Match: etag`: `Ok(None)` when the peer answers
    /// `304 Not Modified` (signed like the stream it would have been, over the literal
    /// `streaming`, with the `ETag` in the signature).
    pub async fn get_stream_if_none_match(
        &self,
        call: &Call<'_>,
        idle: Duration,
        etag: &str,
    ) -> Result<Option<PeerStream>, FetchError> {
        self.stream_head(
            call,
            idle,
            Extra {
                if_none_match: Some(etag),
                ..Extra::default()
            },
        )
        .await
    }

    /// A `GET` of a relay route (the link's catch-up files): every answer of such a route is
    /// signed over the literal `streaming`, whatever its status, so any signed status comes
    /// back as a [`PeerStream`] (`2xx`, `3xx`, `4xx`) for the caller to map; a signed
    /// `503` is [`FetchError::Busy`], another `5xx` an `HTTP {status}` error. `range`
    /// and `if_none_match` are signed with the request; `headers` are sent as they are.
    pub async fn get_relay(
        &self,
        call: &Call<'_>,
        idle: Duration,
        range: Option<&str>,
        if_none_match: Option<&str>,
        headers: &[(&'static str, &str)],
    ) -> Result<PeerStream, FetchError> {
        let extra = Extra {
            if_none_match,
            range,
            body: None,
            headers,
        };
        let head = async {
            let Sent {
                mut response,
                nonce,
                ..
            } = self.send(call, extra).await?;
            let status = response.status().as_u16();
            if status == 401 {
                return Err(FetchError::Refused(refusal_code(&mut response).await));
            }
            let streamed =
                self.signed_by_peer(call, &response, &nonce, status, ResponseBody::Streaming);
            if status >= 500 {
                // Refusals of the transport itself (busy) are signed over their body.
                let signed = streamed || {
                    let bytes = read_limited(&mut response, 64 * 1024).await?;
                    self.signed_by_peer(
                        call,
                        &response,
                        &nonce,
                        status,
                        ResponseBody::Bytes(&bytes),
                    )
                };
                return Err(if status == 503 && signed {
                    FetchError::Busy
                } else if signed {
                    FetchError::Unreachable(format!("HTTP {status}"))
                } else {
                    FetchError::Unreachable(format!(
                        "HTTP {status} without a peer signature (is this a peer listener?)"
                    ))
                });
            }
            if !streamed {
                return Err(FetchError::BadSignature);
            }
            Ok(PeerStream {
                status,
                etag: header(&response, "etag").map(str::to_owned),
                length: response.content_length(),
                response,
                idle,
            })
        };
        tokio::time::timeout(call.timeout, head)
            .await
            .map_err(|_| FetchError::Unreachable("timed out".to_owned()))?
    }

    async fn stream_head(
        &self,
        call: &Call<'_>,
        idle: Duration,
        extra: Extra<'_>,
    ) -> Result<Option<PeerStream>, FetchError> {
        let head = async {
            let Sent {
                mut response,
                nonce,
                ..
            } = self.send(call, extra).await?;
            let status = response.status().as_u16();
            if status == 401 {
                return Err(FetchError::Refused(refusal_code(&mut response).await));
            }
            if status == 304 && extra.if_none_match.is_some() {
                // The route is a streaming one: even this answer is signed over `streaming`.
                return if self.signed_by_peer(
                    call,
                    &response,
                    &nonce,
                    status,
                    ResponseBody::Streaming,
                ) {
                    Ok(None)
                } else {
                    Err(FetchError::BadSignature)
                };
            }
            let streaming = (200..300).contains(&status);
            let body = if streaming {
                ResponseBody::Streaming
            } else {
                // Errors are small, buffered and signed over their body.
                let bytes = read_limited(&mut response, 64 * 1024).await?;
                let ok = self.signed_by_peer(
                    call,
                    &response,
                    &nonce,
                    status,
                    ResponseBody::Bytes(&bytes),
                );
                return Err(if status == 503 && ok {
                    FetchError::Busy
                } else {
                    FetchError::Unreachable(format!("HTTP {status}"))
                });
            };
            if !self.signed_by_peer(call, &response, &nonce, status, body) {
                return Err(FetchError::BadSignature);
            }
            Ok(Some(PeerStream {
                status,
                etag: header(&response, "etag").map(str::to_owned),
                length: response.content_length(),
                response,
                idle,
            }))
        };
        tokio::time::timeout(call.timeout, head)
            .await
            .map_err(|_| FetchError::Unreachable("timed out".to_owned()))?
    }
}

/// The error code of an unsigned refusal, limited to [`KNOWN_REFUSAL_CODES`].
async fn refusal_code(response: &mut reqwest::Response) -> String {
    // A peer with another key cannot sign its refusal in a way we could check.
    read_limited(response, 4096)
        .await
        .ok()
        .and_then(|b| serde_json::from_slice::<serde_json::Value>(&b).ok())
        .and_then(|v| v["error"]["code"].as_str().map(str::to_owned))
        .filter(|c| KNOWN_REFUSAL_CODES.contains(&c.as_str()))
        .unwrap_or_else(|| "unauthorized".to_owned())
}

/// A short description of a request error, without the URL.
fn describe(e: &reqwest::Error) -> String {
    let kind = if e.is_connect() {
        "cannot connect"
    } else if e.is_timeout() {
        "timed out"
    } else {
        "request failed"
    };
    let mut text = kind.to_owned();
    if let Some(s) = std::error::Error::source(e) {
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
