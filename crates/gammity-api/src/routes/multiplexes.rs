//! Multiplex routes (task 6.2g): the table, the detail status, the PSI tree and PID table of
//! the outgoing stream, sessions, restart, enable/disable and the configuration CRUD.
//!
//! The writes work exactly like the stream writes ([`super::streams`]): every mutation names
//! its revision, goes through [`super::mutate`], is written back to the file and applied live
//! through the same diff as a reload (only the changed multiplex is touched). Validation
//! errors carry the full config path (`multiplexes[0].services[1].lcn`); a multiplex keeps
//! its position in the list, new ones are appended. The ids of multiplexes and streams share
//! one namespace, which the validation of the config enforces (422 `config_invalid`).

#![allow(
    clippy::result_large_err,
    reason = "errors are ready HTTP responses handed straight back to axum, once per request"
)]

use std::time::Duration;

use axum::body::Bytes;
use axum::extract::{Path, Query, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::Response;
use gammity_config::{MutationError, redact};
use serde_json::{Map, Value, json};
use tokio::sync::oneshot;

use super::mutate::{
    self, Mode, PlanAction, PlanQuery, edit_json, edit_json_renamed, merge_patch, renames_of,
};
use crate::dto::{MuxPidsResponse, MuxPsiResponse, MuxWrite, SessionInfo};
use crate::router::{fail, ok};
use crate::{ApiState, ControlCommand};

/// How long a restart request waits for the engine.
const RESTART_WAIT: Duration = Duration::from_secs(15);

fn not_found(id: &str) -> MutationError {
    MutationError::rejected(
        404,
        "multiplex_not_found",
        format!("multiplex '{id}' does not exist"),
    )
}

fn not_found_response(id: &str) -> Response {
    mutate::error_response(&not_found(id))
}

/// The `multiplexes` array of a config JSON value, created when absent.
fn muxes_mut(config: &mut Value) -> Result<&mut Vec<Value>, MutationError> {
    let Value::Object(map) = config else {
        return Err(MutationError::Io("the config is not an object".to_owned()));
    };
    let muxes = map
        .entry("multiplexes")
        .or_insert_with(|| Value::Array(Vec::new()));
    muxes
        .as_array_mut()
        .ok_or_else(|| MutationError::Io("multiplexes is not a list".to_owned()))
}

fn position(muxes: &[Value], id: &str) -> Option<usize> {
    muxes
        .iter()
        .position(|m| m.get("id").and_then(Value::as_str) == Some(id))
}

/// Parses the body and takes the revision out of it (optional for a plan).
fn prepare(headers: &HeaderMap, body: &Bytes, plan: bool) -> Result<(Value, Mode), Response> {
    let mut body = mutate::json_body(body)?;
    let mode = Mode::of(plan, headers, Some(&mut body))?;
    if !body.is_object() {
        return Err(fail(
            StatusCode::BAD_REQUEST,
            "bad_request",
            "expected a multiplex as a JSON object",
            &[],
        ));
    }
    Ok((body, mode))
}

/// Checks that a multiplex body names `id` (or no id, which is filled in).
fn with_id(mut mux: Value, id: &str) -> Result<Value, MutationError> {
    if let Value::Object(map) = &mut mux {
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
                        "the id of a multiplex cannot be changed (path says '{id}'); create a \
                         new multiplex and delete the old one instead"
                    ),
                ));
            }
        }
    }
    Ok(mux)
}

async fn write(
    api: &ApiState,
    mode: Mode,
    id: String,
    edit: impl FnOnce(&mut Vec<Value>) -> Result<(), MutationError> + Send + 'static,
) -> Response {
    let reply_id = id.clone();
    mutate::execute(
        api,
        mode,
        move |config| edit_json(config, move |next, _| edit(muxes_mut(next)?)),
        move |revision| MuxWrite {
            id: reply_id,
            revision: revision.short().to_owned(),
        },
    )
    .await
}

/// `GET /multiplexes`: the table rows.
pub(crate) async fn list(State(api): State<ApiState>) -> Response {
    ok(&api, &api.hub().mux_rows())
}

/// `GET /multiplexes/{id}`: the configuration of one multiplex, secrets redacted.
pub(crate) async fn get(State(api): State<ApiState>, Path(id): Path<String>) -> Response {
    let config = api.config().config();
    let Some(mux) = config.multiplex(&id) else {
        return not_found_response(&id);
    };
    let value = mutate::entry_view(api.config(), "multiplexes", &mux.id).unwrap_or_else(|| {
        let mut value = serde_json::to_value(mux).unwrap_or(Value::Null);
        redact::redact(&mut value);
        value
    });
    ok(&api, &value)
}

/// `GET /multiplexes/{id}/status`: everything about one multiplex; in a cluster also where
/// its job runs when the scheduler places it.
pub(crate) async fn status(State(api): State<ApiState>, Path(id): Path<String>) -> Response {
    match api.hub().mux_status(&id) {
        Some(mut status) => {
            status.cluster = mux_job(&api, &id);
            ok(&api, &status)
        }
        None => not_found_response(&id),
    }
}

/// The job `mux:<id>` of a multiplex placed by the cluster scheduler, as this node sees it.
fn mux_job(api: &ApiState, id: &str) -> Option<crate::dto::ClusterJobView> {
    let cluster = api.cluster()?;
    let config = api.config().config();
    let mux = config.multiplex(id)?;
    if !gammity_config::effective::is_mux_placed(&config, mux) {
        return None;
    }
    let job = format!("mux:{id}");
    crate::cluster::assignments::jobs_view(cluster, &config)
        .jobs
        .into_iter()
        .find(|j| j.id == job)
}

/// `GET /multiplexes/{id}/psi`: the PSI/SI tree of the outgoing stream.
pub(crate) async fn psi(State(api): State<ApiState>, Path(id): Path<String>) -> Response {
    if api.hub().mux_analyzer(&id).is_err() {
        return not_found_response(&id);
    }
    let tree = api.hub().mux_tree(&id).map(|t| (*t).clone());
    ok(
        &api,
        &MuxPsiResponse {
            multiplex: id,
            tree,
        },
    )
}

/// `GET /multiplexes/{id}/pids`: numbers and per-PID table of the outgoing stream.
pub(crate) async fn pids(State(api): State<ApiState>, Path(id): Path<String>) -> Response {
    let handle = match api.hub().mux_analyzer(&id) {
        Ok(h) => h.unwrap_or_default(),
        Err(_) => return not_found_response(&id),
    };
    ok(
        &api,
        &MuxPidsResponse {
            multiplex: id,
            analyzer: crate::convert::analyzer_info(&handle.snapshot(), false),
        },
    )
}

/// `GET /multiplexes/{id}/sessions`: the clients of one multiplex.
pub(crate) async fn sessions(State(api): State<ApiState>, Path(id): Path<String>) -> Response {
    if api.config().config().multiplex(&id).is_none() {
        return not_found_response(&id);
    }
    let snapshots = api.runtime().sessions(&gammity_core::StreamId::new(&id));
    let sessions: Vec<SessionInfo> = api.hub().session_infos(&snapshots);
    ok(&api, &sessions)
}

/// `POST /multiplexes/{id}/restart`: restarts the multiplexer task (bus, outputs and
/// continuity counters stay). Writes nothing.
pub(crate) async fn restart(State(api): State<ApiState>, Path(id): Path<String>) -> Response {
    let config = api.config().config();
    let Some(mux) = config.multiplex(&id) else {
        return not_found_response(&id);
    };
    if !mux.enabled {
        return fail(
            StatusCode::CONFLICT,
            "multiplex_disabled",
            "the multiplex is disabled; there is nothing to restart",
            &[],
        );
    }
    let (reply, answer) = oneshot::channel();
    if !api
        .command(ControlCommand::RestartMux {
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

/// `POST /multiplexes`: adds a multiplex at the end of the list.
pub(crate) async fn create(
    State(api): State<ApiState>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let (mux, mode) = match prepare(&headers, &body, false) {
        Ok(v) => v,
        Err(r) => return r,
    };
    create_with(&api, mode, mux).await
}

async fn create_with(api: &ApiState, mode: Mode, mut mux: Value) -> Response {
    let taken = super::streams::taken_ids(api);
    let Some(id) = mutate::fill_new_id(&mut mux, "multiplex", &taken) else {
        return fail(
            StatusCode::BAD_REQUEST,
            "bad_request",
            "a new multiplex needs an \"id\"",
            &[],
        );
    };
    let new_id = id.clone();
    write(api, mode, id, move |muxes| {
        if position(muxes, &new_id).is_some() {
            return Err(MutationError::rejected(
                409,
                "multiplex_exists",
                format!("a multiplex with id '{new_id}' already exists"),
            ));
        }
        muxes.push(mux);
        Ok(())
    })
    .await
}

/// `PUT /multiplexes/{id}`: replaces the multiplex (same position).
pub(crate) async fn replace(
    State(api): State<ApiState>,
    Path(id): Path<String>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let (mux, mode) = match prepare(&headers, &body, false) {
        Ok(v) => v,
        Err(r) => return r,
    };
    replace_with(&api, mode, id, mux).await
}

async fn replace_with(api: &ApiState, mode: Mode, id: String, mux: Value) -> Response {
    let target = id.clone();
    write(api, mode, id, move |muxes| {
        let i = position(muxes, &target).ok_or_else(|| not_found(&target))?;
        muxes[i] = with_id(mux, &target)?;
        Ok(())
    })
    .await
}

/// `PATCH /multiplexes/{id}`: applies a JSON merge patch (RFC 7396). Lists such as
/// `services` are replaced as a whole.
pub(crate) async fn patch(
    State(api): State<ApiState>,
    Path(id): Path<String>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let (patch, mode) = match prepare(&headers, &body, false) {
        Ok(v) => v,
        Err(r) => return r,
    };
    patch_with(&api, mode, id, patch).await
}

async fn patch_with(api: &ApiState, mode: Mode, id: String, patch: Value) -> Response {
    let target = id.clone();
    write(api, mode, id, move |muxes| {
        let i = position(muxes, &target).ok_or_else(|| not_found(&target))?;
        let mut mux = std::mem::replace(&mut muxes[i], Value::Object(Map::new()));
        merge_patch(&mut mux, &patch);
        muxes[i] = with_id(mux, &target)?;
        Ok(())
    })
    .await
}

/// `DELETE /multiplexes/{id}`.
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
    let target = id.clone();
    write(api, mode, id, move |muxes| {
        let i = position(muxes, &target).ok_or_else(|| not_found(&target))?;
        muxes.remove(i);
        Ok(())
    })
    .await
}

fn renamer() -> mutate::Renamer {
    mutate::Renamer {
        list: "multiplexes",
        noun: "multiplex",
        kind: gammity_config::IdKind::Multiplex,
        not_found: "multiplex_not_found",
        exists: "multiplex_exists",
        // Multiplexes and streams share one id namespace.
        shares_ids_with: &["streams"],
    }
}

/// `POST /multiplexes/{id}/rename`: gives the multiplex a new id. Body `{ "id": "<new>" }`,
/// optionally with `"multiplex": { ... }` to replace its settings in the same save. External CI
/// adapters that take its output follow in the same change (409 `multiplex_exists` when a
/// multiplex or stream has the id).
pub(crate) async fn rename(
    State(api): State<ApiState>,
    Path(id): Path<String>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let (body, mode) = match prepare(&headers, &body, false) {
        Ok(v) => v,
        Err(r) => return r,
    };
    rename_with(&api, mode, id, body).await
}

async fn rename_with(api: &ApiState, mode: Mode, old: String, body: Value) -> Response {
    let renamer = renamer();
    let (new, replacement) = match renamer.parse(&body) {
        Ok(v) => v,
        Err(r) => return r,
    };
    let reply = new.clone();
    mutate::execute(
        api,
        mode,
        move |config| {
            let renames = renames_of(gammity_config::IdKind::Multiplex, &old, &new);
            edit_json_renamed(config, &renames, move |next, _| {
                renamer.apply(next, &old, &new, replacement)
            })
        },
        move |revision| MuxWrite {
            id: reply,
            revision: revision.short().to_owned(),
        },
    )
    .await
}

/// `POST /multiplexes/{id}/plan?action=create|replace|patch|delete|rename`: the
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
        let (value, mode) = match prepare(&headers, &body, true) {
            Ok(v) => v,
            Err(r) => return r,
        };
        return rename_with(&api, mode, id, value).await;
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
    let (value, mode) = match prepare(&headers, &body, true) {
        Ok(v) => v,
        Err(r) => return r,
    };
    match action {
        PlanAction::Create => match mutate::create_body_with_id(value, &id) {
            Ok(mux) => create_with(&api, mode, mux).await,
            Err(r) => r,
        },
        PlanAction::Patch => patch_with(&api, mode, id, value).await,
        PlanAction::Replace | PlanAction::Delete => replace_with(&api, mode, id, value).await,
    }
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
            let mux = config
                .multiplexes
                .iter_mut()
                .find(|m| m.id == target)
                .ok_or_else(|| not_found(&target))?;
            mux.enabled = enabled;
            Ok(())
        },
        move |revision| MuxWrite {
            id,
            revision: revision.short().to_owned(),
        },
    )
    .await
}

/// `POST /multiplexes/{id}/enable`: writes `enabled: true` (operator allowed).
pub(crate) async fn enable(
    State(api): State<ApiState>,
    Path(id): Path<String>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    set_enabled(&api, id, &headers, &body, true).await
}

/// `POST /multiplexes/{id}/disable`: writes `enabled: false` (operator allowed).
pub(crate) async fn disable(
    State(api): State<ApiState>,
    Path(id): Path<String>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    set_enabled(&api, id, &headers, &body, false).await
}
