//! Shared plumbing of the config-mutating routes (task 3.5, AD-11).
//!
//! - Every mutation names the revision it is based on: the `If-Match` header, or a top-level
//!   `"revision"` field in the JSON body (removed before the body is used; no config object
//!   has a key of that name). Missing: `428 revision_required`.
//! - The change runs through [`gammity_config::ConfigStore::apply_mutation`] on the blocking
//!   pool, so mutations are serialised and either fully applied (written back, running) or
//!   not at all.
//! - Changes expressed as JSON ([`edit_json`]) are made on the canonical JSON of the running
//!   config; secret placeholders (`"***"`, see [`gammity_config::redact`]) are replaced by the
//!   stored values and the result is parsed again, so errors carry config paths such as
//!   `streams[2].outputs[0].port`.
//!
//! Responses: success `{ ok, data, revision }` with the new short revision; errors are the
//! usual envelope, a conflict additionally carries the running `revision` at the top level.

#![allow(
    clippy::result_large_err,
    reason = "errors are ready HTTP responses handed straight back to axum, once per request"
)]

use axum::Json;
use axum::body::Bytes;
use axum::http::{HeaderMap, StatusCode, header};
use axum::response::{IntoResponse, Response};
use gammity_config::model::Config;
use gammity_config::{ConfigProblem, MutationError, Revision, redact};
use serde::Serialize;
use serde_json::{Map, Value, json};

use crate::ApiState;
use crate::dto::ErrorDetail;
use crate::router::fail;

/// Largest accepted request body of a mutation.
pub(crate) const MAX_BODY: usize = 4 * 1024 * 1024;

/// Parses a JSON request body; a syntax error is a ready `400 bad_json` response.
pub(crate) fn json_body(body: &Bytes) -> Result<Value, Response> {
    if body.len() > MAX_BODY {
        return Err(fail(
            StatusCode::PAYLOAD_TOO_LARGE,
            "body_too_large",
            "the request body is too large",
            &[],
        ));
    }
    if body.iter().all(u8::is_ascii_whitespace) {
        return Ok(Value::Object(Map::new()));
    }
    serde_json::from_slice(body).map_err(|e| {
        fail(
            StatusCode::BAD_REQUEST,
            "bad_json",
            &format!(
                "invalid JSON at line {}, column {}: {e}",
                e.line(),
                e.column()
            ),
            &[],
        )
    })
}

/// The revision a mutation is based on: `If-Match`, else the body's `"revision"` field
/// (which is removed). Missing: a ready `428 revision_required` response.
pub(crate) fn revision_of(
    headers: &HeaderMap,
    body: Option<&mut Value>,
) -> Result<String, Response> {
    let from_body = body
        .and_then(Value::as_object_mut)
        .and_then(|m| m.remove("revision"))
        .and_then(|v| v.as_str().map(str::to_owned));
    let from_header = headers
        .get(header::IF_MATCH)
        .and_then(|v| v.to_str().ok())
        .map(str::to_owned);
    from_header.or(from_body).ok_or_else(|| {
        fail(
            StatusCode::PRECONDITION_REQUIRED,
            "revision_required",
            "send the revision the change is based on in If-Match (or a \"revision\" field)",
            &[],
        )
    })
}

/// Runs `mutate` through the store and turns the result into a response with `data`
/// (computed from the new revision) on success.
pub(crate) async fn run<F, D, T>(api: &ApiState, if_match: String, mutate: F, data: D) -> Response
where
    F: FnOnce(&mut Config) -> Result<(), MutationError> + Send + 'static,
    D: FnOnce(&Revision) -> T,
    T: Serialize,
{
    let store = api.config().clone();
    let result = tokio::task::spawn_blocking(move || store.apply_mutation(&if_match, mutate)).await;
    match result {
        Ok(Ok(revision)) => Json(json!({
            "ok": true,
            "data": data(&revision),
            "revision": revision.short(),
        }))
        .into_response(),
        Ok(Err(e)) => error_response(&e),
        Err(_) => fail(
            StatusCode::INTERNAL_SERVER_ERROR,
            "internal",
            "the change could not be carried out",
            &[],
        ),
    }
}

/// The problems as response details.
pub(crate) fn details(problems: &[ConfigProblem]) -> Vec<ErrorDetail> {
    problems
        .iter()
        .map(|p| ErrorDetail {
            path: p.path.clone(),
            message: p.message.clone(),
        })
        .collect()
}

/// The response for a refused mutation.
pub(crate) fn error_response(error: &MutationError) -> Response {
    match error {
        MutationError::ReadOnly => fail(
            StatusCode::FORBIDDEN,
            "config_read_only",
            "the configuration is read-only (settings.config_writable is false or the server \
             runs with --read-only-config); runtime actions still work",
            &[],
        ),
        MutationError::Conflict { current } => (
            StatusCode::CONFLICT,
            Json(json!({
                "ok": false,
                "error": {
                    "code": "revision_conflict",
                    "message": "the configuration was changed in the meantime; reload it and \
                                apply your change again",
                    "details": [],
                },
                "revision": current.short(),
            })),
        )
            .into_response(),
        MutationError::Invalid(problems) => fail(
            StatusCode::UNPROCESSABLE_ENTITY,
            "config_invalid",
            "the changed configuration is invalid; nothing was changed",
            &details(problems),
        ),
        MutationError::Rejected {
            status,
            code,
            message,
        } => fail(
            StatusCode::from_u16(*status).unwrap_or(StatusCode::BAD_REQUEST),
            code,
            message,
            &[],
        ),
        MutationError::Io(message) => {
            tracing::error!("writing the config failed, nothing changed: {message}");
            fail(
                StatusCode::INTERNAL_SERVER_ERROR,
                "config_write_failed",
                "the configuration file could not be written; nothing was changed",
                &[],
            )
        }
    }
}

/// The running config as canonical JSON (defaults omitted).
pub(crate) fn to_json(config: &Config) -> Value {
    serde_json::to_value(config).unwrap_or(Value::Null)
}

/// Problems of a failed load or parse.
pub(crate) fn problems_of(error: &gammity_config::ConfigError) -> Vec<ConfigProblem> {
    ConfigProblem::from_error(error)
}

/// Problems from validation issues.
pub(crate) fn problems_from_issues(issues: &[gammity_config::Issue]) -> Vec<ConfigProblem> {
    issues
        .iter()
        .map(|i| ConfigProblem {
            path: i.path.clone(),
            message: i.message.clone(),
            line: None,
            column: None,
        })
        .collect()
}

/// Changes the config as JSON: `edit` gets the canonical JSON of `config` to change (and the
/// unchanged original); then secret placeholders are restored from the original and the
/// result is parsed back into `config` (URL options expanded). Parse errors and placeholders
/// without a stored value are [`MutationError::Invalid`] with config paths.
pub(crate) fn edit_json<E>(config: &mut Config, edit: E) -> Result<(), MutationError>
where
    E: FnOnce(&mut Value, &Value) -> Result<(), MutationError>,
{
    let original = to_json(config);
    let mut next = original.clone();
    edit(&mut next, &original)?;
    let issues = redact::restore(&mut next, &original, "");
    if !issues.is_empty() {
        return Err(MutationError::Invalid(problems_from_issues(&issues)));
    }
    *config =
        gammity_config::parse_value(&next).map_err(|e| MutationError::Invalid(problems_of(&e)))?;
    Ok(())
}

/// Applies an RFC 7396 JSON merge patch.
pub(crate) fn merge_patch(target: &mut Value, patch: &Value) {
    let Value::Object(patch) = patch else {
        *target = patch.clone();
        return;
    };
    if !target.is_object() {
        *target = Value::Object(Map::new());
    }
    if let Value::Object(map) = target {
        for (key, value) in patch {
            if value.is_null() {
                map.remove(key);
            } else {
                merge_patch(map.entry(key.clone()).or_insert(Value::Null), value);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn merge_patch_follows_rfc_7396() {
        let mut v = json!({ "a": "b", "c": { "d": "e", "f": "g" }, "l": [1, 2] });
        merge_patch(
            &mut v,
            &json!({ "a": "z", "c": { "f": null, "h": 1 }, "l": [3] }),
        );
        assert_eq!(v, json!({ "a": "z", "c": { "d": "e", "h": 1 }, "l": [3] }));
        let mut scalar = json!(1);
        merge_patch(&mut scalar, &json!({ "x": null, "y": 2 }));
        assert_eq!(scalar, json!({ "y": 2 }));
    }

    #[test]
    fn revision_comes_from_if_match_or_the_body() {
        let mut headers = HeaderMap::new();
        let mut body = json!({ "revision": "0123456789abcdef", "id": "a" });
        assert_eq!(
            revision_of(&headers, Some(&mut body)).ok().as_deref(),
            Some("0123456789abcdef")
        );
        assert_eq!(body, json!({ "id": "a" }));
        headers.insert(
            header::IF_MATCH,
            axum::http::HeaderValue::from_static("\"fedcba9876543210\""),
        );
        assert_eq!(
            revision_of(&headers, None).ok().as_deref(),
            Some("\"fedcba9876543210\"")
        );
        assert!(revision_of(&HeaderMap::new(), None).is_err());
    }
}
