//! Redacting secrets in a serialized config, and putting them back when a client returns a
//! redacted config.
//!
//! `GET /config` (and every other API answer that carries a piece of the config) shows every
//! secret as the placeholder [`REDACTED`] (`"***"`):
//!
//! - the values of the keys in [`SECRET_KEYS`] (`passphrase`, `token_secret`, `password`,
//!   `password_hash`, `token`, `token_hash`, `des_key`, `key`, `bot_token`, `secret`,
//!   `previous_secret`, `next_secret`, `previous_key`, `signing_key`, `signing_iv`,
//!   `key_seed`, the `secret` and `recovery_codes` of a
//!   user's `totp`), and every element of a list under such a key (`token_deny`,
//!   `recovery_codes`); a `tls` object holds no secrets (its `key` is a file path),
//! - the `url` of a Slack exporter as a whole (the path of an incoming webhook is its secret),
//! - the key material of `descramble` and `scramble` objects (`key`, `esw`, `id`; these names
//!   are only secret inside such an object: `id` is the name of every list entry and `key` is
//!   a file path in `settings...tls`),
//! - every value of a `headers` or `query` object, and of the `env` object of an `exec` object
//!   (the environment of a hook script),
//! - the user info and the query parameter values of a `url`
//!   (`http://***@host/path?token=***`; parameter names stay visible).
//!
//! References to environment variables (`${env:NAME}`) are not secrets and stay visible.
//!
//! **The placeholder is a sentinel.** When a client sends a config (or part of one) back,
//! [`restore`] replaces every placeholder by the value stored at the same place in the running
//! config, so a form that never saw a secret does not erase it. "The same place" follows the
//! path, with list entries matched by their `id` (or `name` when they have no `id`; only the
//! key that is present counts, an `id` that matches nothing never falls through to the
//! `name`); entries without either (the tokens of a static access backend) are
//! matched by position, which is only accepted when the list kept or grew its length (new
//! entries are appended after the stored ones; removing an entry makes the remaining
//! placeholders ambiguous, so they are errors and the client re-enters them). An entry whose
//! `id` changed is never matched by position: the client names the renames explicitly
//! (`renames` of `PUT /config`, [`restore_renamed`]), and without that a renamed entry, a
//! new one at the place of a deleted one, or entries that swapped places get no secrets. The secrets of
//! a URL are only put back while the URL keeps its scheme, host, port and path (so a changed
//! address never receives the old credentials); query values are matched by parameter name.
//! A placeholder without a stored counterpart is an error with its path: the client has to
//! send the real value. Consequently `"***"` itself can never be used as a secret value, and
//! [`placeholders`] lets a writer verify that no placeholder ever reaches the file.

use serde_json::{Map, Value};

use crate::validate::Issue;

/// Placeholder for a redacted secret.
pub const REDACTED: &str = "***";

/// Keys whose value is a secret: a string, or a list of strings that are all secrets.
pub const SECRET_KEYS: &[&str] = &[
    "passphrase",
    // The SRT passphrase of the link (`link.srt_passphrase`, `link.upstreams[].srt_passphrase`).
    "srt_passphrase",
    "password",
    "password_hash",
    "token",
    "token_hash",
    "des_key",
    // Removed settings: old config versions (history, audit diffs) are shown as raw JSON when
    // they no longer load, and must not show their secrets.
    "token_secret",
    "token_deny",
    "key",
    "bot_token",
    // PagerDuty's integration key and Opsgenie's API key (`monitoring.exporters[]`).
    "routing_key",
    "api_key",
    "secret",
    "previous_secret",
    "next_secret",
    // The rotation key of a link peer (`link.peers[].previous_key`).
    "previous_key",
    // The hashes of the one-time recovery codes of a user's TOTP (`users[].totp`).
    "recovery_codes",
    // AWS SigV4 credentials of an HTTP push (`access_key` is not a key id of the config).
    "access_key",
    "secret_key",
    "session_token",
    // DRM key providers (AD-67): the Widevine request signing key and IV, the PlayReady key
    // seed.
    "signing_key",
    "signing_iv",
    "key_seed",
];

/// Keys whose object value holds no secret even where its fields share a name with
/// [`SECRET_KEYS`]: the `key` of a `tls` object is a file path, the `params` of a hook
/// binding are free-form values that are shown as they are (a parameter may be called `key`
/// or `token`), and the `key` of a stream's `provisioned` marker is the channel key at the
/// provider.
const PLAIN_OBJECT_KEYS: &[&str] = &["tls", "params", "provisioned"];

fn is_plain_object_key(key: &str) -> bool {
    PLAIN_OBJECT_KEYS.contains(&key)
}

/// Keys whose object value maps names to secrets: every value of the object is a secret.
const SECRET_MAP_KEYS: &[&str] = &["headers", "query"];

/// The key of the object that holds the script of a hook endpoint; every value of its `env`
/// object is a secret.
const EXEC_KEY: &str = "exec";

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

/// Whether `map` is a Slack or Microsoft Teams exporter: its whole `url` is a secret, not
/// only the user info and the query of it.
fn is_slack_exporter(map: &Map<String, Value>) -> bool {
    matches!(
        map.get("type").and_then(Value::as_str),
        Some("slack" | "teams")
    )
}

fn is_secret_map_key(key: &str) -> bool {
    SECRET_MAP_KEYS.contains(&key)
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

/// Redacts the value of a [`SECRET_KEYS`] key: a string or a list of strings.
fn redact_secret(value: &mut Value) {
    match value {
        Value::Array(items) => items.iter_mut().for_each(redact_string),
        _ => redact_string(value),
    }
}

/// Replaces secrets in a serialized config (or any part of one) with [`REDACTED`].
pub fn redact(value: &mut Value) {
    match value {
        Value::Object(map) => {
            let slack = is_slack_exporter(map);
            for (key, v) in map.iter_mut() {
                if is_plain_object_key(key) && v.is_object() {
                    continue;
                }
                if is_secret_key(key) || (slack && key == "url") {
                    redact_secret(v);
                } else if is_cas_object_key(key) && v.is_object() {
                    if let Value::Object(cas) = v {
                        for (name, value) in cas.iter_mut() {
                            if CAS_SECRET_KEYS.contains(&name.as_str()) {
                                redact_string(value);
                            }
                        }
                    }
                } else if is_secret_map_key(key) && v.is_object() {
                    if let Value::Object(entries) = v {
                        entries.values_mut().for_each(redact_string);
                    }
                } else if key == EXEC_KEY && v.is_object() {
                    if let Some(Value::Object(env)) = v.get_mut("env") {
                        env.values_mut().for_each(redact_string);
                    }
                } else if key == "mirrors" && v.is_array() {
                    // The mirror URLs of an HLS or HTTP input; other `mirrors` hold objects.
                    if let Value::Array(items) = v {
                        for item in items {
                            match item {
                                Value::String(s) => *s = redact_url(s),
                                other => redact(other),
                            }
                        }
                    }
                } else if key == "url" && v.is_string() {
                    if let Value::String(s) = v {
                        *s = redact_url(s);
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

// ---- URLs -------------------------------------------------------------------------------

/// A URL split into the parts that matter for redaction. Only text with `://` is a URL.
struct UrlParts<'a> {
    /// `scheme://`.
    scheme: &'a str,
    /// The user info (`user:pass`) without the `@`.
    user_info: Option<&'a str>,
    /// Host, port and path.
    location: &'a str,
    /// The query without the `?`.
    query: Option<&'a str>,
    /// The fragment with its `#`, or empty.
    fragment: &'a str,
}

impl<'a> UrlParts<'a> {
    fn parse(url: &'a str) -> Option<Self> {
        let start = url.find("://")? + 3;
        let (scheme, rest) = url.split_at(start);
        let (rest, fragment) = rest.find('#').map_or((rest, ""), |i| rest.split_at(i));
        let (rest, query) = match rest.split_once('?') {
            Some((r, q)) => (r, Some(q)),
            None => (rest, None),
        };
        let authority_end = rest.find('/').unwrap_or(rest.len());
        let (user_info, location) = match rest[..authority_end].rfind('@') {
            Some(at) => (Some(&rest[..at]), &rest[at + 1..]),
            None => (None, rest),
        };
        Some(Self {
            scheme,
            user_info,
            location,
            query,
            fragment,
        })
    }

    /// The query parameters as (name, value); a parameter without `=` has no value.
    fn params(&self) -> Vec<(&'a str, Option<&'a str>)> {
        self.query
            .map(|q| {
                q.split('&')
                    .map(|pair| match pair.split_once('=') {
                        Some((name, value)) => (name, Some(value)),
                        None => (pair, None),
                    })
                    .collect()
            })
            .unwrap_or_default()
    }

    /// Whether the user info or a query value is the placeholder.
    fn has_placeholder(&self) -> bool {
        self.user_info == Some(REDACTED)
            || self
                .params()
                .iter()
                .any(|(_, value)| *value == Some(REDACTED))
    }

    fn build(&self, user_info: Option<&str>, params: &[(&str, Option<String>)]) -> String {
        let mut out = String::from(self.scheme);
        if let Some(info) = user_info {
            out.push_str(info);
            out.push('@');
        }
        out.push_str(self.location);
        if self.query.is_some() {
            out.push('?');
            let pairs: Vec<String> = params
                .iter()
                .map(|(name, value)| match value {
                    Some(v) => format!("{name}={v}"),
                    None => (*name).to_owned(),
                })
                .collect();
            out.push_str(&pairs.join("&"));
        }
        out.push_str(self.fragment);
        out
    }
}

/// The URL with its user info and the values of its query parameters replaced by
/// [`REDACTED`] (`https://***@host/live.ts?token=***`); parameter names, empty values and
/// `${env:NAME}` references stay. Text that is not a URL is returned as is.
#[must_use]
pub fn redact_url(url: &str) -> String {
    let Some(parts) = UrlParts::parse(url) else {
        return url.to_owned();
    };
    if parts.user_info.is_none() && parts.query.is_none() {
        return url.to_owned();
    }
    let params: Vec<(&str, Option<String>)> = parts
        .params()
        .into_iter()
        .map(|(name, value)| {
            let value = value.map(|v| {
                if v.is_empty() || is_env_reference(v) {
                    v.to_owned()
                } else {
                    REDACTED.to_owned()
                }
            });
            (name, value)
        })
        .collect();
    parts.build(parts.user_info.map(|_| REDACTED), &params)
}

/// Puts the stored secrets back into a URL that holds placeholders. The stored URL only
/// counts when scheme, host, port and path are unchanged.
fn restore_url(value: &mut Value, stored: Option<&Value>, path: &str, out: &mut Vec<Issue>) {
    let Some(url) = value.as_str() else {
        return;
    };
    let Some(parts) = UrlParts::parse(url) else {
        return;
    };
    if !parts.has_placeholder() {
        return;
    }
    let stored = stored
        .and_then(Value::as_str)
        .and_then(UrlParts::parse)
        .filter(|s| s.scheme == parts.scheme && s.location == parts.location);
    let Some(stored) = stored else {
        out.push(missing(path));
        return;
    };
    let mut complete = true;
    let user_info = match parts.user_info {
        Some(REDACTED) => match stored.user_info.filter(|i| *i != REDACTED) {
            Some(info) => Some(info),
            None => {
                complete = false;
                Some(REDACTED)
            }
        },
        other => other,
    };
    let stored_params = stored.params();
    let mut seen: Vec<&str> = Vec::new();
    let mut params: Vec<(&str, Option<String>)> = Vec::new();
    for (name, value) in parts.params() {
        // The n-th parameter of a name matches the n-th stored one of that name.
        let occurrence = seen.iter().filter(|n| **n == name).count();
        seen.push(name);
        let value = match value {
            Some(REDACTED) => {
                let found = stored_params
                    .iter()
                    .filter(|(n, _)| *n == name)
                    .nth(occurrence)
                    .and_then(|(_, v)| *v)
                    .filter(|v| *v != REDACTED);
                if let Some(v) = found {
                    Some(v.to_owned())
                } else {
                    complete = false;
                    Some(REDACTED.to_owned())
                }
            }
            other => other.map(str::to_owned),
        };
        params.push((name, value));
    }
    if complete {
        *value = Value::String(parts.build(user_info, &params));
    } else {
        out.push(missing(path));
    }
}

// ---- restoring --------------------------------------------------------------------------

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

/// [`restore`] for a config in which entries were renamed: `renames` says which entry of the
/// running config (`old`) now has which id (`new`), so a renamed entry gets the secrets of the
/// entry it was, and nobody else's. The incoming ids are put back to the old ones, the
/// placeholders are restored against the running config, and the renames are applied again
/// (the ids and every reference to them, see [`crate::rename`]).
///
/// A rename that cannot be checked is refused with an error at `renames` and nothing is
/// restored: an `old` that is not in the running config, a `new` that is not in the incoming
/// one or is taken in the running config (and not renamed away in the same set), or an id that
/// two renames name. Without renames this is [`restore`].
#[must_use]
pub fn restore_renamed(
    incoming: &mut Value,
    current: &Value,
    renames: &[crate::rename::IdRename],
) -> Vec<Issue> {
    use crate::rename::{entry_count, has_entry, kind_in_new_config, rename_ids_json};
    if renames.is_empty() {
        return restore(incoming, current, "");
    }
    let refuse = |why: String| {
        Issue::error(
            "renames",
            format!("{why}; the placeholder \"{REDACTED}\" cannot be matched: enter the value"),
        )
    };
    let mut issues = Vec::new();
    for (n, r) in renames.iter().enumerate() {
        let what = format!("{} {:?} to {:?}", r.kind.name(), r.old, r.new);
        let in_new = kind_in_new_config(&r.kind, renames);
        let twice = renames[..n]
            .iter()
            .any(|o| o.kind == r.kind && (o.old == r.old || o.new == r.new));
        // Another rename of the set moves a different entry to the id this one leaves.
        let old_reused = renames
            .iter()
            .any(|o| o.kind.name() == r.kind.name() && o.new == r.old && o.old != r.old);
        let renamed_away = renames
            .iter()
            .any(|o| o.kind.name() == r.kind.name() && o.old == r.new && o.old != r.old);
        let new_count = entry_count(incoming, &in_new, &r.new);
        if r.old == r.new || twice {
            issues.push(refuse(format!(
                "the rename of {what} is repeated or does nothing"
            )));
        } else if !has_entry(current, &r.kind, &r.old) {
            issues.push(refuse(format!(
                "the rename of {what}: there is no {:?} in the running config",
                r.old
            )));
        } else if new_count == 0 {
            issues.push(refuse(format!(
                "the rename of {what}: there is no {:?} in the new config",
                r.new
            )));
        } else if new_count > 1 {
            issues.push(refuse(format!(
                "the rename of {what}: {:?} appears more than once in the new config",
                r.new
            )));
        } else if !old_reused && entry_count(incoming, &in_new, &r.old) > 0 {
            // A second entry with the old id would be matched with the stored entry as well:
            // two entries would get the same secrets.
            issues.push(refuse(format!(
                "the rename of {what}: {:?} is still used in the new config",
                r.old
            )));
        } else if has_entry(current, &r.kind, &r.new) && !renamed_away {
            issues.push(refuse(format!(
                "the rename of {what}: {:?} exists already",
                r.new
            )));
        }
    }
    if !issues.is_empty() {
        return issues;
    }
    let inverse: Vec<crate::rename::IdRename> = renames
        .iter()
        .map(|r| crate::rename::IdRename {
            kind: kind_in_new_config(&r.kind, renames),
            old: r.new.clone(),
            new: r.old.clone(),
        })
        .collect();
    rename_ids_json(incoming, &inverse, true);
    let issues = restore(incoming, current, "");
    rename_ids_json(incoming, renames, true);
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
            let mut current = current.and_then(Value::as_object);
            // A DRM key provider whose key server moved to another host gets none of the
            // stored credentials: the client sends them again for the new address.
            if let (Some(new), Some(old)) =
                (key_server_origin(map), current.and_then(key_server_origin))
                && new != old
            {
                current = None;
            }
            let slack = is_slack_exporter(map);
            for (key, v) in map.iter_mut() {
                let here = join(path, key);
                let stored = current.and_then(|c| c.get(key));
                if is_plain_object_key(key) && v.is_object() {
                    continue;
                }
                if is_secret_key(key) || (slack && key == "url") {
                    restore_secret_value(v, stored, &here, out);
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
                } else if is_secret_map_key(key) && v.is_object() {
                    if let Value::Object(entries) = v {
                        let stored = stored.and_then(Value::as_object);
                        for (name, value) in entries.iter_mut() {
                            let at = join(&here, name);
                            restore_secret(value, stored.and_then(|s| s.get(name)), &at, out);
                        }
                    }
                } else if key == EXEC_KEY && v.is_object() {
                    if let Some(Value::Object(env)) = v.get_mut("env") {
                        let stored = stored.and_then(|s| s.get("env")).and_then(Value::as_object);
                        for (name, value) in env.iter_mut() {
                            let at = join(&join(&here, "env"), name);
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
            let same_len = stored.is_some_and(|s| s.len() <= items.len());
            for (i, item) in items.iter_mut().enumerate() {
                let here = format!("{path}[{i}]");
                let counterpart = stored.and_then(|s| counterpart(item, s, i, same_len));
                restore_at(item, counterpart, &here, out);
            }
        }
        _ => {}
    }
}

/// The scheme, host and port of the key server of a DRM key provider object (`type`
/// `cpix` or `widevine`; a BuyDRM `cpix` provider without `url` uses the KeyOS address).
fn key_server_origin(map: &Map<String, Value>) -> Option<String> {
    let url = match map.get("type").and_then(Value::as_str)? {
        "cpix" => map.get("url").and_then(Value::as_str).or_else(|| {
            (map.get("preset").and_then(Value::as_str) == Some("buydrm"))
                .then_some("https://cpix.keyos.com/")
        })?,
        "widevine" => map.get("url").and_then(Value::as_str)?,
        _ => return None,
    };
    let start = url.find("://")? + 3;
    let rest = &url[start..];
    let end = rest.find(['/', '?', '#']).unwrap_or(rest.len());
    let authority = &rest[..end];
    let host = authority.rsplit('@').next().unwrap_or(authority);
    Some(format!("{}{}", &url[..start], host.to_ascii_lowercase()))
}

/// The stored list entry that corresponds to `item`: the one with the same `id`, or, for an
/// entry that has no `id`, the same `name` (or `kid`, the keys of a signed access backend), or,
/// without either, the same `username` (the SRP accounts of a RIST listener). Only the key
/// that is present counts: an `id` that
/// matches nothing never falls through to the `name` (a new entry must not take the secrets of
/// a stored one by copying its name). Entries with neither key are matched by position, only
/// when the list kept or grew its length. A renamed entry is matched through an explicit
/// rename (see [`restore_renamed`]), never by position. Entries of `nodes[]` are matched by
/// `relation` and `id` together: an upstream and a downstream with one id are two entries
/// with different secrets.
fn counterpart<'a>(
    item: &Value,
    stored: &'a [Value],
    index: usize,
    same_len: bool,
) -> Option<&'a Value> {
    let relation = item.get("relation");
    for key in ["id", "name", "kid", "username"] {
        if let Some(wanted) = item.get(key).and_then(Value::as_str) {
            return stored.iter().find(|s| {
                s.get(key).and_then(Value::as_str) == Some(wanted) && s.get("relation") == relation
            });
        }
    }
    if same_len { stored.get(index) } else { None }
}

/// Restores the value of a [`SECRET_KEYS`] key: a string, or a list of strings matched by
/// position (only while the list kept or grew its length: appended entries are new).
fn restore_secret_value(
    value: &mut Value,
    stored: Option<&Value>,
    path: &str,
    out: &mut Vec<Issue>,
) {
    if let Value::Array(items) = value {
        let stored = stored
            .and_then(Value::as_array)
            .filter(|s| s.len() <= items.len());
        for (i, item) in items.iter_mut().enumerate() {
            let at = format!("{path}[{i}]");
            restore_secret(item, stored.and_then(|s| s.get(i)), &at, out);
        }
    } else {
        restore_secret(value, stored, path, out);
    }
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

// ---- finding placeholders ---------------------------------------------------------------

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
    let slack = is_slack_exporter(map);
    for (key, v) in map {
        let here = join(path, key);
        if is_plain_object_key(key) && v.is_object() {
            continue;
        }
        if is_secret_key(key) || (slack && key == "url") {
            match v {
                Value::Array(items) => {
                    for (i, item) in items.iter().enumerate() {
                        if item.as_str() == Some(REDACTED) {
                            found.push(format!("{here}[{i}]"));
                        }
                    }
                }
                _ if v.as_str() == Some(REDACTED) => found.push(here),
                _ => {}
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
        } else if is_secret_map_key(key) && v.is_object() {
            if let Value::Object(entries) = v {
                for (name, value) in entries {
                    if value.as_str() == Some(REDACTED) {
                        found.push(join(&here, name));
                    }
                }
            }
        } else if key == EXEC_KEY && v.is_object() {
            if let Some(Value::Object(env)) = v.get("env") {
                for (name, value) in env {
                    if value.as_str() == Some(REDACTED) {
                        found.push(join(&join(&here, "env"), name));
                    }
                }
            }
        } else if key == "url" && v.is_string() {
            if v.as_str()
                .and_then(UrlParts::parse)
                .is_some_and(|p| p.has_placeholder())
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
            "auth": { "backends": [{ "type": "static", "id": "l", "tokens": [{ "token": "s3cret" }] }] },
            "users": [
                { "name": "ann", "password_hash": "$argon2id$hash-ann", "role": "admin" },
                { "name": "bob", "password_hash": "$argon2id$hash-bob", "role": "observer" }
            ],
            "streams": [
                { "id": "a", "inputs": [
                    { "type": "http", "id": "h", "url": "http://user:pw@example.invalid/x?y=1",
                      "headers": { "Authorization": "Bearer abc", "X-Env": "${env:TOKEN}" } },
                    { "type": "srt", "id": "s", "passphrase": "passphrase-1" },
                    { "type": "rtmp", "id": "r", "mode": "listener", "key": "stream-key-1" }
                ] }
            ],
            "rtmp": { "listeners": [{ "bind": "0.0.0.0:1935",
                                      "tls": { "cert": "/etc/c.pem", "key": "/etc/k.pem" } }] }
        })
    }

    #[test]
    fn redact_hides_secrets_and_keeps_env_references() {
        let mut v = sample();
        redact(&mut v);
        assert_eq!(v["auth"]["backends"][0]["tokens"][0]["token"], REDACTED);
        assert_eq!(v["users"][0]["password_hash"], REDACTED);
        let input = &v["streams"][0]["inputs"][0];
        assert_eq!(input["url"], "http://***@example.invalid/x?y=***");
        assert_eq!(input["headers"]["Authorization"], REDACTED);
        assert_eq!(input["headers"]["X-Env"], "${env:TOKEN}");
        assert_eq!(v["streams"][0]["inputs"][1]["passphrase"], REDACTED);
        assert_eq!(v["streams"][0]["inputs"][2]["key"], REDACTED);
        // The key of a TLS object is a file path, not a secret.
        assert_eq!(v["rtmp"]["listeners"][0]["tls"]["key"], "/etc/k.pem");
        assert_eq!(placeholders(&v).len(), 7, "{:?}", placeholders(&v));
    }

    #[test]
    fn link_keys_are_redacted_and_restored() {
        let original = json!({
            "link": { "id": "origin", "peers": [
                { "id": "edge", "key": "link-key-0123456789abcdef0123456789", "previous_key": "old-key-0123456789abcdef0123456789" },
                { "id": "env", "key": "${env:EDGE_KEY}" }
            ] }
        });
        let mut v = original.clone();
        redact(&mut v);
        assert_eq!(v["link"]["peers"][0]["key"], REDACTED);
        assert_eq!(v["link"]["peers"][0]["previous_key"], REDACTED);
        assert_eq!(v["link"]["peers"][0]["id"], "edge");
        assert_eq!(v["link"]["peers"][1]["key"], "${env:EDGE_KEY}");
        assert!(!v.to_string().contains("0123456789abcdef"));
        let issues = restore(&mut v, &original, "");
        assert!(issues.is_empty(), "{issues:?}");
        assert_eq!(v, original);
    }

    #[test]
    fn drm_content_keys_are_redacted_and_restored() {
        let original = json!({
            "drm": { "providers": [ { "id": "test", "type": "static", "keys": [
                { "key_id": "0123456789abcdef0123456789abcdef", "key": "00112233445566778899aabbccddeeff" },
                { "key_id": "fedcba9876543210fedcba9876543210", "key": "${env:DRM_KEY}" }
            ], "pssh": { "widevine": "CAES" } } ] }
        });
        let mut v = original.clone();
        redact(&mut v);
        let keys = &v["drm"]["providers"][0]["keys"];
        assert_eq!(keys[0]["key"], REDACTED);
        assert_eq!(keys[0]["key_id"], "0123456789abcdef0123456789abcdef");
        assert_eq!(keys[1]["key"], "${env:DRM_KEY}");
        assert!(!v.to_string().contains("00112233445566778899"));
        let issues = restore(&mut v, &original, "");
        assert!(issues.is_empty(), "{issues:?}");
        assert_eq!(v, original);
    }

    #[test]
    fn upstream_keys_and_the_inline_key_are_redacted_and_restored() {
        let original = json!({
            "link": { "upstreams": [
                { "id": "hq", "url": "https://hq.example.net:8443", "peer": "edge",
                  "key": "up-key-0123456789abcdef0123456789", "previous_key": "old-key-0123456789abcdef0123456789" },
                { "id": "env", "url": "https://env.example.net", "peer": "edge", "key": "${env:HQ_KEY}" }
            ] },
            "streams": [ { "id": "ch1", "inputs": [
                { "type": "gammity", "id": "g", "url": "https://o.example.net", "peer": "edge",
                  "key": "inline-key-0123456789abcdef012345", "previous_key": "inline-old-0123456789abcdef0123" }
            ] } ]
        });
        let mut v = original.clone();
        redact(&mut v);
        assert_eq!(v["link"]["upstreams"][0]["key"], REDACTED);
        assert_eq!(v["link"]["upstreams"][0]["previous_key"], REDACTED);
        assert_eq!(
            v["link"]["upstreams"][0]["url"],
            "https://hq.example.net:8443"
        );
        assert_eq!(v["link"]["upstreams"][1]["key"], "${env:HQ_KEY}");
        let input = &v["streams"][0]["inputs"][0];
        assert_eq!(input["key"], REDACTED);
        assert_eq!(input["previous_key"], REDACTED);
        assert_eq!(input["peer"], "edge");
        assert!(!v.to_string().contains("0123456789abcdef"));
        let issues = restore(&mut v, &original, "");
        assert!(issues.is_empty(), "{issues:?}");
        assert_eq!(v, original);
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
            ["users[0].password_hash", "streams[0].inputs[0].passphrase"],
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

    #[test]
    fn appended_entries_keep_the_stored_ones_by_position() {
        let original = json!({ "tokens": [{ "token": "t1" }, { "token": "t2" }] });
        let mut grown = json!({
            "tokens": [{ "token": "***" }, { "token": "***" }, { "token": "t3" }] });
        assert!(restore(&mut grown, &original, "").is_empty());
        assert_eq!(grown["tokens"][1]["token"], "t2");
        assert_eq!(grown["tokens"][2]["token"], "t3");
    }

    #[test]
    fn url_query_values_are_redacted_and_restored_by_name() {
        let original = json!({ "streams": [{ "id": "a", "inputs": [
            { "type": "http", "id": "h",
              "url": "http://provider.invalid/live.ts?token=t0k&flag&empty=&k=1&k=2&e=${env:E}#frag" }
        ] }] });
        let mut v = original.clone();
        redact(&mut v);
        let url = v["streams"][0]["inputs"][0]["url"]
            .as_str()
            .unwrap()
            .to_owned();
        assert_eq!(
            url,
            "http://provider.invalid/live.ts?token=***&flag&empty=&k=***&k=***&e=${env:E}#frag"
        );
        assert_eq!(placeholders(&v), ["streams[0].inputs[0].url"]);
        // Reordered parameters still find their values by name (and occurrence).
        v["streams"][0]["inputs"][0]["url"] =
            json!("http://provider.invalid/live.ts?k=***&token=***&k=***&new=x");
        assert!(restore(&mut v, &original, "").is_empty());
        assert_eq!(
            v["streams"][0]["inputs"][0]["url"],
            "http://provider.invalid/live.ts?k=1&token=t0k&k=2&new=x"
        );
        // A placeholder for a parameter that was never stored is an error.
        let mut unknown = json!({ "streams": [{ "id": "a", "inputs": [
            { "type": "http", "id": "h", "url": "http://provider.invalid/live.ts?other=***" }
        ] }] });
        let issues = restore(&mut unknown, &original, "");
        assert_eq!(issues.len(), 1);
        assert_eq!(issues[0].path, "streams[0].inputs[0].url");
    }

    #[test]
    fn url_secrets_do_not_move_to_another_address() {
        let original = json!({ "auth": { "backends": [
            { "type": "http", "id": "b", "url": "https://u:p@portal.invalid/check?key=k3y" }
        ] } });
        for changed in [
            "https://***@other.invalid/check?key=***",
            "https://portal.invalid/check?key=***",
            "https://***@portal.invalid/other?key=k",
            "http://***@portal.invalid/check",
        ] {
            let mut v = json!({ "auth": { "backends": [
                { "type": "http", "id": "b", "url": changed }
            ] } });
            let issues = restore(&mut v, &original, "");
            let same_place = changed.starts_with("https://portal.invalid/check");
            if same_place {
                // Same address without user info: the key comes back.
                assert!(issues.is_empty(), "{changed}: {issues:?}");
                assert_eq!(
                    v["auth"]["backends"][0]["url"],
                    "https://portal.invalid/check?key=k3y"
                );
            } else {
                assert_eq!(issues.len(), 1, "{changed}");
                assert_eq!(issues[0].path, "auth.backends[0].url");
                assert_eq!(v["auth"]["backends"][0]["url"], changed);
            }
        }
    }

    #[test]
    fn secrets_of_removed_settings_stay_hidden_in_old_versions() {
        let mut v = json!({ "auth": {
            "token_deny": ["revoked-1", "${env:R}"],
            "play": { "require": "token", "token_secret": "s3cret", "token_format": "gammity" },
            "backends": [{ "type": "ministra", "id": "m", "url": "http://m.invalid/",
                           "query": { "key": "k-1" }, "headers": { "X": "h" } }]
        } });
        redact(&mut v);
        assert_eq!(v["auth"]["token_deny"], json!(["***", "${env:R}"]));
        assert_eq!(v["auth"]["play"]["token_secret"], REDACTED);
        assert_eq!(v["auth"]["backends"][0]["query"]["key"], REDACTED);
        assert_eq!(v["auth"]["backends"][0]["headers"]["X"], REDACTED);
    }

    #[test]
    fn query_maps_are_secrets() {
        let original = json!({ "auth": {
            "backends": [{ "type": "flussonic", "id": "m", "url": "http://m.invalid/",
                           "query": { "api_key": "k-1", "env": "${env:K}" } }]
        } });
        let mut v = original.clone();
        redact(&mut v);
        assert_eq!(v["auth"]["backends"][0]["query"]["api_key"], REDACTED);
        assert_eq!(v["auth"]["backends"][0]["query"]["env"], "${env:K}");
        assert_eq!(placeholders(&v), ["auth.backends[0].query.api_key"]);
        let mut back = v.clone();
        assert!(restore(&mut back, &original, "").is_empty());
        assert_eq!(back, original);
    }

    /// A step on the way from the root of the config to a value.
    #[derive(Debug, Clone)]
    enum Step {
        Key(String),
        Item,
        Entry,
        /// The object here is a variant of a tagged union (`"type": <tag>`); a few secrets
        /// are only recognized in the context of their variant.
        Tag(String),
    }

    /// Collects the path of every `Secret` in the config schema (following `$ref`s, every
    /// variant of `oneOf`/`anyOf`/`allOf`, list items and map values).
    fn secret_paths(
        schema: &Value,
        defs: &Map<String, Value>,
        path: &mut Vec<Step>,
        stack: &mut Vec<String>,
        out: &mut Vec<Vec<Step>>,
    ) {
        let Some(obj) = schema.as_object() else {
            return;
        };
        if let Some(reference) = obj.get("$ref").and_then(Value::as_str) {
            let name = reference.trim_start_matches("#/$defs/").to_owned();
            if name == "Secret" {
                out.push(path.clone());
            } else if !stack.contains(&name)
                && let Some(def) = defs.get(&name)
            {
                stack.push(name);
                secret_paths(def, defs, path, stack, out);
                stack.pop();
            }
        }
        for combinator in ["oneOf", "anyOf", "allOf"] {
            for variant in obj
                .get(combinator)
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
            {
                let tag = variant
                    .pointer("/properties/type/const")
                    .and_then(Value::as_str);
                if let Some(tag) = tag {
                    path.push(Step::Tag(tag.to_owned()));
                }
                secret_paths(variant, defs, path, stack, out);
                if tag.is_some() {
                    path.pop();
                }
            }
        }
        if let Some(properties) = obj.get("properties").and_then(Value::as_object) {
            for (key, property) in properties {
                path.push(Step::Key(key.clone()));
                secret_paths(property, defs, path, stack, out);
                path.pop();
            }
        }
        if let Some(items) = obj.get("items") {
            path.push(Step::Item);
            secret_paths(items, defs, path, stack, out);
            path.pop();
        }
        if let Some(values) = obj.get("additionalProperties") {
            path.push(Step::Entry);
            secret_paths(values, defs, path, stack, out);
            path.pop();
        }
    }

    /// A minimal config document with `value` at `path`.
    fn document(path: &[Step], value: Value) -> Value {
        path.iter().rev().fold(value, |inner, step| match step {
            Step::Key(key) => json!({ key.clone(): inner }),
            Step::Item => json!([inner]),
            Step::Entry => json!({ "entry": inner }),
            Step::Tag(tag) => {
                let mut inner = inner;
                if let Some(object) = inner.as_object_mut() {
                    object.insert("type".to_owned(), json!(tag));
                }
                inner
            }
        })
    }

    /// Guard: every `Secret` field of the model, wherever it sits, is redacted, reported as
    /// a placeholder and restored. A new `Secret` field that the key lists miss fails here.
    #[test]
    fn every_secret_field_of_the_schema_is_redacted_and_restored() {
        const SENTINEL: &str = "sentinel-secret-7f3a";
        let schema = crate::schema::json_schema();
        let defs = schema["$defs"].as_object().expect("$defs").clone();
        let mut paths = Vec::new();
        secret_paths(&schema, &defs, &mut Vec::new(), &mut Vec::new(), &mut paths);
        assert!(paths.len() >= 20, "the schema walk found only {paths:?}");
        let mut all = Vec::new();
        for path in &paths {
            let original = document(path, json!(SENTINEL));
            let mut shown = original.clone();
            redact(&mut shown);
            assert!(
                !shown.to_string().contains(SENTINEL),
                "a Secret at {path:?} is not redacted: {shown}"
            );
            assert_eq!(placeholders(&shown).len(), 1, "{path:?}: {shown}");
            let issues = restore(&mut shown, &original, "");
            assert!(issues.is_empty(), "{path:?}: {issues:?}");
            assert_eq!(shown, original, "{path:?} is not restored");
            all.push(original);
        }
        // And all of them together in one document.
        let mut together = Value::Array(all);
        redact(&mut together);
        assert!(!together.to_string().contains(SENTINEL));
    }

    #[test]
    fn exporter_secrets_are_redacted_and_restored() {
        let original = json!({ "monitoring": { "exporters": [
            { "type": "slack", "id": "chat", "url": "https://hooks.example.com/services/T0/B0/xyz" },
            { "type": "telegram", "id": "tg", "bot_token": "123:abc", "chat_id": "-100" },
            { "type": "webhook", "id": "w", "url": "https://hooks.example.com/in?token=abc" },
            { "type": "slack", "id": "env", "url": "${env:SLACK_URL}" }
        ] } });
        let mut v = original.clone();
        redact(&mut v);
        let ex = &v["monitoring"]["exporters"];
        assert_eq!(ex[0]["url"], REDACTED);
        assert_eq!(ex[1]["bot_token"], REDACTED);
        assert_eq!(ex[1]["chat_id"], "-100");
        // A webhook URL keeps its path; only the query values are hidden.
        assert_eq!(ex[2]["url"], "https://hooks.example.com/in?token=***");
        assert_eq!(ex[3]["url"], "${env:SLACK_URL}");
        assert_eq!(placeholders(&v).len(), 3, "{:?}", placeholders(&v));
        let issues = restore(&mut v, &original, "");
        assert!(issues.is_empty(), "{issues:?}");
        assert_eq!(v, original);
    }

    /// DRM key provider credentials (AD-67): the BuyDRM token, a basic password, header
    /// values, the Widevine signing key and IV and the PlayReady key seed are redacted and put
    /// back; the TLS file paths, the URL and the signer stay visible.
    #[test]
    fn drm_provider_credentials_are_redacted_and_restored() {
        let original = json!({
            "drm": { "providers": [
                { "id": "buydrm", "type": "cpix", "preset": "buydrm", "token": "eyJhbGciOi.jwt.sig",
                  "tls": { "ca": "/etc/ca.pem", "cert": "/etc/c.pem", "key": "/etc/c.key" } },
                { "id": "speke", "type": "cpix", "url": "https://kms.example/speke?tenant=abc",
                  "username": "u", "password": "pw-123456", "headers": { "X-Api-Key": "api-key-789" } },
                { "id": "wv", "type": "widevine", "url": "https://wv.example/", "signer": "studio",
                  "signing_key": "1ae8ccd0e7985cc0b6203a55855a1034", "signing_iv": "d58ce954203b7c9a9a9d467f59839249" },
                { "id": "pr", "type": "playready", "key_seed": "XVBovsmzhP9gRIZxWfFta3VVRPzVEWmJsazEJ46I",
                  "la_url": "https://pr.example/" }
            ] }
        });
        let mut v = original.clone();
        redact(&mut v);
        let p = &v["drm"]["providers"];
        assert_eq!(p[0]["token"], REDACTED);
        assert_eq!(p[0]["tls"]["key"], "/etc/c.key");
        assert_eq!(p[1]["password"], REDACTED);
        assert_eq!(p[1]["headers"]["X-Api-Key"], REDACTED);
        assert_eq!(p[1]["url"], "https://kms.example/speke?tenant=***");
        assert_eq!(p[2]["signing_key"], REDACTED);
        assert_eq!(p[2]["signing_iv"], REDACTED);
        assert_eq!(p[2]["signer"], "studio");
        assert_eq!(p[3]["key_seed"], REDACTED);
        let text = v.to_string();
        for secret in [
            "eyJhbG",
            "pw-123456",
            "api-key-789",
            "1ae8ccd0",
            "d58ce954",
            "XVBovsmz",
        ] {
            assert!(!text.contains(secret), "{secret} in {text}");
        }
        let issues = restore(&mut v, &original, "");
        assert!(issues.is_empty(), "{issues:?}");
        assert_eq!(v, original);
    }

    /// The credentials of a DRM key provider are not put back when its key server moved to
    /// another host: the placeholders are errors and the client sends the credentials again.
    #[test]
    fn drm_credentials_do_not_move_to_another_key_server() {
        let original = json!({ "drm": { "providers": [
            { "id": "kms", "type": "cpix", "url": "https://kms.example/speke", "token": "t0ken",
              "headers": { "X-Api-Key": "k3y" } },
            { "id": "buydrm", "type": "cpix", "preset": "buydrm", "token": "jwt" }
        ] } });
        let mut v = original.clone();
        redact(&mut v);
        // Same host, another path: restored.
        v["drm"]["providers"][0]["url"] = "https://kms.example/speke/v2".into();
        let issues = restore(&mut v, &original, "");
        assert!(issues.is_empty(), "{issues:?}");
        assert_eq!(v["drm"]["providers"][0]["token"], "t0ken");
        // Another host: not restored.
        let mut v = original.clone();
        redact(&mut v);
        v["drm"]["providers"][0]["url"] = "https://evil.example/speke".into();
        v["drm"]["providers"][1]["url"] = "https://evil.example/cpix".into();
        let issues = restore(&mut v, &original, "");
        let paths: Vec<&str> = issues.iter().map(|i| i.path.as_str()).collect();
        assert!(paths.contains(&"drm.providers[0].token"), "{issues:?}");
        assert!(
            paths.contains(&"drm.providers[0].headers.X-Api-Key"),
            "{issues:?}"
        );
        assert!(paths.contains(&"drm.providers[1].token"), "{issues:?}");
        assert!(!v.to_string().contains("t0ken") && !v.to_string().contains("jwt"));
    }
}
