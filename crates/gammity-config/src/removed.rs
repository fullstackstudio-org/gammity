//! Refusal of configuration that still uses a removed access feature.
//!
//! Access control is now only: the IP `allow` list, a `static` backend (tokens and users) and
//! an `http` backend. These were removed:
//!
//! - packages (`streams[].packages`, the `packages` of a static backend, of its tokens and
//!   users, the top-level `packages[]` list, the `packages` link share and `mirror.packages`);
//! - the middleware backends `ministra`, `smarty` and `iptvportal`;
//! - signed tokens (`require: "token"`, `token_secret`, `token_ttl_s`, `token_format`,
//!   `token_bind_ip`);
//! - country rules (`countries`) and the old `settings.geoip.database` (GeoIP is back as a
//!   statistics-only feature, `settings.geoip.{enabled,path,url}`);
//! - the promo redirect (`promo`), `auth.token_deny` and the IP `deny` list.
//!
//! serde would only answer "unknown field", which does not say what to do, so [`check`]
//! walks the raw JSON before it is deserialized and names every leftover together with what
//! to use instead.

use serde_json::Value;

use crate::validate::Issue;

/// Opening of the package messages.
const WHY: &str = "packages were removed from gammity";

/// What replaces the removed access features, appended to their messages.
const ACCESS: &str = "Access is now the `allow` list (addresses, networks, ranges), a `static` \
     backend (tokens and users) and an `http` backend that decides per request";

/// Keys of an access policy (the object under a `play` or `publish` key) that were removed.
const POLICY_KEYS: [&str; 7] = [
    "deny",
    "token_secret",
    "token_ttl_s",
    "token_bind_ip",
    "token_format",
    "promo",
    "countries",
];

/// Findings (all errors) for every use of a removed feature in `root`; empty when there is
/// none.
#[must_use]
pub fn check(root: &Value) -> Vec<Issue> {
    let mut issues = Vec::new();
    walk(root, "", "", &mut issues);
    issues
}

fn walk(value: &Value, path: &str, key: &str, issues: &mut Vec<Issue>) {
    match value {
        Value::Object(map) => {
            if matches!(key, "play" | "publish") {
                policy(map, path, issues);
            }
            if path.starts_with("auth.backends[")
                && path.matches('.').count() == 1
                && let Some(Value::String(kind)) = map.get("type")
                && matches!(kind.as_str(), "ministra" | "smarty" | "iptvportal")
            {
                issues.push(Issue::error(
                    format!("{path}.type"),
                    format!(
                        "the {kind} middleware backend was removed. Use an `http` backend \
                         that answers 200 to admit and a 4xx status to refuse. {ACCESS}"
                    ),
                ));
            }
            for (k, child) in map {
                let child_path = if path.is_empty() {
                    k.clone()
                } else {
                    format!("{path}.{k}")
                };
                if k == "packages" {
                    issues.push(Issue::error(&child_path, message(&child_path)));
                } else if k == "share" && names_packages(child) {
                    issues.push(Issue::error(
                        &child_path,
                        format!(
                            "the \"packages\" share is gone: {WHY}, so there are no package \
                             names to share. Remove \"packages\" from this list"
                        ),
                    ));
                } else if child_path == "auth.token_deny" {
                    issues.push(Issue::error(
                        &child_path,
                        format!("revoked tokens (token_deny) were removed. Remove a token from your static backend instead, or refuse it in your http backend. {ACCESS}"),
                    ));
                } else if child_path == "settings.geoip.database" {
                    issues.push(Issue::error(
                        &child_path,
                        "country rules were removed and GeoIP only fills in the country of sessions now. Rename `database` to `path` (a database file of your own), or remove it to download the free DB-IP database",
                    ));
                }
                walk(child, &child_path, k, issues);
            }
        }
        Value::Array(items) => {
            for (i, child) in items.iter().enumerate() {
                walk(child, &format!("{path}[{i}]"), key, issues);
            }
        }
        _ => {}
    }
}

/// Removed keys of an access policy at `path`.
fn policy(map: &serde_json::Map<String, Value>, path: &str, issues: &mut Vec<Issue>) {
    for k in POLICY_KEYS {
        if !map.contains_key(k) {
            continue;
        }
        let what = match k {
            "deny" => "the IP deny list was removed: only the `allow` list remains",
            "promo" => "the promo redirect was removed: a refused client gets 401 or 403",
            "countries" => {
                "country rules were removed (GeoIP only fills in the country of sessions)"
            }
            _ => "signed tokens were removed",
        };
        issues.push(Issue::error(
            format!("{path}.{k}"),
            format!("{what}. {ACCESS}"),
        ));
    }
    if map.get("require").and_then(Value::as_str) == Some("token") {
        issues.push(Issue::error(
            format!("{path}.require"),
            format!("require \"token\" (signed tokens) was removed. List the tokens in a static backend and name it in `backend`, or use an http backend. {ACCESS}"),
        ));
    }
}

fn names_packages(value: &Value) -> bool {
    value
        .as_array()
        .is_some_and(|a| a.iter().any(|v| v.as_str() == Some("packages")))
}

/// The message for a `packages` key at `path`, by where it sits.
fn message(path: &str) -> String {
    let in_backend = path.starts_with("auth.backends[");
    if path == "packages" {
        format!(
            "the top-level packages list was removed: {WHY}. Delete it. A client reaches a \
             stream through the stream ids that a static backend lists in `streams` on a token \
             or user, or through what your HTTP backend decides per request"
        )
    } else if in_backend && path.contains(".tokens[") {
        format!(
            "packages on a token were removed: {WHY}. List the stream ids the token may open \
             in its `streams` instead (without `streams` it is valid for every stream)"
        )
    } else if in_backend && path.contains(".users[") {
        format!(
            "packages on a user were removed: {WHY}. List the stream ids the user may open \
             in its `streams` instead (without `streams` it is valid for every stream)"
        )
    } else if in_backend {
        format!(
            "the packages map of a static backend was removed: {WHY}. Delete it and list the \
             stream ids directly in `streams` of each token or user"
        )
    } else if path.ends_with(".mirror.packages") {
        format!("mirror.packages was removed: {WHY}. Delete it")
    } else if path.starts_with("streams[") && path.ends_with("].packages") {
        format!(
            "streams[].packages was removed: {WHY}. Delete it. List this stream's id in \
             `streams` on the tokens or users of a static backend, or decide per request in \
             an HTTP backend"
        )
    } else {
        format!(
            "{WHY}: delete this field. List stream ids in `streams` on the tokens or users \
             of a static backend, or decide per request in an HTTP backend"
        )
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;
    use serde_json::json;

    fn paths(v: &Value) -> Vec<String> {
        check(v).into_iter().map(|i| i.path).collect()
    }

    #[test]
    fn a_config_without_packages_is_clean() {
        assert!(check(&json!({ "streams": [{ "id": "a" }] })).is_empty());
    }

    #[test]
    fn every_place_that_took_packages_is_named() {
        let v = json!({
            "packages": [{ "id": "gold" }],
            "streams": [{ "id": "a", "packages": ["gold"],
                "inputs": [{ "type": "gammity", "mirror": { "packages": true } }] }],
            "auth": { "backends": [{ "type": "static", "id": "l",
                "packages": { "g": ["a"] },
                "tokens": [{ "token": "t", "packages": ["g"] }],
                "users": [{ "name": "u", "packages": ["g"] }] }] },
            "link": { "peers": [{ "id": "p", "key": "k", "share": ["ts", "packages"],
                "streams": { "packages": ["gold"] } }],
                "mirrors": [{ "id": "m", "from": ["x"], "include": { "packages": ["gold"] },
                    "mirror": { "packages": true } }] }
        });
        let mut found = paths(&v);
        found.sort();
        assert_eq!(
            found,
            vec![
                "auth.backends[0].packages",
                "auth.backends[0].tokens[0].packages",
                "auth.backends[0].users[0].packages",
                "link.mirrors[0].include.packages",
                "link.mirrors[0].mirror.packages",
                "link.peers[0].share",
                "link.peers[0].streams.packages",
                "packages",
                "streams[0].inputs[0].mirror.packages",
                "streams[0].packages",
            ]
        );
    }

    #[test]
    fn messages_say_what_to_use_instead() {
        let issues = check(&json!({
            "streams": [{ "id": "a", "packages": ["g"] }],
            "auth": { "backends": [{ "id": "l", "tokens": [{ "packages": ["g"] }] }] }
        }));
        assert_eq!(issues.len(), 2);
        assert!(issues.iter().all(|i| i.is_error()));
        let text: Vec<&str> = issues.iter().map(|i| i.message.as_str()).collect();
        assert!(text.iter().all(|m| m.contains("packages were removed")));
        assert!(text.iter().any(|m| m.contains("HTTP backend")));
        assert!(text.iter().any(|m| m.contains("`streams`")));
    }

    #[test]
    fn removed_access_features_are_named() {
        let v = json!({
            "settings": { "geoip": { "database": "x.mmdb" } },
            "auth": {
                "token_deny": ["t"],
                "play": { "require": "token", "token_secret": "s", "token_format": "gammity",
                    "deny": ["10.0.0.0/8"], "promo": { "url": "/p" },
                    "countries": { "allow": ["NL"] } },
                "publish": { "token_bind_ip": true },
                "backends": [
                    { "type": "ministra", "id": "a", "url": "https://x" },
                    { "type": "smarty", "id": "b", "url": "https://x" },
                    { "type": "iptvportal", "id": "c", "url": "https://x" },
                    { "type": "http", "id": "d", "url": "https://x" }
                ]
            },
            "streams": [{ "id": "a", "play": { "countries": { "deny": ["NL"] } } }]
        });
        let mut found = paths(&v);
        found.sort();
        assert_eq!(
            found,
            vec![
                "auth.backends[0].type",
                "auth.backends[1].type",
                "auth.backends[2].type",
                "auth.play.countries",
                "auth.play.deny",
                "auth.play.promo",
                "auth.play.require",
                "auth.play.token_format",
                "auth.play.token_secret",
                "auth.publish.token_bind_ip",
                "auth.token_deny",
                "settings.geoip.database",
                "streams[0].play.countries",
            ]
        );
        let issues = check(&v);
        let backend = issues
            .iter()
            .find(|i| i.path == "auth.backends[0].type")
            .unwrap();
        assert!(backend.message.contains("http"), "{}", backend.message);
    }

    #[test]
    fn an_allow_only_policy_is_clean() {
        let v = json!({ "auth": { "play": { "allow": ["10.0.0.0/24", "10.1.0.1-10.1.0.9"],
            "require": "user", "backend": "x" } } });
        assert!(check(&v).is_empty());
    }
}
