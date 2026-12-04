//! Shared plumbing of the config-mutating routes (task 3.5, AD-11).
//!
//! - Every mutation names the revision it is based on: the `If-Match` header, or a top-level
//!   `"revision"` field in the JSON body (removed before the body is used; no config object
//!   has a key of that name). Missing: `428 revision_required`.
//! - The change runs through [`gammity_config::ConfigStore::apply_mutation`] on the blocking
//!   pool, so mutations are serialised and either fully applied (written back, running) or
//!   not at all.
//! - Changes expressed as JSON ([`edit_json`]) are made on the config document as written
//!   (values written down stay written; Astra-style URL options expanded into their fields,
//!   see [`gammity_config::document`]); secret placeholders (`"***"`, see [`gammity_config::redact`]) are replaced by the
//!   stored values and the result is parsed again, so errors carry config paths such as
//!   `streams[2].outputs[0].port`.
//!
//! Responses: success `{ ok, data, revision, plan }` with the new short revision and the
//! [`crate::dto::ChangePlan`] of what was applied (computed from the config before and after
//! the write; `severity: "none"` when nothing changed); errors are the usual envelope, a
//! conflict additionally carries the running `revision` at the top level.
//!
//! Every config route can also run as a dry run ([`Mode::Plan`], the `.../plan` routes): the
//! same change is made on a copy of the running config, validated and answered with its
//! [`crate::dto::ChangePlan`]; nothing is written.

#![allow(
    clippy::result_large_err,
    reason = "errors are ready HTTP responses handed straight back to axum, once per request"
)]

use axum::Json;
use axum::body::Bytes;
use axum::http::{HeaderMap, StatusCode, header};
use axum::response::{IntoResponse, Response};
use gammity_config::model::Config;
use gammity_config::{
    ConfigProblem, Draft, IdKind, IdRename, MutationError, MutationMeta, Revision, SharedTag,
    VersionSource,
};
use serde::Serialize;
use serde_json::{Map, Value, json};

use std::sync::Arc;

use crate::ApiState;
use crate::cluster::shared_store::SharedRev;
use crate::dto::{ConfigIssue, ErrorDetail, PlanCluster, ValidationResult};
use crate::hooks::validate as hooks;
use crate::router::{fail, ok};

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

/// Whether a route writes its change or only plans it.
pub(crate) enum Mode {
    /// Write the change; the revision it is based on (required).
    Write(String),
    /// Dry run (`.../plan`): nothing is written. The revision is optional; when given and it
    /// is not the running one, the answer is the usual `409 revision_conflict`.
    Plan(Option<String>),
}

impl Mode {
    /// The mode of a request: for a write the revision is required (`If-Match` or a
    /// `"revision"` field of `body`, which is removed), for a plan it is optional.
    pub(crate) fn of(
        plan: bool,
        headers: &HeaderMap,
        body: Option<&mut Value>,
    ) -> Result<Self, Response> {
        if plan {
            Ok(Self::Plan(revision_of(headers, body).ok()))
        } else {
            revision_of(headers, body).map(Self::Write)
        }
    }
}

/// Query of the per-entity `POST .../{id}/plan` routes.
#[derive(Debug, serde::Deserialize)]
pub(crate) struct PlanQuery {
    /// `create`, `replace` (default), `patch` (where the entity has `PATCH`), `delete`, or
    /// `rename` (streams).
    #[serde(default)]
    action: Option<String>,
}

/// The write a per-entity plan route simulates.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum PlanAction {
    /// `POST /<entities>` with the body (its id must be the one in the path).
    Create,
    /// `PUT /<entities>/{id}` with the body.
    Replace,
    /// `PATCH /<entities>/{id}` with the body as merge patch.
    Patch,
    /// `DELETE /<entities>/{id}`; the body is ignored.
    Delete,
}

impl PlanQuery {
    /// `action=rename` (streams only; see `POST /streams/{id}/rename`).
    pub(crate) fn is_rename(&self) -> bool {
        self.action.as_deref() == Some("rename")
    }

    /// The action; `patch` only where `patch` is true. Unknown: a ready `400` response.
    pub(crate) fn action(&self, patch: bool) -> Result<PlanAction, Response> {
        match self.action.as_deref().unwrap_or("replace") {
            "create" => Ok(PlanAction::Create),
            "replace" => Ok(PlanAction::Replace),
            "patch" if patch => Ok(PlanAction::Patch),
            "delete" => Ok(PlanAction::Delete),
            other => Err(fail(
                StatusCode::BAD_REQUEST,
                "bad_request",
                &format!(
                    "unknown plan action '{other}'; use create, replace{} or delete",
                    if patch { ", patch" } else { "" }
                ),
                &[],
            )),
        }
    }
}

/// For a planned creation: the body names `id` (filled in when absent). A different id is a
/// ready `400 id_mismatch`.
pub(crate) fn create_body_with_id(mut body: Value, id: &str) -> Result<Value, Response> {
    if let Value::Object(map) = &mut body {
        match map.get("id") {
            None => {
                map.insert("id".to_owned(), Value::String(id.to_owned()));
            }
            Some(Value::String(s)) if s == id => {}
            Some(_) => {
                return Err(fail(
                    StatusCode::BAD_REQUEST,
                    "id_mismatch",
                    &format!("the body names another id than the path ('{id}')"),
                    &[],
                ));
            }
        }
    }
    Ok(body)
}

/// For a create request without an `id` (absent, null or empty): gives the body one and returns
/// it. The id follows the slug of the body's `name`, else it is `noun-1`, `noun-2`, ... (the same
/// rules as the dashboard, see `gammity_config::ids`), and is not in `taken`. A body that names an
/// id is left as it is (its validity is the validation's business); a body that is not an object
/// is left alone and returns `None`.
///
/// The id is chosen from the config as it is now. A concurrent create can take it first; the write
/// then fails with the usual `409 ..._exists`, nothing is overwritten.
pub(crate) fn fill_new_id<I>(body: &mut Value, noun: &str, taken: I) -> Option<String>
where
    I: IntoIterator,
    I::Item: AsRef<str>,
{
    let map = body.as_object_mut()?;
    match map.get("id") {
        Some(Value::String(s)) if !s.is_empty() => return Some(s.clone()),
        Some(Value::Null) | None => {}
        Some(Value::String(_)) => {}
        Some(_) => return None,
    }
    let name = map.get("name").and_then(Value::as_str).map(str::to_owned);
    let id = gammity_config::ids::id_from_name(name.as_deref(), noun, taken);
    map.insert("id".to_owned(), Value::String(id.clone()));
    Some(id)
}

/// Writes (with [`run`]) or plans (with [`plan`]) `mutate`, depending on `mode`.
pub(crate) async fn execute<F, D, T>(api: &ApiState, mode: Mode, mutate: F, data: D) -> Response
where
    F: FnOnce(&mut Draft) -> Result<(), MutationError> + Send + 'static,
    D: FnOnce(&Revision) -> T,
    T: Serialize,
{
    execute_with(api, mode, mutate, data, None).await
}

/// A stream rename (`old`, `new`) that a change makes, so its plan can describe it as one
/// rename instead of a removal and an addition.
pub(crate) type Rename = Option<(String, String)>;

/// [`execute`] for a change that renames a stream.
pub(crate) async fn execute_with<F, D, T>(
    api: &ApiState,
    mode: Mode,
    mutate: F,
    data: D,
    rename: Rename,
) -> Response
where
    F: FnOnce(&mut Draft) -> Result<(), MutationError> + Send + 'static,
    D: FnOnce(&Revision) -> T,
    T: Serialize,
{
    match mode {
        Mode::Write(revision) => run_with(api, revision, mutate, data, rename).await,
        Mode::Plan(revision) => plan_with(api, VersionSource::Api, revision, mutate, rename).await,
    }
}

/// The input on air of running stream `id` (for the plan: a change of it restarts the stream).
fn on_air(runtime: &gammity_core::RuntimeRegistry, id: &str) -> Option<String> {
    runtime
        .get(&gammity_core::StreamId::new(id))?
        .backup
        .status()
        .on_air
        .clone()
}

/// The validation part of a plan for a config that loaded with `warnings`.
fn valid_with(warnings: &[gammity_config::Issue]) -> ValidationResult {
    ValidationResult {
        valid: true,
        problems: Vec::new(),
        warnings: problems_from_issues(warnings)
            .into_iter()
            .map(ConfigIssue::from)
            .collect(),
    }
}

/// Runs `mutate` on a copy of the running config and answers with the [`ChangePlan`] of the
/// result; nothing is written. A change that does not validate gets a plan without items and
/// the problems in `validation` (status 200); a refused request (unknown id, duplicate id,
/// ...) gets the same error a write would.
pub(crate) async fn plan<F>(api: &ApiState, if_match: Option<String>, mutate: F) -> Response
where
    F: FnOnce(&mut Draft) -> Result<(), MutationError> + Send + 'static,
{
    plan_with(api, VersionSource::Api, if_match, mutate, None).await
}

/// [`plan`] for a change with another cause than a plain API change (a restore); the
/// validators are told so.
pub(crate) async fn plan_as<F>(
    api: &ApiState,
    source: VersionSource,
    if_match: Option<String>,
    mutate: F,
) -> Response
where
    F: FnOnce(&mut Draft) -> Result<(), MutationError> + Send + 'static,
{
    plan_with(api, source, if_match, mutate, None).await
}

async fn plan_with<F>(
    api: &ApiState,
    source: VersionSource,
    if_match: Option<String>,
    mutate: F,
    rename: Rename,
) -> Response
where
    F: FnOnce(&mut Draft) -> Result<(), MutationError> + Send + 'static,
{
    match plan_result(api, source, if_match, mutate, rename, true).await {
        Ok(plan) => ok(api, &plan),
        Err(response) => response,
    }
}

/// The [`ChangePlan`] of `mutate` on a copy of the running config, as the `.../plan` routes
/// answer it; nothing is written. `ask_hooks`: whether the `config.validate` hooks are asked
/// too (with `dry_run: true`). A refused request is a ready error response.
pub(crate) async fn plan_result<F>(
    api: &ApiState,
    source: VersionSource,
    if_match: Option<String>,
    mutate: F,
    rename: Rename,
    ask_hooks: bool,
) -> Result<crate::dto::ChangePlan, Response>
where
    F: FnOnce(&mut Draft) -> Result<(), MutationError> + Send + 'static,
{
    let snapshot = api.config().snapshot();
    if let Some(tag) = &if_match
        && !snapshot.revision.matches(tag)
    {
        return Err(error_response(&MutationError::Conflict {
            current: snapshot.revision.clone(),
        }));
    }
    let before = Arc::clone(&snapshot.config);
    let base = snapshot.revision.clone();
    let store = api.config().clone();
    let cluster = api.cluster().cloned();
    let runtime = api.runtime().clone();
    let mut draft = Draft::new((*before).clone(), (*snapshot.document).clone());
    let validators = if ask_hooks {
        hooks::validators(api.hooks(), &before)
    } else {
        Vec::new()
    };
    let ask_hooks = !validators.is_empty();
    let running_doc = Arc::clone(&snapshot.document);
    let hook_before = Arc::clone(&before);
    let result = tokio::task::spawn_blocking(move || {
        mutate(&mut draft)?;
        let (next, next_doc) = draft.into_parts();
        // What the validators are asked about: a valid change of the document.
        let mut candidate = None;
        let plan = match gammity_config::load::finish(next) {
            Ok(loaded) => {
                if ask_hooks && !gammity_config::document::same_order(&next_doc, &running_doc) {
                    candidate = Some(loaded.config.clone());
                }
                let mut plan = crate::plan::build_renamed_live(
                    &store.effective_of(&before),
                    &store.effective_of(&Arc::new(loaded.config.clone())),
                    &base,
                    valid_with(&loaded.warnings),
                    rename.as_ref().map(|(o, n)| (o.as_str(), n.as_str())),
                    &|id| on_air(&runtime, id),
                );
                plan.cluster = cluster
                    .as_ref()
                    .and_then(|c| cluster_note(c, &before, &loaded.config));
                plan
            }
            Err(e) => crate::plan::invalid(
                &base,
                ValidationResult {
                    valid: false,
                    problems: problems_of(&e).into_iter().map(ConfigIssue::from).collect(),
                    warnings: e
                        .issues()
                        .iter()
                        .filter(|i| !i.is_error())
                        .map(|i| ConfigIssue {
                            path: i.path.clone(),
                            message: i.message.clone(),
                            line: None,
                            column: None,
                        })
                        .collect(),
                },
            ),
        };
        Ok::<_, MutationError>((plan, candidate))
    })
    .await;
    match result {
        Ok(Ok((mut plan, candidate))) => {
            if let Some(candidate) = candidate {
                let request = hooks::Request {
                    origin: hooks::Request::origin_of(source),
                    actor: actor_label(),
                    dry_run: true,
                    revision: snapshot.revision.short().to_owned(),
                };
                let verdict = hooks::ask(&validators, &request, &hook_before, &candidate).await;
                let warnings = verdict.warnings.into_iter().map(ConfigIssue::from);
                if verdict.problems.is_empty() {
                    plan.validation.warnings.extend(warnings);
                } else {
                    let mut validation = plan.validation;
                    validation.valid = false;
                    validation.problems = verdict
                        .problems
                        .into_iter()
                        .map(ConfigIssue::from)
                        .collect();
                    validation.warnings.extend(warnings);
                    plan = crate::plan::invalid(&snapshot.revision, validation);
                }
            }
            Ok(plan)
        }
        Ok(Err(MutationError::Invalid(problems))) => Ok(crate::plan::invalid(
            &snapshot.revision,
            ValidationResult {
                valid: false,
                problems: problems.into_iter().map(ConfigIssue::from).collect(),
                warnings: Vec::new(),
            },
        )),
        Ok(Err(e)) => Err(error_response(&e)),
        Err(_) => Err(fail(
            StatusCode::INTERNAL_SERVER_ERROR,
            "internal",
            "the change could not be planned",
            &[],
        )),
    }
}

/// The script switch (`settings.hook_scripts`) only moves in the config file (AD-H2 of the
/// hooks plan): the same refusal as the store's, early.
fn scripts_unchanged(running: &Config, draft: &Draft) -> Result<(), MutationError> {
    if draft.config().settings.hook_scripts == running.settings.hook_scripts {
        return Ok(());
    }
    Err(MutationError::Invalid(vec![ConfigProblem {
        path: gammity_config::store::HOOK_SCRIPTS_PATH.to_owned(),
        message: gammity_config::store::HOOK_SCRIPTS_FILE_ONLY.to_owned(),
        line: None,
        column: None,
    }]))
}

/// Runs `mutate` through the store and turns the result into a response with `data`
/// (computed from the new revision) and `plan` (the [`ChangePlan`] of what was applied) on
/// success.
pub(crate) async fn run<F, D, T>(api: &ApiState, if_match: String, mutate: F, data: D) -> Response
where
    F: FnOnce(&mut Draft) -> Result<(), MutationError> + Send + 'static,
    D: FnOnce(&Revision) -> T,
    T: Serialize,
{
    run_with(api, if_match, mutate, data, None).await
}

async fn run_with<F, D, T>(
    api: &ApiState,
    if_match: String,
    mutate: F,
    data: D,
    rename: Rename,
) -> Response
where
    F: FnOnce(&mut Draft) -> Result<(), MutationError> + Send + 'static,
    D: FnOnce(&Revision) -> T,
    T: Serialize,
{
    run_as(api, VersionSource::Api, if_match, mutate, data, rename).await
}

/// The name the version of a change carries: the user or token name, else the kind of actor
/// (`loopback`); `None` outside a guarded request.
pub(crate) fn actor_label() -> Option<String> {
    crate::audit::context::current().map(|r| {
        r.who
            .name
            .clone()
            .unwrap_or_else(|| r.who.actor.as_str().to_owned())
    })
}

/// [`run`] for a change with another cause than a plain API change (a restore); the config
/// version it saves says so.
pub(crate) async fn run_as<F, D, T>(
    api: &ApiState,
    source: VersionSource,
    if_match: String,
    mutate: F,
    data: D,
    rename: Rename,
) -> Response
where
    F: FnOnce(&mut Draft) -> Result<(), MutationError> + Send + 'static,
    D: FnOnce(&Revision) -> T,
    T: Serialize,
{
    let store = api.config().clone();
    let tag = SharedTag::default();
    let meta = MutationMeta {
        actor: actor_label(),
        source,
        shared: tag.clone(),
    };
    let cluster = api.cluster().cloned();
    let runtime = api.runtime().clone();
    let gate_cluster = cluster.clone();
    let gate_actor = meta.actor.clone();
    let written: Arc<std::sync::Mutex<Option<Committed>>> = Arc::default();
    let gate_written = Arc::clone(&written);
    let base = store.revision();
    // The validators of the running config (`config.validate`), asked inside the mutation.
    let verdict: Arc<std::sync::Mutex<Option<hooks::Verdict>>> = Arc::default();
    let hook_gate = hooks::Gate {
        callers: hooks::validators(api.hooks(), &store.config()),
        request: hooks::Request {
            origin: hooks::Request::origin_of(source),
            actor: meta.actor.clone(),
            dry_run: false,
            revision: base.short().to_owned(),
        },
        handle: tokio::runtime::Handle::current(),
        verdict: Arc::clone(&verdict),
    };
    let hook_store = store.clone();
    let result = tokio::task::spawn_blocking(move || {
        // The validators are asked after the change ran on the draft and the built-in
        // validation passed, and before anything irreversible: the cluster's shared gate and
        // the file write. The running config is read under the store's lock.
        //
        // In a cluster that shares config, a change of shared parts is refused on a node
        // that is not the controller, and on the controller stored on a majority of the
        // candidates before it is written here (task 15.3).
        let mutate = move |config: &mut Draft| -> Result<(), MutationError> {
            let running = hook_store.config();
            let running_doc = hook_store.document();
            let Some(cluster) = gate_cluster else {
                mutate(config)?;
                scripts_unchanged(&running, config)?;
                return hook_gate.check(&running, &running_doc, config);
            };
            let before = config.config().clone();
            let prepared = cluster.shared().prepare(&cluster, config)?;
            let before_doc = config.document().clone();
            mutate(config)?;
            // Refused before the validators and the cluster gates (the store refuses it too,
            // but only after the shared gate stored the change on the candidates).
            scripts_unchanged(&running, config)?;
            hook_gate.check(&running, &running_doc, config)?;
            let after_doc = config.document().clone();
            crate::cluster::shared_config::SharedConfig::gate_document(
                &cluster,
                &before,
                config.config(),
                &before_doc,
                &after_doc,
            )?;
            if let Some(rev) = cluster.shared_gate(&before, config, gate_actor, &prepared)? {
                tag.set(rev.to_string());
                *gate_written
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(Committed {
                    rev,
                    before: Arc::new(before),
                    after: Arc::new(config.config().clone()),
                });
            }
            Ok(())
        };
        let applied = store.apply_draft_as(&meta, &if_match, mutate)?;
        let warnings = store.snapshot().warnings.clone();
        // What the change does at runtime: both sides with the derived overlay in use (the
        // file configs themselves when nothing is derived).
        // Read before the change reaches the streams: the input on air it was planned against.
        let plan = crate::plan::build_renamed_live(
            &store.effective_of(&applied.before),
            &store.effective_of(&applied.after),
            &applied.base,
            valid_with(&warnings),
            rename.as_ref().map(|(o, n)| (o.as_str(), n.as_str())),
            &|id| on_air(&runtime, id),
        );
        Ok::<_, MutationError>((applied, plan))
    })
    .await;
    let committed = written
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .take();
    let verdict = verdict
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .take();
    if let (Ok(Err(MutationError::Invalid(_))), Some(v)) = (&result, &verdict) {
        record_refusal(api, v);
    }
    match result {
        Ok(Ok((applied, mut plan))) => {
            if let (Some(c), Some(done)) = (&cluster, &committed) {
                c.shared().mark_applied(done.rev, applied.revision.clone());
            }
            if let Some(v) = &verdict {
                plan.validation
                    .warnings
                    .extend(v.warnings.iter().cloned().map(ConfigIssue::from));
            }
            plan.cluster = cluster
                .as_ref()
                .and_then(|c| cluster_note(c, &applied.before, &applied.after));
            // A change of the listener this request came in on waits for its confirmation
            // from the new address (lock-out protection).
            let listener_change =
                crate::listener_guard::after_change(api, &applied.before, &applied.after);
            // The one place every config change passes: the audit record of the request.
            api.audit().config_change(
                crate::audit::context::current().as_deref(),
                applied.before,
                applied.after,
                applied.base.short(),
                applied.revision.short(),
            );
            let mut body = json!({
                "ok": true,
                "data": data(&applied.revision),
                "revision": applied.revision.short(),
                "plan": plan,
            });
            // The file could not be kept as written: say so with the answer.
            if let Some(message) = &applied.rewritten {
                body["warnings"] = json!([message]);
            }
            if let Some(change) = listener_change {
                body["listener_change"] = json!(change);
            }
            Json(body).into_response()
        }
        Ok(Err(e)) if committed.is_some() => {
            // The shared revision is committed on a majority, so it takes effect cluster-wide
            // (the controller applies it to itself as soon as it can): never report it as a
            // change that did not happen, and record who made it.
            let Some(done) = committed else {
                return error_response(&e);
            };
            tracing::error!(rev = %done.rev, "a change of shared config is committed cluster-wide but could not be written here: {e}");
            if let Some(request) = crate::audit::context::current() {
                let mut hint = request.hint();
                hint.detail = Some(json!({
                    "shared_revision": done.rev.to_string(),
                    "local_write_failed": true,
                }));
                request.set_hint(hint);
            }
            api.audit().config_change(
                crate::audit::context::current().as_deref(),
                done.before,
                done.after,
                base.short(),
                base.short(),
            );
            (
                StatusCode::SERVICE_UNAVAILABLE,
                Json(json!({
                    "ok": false,
                    "error": {
                        "code": "shared_committed_local_failed",
                        "message": format!(
                            "the change is committed cluster-wide as shared revision {} but could not be written on this controller ({e}); the controller will apply it",
                            done.rev
                        ),
                        "details": [],
                    },
                    "shared_revision": done.rev.to_string(),
                })),
            )
                .into_response()
        }
        Ok(Err(MutationError::Rejected { code, message, .. })) if code == "not_controller" => {
            not_controller_response(api, &message)
        }
        Ok(Err(e)) => error_response(&e),
        Err(_) => fail(
            StatusCode::INTERNAL_SERVER_ERROR,
            "internal",
            "the change could not be carried out",
            &[],
        ),
    }
}

/// Records in the audit log that validators refused a change (hook ids and the number of
/// problems each gave; never the problems themselves, they may quote config values).
fn record_refusal(api: &ApiState, verdict: &hooks::Verdict) {
    if verdict.refusals.is_empty() {
        return;
    }
    let hooks: Vec<Value> = verdict
        .refusals
        .iter()
        .map(|r| json!({ "hook": r.hook, "problems": r.problems }))
        .collect();
    api.audit().event(
        "config.refused_by_hook",
        None,
        json!({ "hooks": hooks }),
        true,
        None,
    );
}

/// A shared revision a change committed before its local write.
struct Committed {
    rev: SharedRev,
    before: Arc<Config>,
    after: Arc<Config>,
}

/// `409 not_controller`: shared config is changed on the controller; the answer names it
/// (`controller.id`, `controller.api_url` for the dashboard, `controller.url` its cluster
/// listener).
pub(crate) fn not_controller_response(api: &ApiState, message: &str) -> Response {
    let (id, urls) = api
        .cluster()
        .map(crate::cluster::ClusterService::controller_urls)
        .unwrap_or_default();
    let (api_url, url) = urls.map_or((None, None), |(a, u)| (a, Some(u)));
    (
        StatusCode::CONFLICT,
        Json(json!({
            "ok": false,
            "error": {
                "code": "not_controller",
                "message": message,
                "details": [],
            },
            "controller": { "id": id, "api_url": api_url, "url": url },
        })),
    )
        .into_response()
}

/// What a change from `before` to `after` means for the shared config of the cluster;
/// `None` when neither side shares config.
pub(crate) fn cluster_note(
    cluster: &crate::cluster::ClusterService,
    before: &Config,
    after: &Config,
) -> Option<PlanCluster> {
    let shares = |c: &Config| {
        c.cluster
            .as_ref()
            .is_some_and(gammity_config::model::Cluster::shares_config)
    };
    if !shares(before) && !shares(after) {
        return None;
    }
    let shared = gammity_config::shared::touches_shared(before, after);
    let controller = cluster.controller().info().id;
    let not_controller = shared && cluster.controller().controller_term().is_none();
    Some(PlanCluster {
        shared,
        scope: if shared && !not_controller {
            "cluster"
        } else {
            "local"
        }
        .to_owned(),
        not_controller,
        controller,
    })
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

/// The config document as the API shows it: what the file says (values written down stay
/// visible, also when they equal the default), with Astra-style URL options expanded into
/// the fields they stand for (the shape the forms edit) and secrets redacted.
pub(crate) fn document_view(store: &gammity_config::ConfigStore) -> Value {
    let mut value = (*store.document()).clone();
    let _ = gammity_config::url_options::expand(&mut value);
    gammity_config::redact::redact(&mut value);
    value
}

/// The entry with `id` of the config list `list` in [`document_view`].
pub(crate) fn entry_view(
    store: &gammity_config::ConfigStore,
    list: &str,
    id: &str,
) -> Option<Value> {
    let mut value = (*store.document()).clone();
    let _ = gammity_config::url_options::expand(&mut value);
    let mut entry = value
        .get_mut(list)?
        .as_array_mut()?
        .iter_mut()
        .find(|e| e.get("id").and_then(Value::as_str) == Some(id))
        .map(Value::take)?;
    gammity_config::redact::redact(&mut entry);
    Some(entry)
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

/// Changes the config as JSON: `edit` gets the config document to change (as the operator
/// wrote it: explicit values kept, see [`gammity_config::document`]) and the unchanged
/// original; then secret placeholders are restored from the original and the result is parsed
/// back into the config (URL options expanded). What the edit writes stays written, also a value
/// equal to its default; what it removes is removed. Parse errors and placeholders without a
/// stored value are [`MutationError::Invalid`] with config paths.
pub(crate) fn edit_json<E>(config: &mut Draft, edit: E) -> Result<(), MutationError>
where
    E: FnOnce(&mut Value, &Value) -> Result<(), MutationError>,
{
    edit_json_renamed(config, &[], edit)
}

/// [`edit_json`] for a change in which entries got new ids: `renames` says which, so the
/// placeholders of a renamed entry are restored from the entry it was (see
/// [`redact::restore_renamed`]); without it they would have no stored counterpart.
pub(crate) fn edit_json_renamed<E>(
    config: &mut Draft,
    renames: &[IdRename],
    edit: E,
) -> Result<(), MutationError>
where
    E: FnOnce(&mut Value, &Value) -> Result<(), MutationError>,
{
    config.edit_document(renames, edit)
}

/// The renames of one entry: none when its id did not change.
pub(crate) fn renames_of(kind: IdKind, old: &str, new: &str) -> Vec<IdRename> {
    if old == new {
        return Vec::new();
    }
    vec![IdRename {
        kind,
        old: old.to_owned(),
        new: new.to_owned(),
    }]
}

/// Takes the optional `"renames"` out of a request body: `[{ "kind", "old", "new", "stream"? }]`,
/// the ids that were changed in the config the body carries (see [`redact::restore_renamed`]).
/// A malformed list is a ready `400`.
pub(crate) fn take_renames(body: &mut Value) -> Result<Vec<IdRename>, Response> {
    let Some(list) = body.as_object_mut().and_then(|m| m.remove("renames")) else {
        return Ok(Vec::new());
    };
    parse_renames(&list)
        .map_err(|message| fail(StatusCode::BAD_REQUEST, "bad_request", &message, &[]))
}

/// The renames of a JSON list; an error message for a bad entry.
pub(crate) fn parse_renames(list: &Value) -> Result<Vec<IdRename>, String> {
    let Some(list) = list.as_array() else {
        return Err("\"renames\" must be a list of { \"kind\", \"old\", \"new\" }".to_owned());
    };
    list.iter()
        .map(|r| {
            let text = |key: &str| r.get(key).and_then(Value::as_str);
            let (Some(kind), Some(old), Some(new)) = (text("kind"), text("old"), text("new"))
            else {
                return Err("every rename needs \"kind\", \"old\" and \"new\"".to_owned());
            };
            Ok(IdRename {
                kind: IdKind::parse(kind, text("stream"))?,
                old: old.to_owned(),
                new: new.to_owned(),
            })
        })
        .collect()
}

/// How an entry of a config list (adapters, multiplexes) is renamed: the entry gets its new id
/// and every reference follows ([`gammity_config::rename_id_json`]), in one change.
pub(crate) struct Renamer {
    /// The config list that holds the entries (`adapters`).
    pub(crate) list: &'static str,
    /// What an entry is called in messages and in the body (`adapter`).
    pub(crate) noun: &'static str,
    /// The kind of id.
    pub(crate) kind: gammity_config::IdKind,
    /// Error code for an unknown entry.
    pub(crate) not_found: &'static str,
    /// Error code for an id that is taken.
    pub(crate) exists: &'static str,
    /// Other config lists whose ids the new id must not clash with.
    pub(crate) shares_ids_with: &'static [&'static str],
}

impl Renamer {
    /// The new id and the optional replacement entry of a rename body
    /// `{ "id": "<new>", "<noun>": { ... } }`.
    pub(crate) fn parse(&self, body: &Value) -> Result<(String, Option<Value>), Response> {
        let Some(new) = body.get("id").and_then(Value::as_str).map(str::to_owned) else {
            return Err(fail(
                StatusCode::BAD_REQUEST,
                "bad_request",
                "a rename needs the new \"id\"",
                &[],
            ));
        };
        let replacement = match body.get(self.noun) {
            None | Some(Value::Null) => None,
            Some(v) if v.is_object() => Some(v.clone()),
            Some(_) => {
                return Err(fail(
                    StatusCode::BAD_REQUEST,
                    "bad_request",
                    &format!("\"{}\" must be a {} object", self.noun, self.noun),
                    &[],
                ));
            }
        };
        Ok((new, replacement))
    }

    /// Renames `old` to `new` in the config JSON `next`; `replacement` replaces the entry's
    /// settings in the same change (its `id` may be left out, or be the old or the new id).
    pub(crate) fn apply(
        &self,
        next: &mut Value,
        old: &str,
        new: &str,
        replacement: Option<Value>,
    ) -> Result<(), MutationError> {
        let ids_of = |value: &Value, list: &str| -> Vec<String> {
            value
                .get(list)
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
                .filter_map(|e| e.get("id").and_then(Value::as_str).map(str::to_owned))
                .collect()
        };
        let noun = self.noun;
        let position = |value: &Value| {
            ids_of(value, self.list)
                .iter()
                .position(|id| id == old)
                .ok_or_else(|| {
                    MutationError::rejected(
                        404,
                        self.not_found,
                        format!("{noun} '{old}' does not exist"),
                    )
                })
        };
        let i = position(next)?;
        if old != new {
            let taken = std::iter::once(self.list)
                .chain(self.shares_ids_with.iter().copied())
                .any(|list| ids_of(next, list).iter().any(|id| id == new));
            if taken {
                return Err(MutationError::rejected(
                    409,
                    self.exists,
                    format!(
                        "a {noun} (or an entry sharing its ids) with id '{new}' already exists"
                    ),
                ));
            }
        }
        if let Some(mut entry) = replacement {
            if let Value::Object(map) = &mut entry
                && let Some(id) = map.get("id").and_then(Value::as_str)
                && id != old
                && id != new
            {
                return Err(MutationError::rejected(
                    400,
                    "id_mismatch",
                    format!(
                        "the {noun} in the body names '{id}', neither the old ('{old}') nor the \
                         new id ('{new}')"
                    ),
                ));
            }
            if let Some(list) = next.get_mut(self.list).and_then(Value::as_array_mut) {
                list[i] = entry;
            }
        }
        if let Some(Value::Object(map)) = next
            .get_mut(self.list)
            .and_then(Value::as_array_mut)
            .map(|l| &mut l[i])
        {
            map.insert("id".to_owned(), Value::String(old.to_owned()));
        }
        // The entry still has the old id here, so its own id changes with the references.
        gammity_config::rename_id_json(next, &self.kind, old, new);
        Ok(())
    }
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
                map.shift_remove(key);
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
