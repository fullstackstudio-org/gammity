//! The signed peer transport shared by every server-to-server protocol (AD-45, AD-72
//! point 2): the node-to-node control routes under `/cluster/v1/` and the gammity link under
//! `/link/v1/`.
//!
//! - [`auth`]: domains, key derivation, request and answer signatures, the verifier with its
//!   per-sender nonce cache, and the [`auth::KeyRing`] that finds the keys of a sender.
//! - [`seal`]: ChaCha20-Poly1305 sealing for payloads that hold secrets.
//! - [`client`]: the peer HTTP client (timeouts, bounded bodies, no redirects, mTLS).
//! - [`PeerEndpoint`]: the server side, a middleware that checks every request before its
//!   body is read and signs every answer.
//!
//! What the server side does with a request, in this order: it takes one of
//! [`MAX_INFLIGHT`] slots (else `503 busy`, unsigned); checks the signing headers, the time
//! window and that the sender is known (else `401`, the same answer for an unknown sender and
//! a bad signature); refuses a body larger than the route allows (`413`, before reading it:
//! GET routes allow none); reads the body, verifies the signature and the audience
//! (`401`); remembers the nonce (`401` for a replay, a *signed* `503 busy` when the sender
//! is over its quota); runs the route; signs the answer with the key that verified the
//! request. A route answers either buffered (signed over its body) or as a stream (signed
//! over the literal `streaming`, the body passes through untouched); the route decides,
//! never the peer.

pub mod auth;
pub mod client;
pub mod seal;

use std::collections::HashMap;
use std::net::SocketAddr;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use axum::Json;
use axum::body::{Body, to_bytes};
use axum::extract::{ConnectInfo, Request};
use axum::http::{HeaderMap, HeaderValue, Method, StatusCode};
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};
use serde_json::json;
use tokio::sync::Semaphore;

use auth::{
    HeaderFacts, KeyRing, NODE_HEADER, NONCE_HEADER, Refusal, RequestFacts, ResponseBody,
    SIGNATURE_HEADER, SigningKeys, TIMESTAMP_HEADER, Verified, Verifier, body_hash, now_ms,
};

use crate::tls::PeerCertificate;

/// Requests handled at once by one endpoint (all listeners together); more are answered
/// `503 busy` before anything else is looked at.
pub const MAX_INFLIGHT: usize = 64;

/// Open connections per peer listener (see [`crate::serve_router_limited`]).
pub const MAX_CONNECTIONS: usize = 256;

/// Largest body of a non-GET peer request; it is read before the signature can be checked.
pub const CONTROL_BODY_LIMIT: usize = 64 * 1024;

/// Largest buffered answer of a peer route (buffered answers are signed over their body).
pub const RESPONSE_LIMIT: usize = 16 * 1024 * 1024;

/// A refused address is logged at most this often.
const REFUSAL_LOG_EVERY: Duration = Duration::from_secs(60);

/// Most addresses whose last refusal log is remembered.
const REFUSAL_LOG_CAPACITY: usize = 1024;

/// How the answer of a route is signed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AnswerSigning {
    /// Buffered (at most [`RESPONSE_LIMIT`]) and signed over its body.
    Buffered,
    /// Streamed and signed over the literal `streaming`.
    Streaming,
}

/// What a route accepts and how it answers.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RoutePolicy {
    /// Largest request body.
    pub body_limit: usize,
    /// How the answer is signed.
    pub signing: AnswerSigning,
    /// The route may wait for a long time (a long-poll): the request does not hold one of
    /// the [`MAX_INFLIGHT`] slots while the route runs, so waiting peers cannot starve the
    /// endpoint.
    pub long_poll: bool,
}

impl RoutePolicy {
    /// A read route: no body, buffered answer.
    pub const GET: Self = Self {
        body_limit: 0,
        signing: AnswerSigning::Buffered,
        long_poll: false,
    };

    /// A read route answering with a stream.
    pub const STREAM: Self = Self {
        body_limit: 0,
        signing: AnswerSigning::Streaming,
        long_poll: false,
    };

    /// A read route that waits for a change (buffered answer, no body, no inflight slot while
    /// it waits).
    pub const LONG_POLL: Self = Self {
        body_limit: 0,
        signing: AnswerSigning::Buffered,
        long_poll: true,
    };

    /// A control route with a small body.
    pub const CONTROL: Self = Self {
        body_limit: CONTROL_BODY_LIMIT,
        signing: AnswerSigning::Buffered,
        long_poll: false,
    };

    /// The policy by method alone: GET and HEAD carry no body, everything else a small one.
    #[must_use]
    pub fn by_method(method: &Method) -> Self {
        if method == Method::GET || method == Method::HEAD {
            Self::GET
        } else {
            Self::CONTROL
        }
    }
}

/// The verified sender of a peer request, for the routes.
#[derive(Debug, Clone)]
pub struct PeerSender(pub String);

/// Which of the sender's keys verified the request (a rotation of a link key looks at it,
/// task 18.6).
#[derive(Debug, Clone, Copy)]
pub struct PeerSlot(pub auth::KeySlot);

/// Decides per request whether a known sender may be heard at all (for example from the
/// request's address). A sender it refuses is treated exactly like an unknown one: the same
/// work and the same `401`, so the reason cannot be told from outside.
pub type Admit<'a> = &'a (dyn Fn(&str) -> bool + Send + Sync);

/// Learns about every refusal of [`PeerEndpoint::guard_with`]: the claimed (untrusted)
/// sender and why.
pub type OnRefusal<'a> = &'a (dyn Fn(&str, Refusal) + Send + Sync);

/// A key ring narrowed by an [`Admit`] decision for one request.
struct Admitting<'a> {
    ring: &'a dyn KeyRing,
    admit: Admit<'a>,
}

impl KeyRing for Admitting<'_> {
    fn keys(&self, sender: &str) -> Option<Arc<SigningKeys>> {
        // The ring is asked first so an admitted sender and an unknown one cost the same.
        let keys = self.ring.keys(sender);
        if (self.admit)(sender) { keys } else { None }
    }
}

/// An error answer of the peer routes.
#[must_use]
pub fn refuse(status: StatusCode, code: &str, message: &str) -> Response {
    (
        status,
        Json(json!({ "ok": false, "error": { "code": code, "message": message } })),
    )
        .into_response()
}

/// Rate limit of the refusal log, bounded in memory.
#[derive(Debug, Default)]
struct RefusalLog {
    seen: Mutex<HashMap<String, Instant>>,
}

impl RefusalLog {
    /// Whether a refusal from `addr` should be logged now (at most once a minute per address,
    /// and while more than [`REFUSAL_LOG_CAPACITY`] addresses are being refused, only for the
    /// ones already remembered).
    fn should_log(&self, addr: &str, now: Instant) -> bool {
        let mut map = self.seen.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(t) = map.get_mut(addr) {
            if now.saturating_duration_since(*t) < REFUSAL_LOG_EVERY {
                return false;
            }
            *t = now;
            return true;
        }
        if map.len() >= REFUSAL_LOG_CAPACITY {
            map.retain(|_, t| now.saturating_duration_since(*t) < REFUSAL_LOG_EVERY);
            if map.len() >= REFUSAL_LOG_CAPACITY {
                return false;
            }
        }
        map.insert(addr.to_owned(), now);
        true
    }

    #[cfg(test)]
    fn len(&self) -> usize {
        self.seen
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .len()
    }
}

/// The server side of one peer protocol on one gammity: verifies the requests under
/// `prefix` and signs the answers as `responder`.
pub struct PeerEndpoint {
    prefix: &'static str,
    verifier: Verifier,
    ring: Arc<dyn KeyRing>,
    inflight: Arc<Semaphore>,
    refusals: RefusalLog,
    policy: fn(&Method, &str) -> RoutePolicy,
}

impl std::fmt::Debug for PeerEndpoint {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PeerEndpoint")
            .field("prefix", &self.prefix)
            .field("verifier", &self.verifier)
            .finish_non_exhaustive()
    }
}

fn header<'a>(headers: &'a HeaderMap, name: &str) -> Option<&'a str> {
    headers.get(name).and_then(|v| v.to_str().ok())
}

impl PeerEndpoint {
    /// An endpoint answering under `prefix` as `verifier.audience()`, with the keys of
    /// `ring` and the route policies of `policy` (method, path below the prefix).
    pub fn new(
        prefix: &'static str,
        verifier: Verifier,
        ring: Arc<dyn KeyRing>,
        policy: fn(&Method, &str) -> RoutePolicy,
    ) -> Self {
        Self {
            prefix,
            verifier,
            ring,
            inflight: Arc::new(Semaphore::new(MAX_INFLIGHT)),
            refusals: RefusalLog::default(),
            policy,
        }
    }

    /// The id this side answers as.
    #[must_use]
    pub fn id(&self) -> &str {
        self.verifier.audience()
    }

    #[cfg(test)]
    fn verifier_quota_for_tests(&self, quota: usize) {
        self.verifier.set_quota(quota);
    }

    fn log_refusal(&self, peer_addr: &str, claimed: &str, refusal: Refusal) {
        if self.refusals.should_log(peer_addr, Instant::now()) {
            // The claimed id is untrusted text from the network; it is only logged.
            tracing::warn!(
                peer = %peer_addr,
                claimed_node = claimed,
                reason = refusal.message(),
                protocol = self.verifier.domain().label(),
                "refused a peer request"
            );
        }
    }

    fn refused(
        &self,
        peer_addr: &str,
        claimed: &str,
        refusal: Refusal,
        on_refusal: OnRefusal<'_>,
    ) -> Response {
        on_refusal(claimed, refusal);
        self.log_refusal(peer_addr, claimed, refusal);
        refuse(StatusCode::UNAUTHORIZED, refusal.code(), refusal.message())
    }

    /// The middleware: checks `request`, runs `next`, signs the answer. The router is nested
    /// under the prefix (axum strips it); the signature covers the path as sent.
    pub async fn guard(&self, request: Request, next: Next) -> Response {
        self.guard_with(request, next, &|_| true, &|_, _| {}).await
    }

    /// [`PeerEndpoint::guard`] with a per-request [`Admit`] decision (a refused sender is
    /// answered like an unknown one) and a hook that learns every refusal.
    pub async fn guard_with(
        &self,
        request: Request,
        next: Next,
        admit: Admit<'_>,
        on_refusal: OnRefusal<'_>,
    ) -> Response {
        // Held until the answer (or a stream's head) is ready.
        let Ok(slot) = Arc::clone(&self.inflight).try_acquire_owned() else {
            return refuse(
                StatusCode::SERVICE_UNAVAILABLE,
                "busy",
                "too many peer requests at once, try again shortly",
            );
        };
        let peer_addr = request
            .extensions()
            .get::<ConnectInfo<SocketAddr>>()
            .map(|c| c.0.ip().to_string())
            .unwrap_or_default();
        let (mut parts, body) = request.into_parts();
        let path_and_query = format!(
            "{}{}",
            self.prefix,
            parts.uri.path_and_query().map_or("", |p| p.as_str())
        );
        let policy = (self.policy)(&parts.method, parts.uri.path());
        let now = now_ms();
        let claimed = header(&parts.headers, NODE_HEADER).unwrap_or("").to_owned();

        // 1. Headers, window and sender, before a byte of the body is read.
        let pre = match self.verifier.precheck(
            &HeaderFacts {
                node: header(&parts.headers, NODE_HEADER),
                timestamp: header(&parts.headers, TIMESTAMP_HEADER),
                nonce: header(&parts.headers, NONCE_HEADER),
                signature: header(&parts.headers, SIGNATURE_HEADER),
            },
            now,
            &Admitting {
                ring: self.ring.as_ref(),
                admit,
            },
        ) {
            Ok(p) => p,
            Err(r) => return self.refused(&peer_addr, &claimed, r, on_refusal),
        };
        // With mutual TLS the client certificate must name the claimed sender.
        if let Some(cert) = parts.extensions.get::<PeerCertificate>()
            && !cert.names(pre.sender())
        {
            return self.refused(&peer_addr, &claimed, Refusal::Unauthorized, on_refusal);
        }

        // 2. The body, bounded by the route before reading.
        let declared = header(&parts.headers, "content-length").and_then(|v| v.parse::<u64>().ok());
        if declared.is_some_and(|n| n > u64::try_from(policy.body_limit).unwrap_or(u64::MAX)) {
            return refuse(
                StatusCode::PAYLOAD_TOO_LARGE,
                "too_large",
                "the request body is too large",
            );
        }
        let Ok(body) = to_bytes(body, policy.body_limit).await else {
            return refuse(
                StatusCode::PAYLOAD_TOO_LARGE,
                "too_large",
                "the request body is too large",
            );
        };

        // 3. Signature and audience, then the nonce.
        let verified = match self.verifier.finish(
            pre,
            &RequestFacts {
                method: parts.method.as_str(),
                path_and_query: &path_and_query,
                body_hash: &body_hash(&body),
                audience: "",
                range: header(&parts.headers, "range").unwrap_or(""),
                if_none_match: header(&parts.headers, "if-none-match").unwrap_or(""),
            },
        ) {
            Ok(v) => v,
            Err(r) => return self.refused(&peer_addr, &claimed, r, on_refusal),
        };
        match self.verifier.remember(&verified, now) {
            Ok(()) => {}
            Err(Refusal::Busy) => {
                on_refusal(&claimed, Refusal::Busy);
                // The request is authentic: say so in a way the peer can check.
                let answer = refuse(
                    StatusCode::SERVICE_UNAVAILABLE,
                    Refusal::Busy.code(),
                    Refusal::Busy.message(),
                );
                return self.sign_buffered(&verified, answer).await;
            }
            Err(r) => return self.refused(&peer_addr, &claimed, r, on_refusal),
        }

        // 4. The route, then the signed answer.
        if policy.long_poll {
            // Everything that needed the slot is done; the wait must not hold it.
            drop(slot);
        }
        parts.extensions.insert(PeerSender(verified.sender.clone()));
        parts.extensions.insert(PeerSlot(verified.slot));
        let response = next.run(Request::from_parts(parts, Body::from(body))).await;
        match policy.signing {
            AnswerSigning::Buffered => self.sign_buffered(&verified, response).await,
            AnswerSigning::Streaming => self.sign_streaming(&verified, response),
        }
    }

    fn stamp(&self, headers: &mut HeaderMap, signature: &str) {
        if let (Ok(node), Ok(sig)) = (
            HeaderValue::from_str(self.id()),
            HeaderValue::from_str(signature),
        ) {
            headers.insert(NODE_HEADER, node);
            headers.insert(SIGNATURE_HEADER, sig);
        }
        headers.insert(
            axum::http::header::CACHE_CONTROL,
            HeaderValue::from_static("no-store"),
        );
    }

    async fn sign_buffered(&self, verified: &Verified, response: Response) -> Response {
        let (mut parts, body) = response.into_parts();
        let Ok(bytes) = to_bytes(body, RESPONSE_LIMIT).await else {
            return refuse(
                StatusCode::INTERNAL_SERVER_ERROR,
                "too_large",
                "the answer is too large to sign",
            );
        };
        let signature = verified.sign_response(
            self.id(),
            parts.status.as_u16(),
            ResponseBody::Bytes(&bytes),
            header(&parts.headers, "etag").unwrap_or(""),
            header(&parts.headers, "content-range").unwrap_or(""),
        );
        self.stamp(&mut parts.headers, &signature);
        Response::from_parts(parts, Body::from(bytes))
    }

    fn sign_streaming(&self, verified: &Verified, response: Response) -> Response {
        let (mut parts, body) = response.into_parts();
        let signature = verified.sign_response(
            self.id(),
            parts.status.as_u16(),
            ResponseBody::Streaming,
            header(&parts.headers, "etag").unwrap_or(""),
            header(&parts.headers, "content-range").unwrap_or(""),
        );
        self.stamp(&mut parts.headers, &signature);
        Response::from_parts(parts, body)
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    use auth::{CLUSTER, LINK, ResponseFacts, SigningKeys, hex};
    use axum::Router;
    use axum::body::Bytes;
    use axum::routing::{get, post};
    use futures_util::StreamExt;
    use tower::ServiceExt;

    const SECRET: &[u8] = b"test-peer-secret-0123456789abcdef";

    struct Ring(Arc<SigningKeys>);

    impl KeyRing for Ring {
        fn keys(&self, sender: &str) -> Option<Arc<SigningKeys>> {
            (sender == "a").then(|| Arc::clone(&self.0))
        }
    }

    fn policy(method: &Method, path: &str) -> RoutePolicy {
        if path == "/ts" {
            RoutePolicy::STREAM
        } else if path == "/wait" {
            RoutePolicy::LONG_POLL
        } else {
            RoutePolicy::by_method(method)
        }
    }

    fn endpoint(domain: auth::Domain, id: &str) -> Arc<PeerEndpoint> {
        Arc::new(PeerEndpoint::new(
            "/p/v1",
            Verifier::new(domain, id),
            Arc::new(Ring(Arc::new(SigningKeys::single(domain, SECRET)))),
            policy,
        ))
    }

    fn app(ep: Arc<PeerEndpoint>) -> Router {
        let routes = Router::new()
            .route("/x", get(|| async { "hello" }))
            .route(
                "/x",
                post(|body: Bytes| async move { format!("{}", body.len()) }),
            )
            .route(
                "/ts",
                get(|| async {
                    let chunks = futures_util::stream::iter(
                        [b"one".to_vec(), b"two".to_vec()]
                            .into_iter()
                            .map(Ok::<_, std::io::Error>),
                    );
                    Body::from_stream(chunks)
                }),
            )
            .route(
                "/wait",
                get(|| async {
                    tokio::time::sleep(Duration::from_millis(1500)).await;
                    "late"
                }),
            )
            .route(
                "/etag",
                get(|headers: HeaderMap| async move {
                    let fresh = header(&headers, "if-none-match") == Some("\"e1\"");
                    let status = if fresh {
                        StatusCode::NOT_MODIFIED
                    } else {
                        StatusCode::OK
                    };
                    let body = if fresh { "" } else { "document" };
                    (status, [("etag", "\"e1\"")], body)
                }),
            )
            .route(
                "/range",
                get(|headers: HeaderMap| async move {
                    let full = b"0123456789";
                    match header(&headers, "range") {
                        Some("bytes=2-4") => (
                            StatusCode::PARTIAL_CONTENT,
                            [("content-range", "bytes 2-4/10")],
                            full[2..5].to_vec(),
                        ),
                        _ => (StatusCode::OK, [("content-range", "")], full.to_vec()),
                    }
                }),
            )
            .layer(axum::middleware::from_fn(move |req, next| {
                let ep = Arc::clone(&ep);
                async move { ep.guard(req, next).await }
            }));
        Router::new().nest("/p/v1", routes)
    }

    struct Signed {
        headers: Vec<(&'static str, String)>,
        nonce: String,
    }

    fn sign(domain: auth::Domain, method: &str, path: &str, body: &[u8], to: &str) -> Signed {
        let keys = SigningKeys::single(domain, SECRET);
        let nonce = auth::new_nonce().unwrap();
        let h = keys.sign_request(
            "a",
            &RequestFacts {
                method,
                path_and_query: path,
                body_hash: &body_hash(body),
                audience: to,
                range: "",
                if_none_match: "",
            },
            now_ms(),
            &nonce,
        );
        Signed {
            headers: vec![
                (NODE_HEADER, h.node),
                (TIMESTAMP_HEADER, h.timestamp),
                (NONCE_HEADER, h.nonce),
                (SIGNATURE_HEADER, h.signature),
            ],
            nonce,
        }
    }

    fn request(method: &str, path: &str, signed: Option<&Signed>, body: Body) -> Request {
        let mut b = Request::builder().method(method).uri(path);
        if let Some(s) = signed {
            for (n, v) in &s.headers {
                b = b.header(*n, v);
            }
        }
        b.body(body).unwrap()
    }

    async fn run(app: Router, req: Request) -> Response {
        tokio::time::timeout(Duration::from_secs(5), app.oneshot(req))
            .await
            .expect("the guard must answer without waiting for the body")
            .unwrap()
    }

    async fn body_of(r: Response) -> Bytes {
        to_bytes(r.into_body(), usize::MAX).await.unwrap()
    }

    /// A body that never ends, counting how many chunks were pulled from it.
    fn endless(pulled: &Arc<AtomicUsize>) -> Body {
        let pulled = Arc::clone(pulled);
        Body::from_stream(futures_util::stream::repeat_with(move || {
            pulled.fetch_add(1, Ordering::Relaxed);
            Ok::<_, std::io::Error>(Bytes::from(vec![0u8; 1024]))
        }))
    }

    #[tokio::test]
    async fn a_long_poll_does_not_hold_a_request_slot_while_it_waits() {
        let ep = endpoint(LINK, "b");
        let router = app(Arc::clone(&ep));
        let waits: Vec<_> = (0..MAX_INFLIGHT + 6)
            .map(|_| {
                let router = router.clone();
                let s = sign(LINK, "GET", "/p/v1/wait", b"", "b");
                tokio::spawn(async move {
                    router
                        .oneshot(request("GET", "/p/v1/wait", Some(&s), Body::empty()))
                        .await
                        .unwrap()
                        .status()
                })
            })
            .collect();
        tokio::time::sleep(Duration::from_millis(400)).await;
        // Every wait is in its route; a normal request still gets a slot.
        let s = sign(LINK, "GET", "/p/v1/x", b"", "b");
        let r = run(router, request("GET", "/p/v1/x", Some(&s), Body::empty())).await;
        assert_eq!(r.status(), 200, "the waits hold no slot");
        for w in waits {
            assert_eq!(w.await.unwrap(), 200, "a wait is answered when it ends");
        }
    }

    #[tokio::test]
    async fn a_signed_get_is_answered_and_the_answer_is_signed() {
        let ep = endpoint(CLUSTER, "b");
        let s = sign(CLUSTER, "GET", "/p/v1/x", b"", "b");
        let r = run(
            app(Arc::clone(&ep)),
            request("GET", "/p/v1/x", Some(&s), Body::empty()),
        )
        .await;
        assert_eq!(r.status(), 200);
        let sig = r.headers()[SIGNATURE_HEADER].to_str().unwrap().to_owned();
        assert_eq!(r.headers()[NODE_HEADER], "b");
        let body = body_of(r).await;
        assert_eq!(&body[..], b"hello");
        let keys = std::sync::Arc::new(SigningKeys::single(CLUSTER, SECRET));
        assert!(keys.verify_response(
            &ResponseFacts {
                nonce: &s.nonce,
                status: 200,
                body: ResponseBody::Bytes(&body),
                responder: "b",
                requester: "a",
                etag: "",
                content_range: "",
            },
            &sig
        ));
    }

    #[tokio::test]
    async fn an_unauthenticated_endless_body_is_refused_without_reading_it() {
        let ep = endpoint(CLUSTER, "b");
        let pulled = Arc::new(AtomicUsize::new(0));
        let r = run(app(ep), request("POST", "/p/v1/x", None, endless(&pulled))).await;
        assert_eq!(r.status(), 401);
        assert_eq!(
            pulled.load(Ordering::Relaxed),
            0,
            "no byte of the body was read"
        );
    }

    #[tokio::test]
    async fn an_unknown_sender_is_refused_before_the_body_like_a_bad_signature() {
        let ep = endpoint(CLUSTER, "b");
        let pulled = Arc::new(AtomicUsize::new(0));
        let mut s = sign(CLUSTER, "POST", "/p/v1/x", b"", "b");
        s.headers[0].1 = "stranger".into();
        let r = run(
            app(Arc::clone(&ep)),
            request("POST", "/p/v1/x", Some(&s), endless(&pulled)),
        )
        .await;
        assert_eq!(r.status(), 401);
        assert_eq!(pulled.load(Ordering::Relaxed), 0);
        let unknown = body_of(r).await;
        // A known sender with a bad signature gets byte for byte the same answer.
        let mut bad = sign(CLUSTER, "GET", "/p/v1/x", b"", "b");
        bad.headers[3].1 = hex(&[0u8; 32]);
        let r = run(
            app(ep),
            request("GET", "/p/v1/x", Some(&bad), Body::empty()),
        )
        .await;
        assert_eq!(r.status(), 401);
        assert_eq!(body_of(r).await, unknown);
    }

    #[tokio::test]
    async fn an_oversized_body_of_a_known_sender_is_refused_after_a_bounded_read() {
        let ep = endpoint(CLUSTER, "b");
        // A GET may carry no body at all: a declared length is refused before reading.
        let s = sign(CLUSTER, "GET", "/p/v1/x", b"", "b");
        let mut req = request("GET", "/p/v1/x", Some(&s), Body::from("x"));
        req.headers_mut()
            .insert("content-length", HeaderValue::from_static("1"));
        let r = run(app(Arc::clone(&ep)), req).await;
        assert_eq!(r.status(), 413);
        // A POST without a length: read only up to the route's limit, then refused.
        let pulled = Arc::new(AtomicUsize::new(0));
        let s = sign(CLUSTER, "POST", "/p/v1/x", b"", "b");
        let r = run(
            app(Arc::clone(&ep)),
            request("POST", "/p/v1/x", Some(&s), endless(&pulled)),
        )
        .await;
        assert_eq!(r.status(), 413);
        let read = pulled.load(Ordering::Relaxed);
        assert!(read <= CONTROL_BODY_LIMIT / 1024 + 2, "read {read} KiB");
        // A small body is fine.
        let s = sign(CLUSTER, "POST", "/p/v1/x", b"abc", "b");
        let r = run(
            app(ep),
            request("POST", "/p/v1/x", Some(&s), Body::from("abc")),
        )
        .await;
        assert_eq!(r.status(), 200);
        assert_eq!(&body_of(r).await[..], b"3");
    }

    #[tokio::test]
    async fn requests_signed_for_another_receiver_or_protocol_are_refused() {
        let ep = endpoint(CLUSTER, "b");
        let s = sign(CLUSTER, "GET", "/p/v1/x", b"", "c");
        let r = run(
            app(Arc::clone(&ep)),
            request("GET", "/p/v1/x", Some(&s), Body::empty()),
        )
        .await;
        assert_eq!(r.status(), 401);
        let s = sign(LINK, "GET", "/p/v1/x", b"", "b");
        let r = run(
            app(Arc::clone(&ep)),
            request("GET", "/p/v1/x", Some(&s), Body::empty()),
        )
        .await;
        assert_eq!(r.status(), 401);
        // And a cluster signature means nothing to a link endpoint.
        let link = endpoint(LINK, "b");
        let s = sign(CLUSTER, "GET", "/p/v1/x", b"", "b");
        let r = run(
            app(link),
            request("GET", "/p/v1/x", Some(&s), Body::empty()),
        )
        .await;
        assert_eq!(r.status(), 401);
    }

    #[tokio::test]
    async fn a_streaming_route_is_signed_over_streaming_and_passes_the_body_through() {
        let ep = endpoint(LINK, "pub");
        let s = sign(LINK, "GET", "/p/v1/ts", b"", "pub");
        let r = run(app(ep), request("GET", "/p/v1/ts", Some(&s), Body::empty())).await;
        assert_eq!(r.status(), 200);
        let sig = r.headers()[SIGNATURE_HEADER].to_str().unwrap().to_owned();
        let keys = std::sync::Arc::new(SigningKeys::single(LINK, SECRET));
        let facts = ResponseFacts {
            nonce: &s.nonce,
            status: 200,
            body: ResponseBody::Streaming,
            responder: "pub",
            requester: "a",
            etag: "",
            content_range: "",
        };
        assert!(keys.verify_response(&facts, &sig));
        assert!(!keys.verify_response(
            &ResponseFacts {
                status: 206,
                ..facts
            },
            &sig
        ));
        let mut stream = r.into_body().into_data_stream();
        let mut all = Vec::new();
        while let Some(chunk) = stream.next().await {
            all.extend_from_slice(&chunk.unwrap());
        }
        assert_eq!(all, b"onetwo");
    }

    #[tokio::test]
    async fn a_sender_over_its_quota_gets_a_signed_busy() {
        let ep = endpoint(CLUSTER, "b");
        ep.verifier_quota_for_tests(1);
        let s = sign(CLUSTER, "GET", "/p/v1/x", b"", "b");
        assert_eq!(
            run(
                app(Arc::clone(&ep)),
                request("GET", "/p/v1/x", Some(&s), Body::empty())
            )
            .await
            .status(),
            200
        );
        let s = sign(CLUSTER, "GET", "/p/v1/x", b"", "b");
        let r = run(app(ep), request("GET", "/p/v1/x", Some(&s), Body::empty())).await;
        assert_eq!(r.status(), 503);
        let sig = r.headers()[SIGNATURE_HEADER].to_str().unwrap().to_owned();
        let body = body_of(r).await;
        assert!(String::from_utf8_lossy(&body).contains("busy"));
        let keys = std::sync::Arc::new(SigningKeys::single(CLUSTER, SECRET));
        assert!(keys.verify_response(
            &ResponseFacts {
                nonce: &s.nonce,
                status: 503,
                body: ResponseBody::Bytes(&body),
                responder: "b",
                requester: "a",
                etag: "",
                content_range: "",
            },
            &sig
        ));
    }

    /// Serves `app` on a loopback port; returns the base URL.
    async fn serve(app: Router) -> String {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(crate::serve_router(
            listener,
            tokio_util::sync::CancellationToken::new(),
            app,
        ));
        format!("http://{addr}")
    }

    #[tokio::test]
    async fn the_client_speaks_every_kind_of_call_with_a_real_endpoint() {
        use client::{Call, FetchError, PeerClient};
        let base = serve(app(endpoint(LINK, "pub"))).await;
        let keys = std::sync::Arc::new(SigningKeys::single(LINK, SECRET));
        let client = PeerClient::new(LINK, "a", None).unwrap();
        let call = |path: &'static str| Call {
            keys: std::sync::Arc::clone(&keys),
            peer: "pub",
            base_url: &base,
            path,
            limit: 1024,
            timeout: Duration::from_secs(5),
        };

        let f = client.get(&call("/p/v1/x")).await.unwrap();
        assert_eq!(&f.body[..], b"hello");

        // Conditional: a fresh copy is 304, a stale one the document.
        let f = client
            .get_if_none_match(&call("/p/v1/etag"), "\"old\"")
            .await
            .unwrap()
            .unwrap();
        assert_eq!(f.etag.as_deref(), Some("\"e1\""));
        assert!(
            client
                .get_if_none_match(&call("/p/v1/etag"), "\"e1\"")
                .await
                .unwrap()
                .is_none()
        );

        // Ranged.
        let f = client
            .get_range(&call("/p/v1/range"), 2, Some(4))
            .await
            .unwrap();
        assert_eq!(f.status, 206);
        assert_eq!(&f.body[..], b"234");
        assert_eq!(f.content_range.as_deref(), Some("bytes 2-4/10"));

        // Streamed.
        let mut s = client
            .get_stream(&call("/p/v1/ts"), Duration::from_secs(2))
            .await
            .unwrap();
        let mut all = Vec::new();
        while let Some(chunk) = s.next_chunk().await.unwrap() {
            all.extend_from_slice(&chunk);
        }
        assert_eq!(all, b"onetwo");
        // A buffered call to a streaming route does not verify, and the other way round.
        assert_eq!(
            client.get(&call("/p/v1/ts")).await.unwrap_err(),
            FetchError::BadSignature
        );
        assert_eq!(
            client
                .get_stream(&call("/p/v1/x"), Duration::from_secs(2))
                .await
                .unwrap_err(),
            FetchError::BadSignature
        );

        // Another peer id, other keys or another protocol: refused or not verified.
        let wrong_peer = Call {
            peer: "someone-else",
            ..call("/p/v1/x")
        };
        assert!(matches!(
            client.get(&wrong_peer).await.unwrap_err(),
            FetchError::Refused(_)
        ));
        let cluster_keys = std::sync::Arc::new(SigningKeys::single(CLUSTER, SECRET));
        let cluster_client = PeerClient::new(CLUSTER, "a", None).unwrap();
        let crossed = Call {
            keys: std::sync::Arc::clone(&cluster_keys),
            ..call("/p/v1/x")
        };
        assert_eq!(
            cluster_client.get(&crossed).await.unwrap_err(),
            FetchError::Refused("unauthorized".into())
        );
        // Keys of the wrong protocol are never sent.
        assert!(matches!(
            client.get(&crossed).await.unwrap_err(),
            FetchError::Unreachable(_)
        ));
    }

    #[tokio::test]
    async fn an_unsigned_refusal_shows_only_known_codes() {
        let liar = Router::new().route(
            "/p/v1/x",
            get(|| async { refuse(StatusCode::UNAUTHORIZED, "please-run-rm-rf", "forged") }),
        );
        let base = serve(liar).await;
        let keys = std::sync::Arc::new(SigningKeys::single(CLUSTER, SECRET));
        let client = client::PeerClient::new(CLUSTER, "a", None).unwrap();
        let call = client::Call {
            keys: std::sync::Arc::clone(&keys),
            peer: "b",
            base_url: &base,
            path: "/p/v1/x",
            limit: 1024,
            timeout: Duration::from_secs(5),
        };
        assert_eq!(
            client.get(&call).await.unwrap_err(),
            client::FetchError::Refused("unauthorized".into())
        );
        // And a 503 without a signature is no `busy`.
        let busy = Router::new().route(
            "/p/v1/x",
            get(|| async { refuse(StatusCode::SERVICE_UNAVAILABLE, "busy", "busy") }),
        );
        let base = serve(busy).await;
        let call = client::Call {
            base_url: &base,
            ..call
        };
        assert!(matches!(
            client.get(&call).await.unwrap_err(),
            client::FetchError::Unreachable(_)
        ));
    }

    #[test]
    fn the_refusal_log_is_rate_limited_and_bounded() {
        let log = RefusalLog::default();
        let t0 = Instant::now();
        assert!(log.should_log("1.2.3.4", t0));
        assert!(!log.should_log("1.2.3.4", t0 + Duration::from_secs(1)));
        assert!(log.should_log("1.2.3.4", t0 + Duration::from_secs(61)));
        for i in 0..5000 {
            log.should_log(&format!("10.0.{}.{}", i / 256, i % 256), t0);
        }
        assert!(log.len() <= REFUSAL_LOG_CAPACITY);
        // Once the remembered ones are old, new addresses are logged again.
        assert!(log.should_log("9.9.9.9", t0 + Duration::from_secs(200)));
    }
}
