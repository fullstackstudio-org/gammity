//! The config versions (AD-42): `GET /config/history` (the versions), `GET
//! /config/history/{rev}` (one version, secrets redacted unless `?secrets=1`), `GET
//! /config/history/{rev}/diff?against=current|{rev}` (what differs), `POST
//! /config/history/{rev}/plan` (the change plan of a restore) and `POST
//! /config/history/{rev}/restore` (restore it; `If-Match` as for every config change).
//!
//! Everything here is for administrators (see [`crate::auth::roles`]): a version holds the
//! secrets of the config file exactly as the file does.
//!
//! A restore is not a file copy. The version is loaded and validated like any config, and the
//! running config is replaced through the one path every change takes
//! ([`gammity_config::ConfigStore::apply_mutation_as`]): checked against `If-Match`, hot
//! applied with a change plan, audited (`config.restore`, with the revision it restores) and
//! saved as a new version. Credentials are not rolled back: existing users keep their current
//! `password_hash`, `must_change_password` and `totp`, a restored user that no longer exists
//! must change its password at the next login (see `restoring`). A version that no longer
//! validates (an older schema) can be viewed and compared as JSON; restoring it answers with
//! the validation problems.

#![allow(
    clippy::result_large_err,
    reason = "errors are ready HTTP responses handed straight back to axum, once per request"
)]

use axum::extract::{Path, Query, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::Response;
use gammity_config::model::Config;
use gammity_config::{
    ConfigHistory, ConfigProblem, Draft, MutationError, Version, VersionSource, load_str, parse_str,
};
use serde_json::{Value, json};

use super::mutate;
use super::stats::Params;
use crate::ApiState;
use crate::audit::{Hint, record::AuditChange};
use crate::dto::{
    ConfigIssue, ConfigVersion, ConfigVersionContent, ConfigVersionDiff, ConfigVersionSide,
    ConfigVersionSummary, ConfigVersions, WriteResult,
};
use crate::router::{fail, ok};
use crate::session_stats::record::rfc3339_ms;

/// A version as the API shows it.
fn view(v: &Version, current: bool) -> ConfigVersion {
    ConfigVersion {
        time: rfc3339_ms(i64::try_from(v.time).unwrap_or(i64::MAX)),
        revision: v.revision.clone(),
        source: v.source.as_str().to_owned(),
        actor: v.actor.clone(),
        summary: v.summary.map(|s| ConfigVersionSummary {
            streams: s.streams,
            multiplexes: s.multiplexes,
            adapters: s.adapters,
            sections: s.sections,
        }),
        shared: v.shared.clone(),
        current,
    }
}

/// What the files of the history say, read on the blocking pool.
async fn history_task<T, F>(history: ConfigHistory, task: F) -> Result<T, Response>
where
    T: Send + 'static,
    F: FnOnce(&ConfigHistory) -> std::io::Result<T> + Send + 'static,
{
    match tokio::task::spawn_blocking(move || task(&history)).await {
        Ok(Ok(value)) => Ok(value),
        Ok(Err(e)) => {
            tracing::warn!("cannot read the config versions: {e}");
            Err(fail(
                StatusCode::INTERNAL_SERVER_ERROR,
                "history_unavailable",
                "the config versions cannot be read",
                &[],
            ))
        }
        Err(_) => Err(fail(
            StatusCode::INTERNAL_SERVER_ERROR,
            "internal",
            "the config versions could not be read",
            &[],
        )),
    }
}

/// A version of the history with its file.
struct Stored {
    version: Version,
    bytes: Vec<u8>,
}

fn not_found(rev: &str) -> Response {
    fail(
        StatusCode::NOT_FOUND,
        "version_not_found",
        &format!("there is no saved config version '{rev}'"),
        &[],
    )
}

/// The newest version with revision `rev` and its bytes.
async fn stored(api: &ApiState, rev: &str) -> Result<Stored, Response> {
    let key = rev.to_owned();
    let found = history_task(api.config().history(), move |h| {
        let Some(version) = h.find(&key)? else {
            return Ok(None);
        };
        let bytes = h.read(&version)?;
        Ok(Some(Stored { version, bytes }))
    })
    .await?;
    found.ok_or_else(|| not_found(rev))
}

/// What a version's bytes are: the config as JSON (canonical when it loads, as in the file
/// otherwise) and, when it loads and validates, the config itself.
struct Analysis {
    value: Value,
    /// The config of the version and its document (as written in the version).
    config: Result<(Config, Value), Vec<ConfigProblem>>,
}

fn analyse(bytes: &[u8]) -> Analysis {
    let text = match String::from_utf8(bytes.to_vec()) {
        Ok(text) => text,
        Err(e) => {
            return Analysis {
                value: Value::Null,
                config: Err(vec![ConfigProblem {
                    path: String::new(),
                    message: format!("the version is not valid UTF-8: {e}"),
                    line: None,
                    column: None,
                }]),
            };
        }
    };
    match load_str(&text) {
        Ok(loaded) => Analysis {
            value: mutate::to_json(&loaded.config),
            config: serde_json::from_str::<Value>(&text)
                .map(|document| (loaded.config, document))
                .map_err(|e| {
                    vec![ConfigProblem {
                        path: String::new(),
                        message: e.to_string(),
                        line: None,
                        column: None,
                    }]
                }),
        },
        Err(e) => Analysis {
            // Shown as canonical JSON when it still parses (it only fails validation), as it
            // is in the file when it does not (an older schema).
            value: parse_str(&text).map_or_else(
                |_| serde_json::from_str(&text).unwrap_or(Value::Null),
                |c| mutate::to_json(&c),
            ),
            config: Err(mutate::problems_of(&e)),
        },
    }
}

/// `GET /config/history`.
pub(crate) async fn list(State(api): State<ApiState>) -> Response {
    let versions = match history_task(api.config().history(), ConfigHistory::list).await {
        Ok(v) => v,
        Err(r) => return r,
    };
    let current = api.config().revision();
    let mut marked = false;
    let views = versions
        .iter()
        .map(|v| {
            // The newest version with the running revision is the running one.
            let is_current = !marked && v.revision == current.short();
            marked |= is_current;
            view(v, is_current)
        })
        .collect();
    ok(
        &api,
        &ConfigVersions {
            versions: views,
            current_revision: current.short().to_owned(),
            keep: api.config().config().settings.config_history.keep,
        },
    )
}

/// The `current` flag of `version`: whether it is the running config.
fn is_current(api: &ApiState, version: &Version) -> bool {
    version.revision == api.config().revision().short()
}

/// `GET /config/history/{rev}`.
pub(crate) async fn get(
    State(api): State<ApiState>,
    Path(rev): Path<String>,
    Query(params): Query<Params>,
) -> Response {
    let stored = match stored(&api, &rev).await {
        Ok(s) => s,
        Err(r) => return r,
    };
    let secrets = matches!(
        params.get("secrets").map(String::as_str),
        Some("1" | "true")
    );
    let mut analysis = analyse(&stored.bytes);
    if !secrets {
        crate::convert::redact_config(&mut analysis.value);
    }
    let (restorable, problems) = match &analysis.config {
        Ok(_) => (true, Vec::new()),
        Err(problems) => (
            false,
            problems.iter().cloned().map(ConfigIssue::from).collect(),
        ),
    };
    ok(
        &api,
        &ConfigVersionContent {
            version: view(&stored.version, is_current(&api, &stored.version)),
            config: analysis.value,
            redacted: !secrets,
            restorable,
            problems,
        },
    )
}

/// `GET /config/history/{rev}/diff?against=current|{rev}`: the changes from the version of the
/// path to `against` (default `current`, the running config). Secrets are never in the answer.
pub(crate) async fn diff(
    State(api): State<ApiState>,
    Path(rev): Path<String>,
    Query(params): Query<Params>,
) -> Response {
    let from = match stored(&api, &rev).await {
        Ok(s) => s,
        Err(r) => return r,
    };
    let before = analyse(&from.bytes).value;
    let against = params
        .get("against")
        .map(|a| a.trim())
        .filter(|a| !a.is_empty())
        .unwrap_or("current");
    let (side, after) = if against == "current" {
        (
            ConfigVersionSide {
                kind: "current".to_owned(),
                revision: api.config().revision().short().to_owned(),
            },
            mutate::to_json(&api.config().config()),
        )
    } else {
        match stored(&api, against).await {
            Ok(s) => (
                ConfigVersionSide {
                    kind: "version".to_owned(),
                    revision: s.version.revision.clone(),
                },
                analyse(&s.bytes).value,
            ),
            Err(r) => return r,
        }
    };
    let changes = tokio::task::spawn_blocking(move || crate::audit::diff::diff(&before, &after))
        .await
        .unwrap_or_default();
    let changes: (Vec<AuditChange>, bool) = (changes.changes, changes.truncated);
    ok(
        &api,
        &ConfigVersionDiff {
            from: ConfigVersionSide {
                kind: "version".to_owned(),
                revision: from.version.revision,
            },
            against: side,
            changes: changes.0,
            truncated: changes.1,
        },
    )
}

/// The mutation that replaces the config with a version. A version that does not validate
/// fails with its problems, as any invalid change does. On a cluster node that is not the
/// controller only the local keys are restored: the shared parts stay as the controller
/// distributed them (task 15.3); on the controller the shared parts are restored for the
/// whole cluster (the plan's `cluster` part says which).
fn restoring(
    api: &ApiState,
    loaded: Result<(Config, Value), Vec<ConfigProblem>>,
) -> impl FnOnce(&mut Draft) -> Result<(), MutationError> + Send + 'static {
    let cluster = api.cluster().cloned();
    move |draft| match loaded {
        Ok((_, document)) => {
            // The version's document is restored as it was written (explicit values and key
            // order included); the adjustments below are made on top of it.
            let before = draft.config().clone();
            let before_doc = draft.document().clone();
            draft.replace_document(document)?;
            let config: &Config = &before;
            let restored: &mut Config = draft;
            // Credentials are not rolled back: a restore must not bring back an old password,
            // recovery codes that were used or a replaced secret. Users of the running config
            // keep their current password hash, `must_change_password` and `totp`; a restored
            // user that no longer exists comes back with its stored password, which it must
            // change at the next login, and without a second factor.
            for user in &mut restored.users {
                match config.users.iter().find(|u| u.name == user.name) {
                    Some(current) => {
                        user.password_hash.clone_from(&current.password_hash);
                        user.must_change_password = current.must_change_password;
                        user.totp.clone_from(&current.totp);
                    }
                    None => {
                        user.must_change_password = true;
                        user.totp = None;
                    }
                }
            }
            if let Some(c) = &cluster {
                crate::cluster::shared_config::SharedConfig::keep_shared(c, &before, restored)?;
                crate::cluster::shared_config::SharedConfig::keep_shared_document(
                    c,
                    &before_doc,
                    draft,
                )?;
            }
            Ok(())
        }
        Err(problems) => Err(MutationError::Invalid(problems)),
    }
}

/// `POST /config/history/{rev}/plan`: what restoring the version would do to the running
/// channels. Nothing is written. A stale revision (`If-Match`) is a `409`; the revision is
/// optional.
pub(crate) async fn plan(
    State(api): State<ApiState>,
    Path(rev): Path<String>,
    headers: HeaderMap,
) -> Response {
    let stored = match stored(&api, &rev).await {
        Ok(s) => s,
        Err(r) => return r,
    };
    let revision = mutate::revision_of(&headers, None).ok();
    let loaded = analyse(&stored.bytes).config;
    mutate::plan_as(
        &api,
        gammity_config::VersionSource::Restore,
        revision,
        restoring(&api, loaded),
    )
    .await
}

/// `POST /config/history/{rev}/restore`: makes the version the running config.
pub(crate) async fn restore(
    State(api): State<ApiState>,
    Path(rev): Path<String>,
    headers: HeaderMap,
) -> Response {
    let revision = match mutate::revision_of(&headers, None) {
        Ok(r) => r,
        Err(r) => return r,
    };
    let stored = match stored(&api, &rev).await {
        Ok(s) => s,
        Err(r) => return r,
    };
    // The audit record names the version that was restored.
    if let Some(request) = crate::audit::context::current() {
        request.set_hint(Hint {
            action: None,
            target: Some(stored.version.revision.clone()),
            detail: Some(json!({
                "source_revision": stored.version.revision,
                "source_time": rfc3339_ms(i64::try_from(stored.version.time).unwrap_or(i64::MAX)),
            })),
        });
    }
    let loaded = analyse(&stored.bytes).config;
    mutate::run_as(
        &api,
        VersionSource::Restore,
        revision,
        restoring(&api, loaded),
        |revision| WriteResult {
            revision: revision.short().to_owned(),
            generated: Vec::new(),
        },
        None,
    )
    .await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_version_that_loads_is_shown_canonical_and_restorable() {
        let a = analyse(
            br#"{ "version": 1, "streams": [
            { "id": "a", "inputs": [{ "type": "file", "id": "f", "path": "/a.ts" }] } ] }"#,
        );
        assert!(a.config.is_ok());
        assert_eq!(a.value["streams"][0]["id"], "a");
    }

    #[test]
    fn an_old_version_with_removed_secrets_is_redacted_when_shown() {
        // Packages and signed tokens were removed: the version no longer loads and is shown
        // as the raw JSON, whose secrets must still be hidden.
        let a = analyse(
            br#"{ "version": 1, "auth": { "token_deny": ["revoked"],
                "play": { "require": "token", "token_secret": "old-secret" } },
                "streams": [{ "id": "a", "packages": ["gold"], "inputs": [] }] }"#,
        );
        assert!(a.config.is_err());
        let mut value = a.value;
        crate::convert::redact_config(&mut value);
        let text = value.to_string();
        assert!(
            !text.contains("old-secret") && !text.contains("revoked"),
            "{text}"
        );
        assert_eq!(value["auth"]["play"]["token_secret"], "***");
        assert_eq!(value["streams"][0]["packages"][0], "gold");
        // The diff against a version without them never shows them either.
        let before = analyse(
            br#"{ "version": 1, "auth": { "token_deny": ["revoked"],
                "play": { "require": "token", "token_secret": "old-secret" } } }"#,
        )
        .value;
        let changes = crate::audit::diff::diff(&before, &json!({ "version": 1 }));
        let shown = serde_json::to_string(&changes.changes).unwrap();
        assert!(
            !shown.contains("old-secret") && !shown.contains("revoked"),
            "{shown}"
        );
    }

    #[test]
    fn an_old_version_is_shown_as_it_is_and_not_restorable() {
        // A key this gammity does not know (an older or newer schema).
        let a = analyse(br#"{ "version": 1, "retired_setting": true }"#);
        let problems = a.config.expect_err("does not load");
        assert!(!problems.is_empty());
        assert_eq!(a.value["retired_setting"], true);
    }

    #[test]
    fn bytes_that_are_not_json_are_not_restorable() {
        let a = analyse(b"{ nope");
        assert!(a.config.is_err());
        assert_eq!(a.value, Value::Null);
        let b = analyse(&[0xff, 0xfe]);
        assert!(b.config.is_err());
    }
}
