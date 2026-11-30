//! `GET /audit`: the audit log, newest first, one page at a time. Administrators only (the
//! records name users and client addresses; see [`crate::auth::roles`]).
//!
//! Filters: `from` and `to` (RFC 3339, or a date: a date `from` is the start of that day, a
//! date `to` includes that day), `actor` and `action` (comma separated lists; an action also
//! matches by its first part, `stream` for `stream.update`), `target` (contains, ignoring
//! case), `limit` (1 to 1000, default 100) and `cursor` (the `next_cursor` of the previous
//! page).

use axum::extract::{Query, State};
use axum::http::StatusCode;
use axum::response::Response;

use super::stats::{Bad, Params, list, moment};
use crate::ApiState;
use crate::audit::record::AuditRecords;
use crate::audit::store::{Cursor, Filter};
use crate::router::{fail, ok};

/// Default and largest page.
const DEFAULT_LIMIT: usize = 100;
const MAX_LIMIT: usize = 1000;

/// What the request asks for.
fn filter_of(params: &Params) -> Result<Filter, Bad> {
    let from_ms = match params.get("from").filter(|v| !v.is_empty()) {
        Some(v) => Some(moment(v, false, "from")?),
        None => None,
    };
    let to_ms = match params.get("to").filter(|v| !v.is_empty()) {
        Some(v) => Some(moment(v, true, "to")?),
        None => None,
    };
    if let (Some(from), Some(to)) = (from_ms, to_ms)
        && from >= to
    {
        return Err(Bad("'from' must be before 'to'".to_owned()));
    }
    Ok(Filter {
        from_ms,
        to_ms,
        actors: list(params, "actor"),
        actions: list(params, "action"),
        target: params
            .get("target")
            .map(|t| t.trim().to_owned())
            .filter(|t| !t.is_empty()),
    })
}

/// `GET /audit`.
pub(crate) async fn get(State(api): State<ApiState>, Query(params): Query<Params>) -> Response {
    let filter = match filter_of(&params) {
        Ok(f) => f,
        Err(bad) => return bad.into_response(),
    };
    let limit = match params.get("limit").filter(|v| !v.is_empty()) {
        None => DEFAULT_LIMIT,
        Some(v) => match v.parse::<usize>() {
            Ok(n) if (1..=MAX_LIMIT).contains(&n) => n,
            _ => {
                return Bad(format!("'limit' must be a number from 1 to {MAX_LIMIT}"))
                    .into_response();
            }
        },
    };
    let after = match params.get("cursor").filter(|v| !v.is_empty()) {
        None => None,
        Some(v) => match Cursor::decode(v) {
            Some(c) => Some(c),
            None => return Bad("'cursor' is not a cursor of this API".to_owned()).into_response(),
        },
    };
    match api.audit().read(filter, after, limit).await {
        Ok((records, next)) => ok(
            &api,
            &AuditRecords {
                records,
                next_cursor: next.map(Cursor::encode),
                status: api.audit().status(),
            },
        ),
        Err(e) => {
            tracing::warn!("cannot read the audit log: {e}");
            fail(
                StatusCode::INTERNAL_SERVER_ERROR,
                "audit_unavailable",
                "the audit log cannot be read",
                &[],
            )
        }
    }
}
