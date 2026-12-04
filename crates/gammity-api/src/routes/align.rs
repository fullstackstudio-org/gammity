//! Cluster alignment, the routes of one stream and the retarget requests (see
//! `docs/alignment.md`): `GET /streams/{id}/align`, `POST /streams/{id}/align/retarget` and
//! `POST /cluster/align/retarget`.
//!
//! A retarget request is for operators and admins and is audited like any other mutation. It
//! is queued at the decider of this node, or forwarded to the controller (`409 no_decider`
//! when there is none) and carried out at the decider's next step.

use axum::Extension;
use axum::body::Bytes;
use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::response::Response;

use crate::ApiState;
use crate::auth::Principal;
use crate::cluster::align::decider::Request;
use crate::cluster::align::runtime::RetargetError;
use crate::dto::{AlignRetargetAction, AlignRetargetRequest, AlignRetargetResult};
use crate::router::{fail, ok};

/// `GET /streams/{id}/align`: this server's view of the stream and its set. `404` for a
/// stream without `align` or not running here.
pub(crate) async fn stream(State(api): State<ApiState>, Path(id): Path<String>) -> Response {
    match api.hub().align().and_then(|a| a.stream_set(&id)) {
        Some(view) => ok(&api, &view),
        None => fail(
            StatusCode::NOT_FOUND,
            "not_found",
            &format!("stream {id:?} has no alignment on this server"),
            &[],
        ),
    }
}

/// `POST /streams/{id}/align/retarget`, body `{ "action": "tighten" | "fit" }`.
pub(crate) async fn retarget_stream(
    State(api): State<ApiState>,
    Path(id): Path<String>,
    principal: Option<Extension<Principal>>,
    body: Bytes,
) -> Response {
    let request = match parse(&body) {
        Ok(r) => r,
        Err(message) => return invalid(&message),
    };
    retarget(&api, &[id], request.action, actor(principal.as_ref())).await
}

/// `POST /cluster/align/retarget`, body `{ "ids": [...], "action": "tighten" | "fit" }`.
pub(crate) async fn retarget_cluster(
    State(api): State<ApiState>,
    principal: Option<Extension<Principal>>,
    body: Bytes,
) -> Response {
    let request = match parse(&body) {
        Ok(r) => r,
        Err(message) => return invalid(&message),
    };
    if request.ids.is_empty() {
        return invalid("ids is empty");
    }
    retarget(
        &api,
        &request.ids,
        request.action,
        actor(principal.as_ref()),
    )
    .await
}

fn parse(body: &[u8]) -> Result<AlignRetargetRequest, String> {
    serde_json::from_slice(body).map_err(|e| format!("invalid body: {e}"))
}

fn invalid(message: &str) -> Response {
    fail(StatusCode::BAD_REQUEST, "invalid", message, &[])
}

/// Who asked, for the log and the event.
fn actor(principal: Option<&Extension<Principal>>) -> &str {
    principal
        .and_then(|Extension(p)| p.user.as_deref())
        .unwrap_or("api")
}

/// Resolves `ids` (stream ids of this server, else align keys of its table) to keys.
fn keys_of(api: &ApiState, ids: &[String]) -> Result<Vec<String>, Vec<String>> {
    let local = api.hub().align().map(|a| a.keys()).unwrap_or_default();
    let known: Vec<String> = api
        .cluster()
        .map(|c| c.align().sets().into_iter().map(|p| p.key).collect())
        .unwrap_or_default();
    let mut keys: Vec<String> = Vec::new();
    let mut unknown = Vec::new();
    for id in ids {
        let key = local
            .iter()
            .find(|(stream, _)| stream == id)
            .map(|(_, key)| key.clone())
            .or_else(|| known.contains(id).then(|| id.clone()));
        match key {
            Some(k) if !keys.contains(&k) => keys.push(k),
            Some(_) => {}
            None => unknown.push(id.clone()),
        }
    }
    if unknown.is_empty() {
        Ok(keys)
    } else {
        Err(unknown)
    }
}

async fn retarget(
    api: &ApiState,
    ids: &[String],
    action: AlignRetargetAction,
    actor: &str,
) -> Response {
    let Some(cluster) = api.cluster() else {
        return no_decider("this server is not in a cluster");
    };
    let keys = match keys_of(api, ids) {
        Ok(k) => k,
        Err(unknown) => {
            return fail(
                StatusCode::NOT_FOUND,
                "not_found",
                &format!("no aligned stream or align key {}", unknown.join(", ")),
                &[],
            );
        }
    };
    if let Some(audited) = crate::audit::context::current() {
        audited.set_hint(crate::audit::Hint {
            action: None,
            target: Some(keys.join(",")),
            detail: Some(serde_json::json!({ "action": action, "keys": keys })),
        });
    }
    let request = match action {
        AlignRetargetAction::Tighten => Request::Tighten,
        AlignRetargetAction::Fit => Request::Fit,
    };
    match cluster
        .align()
        .retarget(cluster, &keys, request, actor)
        .await
    {
        Ok(()) => ok(api, &AlignRetargetResult { keys, action }),
        Err(RetargetError::NoDecider) => {
            no_decider("the cluster has no controller that runs the alignment decider")
        }
        Err(RetargetError::Failed(why)) => fail(
            StatusCode::BAD_GATEWAY,
            "unreachable",
            &format!("the controller did not take the request: {why}"),
            &[],
        ),
    }
}

fn no_decider(message: &str) -> Response {
    fail(StatusCode::CONFLICT, "no_decider", message, &[])
}
