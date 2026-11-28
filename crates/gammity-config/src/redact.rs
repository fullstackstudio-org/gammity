//! Redacting secrets in a serialized config, and putting them back when a client returns a
//! redacted config.
//!
//! `GET /config` shows every secret as the placeholder [`REDACTED`] (`"***"`):
//!
//! - the values of the keys in [`SECRET_KEYS`] (`passphrase`, `token_secret`, `password`,
//!   `password_hash`, `token`, `token_hash`),
//! - the key material of `descramble` and `scramble` objects (`key`, `esw`, `id`; these names
//!   are only secret inside such an object: `id` is the name of every list entry and `key` is
//!   a file path in `settings...tls`),
//! - every value of a `headers` object,
//! - the user info of a `url` (`http://***@host/path`).
//!
//! References to environment variables (`${env:NAME}`) are not secrets and stay visible.
//!
//! **The placeholder is a sentinel.** When a client sends a config (or part of one) back,
//! [`restore`] replaces every placeholder by the value stored at the same place in the running
//! config, so a form that never saw a secret does not erase it. "The same place" follows the
//! path, with list entries matched by their `id` (or `name` when they have no `id`); entries
//! without either (the tokens of a static access backend) are matched by position, which is
//! only accepted when the list kept its length. A placeholder without a stored counterpart
//! is an error with its path: the client has to send the real value. Consequently `"***"`
//! itself can never be used as a secret value, and [`placeholders`] lets a writer verify
//! that no placeholder ever reaches the file.

use serde_json::{Map, Value};

use crate::validate::Issue;

/// Placeholder for a redacted secret.
pub const REDACTED: &str = "***";

/// Keys whose string value is a secret.
pub const SECRET_KEYS: &[&str] = &[
    "passphrase",
    "token_secret",
    "password",
    "password_hash",
    "token",
    "token_hash",
    "des_key",
];

/// Keys of the objects under a `descramble` or `scramble` key that hold key material.
const CAS_SECRET_KEYS: &[&str] = &["key", "esw", "id"];

/// Whether `key` names an object whose [`CAS_SECRET_KEYS`] are secrets.
fn is_cas_object_key(key: &str) -> bool {
    key == "descramble" || key == "scramble"
}

/// Whether a JSON key holds a secret.
#[must_use]
pub fn is_secret_key(key: &str) -> bool {
    SECRET_KEYS.contains(&key)
}

fn is_env_reference(s: &str) -> bool {
    s.starts_with("${env:") && s.ends_with('}')
}

fn redact_string(value: &mut Value) {
    // A reference to an environment variable is not a secret; the value it resolves to is.
    if let Value::String(s) = value
        && !is_env_reference(s)
    {
        *s = REDACTED.to_owned();
    }
}

/// Replaces secrets in a serialized config (or any part of one) with [`REDACTED`].
pub fn redact(value: &mut Value) {
    match value {
        Value::Object(map) => {
            for (key, v) in map.iter_mut() {
                if is_secret_key(key) {
                    redact_string(v);
                } else if is_cas_object_key(key) {
                    if let Value::Object(cas) = v {
                        for (name, value) in cas.iter_mut() {
                            if CAS_SECRET_KEYS.contains(&name.as_str()) {
                                redact_string(value);
                            }
                        }
                    }
                } else if key == "headers" {
                    if let Value::Object(headers) = v {
                        headers.values_mut().for_each(redact_string);
                    }
                } else if key == "url" {
                    if let Value::String(s) = v
                        && let Some(redacted) = redact_url_user_info(s)
                    {
                        *s = redacted;
                    }
                } else {
                    redact(v);
                }
            }
        }
        Value::Array(items) => items.iter_mut().for_each(redact),
        _ => {}
    }
}

/// `scheme://user:pass@host/rest` split into (`scheme://`, `user:pass`, `host/rest`); `None`
/// without user info.
fn split_user_info(url: &str) -> Option<(&str, &str, &str)> {
    let start = url.find("://")? + 3;
    let rest = &url[start..];
    let end = rest.find(['/', '?', '#']).unwrap_or(rest.len());
    let at = rest[..end].rfind('@')?;
    Some((&url[..start], &rest[..at], &rest[at + 1..]))
}

/// The URL with its user info replaced by [`REDACTED`]; `None` when it has none.
fn redact_url_user_info(url: &str) -> Option<String> {
    let (scheme, _, rest) = split_user_info(url)?;
    Some(format!("{scheme}{REDACTED}@{rest}"))
}

/// Puts the stored secrets back into `incoming` wherever it holds the placeholder.
///
/// `current` is the running config serialized the same way (or the matching part of it).
/// Returns one error per placeholder that has no stored counterpart (`base` is prepended to
/// the paths, for example `streams[3]`); `incoming` is restored as far as possible either way.
#[must_use]
pub fn restore(incoming: &mut Value, current: &Value, base: &str) -> Vec<Issue> {
    let mut issues = Vec::new();
    restore_at(incoming, Some(current), base, &mut issues);
    issues
}

fn join(base: &str, key: &str) -> String {
    if base.is_empty() {
        key.to_owned()
    } else {
        format!("{base}.{key}")
    }
}

fn missing(path: &str) -> Issue {
    Issue::error(
        path,
        format!(
            "the placeholder \"{REDACTED}\" stands for a stored secret, but there is none at \
             this place; enter the value"
        ),
    )
}

fn restore_at(incoming: &mut Value, current: Option<&Value>, path: &str, out: &mut Vec<Issue>) {
    match incoming {
        Value::Object(map) => {
            let current = current.and_then(Value::as_object);
            for (key, v) in map.iter_mut() {
                let here = join(path, key);
                let stored = current.and_then(|c| c.get(key));
                if is_secret_key(key) {
                    restore_secret(v, stored, &here, out);
                } else if is_cas_object_key(key) && v.is_object() {
                    if let Value::Object(cas) = v {
                        let stored = stored.and_then(Value::as_object);
                        for (name, value) in cas.iter_mut() {
                            if CAS_SECRET_KEYS.contains(&name.as_str()) {
                                let at = join(&here, name);
                                restore_secret(value, stored.and_then(|s| s.get(name)), &at, out);
                            }
                        }
                    }
                } else if key == "headers" && v.is_object() {
                    if let Value::Object(headers) = v {
                        let stored = stored.and_then(Value::as_object);
                        for (name, value) in headers.iter_mut() {
                            let at = join(&here, name);
                            restore_secret(value, stored.and_then(|s| s.get(name)), &at, out);
                        }
                    }
                } else if key == "url" && v.is_string() {
                    restore_url(v, stored, &here, out);
                } else {
                    restore_at(v, stored, &here, out);
                }
            }
        }
        Value::Array(items) => {
            let stored = current.and_then(Value::as_array);
            let same_len = stored.is_some_and(|s| s.len() == items.len());
            for (i, item) in items.iter_mut().enumerate() {
                let here = format!("{path}[{i}]");
                let counterpart = stored.and_then(|s| counterpart(item, s, i, same_len));
                restore_at(item, counterpart, &here, out);
            }
        }
        _ => {}
    }
}

/// The stored list entry that corresponds to `item`: same `id`, else same `name`, else (only
/// for entries with neither key and a list of unchanged length) the same position.
fn counterpart<'a>(
    item: &Value,
    stored: &'a [Value],
    index: usize,
    same_len: bool,
) -> Option<&'a Value> {
    for key in ["id", "name"] {
        if let Some(wanted) = item.get(key).and_then(Value::as_str) {
            return stored
                .iter()
                .find(|s| s.get(key).and_then(Value::as_str) == Some(wanted));
        }
    }
    if same_len { stored.get(index) } else { None }
}

fn restore_secret(value: &mut Value, stored: Option<&Value>, path: &str, out: &mut Vec<Issue>) {
    if value.as_str() != Some(REDACTED) {
        return;
    }
    match stored {
        Some(Value::String(s)) if s != REDACTED => *value = Value::String(s.clone()),
        _ => out.push(missing(path)),
    }
}

fn restore_url(value: &mut Value, stored: Option<&Value>, path: &str, out: &mut Vec<Issue>) {
    let Some(url) = value.as_str() else {
        return;
    };
    let Some((scheme, user_info, rest)) = split_user_info(url) else {
        return;
    };
    if user_info != REDACTED {
        return;
    }
    let stored_info = stored
        .and_then(Value::as_str)
        .and_then(split_user_info)
        .map(|(_, info, _)| info)
        .filter(|info| *info != REDACTED);
    match stored_info {
        Some(info) => *value = Value::String(format!("{scheme}{info}@{rest}")),
        None => out.push(missing(path)),
    }
}

/// Paths of every placeholder in a serialized config that sits where [`redact`] would put
/// one; a config containing any of them must not be written.
#[must_use]
pub fn placeholders(value: &Value) -> Vec<String> {
    let mut found = Vec::new();
    collect(value, "", &mut found);
    found
}

fn collect(value: &Value, path: &str, found: &mut Vec<String>) {
    match value {
        Value::Object(map) => collect_object(map, path, found),
        Value::Array(items) => {
            for (i, item) in items.iter().enumerate() {
                collect(item, &format!("{path}[{i}]"), found);
            }
        }
        _ => {}
    }
}

fn collect_object(map: &Map<String, Value>, path: &str, found: &mut Vec<String>) {
    for (key, v) in map {
        let here = join(path, key);
        if is_secret_key(key) {
            if v.as_str() == Some(REDACTED) {
                found.push(here);
            }
        } else if is_cas_object_key(key) && v.is_object() {
            if let Value::Object(cas) = v {
                for (name, value) in cas {
                    if CAS_SECRET_KEYS.contains(&name.as_str()) && value.as_str() == Some(REDACTED)
                    {
                        found.push(join(&here, name));
                    }
                }
            }
        } else if key == "headers" && v.is_object() {
            if let Value::Object(headers) = v {
                for (name, value) in headers {
                    if value.as_str() == Some(REDACTED) {
                        found.push(join(&here, name));
                    }
                }
            }
        } else if key == "url" {
            if v.as_str()
                .and_then(split_user_info)
                .is_some_and(|(_, info, _)| info == REDACTED)
            {
                found.push(here);
            }
        } else {
            collect(v, &here, found);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn sample() -> Value {
        json!({
            "auth": { "play": { "token_secret": "s3cret" } },
            "users": [
                { "name": "ann", "password_hash": "$argon2id$hash-ann", "role": "admin" },
                { "name": "bob", "password_hash": "$argon2id$hash-bob", "role": "observer" }
            ],
            "streams": [
                { "id": "a", "inputs": [
                    { "type": "http", "id": "h", "url": "http://user:pw@example.invalid/x?y=1",
                      "headers": { "Authorization": "Bearer abc", "X-Env": "${env:TOKEN}" } },
                    { "type": "srt", "id": "s", "passphrase": "passphrase-1" }
                ] }
            ]
        })
    }

    #[test]
    fn redact_hides_secrets_and_keeps_env_references() {
        let mut v = sample();
        redact(&mut v);
        assert_eq!(v["auth"]["play"]["token_secret"], REDACTED);
        assert_eq!(v["users"][0]["password_hash"], REDACTED);
        let input = &v["streams"][0]["inputs"][0];
        assert_eq!(input["url"], "http://***@example.invalid/x?y=1");
        assert_eq!(input["headers"]["Authorization"], REDACTED);
        assert_eq!(input["headers"]["X-Env"], "${env:TOKEN}");
        assert_eq!(v["streams"][0]["inputs"][1]["passphrase"], REDACTED);
        assert_eq!(placeholders(&v).len(), 6, "{:?}", placeholders(&v));
    }

    #[test]
    fn restore_undoes_redact() {
        let original = sample();
        let mut v = original.clone();
        redact(&mut v);
        let issues = restore(&mut v, &original, "");
        assert!(issues.is_empty(), "{issues:?}");
        assert_eq!(v, original);
        assert!(placeholders(&v).is_empty());
    }

    #[test]
    fn restore_follows_ids_and_names_not_positions() {
        let original = sample();
        let mut v = original.clone();
        redact(&mut v);
        // Reorder users and drop the first input: matching is by name and id.
        let users = v["users"].as_array_mut().unwrap();
        users.reverse();
        v["streams"][0]["inputs"].as_array_mut().unwrap().remove(0);
        let issues = restore(&mut v, &original, "");
        assert!(issues.is_empty(), "{issues:?}");
        assert_eq!(v["users"][0]["password_hash"], "$argon2id$hash-bob");
        assert_eq!(v["users"][1]["password_hash"], "$argon2id$hash-ann");
        assert_eq!(v["streams"][0]["inputs"][0]["passphrase"], "passphrase-1");
    }

    #[test]
    fn placeholders_without_a_stored_value_are_errors_with_paths() {
        let original = sample();
        let mut v = json!({
            "users": [{ "name": "carl", "password_hash": "***", "role": "admin" }],
            "streams": [{ "id": "a", "inputs": [
                { "type": "srt", "id": "new", "passphrase": "***" },
                { "type": "http", "id": "h", "url": "http://***@example.invalid/x" }
            ] }]
        });
        let issues = restore(&mut v, &original, "");
        let paths: Vec<&str> = issues.iter().map(|i| i.path.as_str()).collect();
        assert_eq!(
            paths,
            ["streams[0].inputs[0].passphrase", "users[0].password_hash"],
            "{issues:?}"
        );
        // The URL of input `h` got its stored user info back.
        assert_eq!(
            v["streams"][0]["inputs"][1]["url"],
            "http://user:pw@example.invalid/x"
        );
    }

    #[test]
    fn positional_entries_need_an_unchanged_list_length() {
        let original = json!({ "tokens": [{ "token": "t1" }, { "token": "t2" }] });
        let mut same = json!({ "tokens": [{ "token": "***" }, { "token": "***" }] });
        assert!(restore(&mut same, &original, "x").is_empty());
        assert_eq!(same["tokens"][1]["token"], "t2");
        let mut shorter = json!({ "tokens": [{ "token": "***" }] });
        let issues = restore(&mut shorter, &original, "x");
        assert_eq!(issues.len(), 1);
        assert_eq!(issues[0].path, "x.tokens[0].token");
    }
}
