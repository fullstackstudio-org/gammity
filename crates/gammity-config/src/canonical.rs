//! Configs that say the same: a setting written down with its default is the same as one that is
//! left out ("Pin defaults" writes exactly that), so it must not look like a change to what runs.
//!
//! The typed config cannot tell: an optional setting that is `None` is not equal to one that is
//! `Some(default)`. [`settle`] compares the parts of two configs as JSON with the settings that
//! equal their schema default left out, and hands back `new` with every part that says the same as
//! the matching part of `old` replaced by that part, so the diff of the two sees no change there.
//! A part that differs for another reason is left as it is (the diff may then be broader than
//! needed, never narrower).
//!
//! The schema default is "what absence means" (task 18.7); a setting whose absence means
//! "inherit" instead (the EPG settings of a stream follow `epg.defaults`) is marked `x-inherits`
//! in the schema and is never left out. Neither is anything in an entry that names a `profile`.

use std::sync::OnceLock;

use serde::Serialize;
use serde_json::Value;

use crate::model::Config;

fn schema() -> &'static Value {
    static SCHEMA: OnceLock<Value> = OnceLock::new();
    SCHEMA.get_or_init(crate::schema::json_schema)
}

/// `node` with `$ref` followed (what is written next to the reference wins), and the name of the
/// definition it came from.
fn resolve(node: &Value) -> (Value, Option<String>) {
    let Some(r) = node.get("$ref").and_then(Value::as_str) else {
        return (node.clone(), None);
    };
    let name = r.trim_start_matches("#/$defs/").to_owned();
    let Some(target) = schema()["$defs"].get(&name).and_then(Value::as_object) else {
        return (node.clone(), None);
    };
    let mut merged = target.clone();
    if let Some(own) = node.as_object() {
        for (k, v) in own {
            if k != "$ref" {
                merged.insert(k.clone(), v.clone());
            }
        }
    }
    (Value::Object(merged), Some(name))
}

/// The node of an optional reference (`anyOf: [X, null]`) as `X`, keeping the outer default.
fn unwrap_nullable(node: Value) -> (Value, Option<String>) {
    if let Some(any) = node.get("anyOf").and_then(Value::as_array) {
        let rest: Vec<&Value> = any.iter().filter(|n| n["type"] != "null").collect();
        if rest.len() == 1 && rest.len() + 1 == any.len() {
            let (mut inner, name) = resolve(rest[0]);
            if let (Some(d), Some(obj)) = (node.get("default"), inner.as_object_mut()) {
                obj.insert("default".into(), d.clone());
            }
            return (inner, name);
        }
    }
    (node, None)
}

/// The default of a property node, as the dashboard reads it (written next to a reference or in
/// the definition).
fn default_of(node: &Value) -> Option<Value> {
    let (resolved, _) = resolve(node);
    let (inner, _) = unwrap_nullable(resolved);
    inner.get("default").cloned()
}

fn properties_of(
    node: &Value,
    value: &Value,
) -> (Option<serde_json::Map<String, Value>>, Option<String>) {
    let (resolved, name) = resolve(node);
    let (node, inner_name) = unwrap_nullable(resolved);
    let name = inner_name.or(name);
    if let Some(one) = node.get("oneOf").and_then(Value::as_array) {
        if one.iter().all(|n| n.get("const").is_some()) {
            return (None, name);
        }
        for key in ["type", "system"] {
            let tag = value.get(key).and_then(Value::as_str);
            let variant = one.iter().map(|n| resolve(n).0).find(|n| {
                n["properties"]
                    .get(key)
                    .and_then(|p| p.get("const"))
                    .and_then(Value::as_str)
                    == tag
                    && tag.is_some()
            });
            if let Some(v) = variant {
                return (v["properties"].as_object().cloned(), name);
            }
        }
        return (None, name);
    }
    (node["properties"].as_object().cloned(), name)
}

/// Leaves out of `value` (described by `node`) every setting that equals its schema default.
fn strip(node: &Value, value: &mut Value) {
    match value {
        Value::Array(items) => {
            let (resolved, _) = resolve(node);
            let (inner, _) = unwrap_nullable(resolved);
            if let Some(item) = inner.get("items") {
                for x in items {
                    strip(item, x);
                }
            }
        }
        Value::Object(map) => {
            let (resolved, _) = resolve(node);
            let (inner, _) = unwrap_nullable(resolved);
            let (props, _name) = properties_of(node, &Value::Object(map.clone()));
            let Some(props) = props else {
                // A map of entries.
                if let Some(item) = inner.get("additionalProperties").filter(|a| a.is_object()) {
                    for x in map.values_mut() {
                        strip(item, x);
                    }
                }
                return;
            };
            // An entry that takes what it leaves out from a profile does not mean the default.
            if map.get("profile").is_some_and(|p| !p.is_null()) {
                for (key, x) in map.iter_mut() {
                    if let Some(child) = props.get(key) {
                        strip_below(child, x);
                    }
                }
                return;
            }
            let keys: Vec<String> = map.keys().cloned().collect();
            for key in keys {
                let Some(child) = props.get(&key) else {
                    continue;
                };
                let inherits = child.get("x-inherits").is_some_and(|v| v == true);
                if !inherits
                    && default_of(child)
                        .is_some_and(|d| map.get(&key).is_some_and(|v| same_json(v, &d)))
                {
                    map.remove(&key);
                } else if let Some(x) = map.get_mut(&key) {
                    strip(child, x);
                    // A section whose settings all went is the default section (`default: {}`).
                    if x.as_object().is_some_and(serde_json::Map::is_empty)
                        && default_of(child)
                            .is_some_and(|d| d.as_object().is_some_and(serde_json::Map::is_empty))
                    {
                        map.remove(&key);
                    }
                }
            }
        }
        _ => {}
    }
}

/// Equal as JSON, numbers by value (`2` and `2.0` are the same default).
fn same_json(a: &Value, b: &Value) -> bool {
    match (a, b) {
        (Value::Number(x), Value::Number(y)) => x.as_f64() == y.as_f64(),
        _ => a == b,
    }
}

/// Like [`strip`] for the children of an object that is left as written.
fn strip_below(node: &Value, value: &mut Value) {
    if matches!(value, Value::Object(_) | Value::Array(_)) {
        strip(node, value);
    }
}

/// `value` as JSON with the defaults left out; `node` is its schema (a property of the config).
fn canon<T: Serialize>(node: &Value, value: &T) -> Value {
    let mut json = serde_json::to_value(value).unwrap_or(Value::Null);
    strip(node, &mut json);
    json
}

/// Whether two values describe the same thing once defaults are left out.
fn same<T: Serialize>(node: &Value, a: &T, b: &T) -> bool {
    canon(node, a) == canon(node, b)
}

/// Whether `a` and `b` (the same property of the config) differ only in settings written down with
/// their default.
pub(crate) fn same_property<T: Serialize>(property: &str, a: &T, b: &T) -> bool {
    same(&schema()["properties"][property], a, b)
}

/// `new`, with every part that says the same as the matching part of `old` replaced by it.
#[must_use]
pub(crate) fn settle(old: &Config, new: &Config) -> Config {
    let mut out = new.clone();
    macro_rules! part {
        ($($field:ident),*) => {$(
            if same_property(stringify!($field), &old.$field, &new.$field) {
                out.$field = old.$field.clone();
            }
        )*};
    }
    part!(
        settings, http, auth, logging, epg, monitoring, ui, rtmp, rtsp, link, drm, cluster,
        descramble
    );
    macro_rules! entries {
        ($($field:ident),*) => {$(
            let node = &schema()["properties"][stringify!($field)]["items"];
            for (i, n) in new.$field.iter().enumerate() {
                if let Some(o) = old.$field.iter().find(|o| o.id == n.id)
                    && same(node, o, n)
                {
                    out.$field[i] = o.clone();
                }
            }
        )*};
    }
    entries!(
        streams,
        adapters,
        multiplexes,
        transcoders,
        transcode_profiles,
        softcam,
        cas
    );
    out
}
