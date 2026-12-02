//! Bulk actions: one action on many entities in one request.
//!
//! `POST /bulk/{entity}` with `{ "action": ..., "ids": [...] }` where `entity` is `streams`,
//! `multiplexes`, `adapters`, `users` or `sessions`.
//!
//! - Config actions (`enable`, `disable`, `delete`, `set_tags`, ...) are ONE config change: the
//!   revision (`If-Match` or `"revision"`) is required, the whole change is validated and
//!   either applied or refused (an unknown id, a reference that would break, the last admin),
//!   and the answer is the usual `{ ok, data, revision, plan }`. `POST /bulk/{entity}/plan` is
//!   the dry run: the same change on a copy, answered with its [`crate::dto::ChangePlan`].
//! - `edit` (streams) applies a list of operations to every id in the same one change, see
//!   [`super::bulk_edit`].
//! - Session actions (`disconnect`) are runtime-only: every id gets its own result, so a
//!   session that has ended meanwhile is one failed item, not a failed request.
//!
//! Roles: the route needs an operator (see `auth::roles`); the actions that edit the config
//! beyond turning streams and multiplexes on or off need an admin, which is checked here
//! because it depends on the action.

#![allow(
    clippy::result_large_err,
    reason = "errors are ready HTTP responses handed straight back to axum, once per request"
)]

use std::collections::HashSet;
use std::sync::{Arc, Mutex};

use axum::Extension;
use axum::body::Bytes;
use axum::extract::{Path, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use gammity_config::MutationError;
use gammity_core::session::REASON_ADMIN;

use super::mutate::{self, Mode};
use super::users::keeps_an_admin;
use super::{bulk_edit, bulk_fallback};
use crate::ApiState;
use crate::auth::Principal;
use crate::auth::roles::{self, Level};
use crate::dto::{ApiError, BulkItemResult, BulkRequest, BulkSessionsResult, BulkSkip, BulkWrite};
use crate::router::{fail, ok};

/// What a bulk request is about.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Entity {
    Streams,
    Multiplexes,
    Adapters,
    Users,
    Sessions,
}

impl Entity {
    fn parse(name: &str) -> Option<Self> {
        Some(match name {
            "streams" => Self::Streams,
            "multiplexes" => Self::Multiplexes,
            "adapters" => Self::Adapters,
            "users" => Self::Users,
            "sessions" => Self::Sessions,
            _ => return None,
        })
    }

    /// Singular, for messages and error codes.
    fn noun(self) -> &'static str {
        match self {
            Self::Streams => "stream",
            Self::Multiplexes => "multiplex",
            Self::Adapters => "adapter",
            Self::Users => "user",
            Self::Sessions => "session",
        }
    }
}

/// The role an action of an entity needs, or `None` for an unknown action.
fn level_of(entity: Entity, action: &str) -> Option<Level> {
    let enable_disable = matches!(action, "enable" | "disable");
    match entity {
        // Like the per-entity routes: turning on and off is a stream action for operators.
        Entity::Streams | Entity::Multiplexes if enable_disable => Some(Level::Operate),
        Entity::Streams
            if matches!(
                action,
                "delete"
                    | "set_tags"
                    | "add_tags"
                    | "remove_tags"
                    | "set_category"
                    | "edit"
                    | "set_fallback"
            ) =>
        {
            Some(Level::Admin)
        }
        Entity::Multiplexes | Entity::Adapters | Entity::Users
            if enable_disable || action == "delete" =>
        {
            Some(Level::Admin)
        }
        Entity::Sessions if action == "disconnect" => Some(Level::Operate),
        _ => None,
    }
}

fn bad_request(message: &str) -> Response {
    fail(StatusCode::BAD_REQUEST, "bad_request", message, &[])
}

/// The ids once each, in the order given; none or an empty one is a ready `400`.
fn distinct(ids: Vec<String>) -> Result<Vec<String>, Response> {
    if ids.is_empty() {
        return Err(bad_request("ids must not be empty"));
    }
    let mut seen = HashSet::new();
    let mut out = Vec::with_capacity(ids.len());
    for id in ids {
        if id.is_empty() {
            return Err(bad_request("ids must not contain an empty id"));
        }
        if seen.insert(id.clone()) {
            out.push(id);
        }
    }
    Ok(out)
}

/// Refuses the change (404) when one of `ids` is not among `existing`.
fn all_exist<'a>(
    entity: Entity,
    ids: &[String],
    existing: impl Iterator<Item = &'a str>,
) -> Result<(), MutationError> {
    let have: HashSet<&str> = existing.collect();
    let missing: Vec<String> = ids
        .iter()
        .filter(|id| !have.contains(id.as_str()))
        .map(|id| format!("'{id}'"))
        .collect();
    if missing.is_empty() {
        return Ok(());
    }
    let noun = entity.noun();
    let list = missing.join(", ");
    let message = if missing.len() == 1 {
        format!("{noun} {list} does not exist; nothing was changed")
    } else {
        format!("{noun}s {list} do not exist; nothing was changed")
    };
    Err(MutationError::rejected(
        404,
        &format!("{noun}_not_found"),
        message,
    ))
}

/// The tags of a request: trimmed, no empty ones, each once.
fn clean_tags(tags: &[String]) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for tag in tags {
        let tag = tag.trim();
        if !tag.is_empty() && !out.iter().any(|t| t == tag) {
            out.push(tag.to_owned());
        }
    }
    out
}

/// `POST /bulk/{entity}`.
pub(crate) async fn run(
    State(api): State<ApiState>,
    Path(entity): Path<String>,
    principal: Option<Extension<Principal>>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    handle(&api, &entity, principal, &headers, &body, false).await
}

/// `POST /bulk/{entity}/plan`: the dry run of [`run`].
pub(crate) async fn plan(
    State(api): State<ApiState>,
    Path(entity): Path<String>,
    principal: Option<Extension<Principal>>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    handle(&api, &entity, principal, &headers, &body, true).await
}

async fn handle(
    api: &ApiState,
    entity: &str,
    principal: Option<Extension<Principal>>,
    headers: &HeaderMap,
    body: &Bytes,
    dry_run: bool,
) -> Response {
    let Some(entity) = Entity::parse(entity) else {
        return fail(
            StatusCode::NOT_FOUND,
            "not_found",
            &format!(
                "there are no bulk actions on '{entity}'; use streams, multiplexes, adapters, \
                 users or sessions"
            ),
            &[],
        );
    };
    let mut value = match mutate::json_body(body) {
        Ok(v) => v,
        Err(r) => return r,
    };
    let mode = if entity == Entity::Sessions {
        None
    } else {
        match Mode::of(dry_run, headers, Some(&mut value)) {
            Ok(m) => Some(m),
            Err(r) => return r,
        }
    };
    let request: BulkRequest = match serde_json::from_value(value) {
        Ok(r) => r,
        Err(e) => return bad_request(&e.to_string()),
    };
    let Some(level) = level_of(entity, &request.action) else {
        return bad_request(&format!(
            "unknown action '{}' for {}s",
            request.action,
            entity.noun()
        ));
    };
    let allowed = principal
        .as_ref()
        .is_some_and(|Extension(p)| roles::permits(p.role, level));
    if !allowed {
        return fail(
            StatusCode::FORBIDDEN,
            "forbidden_role",
            "your role does not allow this",
            &[],
        );
    }
    let edit = if request.action == "edit" {
        match bulk_edit::prepare(&request.operations, request.on_missing) {
            Ok(edit) => Some(edit),
            Err(r) => return r,
        }
    } else if request.operations.is_empty() {
        None
    } else {
        return bad_request("\"operations\" belong to the action edit");
    };
    let fallback = if request.action == "set_fallback" {
        match bulk_fallback::prepare(api, request.fallback.as_ref()).await {
            Ok(f) => Some(f),
            Err(r) => return r,
        }
    } else if request.fallback.is_some() {
        return bad_request("\"fallback\" belongs to the action set_fallback");
    } else {
        None
    };
    let ids = match distinct(request.ids.clone()) {
        Ok(ids) => ids,
        Err(r) => return r,
    };
    // A stream derived by the gammity link is not in the config file: 409, not "not found".
    if entity == Entity::Streams
        && let Some(r) = ids
            .iter()
            .find_map(|id| super::streams::derived_conflict(api, id))
    {
        return r;
    }
    // The audit record of this request: one record for the whole action, naming every id.
    if !dry_run && let Some(audited) = crate::audit::context::current() {
        let action = if entity == Entity::Sessions {
            "session.close".to_owned()
        } else {
            format!("{}.{}", entity.noun(), request.action)
        };
        audited.set_hint(crate::audit::Hint {
            action: Some(action),
            target: Some(audit_target(&ids)),
            detail: Some(serde_json::json!({ "bulk": true, "count": ids.len(), "ids": ids })),
        });
    }
    let Some(mode) = mode else {
        if dry_run {
            return bad_request("closing sessions changes no config, so there is no plan");
        }
        return disconnect(api, &request.action, &ids);
    };
    let action = request.action.clone();
    let reply_ids = ids.clone();
    let count = ids.len();
    let skipped: Arc<Mutex<Vec<BulkSkip>>> = Arc::default();
    let (apply_skipped, reply_skipped) = (Arc::clone(&skipped), Arc::clone(&skipped));
    let response = mutate::execute(
        api,
        mode,
        move |config| {
            apply(
                config,
                entity,
                &request,
                &ids,
                edit.as_ref(),
                fallback.as_ref(),
                &apply_skipped,
            )
        },
        move |revision| BulkWrite {
            action,
            ids: reply_ids,
            count,
            revision: revision.short().to_owned(),
            skipped: take(&reply_skipped),
        },
    )
    .await;
    if dry_run {
        return with_skipped(response, &take(&skipped)).await;
    }
    response
}

fn take(skipped: &Mutex<Vec<BulkSkip>>) -> Vec<BulkSkip> {
    skipped
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .clone()
}

/// A plan answer with the operations of an `edit` that did nothing for a stream added to the
/// plan (`data.skipped`); anything else is returned as it is.
async fn with_skipped(response: Response, skipped: &[BulkSkip]) -> Response {
    if skipped.is_empty() || response.status() != StatusCode::OK {
        return response;
    }
    let (mut parts, body) = response.into_parts();
    let Ok(bytes) = axum::body::to_bytes(body, usize::MAX).await else {
        return fail(
            StatusCode::INTERNAL_SERVER_ERROR,
            "internal",
            "the plan could not be read",
            &[],
        );
    };
    let mut value: serde_json::Value = serde_json::from_slice(&bytes).unwrap_or_default();
    if let Some(data) = value
        .get_mut("data")
        .and_then(serde_json::Value::as_object_mut)
    {
        data.insert(
            "skipped".to_owned(),
            serde_json::to_value(skipped).unwrap_or_default(),
        );
    }
    parts.headers.remove(axum::http::header::CONTENT_LENGTH);
    (parts, axum::Json(value)).into_response()
}

/// Makes the change of `request` on `config`.
fn apply(
    config: &mut gammity_config::Draft,
    entity: Entity,
    request: &BulkRequest,
    ids: &[String],
    edit: Option<&bulk_edit::Edit>,
    fallback: Option<&bulk_fallback::Prepared>,
    skipped: &Mutex<Vec<BulkSkip>>,
) -> Result<(), MutationError> {
    let wanted: HashSet<&str> = ids.iter().map(String::as_str).collect();
    let action = request.action.as_str();
    let enabled = action == "enable";
    match entity {
        Entity::Streams => {
            all_exist(entity, ids, config.streams.iter().map(|s| s.id.as_str()))?;
            if let Some(edit) = edit {
                return bulk_edit::apply(config, ids, edit, skipped);
            }
            if let Some(fallback) = fallback {
                return bulk_fallback::apply(config, ids, fallback, skipped);
            }
            if action == "delete" {
                config.streams.retain(|s| !wanted.contains(s.id.as_str()));
                return Ok(());
            }
            let tags = clean_tags(&request.tags);
            let category = request
                .category
                .as_deref()
                .map(str::trim)
                .filter(|c| !c.is_empty())
                .map(str::to_owned);
            for stream in config
                .streams
                .iter_mut()
                .filter(|s| wanted.contains(s.id.as_str()))
            {
                match action {
                    "enable" | "disable" => stream.enabled = enabled,
                    "set_tags" => stream.tags.clone_from(&tags),
                    "add_tags" => {
                        for tag in &tags {
                            if !stream.tags.contains(tag) {
                                stream.tags.push(tag.clone());
                            }
                        }
                    }
                    "remove_tags" => stream.tags.retain(|t| !tags.contains(t)),
                    _ => stream.category.clone_from(&category),
                }
            }
        }
        Entity::Multiplexes => {
            all_exist(
                entity,
                ids,
                config.multiplexes.iter().map(|m| m.id.as_str()),
            )?;
            if action == "delete" {
                config
                    .multiplexes
                    .retain(|m| !wanted.contains(m.id.as_str()));
            } else {
                for mux in config
                    .multiplexes
                    .iter_mut()
                    .filter(|m| wanted.contains(m.id.as_str()))
                {
                    mux.enabled = enabled;
                }
            }
        }
        Entity::Adapters => {
            all_exist(entity, ids, config.adapters.iter().map(|a| a.id.as_str()))?;
            if action == "delete" {
                config.adapters.retain(|a| !wanted.contains(a.id.as_str()));
            } else {
                for adapter in config
                    .adapters
                    .iter_mut()
                    .filter(|a| wanted.contains(a.id.as_str()))
                {
                    adapter.enabled = enabled;
                }
            }
        }
        Entity::Users => {
            all_exist(entity, ids, config.users.iter().map(|u| u.name.as_str()))?;
            if action == "delete" {
                config.users.retain(|u| !wanted.contains(u.name.as_str()));
            } else {
                for user in config
                    .users
                    .iter_mut()
                    .filter(|u| wanted.contains(u.name.as_str()))
                {
                    user.enabled = enabled;
                }
            }
            keeps_an_admin(config)?;
        }
        Entity::Sessions => {}
    }
    Ok(())
}

/// The ids of a bulk action as the target of its audit record: all of them, up to a length.
fn audit_target(ids: &[String]) -> String {
    let all = ids.join(",");
    if all.len() <= 200 {
        return all;
    }
    let cut = (0..=200)
        .rev()
        .find(|i| all.is_char_boundary(*i))
        .unwrap_or(0);
    format!("{}...", &all[..cut])
}

/// Closes the sessions; every id has its own result.
fn disconnect(api: &ApiState, action: &str, ids: &[String]) -> Response {
    let registry = api.runtime().session_registry();
    let live = registry.snapshots();
    let mut results = Vec::with_capacity(ids.len());
    for id in ids {
        let found = id
            .parse::<u64>()
            .ok()
            .and_then(|n| live.iter().find(|s| s.id.get() == n));
        results.push(match found {
            Some(session) => {
                registry.close(session.id, REASON_ADMIN);
                BulkItemResult {
                    id: id.clone(),
                    ok: true,
                    error: None,
                }
            }
            None => BulkItemResult {
                id: id.clone(),
                ok: false,
                error: Some(ApiError {
                    code: "session_not_found".to_owned(),
                    message: format!("session '{id}' does not exist (any more)"),
                    details: Vec::new(),
                }),
            },
        });
    }
    let done = results.iter().filter(|r| r.ok).count();
    let failed = results.len() - done;
    ok(
        api,
        &BulkSessionsResult {
            action: action.to_owned(),
            results,
            done,
            failed,
        },
    )
}
