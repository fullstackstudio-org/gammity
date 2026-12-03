//! Saved DVB scan results (`<data_dir>/scans`, see [`crate::saved_scans`]):
//! `GET /scans` (metadata, newest first, `?adapter=` filters), `GET /scans/{id}` (the whole
//! result) and `DELETE /scans/{id}`. Every scan that ends with services is saved by the
//! adapter hub; nothing here starts a scan.

use axum::extract::{Path, Query, State};
use axum::http::StatusCode;
use axum::response::Response;
use serde::Deserialize;
use serde_json::json;

use crate::ApiState;
use crate::router::{fail, ok};
use crate::saved_scans::SavedScanStore;

/// The store of this server.
pub(crate) fn store(api: &ApiState) -> SavedScanStore {
    let config = api.config();
    SavedScanStore::new(&gammity_config::history::data_dir(
        &config.config(),
        config.path(),
    ))
}

fn not_found(id: &str) -> Response {
    fail(
        StatusCode::NOT_FOUND,
        "saved_scan_not_found",
        &format!("there is no saved scan '{id}'"),
        &[],
    )
}

fn io_failure(what: &str, e: &std::io::Error) -> Response {
    fail(
        StatusCode::INTERNAL_SERVER_ERROR,
        "saved_scan_io",
        &format!("cannot {what}: {e}"),
        &[],
    )
}

/// Query of `GET /scans`.
#[derive(Debug, Deserialize)]
pub(crate) struct ListQuery {
    /// Only the scans of this adapter.
    adapter: Option<String>,
}

/// `GET /scans`: the saved scans, newest first.
pub(crate) async fn list(State(api): State<ApiState>, Query(q): Query<ListQuery>) -> Response {
    let store = store(&api);
    match tokio::task::spawn_blocking(move || store.list(q.adapter.as_deref())).await {
        Ok(list) => ok(&api, &list),
        Err(e) => fail(
            StatusCode::INTERNAL_SERVER_ERROR,
            "saved_scan_io",
            &format!("cannot list the saved scans: {e}"),
            &[],
        ),
    }
}

/// `GET /scans/{id}`: metadata and the whole result.
pub(crate) async fn get(State(api): State<ApiState>, Path(id): Path<String>) -> Response {
    let store = store(&api);
    let wanted = id.clone();
    match tokio::task::spawn_blocking(move || store.get(&wanted)).await {
        Ok(Some(saved)) => ok(&api, &saved),
        Ok(None) => not_found(&id),
        Err(e) => fail(
            StatusCode::INTERNAL_SERVER_ERROR,
            "saved_scan_io",
            &format!("cannot read the saved scan: {e}"),
            &[],
        ),
    }
}

/// `DELETE /scans/{id}`: removes a saved scan (admins and operators; audited).
pub(crate) async fn delete(State(api): State<ApiState>, Path(id): Path<String>) -> Response {
    let store = store(&api);
    let wanted = id.clone();
    match tokio::task::spawn_blocking(move || store.delete(&wanted)).await {
        Ok(Ok(true)) => ok(&api, &json!({ "deleted": true })),
        Ok(Ok(false)) => not_found(&id),
        Ok(Err(e)) => io_failure("remove the saved scan", &e),
        Err(e) => fail(
            StatusCode::INTERNAL_SERVER_ERROR,
            "saved_scan_io",
            &format!("cannot remove the saved scan: {e}"),
            &[],
        ),
    }
}
