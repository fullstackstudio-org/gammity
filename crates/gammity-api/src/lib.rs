//! HTTP API (REST, WebSocket) and embedded web UI for gammity.

pub mod play;
mod ui;

use std::{io, net::SocketAddr, time::Duration};

use axum::{
    Json, Router,
    extract::{ConnectInfo, Request, State},
    http::StatusCode,
    response::{IntoResponse, Response},
    routing::get,
    serve::ListenerExt,
};
use serde_json::{Value, json};
use tokio::net::TcpListener;
use tokio_util::sync::CancellationToken;

/// Maximum time the server waits for open connections after shutdown was requested.
/// Play clients normally end on their own when their stream stops; this caps the wait.
pub const SHUTDOWN_GRACE: Duration = Duration::from_secs(3);

pub use play::{AllowAll, PlayAccess, PlayDenied, PlayRequest, PlayState};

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
    play: Option<PlayState>,
    ui: bool,
}

/// Builds the complete HTTP router without play routes: API routes first, then the embedded
/// SPA.
pub fn router() -> Router {
    router_with_play(None)
}

/// Builds the complete HTTP router. With a [`PlayState`] the registered HTTP-TS outputs
/// (`/play/{id}` by default, or their configured path) are served as well; they take
/// precedence over the SPA but not over `/api`.
pub fn router_with_play(play: Option<PlayState>) -> Router {
    router_with_roles(Roles::ALL, play)
}

/// Builds the router of a listener with the given roles. Paths of a role the listener does
/// not have answer 404 (`/api` paths always as JSON).
pub fn router_with_roles(roles: Roles, play: Option<PlayState>) -> Router {
    let state = AppState {
        play: if roles.play { play } else { None },
        ui: roles.ui,
    };
    let mut router = Router::new();
    if roles.api {
        let api = Router::new()
            .route("/health", get(health))
            .fallback(api_not_found);
        router = router.nest("/api/v1", api);
    }
    router.fallback(fallback).with_state(state)
}

async fn health() -> Json<Value> {
    Json(json!({ "ok": true }))
}

async fn api_not_found() -> (StatusCode, Json<Value>) {
    (StatusCode::NOT_FOUND, Json(json!({ "error": "not_found" })))
}

/// Unknown `/api` paths are a JSON 404 (never the SPA); play paths go to the play router;
/// everything else is the SPA.
async fn fallback(State(state): State<AppState>, request: Request) -> Response {
    let (parts, _body) = request.into_parts();
    let path = parts.uri.path();
    if path == "/api" || path.starts_with("/api/") {
        return api_not_found().await.into_response();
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
    ui::serve(&parts.method, path, &parts.headers)
}

/// Serves HTTP on `listener` until `cancel` fires, then shuts down gracefully
/// (open connections get a short grace period).
pub async fn serve(listener: TcpListener, cancel: CancellationToken) -> io::Result<()> {
    serve_router(listener, cancel, router()).await
}

/// Like [`serve`], with a router from [`router_with_play`].
pub async fn serve_router(
    listener: TcpListener,
    cancel: CancellationToken,
    app: Router,
) -> io::Result<()> {
    let shutdown = cancel.clone();
    let service = app.into_make_service_with_connect_info::<SocketAddr>();
    let server =
        axum::serve(listener.tap_io(tune_connection), service).with_graceful_shutdown(async move {
            shutdown.cancelled().await;
        });
    tokio::select! {
        res = server => res,
        () = async {
            cancel.cancelled().await;
            tokio::time::sleep(SHUTDOWN_GRACE).await;
        } => {
            tracing::warn!("HTTP server did not drain in time, forcing shutdown");
            Ok(())
        }
    }
}

/// Tunes every accepted connection for long-lived media streams.
///
/// `TCP_NODELAY` keeps small chunks from waiting for more data. `TCP_USER_TIMEOUT` makes the
/// kernel reset a connection whose data stays unacknowledged (also when the peer advertises a
/// zero window), so a client that stopped reading and was dropped by the session logic does
/// not keep its socket and queue for the TCP retransmission timeout of many minutes.
fn tune_connection(stream: &mut tokio::net::TcpStream) {
    if let Err(e) = stream.set_nodelay(true) {
        tracing::debug!("cannot set TCP_NODELAY: {e}");
    }
    #[cfg(any(target_os = "linux", target_os = "android"))]
    if let Err(e) = socket2::SockRef::from(&*stream).set_tcp_user_timeout(Some(TCP_USER_TIMEOUT)) {
        tracing::debug!("cannot set TCP_USER_TIMEOUT: {e}");
    }
}

/// How long sent data may stay unacknowledged before the kernel drops the connection.
#[cfg(any(target_os = "linux", target_os = "android"))]
const TCP_USER_TIMEOUT: Duration = Duration::from_secs(10);
