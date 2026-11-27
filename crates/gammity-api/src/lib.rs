//! HTTP API (REST, WebSocket) and embedded web UI for gammity.

mod ui;

use std::{io, time::Duration};

use axum::{
    Json, Router,
    http::{HeaderMap, Method, StatusCode, Uri},
    response::{IntoResponse, Response},
    routing::get,
};
use serde_json::{Value, json};
use tokio::net::TcpListener;
use tokio_util::sync::CancellationToken;

/// Maximum time the server waits for open connections after shutdown was requested.
const SHUTDOWN_GRACE: Duration = Duration::from_millis(800);

/// Builds the complete HTTP router: API routes first, then the embedded SPA.
pub fn router() -> Router {
    let api = Router::new()
        .route("/health", get(health))
        .fallback(api_not_found);

    Router::new().nest("/api/v1", api).fallback(fallback)
}

async fn health() -> Json<Value> {
    Json(json!({ "ok": true }))
}

async fn api_not_found() -> (StatusCode, Json<Value>) {
    (StatusCode::NOT_FOUND, Json(json!({ "error": "not_found" })))
}

/// Unknown `/api` paths are a JSON 404 (never the SPA); everything else is the SPA.
async fn fallback(method: Method, uri: Uri, headers: HeaderMap) -> Response {
    let path = uri.path();
    if path == "/api" || path.starts_with("/api/") {
        return api_not_found().await.into_response();
    }
    ui::serve(&method, path, &headers)
}

/// Serves HTTP on `listener` until `cancel` fires, then shuts down gracefully
/// (open connections get a short grace period).
pub async fn serve(listener: TcpListener, cancel: CancellationToken) -> io::Result<()> {
    let app = router();
    let shutdown = cancel.clone();
    let server = axum::serve(listener, app).with_graceful_shutdown(async move {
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
