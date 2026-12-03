//! Stream configuration: read one stream, create, replace, merge-patch, delete, enable and
//! disable. All writes go through [`super::mutate`] (revision required, written back to the
//! file, applied live through the same diff as a reload, so only the changed stream is
//! touched).
//!
//! The body of `POST /streams` and `PUT /streams/{id}` is a stream object (the shape of an
//! element of `streams[]`); `PATCH` takes an RFC 7396 merge patch of it. A body may carry
//! `"new_epg_sources": [ ... ]` next to the stream (removed before the stream is read): EPG
//! sources (elements of `epg.sources[]`) that are added in the same config change, so a stream
//! can point at a source that did not exist yet. An id that is taken is `409 epg_source_exists`. Secret placeholders
//! (`"***"`) keep the stored value. Validation errors carry the full config path
//! (`streams[2].outputs[0].port`); a stream keeps its position in the list, so the index is
//! that of the stream in the running config (new streams are appended).

#![allow(
    clippy::result_large_err,
    reason = "errors are ready HTTP responses handed straight back to axum, once per request"
)]

use std::sync::Arc;

use axum::body::Bytes;
use axum::extract::{Path, Query, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::Response;
use gammity_config::{MutationError, redact};
use serde_json::{Map, Value};

use super::mutate::{self, Mode, PlanAction, PlanQuery, edit_json, merge_patch};
use crate::ApiState;
use crate::dto::StreamWrite;
use crate::router::{fail, ok};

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

/// The EPG sources a write adds in the same change (`new_epg_sources`).
type NewSources = Vec<Value>;

/// Parses the body and takes the revision and the new EPG sources out of it (the revision is
/// optional for a plan).
fn prepare(
    headers: &HeaderMap,
    body: &Bytes,
    plan: bool,
) -> Result<(Value, Mode, NewSources), Response> {
    let mut body = mutate::json_body(body)?;
    let mode = Mode::of(plan, headers, Some(&mut body))?;
    require_object(&body)?;
    let sources = match body
        .as_object_mut()
        .and_then(|m| m.remove("new_epg_sources"))
    {
        None | Some(Value::Null) => Vec::new(),
        Some(Value::Array(list)) if list.iter().all(Value::is_object) => list,
        Some(_) => {
            return Err(fail(
                StatusCode::BAD_REQUEST,
                "bad_request",
                "\"new_epg_sources\" must be a list of EPG sources",
                &[],
            ));
        }
    };
    Ok((body, mode, sources))
}

/// Adds `sources` to `epg.sources` of the config JSON.
fn add_epg_sources(config: &mut Value, sources: &[Value]) -> Result<(), MutationError> {
    if sources.is_empty() {
        return Ok(());
    }
    let broken = || MutationError::Io("epg.sources is not a list".to_owned());
    let Value::Object(map) = config else {
        return Err(MutationError::Io("the config is not an object".to_owned()));
    };
    let epg = map
        .entry("epg")
        .or_insert_with(|| Value::Object(Map::new()))
        .as_object_mut()
        .ok_or_else(broken)?;
    let list = epg
        .entry("sources")
        .or_insert_with(|| Value::Array(Vec::new()))
        .as_array_mut()
        .ok_or_else(broken)?;
    for source in sources {
        let Some(id) = source.get("id").and_then(Value::as_str) else {
            return Err(MutationError::rejected(
                400,
                "bad_request",
                "a new EPG source needs an \"id\"",
            ));
        };
        if list
            .iter()
            .any(|s| s.get("id").and_then(Value::as_str) == Some(id))
        {
            return Err(MutationError::rejected(
                409,
                "epg_source_exists",
                format!("an EPG source with id '{id}' already exists"),
            ));
        }
        list.push(source.clone());
    }
    Ok(())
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
    mode: Mode,
    id: String,
    sources: NewSources,
    edit: impl FnOnce(&mut Vec<Value>) -> Result<(), MutationError> + Send + 'static,
) -> Response {
    let reply_id = id.clone();
    mutate::execute(
        api,
        mode,
        move |config| {
            edit_json(config, move |next, _| {
                add_epg_sources(next, &sources)?;
                edit(streams_mut(next)?)
            })
        },
        move |revision| StreamWrite {
            id: reply_id,
            revision: revision.short().to_owned(),
        },
    )
    .await
}

/// `GET /streams/{id}`: the configuration of one stream, secrets redacted.
///
/// A configured stream is answered as it is in the config file (what an editor saves back;
/// derived parts are listed in `GET /streams`). A derived stream (a mirror rule of the gammity
/// link) is answered from the effective config with its `origin`: it is read-only.
pub(crate) async fn get(State(api): State<ApiState>, Path(id): Path<String>) -> Response {
    let config = api.config().config();
    let Some(stream) = config.stream(&id) else {
        let state = api.config().effective_state();
        if let (Some(origin), Some(stream)) = (state.markers.stream(&id), state.config.stream(&id))
        {
            let mut value = serde_json::to_value(stream).unwrap_or(Value::Null);
            redact::redact(&mut value);
            value["origin"] = serde_json::to_value(crate::dto::DerivedOrigin::from(origin))
                .unwrap_or(Value::Null);
            let facade = crate::inline_facade::Facade::new(Arc::clone(&state));
            if let Some((parent, part)) = facade.owner(&id).filter(|_| facade.is_hidden(&id)) {
                value["part_of"] = Value::String(parent.to_owned());
                value["role"] = Value::String(part.role().to_owned());
            }
            return ok(&api, &value);
        }
        return mutate::error_response(&not_found(&id));
    };
    let value = mutate::entry_view(api.config(), "streams", &stream.id).unwrap_or_else(|| {
        let mut value = serde_json::to_value(stream).unwrap_or(Value::Null);
        redact::redact(&mut value);
        value
    });
    ok(&api, &value)
}

/// `409 derived_stream` for a stream that is not in the config file but derived (a mirror
/// rule of the gammity link): it cannot be edited, renamed, switched or deleted.
///
/// A part of a stream that is transcoded inline (`tv~source`, `tv~sd`) answers `409
/// managed_by_stream` naming the stream: it is generated from the stream, which is where
/// changes go (AD-75).
pub(crate) fn derived_conflict(api: &ApiState, id: &str) -> Option<Response> {
    if api.config().config().stream(id).is_some() {
        return None;
    }
    let state = api.config().effective_state();
    if let Some(r) = crate::inline_facade::Facade::new(Arc::clone(&state)).managed_conflict(id) {
        return Some(r);
    }
    let origin = state.markers.stream(id)?;
    Some(fail(
        StatusCode::CONFLICT,
        "derived_stream",
        &format!(
            "stream '{id}' is derived by {} of the gammity link and is not in the config file: \
             change the rule, or add a stream with the same id to the config to override it",
            origin.reason
        ),
        &[],
    ))
}

/// The ids a new stream or multiplex must not take: configured streams and multiplexes and the
/// streams derived by the gammity link.
pub(crate) fn taken_ids(api: &ApiState) -> Vec<String> {
    let config = api.config().config();
    let state = api.config().effective_state();
    config
        .streams
        .iter()
        .map(|s| s.id.clone())
        .chain(config.multiplexes.iter().map(|m| m.id.clone()))
        .chain(state.config.streams.iter().map(|s| s.id.clone()))
        .collect()
}

/// `POST /streams`: adds a stream at the end of the list. A body without an `id` gets one from
/// its `name` (`NPO 1` becomes `npo-1`, else `stream-1`), unique among streams and multiplexes;
/// the answer carries it.
pub(crate) async fn create(
    State(api): State<ApiState>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let (stream, mode, sources) = match prepare(&headers, &body, false) {
        Ok(v) => v,
        Err(r) => return r,
    };
    create_with(&api, mode, sources, stream).await
}

async fn create_with(
    api: &ApiState,
    mode: Mode,
    sources: NewSources,
    mut stream: Value,
) -> Response {
    // Streams, multiplexes and derived streams share one id namespace.
    let taken = taken_ids(api);
    let Some(id) = mutate::fill_new_id(&mut stream, "stream", &taken) else {
        return fail(
            StatusCode::BAD_REQUEST,
            "bad_request",
            "a new stream needs an \"id\"",
            &[],
        );
    };
    let new_id = id.clone();
    write(api, mode, id, sources, move |streams| {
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
    let (stream, mode, sources) = match prepare(&headers, &body, false) {
        Ok(v) => v,
        Err(r) => return r,
    };
    replace_with(&api, mode, sources, id, stream).await
}

async fn replace_with(
    api: &ApiState,
    mode: Mode,
    sources: NewSources,
    id: String,
    stream: Value,
) -> Response {
    if let Some(r) = derived_conflict(api, &id) {
        return r;
    }
    let target = id.clone();
    write(api, mode, id, sources, move |streams| {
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
    let (patch, mode, sources) = match prepare(&headers, &body, false) {
        Ok(v) => v,
        Err(r) => return r,
    };
    patch_with(&api, mode, sources, id, patch).await
}

async fn patch_with(
    api: &ApiState,
    mode: Mode,
    sources: NewSources,
    id: String,
    patch: Value,
) -> Response {
    if let Some(r) = derived_conflict(api, &id) {
        return r;
    }
    let target = id.clone();
    write(api, mode, id, sources, move |streams| {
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
    let mode = match Mode::of(false, &headers, Some(&mut body)) {
        Ok(m) => m,
        Err(r) => return r,
    };
    delete_with(&api, mode, id).await
}

async fn delete_with(api: &ApiState, mode: Mode, id: String) -> Response {
    if let Some(r) = derived_conflict(api, &id) {
        return r;
    }
    let target = id.clone();
    write(api, mode, id, Vec::new(), move |streams| {
        let i = position(streams, &target).ok_or_else(|| not_found(&target))?;
        streams.remove(i);
        Ok(())
    })
    .await
}

/// `POST /streams/{id}/rename`: gives the stream a new id. Body `{ "id": "<new>" }`, optionally
/// with `"stream": { ... }` to replace the stream's settings in the same save (its `id` may be
/// left out, or be the old or the new id). Every reference follows in the same config change
/// (see [`crate::plan::stream_references`]); the new id must not be used by a stream or a
/// multiplex (409 `stream_exists`). The stream restarts under the new id (removal plus
/// addition), so its play URLs change; the answer's `plan` says so.
pub(crate) async fn rename(
    State(api): State<ApiState>,
    Path(id): Path<String>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let (body, mode, sources) = match prepare(&headers, &body, false) {
        Ok(v) => v,
        Err(r) => return r,
    };
    rename_with(&api, mode, sources, id, body).await
}

async fn rename_with(
    api: &ApiState,
    mode: Mode,
    sources: NewSources,
    old: String,
    body: Value,
) -> Response {
    if let Some(r) = derived_conflict(api, &old) {
        return r;
    }
    let Some(new) = body.get("id").and_then(Value::as_str).map(str::to_owned) else {
        return fail(
            StatusCode::BAD_REQUEST,
            "bad_request",
            "a rename needs the new \"id\"",
            &[],
        );
    };
    let replacement = match body.get("stream") {
        None | Some(Value::Null) => None,
        Some(v) if v.is_object() => Some(v.clone()),
        Some(_) => {
            return fail(
                StatusCode::BAD_REQUEST,
                "bad_request",
                "\"stream\" must be a stream object",
                &[],
            );
        }
    };
    let reply_id = new.clone();
    let rename = (old != new).then(|| (old.clone(), new.clone()));
    let writes = matches!(mode, Mode::Write(_));
    // The DVR archive moves with the stream: before the write (so the recorder that starts
    // under the new id finds it), and back when the write fails.
    let moved = match rename_archive(api, &mode, rename.as_ref()).await {
        Ok(moved) => moved,
        Err(response) => return response,
    };
    let link_rename = rename.clone();
    let response = mutate::execute_with(
        api,
        mode,
        move |config| {
            let renames = mutate::renames_of(gammity_config::IdKind::Stream, &old, &new);
            mutate::edit_json_renamed(config, &renames, move |next, _| {
                add_epg_sources(next, &sources)?;
                let taken = |list: Option<&Value>| {
                    list.and_then(Value::as_array).is_some_and(|l| {
                        l.iter()
                            .any(|v| v.get("id").and_then(Value::as_str) == Some(&new))
                    })
                };
                if old != new && (taken(next.get("streams")) || taken(next.get("multiplexes"))) {
                    return Err(MutationError::rejected(
                        409,
                        "stream_exists",
                        format!("a stream or multiplex with id '{new}' already exists"),
                    ));
                }
                let streams = streams_mut(next)?;
                let i = position(streams, &old).ok_or_else(|| not_found(&old))?;
                if let Some(mut stream) = replacement {
                    if let Value::Object(map) = &mut stream {
                        match map.get("id").and_then(Value::as_str) {
                            Some(id) if id != old && id != new => {
                                return Err(MutationError::rejected(
                                    400,
                                    "id_mismatch",
                                    format!(
                                        "the stream in the body names '{id}', neither the old \
                                         ('{old}') nor the new id ('{new}')"
                                    ),
                                ));
                            }
                            _ => {}
                        }
                    }
                    streams[i] = stream;
                }
                if let Value::Object(map) = &mut streams[i] {
                    map.insert("id".to_owned(), Value::String(new.clone()));
                }
                if old != new {
                    crate::plan::stream_references(next, &old, Some(&new));
                }
                Ok(())
            })
        },
        move |revision| StreamWrite {
            id: reply_id,
            revision: revision.short().to_owned(),
        },
        rename,
    )
    .await;
    if let Some((from, to)) = moved
        && !response.status().is_success()
        && let Some(manager) = api.dvr().and_then(gammity_dvr::DvrHandle::get)
        && let Err(e) = manager.rename_archive_async(&to, &from).await
    {
        tracing::error!(from = %to, to = %from, "moving the DVR archive back failed: {e}");
    }
    match link_rename {
        Some((old, new)) if response.status().is_success() => {
            link_followers(api, response, &old, &new, writes).await
        }
        _ => response,
    }
}

/// Adds `link_followers` to the plan in the answer of a stream rename (`data` of a planned
/// one, `plan` of a written one): the other servers (link peers and cluster nodes) that read
/// the stream lately or pull it now, and so follow the rename. A written rename keeps the old
/// id as an alias for them (see [`crate::link::renames`]).
async fn link_followers(
    api: &ApiState,
    response: Response,
    old: &str,
    new: &str,
    written: bool,
) -> Response {
    let config = api.config().config();
    let readers = api.link().readers_of(&config, old);
    if written {
        api.link().stream_renamed(&config, old, new);
    }
    if readers.is_empty() {
        return response;
    }
    let (parts, body) = response.into_parts();
    let Ok(bytes) = axum::body::to_bytes(body, usize::MAX).await else {
        return Response::from_parts(parts, axum::body::Body::empty());
    };
    let Ok(mut value) = serde_json::from_slice::<Value>(&bytes) else {
        return Response::from_parts(parts, axum::body::Body::from(bytes));
    };
    // Part of the plan: `data` of a planned rename, `plan` of a written one.
    let target = if written { "plan" } else { "data" };
    if let Some(Value::Object(map)) = value.get_mut(target) {
        map.insert(
            "link_followers".to_owned(),
            Value::Array(
                readers
                    .into_iter()
                    .map(|(server, kind)| {
                        serde_json::json!({
                            "server": server,
                            "kind": kind,
                            "state": if written { "pending" } else { "follows" },
                        })
                    })
                    .collect(),
            ),
        );
    }
    let body = serde_json::to_vec(&value).unwrap_or_else(|_| bytes.to_vec());
    let mut parts = parts;
    parts.headers.remove(axum::http::header::CONTENT_LENGTH);
    Response::from_parts(parts, axum::body::Body::from(body))
}

/// Moves the DVR archive of a renamed stream (`Ok(Some((old, new)))` when it moved). Only a
/// real write moves it; an existing archive under the new name is a conflict.
async fn rename_archive(
    api: &ApiState,
    mode: &Mode,
    rename: Option<&(String, String)>,
) -> Result<Option<(String, String)>, Response> {
    let (Mode::Write(_), Some((old, new))) = (mode, rename) else {
        return Ok(None);
    };
    let Some(manager) = api.dvr().and_then(gammity_dvr::DvrHandle::get) else {
        return Ok(None);
    };
    let archives = manager.archives();
    if !archives.contains(old) {
        return Ok(None);
    }
    if archives.contains(new) {
        return Err(fail(
            StatusCode::CONFLICT,
            "dvr_archive_exists",
            &format!("a DVR archive named '{new}' exists already; delete it first"),
            &[],
        ));
    }
    match manager.rename_archive_async(old, new).await {
        Ok(()) => Ok(Some((old.clone(), new.clone()))),
        Err(e) => {
            tracing::error!(from = %old, to = %new, "moving the DVR archive failed: {e}");
            Err(fail(
                StatusCode::INTERNAL_SERVER_ERROR,
                "dvr_rename_failed",
                "the DVR archive could not be moved to the new id",
                &[],
            ))
        }
    }
}

/// `POST /streams/{id}/plan?action=create|replace|patch|delete|rename`: the
/// [`crate::dto::ChangePlan`] of that write (body as for the write; `create` takes the id of
/// the path), nothing is written.
pub(crate) async fn plan(
    State(api): State<ApiState>,
    Path(id): Path<String>,
    Query(query): Query<PlanQuery>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    if query.is_rename() {
        let (value, mode, sources) = match prepare(&headers, &body, true) {
            Ok(v) => v,
            Err(r) => return r,
        };
        return rename_with(&api, mode, sources, id, value).await;
    }
    let action = match query.action(true) {
        Ok(a) => a,
        Err(r) => return r,
    };
    if action == PlanAction::Delete {
        let mut body = match mutate::json_body(&body) {
            Ok(v) => v,
            Err(r) => return r,
        };
        let mode = match Mode::of(true, &headers, Some(&mut body)) {
            Ok(m) => m,
            Err(r) => return r,
        };
        return delete_with(&api, mode, id).await;
    }
    let (value, mode, sources) = match prepare(&headers, &body, true) {
        Ok(v) => v,
        Err(r) => return r,
    };
    match action {
        PlanAction::Create => match mutate::create_body_with_id(value, &id) {
            Ok(stream) => create_with(&api, mode, sources, stream).await,
            Err(r) => r,
        },
        PlanAction::Patch => patch_with(&api, mode, sources, id, value).await,
        PlanAction::Replace | PlanAction::Delete => {
            replace_with(&api, mode, sources, id, value).await
        }
    }
}

async fn set_enabled(
    api: &ApiState,
    id: String,
    headers: &HeaderMap,
    body: &Bytes,
    enabled: bool,
) -> Response {
    if let Some(r) = derived_conflict(api, &id) {
        return r;
    }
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

/// `POST /streams/{id}/transcode/convert/standalone` (admin): transcoding of the stream as a
/// transcoder with rendition streams instead. Writes nothing; see
/// [`super::transcoders::run_conversion`].
pub(crate) async fn convert_standalone(
    State(api): State<ApiState>,
    Path(id): Path<String>,
    body: Bytes,
) -> Response {
    super::transcoders::run_conversion(&api, &body, super::transcoders::ConvertFrom::Stream(id))
        .await
}
