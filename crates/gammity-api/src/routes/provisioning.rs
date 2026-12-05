//! Provisioning (`provisioning.sources`, docs/hooks-source-discover.md):
//!
//! - `GET /provisioning`: the sources with their state, last run, error, the counts of the
//!   pending proposal and whether this node runs the schedule.
//! - `GET /provisioning/{id}`: the pending proposal (items with `key`, `action`, `stream`,
//!   `changes`, `problems`) and the change plan of applying it; `?keys=a,b` plans a selection.
//! - `POST /provisioning/{id}/run`: ask the hook now; answers with the source's state.
//! - `POST /provisioning/{id}/apply` `{ "keys": [...] }` (all items when absent): one config
//!   change with origin `provision`, answered with the usual `{ ok, data, revision, plan }`;
//!   a refused change is the usual `422`.
//!
//! Reading is for every role that may read the config; running and applying are admin only
//! (the defaults of the role table). Nothing here shows a hook URL, an answer body or an input
//! address.

use axum::body::Bytes;
use axum::extract::{Path, Query, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::Response;
use serde::Deserialize;

use crate::ApiState;
use crate::dto::{
    ProvisioningApplyRequest, ProvisioningOverview, ProvisioningProposal, ProvisioningSourceStatus,
};
use crate::provisioning::answer::valid_key;
use crate::provisioning::run::{self, ApplyMode, SourceError};
use crate::router::{fail, ok};
use crate::routes::mutate;

/// Most keys one apply may name.
const MAX_KEYS: usize = gammity_config::model::MAX_PROVISION_CHANNELS as usize;

/// Query of `GET /provisioning/{id}`.
#[derive(Debug, Deserialize)]
pub(crate) struct ProposalQuery {
    /// Comma-separated channel keys: plan only these.
    #[serde(default)]
    keys: Option<String>,
}

fn unknown(id: &str) -> Response {
    fail(
        StatusCode::NOT_FOUND,
        "not_found",
        &format!("there is no provisioning source {id:?}"),
        &[],
    )
}

fn disabled(id: &str) -> Response {
    fail(
        StatusCode::CONFLICT,
        "source_disabled",
        &format!("provisioning source {id:?} is disabled"),
        &[],
    )
}

/// The state of source `id` of the running config.
async fn status_of(api: &ApiState, id: &str) -> Option<ProvisioningSourceStatus> {
    let config = api.config().config();
    let def = config.provisioning.sources.iter().find(|s| s.id() == id)?;
    Some(api.provisioning().status(api, def).await)
}

/// `GET /provisioning`.
pub(crate) async fn list(State(api): State<ApiState>) -> Response {
    let config = api.config().config();
    let mut sources = Vec::with_capacity(config.provisioning.sources.len());
    for def in &config.provisioning.sources {
        sources.push(api.provisioning().status(&api, def).await);
    }
    ok(
        &api,
        &ProvisioningOverview {
            schedules: run::schedules(&api),
            sources,
        },
    )
}

/// `GET /provisioning/{id}`.
pub(crate) async fn get(
    State(api): State<ApiState>,
    Path(id): Path<String>,
    Query(query): Query<ProposalQuery>,
) -> Response {
    let computed = match api.provisioning().proposal(&api, &id).await {
        Ok(c) => c,
        Err(_) => return unknown(&id),
    };
    let Some(source) = status_of(&api, &id).await else {
        return unknown(&id);
    };
    let keys = query.keys.map(|k| {
        k.split(',')
            .map(str::trim)
            .filter(|k| !k.is_empty())
            .map(str::to_owned)
            .collect::<Vec<_>>()
    });
    let plan = match run::plan(&api, &id, computed.answer.clone(), keys).await {
        Ok(plan) => plan,
        // The source is gone or disabled meanwhile, or the proposal is refused as a whole:
        // the plan of no change.
        Err(_) => match run::plan(&api, &id, None, None).await {
            Ok(plan) => plan,
            Err(response) => return response,
        },
    };
    ok(
        &api,
        &ProvisioningProposal {
            source,
            error: computed
                .error
                .clone()
                .or_else(|| computed.proposal.error.clone()),
            items: computed.proposal.items.iter().map(run::item_dto).collect(),
            plan,
        },
    )
}

/// `POST /provisioning/{id}/run`.
pub(crate) async fn run(State(api): State<ApiState>, Path(id): Path<String>) -> Response {
    match api.provisioning().run_now(&api, &id).await {
        Ok(()) => match status_of(&api, &id).await {
            Some(status) => ok(&api, &status),
            None => unknown(&id),
        },
        Err(SourceError::Unknown) => unknown(&id),
        Err(SourceError::Disabled) => disabled(&id),
    }
}

/// `POST /provisioning/{id}/apply`.
pub(crate) async fn apply(
    State(api): State<ApiState>,
    Path(id): Path<String>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let mut body = match mutate::json_body(&body) {
        Ok(v) => v,
        Err(response) => return response,
    };
    // The proposal is computed again on the config the change is made on, so a revision is
    // not needed: without one, the running revision.
    let revision = mutate::revision_of(&headers, Some(&mut body))
        .unwrap_or_else(|_| api.config().revision().as_str().to_owned());
    let request: ProvisioningApplyRequest = match serde_json::from_value(body) {
        Ok(r) => r,
        Err(e) => {
            return fail(
                StatusCode::BAD_REQUEST,
                "bad_request",
                &format!("invalid apply request: {e}"),
                &[],
            );
        }
    };
    if let Some(keys) = &request.keys {
        if keys.len() > MAX_KEYS {
            return fail(
                StatusCode::BAD_REQUEST,
                "bad_request",
                &format!("at most {MAX_KEYS} keys"),
                &[],
            );
        }
        if let Some(bad) = keys.iter().find(|k| !valid_key(k)) {
            return fail(
                StatusCode::BAD_REQUEST,
                "bad_request",
                &format!("{bad:?} is not a channel key"),
                &[],
            );
        }
    }
    let config = api.config().config();
    match run::source_of(&config, &id) {
        None => return unknown(&id),
        Some(def) if !def.enabled() => return disabled(&id),
        Some(_) => {}
    }
    run::apply_change(&api, &id, request.keys, revision, ApplyMode::Manual).await
}
