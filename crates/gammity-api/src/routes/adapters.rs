//! DVB adapters: list, detail, services, devices, restart, and the configuration changes
//! (create, replace, delete). Reading and restarting use the running manager; the changes go
//! through [`super::mutate`] like stream changes (revision required, written back to the
//! file, applied live through the same diff as a reload: a tuning change retunes the adapter
//! in place and no stream restarts).
//!
//! The body of `POST /adapters` and `PUT /adapters/{id}` is an adapter object (the shape of an
//! element of `adapters[]`). Deleting an adapter that a stream input still reads from is
//! refused with `409 adapter_in_use` and the ids of those streams.

#![allow(
    clippy::result_large_err,
    reason = "errors are ready HTTP responses handed straight back to axum, once per request"
)]

use axum::body::Bytes;
use axum::extract::{Path, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::Response;
use gammity_config::MutationError;
use serde_json::{Value, json};

use super::mutate::{self, edit_json};
use crate::dto::AdapterWrite;
use crate::router::{fail, ok};
use crate::{AdapterHub, ApiState};

fn unavailable() -> Response {
    fail(
        StatusCode::NOT_FOUND,
        "adapters_unavailable",
        "this server runs no DVB adapters",
        &[],
    )
}

fn not_found(id: &str) -> Response {
    fail(
        StatusCode::NOT_FOUND,
        "adapter_not_found",
        &format!("adapter '{id}' does not exist"),
        &[],
    )
}

/// The hub, or the ready `404` response.
fn hub(api: &ApiState) -> Result<&AdapterHub, Response> {
    api.adapters().ok_or_else(unavailable)
}

/// `GET /adapters`: every configured adapter with its status.
pub(crate) async fn list(State(api): State<ApiState>) -> Response {
    match hub(&api) {
        Ok(hub) => ok(&api, &hub.rows()),
        Err(r) => r,
    }
}

/// `GET /adapters/{id}`: configuration, status, filter plan, services, the streams that read
/// from it, and its history.
pub(crate) async fn get(State(api): State<ApiState>, Path(id): Path<String>) -> Response {
    let hub = match hub(&api) {
        Ok(hub) => hub,
        Err(r) => return r,
    };
    match hub.detail(&id, None) {
        Some(detail) => ok(&api, &detail),
        None => not_found(&id),
    }
}

/// `GET /adapters/{id}/services`: the live service list of the current transponder.
pub(crate) async fn services(State(api): State<ApiState>, Path(id): Path<String>) -> Response {
    let hub = match hub(&api) {
        Ok(hub) => hub,
        Err(r) => return r,
    };
    match hub.services(&id) {
        Some(services) => ok(&api, &services),
        None => not_found(&id),
    }
}

/// `GET /adapters/devices`: the frontends found on this machine, and the adapter using each.
pub(crate) async fn devices(State(api): State<ApiState>) -> Response {
    let hub = match hub(&api) {
        Ok(hub) => hub.clone(),
        Err(r) => return r,
    };
    // Sysfs and one read-only open per frontend: off the runtime threads.
    match tokio::task::spawn_blocking(move || hub.devices()).await {
        Ok(devices) => ok(&api, &devices),
        Err(_) => fail(
            StatusCode::INTERNAL_SERVER_ERROR,
            "internal",
            "the devices could not be listed",
            &[],
        ),
    }
}

/// `POST /adapters/{id}/restart`: closes and opens the device again. Writes nothing.
pub(crate) async fn restart(State(api): State<ApiState>, Path(id): Path<String>) -> Response {
    let hub = match hub(&api) {
        Ok(hub) => hub,
        Err(r) => return r,
    };
    if hub.restart(&id) {
        ok(&api, &json!({ "restarted": true }))
    } else if hub.exists(&id) {
        fail(
            StatusCode::CONFLICT,
            "adapter_not_running",
            &format!("adapter '{id}' is not running"),
            &[],
        )
    } else {
        not_found(&id)
    }
}

// -- configuration changes -------------------------------------------------------------------

fn rejected_not_found(id: &str) -> MutationError {
    MutationError::rejected(
        404,
        "adapter_not_found",
        format!("adapter '{id}' does not exist"),
    )
}

/// The `adapters` array of a config JSON value, created when absent.
fn adapters_mut(config: &mut Value) -> Result<&mut Vec<Value>, MutationError> {
    let Value::Object(map) = config else {
        return Err(MutationError::Io("the config is not an object".to_owned()));
    };
    let adapters = map
        .entry("adapters")
        .or_insert_with(|| Value::Array(Vec::new()));
    adapters
        .as_array_mut()
        .ok_or_else(|| MutationError::Io("adapters is not a list".to_owned()))
}

fn position(adapters: &[Value], id: &str) -> Option<usize> {
    adapters
        .iter()
        .position(|a| a.get("id").and_then(Value::as_str) == Some(id))
}

/// The ids of the streams with a `dvb` input on adapter `id`.
fn streams_using(config: &Value, id: &str) -> Vec<String> {
    let Some(streams) = config.get("streams").and_then(Value::as_array) else {
        return Vec::new();
    };
    streams
        .iter()
        .filter(|s| {
            s.get("inputs")
                .and_then(Value::as_array)
                .is_some_and(|inputs| {
                    inputs.iter().any(|i| {
                        i.get("type").and_then(Value::as_str) == Some("dvb")
                            && i.get("adapter").and_then(Value::as_str) == Some(id)
                    })
                })
        })
        .filter_map(|s| s.get("id").and_then(Value::as_str).map(str::to_owned))
        .collect()
}

/// Parses the body and takes the revision out of it.
fn prepare(headers: &HeaderMap, body: &Bytes) -> Result<(Value, String), Response> {
    let mut body = mutate::json_body(body)?;
    let revision = mutate::revision_of(headers, Some(&mut body))?;
    if !body.is_object() {
        return Err(fail(
            StatusCode::BAD_REQUEST,
            "bad_request",
            "expected an adapter as a JSON object",
            &[],
        ));
    }
    Ok((body, revision))
}

/// Checks that an adapter body names `id` (or no id, which is filled in).
fn with_id(mut adapter: Value, id: &str) -> Result<Value, MutationError> {
    if let Value::Object(map) = &mut adapter {
        match map.get("id") {
            None => {
                map.insert("id".to_owned(), Value::String(id.to_owned()));
            }
            Some(Value::String(s)) if s == id => {}
            Some(_) => {
                return Err(MutationError::rejected(
                    400,
                    "id_mismatch",
                    format!(
                        "the id of an adapter cannot be changed (path says '{id}'); create a \
                         new adapter and delete the old one instead"
                    ),
                ));
            }
        }
    }
    Ok(adapter)
}

async fn write(
    api: &ApiState,
    revision: String,
    id: String,
    edit: impl FnOnce(&mut Vec<Value>, &Value) -> Result<(), MutationError> + Send + 'static,
) -> Response {
    let reply_id = id.clone();
    mutate::run(
        api,
        revision,
        move |config| {
            edit_json(config, move |next, original| {
                edit(adapters_mut(next)?, original)
            })
        },
        move |revision| AdapterWrite {
            id: reply_id,
            revision: revision.short().to_owned(),
        },
    )
    .await
}

/// `POST /adapters`: adds an adapter at the end of the list.
pub(crate) async fn create(
    State(api): State<ApiState>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let (adapter, revision) = match prepare(&headers, &body) {
        Ok(v) => v,
        Err(r) => return r,
    };
    let Some(id) = adapter.get("id").and_then(Value::as_str).map(str::to_owned) else {
        return fail(
            StatusCode::BAD_REQUEST,
            "bad_request",
            "a new adapter needs an \"id\"",
            &[],
        );
    };
    let new_id = id.clone();
    write(&api, revision, id, move |adapters, _| {
        if position(adapters, &new_id).is_some() {
            return Err(MutationError::rejected(
                409,
                "adapter_exists",
                format!("an adapter with id '{new_id}' already exists"),
            ));
        }
        adapters.push(adapter);
        Ok(())
    })
    .await
}

/// `PUT /adapters/{id}`: replaces the adapter (same position).
pub(crate) async fn replace(
    State(api): State<ApiState>,
    Path(id): Path<String>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let (adapter, revision) = match prepare(&headers, &body) {
        Ok(v) => v,
        Err(r) => return r,
    };
    let target = id.clone();
    write(&api, revision, id, move |adapters, _| {
        let i = position(adapters, &target).ok_or_else(|| rejected_not_found(&target))?;
        adapters[i] = with_id(adapter, &target)?;
        Ok(())
    })
    .await
}

/// `DELETE /adapters/{id}`: refused with `409 adapter_in_use` while a stream reads from it.
pub(crate) async fn delete(
    State(api): State<ApiState>,
    Path(id): Path<String>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let mut body = match mutate::json_body(&body) {
        Ok(v) => v,
        Err(r) => return r,
    };
    let revision = match mutate::revision_of(&headers, Some(&mut body)) {
        Ok(r) => r,
        Err(r) => return r,
    };
    // Checked on the running config first, so the answer can name the streams.
    let users = streams_using(&mutate::to_json(&api.config().config()), &id);
    if !users.is_empty() {
        return adapter_in_use(&id, &users);
    }
    let target = id.clone();
    write(&api, revision, id, move |adapters, original| {
        let i = position(adapters, &target).ok_or_else(|| rejected_not_found(&target))?;
        // The config may have changed since the check above; the store compares revisions,
        // but the streams are looked up in the config this edit starts from.
        let users = streams_using(original, &target);
        if !users.is_empty() {
            return Err(MutationError::rejected(
                409,
                "adapter_in_use",
                in_use_message(&target, &users),
            ));
        }
        adapters.remove(i);
        Ok(())
    })
    .await
}

fn in_use_message(id: &str, users: &[String]) -> String {
    format!(
        "adapter '{id}' is used by stream{} {}",
        if users.len() == 1 { "" } else { "s" },
        users.join(", ")
    )
}

fn adapter_in_use(id: &str, users: &[String]) -> Response {
    use axum::Json;
    use axum::response::IntoResponse;
    (
        StatusCode::CONFLICT,
        Json(json!({
            "ok": false,
            "error": {
                "code": "adapter_in_use",
                "message": in_use_message(id, users),
                "details": users
                    .iter()
                    .map(|s| json!({ "path": format!("streams[id={s}]"), "message": "reads from this adapter" }))
                    .collect::<Vec<_>>(),
            },
        })),
    )
        .into_response()
}
