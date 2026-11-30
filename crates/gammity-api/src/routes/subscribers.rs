//! Subscriber administration (task 12.3, AD-30 to AD-32): the `/subscribers` routes.
//!
//! - `GET /subscribers` lists with `search`, `package`, `state`, `sort`
//!   (`username`, `expires_at`, `created_at`, `id`), `order` and keyset paging (`cursor`,
//!   `limit`): a cursor names a position in the sort order, so subscribers created or deleted
//!   between two pages never shift, repeat or skip the ones that stay;
//! - `POST /subscribers`, `GET`, `PUT` and `DELETE /subscribers/{id}`: CRUD. A subscriber
//!   created without credentials gets a generated username (10 characters) and password
//!   (12 characters) from an alphabet without look-alike characters; `trial: true` sets the
//!   expiry to `subscribers.trial_hours` from now unless one is given;
//! - `POST /subscribers/bulk`: one action on up to 10,000 subscribers as one store batch (all
//!   of them or none), chosen by id list or by filter;
//! - `POST /subscribers/{id}/kick` and `GET /subscribers/{id}/sessions`: running sessions;
//! - `GET /subscribers/export` and `POST /subscribers/import`: JSON Lines (administrators).
//!
//! Passwords are shown to administrators and operators and left out for every other role;
//! they never reach a log line or an audit record (records name the changed fields only).
//! The routes answer `404 subscribers_disabled` while `subscribers.enabled` is off.

#![allow(
    clippy::result_large_err,
    reason = "errors are ready HTTP responses handed straight back to axum, once per request"
)]

use std::collections::{HashMap, HashSet};
use std::net::IpAddr;
use std::str::FromStr;
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

use axum::Extension;
use axum::body::{Body, Bytes};
use axum::extract::{Path, Query, State};
use axum::http::{StatusCode, header};
use axum::response::{IntoResponse, Response};
use gammity_config::Issue;
use gammity_config::model::{Cidr, Role};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use super::mutate;
use crate::ApiState;
use crate::audit::{AuditRecord, Hint, Who};
use crate::auth::{ClientIp, Principal};
use crate::dto::{
    BulkSubscribersAction, BulkSubscribersRequest, BulkSubscribersResult, CreateSubscriberRequest,
    ErrorDetail, SessionInfo, SubscriberCounts, SubscriberDeleted, SubscriberFilter,
    SubscriberImportResult, SubscriberKicked, SubscriberList, SubscriberView,
    UpdateSubscriberRequest,
};
use crate::router::{fail, ok};
use crate::subscribers::model::{MAX_EXPIRES_AT, package_problem, username_problem};
use crate::subscribers::store::unix_now;
use crate::subscribers::{
    ListQuery, NewSubscriber, Op, SortKey, StoreError, Subscriber, SubscriberPatch,
    SubscriberState, SubscriberStore,
};

/// Most subscribers one bulk call touches.
pub const BULK_MAX: usize = 10_000;
/// Largest import body.
pub const IMPORT_MAX_BYTES: usize = 32 << 20;
/// Most subscribers one import carries.
pub const IMPORT_MAX_LINES: usize = 100_000;
/// Operations per store batch of an import: a long import yields to other API calls between
/// batches.
const IMPORT_CHUNK: usize = 5_000;
/// Line errors an import answer lists.
const IMPORT_ERRORS_SHOWN: usize = 100;
/// Default and largest page of `GET /subscribers`.
const LIST_DEFAULT: usize = 50;
const LIST_MAX: usize = 1_000;
/// Longest extension of one bulk `extend`: 100 years.
const EXTEND_MAX_DAYS: u32 = 36_500;
/// Length of a generated username and password.
const USERNAME_LEN: usize = 10;
const PASSWORD_LEN: usize = 12;
/// How often a generated username is redrawn when it is taken at the same moment.
const GENERATE_ATTEMPTS: usize = 8;
/// Ids and usernames an audit record of a bulk action names.
const AUDIT_IDS: usize = 1_000;
const AUDIT_NAMES: usize = 200;

// ---- errors ----------------------------------------------------------------------------

fn bad_request(message: &str) -> Response {
    fail(StatusCode::BAD_REQUEST, "bad_request", message, &[])
}

fn details_of(issues: &[Issue], prefix: &str) -> Vec<ErrorDetail> {
    issues
        .iter()
        .map(|i| ErrorDetail {
            path: join(prefix, &i.path),
            message: i.message.clone(),
        })
        .collect()
}

fn join(prefix: &str, path: &str) -> String {
    match (prefix.is_empty(), path.is_empty()) {
        (true, _) => path.to_owned(),
        (false, true) => prefix.to_owned(),
        (false, false) => format!("{prefix}.{path}"),
    }
}

/// `422` with the problems of a request body or a record, in the issue format of the config
/// API (`details[].path`, `details[].message`).
fn invalid(issues: &[Issue], prefix: &str) -> Response {
    fail(
        StatusCode::UNPROCESSABLE_ENTITY,
        "subscriber_invalid",
        "the request is invalid; nothing was changed",
        &details_of(issues, prefix),
    )
}

fn issue(path: &str, message: &str) -> Response {
    invalid(&[Issue::error(path, message)], "")
}

fn not_found(id: impl std::fmt::Display) -> Response {
    fail(
        StatusCode::NOT_FOUND,
        "subscriber_not_found",
        &format!("subscriber '{id}' does not exist"),
        &[],
    )
}

/// The response for a failed store call. `label` names operation `i` of a batch (a path
/// prefix) for the details.
fn failure(error: &StoreError, prefix: &str, label: &dyn Fn(usize) -> String) -> Response {
    match error {
        StoreError::Invalid(issues) => invalid(issues, prefix),
        StoreError::UsernameTaken(name) => fail(
            StatusCode::CONFLICT,
            "username_taken",
            &format!("username '{name}' is already taken"),
            &[ErrorDetail {
                path: join(prefix, "username"),
                message: format!("'{name}' is already taken"),
            }],
        ),
        StoreError::NotFound(id) => not_found(id),
        StoreError::Batch { index, error } => failure(error, &label(*index), label),
        StoreError::Io(_) | StoreError::Failed => {
            tracing::error!(%error, "subscriber store write failed");
            fail(
                StatusCode::INTERNAL_SERVER_ERROR,
                "subscriber_store_failed",
                "the subscriber store could not write; nothing was changed",
                &[],
            )
        }
        StoreError::Closed => fail(
            StatusCode::SERVICE_UNAVAILABLE,
            "subscribers_unavailable",
            "the subscriber store is closed",
            &[],
        ),
    }
}

fn single_failure(error: &StoreError) -> Response {
    failure(error, "", &|_| String::new())
}

fn internal(message: &str) -> Response {
    fail(StatusCode::INTERNAL_SERVER_ERROR, "internal", message, &[])
}

// ---- shared helpers --------------------------------------------------------------------

/// The open store, or the ready `404` while the feature is off.
fn store_of(api: &ApiState) -> Result<Arc<SubscriberStore>, Response> {
    api.auth().subscriber_access().store().ok_or_else(|| {
        fail(
            StatusCode::NOT_FOUND,
            "subscribers_disabled",
            "subscribers are not enabled: set subscribers.enabled in the configuration",
            &[],
        )
    })
}

fn parse<T: serde::de::DeserializeOwned>(body: &Bytes) -> Result<T, Response> {
    let value = mutate::json_body(body)?;
    serde_json::from_value(value).map_err(|e| bad_request(&e.to_string()))
}

/// Whether the caller may see passwords: administrators and operators.
fn redacts(principal: Option<&Principal>) -> bool {
    !principal.is_some_and(|p| matches!(p.role, Role::Admin | Role::Operator))
}

fn principal_of(extension: &Option<Extension<Principal>>) -> Option<&Principal> {
    extension.as_ref().map(|Extension(p)| p)
}

fn parse_id(id: &str) -> Option<u64> {
    id.parse().ok()
}

/// What the views of one request share.
struct ViewContext {
    now: u64,
    connections: HashMap<u64, usize>,
    redact: bool,
}

impl ViewContext {
    fn new(api: &ApiState, redact: bool) -> Self {
        Self {
            now: unix_now(),
            connections: api.auth().subscriber_access().limiter().counts(),
            redact,
        }
    }
}

fn view(s: &Subscriber, store: &SubscriberStore, cx: &ViewContext) -> SubscriberView {
    SubscriberView {
        id: s.id,
        username: s.username.clone(),
        password: (!cx.redact).then(|| s.password.clone()),
        enabled: s.enabled,
        trial: s.trial,
        expires_at: s.expires_at,
        max_connections: s.max_connections,
        allowed_ips: s.allowed_ips.iter().map(ToString::to_string).collect(),
        allowed_user_agents: s.allowed_user_agents.clone(),
        packages: s.packages.clone(),
        notes: s.notes.clone(),
        created_at: s.created_at,
        updated_at: s.updated_at,
        state: s.state(cx.now),
        active_connections: u32::try_from(cx.connections.get(&s.id).copied().unwrap_or(0))
            .unwrap_or(u32::MAX),
        last_seen: store.last_seen(s.id),
    }
}

fn counts_of(store: &SubscriberStore, now: u64) -> SubscriberCounts {
    let c = store.counts(now);
    SubscriberCounts {
        total: c.total as u64,
        active: c.active as u64,
        expired: c.expired as u64,
        disabled: c.disabled as u64,
        trial: c.trial as u64,
    }
}

/// Tells the audit record of this request what it was about (never a password).
fn audit_hint(target: Option<String>, detail: Value) {
    if let Some(request) = crate::audit::context::current() {
        request.set_hint(Hint {
            action: None,
            target,
            detail: Some(detail),
        });
    }
}

fn audit_action_hint(action: &str, target: Option<String>, detail: Value) {
    if let Some(request) = crate::audit::context::current() {
        request.set_hint(Hint {
            action: Some(action.to_owned()),
            target,
            detail: Some(detail),
        });
    }
}

/// Parses CIDR strings; the problems carry `field[i]` paths.
fn parse_cidrs(field: &str, list: &[String], issues: &mut Vec<Issue>) -> Vec<Cidr> {
    list.iter()
        .enumerate()
        .filter_map(|(i, text)| match Cidr::from_str(text.trim()) {
            Ok(cidr) => Some(cidr),
            Err(e) => {
                issues.push(Issue::error(format!("{field}[{i}]"), e));
                None
            }
        })
        .collect()
}

const ALPHABET: &[u8; 31] = b"23456789abcdefghjkmnpqrstuvwxyz";

/// `len` random characters of an alphabet without look-alikes (no `0 1 i l o`), drawn
/// without modulo bias. `None` when the system has no randomness.
fn random_string(len: usize) -> Option<String> {
    let mut out = String::with_capacity(len);
    let mut buf = [0u8; 32];
    while out.len() < len {
        getrandom::fill(&mut buf).ok()?;
        for b in buf {
            // 248 = 8 * 31: the largest multiple of the alphabet size below 256.
            if usize::from(b) < 248 && out.len() < len {
                out.push(char::from(ALPHABET[usize::from(b) % ALPHABET.len()]));
            }
        }
    }
    Some(out)
}

/// Why a create request cannot become a record.
enum BuildError {
    /// Problems of the request, with field paths.
    Invalid(Vec<Issue>),
    /// The system has no randomness for generated credentials.
    Entropy,
}

impl BuildError {
    /// The ready response; `prefix` is put before the field paths.
    fn response(self, prefix: &str) -> Response {
        match self {
            Self::Invalid(issues) => invalid(&issues, prefix),
            Self::Entropy => internal("no randomness is available to generate credentials"),
        }
    }
}

/// The record a create request describes. The flag says whether the username was generated
/// (and may be drawn again when it is taken).
fn build_new(
    req: &CreateSubscriberRequest,
    now: u64,
    trial_hours: u32,
) -> Result<(NewSubscriber, bool), BuildError> {
    let mut issues = Vec::new();
    let allowed_ips = parse_cidrs(
        "allowed_ips",
        req.allowed_ips.as_deref().unwrap_or_default(),
        &mut issues,
    );
    if !issues.is_empty() {
        return Err(BuildError::Invalid(issues));
    }
    let generated = req.username.is_none();
    let username = match &req.username {
        Some(name) => name.clone(),
        None => random_string(USERNAME_LEN).ok_or(BuildError::Entropy)?,
    };
    let password = match &req.password {
        Some(password) => password.clone(),
        None => random_string(PASSWORD_LEN).ok_or(BuildError::Entropy)?,
    };
    let trial = req.trial.unwrap_or(false);
    let expires_at = req
        .expires_at
        .or_else(|| trial.then(|| now.saturating_add(u64::from(trial_hours) * 3600)));
    let mut new = NewSubscriber::new(username, password);
    new.enabled = req.enabled.unwrap_or(true);
    new.trial = trial;
    new.expires_at = expires_at;
    new.max_connections = req.max_connections.unwrap_or(1);
    new.allowed_ips = allowed_ips;
    new.allowed_user_agents = req.allowed_user_agents.clone().unwrap_or_default();
    new.packages = req.packages.clone().unwrap_or_default();
    new.notes = req.notes.clone().unwrap_or_default();
    Ok((new, generated))
}

/// The partial change an update request describes, and the names of the fields it sets.
fn build_patch(
    req: UpdateSubscriberRequest,
) -> Result<(SubscriberPatch, Vec<&'static str>), Response> {
    let mut issues = Vec::new();
    let allowed_ips = req
        .allowed_ips
        .as_ref()
        .map(|list| parse_cidrs("allowed_ips", list, &mut issues));
    if !issues.is_empty() {
        return Err(invalid(&issues, ""));
    }
    let mut fields = Vec::new();
    let mut note = |name: &'static str, set: bool| {
        if set {
            fields.push(name);
        }
    };
    note("username", req.username.is_some());
    note("password", req.password.is_some());
    note("enabled", req.enabled.is_some());
    note("trial", req.trial.is_some());
    note("expires_at", req.expires_at.is_some());
    note("max_connections", req.max_connections.is_some());
    note("allowed_ips", allowed_ips.is_some());
    note("allowed_user_agents", req.allowed_user_agents.is_some());
    note("packages", req.packages.is_some());
    note("notes", req.notes.is_some());
    Ok((
        SubscriberPatch {
            username: req.username,
            password: req.password,
            enabled: req.enabled,
            trial: req.trial,
            expires_at: req.expires_at,
            max_connections: req.max_connections,
            allowed_ips,
            allowed_user_agents: req.allowed_user_agents,
            packages: req.packages,
            notes: req.notes,
        },
        fields,
    ))
}

// ---- list ------------------------------------------------------------------------------

/// The query of `GET /subscribers`.
#[derive(Debug, Deserialize)]
pub(crate) struct ListParams {
    search: Option<String>,
    package: Option<String>,
    state: Option<String>,
    sort: Option<String>,
    order: Option<String>,
    cursor: Option<String>,
    limit: Option<String>,
}

fn parse_state(text: &str) -> Option<SubscriberState> {
    match text {
        "active" => Some(SubscriberState::Active),
        "expired" => Some(SubscriberState::Expired),
        "disabled" => Some(SubscriberState::Disabled),
        "trial" => Some(SubscriberState::Trial),
        _ => None,
    }
}

fn parse_sort(text: &str) -> Option<SortKey> {
    match text {
        "id" => Some(SortKey::Id),
        "username" => Some(SortKey::Username),
        "expires_at" | "expiry" | "expires" => Some(SortKey::ExpiresAt),
        "created_at" | "created" => Some(SortKey::CreatedAt),
        _ => None,
    }
}

fn sort_name(sort: SortKey) -> &'static str {
    match sort {
        SortKey::Id => "id",
        SortKey::Username => "username",
        SortKey::ExpiresAt => "expires_at",
        SortKey::CreatedAt => "created_at",
    }
}

/// A position in a sort order: the sort value (a subscriber without an expiry sorts after
/// every expiry) and the id that breaks ties. Always compared within one sort key.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
enum Primary {
    Num(u64),
    Text(String),
}

fn position(s: &Subscriber, sort: SortKey) -> (Primary, u64) {
    let primary = match sort {
        SortKey::Id => Primary::Num(s.id),
        SortKey::Username => Primary::Text(s.username.clone()),
        SortKey::ExpiresAt => Primary::Num(s.expires_at.unwrap_or(u64::MAX)),
        SortKey::CreatedAt => Primary::Num(s.created_at),
    };
    (primary, s.id)
}

/// `<sort>.<a|d>.<id>.<value>`: where the last item of a page stands. Opaque to clients.
fn encode_cursor(s: &Subscriber, sort: SortKey, descending: bool) -> String {
    let (primary, id) = position(s, sort);
    let value = match primary {
        Primary::Num(n) => n.to_string(),
        Primary::Text(t) => t,
    };
    format!(
        "{}.{}.{id}.{value}",
        sort_name(sort),
        if descending { 'd' } else { 'a' }
    )
}

fn decode_cursor(text: &str, sort: SortKey, descending: bool) -> Option<(Primary, u64)> {
    let mut parts = text.splitn(4, '.');
    let (name, dir, id, value) = (parts.next()?, parts.next()?, parts.next()?, parts.next()?);
    if name != sort_name(sort) || dir != if descending { "d" } else { "a" } {
        return None;
    }
    let id = id.parse().ok()?;
    let primary = match sort {
        SortKey::Username => Primary::Text(value.to_owned()),
        _ => Primary::Num(value.parse().ok()?),
    };
    Some((primary, id))
}

/// `GET /subscribers`.
pub(crate) async fn list(
    State(api): State<ApiState>,
    principal: Option<Extension<Principal>>,
    Query(params): Query<ListParams>,
) -> Response {
    let store = match store_of(&api) {
        Ok(s) => s,
        Err(r) => return r,
    };
    let mut problems = Vec::new();
    let mut bad = |path: &str, message: &str| {
        problems.push(ErrorDetail {
            path: path.to_owned(),
            message: message.to_owned(),
        });
    };
    let state = match params.state.as_deref().filter(|s| !s.is_empty()) {
        None => None,
        Some(text) => parse_state(text).or_else(|| {
            bad("state", "must be active, expired, disabled or trial");
            None
        }),
    };
    let sort = match params.sort.as_deref().filter(|s| !s.is_empty()) {
        None => SortKey::Username,
        Some(text) => parse_sort(text).unwrap_or_else(|| {
            bad("sort", "must be username, expires_at, created_at or id");
            SortKey::Username
        }),
    };
    let descending = match params.order.as_deref().filter(|s| !s.is_empty()) {
        None | Some("asc") => false,
        Some("desc") => true,
        Some(_) => {
            bad("order", "must be asc or desc");
            false
        }
    };
    let limit = match params.limit.as_deref().filter(|s| !s.is_empty()) {
        None => LIST_DEFAULT,
        Some(text) => match text.parse::<usize>() {
            Ok(n) if (1..=LIST_MAX).contains(&n) => n,
            _ => {
                bad("limit", &format!("must be 1 to {LIST_MAX}"));
                LIST_DEFAULT
            }
        },
    };
    let cursor = match params.cursor.as_deref().filter(|s| !s.is_empty()) {
        None => None,
        Some(text) => decode_cursor(text, sort, descending).or_else(|| {
            bad(
                "cursor",
                "not a cursor of this sort and order (use the next_cursor of the previous page)",
            );
            None
        }),
    };
    if !problems.is_empty() {
        return fail(
            StatusCode::BAD_REQUEST,
            "bad_request",
            "invalid query parameters",
            &problems,
        );
    }
    let query = ListQuery {
        search: params.search.filter(|s| !s.is_empty()),
        package: params.package.filter(|s| !s.is_empty()),
        state,
        sort,
        descending,
        offset: 0,
        limit: 0,
    };
    let cx = ViewContext::new(&api, redacts(principal_of(&principal)));
    // Sorting every match is the work of a moment, but it is work: not on a runtime thread.
    let built = tokio::task::spawn_blocking(move || {
        let page = store.list(&query, cx.now);
        let items = page.items;
        let start = cursor.map_or(0, |(primary, id)| {
            items.partition_point(|s| {
                let at = position(s, sort);
                let order = (&at.0, at.1).cmp(&(&primary, id));
                if descending {
                    order.is_ge()
                } else {
                    order.is_le()
                }
            })
        });
        let end = start.saturating_add(limit).min(items.len());
        let next_cursor = (end < items.len() && end > start)
            .then(|| encode_cursor(&items[end - 1], sort, descending));
        SubscriberList {
            items: items[start..end]
                .iter()
                .map(|s| view(s, &store, &cx))
                .collect(),
            total: page.total as u64,
            counts: counts_of(&store, cx.now),
            next_cursor,
        }
    })
    .await;
    match built {
        Ok(list) => ok(&api, &list),
        Err(_) => internal("listing the subscribers failed"),
    }
}

// ---- CRUD ------------------------------------------------------------------------------

/// `POST /subscribers`.
pub(crate) async fn create(
    State(api): State<ApiState>,
    principal: Option<Extension<Principal>>,
    body: Bytes,
) -> Response {
    let store = match store_of(&api) {
        Ok(s) => s,
        Err(r) => return r,
    };
    let req = match parse::<CreateSubscriberRequest>(&body) {
        Ok(r) => r,
        Err(r) => return r,
    };
    let trial_hours = api.config().config().subscribers.trial_hours;
    let mut attempt = 0;
    let created = loop {
        let (new, generated) = match build_new(&req, unix_now(), trial_hours) {
            Ok(v) => v,
            Err(e) => return e.response(""),
        };
        match store.create(new).await {
            Ok(s) => break s,
            Err(StoreError::UsernameTaken(_)) if generated && attempt < GENERATE_ATTEMPTS => {
                attempt += 1;
            }
            Err(e) => return single_failure(&e),
        }
    };
    audit_hint(Some(created.username.clone()), json!({ "id": created.id }));
    let cx = ViewContext::new(&api, redacts(principal_of(&principal)));
    ok(&api, &view(&created, &store, &cx))
}

/// `GET /subscribers/{id}`.
pub(crate) async fn get(
    State(api): State<ApiState>,
    principal: Option<Extension<Principal>>,
    Path(id): Path<String>,
) -> Response {
    let store = match store_of(&api) {
        Ok(s) => s,
        Err(r) => return r,
    };
    let Some(subscriber) = parse_id(&id).and_then(|id| store.get(id)) else {
        return not_found(&id);
    };
    let cx = ViewContext::new(&api, redacts(principal_of(&principal)));
    ok(&api, &view(&subscriber, &store, &cx))
}

/// `PUT /subscribers/{id}`: the fields present are changed, the others stay.
pub(crate) async fn update(
    State(api): State<ApiState>,
    principal: Option<Extension<Principal>>,
    Path(id): Path<String>,
    body: Bytes,
) -> Response {
    let store = match store_of(&api) {
        Ok(s) => s,
        Err(r) => return r,
    };
    let Some(id) = parse_id(&id) else {
        return not_found(&id);
    };
    let req = match parse::<UpdateSubscriberRequest>(&body) {
        Ok(r) => r,
        Err(r) => return r,
    };
    let (patch, fields) = match build_patch(req) {
        Ok(v) => v,
        Err(r) => return r,
    };
    let cx = ViewContext::new(&api, redacts(principal_of(&principal)));
    if fields.is_empty() {
        return match store.get(id) {
            Some(s) => ok(&api, &view(&s, &store, &cx)),
            None => not_found(id),
        };
    }
    match store.update(id, patch).await {
        Ok(s) => {
            audit_hint(
                Some(s.username.clone()),
                json!({ "id": s.id, "changed": fields }),
            );
            ok(&api, &view(&s, &store, &cx))
        }
        Err(e) => single_failure(&e),
    }
}

/// `DELETE /subscribers/{id}`.
pub(crate) async fn delete(State(api): State<ApiState>, Path(id): Path<String>) -> Response {
    let store = match store_of(&api) {
        Ok(s) => s,
        Err(r) => return r,
    };
    let Some(id) = parse_id(&id) else {
        return not_found(&id);
    };
    match store.delete(id).await {
        Ok(s) => {
            audit_hint(Some(s.username.clone()), json!({ "id": s.id }));
            ok(
                &api,
                &SubscriberDeleted {
                    id: s.id,
                    username: s.username,
                },
            )
        }
        Err(e) => single_failure(&e),
    }
}

// ---- sessions --------------------------------------------------------------------------

/// `POST /subscribers/{id}/kick`: closes the subscriber's sessions (`closed_by_admin`).
pub(crate) async fn kick(State(api): State<ApiState>, Path(id): Path<String>) -> Response {
    let store = match store_of(&api) {
        Ok(s) => s,
        Err(r) => return r,
    };
    let Some(subscriber) = parse_id(&id).and_then(|id| store.get(id)) else {
        return not_found(&id);
    };
    let closed = api
        .auth()
        .subscriber_access()
        .kick_subscriber(subscriber.id);
    audit_hint(
        Some(subscriber.username.clone()),
        json!({ "id": subscriber.id, "closed": closed }),
    );
    ok(
        &api,
        &SubscriberKicked {
            closed: closed as u64,
        },
    )
}

/// `GET /subscribers/{id}/sessions`: the live sessions that hold a connection slot of the
/// subscriber.
pub(crate) async fn sessions(State(api): State<ApiState>, Path(id): Path<String>) -> Response {
    let store = match store_of(&api) {
        Ok(s) => s,
        Err(r) => return r,
    };
    let Some(subscriber) = parse_id(&id).and_then(|id| store.get(id)) else {
        return not_found(&id);
    };
    let ids: HashSet<u64> = api
        .auth()
        .subscriber_access()
        .session_ids(subscriber.id)
        .into_iter()
        .map(|s| s.get())
        .collect();
    let snapshots: Vec<_> = api
        .runtime()
        .session_registry()
        .snapshots()
        .into_iter()
        .filter(|s| ids.contains(&s.id.get()))
        .collect();
    let infos: Vec<SessionInfo> = api.hub().session_infos(&snapshots);
    ok(&api, &infos)
}

// ---- bulk ------------------------------------------------------------------------------

fn action_name(action: BulkSubscribersAction) -> &'static str {
    match action {
        BulkSubscribersAction::Create => "create",
        BulkSubscribersAction::Extend => "extend",
        BulkSubscribersAction::SetExpiry => "set_expiry",
        BulkSubscribersAction::Enable => "enable",
        BulkSubscribersAction::Disable => "disable",
        BulkSubscribersAction::AddPackage => "add_package",
        BulkSubscribersAction::RemovePackage => "remove_package",
        BulkSubscribersAction::Delete => "delete",
    }
}

/// The subscribers a bulk request selects by `ids` or `filter`.
fn select(
    store: &SubscriberStore,
    req: &BulkSubscribersRequest,
    now: u64,
) -> Result<Vec<Arc<Subscriber>>, Response> {
    match (&req.ids, &req.filter) {
        (Some(_), Some(_)) => Err(issue("ids", "give ids or filter, not both")),
        (None, None) => Err(issue("ids", "give ids or filter to select the subscribers")),
        (Some(ids), None) => {
            if ids.len() > BULK_MAX {
                return Err(too_many(ids.len()));
            }
            let mut seen = HashSet::new();
            let mut found = Vec::with_capacity(ids.len());
            let mut missing = Vec::new();
            for (i, id) in ids.iter().enumerate() {
                if !seen.insert(*id) {
                    continue;
                }
                match store.get(*id) {
                    Some(s) => found.push(s),
                    None if missing.len() < IMPORT_ERRORS_SHOWN => missing.push(ErrorDetail {
                        path: format!("ids[{i}]"),
                        message: format!("subscriber {id} does not exist"),
                    }),
                    None => {}
                }
            }
            if missing.is_empty() {
                Ok(found)
            } else {
                Err(fail(
                    StatusCode::NOT_FOUND,
                    "subscriber_not_found",
                    "some of the subscribers do not exist; nothing was changed",
                    &missing,
                ))
            }
        }
        (None, Some(filter)) => {
            let SubscriberFilter {
                search,
                package,
                state,
            } = filter.clone();
            let page = store.list(
                &ListQuery {
                    search: search.filter(|s| !s.is_empty()),
                    package: package.filter(|s| !s.is_empty()),
                    state,
                    sort: SortKey::Id,
                    descending: false,
                    offset: 0,
                    limit: 0,
                },
                now,
            );
            if page.total > BULK_MAX {
                return Err(too_many(page.total));
            }
            Ok(page.items)
        }
    }
}

fn too_many(n: usize) -> Response {
    fail(
        StatusCode::UNPROCESSABLE_ENTITY,
        "too_many_subscribers",
        &format!("{n} subscribers selected; at most {BULK_MAX} per call"),
        &[],
    )
}

/// The width of the largest number of a numbered batch of usernames.
fn digits(n: u32) -> usize {
    n.to_string().len()
}

/// One bulk action, prepared: the operations, which subscriber each is about and the
/// number of selected subscribers that needed nothing.
struct Plan {
    ops: Vec<Op>,
    ids: Vec<u64>,
    skipped: usize,
    /// Path prefix of the problems of operation `i`.
    label: Box<dyn Fn(usize) -> String + Send + Sync>,
    detail: Value,
}

fn plan_create(
    req: &BulkSubscribersRequest,
    api: &ApiState,
    store: &SubscriberStore,
) -> Result<Plan, Response> {
    if req.ids.is_some() || req.filter.is_some() {
        return Err(issue("ids", "create takes no ids or filter"));
    }
    let mut issues = Vec::new();
    let count = match req.count {
        Some(n) if (1..=BULK_MAX as u32).contains(&n) => n,
        _ => {
            issues.push(Issue::error("count", format!("required, 1 to {BULK_MAX}")));
            0
        }
    };
    let prefix = req.prefix.clone().unwrap_or_default();
    if prefix.is_empty() {
        issues.push(Issue::error("prefix", "required"));
    }
    let start = req.start.unwrap_or(1);
    let last = start.checked_add(count.saturating_sub(1));
    if last.is_none() {
        issues.push(Issue::error("start", "start plus count is too large"));
    }
    let last = last.unwrap_or(start);
    let width = digits(last);
    if issues.is_empty()
        && let Some(problem) = username_problem(&format!("{prefix}{last:0width$}"))
    {
        issues.push(Issue::error(
            "prefix",
            format!("the usernames it makes are invalid: {problem}"),
        ));
    }
    let template = req.template.clone().unwrap_or_default();
    if template.username.is_some() {
        issues.push(Issue::error(
            "template.username",
            "not allowed: the names are made from the prefix",
        ));
    }
    if !issues.is_empty() {
        return Err(invalid(&issues, ""));
    }
    let name = |n: u32| format!("{prefix}{n:0width$}");
    let taken: Vec<ErrorDetail> = (start..=last)
        .map(name)
        .filter(|name| store.by_username(name).is_some())
        .take(IMPORT_ERRORS_SHOWN)
        .map(|name| ErrorDetail {
            path: "prefix".to_owned(),
            message: format!("'{name}' is already taken"),
        })
        .collect();
    if !taken.is_empty() {
        return Err(fail(
            StatusCode::CONFLICT,
            "username_taken",
            "some of the usernames are already taken; nothing was created",
            &taken,
        ));
    }
    let trial_hours = api.config().config().subscribers.trial_hours;
    let now = unix_now();
    let mut ops = Vec::with_capacity(count as usize);
    for n in start..=last {
        let mut one = template.clone();
        one.username = Some(name(n));
        // A password in the template is shared; without one each subscriber gets its own.
        let (new, _) = build_new(&one, now, trial_hours).map_err(|e| e.response("template"))?;
        ops.push(Op::Create(new));
    }
    Ok(Plan {
        ops,
        ids: Vec::new(),
        skipped: 0,
        label: Box::new(|_| "template".to_owned()),
        detail: json!({ "prefix": prefix, "start": start, "count": count }),
    })
}

fn plan_change(req: &BulkSubscribersRequest, store: &SubscriberStore) -> Result<Plan, Response> {
    let now = unix_now();
    let action = req.action;
    // Check the parameters before the selection work.
    let mut extra = serde_json::Map::new();
    let secs = match action {
        BulkSubscribersAction::Extend => match req.days {
            Some(d) if (1..=EXTEND_MAX_DAYS).contains(&d) => {
                extra.insert("days".into(), json!(d));
                u64::from(d) * 86_400
            }
            _ => return Err(issue("days", &format!("required, 1 to {EXTEND_MAX_DAYS}"))),
        },
        _ => 0,
    };
    let new_expiry = match action {
        BulkSubscribersAction::SetExpiry => match req.expires_at {
            None => {
                return Err(issue(
                    "expires_at",
                    "required (a Unix time, or null for never)",
                ));
            }
            Some(Some(at)) if at == 0 || at > MAX_EXPIRES_AT => {
                return Err(issue(
                    "expires_at",
                    &format!("must be a Unix time in seconds between 1 and {MAX_EXPIRES_AT}"),
                ));
            }
            Some(at) => {
                extra.insert("expires_at".into(), json!(at));
                at
            }
        },
        _ => None,
    };
    let package = match action {
        BulkSubscribersAction::AddPackage | BulkSubscribersAction::RemovePackage => {
            match req.package.as_deref() {
                None => return Err(issue("package", "required")),
                Some(p) => {
                    if let Some(problem) = package_problem(p) {
                        return Err(issue("package", &problem));
                    }
                    extra.insert("package".into(), json!(p));
                    Some(p.to_owned())
                }
            }
        }
        _ => None,
    };
    let selected = select(store, req, now)?;
    let mut ops = Vec::with_capacity(selected.len());
    let mut ids = Vec::with_capacity(selected.len());
    let mut names: Vec<String> = Vec::new();
    let mut skipped = 0;
    for s in &selected {
        let op = match action {
            BulkSubscribersAction::Extend => s.expires_at.map(|at| {
                let to = at.max(now).saturating_add(secs).min(MAX_EXPIRES_AT);
                Op::Update(
                    s.id,
                    SubscriberPatch {
                        expires_at: Some(Some(to)),
                        ..SubscriberPatch::default()
                    },
                )
            }),
            BulkSubscribersAction::SetExpiry => (s.expires_at != new_expiry).then(|| {
                Op::Update(
                    s.id,
                    SubscriberPatch {
                        expires_at: Some(new_expiry),
                        ..SubscriberPatch::default()
                    },
                )
            }),
            BulkSubscribersAction::Enable | BulkSubscribersAction::Disable => {
                let on = action == BulkSubscribersAction::Enable;
                (s.enabled != on).then(|| {
                    Op::Update(
                        s.id,
                        SubscriberPatch {
                            enabled: Some(on),
                            ..SubscriberPatch::default()
                        },
                    )
                })
            }
            BulkSubscribersAction::AddPackage => {
                let name = package.as_deref().unwrap_or_default();
                (!s.packages.iter().any(|p| p == name)).then(|| {
                    let mut packages = s.packages.clone();
                    packages.push(name.to_owned());
                    Op::Update(
                        s.id,
                        SubscriberPatch {
                            packages: Some(packages),
                            ..SubscriberPatch::default()
                        },
                    )
                })
            }
            BulkSubscribersAction::RemovePackage => {
                let name = package.as_deref().unwrap_or_default();
                s.packages.iter().any(|p| p == name).then(|| {
                    Op::Update(
                        s.id,
                        SubscriberPatch {
                            packages: Some(
                                s.packages.iter().filter(|p| *p != name).cloned().collect(),
                            ),
                            ..SubscriberPatch::default()
                        },
                    )
                })
            }
            BulkSubscribersAction::Delete => Some(Op::Delete(s.id)),
            BulkSubscribersAction::Create => None,
        };
        match op {
            Some(op) => {
                ops.push(op);
                ids.push(s.id);
                if names.len() < AUDIT_NAMES {
                    names.push(s.username.clone());
                }
            }
            None => skipped += 1,
        }
    }
    let labels = ids.clone();
    extra.insert("usernames".into(), json!(names));
    Ok(Plan {
        ops,
        ids,
        skipped,
        label: Box::new(move |i| {
            labels.get(i).map_or_else(
                || "subscribers".to_owned(),
                |id| format!("subscribers[{id}]"),
            )
        }),
        detail: Value::Object(extra),
    })
}

/// `POST /subscribers/bulk`.
pub(crate) async fn bulk(
    State(api): State<ApiState>,
    principal: Option<Extension<Principal>>,
    body: Bytes,
) -> Response {
    let store = match store_of(&api) {
        Ok(s) => s,
        Err(r) => return r,
    };
    let req = match parse::<BulkSubscribersRequest>(&body) {
        Ok(r) => r,
        Err(r) => return r,
    };
    let action = req.action;
    let planned = {
        let api = api.clone();
        let store = Arc::clone(&store);
        let req = req.clone();
        tokio::task::spawn_blocking(move || {
            if req.action == BulkSubscribersAction::Create {
                plan_create(&req, &api, &store)
            } else {
                plan_change(&req, &store)
            }
        })
        .await
    };
    let plan = match planned {
        Ok(Ok(plan)) => plan,
        Ok(Err(r)) => return r,
        Err(_) => return internal("preparing the bulk action failed"),
    };
    let Plan {
        ops,
        ids,
        skipped,
        label,
        detail,
    } = plan;
    let changed = ops.len();
    let results = if ops.is_empty() {
        Vec::new()
    } else {
        match store.bulk(ops).await {
            Ok(records) => records,
            Err(e) => return failure(&e, "", &*label),
        }
    };
    let cx = ViewContext::new(&api, redacts(principal_of(&principal)));
    let (ids, items) = if action == BulkSubscribersAction::Create {
        let ids = results.iter().map(|s| s.id).collect();
        let items = results.iter().map(|s| view(s, &store, &cx)).collect();
        (ids, items)
    } else {
        (ids, Vec::new())
    };
    let target = match (action, changed) {
        (_, 1) => results.first().map(|s| s.username.clone()),
        (BulkSubscribersAction::Create, _) => detail["prefix"].as_str().map(str::to_owned),
        _ => Some(format!("{changed} subscribers")),
    };
    let mut audit = json!({
        "bulk": true,
        "count": changed,
        "skipped": skipped,
        "ids": ids.iter().take(AUDIT_IDS).collect::<Vec<_>>(),
    });
    if ids.len() > AUDIT_IDS {
        audit["ids_truncated"] = json!(true);
    }
    if let (Some(into), Some(from)) = (audit.as_object_mut(), detail.as_object()) {
        for (k, v) in from {
            into.insert(k.clone(), v.clone());
        }
    }
    audit_action_hint(
        &format!("subscriber.{}", action_name(action)),
        target,
        audit,
    );
    ok(
        &api,
        &BulkSubscribersResult {
            action,
            count: changed as u64,
            skipped: skipped as u64,
            ids,
            items,
        },
    )
}

// ---- export and import -----------------------------------------------------------------

/// One line of the export and the import: a subscriber as JSON. `id`, `created_at` and
/// `updated_at` come with an export and are ignored by an import.
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Line {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    id: Option<u64>,
    username: String,
    password: String,
    #[serde(default = "yes")]
    enabled: bool,
    #[serde(default)]
    trial: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    expires_at: Option<u64>,
    #[serde(default = "one")]
    max_connections: u32,
    #[serde(default)]
    allowed_ips: Vec<String>,
    #[serde(default)]
    allowed_user_agents: Vec<String>,
    #[serde(default)]
    packages: Vec<String>,
    #[serde(default)]
    notes: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    created_at: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    updated_at: Option<u64>,
}

fn yes() -> bool {
    true
}

fn one() -> u32 {
    1
}

impl Line {
    fn of(s: &Subscriber) -> Self {
        Self {
            id: Some(s.id),
            username: s.username.clone(),
            password: s.password.clone(),
            enabled: s.enabled,
            trial: s.trial,
            expires_at: s.expires_at,
            max_connections: s.max_connections,
            allowed_ips: s.allowed_ips.iter().map(ToString::to_string).collect(),
            allowed_user_agents: s.allowed_user_agents.clone(),
            packages: s.packages.clone(),
            notes: s.notes.clone(),
            created_at: Some(s.created_at),
            updated_at: Some(s.updated_at),
        }
    }

    /// The record and every problem of its fields (with field paths).
    fn into_new(self) -> Result<NewSubscriber, Vec<Issue>> {
        let mut issues = Vec::new();
        let allowed_ips = parse_cidrs("allowed_ips", &self.allowed_ips, &mut issues);
        let mut new = NewSubscriber::new(self.username, self.password);
        new.enabled = self.enabled;
        new.trial = self.trial;
        new.expires_at = self.expires_at;
        new.max_connections = self.max_connections;
        new.allowed_ips = allowed_ips;
        new.allowed_user_agents = self.allowed_user_agents;
        new.packages = self.packages;
        new.notes = self.notes;
        issues.extend(new.clone().into_subscriber(0, 0).issues());
        if issues.is_empty() {
            Ok(new)
        } else {
            Err(issues)
        }
    }
}

/// `GET /subscribers/export`: every subscriber as one JSON object per line, passwords
/// included (administrators only; the export is recorded in the audit log).
pub(crate) async fn export(
    State(api): State<ApiState>,
    principal: Option<Extension<Principal>>,
    client: Option<Extension<ClientIp>>,
) -> Response {
    let store = match store_of(&api) {
        Ok(s) => s,
        Err(r) => return r,
    };
    let text = tokio::task::spawn_blocking(move || {
        let page = store.list(
            &ListQuery {
                sort: SortKey::Id,
                ..ListQuery::default()
            },
            unix_now(),
        );
        let mut out = String::new();
        for s in &page.items {
            if let Ok(line) = serde_json::to_string(&Line::of(s)) {
                out.push_str(&line);
                out.push('\n');
            }
        }
        (out, page.items.len())
    })
    .await;
    let Ok((text, count)) = text else {
        return internal("exporting the subscribers failed");
    };
    // A read, but it hands out every password: leave a trace.
    let ip: Option<IpAddr> = client.and_then(|Extension(ClientIp(ip))| ip);
    let who = Who::of(principal_of(&principal), ip);
    let mut record = AuditRecord::new(&who, "subscriber.export", unix_ms());
    record.detail = Some(json!({ "count": count }));
    api.audit().record(&record);
    (
        [
            (header::CONTENT_TYPE, "application/x-ndjson"),
            (
                header::CONTENT_DISPOSITION,
                "attachment; filename=\"subscribers.jsonl\"",
            ),
            (header::CACHE_CONTROL, "no-store"),
        ],
        text,
    )
        .into_response()
}

fn unix_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| i64::try_from(d.as_millis()).unwrap_or(i64::MAX))
}

/// The query of `POST /subscribers/import`.
#[derive(Debug, Deserialize)]
pub(crate) struct ImportParams {
    mode: Option<String>,
}

/// What an import does with a username that exists already.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Mode {
    Skip,
    Replace,
}

/// The lines of an import body, checked, or the details of every bad line.
struct Parsed {
    /// `(line number, record)`, in file order.
    lines: Vec<(usize, NewSubscriber)>,
    errors: Vec<ErrorDetail>,
    error_count: usize,
}

fn parse_import(text: &str) -> Parsed {
    let mut parsed = Parsed {
        lines: Vec::new(),
        errors: Vec::new(),
        error_count: 0,
    };
    let mut first_seen: HashMap<String, usize> = HashMap::new();
    let error = |parsed: &mut Parsed, path: String, message: String| {
        parsed.error_count += 1;
        if parsed.errors.len() < IMPORT_ERRORS_SHOWN {
            parsed.errors.push(ErrorDetail { path, message });
        }
    };
    for (index, raw) in text.lines().enumerate() {
        let number = index + 1;
        if raw.trim().is_empty() {
            continue;
        }
        let line: Line = match serde_json::from_str(raw) {
            Ok(line) => line,
            Err(e) => {
                error(&mut parsed, format!("line {number}"), e.to_string());
                continue;
            }
        };
        let username = line.username.clone();
        match line.into_new() {
            Err(issues) => {
                for i in issues {
                    error(&mut parsed, format!("line {number}.{}", i.path), i.message);
                }
            }
            Ok(new) => match first_seen.get(&username) {
                Some(first) => error(
                    &mut parsed,
                    format!("line {number}.username"),
                    format!("'{username}' is already on line {first}"),
                ),
                None => {
                    first_seen.insert(username, number);
                    parsed.lines.push((number, new));
                }
            },
        }
    }
    parsed
}

fn patch_of(new: &NewSubscriber) -> SubscriberPatch {
    SubscriberPatch {
        username: None,
        password: Some(new.password.clone()),
        enabled: Some(new.enabled),
        trial: Some(new.trial),
        expires_at: Some(new.expires_at),
        max_connections: Some(new.max_connections),
        allowed_ips: Some(new.allowed_ips.clone()),
        allowed_user_agents: Some(new.allowed_user_agents.clone()),
        packages: Some(new.packages.clone()),
        notes: Some(new.notes.clone()),
    }
}

/// `POST /subscribers/import?mode=skip|replace`: a body of JSON Lines (the format of the
/// export). Every line is checked first; one bad line refuses the whole import and the
/// answer lists the bad lines. The checked lines are applied in batches of 5,000: a failure
/// part-way (a concurrent change, a write error) leaves the earlier batches in place, and
/// running the import again with `mode=skip` finishes it.
pub(crate) async fn import(
    State(api): State<ApiState>,
    Query(params): Query<ImportParams>,
    body: Body,
) -> Response {
    let store = match store_of(&api) {
        Ok(s) => s,
        Err(r) => return r,
    };
    let mode = match params.mode.as_deref() {
        None | Some("skip") => Mode::Skip,
        Some("replace") => Mode::Replace,
        Some(_) => return issue("mode", "must be skip or replace"),
    };
    let Ok(bytes) = axum::body::to_bytes(body, IMPORT_MAX_BYTES).await else {
        return fail(
            StatusCode::PAYLOAD_TOO_LARGE,
            "body_too_large",
            &format!(
                "the import is larger than {} MiB; split it",
                IMPORT_MAX_BYTES >> 20
            ),
            &[],
        );
    };
    let Ok(text) = String::from_utf8(bytes.to_vec()) else {
        return bad_request("the import is not UTF-8 text");
    };
    drop(bytes);
    let parsed = match tokio::task::spawn_blocking(move || parse_import(&text)).await {
        Ok(parsed) => parsed,
        Err(_) => return internal("reading the import failed"),
    };
    if parsed.error_count > 0 {
        let mut details = parsed.errors;
        if parsed.error_count > details.len() {
            details.push(ErrorDetail {
                path: String::new(),
                message: format!("and {} more", parsed.error_count - details.len()),
            });
        }
        return fail(
            StatusCode::UNPROCESSABLE_ENTITY,
            "import_invalid",
            &format!(
                "{} problems in the import; nothing was imported",
                parsed.error_count
            ),
            &details,
        );
    }
    if parsed.lines.len() > IMPORT_MAX_LINES {
        return fail(
            StatusCode::UNPROCESSABLE_ENTITY,
            "import_too_large",
            &format!(
                "{} subscribers in one import; at most {IMPORT_MAX_LINES}",
                parsed.lines.len()
            ),
            &[],
        );
    }
    let mut result = SubscriberImportResult {
        created: 0,
        replaced: 0,
        skipped: 0,
    };
    let mut pending: Vec<(usize, Op, bool)> = Vec::new();
    for (number, new) in parsed.lines {
        match (store.by_username(&new.username), mode) {
            (None, _) => pending.push((number, Op::Create(new), true)),
            (Some(_), Mode::Skip) => result.skipped += 1,
            (Some(existing), Mode::Replace) => {
                pending.push((number, Op::Update(existing.id, patch_of(&new)), false));
            }
        }
    }
    let total = pending.len();
    let mut done = 0;
    while !pending.is_empty() {
        let rest = pending.split_off(pending.len().min(IMPORT_CHUNK));
        let chunk = std::mem::replace(&mut pending, rest);
        let numbers: Vec<usize> = chunk.iter().map(|(n, _, _)| *n).collect();
        let created = chunk.iter().filter(|(_, _, create)| *create).count() as u64;
        let ops: Vec<Op> = chunk.into_iter().map(|(_, op, _)| op).collect();
        let len = ops.len();
        if let Err(e) = store.bulk(ops).await {
            if done > 0 {
                tracing::warn!(
                    imported = done,
                    total,
                    "a subscriber import failed part-way; the earlier batches stay"
                );
                // The guard records successful requests only; this one changed something.
                if let Some(request) = crate::audit::context::current() {
                    request.set_hint(Hint {
                        action: None,
                        target: None,
                        detail: Some(json!({
                            "partial": true,
                            "applied": done,
                            "total": total,
                            "created": result.created,
                            "replaced": result.replaced,
                        })),
                    });
                    api.audit().action(&request, None);
                }
            }
            return failure(&e, "", &|i| {
                format!("line {}", numbers.get(i).copied().unwrap_or(0))
            });
        }
        done += len;
        result.created += created;
        result.replaced += len as u64 - created;
    }
    audit_hint(
        None,
        json!({
            "mode": if mode == Mode::Replace { "replace" } else { "skip" },
            "created": result.created,
            "replaced": result.replaced,
            "skipped": result.skipped,
        }),
    );
    ok(&api, &result)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn generated_strings_use_the_unambiguous_alphabet() {
        let a = random_string(1000).unwrap();
        assert_eq!(a.len(), 1000);
        assert!(a.bytes().all(|b| ALPHABET.contains(&b)));
        assert!(!a.contains(['0', '1', 'i', 'l', 'o']));
        // Every letter of the alphabet shows up in 1000 draws.
        for letter in ALPHABET {
            assert!(a.as_bytes().contains(letter), "{}", char::from(*letter));
        }
        assert_ne!(random_string(12).unwrap(), random_string(12).unwrap());
    }

    fn sub(id: u64, name: &str, expires: Option<u64>) -> Subscriber {
        let mut s = NewSubscriber::new(name, "pw").into_subscriber(id, 100 + id);
        s.expires_at = expires;
        s
    }

    #[test]
    fn cursors_round_trip_and_belong_to_one_sort_order() {
        let s = sub(7, "alice", None);
        for (sort, desc) in [
            (SortKey::Id, false),
            (SortKey::Username, true),
            (SortKey::ExpiresAt, false),
            (SortKey::CreatedAt, true),
        ] {
            let cursor = encode_cursor(&s, sort, desc);
            assert_eq!(decode_cursor(&cursor, sort, desc), Some(position(&s, sort)));
            assert_eq!(decode_cursor(&cursor, sort, !desc), None);
        }
        let cursor = encode_cursor(&s, SortKey::Username, false);
        assert_eq!(decode_cursor(&cursor, SortKey::Id, false), None);
        // A username with a dot survives (it is the last field).
        let dotted = sub(8, "a.b.c", None);
        let cursor = encode_cursor(&dotted, SortKey::Username, false);
        assert_eq!(
            decode_cursor(&cursor, SortKey::Username, false),
            Some((Primary::Text("a.b.c".into()), 8))
        );
        assert_eq!(decode_cursor("", SortKey::Id, false), None);
        assert_eq!(decode_cursor("id.a.x.1", SortKey::Id, false), None);
    }

    #[test]
    fn no_expiry_sorts_after_every_expiry() {
        let never = position(&sub(1, "a", None), SortKey::ExpiresAt);
        let late = position(&sub(2, "b", Some(MAX_EXPIRES_AT)), SortKey::ExpiresAt);
        assert!(late < never);
        let tie_low = position(&sub(1, "a", Some(5)), SortKey::ExpiresAt);
        let tie_high = position(&sub(2, "b", Some(5)), SortKey::ExpiresAt);
        assert!(tie_low < tie_high, "ties break by id");
    }

    #[test]
    fn debug_output_hides_passwords() {
        let create = CreateSubscriberRequest {
            password: Some("hunter2-secret".into()),
            ..CreateSubscriberRequest::default()
        };
        let update = UpdateSubscriberRequest {
            password: Some("hunter2-secret".into()),
            ..UpdateSubscriberRequest::default()
        };
        assert!(!format!("{create:?}").contains("hunter2"));
        assert!(!format!("{update:?}").contains("hunter2"));
        let s = sub(1, "a", None);
        let view = SubscriberView {
            id: s.id,
            username: s.username,
            password: Some("hunter2-secret".into()),
            enabled: true,
            trial: false,
            expires_at: None,
            max_connections: 1,
            allowed_ips: Vec::new(),
            allowed_user_agents: Vec::new(),
            packages: Vec::new(),
            notes: String::new(),
            created_at: 0,
            updated_at: 0,
            state: SubscriberState::Active,
            active_connections: 0,
            last_seen: None,
        };
        assert!(!format!("{view:?}").contains("hunter2"));
    }

    #[test]
    fn an_import_line_that_is_valid_becomes_a_record_and_bad_ones_name_their_fields() {
        let parsed = parse_import(concat!(
            "{\"username\":\"a\",\"password\":\"p\",\"packages\":[\"gold\"]}\r\n",
            "\n",
            "{\"username\":\"b\",\"password\":\"p\",\"expires_at\":null,\"id\":3,\"created_at\":1}\n",
        ));
        assert_eq!(parsed.error_count, 0);
        assert_eq!(parsed.lines.len(), 2);
        assert_eq!(parsed.lines[1].0, 3, "line numbers count blank lines");
        assert_eq!(parsed.lines[0].1.max_connections, 1);
        assert!(parsed.lines[0].1.enabled);

        let parsed = parse_import("{\"username\":\"a\",\"password\":\"p\",\"expires_at\":0}");
        assert_eq!(parsed.errors[0].path, "line 1.expires_at");
    }
}
