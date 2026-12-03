//! DVB adapters: list, detail, services, devices, restart, and the configuration changes
//! (create, replace, delete). Reading and restarting use the running manager; the changes go
//! through [`super::mutate`] like stream changes (revision required, written back to the
//! file, applied live through the same diff as a reload: a tuning change retunes the adapter
//! in place and no stream restarts).
//!
//! Scans (`POST`, `GET` and `DELETE /adapters/{id}/scan`) run on the manager and write
//! nothing; `POST /adapters/{id}/scan/streams` turns services of the last scan (or of a saved
//! one, `"scan": "<id>"`) into stream configs with a `dvb` input (a preview, or one config change with `"write": true`).
//!
//! The body of `POST /adapters` and `PUT /adapters/{id}` is an adapter object (the shape of an
//! element of `adapters[]`). Deleting an adapter that a stream input still reads from is
//! refused with `409 adapter_in_use` and the ids of those streams.

#![allow(
    clippy::result_large_err,
    reason = "errors are ready HTTP responses handed straight back to axum, once per request"
)]

use axum::body::Bytes;
use axum::extract::{Path, Query, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::Response;
use gammity_config::MutationError;
use gammity_config::ids::{slug_id, unique_id};
use serde_json::{Value, json};

use gammity_dvb::ScanError;

use super::mutate::{self, Mode, PlanAction, PlanQuery, edit_json, edit_json_renamed, renames_of};
use crate::dto::{
    AdapterWrite, ScanRequestBody, ScanServiceInfo, ScanStarted, ScanStateName, ScanStreamsRequest,
    ScanStreamsResult,
};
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

/// Parses the body and takes the revision out of it (optional for a plan).
fn prepare(headers: &HeaderMap, body: &Bytes, plan: bool) -> Result<(Value, Mode), Response> {
    let mut body = mutate::json_body(body)?;
    let mode = Mode::of(plan, headers, Some(&mut body))?;
    if !body.is_object() {
        return Err(fail(
            StatusCode::BAD_REQUEST,
            "bad_request",
            "expected an adapter as a JSON object",
            &[],
        ));
    }
    Ok((body, mode))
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
    mode: Mode,
    id: String,
    edit: impl FnOnce(&mut Vec<Value>, &Value) -> Result<(), MutationError> + Send + 'static,
) -> Response {
    let reply_id = id.clone();
    mutate::execute(
        api,
        mode,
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
    let (adapter, mode) = match prepare(&headers, &body, false) {
        Ok(v) => v,
        Err(r) => return r,
    };
    create_with(&api, mode, adapter).await
}

async fn create_with(api: &ApiState, mode: Mode, mut adapter: Value) -> Response {
    let taken: Vec<String> = api
        .config()
        .config()
        .adapters
        .iter()
        .map(|a| a.id.clone())
        .collect();
    // A tuner starts as `dvbt2-1`, `dvbs2-1`, ...: its delivery system.
    let noun = adapter
        .pointer("/tune/system")
        .and_then(Value::as_str)
        .unwrap_or("adapter")
        .to_owned();
    let Some(id) = mutate::fill_new_id(&mut adapter, &noun, &taken) else {
        return fail(
            StatusCode::BAD_REQUEST,
            "bad_request",
            "a new adapter needs an \"id\"",
            &[],
        );
    };
    let new_id = id.clone();
    write(api, mode, id, move |adapters, _| {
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
    let (adapter, mode) = match prepare(&headers, &body, false) {
        Ok(v) => v,
        Err(r) => return r,
    };
    replace_with(&api, mode, id, adapter).await
}

async fn replace_with(api: &ApiState, mode: Mode, id: String, adapter: Value) -> Response {
    let target = id.clone();
    write(api, mode, id, move |adapters, _| {
        let i = position(adapters, &target).ok_or_else(|| rejected_not_found(&target))?;
        adapters[i] = with_id(adapter, &target)?;
        Ok(())
    })
    .await
}

fn renamer() -> mutate::Renamer {
    mutate::Renamer {
        list: "adapters",
        noun: "adapter",
        kind: gammity_config::IdKind::Adapter,
        not_found: "adapter_not_found",
        exists: "adapter_exists",
        shares_ids_with: &[],
    }
}

/// `POST /adapters/{id}/rename`: gives the adapter a new id. Body `{ "id": "<new>" }`,
/// optionally with `"adapter": { ... }` to replace its settings in the same save. The `dvb`
/// inputs and EIT sources that name it follow in the same change; the adapter retunes under
/// the new id (409 `adapter_exists` when the id is taken).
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
            let renames = renames_of(gammity_config::IdKind::Adapter, &old, &new);
            edit_json_renamed(config, &renames, move |next, _| {
                renamer.apply(next, &old, &new, replacement)
            })
        },
        move |revision| AdapterWrite {
            id: reply,
            revision: revision.short().to_owned(),
        },
    )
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
    let mode = match Mode::of(false, &headers, Some(&mut body)) {
        Ok(m) => m,
        Err(r) => return r,
    };
    delete_with(&api, mode, id).await
}

async fn delete_with(api: &ApiState, mode: Mode, id: String) -> Response {
    // Checked on the running config first, so the answer can name the streams.
    let users = streams_using(&mutate::to_json(&api.config().config()), &id);
    if !users.is_empty() {
        return adapter_in_use(&id, &users);
    }
    let target = id.clone();
    write(api, mode, id, move |adapters, original| {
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

// -- scans -----------------------------------------------------------------------------------

fn scan_not_found(id: &str) -> Response {
    fail(
        StatusCode::NOT_FOUND,
        "scan_not_found",
        &format!("adapter '{id}' has no scan (or its result expired)"),
        &[],
    )
}

/// `POST /adapters/{id}/scan`: starts a scan (`202 { scan_id }`). The body is a
/// [`ScanRequestBody`]; an empty body scans the current transponder.
pub(crate) async fn scan_start(
    State(api): State<ApiState>,
    Path(id): Path<String>,
    body: Bytes,
) -> Response {
    let hub = match hub(&api) {
        Ok(hub) => hub,
        Err(r) => return r,
    };
    let value = match mutate::json_body(&body) {
        Ok(v) => v,
        Err(r) => return r,
    };
    let request: ScanRequestBody = match serde_json::from_value(value) {
        Ok(r) => r,
        Err(e) => {
            return fail(
                StatusCode::BAD_REQUEST,
                "bad_request",
                &format!("invalid scan request: {e}"),
                &[],
            );
        }
    };
    match hub.start_scan(&id, &request) {
        Ok(scan_id) => {
            let mut response = ok(&api, &ScanStarted { scan_id });
            *response.status_mut() = StatusCode::ACCEPTED;
            response
        }
        Err(ScanError::Unknown(_)) if hub.exists(&id) => fail(
            StatusCode::CONFLICT,
            "adapter_not_running",
            &format!("adapter '{id}' is not running"),
            &[],
        ),
        Err(ScanError::Unknown(_)) => not_found(&id),
        Err(e @ ScanError::Running(_)) => {
            fail(StatusCode::CONFLICT, "scan_running", &e.to_string(), &[])
        }
        Err(e @ ScanError::InUse { .. }) => {
            fail(StatusCode::CONFLICT, "adapter_in_use", &e.to_string(), &[])
        }
        Err(e @ ScanError::Invalid(_)) => {
            fail(StatusCode::BAD_REQUEST, "invalid_scan", &e.to_string(), &[])
        }
    }
}

/// `GET /adapters/{id}/scan`: the running scan, or the result of the last one (kept for an
/// hour).
pub(crate) async fn scan_get(State(api): State<ApiState>, Path(id): Path<String>) -> Response {
    let hub = match hub(&api) {
        Ok(hub) => hub,
        Err(r) => return r,
    };
    match hub.scan(&id) {
        Some(scan) => ok(&api, &scan),
        None if hub.exists(&id) => scan_not_found(&id),
        None => not_found(&id),
    }
}

/// `DELETE /adapters/{id}/scan`: cancels the running scan; the adapter tunes back to its
/// transponder.
pub(crate) async fn scan_cancel(State(api): State<ApiState>, Path(id): Path<String>) -> Response {
    let hub = match hub(&api) {
        Ok(hub) => hub,
        Err(r) => return r,
    };
    if hub.cancel_scan(&id) {
        ok(&api, &json!({ "cancelled": true }))
    } else if hub.exists(&id) {
        fail(
            StatusCode::CONFLICT,
            "scan_not_running",
            &format!("no scan of adapter '{id}' is running"),
            &[],
        )
    } else {
        not_found(&id)
    }
}

/// A stream id from a service name (`gammity_config::ids::slug_id`), short enough to leave room
/// for the id prefix and a number.
fn slug(name: &str) -> String {
    let slug: String = slug_id(name).chars().take(48).collect();
    slug.trim_end_matches('-').to_owned()
}

/// The placeholders of an output template replaced.
fn fill_template(value: &Value, vars: &[(&str, String)], port_add: u32) -> Result<Value, String> {
    Ok(match value {
        Value::String(s) => {
            let mut text = s.clone();
            for (key, val) in vars {
                text = text.replace(&format!("{{{key}}}"), val);
            }
            Value::String(text)
        }
        Value::Array(items) => Value::Array(
            items
                .iter()
                .map(|v| fill_template(v, vars, port_add))
                .collect::<Result<_, _>>()?,
        ),
        Value::Object(map) => {
            let mut out = serde_json::Map::new();
            for (key, v) in map {
                let filled = match (key.as_str(), v.as_u64()) {
                    ("port", Some(port)) if port_add > 0 => {
                        let port = port + u64::from(port_add);
                        if port > 65_535 {
                            return Err(format!("port {port} is out of range"));
                        }
                        Value::from(port)
                    }
                    _ => fill_template(v, vars, port_add)?,
                };
                out.insert(key.clone(), filled);
            }
            Value::Object(out)
        }
        other => other.clone(),
    })
}

fn unprocessable(code: &str, message: &str) -> Response {
    fail(StatusCode::UNPROCESSABLE_ENTITY, code, message, &[])
}

/// `POST /adapters/{id}/scan/streams`: stream configs with a `dvb` input for services of the
/// last scan. A preview by default; with `"write": true` the streams (and, with `apply_tune`,
/// the adapter's new tuning) are written in one config change, which needs the revision.
#[allow(clippy::too_many_lines)]
pub(crate) async fn scan_streams(
    State(api): State<ApiState>,
    Path(id): Path<String>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let hub = match hub(&api) {
        Ok(hub) => hub,
        Err(r) => return r,
    };
    let mut value = match mutate::json_body(&body) {
        Ok(v) => v,
        Err(r) => return r,
    };
    let write = value.get("write").and_then(Value::as_bool) == Some(true);
    let revision = if write {
        match mutate::revision_of(&headers, Some(&mut value)) {
            Ok(r) => Some(r),
            Err(r) => return r,
        }
    } else {
        if let Some(map) = value.as_object_mut() {
            map.remove("revision");
        }
        None
    };
    let request: ScanStreamsRequest = match serde_json::from_value(value) {
        Ok(r) => r,
        Err(e) => {
            return fail(
                StatusCode::BAD_REQUEST,
                "bad_request",
                &format!("invalid request: {e}"),
                &[],
            );
        }
    };
    if !hub.exists(&id) {
        return not_found(&id);
    }
    let scan = match &request.scan {
        None => hub.scan(&id),
        Some(saved_id) => {
            let store = super::scans::store(&api);
            let wanted = saved_id.clone();
            let saved = tokio::task::spawn_blocking(move || store.get(&wanted))
                .await
                .ok()
                .flatten();
            let Some(saved) = saved else {
                return fail(
                    StatusCode::NOT_FOUND,
                    "saved_scan_not_found",
                    &format!("there is no saved scan '{saved_id}'"),
                    &[],
                );
            };
            let mut scan = saved.scan;
            // The saved flags say what was configured when the scan ran; the adapter may
            // have been retuned since.
            let tune = api
                .config()
                .config()
                .adapters
                .iter()
                .find(|a| a.id == id)
                .and_then(|a| a.tune.clone());
            for t in &mut scan.transponders {
                t.configured = tune
                    .as_ref()
                    .is_some_and(|own| gammity_dvb::scan::same_transponder(own, &t.tune));
            }
            Some(scan)
        }
    };
    let Some(scan) = scan else {
        return scan_not_found(&id);
    };
    if scan.state == ScanStateName::Running {
        return fail(
            StatusCode::CONFLICT,
            "scan_running",
            "the scan is still running; wait for its result",
            &[],
        );
    }
    let index = match request.transponder {
        Some(i) => usize::try_from(i).unwrap_or(usize::MAX),
        None => match scan.transponders.iter().position(|t| t.configured) {
            Some(i) => i,
            None => {
                return unprocessable(
                    "no_transponder",
                    "the scan has no result for the configured transponder; name one with \
                     \"transponder\"",
                );
            }
        },
    };
    let Some(transponder) = scan.transponders.get(index) else {
        return unprocessable(
            "no_transponder",
            &format!(
                "the scan has {} transponder(s); there is no index {index}",
                scan.transponders.len()
            ),
        );
    };
    if !transponder.configured && !request.apply_tune {
        return fail(
            StatusCode::CONFLICT,
            "other_transponder",
            &format!(
                "transponder {index} ({}) is not the one adapter '{id}' is tuned to; set \
                 \"apply_tune\": true to retune the adapter to it",
                transponder.summary
            ),
            &[],
        );
    }
    let services: Vec<&ScanServiceInfo> = match &request.services {
        None => transponder.services.iter().collect(),
        Some(pnrs) => {
            let mut out = Vec::new();
            for pnr in pnrs {
                match transponder.services.iter().find(|s| s.pnr == *pnr) {
                    Some(s) => out.push(s),
                    None => {
                        return unprocessable(
                            "unknown_service",
                            &format!("transponder {index} has no service {pnr}"),
                        );
                    }
                }
            }
            out
        }
    };
    if services.is_empty() {
        return unprocessable("no_services", "no services to make streams for");
    }

    let config = api.config().config();
    // Streams and multiplexes share one id namespace.
    let mut taken: Vec<String> = config
        .streams
        .iter()
        .map(|s| s.id.clone())
        .chain(config.multiplexes.iter().map(|m| m.id.clone()))
        .collect();
    let mut streams = Vec::with_capacity(services.len());
    for (i, service) in services.iter().enumerate() {
        let name = service.name.clone().filter(|n| !n.trim().is_empty());
        let base = match name.as_deref().map(slug).filter(|s| !s.is_empty()) {
            Some(s) => format!("{}{s}", request.id_prefix),
            None => format!("{}{id}-{}", request.id_prefix, service.pnr),
        };
        let stream_id = unique_id(&base, &taken);
        taken.push(stream_id.clone());
        let vars = [
            ("id", stream_id.clone()),
            ("pnr", service.pnr.to_string()),
            ("name", name.clone().unwrap_or_default()),
            ("index", i.to_string()),
        ];
        let port_add = u32::from(request.port_step) * u32::try_from(i).unwrap_or(u32::MAX);
        let outputs: Result<Vec<Value>, String> = request
            .outputs
            .iter()
            .map(|o| fill_template(o, &vars, port_add))
            .collect();
        let outputs = match outputs {
            Ok(o) => o,
            Err(e) => return unprocessable("invalid_template", &e),
        };
        let mut stream = json!({
            "id": stream_id,
            "inputs": [{ "type": "dvb", "id": "dvb", "adapter": id, "pnr": service.pnr }],
            "outputs": outputs,
        });
        if let (Some(name), Value::Object(map)) = (name, &mut stream) {
            map.insert("name".to_owned(), Value::String(name));
        }
        streams.push(stream);
    }
    let adapter_tune =
        (request.apply_tune && !transponder.configured).then(|| transponder.tune.clone());

    let Some(revision) = revision else {
        return ok(
            &api,
            &ScanStreamsResult {
                streams,
                adapter_tune,
                written: false,
            },
        );
    };
    let reply = ScanStreamsResult {
        streams: streams.clone(),
        adapter_tune: adapter_tune.clone(),
        written: true,
    };
    let target = id.clone();
    mutate::run(
        &api,
        revision,
        move |config| {
            edit_json(config, move |next, original| {
                let existing: Vec<String> = original
                    .get("streams")
                    .and_then(Value::as_array)
                    .map(|a| {
                        a.iter()
                            .filter_map(|s| s.get("id").and_then(Value::as_str))
                            .map(str::to_owned)
                            .collect()
                    })
                    .unwrap_or_default();
                for s in &streams {
                    let sid = s.get("id").and_then(Value::as_str).unwrap_or_default();
                    if existing.iter().any(|e| e == sid) {
                        return Err(MutationError::rejected(
                            409,
                            "stream_exists",
                            format!("a stream with id '{sid}' already exists"),
                        ));
                    }
                }
                if let Some(tune) = &adapter_tune {
                    let adapters = adapters_mut(next)?;
                    let i =
                        position(adapters, &target).ok_or_else(|| rejected_not_found(&target))?;
                    let tune =
                        serde_json::to_value(tune).map_err(|e| MutationError::Io(e.to_string()))?;
                    if let Some(map) = adapters[i].as_object_mut() {
                        map.insert("tune".to_owned(), tune);
                    }
                }
                let Value::Object(map) = next else {
                    return Err(MutationError::Io("the config is not an object".to_owned()));
                };
                let list = map
                    .entry("streams")
                    .or_insert_with(|| Value::Array(Vec::new()));
                let Some(list) = list.as_array_mut() else {
                    return Err(MutationError::Io("streams is not a list".to_owned()));
                };
                list.extend(streams);
                Ok(())
            })
        },
        move |_| reply,
    )
    .await
}

/// `POST /adapters/{id}/plan?action=create|replace|delete`: the [`crate::dto::ChangePlan`]
/// of that write (body as for the write; `create` takes the id of the path), nothing is
/// written.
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
    let action = match query.action(false) {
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
            Ok(adapter) => create_with(&api, mode, adapter).await,
            Err(r) => r,
        },
        _ => replace_with(&api, mode, id, value).await,
    }
}
