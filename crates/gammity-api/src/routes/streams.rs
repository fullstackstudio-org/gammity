//! Stream configuration: read one stream, create, replace, merge-patch, delete, enable and
//! disable. All writes go through [`super::mutate`] (revision required, written back to the
//! file, applied live through the same diff as a reload, so only the changed stream is
//! touched).
//!
//! The body of `POST /streams` and `PUT /streams/{id}` is a stream object (the shape of an
//! element of `streams[]`); `PATCH` takes an RFC 7396 merge patch of it. Secret placeholders
//! (`"***"`) keep the stored value. Validation errors carry the full config path
//! (`streams[2].outputs[0].port`); a stream keeps its position in the list, so the index is
//! that of the stream in the running config (new streams are appended).

#![allow(
    clippy::result_large_err,
    reason = "errors are ready HTTP responses handed straight back to axum, once per request"
)]

use axum::body::Bytes;
use axum::extract::{Path, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::Response;
use gammity_config::{MutationError, redact};
use serde::Serialize;
use serde_json::{Map, Value};

use super::mutate::{self, edit_json, merge_patch};
use crate::ApiState;
use crate::router::{fail, ok};

/// Data of a successful stream mutation.
#[derive(Debug, Serialize)]
struct StreamWrite {
    /// The stream id.
    id: String,
    /// The new short revision.
    revision: String,
}

fn not_found(id: &str) -> MutationError {
    MutationError::rejected(
        404,
        "stream_not_found",
        format!("stream '{id}' does not exist"),
    )
}

/// The `streams` array of a config JSON value, created when absent.
fn streams_mut(config: &mut Value) -> Result<&mut Vec<Value>, MutationError> {
    let Value::Object(map) = config else {
        return Err(MutationError::Io("the config is not an object".to_owned()));
    };
    let streams = map
        .entry("streams")
        .or_insert_with(|| Value::Array(Vec::new()));
    streams
        .as_array_mut()
        .ok_or_else(|| MutationError::Io("streams is not a list".to_owned()))
}

fn position(streams: &[Value], id: &str) -> Option<usize> {
    streams
        .iter()
        .position(|s| s.get("id").and_then(Value::as_str) == Some(id))
}

fn require_object(body: &Value) -> Result<(), Response> {
    if body.is_object() {
        Ok(())
    } else {
        Err(fail(
            StatusCode::BAD_REQUEST,
            "bad_request",
            "expected a stream as a JSON object",
            &[],
        ))
    }
}

/// Parses the body and takes the revision out of it.
fn prepare(headers: &HeaderMap, body: &Bytes) -> Result<(Value, String), Response> {
    let mut body = mutate::json_body(body)?;
    let revision = mutate::revision_of(headers, Some(&mut body))?;
    require_object(&body)?;
    Ok((body, revision))
}

/// Checks that a stream body names `id` (or no id, which is filled in).
fn with_id(mut stream: Value, id: &str) -> Result<Value, MutationError> {
    if let Value::Object(map) = &mut stream {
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
                        "the id of a stream cannot be changed (path says '{id}'); create a new \
                         stream and delete the old one instead"
                    ),
                ));
            }
        }
    }
    Ok(stream)
}

async fn write(
    api: &ApiState,
    revision: String,
    id: String,
    edit: impl FnOnce(&mut Vec<Value>) -> Result<(), MutationError> + Send + 'static,
) -> Response {
    let reply_id = id.clone();
    mutate::run(
        api,
        revision,
        move |config| edit_json(config, move |next, _| edit(streams_mut(next)?)),
        move |revision| StreamWrite {
            id: reply_id,
            revision: revision.short().to_owned(),
        },
    )
    .await
}

/// `GET /streams/{id}`: the configuration of one stream, secrets redacted.
pub(crate) async fn get(State(api): State<ApiState>, Path(id): Path<String>) -> Response {
    let config = api.config().config();
    let Some(stream) = config.stream(&id) else {
        return mutate::error_response(&not_found(&id));
    };
    let mut value = serde_json::to_value(stream).unwrap_or(Value::Null);
    redact::redact(&mut value);
    ok(&api, &value)
}

/// `POST /streams`: adds a stream at the end of the list.
pub(crate) async fn create(
    State(api): State<ApiState>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let (stream, revision) = match prepare(&headers, &body) {
        Ok(v) => v,
        Err(r) => return r,
    };
    let Some(id) = stream.get("id").and_then(Value::as_str).map(str::to_owned) else {
        return fail(
            StatusCode::BAD_REQUEST,
            "bad_request",
            "a new stream needs an \"id\"",
            &[],
        );
    };
    let new_id = id.clone();
    write(&api, revision, id, move |streams| {
        if position(streams, &new_id).is_some() {
            return Err(MutationError::rejected(
                409,
                "stream_exists",
                format!("a stream with id '{new_id}' already exists"),
            ));
        }
        streams.push(stream);
        Ok(())
    })
    .await
}

/// `PUT /streams/{id}`: replaces the stream (same position).
pub(crate) async fn replace(
    State(api): State<ApiState>,
    Path(id): Path<String>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let (stream, revision) = match prepare(&headers, &body) {
        Ok(v) => v,
        Err(r) => return r,
    };
    let target = id.clone();
    write(&api, revision, id, move |streams| {
        let i = position(streams, &target).ok_or_else(|| not_found(&target))?;
        streams[i] = with_id(stream, &target)?;
        Ok(())
    })
    .await
}

/// `PATCH /streams/{id}`: applies a JSON merge patch (RFC 7396) to the stream.
pub(crate) async fn patch(
    State(api): State<ApiState>,
    Path(id): Path<String>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let (patch, revision) = match prepare(&headers, &body) {
        Ok(v) => v,
        Err(r) => return r,
    };
    let target = id.clone();
    write(&api, revision, id, move |streams| {
        let i = position(streams, &target).ok_or_else(|| not_found(&target))?;
        let mut stream = std::mem::replace(&mut streams[i], Value::Object(Map::new()));
        merge_patch(&mut stream, &patch);
        streams[i] = with_id(stream, &target)?;
        Ok(())
    })
    .await
}

/// `DELETE /streams/{id}`.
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
    let target = id.clone();
    write(&api, revision, id, move |streams| {
        let i = position(streams, &target).ok_or_else(|| not_found(&target))?;
        streams.remove(i);
        Ok(())
    })
    .await
}

async fn set_enabled(
    api: &ApiState,
    id: String,
    headers: &HeaderMap,
    body: &Bytes,
    enabled: bool,
) -> Response {
    let mut body = match mutate::json_body(body) {
        Ok(v) => v,
        Err(r) => return r,
    };
    let revision = match mutate::revision_of(headers, Some(&mut body)) {
        Ok(r) => r,
        Err(r) => return r,
    };
    let target = id.clone();
    mutate::run(
        api,
        revision,
        move |config| {
            let stream = config
                .streams
                .iter_mut()
                .find(|s| s.id == target)
                .ok_or_else(|| not_found(&target))?;
            stream.enabled = enabled;
            Ok(())
        },
        move |revision| StreamWrite {
            id,
            revision: revision.short().to_owned(),
        },
    )
    .await
}

/// `POST /streams/{id}/enable`: writes `enabled: true` (operator allowed).
pub(crate) async fn enable(
    State(api): State<ApiState>,
    Path(id): Path<String>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    set_enabled(&api, id, &headers, &body, true).await
}

/// `POST /streams/{id}/disable`: writes `enabled: false` (operator allowed).
pub(crate) async fn disable(
    State(api): State<ApiState>,
    Path(id): Path<String>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    set_enabled(&api, id, &headers, &body, false).await
}
