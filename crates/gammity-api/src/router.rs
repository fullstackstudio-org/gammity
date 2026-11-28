//! The HTTP routers: REST under `/api/v1`, the WebSocket, play routes and the embedded UI.
//!
//! REST responses use the envelope of the plan: `{ "ok": true, "data": ..., "revision": ... }`
//! and `{ "ok": false, "error": { "code", "message", "details" } }`.
//!
//! Until login exists (task 3.4, see [`AUTH_IMPLEMENTED`]) the API and the UI are only served
//! to loopback peers, whether or not the config has users: a configured user cannot log in
//! yet, so it must not open the API to the network. In that loopback-only mode every API and
//! UI request (any method, including the WebSocket upgrade) must also carry a loopback `Host`
//! (or the listener's own address), which stops DNS rebinding. Mutating requests and the
//! WebSocket upgrade additionally check that `Origin`, when present, is the page's own host or
//! a loopback name. Play routes are not subject to any of this: they serve media to players.
//!
//! The `revision` in API responses is the short form (first 16 hex characters, see
//! [`gammity_config::Revision::short`]); `If-Match` accepts the short and the full form
//! ([`gammity_config::Revision::matches`]).

use std::net::{IpAddr, SocketAddr};
use std::time::Duration;

use axum::{
    Json, Router,
    extract::{ConnectInfo, Path, Query, Request, State, WebSocketUpgrade},
    http::{HeaderMap, Method, StatusCode, header},
    middleware::{self, Next},
    response::{IntoResponse, Response},
    routing::{delete, get, post},
};
use gammity_config::ReloadOutcome;
use gammity_core::session::REASON_ADMIN;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tokio::sync::oneshot;

use crate::dto::{
    ConfigView, ErrorDetail, LogLevel, LogLine, ReloadResponse, ReloadResult, SelectInputRequest,
    SessionInfo,
};
use crate::logs::LogFilter;
use crate::{ApiState, ControlCommand, convert, play, routes, ui, ws};

/// What one HTTP listener serves (AD-13).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Roles {
    /// The REST API (`/api/v1/...`).
    pub api: bool,
    /// The embedded dashboard (SPA).
    pub ui: bool,
    /// Stream delivery (HTTP-TS play paths).
    pub play: bool,
}

impl Roles {
    /// Every role.
    pub const ALL: Self = Self {
        api: true,
        ui: true,
        play: true,
    };
}

/// Shared state of the fallback handler.
#[derive(Debug, Clone)]
struct AppState {
    play: Option<play::PlayState>,
    ui: bool,
    api: Option<ApiState>,
}

/// How long a restart request waits for the engine.
const RESTART_WAIT: Duration = Duration::from_secs(15);
/// Default and maximum number of lines for `GET /logs`.
const LOG_DEFAULT: usize = 200;
const LOG_MAX: usize = 5000;

/// Builds the complete HTTP router without play routes: API routes first, then the embedded
/// SPA.
pub fn router() -> Router {
    router_with_play(None)
}

/// Builds the complete HTTP router. With a [`play::PlayState`] the registered HTTP-TS outputs
/// (`/play/{id}` by default, or their configured path) are served as well; they take
/// precedence over the SPA but not over `/api`.
pub fn router_with_play(play: Option<play::PlayState>) -> Router {
    router_with_roles(Roles::ALL, play)
}

/// Builds the router of a listener with the given roles, with only the health endpoint of
/// the API (no [`ApiState`]). Paths of a role the listener does not have answer 404 (`/api`
/// paths always as JSON).
pub fn router_with_roles(roles: Roles, play: Option<play::PlayState>) -> Router {
    router_with_api(roles, play, None)
}

/// Builds the router of a listener with the given roles. With an [`ApiState`] the full REST
/// API and the WebSocket are served on the `api` role.
pub fn router_with_api(
    roles: Roles,
    play: Option<play::PlayState>,
    api: Option<ApiState>,
) -> Router {
    let state = AppState {
        play: if roles.play { play } else { None },
        ui: roles.ui,
        api: api.clone().filter(|_| roles.ui || roles.api),
    };
    let mut router = Router::new();
    if roles.api {
        let routes: Router<AppState> = match api {
            Some(api) => Router::new()
                .route("/health", get(health))
                .route("/config", get(get_config))
                .route("/config/schema", get(get_schema))
                .route("/config/reload", post(reload_config))
                .route("/streams", get(list_streams))
                .route("/streams/{id}/status", get(stream_status))
                .route("/streams/{id}/restart", post(restart_stream))
                .route("/streams/{id}/input", post(select_input))
                .route("/sessions", get(list_sessions))
                .route("/sessions/{id}", delete(close_session))
                .route("/epg/sources", get(routes::epg::list_sources))
                .route(
                    "/epg/sources/{id}/refresh",
                    post(routes::epg::refresh_source),
                )
                .route("/epg/channels", get(routes::epg::list_channels))
                .route("/epg/channels/{id}/now", get(routes::epg::channel_now))
                .route("/system", get(system))
                .route("/history", get(history))
                .route("/logs", get(logs))
                .route("/ws", get(ws_upgrade))
                .layer(middleware::from_fn_with_state(api.clone(), guard))
                .with_state(api),
            None => Router::new().route("/health", get(health)),
        };
        router = router.nest("/api/v1", routes.fallback(api_not_found));
    }
    router.fallback(fallback).with_state(state)
}

async fn health() -> Json<Value> {
    Json(json!({ "ok": true }))
}

// ---- envelope --------------------------------------------------------------------------

pub(crate) fn ok<T: Serialize>(api: &ApiState, data: &T) -> Response {
    Json(json!({
        "ok": true,
        "data": data,
        "revision": api.config().revision().short(),
    }))
    .into_response()
}

pub(crate) fn fail(
    status: StatusCode,
    code: &str,
    message: &str,
    details: &[ErrorDetail],
) -> Response {
    (
        status,
        Json(json!({
            "ok": false,
            "error": { "code": code, "message": message, "details": details },
        })),
    )
        .into_response()
}

async fn api_not_found() -> Response {
    fail(StatusCode::NOT_FOUND, "not_found", "onbekend pad", &[])
}

// ---- access guard ----------------------------------------------------------------------

fn peer_of(request: &Request) -> Option<IpAddr> {
    request
        .extensions()
        .get::<ConnectInfo<SocketAddr>>()
        .map(|c| c.0.ip().to_canonical())
}

/// Whether login (task 3.4: sessions, tokens, roles) is implemented.
///
/// Until it is, configured users cannot authenticate, so their presence must not open the
/// API and the UI to non-loopback peers: the api/ui roles stay loopback-only (with the `Host`
/// check against DNS rebinding) regardless of `users`. Task 3.4 flips this together with the
/// authentication middleware.
pub const AUTH_IMPLEMENTED: bool = false;

/// Whether the api/ui roles only serve loopback peers: always until login exists, and after
/// that as long as the config has no users (Security Considerations).
#[must_use]
pub fn loopback_only(users: usize) -> bool {
    !AUTH_IMPLEMENTED || users == 0
}

/// The address the listener is bound to, attached to every request by
/// [`crate::serve_router`]; a `Host` naming it is accepted in loopback-only mode.
#[derive(Debug, Clone, Copy)]
pub(crate) struct ListenerAddr(pub(crate) SocketAddr);

/// In loopback-only mode only loopback peers may use the API and the UI. A request without a
/// known peer (no `ConnectInfo`) is denied as well.
fn loopback_only_violation(api: &ApiState, peer: Option<IpAddr>) -> Option<Response> {
    let users = api.config().config().users.len();
    if !loopback_only(users) || peer.is_some_and(|p| p.is_loopback()) {
        return None;
    }
    let message = if users == 0 {
        "no users are configured yet: the API is only reachable via localhost"
    } else {
        "login is not supported yet: the API is only reachable via localhost"
    };
    Some(fail(StatusCode::FORBIDDEN, "forbidden", message, &[]))
}

/// The host name of a `Host` value or URL authority: without port and IPv6 brackets,
/// lowercase, without a trailing dot.
fn host_name(authority: &str) -> String {
    let name = match authority.strip_prefix('[') {
        Some(rest) => rest.split(']').next().unwrap_or(""),
        None => authority.split(':').next().unwrap_or(""),
    };
    name.trim_end_matches('.').to_ascii_lowercase()
}

/// Whether a host name is `localhost` or a loopback IP (127.0.0.0/8, `::1`, IPv4-mapped).
fn is_loopback_name(name: &str) -> bool {
    name == "localhost"
        || name
            .parse::<IpAddr>()
            .is_ok_and(|ip| ip.to_canonical().is_loopback())
}

/// Whether the `Host` of a request is acceptable in loopback-only mode: a loopback name or
/// IP, or the listener's own (specific) bind address. A browser always sends `Host` (or the
/// HTTP/2 authority), so a request without one cannot come from a DNS-rebound page and is
/// allowed; a `Host` that is not valid text is not.
fn host_allowed(request: &Request) -> bool {
    let authority = match request.headers().get(header::HOST) {
        Some(value) => match value.to_str() {
            Ok(text) => text.to_owned(),
            Err(_) => return false,
        },
        None => match request.uri().authority() {
            Some(authority) => authority.as_str().to_owned(),
            None => return true,
        },
    };
    let name = host_name(&authority);
    if is_loopback_name(&name) {
        return true;
    }
    request
        .extensions()
        .get::<ListenerAddr>()
        .is_some_and(|ListenerAddr(addr)| {
            let ip = addr.ip().to_canonical();
            !ip.is_unspecified() && name.parse::<IpAddr>().is_ok_and(|n| n.to_canonical() == ip)
        })
}

/// The `Host` check of loopback-only mode, as a ready response when it fails.
fn host_violation(api: &ApiState, request: &Request) -> Option<Response> {
    if !loopback_only(api.config().config().users.len()) || host_allowed(request) {
        return None;
    }
    Some(fail(
        StatusCode::FORBIDDEN,
        "forbidden_host",
        "the Host address is not allowed: use localhost or 127.0.0.1",
        &[],
    ))
}

/// Whether the `Origin` of a browser request is acceptable: absent (not a browser), the same
/// host as the page, or a loopback host.
fn origin_allowed(headers: &HeaderMap) -> bool {
    let Some(origin) = headers.get(header::ORIGIN) else {
        return true;
    };
    let Some(origin) = origin.to_str().ok() else {
        return false;
    };
    let authority = origin.split_once("://").map_or(origin, |(_, rest)| rest);
    let authority = authority.trim_end_matches('/').to_ascii_lowercase();
    let host = headers
        .get(header::HOST)
        .and_then(|h| h.to_str().ok())
        .map(str::to_ascii_lowercase);
    if host.as_deref() == Some(authority.as_str()) {
        return true;
    }
    is_loopback_name(&host_name(&authority))
}

/// Paths of the guarded API router; it is nested under `/api/v1`, which axum strips.
const HEALTH_PATH: &str = "/health";
const WS_PATH: &str = "/ws";

async fn guard(State(api): State<ApiState>, request: Request, next: Next) -> Response {
    let path = request.uri().path();
    if path == HEALTH_PATH {
        return next.run(request).await;
    }
    if let Some(denied) = loopback_only_violation(&api, peer_of(&request)) {
        return denied;
    }
    if let Some(denied) = host_violation(&api, &request) {
        return denied;
    }
    let safe = matches!(
        *request.method(),
        Method::GET | Method::HEAD | Method::OPTIONS
    );
    let is_ws = path == WS_PATH;
    if (!safe || is_ws) && !origin_allowed(request.headers()) {
        return fail(
            StatusCode::FORBIDDEN,
            "forbidden_origin",
            "the Origin address is not allowed",
            &[],
        );
    }
    next.run(request).await
}

// ---- handlers --------------------------------------------------------------------------

async fn get_config(State(api): State<ApiState>) -> Response {
    let snapshot = api.config().snapshot();
    let mut config = serde_json::to_value(&*snapshot.config).unwrap_or(Value::Null);
    convert::redact_config(&mut config);
    let view = ConfigView {
        config,
        status: api.config_status(),
        writable: api.config().is_writable(),
        restart_required: api.config().restart_required(),
        warnings: snapshot
            .warnings
            .iter()
            .map(|w| crate::dto::ConfigProblem {
                path: w.path.clone(),
                message: w.message.clone(),
                line: None,
                column: None,
            })
            .collect(),
    };
    ok(&api, &view)
}

async fn get_schema(State(api): State<ApiState>) -> Response {
    ok(&api, &gammity_config::json_schema())
}

async fn reload_config(State(api): State<ApiState>) -> Response {
    let store = api.config().clone();
    let outcome = tokio::task::spawn_blocking(move || store.reload()).await;
    let revision = api.config().revision().short().to_owned();
    match outcome {
        Ok(ReloadOutcome::Changed { diff, .. }) => ok(
            &api,
            &ReloadResponse {
                result: ReloadResult::Changed,
                revision,
                streams: diff.changed_streams().map(|s| s.id.clone()).collect(),
            },
        ),
        Ok(ReloadOutcome::Unchanged | ReloadOutcome::OwnWrite) => ok(
            &api,
            &ReloadResponse {
                result: ReloadResult::Unchanged,
                revision,
                streams: Vec::new(),
            },
        ),
        Ok(ReloadOutcome::Invalid(problems)) => {
            let details: Vec<ErrorDetail> = problems
                .iter()
                .map(|p| ErrorDetail {
                    path: p.path.clone(),
                    message: p.message.clone(),
                })
                .collect();
            fail(
                StatusCode::UNPROCESSABLE_ENTITY,
                "config_invalid",
                "the configuration file is invalid; the previous configuration stays active",
                &details,
            )
        }
        Err(_) => fail(
            StatusCode::INTERNAL_SERVER_ERROR,
            "internal",
            "herladen is mislukt",
            &[],
        ),
    }
}

async fn list_streams(State(api): State<ApiState>) -> Response {
    ok(&api, &api.hub().rows())
}

fn stream_not_found(id: &str) -> Response {
    fail(
        StatusCode::NOT_FOUND,
        "stream_not_found",
        &format!("stream '{id}' does not exist"),
        &[],
    )
}

async fn stream_status(State(api): State<ApiState>, Path(id): Path<String>) -> Response {
    match api.hub().stream_status(&id) {
        Some(status) => ok(&api, &status),
        None => stream_not_found(&id),
    }
}

async fn restart_stream(State(api): State<ApiState>, Path(id): Path<String>) -> Response {
    let config = api.config().config();
    let Some(stream) = config.stream(&id) else {
        return stream_not_found(&id);
    };
    if !stream.enabled {
        return fail(
            StatusCode::CONFLICT,
            "stream_disabled",
            "the stream is disabled; there is nothing to restart",
            &[],
        );
    }
    let (reply, answer) = oneshot::channel();
    if !api
        .command(ControlCommand::RestartStream {
            id: id.clone(),
            reply,
        })
        .await
    {
        return fail(
            StatusCode::SERVICE_UNAVAILABLE,
            "unavailable",
            "the engine is not reachable",
            &[],
        );
    }
    match tokio::time::timeout(RESTART_WAIT, answer).await {
        Ok(Ok(Ok(()))) => ok(&api, &json!({ "restarted": true })),
        Ok(Ok(Err(message))) => fail(StatusCode::CONFLICT, "restart_failed", &message, &[]),
        Ok(Err(_)) | Err(_) => fail(
            StatusCode::GATEWAY_TIMEOUT,
            "timeout",
            "the engine did not answer in time",
            &[],
        ),
    }
}

/// `POST /streams/{id}/input`: manual input selection or back to automatic. Runtime state
/// only; nothing is written to the config.
async fn select_input(
    State(api): State<ApiState>,
    Path(id): Path<String>,
    body: Result<Json<SelectInputRequest>, axum::extract::rejection::JsonRejection>,
) -> Response {
    let Ok(Json(body)) = body else {
        return fail(
            StatusCode::BAD_REQUEST,
            "bad_request",
            "expected { \"input\": \"<input id>\" }, { \"input\": null } or { \"auto\": true }",
            &[],
        );
    };
    let auto = body.auto == Some(true);
    if auto && body.input.is_some() {
        return fail(
            StatusCode::BAD_REQUEST,
            "bad_request",
            "give either an input or \"auto\": true, not both",
            &[],
        );
    }
    let input = if auto { None } else { body.input };
    let config = api.config().config();
    let Some(stream) = config.stream(&id) else {
        return stream_not_found(&id);
    };
    if !stream.enabled {
        return fail(
            StatusCode::CONFLICT,
            "stream_disabled",
            "the stream is disabled",
            &[],
        );
    }
    let sid = gammity_core::StreamId::new(&id);
    match api.runtime().select_input(&sid, input.as_deref()) {
        Ok(()) => {
            match &input {
                Some(i) => {
                    tracing::info!(stream = %id, input = %i, "manual input selection requested")
                }
                None => tracing::info!(stream = %id, "automatic input selection requested"),
            }
            ok(
                &api,
                &json!({ "automatic": input.is_none(), "input": input }),
            )
        }
        Err(gammity_core::SelectInputError::UnknownInput(input)) => fail(
            StatusCode::NOT_FOUND,
            "input_not_found",
            &format!("stream '{id}' has no usable input '{input}'"),
            &[],
        ),
        Err(gammity_core::SelectInputError::UnknownStream(_)) => fail(
            StatusCode::CONFLICT,
            "stream_not_running",
            "the stream is not running",
            &[],
        ),
    }
}

async fn list_sessions(State(api): State<ApiState>) -> Response {
    let sessions: Vec<SessionInfo> = api
        .runtime()
        .session_registry()
        .snapshots()
        .iter()
        .map(convert::session_info)
        .collect();
    ok(&api, &sessions)
}

async fn close_session(State(api): State<ApiState>, Path(id): Path<String>) -> Response {
    let registry = api.runtime().session_registry();
    let found = id
        .parse::<u64>()
        .ok()
        .and_then(|n| registry.snapshots().into_iter().find(|s| s.id.get() == n));
    match found {
        Some(session) => {
            registry.close(session.id, REASON_ADMIN);
            ok(&api, &json!({ "closed": true }))
        }
        None => fail(
            StatusCode::NOT_FOUND,
            "session_not_found",
            &format!("session '{id}' does not exist (any more)"),
            &[],
        ),
    }
}

async fn system(State(api): State<ApiState>) -> Response {
    ok(&api, &api.hub().system_info())
}

#[derive(Debug, Deserialize)]
struct HistoryQuery {
    minutes: Option<usize>,
}

async fn history(State(api): State<ApiState>, Query(query): Query<HistoryQuery>) -> Response {
    let minutes = query.minutes.unwrap_or(60).clamp(1, 60);
    ok(&api, &api.hub().history(minutes))
}

#[derive(Debug, Deserialize)]
struct LogQuery {
    stream: Option<String>,
    level: Option<LogLevel>,
    limit: Option<usize>,
}

async fn logs(State(api): State<ApiState>, Query(query): Query<LogQuery>) -> Response {
    let filter = LogFilter {
        stream: query.stream.filter(|s| !s.is_empty()),
        level: query.level,
    };
    let limit = query.limit.unwrap_or(LOG_DEFAULT).clamp(1, LOG_MAX);
    let lines: Vec<LogLine> = api
        .logs()
        .tail(&filter, limit)
        .iter()
        .map(|l| (**l).clone())
        .collect();
    ok(&api, &lines)
}

async fn ws_upgrade(State(api): State<ApiState>, upgrade: WebSocketUpgrade) -> Response {
    upgrade
        .max_message_size(ws::MAX_CLIENT_MESSAGE)
        .on_upgrade(move |socket| async move {
            let limits = api.ws_limits();
            let reason = ws::run_connection(socket, &api, limits, api.cancel().clone()).await;
            tracing::debug!(?reason, "websocket connection ended");
        })
}

// ---- fallback --------------------------------------------------------------------------

/// Unknown `/api` paths are a JSON 404 (never the SPA); play paths go to the play router;
/// everything else is the SPA.
async fn fallback(State(state): State<AppState>, request: Request) -> Response {
    let peer = peer_of(&request);
    // Only applied to the UI below, never to play paths.
    let host_denied = state
        .api
        .as_ref()
        .and_then(|api| host_violation(api, &request));
    let (parts, _body) = request.into_parts();
    let path = parts.uri.path();
    if path == "/api" || path.starts_with("/api/") {
        return api_not_found().await;
    }
    if let Some(play) = &state.play {
        let peer = parts
            .extensions
            .get::<ConnectInfo<SocketAddr>>()
            .map(|c| c.0);
        if let Some(response) = play::serve(play, &parts.method, &parts.uri, &parts.headers, peer) {
            return response;
        }
    }
    if !state.ui {
        return (StatusCode::NOT_FOUND, "not found\n").into_response();
    }
    if let Some(api) = &state.api
        && let Some(denied) = loopback_only_violation(api, peer)
    {
        return denied;
    }
    if let Some(denied) = host_denied {
        return denied;
    }
    ui::serve(&parts.method, path, &parts.headers)
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;
    use axum::http::HeaderValue;

    fn headers(origin: Option<&str>, host: &str) -> HeaderMap {
        let mut h = HeaderMap::new();
        if let Some(o) = origin {
            h.insert(header::ORIGIN, HeaderValue::from_str(o).unwrap());
        }
        h.insert(header::HOST, HeaderValue::from_str(host).unwrap());
        h
    }

    fn request(host: Option<&str>, listener: Option<&str>) -> Request {
        let mut builder = Request::builder().uri("/config");
        if let Some(host) = host {
            builder = builder.header(header::HOST, host);
        }
        let mut request = builder.body(axum::body::Body::empty()).unwrap();
        if let Some(addr) = listener {
            request
                .extensions_mut()
                .insert(ListenerAddr(addr.parse().unwrap()));
        }
        request
    }

    #[test]
    fn host_rules() {
        assert!(host_allowed(&request(Some("localhost:8000"), None)));
        assert!(host_allowed(&request(Some("127.0.0.2"), None)));
        assert!(host_allowed(&request(Some("[::1]:8000"), None)));
        assert!(host_allowed(&request(Some("[::ffff:127.0.0.1]:80"), None)));
        assert!(!host_allowed(&request(Some("evil.example"), None)));
        assert!(!host_allowed(&request(
            Some("localhost.evil.example"),
            None
        )));
        assert!(!host_allowed(&request(
            Some("127.0.0.1.evil.example"),
            None
        )));
        // The listener's own specific address is accepted; a wildcard bind is not a name.
        assert!(host_allowed(&request(
            Some("10.0.0.5:8000"),
            Some("10.0.0.5:8000")
        )));
        assert!(!host_allowed(&request(
            Some("10.0.0.6:8000"),
            Some("10.0.0.5:8000")
        )));
        assert!(!host_allowed(&request(
            Some("0.0.0.0:8000"),
            Some("0.0.0.0:8000")
        )));
        // No Host at all is not a browser.
        assert!(host_allowed(&request(None, None)));
    }

    #[test]
    fn auth_gate_keeps_loopback_only_until_login_exists() {
        // Task 3.4 updates this test together with `AUTH_IMPLEMENTED`.
        assert!(loopback_only(0));
        assert!(loopback_only(3));
    }

    #[test]
    fn origin_rules() {
        assert!(origin_allowed(&headers(None, "10.0.0.5:8000")));
        assert!(origin_allowed(&headers(
            Some("http://10.0.0.5:8000"),
            "10.0.0.5:8000"
        )));
        assert!(origin_allowed(&headers(
            Some("http://localhost:5173"),
            "127.0.0.1:8000"
        )));
        assert!(origin_allowed(&headers(
            Some("http://[::1]:5173"),
            "127.0.0.1:8000"
        )));
        assert!(!origin_allowed(&headers(
            Some("https://evil.example"),
            "127.0.0.1:8000"
        )));
        assert!(!origin_allowed(&headers(
            Some("http://10.0.0.9:8000"),
            "10.0.0.5:8000"
        )));
    }
}
