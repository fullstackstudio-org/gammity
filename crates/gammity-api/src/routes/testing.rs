//! "Save & test" endpoints of the settings that connect outward (task 18.5, B1):
//!
//! | Endpoint | Tests |
//! |---|---|
//! | `POST /softcams/test` | a login to the newcamd server (no ECM is sent) |
//! | `POST /epg/sources/test` | one fetch and parse of the XMLTV document |
//! | `POST /auth/backends/test` | one question to an access backend |
//! | `POST /link/peers/test` | the key, the grant and the listener of a peer |
//! | `POST /link/upstreams/test` | `hello` (version, clock) and the catalogue of an upstream |
//! | `POST /monitoring/test` | a test message through an alert exporter, or a connect |
//! | `POST /hooks/test` | one call to a hook endpoint (any type) |
//!
//! All of them are admin routes (they take secrets and reach out to addresses of the body),
//! share one rate limit and concurrency cap ([`Limits`]) and a time box each, and **never
//! persist anything**: they test the candidate in the request body, so the form can test
//! before or right after saving. The body is `{ "id": "<entry id>", "<kind>": { ... } }`; a
//! secret that the form never saw arrives as the placeholder `"***"` and is replaced by the
//! stored secret of the entry **with the same id** (never by position, never of another id,
//! see [`gammity_config::redact`]); without a stored counterpart the request is refused (`422
//! unresolved_secret`). The answers never contain a secret ([`crate::dto::TestResponse`]).

#![allow(
    clippy::result_large_err,
    reason = "errors are ready HTTP responses handed straight back to axum, once per request"
)]

use std::collections::VecDeque;
use std::future::Future;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use axum::body::Bytes;
use axum::extract::State;
use axum::http::{HeaderValue, StatusCode, header};
use axum::response::Response;
use gammity_config::model::{
    AuthBackend, EpgSource, EpgSourceType, Exporter, HookEndpoint, LinkPeer, LinkUpstream,
    MIN_LINK_KEY_LEN, Softcam,
};
use gammity_config::redact;
use gammity_core::access::{AccessProtocol, AccessRequest};
use gammity_core::{OutputId, StreamId};
use serde::de::DeserializeOwned;
use serde_json::{Value, json};
use tokio::sync::{OwnedSemaphorePermit, Semaphore};

use crate::ApiState;
use crate::dto::{ErrorDetail, TestResponse};
use crate::router::{fail, ok};
use crate::routes::mutate;

/// Tests and probes allowed in any 60 seconds.
const PER_MINUTE: usize = 30;
/// Tests and probes running at the same time.
const CONCURRENT: usize = 4;

/// The rate limit and the concurrency cap of the test and probe endpoints: every
/// request is admitted by [`Limits::admit`] before it does anything. Shared by the clones of
/// an [`ApiState`].
#[derive(Debug, Clone)]
pub(crate) struct Limits {
    gate: Arc<Semaphore>,
    recent: Arc<Mutex<VecDeque<Instant>>>,
}

impl Default for Limits {
    fn default() -> Self {
        Self {
            gate: Arc::new(Semaphore::new(CONCURRENT)),
            recent: Arc::new(Mutex::new(VecDeque::new())),
        }
    }
}

fn too_many(message: &str, retry_s: u64) -> Response {
    let mut response = fail(StatusCode::TOO_MANY_REQUESTS, "rate_limited", message, &[]);
    if let Ok(value) = HeaderValue::from_str(&retry_s.max(1).to_string()) {
        response.headers_mut().insert(header::RETRY_AFTER, value);
    }
    response
}

impl Limits {
    /// Admits one test: at most [`PER_MINUTE`] a minute and [`CONCURRENT`] at once. The
    /// permit frees its place when dropped.
    pub(crate) fn admit(&self) -> Result<OwnedSemaphorePermit, Response> {
        {
            let mut recent = self.recent.lock().unwrap_or_else(PoisonError::into_inner);
            let now = Instant::now();
            while recent
                .front()
                .is_some_and(|t| now.duration_since(*t) >= Duration::from_secs(60))
            {
                recent.pop_front();
            }
            if recent.len() >= PER_MINUTE {
                let wait = recent.front().map_or(1, |t| {
                    60u64.saturating_sub(now.duration_since(*t).as_secs())
                });
                return Err(too_many(
                    &format!("at most {PER_MINUTE} tests a minute; try again in {wait} s"),
                    wait,
                ));
            }
            // Count only what is admitted: a refused request must not extend the wait.
            let Ok(permit) = Arc::clone(&self.gate).try_acquire_owned() else {
                return Err(too_many(
                    &format!("{CONCURRENT} tests are running already; try again in a moment"),
                    2,
                ));
            };
            recent.push_back(now);
            Ok(permit)
        }
    }
}

/// Reads the body of a test request and admits it.
pub(crate) fn begin(
    api: &ApiState,
    body: &Bytes,
) -> Result<(OwnedSemaphorePermit, Value), Response> {
    let permit = api.probes().admit()?;
    let value = mutate::json_body(body)?;
    Ok((permit, value))
}

fn bad_request(message: &str) -> Response {
    fail(StatusCode::BAD_REQUEST, "bad_request", message, &[])
}

/// One step down into a wrapped candidate.
pub(crate) enum Pick {
    /// An object key.
    Key(&'static str),
    /// The first (only) element of a list.
    First,
}

/// Puts the secrets of the stored entry (the one with the same id) back into a candidate that
/// was wrapped in the shape of the config (`{ "epg": { "sources": [ entry ] } }`), then returns
/// the entry again (`pick` walks down to it). Refuses a placeholder without a stored secret.
pub(crate) fn restored(
    api: &ApiState,
    mut wrapped: Value,
    pick: &[Pick],
) -> Result<Value, Response> {
    let current = mutate::to_json(&api.config().config());
    let issues = redact::restore(&mut wrapped, &current, "");
    if !issues.is_empty() {
        let details: Vec<ErrorDetail> = issues
            .iter()
            .map(|i| ErrorDetail {
                path: i.path.clone(),
                message: i.message.clone(),
            })
            .collect();
        return Err(fail(
            StatusCode::UNPROCESSABLE_ENTITY,
            "unresolved_secret",
            "a secret is shown as *** but this entry has no stored value for it: enter the value",
            &details,
        ));
    }
    let mut at = &wrapped;
    for step in pick {
        let next = match step {
            Pick::Key(key) => at.get(key),
            Pick::First => at.get(0),
        };
        at = next.ok_or_else(|| bad_request("the candidate could not be read"))?;
    }
    Ok(at.clone())
}

/// The candidate entry of `kind` in the body, with `id` set (from the entry or the body's own
/// `id`), as a JSON object.
pub(crate) fn entry_of(body: &Value, kind: &str) -> Result<Value, Response> {
    let mut entry = body
        .get(kind)
        .filter(|v| v.is_object())
        .cloned()
        .ok_or_else(|| bad_request(&format!("send the entry to test as `{kind}`")))?;
    let has_id = entry
        .get("id")
        .and_then(Value::as_str)
        .is_some_and(|s| !s.is_empty());
    if !has_id {
        match body
            .get("id")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
        {
            Some(id) => entry["id"] = Value::String(id.to_owned()),
            None => {
                return Err(bad_request(&format!(
                    "the `{kind}` needs an id (so a secret shown as *** finds its stored value)"
                )));
            }
        }
    }
    Ok(entry)
}

/// Parses a restored candidate; a mistake in it is a `422 invalid_entry`.
pub(crate) fn typed<T: DeserializeOwned>(value: Value, kind: &str) -> Result<T, Response> {
    serde_json::from_value(value).map_err(|e| {
        fail(
            StatusCode::UNPROCESSABLE_ENTITY,
            "invalid_entry",
            &format!("the {kind} is not valid: {e}"),
            &[],
        )
    })
}

/// A candidate that is one element of a list of the config (`softcam[]`,
/// `epg.sources[]`, ...): found by `kind` in the body, restored against the stored entry with
/// the same id, parsed.
fn candidate<T: DeserializeOwned>(
    api: &ApiState,
    body: &Value,
    kind: &str,
    wrap: &[&'static str],
) -> Result<T, Response> {
    let entry = entry_of(body, kind)?;
    let mut wrapped = Value::Array(vec![entry]);
    for key in wrap.iter().rev() {
        wrapped = json!({ *key: wrapped });
    }
    let mut pick: Vec<Pick> = wrap.iter().map(|k| Pick::Key(k)).collect();
    pick.push(Pick::First);
    typed(restored(api, wrapped, &pick)?, kind)
}

/// Runs `fut` for at most `secs` seconds; a test that does not answer is a failed test.
pub(crate) async fn boxed<F>(secs: u64, started: Instant, fut: F) -> TestResponse
where
    F: Future<Output = TestResponse>,
{
    match tokio::time::timeout(Duration::from_secs(secs), fut).await {
        Ok(response) => response,
        Err(_) => TestResponse::fail(format!("no answer within {secs} s")).took(started),
    }
}

fn millis(d: Duration) -> String {
    format!("{} ms", d.as_millis())
}

// ---- softcams ---------------------------------------------------------------------------

/// `POST /softcams/test` `{ "id", "softcam": {..} }`: logs in once to the newcamd server and
/// drops the connection. No ECM or EMM is sent, so the card is not touched. Note that a server
/// that allows one connection per user may drop the connection of the running softcam while
/// the test logs in.
pub(crate) async fn softcam(State(api): State<ApiState>, body: Bytes) -> Response {
    let (_permit, value) = match begin(&api, &body) {
        Ok(x) => x,
        Err(r) => return r,
    };
    let softcam: Softcam = match candidate(&api, &value, "softcam", &["softcam"]) {
        Ok(s) => s,
        Err(r) => return r,
    };
    let started = Instant::now();
    let limit = u64::from(softcam.timeout_s.max(1)) + 4;
    let result = boxed(limit, started, async {
        let found = match gammity_cas::test_login(&softcam).await {
            Ok(found) => found,
            Err(message) => {
                return TestResponse::fail(format!("the softcam cannot be used: {message}"))
                    .took(started);
            }
        };
        let answer = if found.error.is_none() {
            let card = found.card.as_ref();
            let summary = match card {
                Some(c) => format!(
                    "Logged in; card CAID {:04X} with {} provider{}",
                    c.caid,
                    c.providers.len(),
                    if c.providers.len() == 1 { "" } else { "s" }
                ),
                None => "Logged in".to_owned(),
            };
            let mut t = TestResponse::pass(summary);
            if let Some(c) = card {
                t = t
                    .with("CAID", format!("{:04X}", c.caid))
                    .with(
                        "Providers",
                        c.providers
                            .iter()
                            .map(|p| format!("{:06X}", p.ident))
                            .collect::<Vec<_>>()
                            .join(", "),
                    )
                    .with("Card updates (AU)", if c.au { "yes" } else { "no" });
            }
            t
        } else {
            TestResponse::fail(found.error.clone().unwrap_or_default())
        };
        answer
            .with("Server", format!("{}:{}", softcam.host, softcam.port))
            .with("Login time", millis(found.elapsed))
            .took(started)
    })
    .await;
    ok(&api, &result)
}

// ---- EPG sources ------------------------------------------------------------------------

/// `POST /epg/sources/test` `{ "id", "source": {..} }`: fetches and parses the XMLTV document
/// once (at most 45 s; the document limits of the engine apply) and says what it holds.
pub(crate) async fn epg_source(State(api): State<ApiState>, body: Bytes) -> Response {
    let (_permit, value) = match begin(&api, &body) {
        Ok(x) => x,
        Err(r) => return r,
    };
    let source: EpgSource = match candidate(&api, &value, "source", &["epg", "sources"]) {
        Ok(s) => s,
        Err(r) => return r,
    };
    if source.kind == EpgSourceType::Eit {
        return fail(
            StatusCode::UNPROCESSABLE_ENTITY,
            "not_testable",
            "an EIT source reads the signal of a running stream; there is no document to fetch \
             (its state is on the Guide page)",
            &[],
        );
    }
    let started = Instant::now();
    let limits = gammity_epg::Limits {
        max_download_bytes: 64 * 1024 * 1024,
        ..gammity_epg::Limits::default()
    };
    let location = match (&source.url, &source.path) {
        (Some(url), _) => gammity_config::redact::redact_url(url),
        (None, Some(path)) => path.clone(),
        (None, None) => String::new(),
    };
    let result = boxed(45, started, async {
        match gammity_epg::test_source(&source, limits).await {
            Ok(found) => {
                let span = match (found.first, found.last) {
                    (Some(a), Some(b)) => Some(format!(
                        "{} to {}",
                        gammity_epg::format_rfc3339(a),
                        gammity_epg::format_rfc3339(b)
                    )),
                    _ => None,
                };
                let mut t = TestResponse::pass(format!(
                    "Read {} channels with {} programmes",
                    found.channels, found.events
                ))
                .with("Document", format!("{} bytes", found.bytes))
                .with("Channels", found.channels.to_string())
                .with("Programmes", found.events.to_string())
                .with_opt("Time span", span);
                if !found.warnings.is_empty() {
                    t = t.with("Warnings", found.warnings.len().to_string());
                    // Labels are unique: the dashboard keys its list on them.
                    for (n, w) in found.warnings.iter().take(3).enumerate() {
                        t = t.with(&format!("Warning {}", n + 1), w.clone());
                    }
                }
                t.took(started)
            }
            Err(message) => TestResponse::fail(message).took(started),
        }
    })
    .await;
    ok(&api, &result.with("Location", location))
}

// ---- access backends --------------------------------------------------------------------

/// The made-up client of `POST /auth/backends/test`.
#[derive(Debug, Default, serde::Deserialize)]
#[serde(default)]
struct SampleClient {
    stream: Option<String>,
    output: Option<String>,
    protocol: Option<String>,
    ip: Option<std::net::IpAddr>,
    user_agent: Option<String>,
    token: Option<String>,
    user: Option<String>,
    path: Option<String>,
    host: Option<String>,
    query: Vec<(String, String)>,
}

fn protocol_of(name: Option<&str>) -> Option<AccessProtocol> {
    let name = name.unwrap_or("http_ts");
    [
        AccessProtocol::HttpTs,
        AccessProtocol::Hls,
        AccessProtocol::Dash,
        AccessProtocol::Icecast,
        AccessProtocol::Srt,
        AccessProtocol::SrtPublish,
        AccessProtocol::RistPublish,
        AccessProtocol::RtmpPublish,
        AccessProtocol::Rtmp,
        AccessProtocol::Epg,
    ]
    .into_iter()
    .find(|p| p.as_str() == name)
}

/// `POST /auth/backends/test` `{ "id", "backend": {..}, "sample": { "stream", "output",
/// "protocol", "ip", "token", "user", "user_agent", "path", "host", "query": [[k, v]] } }`:
/// asks the backend about the made-up client once, with no cache, and tells the decision.
/// An HTTP backend that cannot be reached is `ok: false` even when `on_error` would admit.
pub(crate) async fn auth_backend(State(api): State<ApiState>, body: Bytes) -> Response {
    let (_permit, value) = match begin(&api, &body) {
        Ok(x) => x,
        Err(r) => return r,
    };
    let backend: AuthBackend = match candidate(&api, &value, "backend", &["auth", "backends"]) {
        Ok(s) => s,
        Err(r) => return r,
    };
    let sample: SampleClient = match value.get("sample") {
        None | Some(Value::Null) => SampleClient::default(),
        Some(v) => match serde_json::from_value(v.clone()) {
            Ok(s) => s,
            Err(e) => return bad_request(&format!("`sample` is not valid: {e}")),
        },
    };
    let Some(protocol) = protocol_of(sample.protocol.as_deref()) else {
        return bad_request("`sample.protocol` is not a delivery protocol");
    };
    let mut request = AccessRequest::new(
        StreamId::new(sample.stream.as_deref().unwrap_or("test")),
        OutputId::new(sample.output.as_deref().unwrap_or("test")),
        protocol,
    );
    request.ip = sample.ip;
    request.user_agent = sample.user_agent;
    request.token = sample.token;
    request.user = sample.user;
    request.path = sample.path;
    request.host = sample.host;
    request.query = sample.query;
    // The answer must not be a cached or counted one: no connection is reserved.
    request.probe = true;
    let limit = match &backend {
        AuthBackend::Http(h) => u64::from(h.timeout_ms) / 1000 + 4,
        AuthBackend::Static(_) | AuthBackend::Signed(_) => 2,
    };
    let started = Instant::now();
    let kind = match &backend {
        AuthBackend::Http(_) => "HTTP",
        AuthBackend::Static(_) => "static",
        AuthBackend::Signed(_) => "signed",
    };
    let result = boxed(limit, started, async {
        let built = crate::auth::backend::Backend::build(&backend);
        let (decision, detail) = built.decide_detailed(&request).await;
        let status = detail.status.clone();
        let asked = !detail.on_error && detail.kind != "broken";
        let mut t = if !asked {
            TestResponse::fail(match status.as_deref() {
                Some("timeout") => "The backend did not answer in time".to_owned(),
                Some(s) if s.chars().all(|c| c.is_ascii_digit()) => {
                    format!("The backend answered HTTP {s}, which is neither admit (200) nor refuse (4xx)")
                }
                _ if detail.kind == "broken" => {
                    "The backend cannot be used (an unresolvable secret or a bad url)".to_owned()
                }
                _ => "The backend could not be asked".to_owned(),
            })
        } else if decision.allow {
            TestResponse::pass("The backend admits the sample client")
        } else {
            TestResponse::pass(format!(
                "The backend refuses the sample client{}",
                decision
                    .reason
                    .as_deref()
                    .map(|r| format!(": {r}"))
                    .unwrap_or_default()
            ))
        };
        t = t
            .with("Backend type", kind)
            .with("Decision", if decision.allow { "admit" } else { "refuse" })
            .with_opt("HTTP status", status)
            .with_opt("Reason", decision.reason.clone())
            .with_opt("User", decision.user.clone())
            .with_opt(
                "Session limit",
                decision.max_duration.map(|d| format!("{} s", d.as_secs())),
            );
        if !asked {
            t = t.with("Fallback (on_error)", if decision.allow { "admit" } else { "refuse" });
        }
        t.took(started)
    })
    .await;
    ok(&api, &result)
}

// ---- link -------------------------------------------------------------------------------

fn key_problem(path: &str, key: &gammity_config::secret::Secret) -> Option<String> {
    match key.resolve() {
        Err(e) => Some(format!("{path}: {e}")),
        Ok(v) if v.len() < MIN_LINK_KEY_LEN => Some(format!(
            "{path} is {} bytes long after resolving, at least {MIN_LINK_KEY_LEN} are needed",
            v.len()
        )),
        Ok(_) => None,
    }
}

/// `POST /link/peers/test` `{ "id", "peer": {..} }`: checks a peer entry of this server
/// without a connection (peers connect to us): that its key (and `previous_key`) resolve and
/// are long enough, which streams the grant shows it, and whether a listener serves the
/// `link` role. The peer's own end is tested with `POST /link/upstreams/test` there.
pub(crate) async fn link_peer(State(api): State<ApiState>, body: Bytes) -> Response {
    let (_permit, value) = match begin(&api, &body) {
        Ok(x) => x,
        Err(r) => return r,
    };
    let peer: LinkPeer = match candidate(&api, &value, "peer", &["link", "peers"]) {
        Ok(s) => s,
        Err(r) => return r,
    };
    check_peer(&api, &peer)
}

/// The test of a peer entry (`POST /link/peers/test`, and `POST /nodes/test` for a
/// downstream).
pub(crate) fn check_peer(api: &ApiState, peer: &LinkPeer) -> Response {
    let started = Instant::now();
    let config = api.config().effective();
    let mut problems = Vec::new();
    problems.extend(key_problem("key", &peer.key));
    if let Some(previous) = &peer.previous_key {
        problems.extend(key_problem("previous_key", previous));
    }
    let listener = config
        .http
        .listeners
        .iter()
        .any(|l| l.roles.contains(&gammity_config::model::ListenerRole::Link));
    if !listener {
        problems.push("no HTTP listener has the `link` role, so no peer can connect".to_owned());
    }
    let visible = config
        .streams
        .iter()
        .filter(|s| crate::link::grants::visible(peer, s))
        .count();
    let mut t = if problems.is_empty() {
        TestResponse::pass(format!(
            "The peer entry is usable; it sees {visible} stream{}",
            if visible == 1 { "" } else { "s" }
        ))
    } else {
        TestResponse::fail(problems.join("; "))
    };
    t = t
        .with("Streams visible", visible.to_string())
        .with("Link listener", if listener { "yes" } else { "no" })
        .with("Enabled", if peer.enabled { "yes" } else { "no" })
        .with(
            "Shares",
            peer.share
                .iter()
                .map(|s| s.as_str())
                .collect::<Vec<_>>()
                .join(", "),
        )
        .with("Link id of this server", api.link().link_id(&config));
    ok(api, &t.took(started))
}

/// `POST /link/upstreams/test` `{ "id", "upstream": {..} }`: signs a `hello` to the other
/// server, then reads the first page of its catalogue; tells the version, the clock skew and
/// the number of streams it shows this server.
pub(crate) async fn link_upstream(State(api): State<ApiState>, body: Bytes) -> Response {
    let (_permit, value) = match begin(&api, &body) {
        Ok(x) => x,
        Err(r) => return r,
    };
    let upstream: LinkUpstream = match candidate(&api, &value, "upstream", &["link", "upstreams"]) {
        Ok(s) => s,
        Err(r) => return r,
    };
    check_upstream(&api, &upstream).await
}

/// The test of an upstream entry (`POST /link/upstreams/test`, and `POST /nodes/test` for an
/// upstream).
pub(crate) async fn check_upstream(api: &ApiState, upstream: &LinkUpstream) -> Response {
    use crate::link::client::{HttpUpstreamApi, UpstreamApi};
    let started = Instant::now();
    if upstream.url.starts_with("http://") && !upstream.allow_plaintext {
        let t = TestResponse::fail("an http:// address needs `allow_plaintext` to be on")
            .with("Address", upstream.url.clone())
            .took(started);
        return ok(api, &t);
    }
    let result = boxed(40, started, async {
        let client = match HttpUpstreamApi::new(upstream) {
            Ok(c) => c,
            Err(message) => {
                return TestResponse::fail(format!("the upstream cannot be used: {message}"))
                    .with("Address", upstream.url.clone())
                    .took(started);
            }
        };
        let hello = match client.hello().await {
            Ok(h) => h,
            Err(e) => {
                return TestResponse::fail(crate::link::state::classify(&e).1)
                    .with("Address", upstream.url.clone())
                    .took(started);
            }
        };
        let mut t = TestResponse::pass(format!(
            "Connected to gammity {} (link protocol {})",
            hello.hello.version, hello.hello.protocol
        ))
        .with("Address", upstream.url.clone())
        .with("Server link id", hello.hello.id.clone())
        .with("Version", hello.hello.version.clone())
        .with("Protocol", hello.hello.protocol.to_string())
        .with("Clock skew", format!("{} ms", hello.skew_ms))
        .with("Shared with this server", hello.hello.share.join(", "));
        if hello.hello.protocol != crate::link::PROTOCOL {
            t = TestResponse::fail(format!(
                "The server speaks link protocol {}, this one {}",
                hello.hello.protocol,
                crate::link::PROTOCOL
            ))
            .with("Address", upstream.url.clone())
            .with("Version", hello.hello.version.clone());
        } else if let Some(hint) = crate::link::state::skew_hint(hello.skew_ms) {
            t.summary = format!("{}; {hint}", t.summary);
        }
        match client.catalogue(None, 500).await {
            Ok(page) => {
                let more = page.next.is_some();
                t = t.with(
                    "Catalogue",
                    format!(
                        "{}{} streams",
                        page.streams.len(),
                        if more { "+" } else { "" }
                    ),
                );
            }
            Err(e) => {
                t = t.with("Catalogue", crate::link::state::classify(&e).1);
            }
        }
        t.took(started)
    })
    .await;
    ok(api, &result)
}

// ---- monitoring -------------------------------------------------------------------------

/// `host:port` of an address with an optional port.
fn host_port(address: &str, default: u16) -> Option<(String, u16)> {
    if let Ok(sock) = address.parse::<std::net::SocketAddr>() {
        return Some((sock.ip().to_string(), sock.port()));
    }
    match address.rsplit_once(':') {
        Some((host, port)) if !host.contains(':') => {
            port.parse().ok().map(|p| (host.to_owned(), p))
        }
        _ if address.is_empty() => None,
        _ => Some((address.trim_matches(['[', ']']).to_owned(), default)),
    }
}

async fn connect_check(host: &str, port: u16, secs: u64) -> Result<Duration, String> {
    let started = Instant::now();
    let connect = tokio::net::TcpStream::connect((host, port));
    match tokio::time::timeout(Duration::from_secs(secs.max(1)), connect).await {
        Err(_) => Err("connect timed out".to_owned()),
        Ok(Err(e)) => Err(format!("cannot connect: {e}")),
        Ok(Ok(_)) => Ok(started.elapsed()),
    }
}

/// `POST /monitoring/test` `{ "id", "exporter": {..} }`: an alert exporter (webhook, Slack,
/// Telegram, e-mail) sends one clearly marked test message in one attempt; a metrics exporter
/// (InfluxDB, Zabbix) has no message to send, so the test connects to its address.
pub(crate) async fn exporter(State(api): State<ApiState>, body: Bytes) -> Response {
    use crate::monitoring::{self, TestError};
    let (_permit, value) = match begin(&api, &body) {
        Ok(x) => x,
        Err(r) => return r,
    };
    let exporter: Exporter = match candidate(&api, &value, "exporter", &["monitoring", "exporters"])
    {
        Ok(s) => s,
        Err(r) => return r,
    };
    let started = Instant::now();
    let result = boxed(40, started, async {
        match monitoring::test_exporter_entry(&api, &exporter).await {
            Ok(outcome) => {
                let t = if outcome.ok {
                    TestResponse::pass("The receiver accepted the test message")
                } else {
                    TestResponse::fail(
                        outcome
                            .error
                            .clone()
                            .unwrap_or_else(|| "the receiver refused the message".to_owned()),
                    )
                };
                t.with("Exporter type", exporter.kind())
                    .with("Delivery time", format!("{} ms", outcome.duration_ms))
                    .took(started)
            }
            Err(TestError::Setup(message)) => {
                TestResponse::fail(format!("the exporter cannot be set up: {message}"))
                    .with("Exporter type", exporter.kind())
                    .took(started)
            }
            Err(TestError::Unknown) => TestResponse::fail("unknown exporter").took(started),
            Err(TestError::NotAnAlert(kind)) => {
                let target = match &exporter {
                    Exporter::Zabbix(z) => host_port(&z.address, 10051),
                    Exporter::Influxdb(i) => reqwest::Url::parse(&i.url).ok().and_then(|u| {
                        u.host_str()
                            .map(str::to_owned)
                            .zip(u.port_or_known_default())
                    }),
                    _ => None,
                };
                match target {
                    None => TestResponse::fail("the address is not valid").took(started),
                    Some((host, port)) => match connect_check(&host, port, 5).await {
                        Ok(took) => TestResponse::pass(format!(
                            "A {kind} exporter pushes metrics on its own; the receiver accepts connections"
                        ))
                        .with("Connect time", millis(took))
                        .took(started),
                        Err(e) => TestResponse::fail(e).took(started),
                    },
                }
                .with("Exporter type", kind)
            }
        }
    })
    .await;
    ok(&api, &result)
}

/// `POST /hooks/test` `{ "id", "endpoint": {..}, "stream", "input" }`: one call with `test:
/// true` to a hook endpoint (single attempt, no cache, no breaker, nothing counted) and what
/// it made of it. `stream` and `input` pick the binding of an `input_resolve` endpoint, `stream`
/// and `output` that of an `output_resolve` endpoint (else the first bound input or output,
/// else a sample). A `session_events` test sends one sample batch straight to the receiver
/// (nothing is spooled); a `source_discover` test parses the answer and stores nothing. A script endpoint runs only while scripts are on in
/// this process. The answer never holds an address or a credential.
pub(crate) async fn hook(State(api): State<ApiState>, body: Bytes) -> Response {
    let (_permit, value) = match begin(&api, &body) {
        Ok(x) => x,
        Err(r) => return r,
    };
    let endpoint: HookEndpoint = match candidate(&api, &value, "endpoint", &["hooks", "endpoints"])
    {
        Ok(e) => e,
        Err(r) => return r,
    };
    match crate::routes::hooks::test_endpoint(&api, endpoint, &value).await {
        Ok(result) => ok(&api, &result),
        Err(r) => r,
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    #[test]
    fn host_port_splits_an_address() {
        assert_eq!(
            host_port("zbx.example.net", 10051),
            Some(("zbx.example.net".into(), 10051))
        );
        assert_eq!(
            host_port("zbx.example.net:1234", 10051),
            Some(("zbx.example.net".into(), 1234))
        );
        assert_eq!(host_port("[::1]:99", 10051), Some(("::1".into(), 99)));
        assert_eq!(host_port("", 10051), None);
    }

    #[test]
    fn the_limit_admits_a_few_at_once_and_a_number_a_minute() {
        let limits = Limits::default();
        let held: Vec<_> = (0..CONCURRENT).map(|_| limits.admit().unwrap()).collect();
        let busy = limits.admit().unwrap_err();
        assert_eq!(busy.status(), StatusCode::TOO_MANY_REQUESTS);
        drop(held);
        // The four above count against the minute; the rest of the allowance still works.
        for _ in 0..(PER_MINUTE - CONCURRENT) {
            drop(limits.admit().unwrap());
        }
        let limited = limits.admit().unwrap_err();
        assert_eq!(limited.status(), StatusCode::TOO_MANY_REQUESTS);
        assert!(limited.headers().contains_key(header::RETRY_AFTER));
    }

    #[tokio::test(start_paused = true)]
    async fn a_test_that_does_not_answer_fails_at_its_time_box() {
        let started = Instant::now();
        let t = boxed(3, started, std::future::pending()).await;
        assert!(!t.ok);
        assert!(t.summary.contains("3 s"), "{}", t.summary);
    }

    #[test]
    fn the_protocol_names_are_the_wire_names() {
        assert_eq!(protocol_of(None), Some(AccessProtocol::HttpTs));
        assert_eq!(protocol_of(Some("hls")), Some(AccessProtocol::Hls));
        assert_eq!(protocol_of(Some("nope")), None);
    }
}
