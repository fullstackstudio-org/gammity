//! The HTTP routers: REST under `/api/v1`, the WebSocket, play routes and the embedded UI.
//!
//! REST responses use the envelope of the plan: `{ "ok": true, "data": ..., "revision": ... }`
//! and `{ "ok": false, "error": { "code", "message", "details" } }`.
//!
//! Until users exist (phase 3) the API and the UI are only served to loopback peers when the
//! config has no users (Security Considerations); mutating requests and the WebSocket upgrade
//! also check that `Origin`, when present, is the page's own host or a loopback name.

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
    ConfigView, ErrorDetail, LogLevel, LogLine, ReloadResponse, ReloadResult, SessionInfo,
};
use crate::logs::LogFilter;
use crate::{ApiState, ControlCommand, convert, play, ui, ws};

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
                .route("/sessions", get(list_sessions))
                .route("/sessions/{id}", delete(close_session))
                .route("/system", get(system))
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

fn ok<T: Serialize>(api: &ApiState, data: &T) -> Response {
    Json(json!({
        "ok": true,
        "data": data,
        "revision": api.config().revision().as_str(),
    }))
    .into_response()
}

fn fail(status: StatusCode, code: &str, message: &str, details: &[ErrorDetail]) -> Response {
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

/// Without configured users only loopback peers may use the API and the UI.
fn loopback_only_violation(api: &ApiState, peer: Option<IpAddr>) -> Option<Response> {
    let peer = peer?;
    if peer.is_loopback() || !api.config().config().users.is_empty() {
        return None;
    }
    Some(fail(
        StatusCode::FORBIDDEN,
        "forbidden",
        "er zijn nog geen gebruikers ingesteld: de API is alleen bereikbaar via localhost",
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
    let name = match authority.strip_prefix('[') {
        Some(rest) => rest.split(']').next().unwrap_or(""),
        None => authority.split(':').next().unwrap_or(""),
    };
    name == "localhost" || name.parse::<IpAddr>().is_ok_and(|ip| ip.is_loopback())
}

async fn guard(State(api): State<ApiState>, request: Request, next: Next) -> Response {
    let path = request.uri().path();
    if path.ends_with("/health") {
        return next.run(request).await;
    }
    if let Some(denied) = loopback_only_violation(&api, peer_of(&request)) {
        return denied;
    }
    let safe = matches!(
        *request.method(),
        Method::GET | Method::HEAD | Method::OPTIONS
    );
    let is_ws = path.ends_with("/ws");
    if (!safe || is_ws) && !origin_allowed(request.headers()) {
        return fail(
            StatusCode::FORBIDDEN,
            "forbidden_origin",
            "het Origin-adres is niet toegestaan",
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
    let revision = api.config().revision().as_str().to_owned();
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
                "het configuratiebestand is ongeldig; de vorige configuratie blijft actief",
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
        &format!("stream '{id}' bestaat niet"),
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
            "de stream staat uit; er is niets om te herstarten",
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
            "de engine is niet bereikbaar",
            &[],
        );
    }
    match tokio::time::timeout(RESTART_WAIT, answer).await {
        Ok(Ok(Ok(()))) => ok(&api, &json!({ "restarted": true })),
        Ok(Ok(Err(message))) => fail(StatusCode::CONFLICT, "restart_failed", &message, &[]),
        Ok(Err(_)) | Err(_) => fail(
            StatusCode::GATEWAY_TIMEOUT,
            "timeout",
            "de engine antwoordde niet op tijd",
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
            &format!("sessie '{id}' bestaat niet (meer)"),
            &[],
        ),
    }
}

async fn system(State(api): State<ApiState>) -> Response {
    ok(&api, &api.hub().system_info())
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
