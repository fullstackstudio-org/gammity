//! `PUT /config` (replace the whole config) and `POST /config/validate` (check without
//! writing).
//!
//! The body is the config object itself, or `{ "config": { ... } }` (the shape of
//! `GET /config`'s data), optionally with a `"revision"` field. Secrets may be sent back as
//! the placeholder `"***"` that `GET /config` shows: they keep their stored value (see
//! [`gammity_config::redact`]).

#![allow(
    clippy::result_large_err,
    reason = "errors are ready HTTP responses handed straight back to axum, once per request"
)]

use std::collections::HashMap;

use axum::body::Bytes;
use axum::extract::{Query, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::Response;
use gammity_config::{ConfigProblem, VersionSource, redact};
use serde_json::Value;

use super::mutate::{self, edit_json_renamed};
use crate::ApiState;
use crate::dto::{
    ChangedDefaultView, ChangedDefaultsView, ConfigIssue, GeneratedSecret, ValidationResult,
    WriteResult,
};
use crate::router::{fail, ok};

/// Unwraps `{ "config": {...} }`; a body with a `version` key is the config itself.
fn config_of(mut body: Value) -> Value {
    if let Value::Object(map) = &mut body
        && !map.contains_key("version")
        && let Some(inner) = map.remove("config")
    {
        return inner;
    }
    body
}

fn require_object(value: &Value) -> Result<(), Response> {
    if value.is_object() {
        Ok(())
    } else {
        Err(fail(
            StatusCode::BAD_REQUEST,
            "bad_request",
            "expected the configuration as a JSON object",
            &[],
        ))
    }
}

/// The cause a `PUT /config` is saved under: `?origin=import` marks the save of an imported
/// config (`POST /import/{platform}`), so the version, the audit log and `config.changed` say
/// `import`; absent or `api` is an ordinary change.
fn origin_of(query: &HashMap<String, String>) -> Result<VersionSource, Response> {
    match query.get("origin").map(String::as_str) {
        None | Some("" | "api") => Ok(VersionSource::Api),
        Some("import") => Ok(VersionSource::Import),
        Some(other) => Err(fail(
            StatusCode::BAD_REQUEST,
            "bad_origin",
            &format!("unknown origin {other:?}; expected \"api\" or \"import\""),
            &[],
        )),
    }
}

/// `PUT /config`.
pub(crate) async fn put(
    State(api): State<ApiState>,
    Query(query): Query<HashMap<String, String>>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let source = match origin_of(&query) {
        Ok(s) => s,
        Err(r) => return r,
    };
    let mut body = match mutate::json_body(&body) {
        Ok(v) => v,
        Err(r) => return r,
    };
    let revision = match mutate::revision_of(&headers, Some(&mut body)) {
        Ok(r) => r,
        Err(r) => return r,
    };
    let renames = match mutate::take_renames(&mut body) {
        Ok(r) => r,
        Err(r) => return r,
    };
    let mut incoming = config_of(body);
    if let Err(r) = require_object(&incoming) {
        return r;
    }
    let generated = match fill_secrets(&api, &mut incoming, &renames) {
        Ok(g) => g,
        Err(r) => return r,
    };
    let renamed_streams: Vec<(String, String)> = renames
        .iter()
        .filter(|r| r.kind == gammity_config::IdKind::Stream && r.old != r.new)
        .map(|r| (r.old.clone(), r.new.clone()))
        .collect();
    let response = mutate::run_as(
        &api,
        source,
        revision,
        move |config| {
            edit_json_renamed(config, &renames, move |next, _| {
                *next = incoming;
                Ok(())
            })
        },
        |revision| WriteResult {
            revision: revision.short().to_owned(),
            generated,
        },
        None,
    )
    .await;
    // The old ids of renamed streams stay reachable on the link for its readers.
    if response.status().is_success() && !renamed_streams.is_empty() {
        let config = api.config().config();
        for (old, new) in &renamed_streams {
            api.link().stream_renamed(&config, old, new);
        }
    }
    crate::pairing::cluster::no_store(response)
}

/// Generates the shared secrets a new entry of `incoming` leaves out (absent, `null` or
/// empty; task 18.6): the `key` of a link peer that is not in the running config, and the
/// `secret` of a cluster section when the running config has none. Anything else that is
/// missing stays an error of the validation.
fn fill_secrets(
    api: &ApiState,
    incoming: &mut Value,
    renames: &[gammity_config::IdRename],
) -> Result<Vec<GeneratedSecret>, Response> {
    let running = api.config().config();
    let mut out = Vec::new();
    let mut make = |path: String| -> Result<String, Response> {
        let secret = crate::secrets::generate().ok_or_else(|| {
            fail(
                StatusCode::SERVICE_UNAVAILABLE,
                "no_randomness",
                "no random bytes available",
                &[],
            )
        })?;
        out.push(GeneratedSecret {
            path,
            secret: secret.to_string(),
        });
        Ok(secret.to_string())
    };
    let missing = |v: Option<&Value>| match v {
        None | Some(Value::Null) => true,
        Some(Value::String(s)) => s.is_empty(),
        _ => false,
    };
    if let Some(peers) = incoming
        .get_mut("link")
        .and_then(|l| l.get_mut("peers"))
        .and_then(Value::as_array_mut)
    {
        for (i, peer) in peers.iter_mut().enumerate() {
            let Some(obj) = peer.as_object_mut() else {
                continue;
            };
            let id = obj.get("id").and_then(Value::as_str).unwrap_or_default();
            // A renamed peer is the stored one under its new id: its key is restored, not made.
            let renamed = renames.iter().any(|r| {
                r.kind == gammity_config::IdKind::LinkPeer
                    && r.new == id
                    && running.link.peer(&r.old).is_some()
            });
            if running.link.peer(id).is_none() && !renamed && missing(obj.get("key")) {
                let key = make(format!("link.peers[{i}].key"))?;
                obj.insert("key".to_owned(), Value::String(key));
            }
        }
    }
    if running.cluster.is_none()
        && let Some(cluster) = incoming.get_mut("cluster").and_then(Value::as_object_mut)
        && missing(cluster.get("secret"))
    {
        let secret = make("cluster.secret".to_owned())?;
        cluster.insert("secret".to_owned(), Value::String(secret));
    }
    Ok(out)
}

/// `POST /config/plan`: the [`crate::dto::ChangePlan`] of replacing the config with the body
/// (shape as for `PUT /config`, secret placeholders keep their stored values); nothing is
/// written. The revision is optional; a stale one is a `409 revision_conflict`.
pub(crate) async fn plan(State(api): State<ApiState>, headers: HeaderMap, body: Bytes) -> Response {
    let mut body = match mutate::json_body(&body) {
        Ok(v) => v,
        Err(r) => return r,
    };
    let revision = mutate::revision_of(&headers, Some(&mut body)).ok();
    let renames = match mutate::take_renames(&mut body) {
        Ok(r) => r,
        Err(r) => return r,
    };
    let mut incoming = config_of(body);
    if let Err(r) = require_object(&incoming) {
        return r;
    }
    // A plan sees the entries with the secrets a write would generate (values not shown).
    if let Err(r) = fill_secrets(&api, &mut incoming, &renames) {
        return r;
    }
    mutate::plan(&api, revision, move |config| {
        edit_json_renamed(config, &renames, move |next, _| {
            *next = incoming;
            Ok(())
        })
    })
    .await
}

/// `POST /config/rename-id`: the config of the body (shape as for `PUT /config`, secret
/// placeholders stay as they are) with ids renamed and every reference to them changed
/// ([`gammity_config::rename_ids_json`]; the one place that knows which settings refer to
/// which id). Body:
///
/// ```json
/// { "renames": [{ "kind": "softcam", "old": "a", "new": "b" }], "own": true, "config": { ... } }
/// ```
///
/// `kind` is one of `stream`, `input` (also needs `"stream"`: the id of the stream it belongs
/// to), `adapter`, `multiplex`, `softcam`, `cas`, `auth_backend`, `epg_source`, `transcoder`,
/// `transcode_profile`, `link_peer`, `link_upstream`. `own` (default `true`) renames the
/// entries too; a form whose entries already carry their new ids sends `false`, so only the
/// references change. Without `config` the running config is used. Nothing is validated or
/// written: the answer `{ "config", "references" }` is meant as the body of the next plan or
/// write, which validates it and shows what changes. `references` lists the places that
/// changed.
pub(crate) async fn rename_id(State(api): State<ApiState>, body: Bytes) -> Response {
    let body = match mutate::json_body(&body) {
        Ok(v) => v,
        Err(r) => return r,
    };
    let bad = |message: &str| fail(StatusCode::BAD_REQUEST, "bad_request", message, &[]);
    let Some(list) = body.get("renames").filter(|l| l.is_array()) else {
        return bad(
            "expected { \"renames\": [{ \"kind\", \"old\", \"new\" }] } and optionally { \"config\", \"own\" }",
        );
    };
    let renames = match mutate::parse_renames(list) {
        Ok(r) => r,
        Err(message) => return bad(&message),
    };
    let own = body.get("own").and_then(Value::as_bool).unwrap_or(true);
    let mut config = match body.get("config") {
        // The running config is answered as every other read of it: secrets redacted.
        None | Some(Value::Null) => {
            let mut running = mutate::to_json(&api.config().config());
            redact::redact(&mut running);
            running
        }
        Some(v) => config_of(v.clone()),
    };
    if let Err(r) = require_object(&config) {
        return r;
    }
    let references = gammity_config::rename_ids_json(&mut config, &renames, own);
    ok(
        &api,
        &serde_json::json!({ "config": config, "references": references }),
    )
}

impl From<ConfigProblem> for ConfigIssue {
    fn from(p: ConfigProblem) -> Self {
        Self {
            path: p.path,
            message: p.message,
            line: p.line,
            column: p.column,
        }
    }
}

/// `POST /config/validate`: parses and validates the body like `PUT /config` would (secret
/// placeholders are resolved against the running config) without writing anything. A body
/// that is valid JSON always gets `200` with `valid` and the problems.
pub(crate) async fn validate(State(api): State<ApiState>, body: Bytes) -> Response {
    let mut body = match mutate::json_body(&body) {
        Ok(v) => v,
        Err(r) => return r,
    };
    let renames = match mutate::take_renames(&mut body) {
        Ok(r) => r,
        Err(r) => return r,
    };
    let mut incoming = config_of(body);
    if let Value::Object(map) = &mut incoming {
        map.remove("revision");
    }
    if let Err(r) = require_object(&incoming) {
        return r;
    }
    let current = mutate::to_json(&api.config().config());
    let issues = redact::restore_renamed(&mut incoming, &current, &renames);
    let running = api.config().config();
    let result = if issues.is_empty() {
        // The TLS files of the listeners count as well (lock-out protection): what a write
        // would refuse, validation reports.
        let loaded = gammity_config::load_value(&incoming).and_then(|mut loaded| {
            let tls = crate::listener_check::check(Some(&running), &loaded.config);
            if gammity_config::has_errors(&tls) {
                let mut all = tls;
                all.extend(loaded.warnings);
                Err(gammity_config::ConfigError::Invalid(all))
            } else {
                loaded.warnings.extend(tls);
                Ok(loaded)
            }
        });
        match loaded {
            Ok(loaded) => ValidationResult {
                valid: true,
                problems: Vec::new(),
                warnings: mutate::problems_from_issues(&loaded.warnings)
                    .into_iter()
                    .map(ConfigIssue::from)
                    .collect(),
            },
            Err(e) => ValidationResult {
                valid: false,
                problems: mutate::problems_of(&e)
                    .into_iter()
                    .map(ConfigIssue::from)
                    .collect(),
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
        }
    } else {
        ValidationResult {
            valid: false,
            problems: mutate::problems_from_issues(&issues)
                .into_iter()
                .map(ConfigIssue::from)
                .collect(),
            warnings: Vec::new(),
        }
    };
    ok(&api, &result)
}

/// `GET /config/changed-defaults`: the settings the config file leaves out although their
/// default changed in a release (task 18.7), read from the config document (the parsed config
/// does not remember which values were written down), and whether the last change had to
/// rewrite the file in canonical form.
pub(crate) async fn changed_defaults(State(api): State<ApiState>) -> Response {
    // The document of the running config: what the file writes down.
    let snapshot = api.config().snapshot();
    let mut view = changed_defaults_view(&snapshot.document);
    view.rewritten = snapshot.rewritten.as_deref().map(str::to_owned);
    ok(&api, &view)
}

/// The findings of a parsed config file, as the API shows them.
pub(crate) fn changed_defaults_view(root: &Value) -> ChangedDefaultsView {
    ChangedDefaultsView {
        rewritten: None,
        changed: gammity_config::changed_defaults::findings(root)
            .into_iter()
            .map(|f| ChangedDefaultView {
                message: f.message(),
                path: f.path,
                from: f.change.from.to_owned(),
                to: f.change.to.to_owned(),
                since: f.change.since.to_owned(),
                effect: f.change.effect.to_owned(),
            })
            .collect(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn config_may_come_wrapped() {
        assert_eq!(
            config_of(json!({ "config": { "version": 1 }, "revision": "x" })),
            json!({ "version": 1 })
        );
        assert_eq!(config_of(json!({ "version": 1 })), json!({ "version": 1 }));
    }

    #[test]
    fn changed_defaults_view_names_what_the_file_leaves_out() {
        let view = changed_defaults_view(
            &json!({ "version": 1, "settings": { "update": { "api": false } } }),
        );
        assert_eq!(view.changed.len(), 2);
        let one = &view.changed[0];
        assert_eq!(one.path, "settings.failover.warm_on_degraded");
        assert_eq!((one.from.as_str(), one.to.as_str()), ("true", "false"));
        assert!(
            one.message
                .contains("Set it to true to keep the old behaviour")
        );
    }

    #[test]
    fn the_geoip_default_is_listed_until_it_is_written_down() {
        let view = changed_defaults_view(&json!({ "version": 1 }));
        let geo = view
            .changed
            .iter()
            .find(|c| c.path == "settings.geoip.enabled")
            .expect("listed");
        assert_eq!((geo.from.as_str(), geo.to.as_str()), ("true", "false"));
        assert_eq!(geo.since, "0.8.3");
        assert!(geo.message.contains("Set it to true"));
        for pinned in [true, false] {
            let view =
                changed_defaults_view(&json!({ "settings": { "geoip": { "enabled": pinned } } }));
            assert!(
                view.changed
                    .iter()
                    .all(|c| c.path != "settings.geoip.enabled")
            );
        }
    }

    #[test]
    fn a_pinned_config_has_no_findings() {
        let view = changed_defaults_view(&json!({
            "settings": {
                "failover": { "warm_on_degraded": false },
                "update": { "api": true },
                "geoip": { "enabled": false }
            }
        }));
        assert!(view.changed.is_empty());
    }
}
