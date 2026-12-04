//! `POST /import/{platform}`: convert another restreamer's configuration (Cesbo Astra).
//!
//! The body is the raw source configuration (JSON or a Lua script for Astra). Nothing is
//! written: the response carries the converted config and the report, and with
//! `?merge=skip|rename|replace` also the running config combined with the import. The
//! running config's secrets stay `***` in that combined config, exactly like `GET /config`;
//! `PUT /config` puts them back. The secrets of the import itself are the ones the caller
//! just sent and are returned as sent.

use std::collections::HashMap;

use axum::body::Bytes;
use axum::extract::{Path, Query, State};
use axum::http::StatusCode;
use axum::response::Response;
use gammity_config::{Config, redact};
use gammity_import::{MergeMode, Platform};

use super::mutate::{self, MAX_BODY};
use crate::ApiState;
use crate::convert;
use crate::dto::{ConfigIssue, ImportResponse};
use crate::router::{fail, ok};

pub(crate) async fn import(
    State(api): State<ApiState>,
    Path(platform): Path<String>,
    Query(query): Query<HashMap<String, String>>,
    body: Bytes,
) -> Response {
    let Ok(platform) = platform.parse::<Platform>() else {
        return fail(
            StatusCode::NOT_FOUND,
            "unknown_platform",
            &format!("cannot import from {platform:?}; supported: astra"),
            &[],
        );
    };
    let mode = match query.get("merge").map(String::as_str) {
        None | Some("") | Some("none") => None,
        Some(m) => match m.parse::<MergeMode>() {
            Ok(mode) => Some(mode),
            Err(e) => return fail(StatusCode::BAD_REQUEST, "bad_merge_mode", &e, &[]),
        },
    };
    if body.len() > MAX_BODY {
        return fail(
            StatusCode::PAYLOAD_TOO_LARGE,
            "body_too_large",
            "the request body is too large",
            &[],
        );
    }
    let result = match gammity_import::import(platform, &body) {
        Ok(result) => result,
        Err(e) => {
            return fail(
                StatusCode::BAD_REQUEST,
                "import_failed",
                &format!("not a readable {platform} configuration: {e}"),
                &[],
            );
        }
    };
    let mut report = result.report;
    let config = mutate::to_json(&result.config);
    let mut merged = None;
    let mut merge_problems = Vec::new();
    let mut merge_warnings = Vec::new();
    if let Some(mode) = mode {
        let current = api.config().config();
        // The running config as the dashboard sees it: secrets as `***`.
        let mut redacted = mutate::to_json(&current);
        convert::redact_config(&mut redacted);
        let base: Config = match serde_json::from_value::<Config>(redacted) {
            Ok(c) => c.resolved(),
            Err(e) => {
                return fail(
                    StatusCode::INTERNAL_SERVER_ERROR,
                    "merge_failed",
                    &format!("the running config could not be prepared for the merge: {e}"),
                    &[],
                );
            }
        };
        let (combined, notes) = gammity_import::merge(&base, &result.config, mode);
        report.retain(|r| !r.is_validation_warning());
        report.extend(notes);
        let combined = mutate::to_json(&combined);
        // Validate with the stored secrets put back, as `PUT /config` would.
        let mut check = combined.clone();
        let mut issues = redact::restore(&mut check, &mutate::to_json(&current), "");
        if issues.is_empty() {
            match gammity_config::load_value(&check) {
                Ok(loaded) => issues = loaded.warnings,
                Err(e) => issues = e.issues(),
            }
        }
        for issue in issues {
            let item = ConfigIssue {
                path: issue.path.clone(),
                message: issue.message.clone(),
                line: None,
                column: None,
            };
            if issue.is_error() {
                merge_problems.push(item);
            } else {
                merge_warnings.push(item);
            }
        }
        merged = Some(combined);
    }
    ok(
        &api,
        &ImportResponse {
            platform: platform.as_str().to_owned(),
            config,
            report,
            merged,
            merge_problems,
            merge_warnings,
        },
    )
}
